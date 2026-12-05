//! Embeddable static code-intelligence and waste-analysis library.
//!
//! Installable by any Rust project (`cargo add kndo`) with feature-gated languages
//! (`lang-go`, `lang-ts`, ...) and optional `analyze` suite. Both `kndo-cli` and
//! `kndo-mcp` are thin frontends over this exact API.

pub mod config;
#[cfg(feature = "analyze")]
pub mod fix;
pub mod format;
#[cfg(feature = "analyze")]
pub mod keep;
#[cfg(feature = "analyze")]
pub mod triage;

pub use config::{ProjectConfig, parse_project_config, parse_rule_pack};
#[cfg(feature = "analyze")]
pub use fix::{
    FixOptions, FixPreview, FixVerification, LineDelta, SyntaxErrors, certain_enough_to_edit,
    dependency_fixes, drop_fixes_missing_dependencies, remaining_findings, used_importers,
};
#[cfg(feature = "analyze")]
pub use keep::{KeepPlan, KeepRefused};
#[cfg(feature = "analyze")]
pub use kndo_analyze as analyze;
pub use kndo_graph::{
    CacheConfig, CacheKey, CacheStats, CachedFile, CodeGraph, DiskIrCache, DiskSource, EdgeView,
    FileSource, GitSource, GraphBuilder, GraphError, ImpactResult, IrCache, MemoryIrCache,
    MemorySource, NodeDescription, NodeRef, PackResolveInput, PackResolver, SearchHit, Usage,
    Usages,
};
pub use kndo_languages::rule_packs;
pub use kndo_model::*;
pub use kndo_syntax::{Language, ManifestReader};
#[cfg(feature = "analyze")]
pub use triage::{Group, PlannedFix, Triage};

