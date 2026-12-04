//! Embeddable static code-intelligence and waste-analysis library.
//!
//! Installable by any Rust project (`cargo add kndo`) with feature-gated languages
//! (`lang-go`, `lang-ts`, ...) and optional `analyze` suite. Both `kndo-cli` and
//! `kndo-mcp` are thin frontends over this exact API.

pub mod config;
#[cfg(feature = "analyze")]
pub mod fix;
pub mod format;

pub use config::{ProjectConfig, parse_rule_pack};
#[cfg(feature = "analyze")]
pub use fix::{FixOptions, FixPreview, FixVerification};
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
        let (graph, languages, manifest_readers) =
            GraphBuilder::new(source.as_ref(), languages, manifest_readers)
                .with_cache(self.cache)
                .build_with_parts()?;

        Ok(Workspace {
            root_dir,
            source,
            languages,
            manifest_readers,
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
/// and analyses (`check`, `health`, `diff_git`, `diff_baseline`, `plan_fixes`, `apply_fixes`)
/// from one single graph.
pub struct Workspace {
    root_dir: Option<PathBuf>,
    #[cfg_attr(not(feature = "analyze"), allow(dead_code))]
    pub(crate) source: Box<dyn FileSource>,
    #[cfg_attr(not(feature = "analyze"), allow(dead_code))]
    pub(crate) languages: Vec<Box<dyn Language>>,
    #[cfg_attr(not(feature = "analyze"), allow(dead_code))]
    pub(crate) manifest_readers: Vec<Box<dyn ManifestReader>>,
    config: ProjectConfig,
    #[cfg_attr(not(feature = "analyze"), allow(dead_code))]
    pub(crate) cache_config: CacheConfig,
    #[cfg_attr(not(feature = "analyze"), allow(dead_code))]
    pub(crate) rule_packs: Vec<RulePack>,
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

    /// Evaluate all built-in framework presets against this workspace's manifests,
    /// tool invocations, and external imports, returning signals with detection rationales.
    pub fn detect_preset_signals(&self) -> Vec<rule_packs::PresetSignal> {
        let mut external_imports = std::collections::HashSet::new();
        for f in &self.graph.files {
            for res in &f.import_resolutions {
                if let ImportResolution::ExternalPackage(pkg) = res {
                    external_imports.insert(pkg.clone());
                }
            }
        }
        rule_packs::detect_preset_signals(&self.graph.units, &external_imports)
    }

    /// Auto-detect recommended built-in framework presets from this workspace's
    /// manifests, tool invocations, and external imports.
    pub fn detect_presets(&self) -> Vec<&'static str> {
        let mut external_imports = std::collections::HashSet::new();
        for f in &self.graph.files {
            for res in &f.import_resolutions {
                if let ImportResolution::ExternalPackage(pkg) = res {
                    external_imports.insert(pkg.clone());
                }
            }
        }
        rule_packs::detect_recommended_presets(&self.graph.units, &external_imports)
    }

    /// Return deduplicated effective framework preset/pack names active for this workspace.
    pub fn effective_preset_names(&self) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        if self.config.auto_presets {
            for preset in self.detect_presets() {
                if seen.insert(preset.to_ascii_lowercase()) {
                    out.push(preset.to_string());
                }
            }
        }
        for preset in &self.config.presets {
            if seen.insert(preset.to_ascii_lowercase()) {
                out.push(preset.clone());
            }
        }
        for pack in &self.rule_packs {
            if seen.insert(pack.name.to_ascii_lowercase()) {
                out.push(pack.name.to_string());
            }
        }
        for pack in &self.config.rules {
            if seen.insert(pack.name.to_ascii_lowercase()) {
                out.push(pack.name.to_string());
            }
        }
        out
    }

    #[cfg(feature = "analyze")]
    fn effective_rule_packs(&self, extra: Vec<RulePack>) -> Vec<RulePack> {
        let mut packs = Vec::new();
        if self.config.auto_presets {
            for preset in self.detect_presets() {
                if let Some(pack) = rule_packs::by_name(preset) {
                    packs.push(pack);
                }
            }
        }
        for preset in &self.config.presets {
            if let Some(pack) = rule_packs::by_name(preset) {
                packs.push(pack);
            }
        }
        packs.extend(self.rule_packs.iter().cloned());
        packs.extend(self.config.rules.iter().cloned());
        packs.extend(extra);
        rule_packs::expand_packs(packs)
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
        opts.rule_packs = self.effective_rule_packs(opts.rule_packs);
        analyze::run_checks(&self.graph, &opts)
    }

    #[cfg(feature = "analyze")]
    pub fn health(&self) -> Health {
        let packs = self.effective_rule_packs(Vec::new());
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

    /// Apply deterministic autofixes (`dry_run = true` previews unified diff without disk writes).
    /// Supports fixed-point `--cascade` cleanup and Tree-sitter post-edit syntax verification.
    #[cfg(feature = "analyze")]
    pub fn apply_fixes(&self, opts: &FixOptions, dry_run: bool) -> Result<FixOutcome, KndoError> {
        fix::apply_fixes(self, opts, dry_run)
    }

    /// Apply a caller-selected subset of planned `Fix`es (used by interactive confirmation flows).
    #[cfg(feature = "analyze")]
    pub fn apply_selected_fixes(
        &self,
        fixes: &[Fix],
        dry_run: bool,
    ) -> Result<FixOutcome, KndoError> {
        fix::apply_selected_fixes(self, fixes, dry_run)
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

    /// Validate raw bytes for a claimed manifest path using registered `ManifestReader`s.
    #[cfg(feature = "analyze")]
    pub fn validate_manifest_bytes(
        &self,
        path: &ProjectPath,
        content: &[u8],
    ) -> Option<Result<&'static str, String>> {
        fix::manifest_reader_for_path(self, path)?.validate_manifest(path, content)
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
