use crate::cache::{
    CacheCommitEntry, CacheConfig, CacheKey, CacheStats, DiskIrCache, IrCache,
};
use crate::graph::{compute_line_starts, CodeGraph};
use crate::resolve::{assemble_and_resolve, ExtractedFile};
use crate::source::{FileSource, MAX_SOURCE_FILE_BYTES};
use kndo_model::{
    FileId, ManifestIncomplete, PathAlias, ProjectPath, UnitId, UnitSpec,
};
use kndo_syntax::{extract_file, Language, ManifestReader, SyntaxError};
use rayon::prelude::*;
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
}

/// Result parts returned by `GraphBuilder::build_with_parts`.
pub type BuiltGraphParts = (
    CodeGraph,
    Vec<Box<dyn Language>>,
    Vec<Box<dyn ManifestReader>>,
);

/// Builds a resolved `CodeGraph` from any `FileSource`, registered languages, and manifest readers.
pub struct GraphBuilder<'a> {
    source: &'a dyn FileSource,
    languages: Vec<Box<dyn Language>>,
    manifest_readers: Vec<Box<dyn ManifestReader>>,
    cache: CacheConfig,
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
        }
    }

    pub fn with_cache(mut self, cache: CacheConfig) -> Self {
        self.cache = cache;
        self
    }

    fn open_cache(&self) -> Option<Arc<dyn IrCache>> {
        match &self.cache {
            CacheConfig::Default => self
                .source
                .root_dir()
                .map(|root| Arc::new(DiskIrCache::open(root.join(".kndo").join("cache"))) as Arc<dyn IrCache>),
            CacheConfig::Disabled => None,
            CacheConfig::Disk(dir) => Some(Arc::new(DiskIrCache::open(dir.clone()))),
            CacheConfig::Custom(backend) => Some(Arc::clone(backend)),
        }
    }

    pub fn build(self) -> Result<CodeGraph, GraphError> {
        let (graph, _, _) = self.build_with_parts()?;
        Ok(graph)
    }

    pub fn build_with_parts(self) -> Result<BuiltGraphParts, GraphError> {
        // Collect ecosystem/language-declared ignored directories dynamically.
        let mut ignored_dirs: Vec<&str> = Vec::new();
        for l in &self.languages {
            ignored_dirs.extend_from_slice(l.ignored_dirs());
        }
        for r in &self.manifest_readers {
            ignored_dirs.extend_from_slice(r.ignored_dirs());
        }
        ignored_dirs.sort_unstable();
        ignored_dirs.dedup();

        let all_paths: Vec<ProjectPath> = self
            .source
            .list_files()?
            .into_iter()
            .filter(|p| {
                !p.as_str()
                    .split('/')
                    .any(|seg| ignored_dirs.binary_search(&seg).is_ok())
            })
            .collect();

        // 1. Parse all claimed manifests deterministically.
        let mut units: Vec<UnitSpec> = Vec::new();
        let mut path_aliases: Vec<PathAlias> = Vec::new();
        let mut launched_paths: Vec<ProjectPath> = Vec::new();
        let mut manifest_tools: Vec<(ProjectPath, smol_str::SmolStr)> = Vec::new();
        let mut manifest_incomplete: Vec<ManifestIncomplete> = Vec::new();

        for path in &all_paths {
            for reader in &self.manifest_readers {
                if reader.claims(path)
                    && let Ok(bytes) = self.source.read_file(path)
                {
                    let md = reader.parse(path, &bytes);
                    units.extend(md.units);
                    path_aliases.extend(md.path_aliases);
                    launched_paths.extend(md.launched_files);
                    manifest_tools.extend(md.tool_invocations);
                    manifest_incomplete.extend(md.incomplete);
                }
            }
        }
        units.sort_by(|a, b| (a.root_dir.as_str(), a.name.as_str()).cmp(&(b.root_dir.as_str(), b.name.as_str())));
        for (dir, tool) in manifest_tools {
            let probe = if dir.as_str().is_empty() {
                ProjectPath::new("__manifest__")
            } else {
                dir.join("__manifest__")
            };
            if let Some(uid) = assign_unit(&probe, &units) {
                let u = &mut units[uid.0 as usize];
                if !u.tool_invocations.contains(&tool) {
                    u.tool_invocations.push(tool);
                }
            }
        }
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
                let unit = assign_unit(&path, &units);

                // Safely skip binary blobs (NUL byte in prefix) or oversized minified bundles.
                if bytes.len() as u64 > MAX_SOURCE_FILE_BYTES
                    || bytes.iter().take(8192).any(|&b| b == 0)
                {
                    let mut ir = kndo_model::FileIR::empty(lang.id());
                    ir.is_generated = true;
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

        let extracted: Vec<ExtractedFile> =
            extracted_with_meta.into_iter().map(|(f, _)| f).collect();

        // 4. Assemble and resolve cross-file references into `CodeGraph`.
        let mut graph = assemble_and_resolve(
            extracted,
            &all_paths,
            &self.languages,
            units,
            &path_aliases,
            manifest_incomplete,
            &launched_paths,
        );
        graph.cache_stats = cache_stats;
        Ok((graph, self.languages, self.manifest_readers))
    }
}

/// Assign a source file to the most specific unit whose `root_dir` contains it.
fn assign_unit(path: &ProjectPath, units: &[UnitSpec]) -> Option<UnitId> {
    let mut best: Option<(UnitId, usize)> = None;
    let p = path.as_str();
    for (idx, u) in units.iter().enumerate() {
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
        let depth = root.len();
        if best.is_none_or(|(_, best_depth)| depth >= best_depth) {
            best = Some((UnitId(idx as u32), depth));
        }
    }
    best.map(|(id, _)| id)
}