use smol_str::SmolStr;
use std::collections::HashSet;
use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum KndoError {
    #[error(transparent)]
    Graph(#[from] GraphError),
    #[error("config error in kndo.toml: {0}")]
    Config(String),
    #[error("git diff requires a disk-backed workspace")]
    NoDiskRoot,
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// A write of fixes failed at `path`; the files written or deleted
    /// before it are put back, all but `unrestored`.
    #[error("could not write `{path}`: {error}; {}", put_back_said(.unrestored))]
    Write {
        path: ProjectPath,
        #[source]
        error: std::io::Error,
        unrestored: Vec<ProjectPath>,
    },
}

/// What a failed write left: every file it changed put back, or the ones it
/// could not put back.
fn put_back_said(unrestored: &[ProjectPath]) -> String {
    match unrestored {
        [] => "every file written before it is as it was".to_string(),
        _ => format!(
            "could not put back {}",
            unrestored
                .iter()
                .map(|path| format!("`{path}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Load a standalone `.toml` or `.json` `RulePack` file from disk,
/// preserving its filesystem path so relative `extends` resolve from its directory.
pub fn load_rule_pack(path: impl AsRef<std::path::Path>) -> Result<RulePack, KndoError> {
    let p = path.as_ref();
    let text = std::fs::read_to_string(p)?;
    let pack = parse_rule_pack(&text, &p.display().to_string()).map_err(KndoError::Config)?;
    Ok(pack.with_source_path(p))
}

/// Entrypoint & builder for constructing a `Workspace`.
pub struct Kndo;

impl Kndo {
    /// Open a directory on disk with all enabled built-in languages and manifest readers.
    /// Automatically loads `kndo.toml` if present in the source.
    pub fn open(root: impl Into<PathBuf>) -> Result<Workspace, KndoError> {
        let src = DiskSource::new(root)?;
        Self::builder().source(src).build()
    }

    /// Open a pure in-memory project (zero disk IO).
    pub fn from_memory<P, B>(
        entries: impl IntoIterator<Item = (P, B)>,
    ) -> Result<Workspace, KndoError>
    where
        P: Into<ProjectPath>,
        B: Into<Vec<u8>>,
    {
        let src = MemorySource::from_entries(entries);
        Self::builder().source(src).build()
    }

    /// Open a git tree/commit (`HEAD`, `main`, etc.) directly via git plumbing.
    pub fn from_git(
        repo_root: impl Into<PathBuf>,
        tree_ref: impl Into<String>,
    ) -> Result<Workspace, KndoError> {
        let src = GitSource::tree(repo_root, tree_ref);
        Self::builder().source(src).build()
    }

    /// Open the git staged index directly via git plumbing.
    pub fn from_staged(repo_root: impl Into<PathBuf>) -> Result<Workspace, KndoError> {
        let src = GitSource::staged(repo_root);
        Self::builder().source(src).build()
    }

    /// Fluent builder for customizing file sources, languages, manifest readers, and rule packs.
    pub fn builder() -> WorkspaceBuilder {
        WorkspaceBuilder::default()
    }
}

#[derive(Default)]
pub struct WorkspaceBuilder {
    source: Option<Box<dyn FileSource>>,
    languages: Option<Vec<Box<dyn Language>>>,
    manifest_readers: Option<Vec<Box<dyn ManifestReader>>>,
    extra_languages: Vec<Box<dyn Language>>,
    extra_manifests: Vec<Box<dyn ManifestReader>>,
    cache: CacheConfig,
    packs: Vec<RulePack>,
}

impl WorkspaceBuilder {
    pub fn source(mut self, source: impl FileSource + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }

    /// Configure the incremental IR cache backend (`Default`, `Disabled`, `Disk`, or `Custom`).
    pub fn cache(mut self, cache: CacheConfig) -> Self {
        self.cache = cache;
        self
    }

    /// Disable the incremental IR cache for this build (forces full re-extraction).
    pub fn no_cache(mut self) -> Self {
        self.cache = CacheConfig::Disabled;
        self
    }

    /// Replace the default language set with an explicit list.
    pub fn languages(mut self, languages: Vec<Box<dyn Language>>) -> Self {
        self.languages = Some(languages);
        self
    }

    /// Register an additional custom language alongside the defaults.
    pub fn with_language(mut self, lang: impl Language + 'static) -> Self {
        self.extra_languages.push(Box::new(lang));
        self
    }

    /// Register an additional custom ecosystem `ManifestReader`.
    pub fn with_manifest_reader(mut self, reader: impl ManifestReader + 'static) -> Self {
        self.extra_manifests.push(Box::new(reader));
        self
    }

    /// Register a declarative `RulePack` (applied to graph extraction/resolution and checks).
    pub fn with_pack(mut self, pack: RulePack) -> Self {
        self.packs.push(pack);
        self
    }

    /// Register multiple declarative `RulePack`s.
    pub fn with_packs(mut self, packs: impl IntoIterator<Item = RulePack>) -> Self {
        self.packs.extend(packs);
        self
    }

    pub fn build(self) -> Result<Workspace, KndoError> {
        let source = self.source.ok_or_else(|| {
            KndoError::Config("WorkspaceBuilder requires a FileSource (call `.source(...)`)".into())
        })?;

        // Read `kndo.toml` through the exact same FileSource so disk/git/memory behave identically!
        let (config, has_kndo_toml) = match source.read_file(&ProjectPath::new("kndo.toml")) {
            Ok(bytes) => {
                let text = std::str::from_utf8(&bytes)
                    .map_err(|e| KndoError::Config(format!("invalid UTF-8: {e}")))?;
                let cfg = parse_project_config(text).map_err(KndoError::Config)?;
                (cfg, true)
            }
            Err(_) => (ProjectConfig::default(), false),
        };

        let root_dir = source.root_dir().map(PathBuf::from);
        let explicit_packs = self.packs;

        // Auto-discover zero-ceremony local packs under `.kndo/packs/*.toml`.
        let mut local_packs: Vec<rule_packs::LoadedLocalPack> = Vec::new();
        for pack_path in source.list_local_packs()? {
            let bytes = source.read_file(&pack_path)?;
            let text = std::str::from_utf8(&bytes).map_err(|e| {
                KndoError::Config(format!("invalid UTF-8 in `{}`: {e}", pack_path.as_str()))
            })?;
            let pack = parse_rule_pack(text, pack_path.as_str()).map_err(KndoError::Config)?;
            local_packs.push(rule_packs::LoadedLocalPack {
                path: Some(pack_path),
                pack,
                default_active: true,
            });
        }

        if has_kndo_toml {
            let mut root_pack = config.root.clone();
            if root_pack.pack.id.is_empty() {
                root_pack.pack.id = SmolStr::new_static("kndo.toml");
            }
            local_packs.push(rule_packs::LoadedLocalPack {
                path: Some(ProjectPath::new("kndo.toml")),
                pack: root_pack,
                default_active: true,
            });
        }

        let canon_root = root_dir
            .as_deref()
            .map(|r| std::fs::canonicalize(r).unwrap_or_else(|_| r.to_path_buf()));
        let mut ext_anchors: Vec<PathBuf> = Vec::new();
        for pack in &explicit_packs {
            let path = resolve_explicit_pack_path(
                pack.source_path.as_deref(),
                canon_root.as_deref(),
                &mut ext_anchors,
            );
            local_packs.push(rule_packs::LoadedLocalPack {
                path,
                pack: pack.clone(),
                default_active: true,
            });
        }

        let mut languages = self
            .languages
            .unwrap_or_else(kndo_languages::default_languages);
        languages.extend(self.extra_languages);

        let mut manifest_readers = self
            .manifest_readers
            .unwrap_or_else(kndo_languages::default_manifest_readers);
        manifest_readers.extend(self.extra_manifests);

        let cache_config = self.cache.clone();
        let resolver = KndoPackResolver {
            source: source.as_ref(),
            root_dir: root_dir.as_deref(),
            ext_anchors: &ext_anchors,
            local_packs: &local_packs,
            auto_packs: config.auto_packs,
            disable_packs: &config.disable_packs,
        };
        let (graph, languages, manifest_readers, resolved_packs) =
            GraphBuilder::new(source.as_ref(), languages, manifest_readers)
                .with_cache(self.cache)
                .with_packs(explicit_packs.clone())
                .with_pack_resolver(&resolver)
                .build_with_parts()?;

        Ok(Workspace {
            root_dir,
            ext_anchors,
            source,
            languages,
            manifest_readers,
            config,
            cache_config,
            explicit_packs,
            local_packs,
            resolved_packs,
            graph,
        })
    }
}

fn encode_ext_pack_path(abs_path: &std::path::Path) -> Option<(ProjectPath, PathBuf)> {
    let mut anchor = PathBuf::new();
    let mut parts: Vec<String> = Vec::new();
    for comp in abs_path.components() {
        match comp {
            std::path::Component::Prefix(p) => anchor.push(p.as_os_str()),
            std::path::Component::RootDir => anchor.push(std::path::MAIN_SEPARATOR_STR),
            std::path::Component::Normal(s) => {
                let st = s.to_str()?;
                parts.push(st.to_string());
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                parts.pop();
            }
        }
    }
    if anchor.as_os_str().is_empty() || parts.is_empty() {
        return None;
    }
    Some((
        ProjectPath::new(format!("__kndo_ext__/{}", parts.join("/"))),
        anchor,
    ))
}

fn resolve_explicit_pack_path(
    source_path: Option<&std::path::Path>,
    canon_root: Option<&std::path::Path>,
    ext_anchors: &mut Vec<PathBuf>,
) -> Option<ProjectPath> {
    let sp = source_path?;
    if sp.is_absolute() {
        if let Some(root) = canon_root
            && let Ok(rel) = sp.strip_prefix(root)
            && let Some(s) = rel.to_str()
            && !s.is_empty()
        {
            return Some(ProjectPath::new(s));
        }
        if let Some((virt, anchor)) = encode_ext_pack_path(sp) {
            if !ext_anchors.contains(&anchor) {
                ext_anchors.push(anchor);
            }
            return Some(virt);
        }
        None
    } else {
        sp.to_str().filter(|s| !s.is_empty()).map(ProjectPath::new)
    }
}

fn read_workspace_rel_file(
    source: &dyn FileSource,
    root_dir: Option<&std::path::Path>,
    ext_anchors: &[PathBuf],
    p: &ProjectPath,
) -> Option<Vec<u8>> {
    if let Some(rest) = p.as_str().strip_prefix("__kndo_ext__/") {
        for anchor in ext_anchors {
            if let Ok(bytes) = std::fs::read(anchor.join(rest)) {
                return Some(bytes);
            }
        }
        return None;
    }
    if let Ok(bytes) = source.read_file(p) {
        return Some(bytes);
    }
    root_dir.and_then(|root| std::fs::read(root.join(p.as_str())).ok())
}

struct KndoPackResolver<'a> {
    source: &'a dyn FileSource,
    root_dir: Option<&'a std::path::Path>,
    ext_anchors: &'a [PathBuf],
    local_packs: &'a [rule_packs::LoadedLocalPack],
    auto_packs: bool,
    disable_packs: &'a [String],
}

impl PackResolver for KndoPackResolver<'_> {
    fn resolve_packs(&self, input: &PackResolveInput<'_>) -> Result<Vec<RulePack>, String> {
        let read_rel_file = |p: &ProjectPath| -> Option<Vec<u8>> {
            read_workspace_rel_file(self.source, self.root_dir, self.ext_anchors, p)
        };
        let ctx = rule_packs::DetectContext {
            paths: input.paths,
            units: input.units,
            imports: input.imports,
            markers: input.markers,
        };
        rule_packs::resolve_workspace_packs(
            self.local_packs,
            self.auto_packs,
            self.disable_packs,
            &ctx,
            &read_rel_file,
        )
        .map(|res| res.active_packs)
    }
}

/// How the references in one language's files resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageResolution {
    /// The language's name as people write it ([`Language::name`]).
    pub language: SmolStr,
    /// The files it reads, generated ones included.
    pub files: u64,
    /// Its references, counted as [`CodeGraph::stats`] counts them.
    pub resolution: ResolutionStats,
}

/// An analyzed project workspace holding its resolved `CodeGraph` and configuration.
///
/// Serves both navigation queries (`find`, `describe`, `uses`, `used_by`, `trace`, `impact`)
/// and analyses (`check`, `health`, `diff_git`, `diff_baseline`, `plan_fixes`, `apply_fixes`)
/// from one single graph.
pub struct Workspace {
    root_dir: Option<PathBuf>,
    ext_anchors: Vec<PathBuf>,
    #[cfg_attr(not(feature = "analyze"), allow(dead_code))]
    pub(crate) source: Box<dyn FileSource>,
    pub(crate) languages: Vec<Box<dyn Language>>,
    #[cfg_attr(not(feature = "analyze"), allow(dead_code))]
    pub(crate) manifest_readers: Vec<Box<dyn ManifestReader>>,
    config: ProjectConfig,
    #[cfg_attr(not(feature = "analyze"), allow(dead_code))]
    pub(crate) cache_config: CacheConfig,
    #[cfg_attr(not(feature = "analyze"), allow(dead_code))]
    pub(crate) explicit_packs: Vec<RulePack>,
    local_packs: Vec<rule_packs::LoadedLocalPack>,
    #[cfg_attr(not(feature = "analyze"), allow(dead_code))]
    pub(crate) resolved_packs: Vec<RulePack>,
    graph: CodeGraph,
}

impl Workspace {
    pub fn graph(&self) -> &CodeGraph {
        &self.graph
    }

    pub fn config(&self) -> &ProjectConfig {
        &self.config
    }

    pub fn root_dir(&self) -> Option<&std::path::Path> {
        self.root_dir.as_deref()
    }

    /// Read raw source bytes for a project-relative path through this workspace's `FileSource`.
    pub fn read_source(&self, path: &ProjectPath) -> Result<Vec<u8>, KndoError> {
        self.source.read_file(path).map_err(KndoError::from)
    }

    /// All resolved active `RulePack` packs (parents before children, deduped).
    pub fn active_packs(&self) -> &[RulePack] {
        &self.resolved_packs
    }

    /// Discovered local packs (`.kndo/packs/*.toml`, `kndo.toml`, and explicit programmatic packs).
    pub fn local_packs(&self) -> &[rule_packs::LoadedLocalPack] {
        &self.local_packs
    }

    /// Auto-detect recommended built-in `RulePack` IDs matching this workspace's
    /// discovered files, manifest dependencies, imports, and symbol markers.
    pub fn detected_pack_ids(&self) -> Vec<SmolStr> {
        let mut import_set: HashSet<SmolStr> = HashSet::new();
        let mut marker_set: HashSet<SmolStr> = HashSet::new();
        for f in &self.graph.files {
            for imp in &f.ir.imports {
                import_set.insert(imp.specifier.clone());
            }
            for sym in &f.ir.symbols {
                for m in &sym.markers {
                    marker_set.insert(m.name.clone());
                }
            }
        }
        let mut imports: Vec<SmolStr> = import_set.into_iter().collect();
        imports.sort();
        let mut markers: Vec<SmolStr> = marker_set.into_iter().collect();
        markers.sort();

        let ctx = rule_packs::DetectContext {
            paths: &self.graph.project_files,
            units: &self.graph.units,
            imports: &imports,
            markers: &markers,
        };
        let read_rel_file = |p: &ProjectPath| -> Option<Vec<u8>> {
            read_workspace_rel_file(
                self.source.as_ref(),
                self.root_dir.as_deref(),
                &self.ext_anchors,
                p,
            )
        };
        rule_packs::resolve_workspace_packs(
            &self.local_packs,
            true,
            &self.config.disable_packs,
            &ctx,
            &read_rel_file,
        )
        .map(|r| r.detected_ids)
        .unwrap_or_default()
    }

    /// Inspect a built-in or local pack by ID or relative path, expanding its `extends` DAG.
    pub fn inspect_pack(&self, id_or_path: &str) -> Result<rule_packs::PackInspect, String> {
        let read_rel_file = |p: &ProjectPath| -> Option<Vec<u8>> {
            read_workspace_rel_file(
                self.source.as_ref(),
                self.root_dir.as_deref(),
                &self.ext_anchors,
                p,
            )
        };
        rule_packs::inspect_pack(id_or_path, &self.local_packs, &read_rel_file)
    }

    // --- Direct graph & navigation delegates ---

    pub fn find(&self, query: &str, kind: Option<&str>, limit: usize) -> Vec<SearchHit> {
        self.graph.find(query, kind, limit)
    }

    pub fn describe(&self, selector: &str) -> Option<NodeDescription> {
        self.graph.describe(selector)
    }

    pub fn uses(&self, selector: &str) -> Option<Vec<EdgeView>> {
        self.graph.uses(selector)
    }

    pub fn used_by(&self, selector: &str) -> Option<Vec<EdgeView>> {
        self.graph.used_by(selector)
    }

    /// What `selector` refers to directly, by file and symbol
    /// ([`CodeGraph::usages_in`]).
    pub fn usages_in(&self, selector: &str) -> Option<Usages> {
        self.graph.usages_in(selector)
    }

    /// What refers directly to `selector`, by file and symbol
    /// ([`CodeGraph::usages_of`]).
    pub fn usages_of(&self, selector: &str) -> Option<Usages> {
        self.graph.usages_of(selector)
    }

    pub fn trace(&self, from: &str, to: &str) -> Option<Vec<String>> {
        self.graph.trace(from, to)
    }

    pub fn impact(&self, selector: &str) -> Option<ImpactResult> {
        self.graph.impact(selector)
    }

    /// How the references in each language's files resolved, counted as
    /// [`CodeGraph::stats`] counts them all: the language with the most files
    /// first, then the one with more references resolved, then by name.
    pub fn resolution_by_language(&self) -> Vec<LanguageResolution> {
        let mut by_language: Vec<LanguageResolution> = Vec::new();
        for file in &self.graph.files {
            let language = self
                .languages
                .iter()
                .find(|language| language.id() == file.ir.language)
                .map_or(file.ir.language.clone(), |language| {
                    SmolStr::new_static(language.name())
                });
            let resolution = ResolutionStats::from_file(&file.ir, &file.ref_resolutions);
            if let Some(seen) = by_language
                .iter_mut()
                .find(|seen| seen.language == language)
            {
                seen.files += 1;
                seen.resolution.add(&resolution);
            } else {
                by_language.push(LanguageResolution {
                    language,
                    files: 1,
                    resolution,
                });
            }
        }
        let resolved = |r: &ResolutionStats| r.resolved_project + r.resolved_external;
        by_language.sort_by(|a, b| {
            (b.files, resolved(&b.resolution), &a.language).cmp(&(
                a.files,
                resolved(&a.resolution),
                &b.language,
            ))
        });
        by_language
    }

    // --- Analyses (behind `analyze` feature, enabled by default) ---

    #[cfg(feature = "analyze")]
    pub fn check(&self, mut opts: analyze::CheckOptions) -> Report {
        if let Some(th) = self.config.crap_threshold
            && (opts.crap_threshold - analyze::DEFAULT_CRAP_THRESHOLD).abs() < f64::EPSILON
        {
            opts.crap_threshold = th;
        }
        if !self.resolved_packs.is_empty() {
            let mut merged = self.resolved_packs.clone();
            if !opts.packs.is_empty() {
                if let Ok(extra) = rule_packs::expand_packs(opts.packs.clone()) {
                    merged.extend(extra);
                } else {
                    merged.extend(opts.packs);
                }
                rule_packs::dedup_named_rules(&mut merged);
            }
            opts.packs = merged;
        } else if !opts.packs.is_empty()
            && let Ok(extra) = rule_packs::expand_packs(opts.packs.clone())
        {
            opts.packs = extra;
        }
        analyze::run_checks(&self.graph, &opts)
    }

    #[cfg(feature = "analyze")]
    pub fn health(&self) -> Health {
        let liveness = analyze::compute_liveness(&self.graph, &self.resolved_packs);
        let unused = analyze::compute_unused_code(&self.graph, &liveness, &self.resolved_packs);
        analyze::compute_health(&self.graph, &unused)
    }

    #[cfg(feature = "analyze")]
    pub fn diff_git(
        &self,
        base_ref: &str,
        opts: analyze::CheckOptions,
    ) -> Result<DiffReport, KndoError> {
        let root = self.root_dir.as_deref().ok_or(KndoError::NoDiskRoot)?;
        let base_ws = Kndo::builder()
            .source(GitSource::tree(root, base_ref))
            .cache(self.cache_config.clone())
            .with_packs(self.explicit_packs.clone())
            .build()?;
        let base_report = base_ws.check(analyze::CheckOptions {
            checks: opts.checks.clone(),
            packs: opts.packs.clone(),
            custom_checks: Vec::new(),
            coverage: opts.coverage.clone(),
            crap_threshold: opts.crap_threshold,
        });
        let head_report = self.check(opts);
        Ok(analyze::diff_reports(&base_report, &head_report))
    }

    #[cfg(feature = "analyze")]
    pub fn save_baseline(&self, opts: analyze::CheckOptions) -> Result<PathBuf, KndoError> {
        let root = self.root_dir.as_deref().ok_or(KndoError::NoDiskRoot)?;
        let report = self.check(opts);
        let baseline = analyze::Baseline::from_report(&report);
        let dir = root.join(".kndo");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("baseline.json");
        let json = serde_json::to_string_pretty(&baseline)?;
        std::fs::write(&path, json)?;
        Ok(path)
    }

    #[cfg(feature = "analyze")]
    pub fn diff_baseline(&self, opts: analyze::CheckOptions) -> Result<DiffReport, KndoError> {
        let root = self.root_dir.as_deref().ok_or(KndoError::NoDiskRoot)?;
        let path = root.join(".kndo/baseline.json");
        let raw = std::fs::read(&path)?;
        let baseline: analyze::Baseline = serde_json::from_slice(&raw)?;
        let report = self.check(opts);
        Ok(analyze::diff_baseline(&baseline, &report))
    }

    /// Plan deterministic autofixes eligible under `opts` without modifying any files.
    #[cfg(feature = "analyze")]
    pub fn plan_fixes(&self, opts: &FixOptions) -> Result<Vec<Fix>, KndoError> {
        fix::plan_fixes(self, opts)
    }

    /// Plan deterministic autofixes eligible under `opts` for an already-computed `report`.
    #[cfg(feature = "analyze")]
    pub fn plan_fixes_for_report(
        &self,
        report: &Report,
        opts: &FixOptions,
    ) -> Result<Vec<Fix>, KndoError> {
        fix::plan_fixes_for_report(self, report, opts)
    }

    /// Sort the findings of `report` into piles by what they ask of a reader,
    /// given the `fixes` planned for them (see [`triage`]).
    #[cfg(feature = "analyze")]
    pub fn triage(&self, report: &Report, fixes: Vec<Fix>) -> Triage {
        let mut source_cache = std::collections::HashMap::new();
        let planned = fixes
            .into_iter()
            .map(|fix| PlannedFix {
                lines: fix::line_delta(self, &fix, &mut source_cache),
                fix,
            })
            .collect();
        Triage::new(report, planned)
    }

    /// Apply deterministic autofixes planned from one analysis (`dry_run = true` previews the
    /// unified diff without disk writes), each verified by the Tree-sitter syntax guard.
    #[cfg(feature = "analyze")]
    pub fn apply_fixes(&self, opts: &FixOptions, dry_run: bool) -> Result<FixOutcome, KndoError> {
        fix::apply_fixes(self, opts, dry_run)
    }

    /// Write `fixes`, planned from `findings`, each only with the fixes that
    /// remove what it depends on (see [`fix::apply_selected_fixes`]).
    #[cfg(feature = "analyze")]
    pub fn apply_selected_fixes(
        &self,
        findings: &[Finding],
        fixes: &[Fix],
        dry_run: bool,
    ) -> Result<FixOutcome, KndoError> {
        fix::apply_selected_fixes(self, findings, fixes, dry_run)
    }

    /// Preview the unified diff for one planned `Fix` without touching disk.
    #[cfg(feature = "analyze")]
    pub fn preview_single_fix(&self, f: &Fix) -> Result<String, KndoError> {
        fix::preview_single_fix(self, f)
    }

    /// Inspect one planned `Fix`, returning its primary before/after hunk,
    /// genuine syntax/manifest verification metadata, and unified diff.
    #[cfg(feature = "analyze")]
    pub fn inspect_fix(&self, f: &Fix) -> Result<FixPreview, KndoError> {
        fix::inspect_single_fix(self, f)
    }

    /// The syntax errors the grammar that reads `path` finds in the file as
    /// it stands now. `None` when no grammar reads the file or it cannot be
    /// read.
    #[cfg(feature = "analyze")]
    pub fn syntax_errors(&self, path: &ProjectPath) -> Option<SyntaxErrors> {
        let language = fix::language_for_path(self, path)?;
        let source = self.source.read_file(path).ok()?;
        Some(SyntaxErrors {
            language_id: language.id(),
            count: language.count_syntax_errors(path, &source)?,
        })
    }

    /// Validate raw bytes for a claimed manifest path using registered `ManifestReader`s.
    #[cfg(feature = "analyze")]
    pub fn validate_manifest_bytes(
        &self,
        path: &ProjectPath,
        content: &[u8],
    ) -> Option<Result<&'static str, String>> {
        fix::manifest_reader_for_path(self, path)?.validate_manifest(path, content)
    }

    /// Where the inline `kndo-ignore` comment that keeps `finding` goes, or
    /// why there is no line for one (see [`keep`]).
    #[cfg(feature = "analyze")]
    pub fn plan_keep(&self, finding: &Finding) -> Result<KeepPlan, KeepRefused> {
        keep::plan_keep(self, finding)
    }

    /// Write the comment `plan` describes, with `reason` after its check. The
    /// edited file is parsed again first, and nothing is written when it
    /// fails a check (see [`keep`]).
    #[cfg(feature = "analyze")]
    pub fn apply_keep(&self, plan: &KeepPlan, reason: &str) -> Result<(), KeepRefused> {
        keep::apply_keep(self, plan, reason)
    }

    /// Re-open this disk-backed workspace preserving cache config and rule packs.
    #[cfg(feature = "analyze")]
    pub fn reopen_after_edits(&self) -> Result<Workspace, KndoError> {
        let root = self.root_dir().ok_or(KndoError::NoDiskRoot)?;
        fix::rebuild_disk_workspace(root, self)
    }
}

/// Numeric rank for `Confidence` (`Certain > Probable > Possible`).
pub const fn confidence_rank(c: Confidence) -> u8 {
    match c {
        Confidence::Certain => 3,
        Confidence::Probable => 2,
        Confidence::Possible => 1,
    }
}

/// Numeric rank for `Severity` (`Error > Warning > Info`).
pub const fn severity_rank(s: Severity) -> u8 {
    match s {
        Severity::Error => 3,
        Severity::Warning => 2,
        Severity::Info => 1,
    }
}

/// Retain only findings meeting or exceeding `min` confidence, updating `report.counts`.
pub fn filter_report_by_confidence(report: &mut Report, min: Confidence) {
    let min_rank = confidence_rank(min);
    report
        .findings
        .retain(|f| confidence_rank(f.confidence) >= min_rank);
    recompute_counts(report);
}

/// Retain only findings touching one of `paths`, updating `report.counts`.
pub fn filter_report_by_paths(report: &mut Report, paths: &std::collections::HashSet<ProjectPath>) {
    report.findings.retain(|f| match &f.subject {
        Subject::Cycle { files } => files.iter().any(|p| paths.contains(p)),
        Subject::Dir { path: dir } => {
            let ds = dir.as_str();
            ds.is_empty()
                || paths.iter().any(|p| {
                    let ps = p.as_str();
                    ps == ds || (ps.starts_with(ds) && ps.as_bytes().get(ds.len()) == Some(&b'/'))
                })
        }
        other => other.path().is_some_and(|p| paths.contains(p)),
    });
    recompute_counts(report);
}

fn recompute_counts(report: &mut Report) {
    report.counts.clear();
    for f in &report.findings {
        *report.counts.entry(f.check).or_insert(0) += 1;
    }
}

/// Whether `findings` breaches an optional minimum failure severity threshold.
pub fn should_fail_findings(findings: &[Finding], fail_on: Option<Severity>) -> bool {
    let Some(threshold) = fail_on else {
        return false;
    };
    let min_rank = severity_rank(threshold);
    findings
        .iter()
        .any(|f| severity_rank(f.severity) >= min_rank)
}

/// List project-relative files modified since `since_ref` (committed diff + dirty working tree).
pub fn git_changed_files(
    repo_root: &std::path::Path,
    since_ref: &str,
) -> Result<std::collections::HashSet<ProjectPath>, KndoError> {
    let mut out = std::collections::HashSet::new();

    // Committed changes between `since_ref` and HEAD (`...` merge-base first, fallback to `..`).
    let triple = format!("{since_ref}...HEAD");
    let diff = std::process::Command::new("git")
        .args(["diff", "--name-only", &triple])
        .current_dir(repo_root)
        .output()?;
    let diff = if diff.status.success() {
        diff
    } else {
        let double = format!("{since_ref}..HEAD");
        std::process::Command::new("git")
            .args(["diff", "--name-only", &double])
            .current_dir(repo_root)
            .output()?
    };
    if !diff.status.success() {
        let stderr = String::from_utf8_lossy(&diff.stderr);
        return Err(KndoError::Graph(GraphError::Git {
            message: format!("git diff against `{since_ref}` failed: {}", stderr.trim()),
        }));
    }
    for line in String::from_utf8_lossy(&diff.stdout).lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            out.insert(ProjectPath::new(trimmed));
        }
    }

    // Working-tree modified, staged, and untracked files.
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain", "-uall"])
        .current_dir(repo_root)
        .output()?;
    if status.status.success() {
        for line in String::from_utf8_lossy(&status.stdout).lines() {
            if line.len() > 3 {
                let raw = line[3..].trim();
                let target = raw.rsplit(" -> ").next().unwrap_or(raw);
                let unquoted = target.trim_matches('"');
                if !unquoted.is_empty() {
                    out.insert(ProjectPath::new(unquoted));
                }
            }
        }
    }

    Ok(out)
}
