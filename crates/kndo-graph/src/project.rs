use crate::cache::{CacheCommitEntry, CacheConfig, CacheKey, CacheStats, DiskIrCache, IrCache};
use crate::config_extract::{
    FileRoleOverrides, apply_post_cache_rules, apply_pre_extract_configs, apply_workspace_hooks,
    collect_pack_ignore_dirs,
};
use crate::graph::{CodeGraph, compute_line_starts};
use crate::resolve::{ExtractedFile, assemble_and_resolve};
use crate::source::{FileSource, MAX_SOURCE_FILE_BYTES, discover_gitignored_manifests};
use kndo_model::{
    DepScope, FileId, FileRole, ManifestIncomplete, ManifestRole, PathAlias, ProjectPath,
    RulePackV2, UnitId, UnitKind, UnitSpec,
};
use kndo_syntax::{Language, ManifestReader, SyntaxError, extract_file};
use rayon::prelude::*;
use smol_str::SmolStr;
use std::collections::HashSet;
use std::sync::Arc;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum GraphError {
    #[error("IO error reading {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("git error: {message}")]
    Git { message: String },
    #[error("syntax error: {0}")]
    Syntax(#[from] SyntaxError),
    #[error("configuration error: {0}")]
    Config(String),
}

/// Pure graph-state snapshot passed to `PackResolver` during `GraphBuilder::build_with_parts`.
pub struct PackResolveInput<'a> {
    pub paths: &'a [ProjectPath],
    pub units: &'a [UnitSpec],
    pub imports: &'a [SmolStr],
    pub markers: &'a [SmolStr],
}

/// Language-agnostic callback resolving active `RulePackV2` packs (including `[detect]`
/// and `extends` DAG expansion) from workspace state.
pub trait PackResolver: Send + Sync {
    fn resolve_packs(&self, input: &PackResolveInput<'_>) -> Result<Vec<RulePackV2>, String>;
}

/// Result parts returned by `GraphBuilder::build_with_parts`.
pub type BuiltGraphParts = (
    CodeGraph,
    Vec<Box<dyn Language>>,
    Vec<Box<dyn ManifestReader>>,
    Vec<RulePackV2>,
);

/// Builds a resolved `CodeGraph` from any `FileSource`, registered languages, and manifest readers.
pub struct GraphBuilder<'a> {
    source: &'a dyn FileSource,
    languages: Vec<Box<dyn Language>>,
    manifest_readers: Vec<Box<dyn ManifestReader>>,
    cache: CacheConfig,
    rule_packs_v2: Vec<RulePackV2>,
    pack_resolver: Option<&'a dyn PackResolver>,
}

impl<'a> GraphBuilder<'a> {
    pub fn new(
        source: &'a dyn FileSource,
        languages: Vec<Box<dyn Language>>,
        manifest_readers: Vec<Box<dyn ManifestReader>>,
    ) -> Self {
        Self {
            source,
            languages,
            manifest_readers,
            cache: CacheConfig::Default,
            rule_packs_v2: Vec::new(),
            pack_resolver: None,
        }
    }

    pub fn with_cache(mut self, cache: CacheConfig) -> Self {
        self.cache = cache;
        self
    }

    pub fn with_rule_packs_v2(mut self, rule_packs_v2: Vec<RulePackV2>) -> Self {
        self.rule_packs_v2 = rule_packs_v2;
        self
    }

    pub fn with_pack_resolver(mut self, resolver: &'a dyn PackResolver) -> Self {
        self.pack_resolver = Some(resolver);
        self
    }

    fn open_cache(&self) -> Option<Arc<dyn IrCache>> {
        match &self.cache {
            CacheConfig::Default => self.source.root_dir().map(|root| {
                Arc::new(DiskIrCache::open(root.join(".kndo").join("cache"))) as Arc<dyn IrCache>
            }),
            CacheConfig::Disabled => None,
            CacheConfig::Disk(dir) => Some(Arc::new(DiskIrCache::open(dir.clone()))),
            CacheConfig::Custom(backend) => Some(Arc::clone(backend)),
        }
    }

    pub fn build(self) -> Result<CodeGraph, GraphError> {
        let (graph, _, _, _) = self.build_with_parts()?;
        Ok(graph)
    }

