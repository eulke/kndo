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
    /// Ambient type declarations that supply compile-time types without explicit imports.
    Ambient,
}

/// External API surface exposed by a compilation unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ApiSurface {
    /// Internal/private unit whose exports are not externally consumed.
    #[default]
    Private,
    /// Only exports reachable from the unit's explicit `entries` are published surface.
    EntriesOnly,
    /// Every exported non-test declaration in the unit is published surface.
    AllExports,
}

impl ApiSurface {
    pub const fn is_published(self) -> bool {
        !matches!(self, Self::Private)
    }
}

/// Priority role of the manifest that declared a compilation unit.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ManifestRole {
    /// Supplemental dependency list, outranked by co-located primary manifests.
    Supplemental,
    /// Primary project manifest.
    #[default]
    Primary,
}

/// How dependencies declared in ancestor workspace units interact with child units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum WorkspaceDepPolicy {
    /// Each unit must declare its own dependencies strictly.
    #[default]
    StrictPerUnit,
    /// Child units inherit hoisted `Dev`/`Ambient` dependencies from ancestor units in the same ecosystem.
    InheritRootDevDeps,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DependencySpec {
    /// Canonical package name.
    pub name: SmolStr,
    /// Import aliases when the imported module name differs from the manifest package name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub import_names: Vec<SmolStr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<SmolStr>,
    pub scope: DepScope,
    /// True if this dependency points to another unit inside the same repository/workspace.
    #[serde(default)]
    pub is_workspace_local: bool,
}

impl DependencySpec {
    /// Whether an imported external package identifier is satisfied by this dependency,
    /// honoring an optional ecosystem subpackage separator (e.g. `'/'` or `'.'`).
    pub fn matches_import(&self, imported: &str, subpackage_sep: Option<char>) -> bool {
        if self.name == imported || self.import_names.iter().any(|n| n == imported) {
            return true;
        }
        if let Some(sep) = subpackage_sep {
            if let Some(rest) = imported.strip_prefix(self.name.as_str())
                && rest.starts_with(sep)
            {
                return true;
            }
            for alias in &self.import_names {
                if let Some(rest) = imported.strip_prefix(alias.as_str())
                    && rest.starts_with(sep)
                {
                    return true;
                }
            }
        }
        false
    }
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
    /// External API surface exposed by this unit.
    #[serde(default)]
    pub surface: ApiSurface,
    /// Separator used when an imported subpackage belongs to a parent dependency (e.g. `'/'` or `'.'`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subpackage_separator: Option<char>,
    /// Module/import path prefix for ecosystems with module-rooted imports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module_path: Option<SmolStr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<DependencySpec>,
    /// External packages/CLIs invoked outside code imports (e.g. `package.json#scripts`,
    /// `pyproject.toml [tool.*]`, `tsconfig#extends`, feature-gated `dep:*`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_invocations: Vec<SmolStr>,
    /// Unit names allowed to access this unit's internal/unit-scoped symbols.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub friends: Vec<SmolStr>,
    /// Priority role of the manifest that declared this unit.
    #[serde(default)]
    pub role: ManifestRole,
    /// Policy governing workspace-hoisted dev/ambient dependencies.
    #[serde(default)]
    pub dep_policy: WorkspaceDepPolicy,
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
    /// External packages/CLIs invoked by standalone config files (dir, package/tool name),
    /// attached by `GraphBuilder` to the owning unit(s).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_invocations: Vec<(ProjectPath, SmolStr)>,
    /// Workspace member glob patterns declared by an aggregator manifest.
    pub workspace_members: Vec<SmolStr>,
    pub incomplete: Vec<ManifestIncomplete>,
}
