//! Embeddable static code-intelligence and waste-analysis library.
//!
//! Installable by any Rust project (`cargo add kndo`) with feature-gated languages
//! (`lang-go`, `lang-ts`, ...) and optional `analyze` suite. Both `kndo-cli` and
//! `kndo-mcp` are thin frontends over this exact API.

pub mod config;
pub mod format;

pub use config::{parse_rule_pack, ProjectConfig};
#[cfg(feature = "analyze")]
pub use kndo_analyze as analyze;
pub use kndo_graph::{
    CacheConfig, CacheKey, CacheStats, CachedFile, CodeGraph, DiskIrCache, DiskSource, EdgeView,
    FileSource, GitSource, GraphBuilder, GraphError, ImpactResult, IrCache, MemoryIrCache,
    MemorySource, NodeDescription, NodeRef, SearchHit,
};
pub use kndo_languages::rule_packs;
pub use kndo_model::*;
pub use kndo_syntax::{Language, ManifestReader};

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
}

/// Load a standalone `.toml` or `.json` `RulePack` file from disk.
pub fn load_rule_pack(path: impl AsRef<std::path::Path>) -> Result<RulePack, KndoError> {
    let p = path.as_ref();
    let text = std::fs::read_to_string(p)?;
    parse_rule_pack(&text, &p.display().to_string()).map_err(KndoError::Config)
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
    pub fn from_memory<P, B>(entries: impl IntoIterator<Item = (P, B)>) -> Result<Workspace, KndoError>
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
    #[cfg_attr(not(feature = "analyze"), allow(dead_code))]
    rule_packs: Vec<RulePack>,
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

    /// Register a declarative framework `RulePack`.
    pub fn with_rule_pack(mut self, pack: RulePack) -> Self {
        self.rule_packs.push(pack);
        self
    }

    pub fn build(self) -> Result<Workspace, KndoError> {
        let source = self.source.ok_or_else(|| {
            KndoError::Config("WorkspaceBuilder requires a FileSource (call `.source(...)`)".into())
        })?;

        // Read `kndo.toml` through the exact same FileSource so disk/git/memory behave identically!
        let config = match source.read_file(&ProjectPath::new("kndo.toml")) {
            Ok(bytes) => {
                let text = std::str::from_utf8(&bytes)
                    .map_err(|e| KndoError::Config(format!("invalid UTF-8: {e}")))?;
                toml::from_str::<ProjectConfig>(text)
                    .map_err(|e| KndoError::Config(e.to_string()))?
            }
            Err(_) => ProjectConfig::default(),
        };

        let mut rule_packs = self.rule_packs;
        let root_dir = source.root_dir().map(PathBuf::from);

        // Load external `pack_files` declared in `kndo.toml` (via FileSource first, with
        // disk fallback so packs inside ignored dirs like `node_modules/` resolve cleanly).
        for pack_ref in &config.pack_files {
            let clean_ref = pack_ref.trim_start_matches("./");
            let bytes = match source.read_file(&ProjectPath::new(clean_ref)) {
                Ok(b) => b,
                Err(_) => {
                    if let Some(ref root) = root_dir {
                        std::fs::read(root.join(pack_ref)).map_err(|e| {
                            KndoError::Config(format!("failed to read rule pack `{pack_ref}`: {e}"))
                        })?
                    } else {
                        return Err(KndoError::Config(format!(
                            "rule pack `{pack_ref}` not found in FileSource"
                        )));
                    }
                }
            };
            let text = std::str::from_utf8(&bytes)
                .map_err(|e| KndoError::Config(format!("invalid UTF-8 in `{pack_ref}`: {e}")))?;
            let pack = parse_rule_pack(text, pack_ref).map_err(KndoError::Config)?;
            rule_packs.push(pack);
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
        let graph = GraphBuilder::new(source.as_ref(), languages, manifest_readers)
            .with_cache(self.cache)
            .build()?;

        Ok(Workspace {
            root_dir,
            config,
            cache_config,
            rule_packs,
            graph,
        })
    }
}

/// An analyzed project workspace holding its resolved `CodeGraph` and configuration.
///
/// Serves both navigation queries (`find`, `describe`, `uses`, `used_by`, `trace`, `impact`)
/// and analyses (`check`, `health`, `diff_git`, `diff_baseline`) from one single graph.
pub struct Workspace {
    root_dir: Option<PathBuf>,
    config: ProjectConfig,
    #[cfg_attr(not(feature = "analyze"), allow(dead_code))]
    cache_config: CacheConfig,
    #[cfg_attr(not(feature = "analyze"), allow(dead_code))]
    rule_packs: Vec<RulePack>,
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

    pub fn trace(&self, from: &str, to: &str) -> Option<Vec<String>> {
        self.graph.trace(from, to)
    }

    pub fn impact(&self, selector: &str) -> Option<ImpactResult> {
        self.graph.impact(selector)
    }

    // --- Analyses (behind `analyze` feature, enabled by default) ---

    #[cfg(feature = "analyze")]
    pub fn check(&self, mut opts: analyze::CheckOptions) -> Report {
        if !self.config.checks.disabled.is_empty() {
            for c in &self.config.checks.disabled {
                opts.checks.remove(c);
            }
        }
        if let Some(th) = self.config.checks.crap_threshold
            && (opts.crap_threshold - analyze::DEFAULT_CRAP_THRESHOLD).abs() < f64::EPSILON
        {
            opts.crap_threshold = th;
        }
        for preset in &self.config.presets {
            if let Some(pack) = rule_packs::by_name(preset) {
                opts.rule_packs.push(pack);
            }
        }
        for pack in &self.rule_packs {
            opts.rule_packs.push(pack.clone());
        }
        for pack in &self.config.rules {
            opts.rule_packs.push(pack.clone());
        }
        analyze::run_checks(&self.graph, &opts)
    }

    #[cfg(feature = "analyze")]
    pub fn health(&self) -> Health {
        let mut packs = Vec::new();
        for preset in &self.config.presets {
            if let Some(pack) = rule_packs::by_name(preset) {
                packs.push(pack);
            }
        }
        packs.extend(self.rule_packs.iter().cloned());
        packs.extend(self.config.rules.iter().cloned());
        let liveness = analyze::compute_liveness(&self.graph, &packs);
        analyze::compute_health(&self.graph, &liveness)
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
            .build()?;
        let base_report = base_ws.check(analyze::CheckOptions {
            checks: opts.checks.clone(),
            rule_packs: opts.rule_packs.clone(),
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
}