    pub fn build_with_parts(self) -> Result<BuiltGraphParts, GraphError> {
        let mut raw_paths = self.source.list_files()?;
        if let Some(root) = self.source.root_dir() {
            let mut manifest_names: Vec<&str> = self
                .manifest_readers
                .iter()
                .flat_map(|r| r.manifest_filenames().iter().copied())
                .collect();
            manifest_names.sort_unstable();
            manifest_names.dedup();
            if !manifest_names.is_empty() {
                let mut skip_dirs: Vec<&str> = self
                    .manifest_readers
                    .iter()
                    .flat_map(|r| r.ignored_dirs().iter().copied())
                    .chain(
                        self.languages
                            .iter()
                            .flat_map(|l| l.ignored_dirs().iter().copied()),
                    )
                    .collect();
                skip_dirs.sort_unstable();
                skip_dirs.dedup();
                let extra = discover_gitignored_manifests(root, &manifest_names, &skip_dirs);
                if !extra.is_empty() {
                    raw_paths.extend(extra);
                    raw_paths.sort();
                    raw_paths.dedup();
                }
            }
        }

        // Scope manifest-declared ignored directories to subtrees where that manifest reader
        // actually claims a manifest, and language-declared ignored directories to languages
        // actually present in the repository. This prevents one ecosystem's ignore list
        // (e.g. Go's `vendor` or JVM's `build`/`out`) from deleting source directories in
        // repositories that do not use that ecosystem.
        let mut scoped_manifest_ignores: Vec<(String, &'static [&'static str])> = Vec::new();
        for reader in &self.manifest_readers {
            let dirs = reader.ignored_dirs();
            if dirs.is_empty() {
                continue;
            }
            for path in &raw_paths {
                if !reader.claims(path) {
                    continue;
                }
                // Skip manifests sitting inside the reader's own ignored directories.
                if path.as_str().split('/').any(|seg| dirs.contains(&seg)) {
                    continue;
                }
                scoped_manifest_ignores.push((path.dir().to_string(), dirs));
            }
        }

        let is_manifest_ignored = |p: &ProjectPath| -> bool {
            let ps = p.as_str();
            scoped_manifest_ignores.iter().any(|(root, dirs)| {
                let rel = if root.is_empty() {
                    Some(ps)
                } else if ps.starts_with(root.as_str())
                    && ps.as_bytes().get(root.len()) == Some(&b'/')
                {
                    Some(&ps[root.len() + 1..])
                } else {
                    None
                };
                rel.is_some_and(|r| r.split('/').any(|seg| dirs.contains(&seg)))
            })
        };

        let mut active_lang_ignores: Vec<&str> = Vec::new();
        for l in &self.languages {
            let dirs = l.ignored_dirs();
            if dirs.is_empty() {
                continue;
            }
            let has_file = raw_paths.iter().any(|p| {
                !is_manifest_ignored(p)
                    && p.extension()
                        .is_some_and(|ext| l.extensions().contains(&ext))
            });
            if has_file {
                active_lang_ignores.extend_from_slice(dirs);
            }
        }
        active_lang_ignores.sort_unstable();
        active_lang_ignores.dedup();

        let prelim_paths: Vec<ProjectPath> = raw_paths
            .into_iter()
            .filter(|p| {
                !is_manifest_ignored(p)
                    && !p
                        .as_str()
                        .split('/')
                        .any(|seg| active_lang_ignores.binary_search(&seg).is_ok())
            })
            .collect();

        // Stage 0 pack resolution (pre-manifest: explicit, kndo.toml, .kndo/packs, file-based [detect]).
        let stage0_packs = if let Some(resolver) = self.pack_resolver {
            resolver
                .resolve_packs(&PackResolveInput {
                    paths: &prelim_paths,
                    units: &[],
                    imports: &[],
                    markers: &[],
                })
                .map_err(GraphError::Config)?
        } else {
            self.rule_packs_v2.clone()
        };
        let mut pack_ignores = collect_pack_ignore_dirs(&stage0_packs);

