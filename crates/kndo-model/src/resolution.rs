use crate::id::{FileId, SymbolId};
use crate::ir::FileIR;
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use smol_str::SmolStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum AmbiguityReason {
    /// Receiver expression had no written or derivable type (e.g. untyped JS/Python parameter).
    UntypedReceiver,
    /// Receiver came from calling an external/stdlib function whose return type isn't in project source.
    ExternalGenericReturn,
    /// Multiple build variants declare the same symbol (e.g. `//go:build` files).
    BuildVariants,
    /// Overload set could not be narrowed by arity alone.
    OverloadAmbiguous,
    /// Dynamic property access or computed name.
    DynamicAccess,
    /// Unresolved bare name in a file with glob imports or parse errors.
    UnresolvedName,
}

/// Explicit three-way outcome of resolving any reference in the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Resolution {
    /// Resolved to exact declaration(s) inside this project.
    Project(SmallVec<[SymbolId; 1]>),
    /// Proven to live outside the project (stdlib, external dependency, language builtin).
    External,
    /// Could not be resolved to a single target from syntax alone.
    Ambiguous {
        reason: AmbiguityReason,
        candidates: SmallVec<[SymbolId; 2]>,
    },
}

impl Resolution {
    pub fn one(id: SymbolId) -> Self {
        let mut v = SmallVec::new();
        v.push(id);
        Self::Project(v)
    }

    pub fn is_project(&self) -> bool {
        matches!(self, Self::Project(v) if !v.is_empty())
    }

    pub fn is_external(&self) -> bool {
        matches!(self, Self::External)
    }

    pub fn is_ambiguous(&self) -> bool {
        matches!(self, Self::Ambiguous { .. })
    }
}

/// Resolution outcome of one import statement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ImportResolution {
    /// Resolves to one or more files in the project (e.g. a TS file or a Go package directory).
    Files(SmallVec<[FileId; 1]>),
    /// Resolves to an existing non-code project asset (`.json`, `.css`, `.svg`, etc.).
    Asset,
    /// Resolves to an external package dependency (canonical package name).
    ExternalPackage(SmolStr),
    /// Resolves to the language's standard library.
    Stdlib,
    /// Could not be resolved to a file, asset, stdlib, or known package format.
    Unresolved,
}

/// Aggregate resolution accuracy telemetry reported alongside every graph & report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ResolutionStats {
    pub locals_discarded: u64,
    pub resolved_project: u64,
    pub resolved_external: u64,
    pub ambiguous: u64,
    pub unread_spans: u64,
}

impl ResolutionStats {
    /// What one file adds to the totals: nothing for a generated file; else
    /// the locals it discarded, the spans it could not read, and each of its
    /// `references` by how it resolved.
    pub fn from_file(ir: &FileIR, references: &[Resolution]) -> Self {
        let mut stats = Self::default();
        if ir.role.is_generated() {
            return stats;
        }
        stats.locals_discarded = ir.locals_discarded as u64;
        stats.unread_spans = ir.unread.len() as u64;
        for resolution in references {
            match resolution {
                Resolution::Project(_) => stats.resolved_project += 1,
                Resolution::External => stats.resolved_external += 1,
                Resolution::Ambiguous { .. } => stats.ambiguous += 1,
            }
        }
        stats
    }

    /// Adds `other` into these totals.
    pub fn add(&mut self, other: &Self) {
        self.locals_discarded += other.locals_discarded;
        self.resolved_project += other.resolved_project;
        self.resolved_external += other.resolved_external;
        self.ambiguous += other.ambiguous;
        self.unread_spans += other.unread_spans;
    }

    pub fn total_cross_file(&self) -> u64 {
        self.resolved_project + self.resolved_external + self.ambiguous
    }

    pub fn decided_ratio(&self) -> f64 {
        let total = self.total_cross_file();
        if total == 0 {
            1.0
        } else {
            (self.resolved_project + self.resolved_external) as f64 / total as f64
        }
    }
}
