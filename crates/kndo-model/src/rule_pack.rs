//! Declarative `RulePack` data model (project knowledge, graph assertions, and
//! overrides). Pure data only — zero IO, zero scripting.

use crate::finding::{Check, RuleEffect, RuleTrigger, Severity};
use crate::ir::{FileRole, SymbolKind, Visibility};
use crate::manifest::{DepScope, UnitKind, WorkspaceDepPolicy};
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;
use std::collections::BTreeMap;

/// Declarative rule pack (project knowledge, graph assertions, and overrides).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RulePack {
    #[serde(default)]
    pub pack: PackMeta,
    // Project knowledge
    #[serde(default)]
    pub workspace: WorkspaceRules,
    #[serde(default)]
    pub runtime: RuntimeRules,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub configs: Vec<ConfigRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub implied_deps: Vec<ImpliedDepRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub liveness: Vec<LivenessRule>,
    // Graph assertions
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boundaries: Vec<BoundaryRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub metrics: Vec<MetricRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patterns: Vec<PatternRule>,
    // Overrides
    #[serde(default)]
    pub overrides: OverrideRules,
    /// Optional filesystem path where this pack was loaded from (runtime metadata only).
    #[serde(skip)]
    pub source_path: Option<std::path::PathBuf>,
}

impl RulePack {
    /// Attach the filesystem path this pack was loaded from so relative `extends`
    /// entries resolve from its parent directory.
    pub fn with_source_path(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        let p = path.into();
        self.source_path = Some(std::fs::canonicalize(&p).unwrap_or(p));
        self
    }
}

impl PartialEq for RulePack {
    fn eq(&self, other: &Self) -> bool {
        self.pack == other.pack
            && self.workspace == other.workspace
            && self.runtime == other.runtime
            && self.files == other.files
            && self.configs == other.configs
            && self.implied_deps == other.implied_deps
            && self.liveness == other.liveness
            && self.boundaries == other.boundaries
            && self.metrics == other.metrics
            && self.patterns == other.patterns
            && self.overrides == other.overrides
    }
}

impl Eq for RulePack {}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PackMeta {
    #[serde(default)]
    pub id: SmolStr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<SmolStr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<SmolStr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ecosystem: Option<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extends: Vec<PackExtend>,
    /// Optional rule/section allowlist when extending or loading a pack.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub only: Vec<SmolStr>,
    /// Rule IDs disabled by this pack (child overrides parent).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disable: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detect: Option<DetectSpec>,
}

/// Parent reference in `pack.extends` (string ID/path or structured selective ref).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum PackExtend {
    Id(SmolStr),
    Filtered {
        #[serde(alias = "pack", alias = "path")]
        target: SmolStr,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        only: Vec<SmolStr>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        disable: Vec<SmolStr>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum DetectSpec {
    Keyword(DetectKeyword),
    Predicates(DetectPredicates),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum DetectKeyword {
    FromExtends,
    Always,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DetectPredicates {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub any_dependencies: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub all_dependencies: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub any_files: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub any_imports: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub any_markers: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub any_ecosystems: Vec<SmolStr>,
}

// --- Project Knowledge ---

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkspaceRules {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config_files: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub member_paths: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dep_policy: Option<WorkspaceDepPolicy>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore_dirs: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entry_globs: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subpackage_kinds: Vec<SubpackageKindRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SubpackageKindRule {
    pub pattern: SmolStr,
    pub kind: UnitKind,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RuntimeRules {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub builtin_types: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub builtin_values: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stdlib_modules: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stdlib_prefixes: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub universal_members: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore_dirs: Vec<SmolStr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FileRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<SmolStr>,
    pub pattern: SmolStr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<FileRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<RuleEffect>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ConfigRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<SmolStr>,
    pub files: Vec<SmolStr>,
    pub extractor: ConfigExtractorKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<SmolStr>,
    #[serde(default)]
    pub emit: ConfigEmitKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emit_value: Option<SmolStr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<FileRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<DepScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strip_prefix: Option<SmolStr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_prefix: Option<SmolStr>,
    #[serde(default)]
    pub normalize_import_separators: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ConfigExtractorKind {
    #[serde(alias = "json", alias = "jsonc", alias = "jsonc-path")]
    JsonPath,
    #[serde(alias = "yaml")]
    YamlPath,
    #[serde(alias = "toml")]
    TomlPath,
    #[serde(alias = "css_at_rule")]
    CssAtRule,
    #[serde(alias = "source_imports_and_strings")]
    SourceImportsAndStrings,
    #[serde(alias = "line_list")]
    LineList,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ConfigEmitKind {
    #[default]
    ToolInvocation,
    LaunchedFile,
    PathAlias,
    Dependency,
    Entry,
    FileRole,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ImpliedDepRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<SmolStr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when_dep: Option<SmolStr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when_file: Option<SmolStr>,
    pub implies: Vec<SmolStr>,
    #[serde(default = "default_true")]
    pub satisfies_unused: bool,
    #[serde(default)]
    pub satisfies_undeclared: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LivenessRule {
    pub id: SmolStr,
    pub trigger: RuleTrigger,
    pub effect: RuleEffect,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<FileRole>,
}

impl LivenessRule {
    pub fn new(id: impl Into<SmolStr>, trigger: RuleTrigger, effect: RuleEffect) -> Self {
        Self {
            id: id.into(),
            trigger,
            effect,
            roles: Vec::new(),
        }
    }
}

// --- Graph Assertions ---

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BoundaryRule {
    pub id: SmolStr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<SmolStr>,
    #[serde(default = "default_warning")]
    pub severity: Severity,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub from: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forbid_imports_to: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_only_imports_to: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forbid_packages: Vec<SmolStr>,
    #[serde(default)]
    pub public_entries_only: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<FileRole>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum MetricTarget {
    File,
    Dir,
    Symbol,
    Unit,
    Repo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum MetricMeasure {
    FanOut,
    FanIn,
    BlastRadius,
    Cyclomatic,
    ParamCount,
    UnitDeps,
    FileCount,
    Count,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MetricRule {
    pub id: SmolStr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<SmolStr>,
    #[serde(default = "default_warning")]
    pub severity: Severity,
    pub target: MetricTarget,
    pub measure: MetricMeasure,
    pub max: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<FileRole>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PatternRule {
    pub id: SmolStr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<SmolStr>,
    #[serde(default = "default_warning")]
    pub severity: Severity,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<FileRole>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forbid_calls: Vec<CallMatcher>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_symbol: Option<SymbolMatcher>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require: Option<SymbolRequirement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forbid_extensions: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_name_len: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum CallMatcher {
    Name(SmolStr),
    Marked { marker: SmolStr },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SymbolMatcher {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<SymbolKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<SmolStr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marker: Option<SmolStr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<Visibility>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherits_from: Option<SmolStr>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SymbolRequirement {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<Visibility>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_params: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marker: Option<SmolStr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_type: Option<SmolStr>,
}

// --- Overrides ---

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OverrideRules {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disable_checks: Vec<Check>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disable_rules: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub severity: BTreeMap<SmolStr, Severity>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exempt_paths: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exempt_symbols: Vec<SmolStr>,
}

fn default_true() -> bool {
    true
}

fn default_warning() -> Severity {
    Severity::Warning
}