        let mut all_paths: Vec<ProjectPath> = prelim_paths
            .into_iter()
            .filter(|p| {
                !p.as_str().split('/').any(|seg| {
                    pack_ignores
                        .binary_search_by(|d| d.as_str().cmp(seg))
                        .is_ok()
                })
            })
            .collect();

        // 1. Parse all claimed manifests deterministically (via workspace-aware hook).
        let mut units: Vec<UnitSpec> = Vec::new();
        let mut path_aliases: Vec<PathAlias> = Vec::new();
        let mut launched_paths: Vec<ProjectPath> = Vec::new();
        let mut manifest_tools: Vec<(ProjectPath, smol_str::SmolStr, &'static str)> = Vec::new();
        let mut manifest_incomplete: Vec<ManifestIncomplete> = Vec::new();

        {
            let read_file = |p: &ProjectPath| self.source.read_file(p).ok();
            for reader in &self.manifest_readers {
                let md = reader.parse_workspace(&all_paths, &read_file);
                let eco = reader.ecosystem();
                units.extend(md.units);
                path_aliases.extend(md.path_aliases);
                launched_paths.extend(md.launched_files);
                for (dir, tool) in md.tool_invocations {
                    manifest_tools.push((dir, tool, eco));
                }
                manifest_incomplete.extend(md.incomplete);
            }
        }
        units.sort_by(|a, b| {
            (a.root_dir.as_str(), a.name.as_str()).cmp(&(b.root_dir.as_str(), b.name.as_str()))
        });
        for (dir, tool, eco) in manifest_tools {
            let probe = if dir.as_str().is_empty() {
                ProjectPath::new("__manifest__")
            } else {
                dir.join("__manifest__")
            };
            if let Some(uid) = assign_unit(&probe, Some(eco), &units) {
                let u = &mut units[uid.0 as usize];
                if !u.tool_invocations.contains(&tool) {
                    u.tool_invocations.push(tool);
                }
            }
        }

        // Stage 1 pack resolution (post-manifest: dependency & ecosystem [detect]).
        let stage1_packs = if let Some(resolver) = self.pack_resolver {
            resolver
                .resolve_packs(&PackResolveInput {
                    paths: &all_paths,
                    units: &units,
                    imports: &[],
                    markers: &[],
                })
                .map_err(GraphError::Config)?
        } else {
            stage0_packs
        };
        let stage1_ignores = collect_pack_ignore_dirs(&stage1_packs);
        if stage1_ignores != pack_ignores {
            pack_ignores = stage1_ignores;
            all_paths.retain(|p| {
                !p.as_str().split('/').any(|seg| {
                    pack_ignores
                        .binary_search_by(|d| d.as_str().cmp(seg))
                        .is_ok()
                })
            });
        }

        let pre_stage1_units = units.clone();
        let pre_stage1_path_aliases = path_aliases.clone();
        let pre_stage1_launched_paths = launched_paths.clone();

        let mut role_overrides = FileRoleOverrides::new();
        apply_workspace_hooks(
            &all_paths,
            self.source,
            &mut units,
            &mut launched_paths,
            &stage1_packs,
        );
        apply_pre_extract_configs(
            &all_paths,
            self.source,
            &mut units,
            &mut path_aliases,
            &mut launched_paths,
            &mut role_overrides,
            &stage1_packs,
        );
        reclassify_dev_only_units(&mut units);
        launched_paths.sort();
        launched_paths.dedup();

        // 2. Match source files to registered languages (deterministic order).
        let mut work: Vec<(FileId, ProjectPath, usize)> = Vec::new();
        for path in &all_paths {
            let Some(ext) = path.extension() else {
                continue;
            };
            if let Some(lang_idx) = self
                .languages
                .iter()
                .position(|l| l.extensions().contains(&ext))
            {
                let id = FileId(work.len() as u32);
                work.push((id, path.clone(), lang_idx));
            }
        }

        // 3. Extract every file in parallel (pure per-file work, zero cross-file state),
        //    reusing cached `FileIR` + `line_starts` whenever content & extractor fingerprint match.
        type ExtractedWithCache = (ExtractedFile, Option<(CacheKey, bool)>);
        let cache = self.open_cache();
        let extracted_res: Result<Vec<ExtractedWithCache>, GraphError> = work
            .into_par_iter()
            .map(|(id, path, lang_idx)| {
                let bytes = self.source.read_file(&path)?;
                let lang = self.languages[lang_idx].as_ref();
                let unit = assign_unit(&path, lang.semantics().ecosystem, &units);

                // Safely skip binary blobs (NUL byte in prefix) or oversized minified bundles.
                if bytes.len() as u64 > MAX_SOURCE_FILE_BYTES
                    || bytes.iter().take(8192).any(|&b| b == 0)
                {
                    let mut ir = kndo_model::FileIR::empty(lang.id());
                    ir.role = FileRole::Generated;
                    return Ok((
                        ExtractedFile {
                            id,
                            path,
                            lang_idx,
                            unit,
                            ir,
                            line_starts: vec![0],
                        },
                        None,
                    ));
                }

                if let Some(ref cache) = cache {
                    let fp = lang.extraction_fingerprint(&path);
                    let key = CacheKey::compute(&fp, &path, &bytes);
                    if let Some(cached) = cache.get(&key) {
                        return Ok((
                            ExtractedFile {
                                id,
                                path,
                                lang_idx,
                                unit,
                                ir: cached.ir,
                                line_starts: cached.line_starts,
                            },
                            Some((key, true)),
                        ));
                    }
                    let ir = extract_file(lang, &path, &bytes)?;
                    let line_starts = compute_line_starts(&bytes);
                    return Ok((
                        ExtractedFile {
                            id,
                            path,
                            lang_idx,
                            unit,
                            ir,
                            line_starts,
                        },
                        Some((key, false)),
                    ));
                }

                let ir = extract_file(lang, &path, &bytes)?;
                let line_starts = compute_line_starts(&bytes);
                Ok((
                    ExtractedFile {
                        id,
                        path,
                        lang_idx,
                        unit,
                        ir,
                        line_starts,
                    },
                    None,
                ))
            })
            .collect();

        let mut extracted_with_meta = extracted_res?;
        extracted_with_meta.sort_by_key(|(f, _)| f.id);

        let mut cache_stats = CacheStats::default();
        if let Some(ref cache) = cache {
            let mut commit_entries = Vec::with_capacity(extracted_with_meta.len());
            for (ef, meta) in &extracted_with_meta {
                if let Some((key, hit)) = *meta {
                    if hit {
                        cache_stats.hits += 1;
                    } else {
                        cache_stats.misses += 1;
                    }
                    commit_entries.push(CacheCommitEntry {
                        key,
                        hit,
                        ir: &ef.ir,
                        line_starts: &ef.line_starts,
                    });
                }
            }
            cache.finish(&commit_entries, cache_stats.misses > 0);
        } else {
            cache_stats.misses = extracted_with_meta.len();
        }

        let mut extracted: Vec<ExtractedFile> =
            extracted_with_meta.into_iter().map(|(f, _)| f).collect();

        // Stage 2 pack resolution (post-extract: imports & markers [detect]).
        let final_packs = if let Some(resolver) = self.pack_resolver {
            let mut import_set: HashSet<SmolStr> = HashSet::new();
            let mut marker_set: HashSet<SmolStr> = HashSet::new();
            for ef in &extracted {
                for imp in &ef.ir.imports {
                    import_set.insert(imp.specifier.clone());
                }
                for sym in &ef.ir.symbols {
                    for m in &sym.markers {
                        marker_set.insert(m.name.clone());
                    }
                }
            }
            let mut imports_vec: Vec<SmolStr> = import_set.into_iter().collect();
            imports_vec.sort();
            let mut markers_vec: Vec<SmolStr> = marker_set.into_iter().collect();
            markers_vec.sort();

            let resolved = resolver
                .resolve_packs(&PackResolveInput {
                    paths: &all_paths,
                    units: &units,
                    imports: &imports_vec,
                    markers: &markers_vec,
                })
                .map_err(GraphError::Config)?;

            let stage1_disables: HashSet<&str> = stage1_packs
                .iter()
                .flat_map(|p| {
                    p.overrides
                        .disable_rules
                        .iter()
                        .chain(p.pack.disable.iter())
                        .map(|s| s.as_str())
                })
                .collect();
            let stage2_disables: HashSet<&str> = resolved
                .iter()
                .flat_map(|p| {
                    p.overrides
                        .disable_rules
                        .iter()
                        .chain(p.pack.disable.iter())
                        .map(|s| s.as_str())
                })
                .collect();
            let has_pack_changes = resolved != stage1_packs || stage2_disables != stage1_disables;
            if has_pack_changes {
                let stage2_ignores = collect_pack_ignore_dirs(&resolved);
                if stage2_ignores != pack_ignores {
                    pack_ignores = stage2_ignores;
                    all_paths.retain(|p| {
                        !p.as_str().split('/').any(|seg| {
                            pack_ignores
                                .binary_search_by(|d| d.as_str().cmp(seg))
                                .is_ok()
                        })
                    });
                    extracted.retain(|ef| {
                        !ef.path.as_str().split('/').any(|seg| {
                            pack_ignores
                                .binary_search_by(|d| d.as_str().cmp(seg))
                                .is_ok()
                        })
                    });
                    for (idx, ef) in extracted.iter_mut().enumerate() {
                        ef.id = FileId(idx as u32);
                    }
                }
                // Replay Stage 1 workspace/pre-extract hooks from the clean pre-Stage-1 snapshot
                // against `resolved` so Stage 2 `[overrides] disable_rules` / `pack.disable`
                // cleanly suppress Stage 1 `ConfigRule.id` emissions.
                units = pre_stage1_units;
                path_aliases = pre_stage1_path_aliases;
                launched_paths = pre_stage1_launched_paths;
                role_overrides.clear();
                apply_workspace_hooks(
                    &all_paths,
                    self.source,
                    &mut units,
                    &mut launched_paths,
                    &resolved,
                );
                apply_pre_extract_configs(
                    &all_paths,
                    self.source,
                    &mut units,
                    &mut path_aliases,
                    &mut launched_paths,
                    &mut role_overrides,
                    &resolved,
                );
                reclassify_dev_only_units(&mut units);
                launched_paths.sort();
                launched_paths.dedup();
            }
            resolved
        } else {
            stage1_packs
        };

        apply_post_cache_rules(
            &all_paths,
            self.source,
            &mut extracted,
            &mut units,
            &mut path_aliases,
            &mut launched_paths,
            &mut role_overrides,
            &final_packs,
        );
        launched_paths.sort();
        launched_paths.dedup();

        // 4. Assemble and resolve cross-file references into `CodeGraph`.
        let mut graph = assemble_and_resolve(
            extracted,
            &all_paths,
            &self.languages,
            units,
            &path_aliases,
            manifest_incomplete,
            &launched_paths,
            &final_packs,
        );
        graph.cache_stats = cache_stats;
        Ok((graph, self.languages, self.manifest_readers, final_packs))
    }
}

