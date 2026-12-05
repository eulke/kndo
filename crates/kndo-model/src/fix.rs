//! Pure, serializable autofix model shared across `kndo-syntax`, `kndo`, `kndo-cli`, and `kndo-mcp`.
//!
//! Zero IO and zero language coupling.

use crate::finding::{Check, FindingId};
use crate::id::{ProjectPath, Span};
use serde::{Deserialize, Serialize};

/// Safety classification of a deterministic autofix (modeled after ruff / biome / clippy).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum FixSafety {
    /// Guaranteed not to alter observable program behavior under static semantics.
    Safe,
    /// Deterministic edit that may affect reflection, dynamic loading, or symbol naming;
    /// requires explicit opt-in (`--unsafe`).
    Unsafe,
}

impl FixSafety {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Safe => "safe",
            Self::Unsafe => "unsafe",
        }
    }
}

/// One byte-span replacement inside a project-relative file.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TextEdit {
    pub path: ProjectPath,
    pub span: Span,
    pub replacement: String,
}

/// Atomic file operation inside a `Fix`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum FileOp {
    Edit(TextEdit),
    DeleteFile { path: ProjectPath },
}

impl FileOp {
    pub fn path(&self) -> &ProjectPath {
        match self {
            Self::Edit(e) => &e.path,
            Self::DeleteFile { path } => path,
        }
    }
}

/// One deterministic remediation proposed for a specific `Finding`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Fix {
    pub finding_id: FindingId,
    pub check: Check,
    pub title: String,
    pub safety: FixSafety,
    pub ops: Vec<FileOp>,
}

/// Why kndo plans no fix for a finding.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum NoFix {
    /// It is not certain enough to edit: kndo removes code or narrows an
    /// export only when it is certain nothing else reaches it.
    Uncertain,
    /// Imports in these files, in code that stays, still name what its fix
    /// would remove or narrow.
    UsedImports { importers: Vec<ProjectPath> },
    /// A finding it depends on has no fix to write with it.
    MissingDependency,
    /// Its fix deletes a file, and the plan deletes none.
    KeepsFiles,
    /// kndo has no edit for it.
    NoEdit,
    /// Other findings resolve it (`Finding::resolved_by`): their fixes end
    /// it, so it gets none of its own.
    Resolved,
}

/// Why a planned fix was not written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum SkipKind {
    /// It overlaps an edit written in the same call, or the syntax guard
    /// rejects it once joined with a removal it overlaps: the next run,
    /// which reads the edited file, can write it.
    Overlap,
    /// A finding it depends on keeps its code: no fix written removes it.
    MissingDependency,
    /// The syntax or manifest guard rejects the file it leaves.
    SyntaxGuard,
    /// A path it writes is unsafe, a symlink, or outside the project.
    UnsafePath,
    /// A file it edits could not be read.
    Unreadable,
    /// Its edits do not fit the file: a span out of bounds or off a
    /// character boundary, or two of its edits overlap.
    InvalidEdit,
    /// It sits in code a removal written in the same call takes, so its
    /// finding goes with that code.
    Covered,
}

/// Fix that was planned but not written: what kind of reason, and the
/// reason said for a reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkippedFix {
    pub finding_id: FindingId,
    pub title: String,
    pub kind: SkipKind,
    pub reason: String,
}

/// Result of planning or applying fixes: what was written, skipped, or
/// covered by a removal written with it, the files touched, and the diff.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FixOutcome {
    pub dry_run: bool,
    pub applied: Vec<Fix>,
    pub skipped: Vec<SkippedFix>,
    /// Fixes not written because a removal written with them takes their
    /// code, so their findings go with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub covered: Vec<SkippedFix>,
    pub files_modified: Vec<ProjectPath>,
    pub files_deleted: Vec<ProjectPath>,
    pub unified_diff: String,
}
