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

/// Fix that was planned but not written, and why: an overlap, a syntax-guard
/// rejection, a fix it depends on that is not written, or a removal written
/// in the same call that takes its code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkippedFix {
    pub finding_id: FindingId,
    pub title: String,
    pub reason: String,
}

/// Result of planning or applying fixes across one or more cascade iterations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FixOutcome {
    pub dry_run: bool,
    pub iterations: u32,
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

impl FixOutcome {
    /// Merges `round`, the outcome of cascade iteration `iteration` written
    /// after this one: its fixes, its skips, the files it touched (a file it
    /// deleted is no longer counted as modified) and its diff. A round that
    /// wrote nothing adds only its skips and leaves `iterations` alone.
    /// Returns whether the round wrote anything, so a cascade knows to stop.
    pub fn merge_round(&mut self, round: FixOutcome, iteration: u32) -> bool {
        self.skipped.extend(round.skipped);
        self.covered.extend(round.covered);
        if round.applied.is_empty() {
            return false;
        }
        self.iterations = iteration;
        self.applied.extend(round.applied);
        let mut modified: std::collections::BTreeSet<ProjectPath> =
            self.files_modified.drain(..).collect();
        let mut deleted: std::collections::BTreeSet<ProjectPath> =
            self.files_deleted.drain(..).collect();
        modified.extend(round.files_modified);
        for path in round.files_deleted {
            modified.remove(&path);
            deleted.insert(path);
        }
        self.files_modified = modified.into_iter().collect();
        self.files_deleted = deleted.into_iter().collect();
        if !round.unified_diff.is_empty() {
            if !self.unified_diff.is_empty() && !self.unified_diff.ends_with('\n') {
                self.unified_diff.push('\n');
            }
            self.unified_diff.push_str(&round.unified_diff);
        }
        true
    }
}