/// Assign a source file to the most specific unit whose `root_dir` contains it,
/// honoring language-to-ecosystem affinity and manifest priority (`Primary` > `Supplemental`).
pub fn assign_unit(
    path: &ProjectPath,
    ecosystem: Option<&str>,
    units: &[UnitSpec],
) -> Option<UnitId> {
    let mut best: Option<(UnitId, (usize, ManifestRole))> = None;
    let p = path.as_str();
    for (idx, u) in units.iter().enumerate() {
        if let Some(eco) = ecosystem
            && u.ecosystem.as_str() != eco
        {
            continue;
        }
        let root = u.root_dir.as_str();
        let inside = root.is_empty()
            || p == root
            || (p.starts_with(root) && p.as_bytes().get(root.len()) == Some(&b'/'));
        if !inside {
            continue;
        }
        let rel = if root.is_empty() {
            p
        } else {
            p.strip_prefix(root).unwrap_or(p).trim_start_matches('/')
        };
        let excluded = u
            .excludes
            .iter()
            .any(|ex| rel == ex.as_str() || rel.starts_with(&format!("{ex}/")));
        if excluded {
            continue;
        }
        let rank = (root.len(), u.role);
        if best.is_none_or(|(_, best_rank)| rank > best_rank) {
            best = Some((UnitId(idx as u32), rank));
        }
    }
    best.map(|(id, _)| id)
}

