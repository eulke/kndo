use crate::id::ProjectPath;
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum UnitKind {
    Library,
    Executable,
    Test,
    Bench,
    Example,
    Tooling,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum DepScope {
    Runtime,
    Dev,
    Build,
    Optional,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DependencySpec {
    /// Canonical package name (e.g. `serde`, `@scope/pkg`, `github.com/stretchr/testify`).
    pub name: SmolStr,
    /// Import aliases when the imported module name differs from package name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub import_names: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<SmolStr>,
    pub scope: DepScope,
    /// True if this dependency points to another unit inside the same repository/workspace.
    #[serde(default)]
    pub is_workspace_local: bool,
}

/// Path rewrite rule declared by a manifest (`tsconfig.json` paths, `go.mod` replace, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PathAlias {
    /// Prefix to match (e.g. `@/` or `github.com/foo/bar`).
    pub prefix: SmolStr,
    /// Candidate target directories relative to the project root.
    pub targets: Vec<ProjectPath>,
}

/// One compilation/packaging unit declared by a manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UnitSpec {
    pub name: SmolStr,
    pub ecosystem: SmolStr,
    pub kind: UnitKind,
    /// Directory containing the declaring manifest.
    pub root_dir: ProjectPath,
    /// Source directories belonging to this unit (defaults to `[root_dir]` if empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_roots: Vec<ProjectPath>,
    /// Excluded path prefixes / globs relative to `root_dir`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excludes: Vec<SmolStr>,
    /// Entrypoint files (`main`, `bin`, `exports` targets).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<ProjectPath>,
    /// Whether this unit's exported surface is consumed externally (`!private`, `publish != false`).
    pub published: bool,
    /// Module/import path prefix (e.g. Go module path `github.com/gin-gonic/gin`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module_path: Option<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<DependencySpec>,
    /// Unit names allowed to access this unit's internal/unit-scoped symbols.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub friends: Vec<SmolStr>,
}

/// Reason a manifest could not be read completely (triggers typed abstention on dep checks).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ManifestIncomplete {
    pub manifest: ProjectPath,
    pub reason: SmolStr,
}

/// Uniform output of any ecosystem `ManifestReader`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ManifestData {
    pub units: Vec<UnitSpec>,
    pub path_aliases: Vec<PathAlias>,
    /// Extra root files launched by scripts/CI (e.g. package.json scripts, GitHub Actions).
    pub launched_files: Vec<ProjectPath>,
    /// Workspace member glob patterns declared by an aggregator manifest.
    pub workspace_members: Vec<SmolStr>,
    pub incomplete: Vec<ManifestIncomplete>,
}