/// Reclassify unpublished workspace library units that are ONLY ever depended on as dev/test
/// dependencies (transitively through other test units) to `UnitKind::Test`.
///
/// This is purely manifest-driven and ecosystem-agnostic: if an unpublished library crate/package
/// exists strictly to support tests across the workspace, its symbols are test helpers rather than
/// misplaced production code.
fn reclassify_dev_only_units(units: &mut [UnitSpec]) {
    if units.len() < 2 {
        return;
    }
    loop {
        let mut changed = false;
        for i in 0..units.len() {
            if units[i].kind != UnitKind::Library || units[i].surface.is_published() {
                continue;
            }
            let target_eco = units[i].ecosystem.as_str();
            let target_name = units[i].name.as_str();
            let target_mod = units[i].module_path.as_deref();
            let sep = units[i].subpackage_separator;

            let mut has_any_dependent = false;
            let mut has_prod_dependent = false;

            for (j, other) in units.iter().enumerate() {
                if j == i || other.ecosystem.as_str() != target_eco {
                    continue;
                }
                let mut matched_non_dev = false;
                let mut matched_any = false;
                for dep in &other.dependencies {
                    let matches = dep.name.as_str() == target_name
                        || dep.matches_import(target_name, sep)
                        || target_mod.is_some_and(|m| dep.matches_import(m, sep));
                    if matches {
                        matched_any = true;
                        if dep.scope != DepScope::Dev {
                            matched_non_dev = true;
                        }
                    }
                }
                if matched_any {
                    has_any_dependent = true;
                    let other_is_test = matches!(other.kind, UnitKind::Test | UnitKind::Bench);
                    if !other_is_test && matched_non_dev {
                        has_prod_dependent = true;
                        break;
                    }
                }
            }

            if has_any_dependent && !has_prod_dependent {
                units[i].kind = UnitKind::Test;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kndo_model::{ApiSurface, WorkspaceDepPolicy};
    use smol_str::SmolStr;

    fn unit(name: &str, ecosystem: &str, root_dir: &str, role: ManifestRole) -> UnitSpec {
        UnitSpec {
            name: SmolStr::new(name),
            ecosystem: SmolStr::new(ecosystem),
            kind: UnitKind::Library,
            root_dir: ProjectPath::new(root_dir),
            source_roots: Vec::new(),
            excludes: Vec::new(),
            entries: Vec::new(),
            surface: ApiSurface::Private,
            subpackage_separator: None,
            module_path: None,
            dependencies: Vec::new(),
            tool_invocations: Vec::new(),
            friends: Vec::new(),
            role,
            dep_policy: WorkspaceDepPolicy::StrictPerUnit,
        }
    }

    #[test]
    fn assign_unit_prefers_primary_role_and_ecosystem_affinity() {
        let units = vec![
            // Alphabetically earlier or placed before primary, but Supplemental:
            unit("aaa-req", "eco_a", "app", ManifestRole::Supplemental),
            unit("web", "eco_b", "app/web", ManifestRole::Primary),
            unit("zzz-pyproject", "eco_a", "app", ManifestRole::Primary),
        ];
        // Co-located units: Primary wins over Supplemental regardless of slice order.
        assert_eq!(
            assign_unit(&ProjectPath::new("app/main.a"), Some("eco_a"), &units),
            Some(UnitId(2))
        );
        // Language-to-ecosystem affinity prevents eco_a files inside `app/web` from binding to eco_b unit.
        assert_eq!(
            assign_unit(&ProjectPath::new("app/web/helper.a"), Some("eco_a"), &units),
            Some(UnitId(2))
        );
        // eco_b files in `app/web` bind to the deeper eco_b unit.
        assert_eq!(
            assign_unit(&ProjectPath::new("app/web/index.b"), Some("eco_b"), &units),
            Some(UnitId(1))
        );
        // Ecosystem-agnostic files (`None`) match the deepest enclosing unit.
        assert_eq!(
            assign_unit(&ProjectPath::new("app/web/index.html"), None, &units),
            Some(UnitId(1))
        );
        // Language with no matching ecosystem unit yields `None`.
        assert_eq!(
            assign_unit(&ProjectPath::new("app/lib.c"), Some("eco_c"), &units),
            None
        );
    }
}
