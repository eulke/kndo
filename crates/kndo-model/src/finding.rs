use crate::id::{LineSpan, ProjectPath};
use crate::ir::FileRole;
use crate::resolution::ResolutionStats;
use bitflags::bitflags;
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;
use std::collections::BTreeMap;

/// Built-in analysis checks that clients can run all together or selectively.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Check {
    Unused,
    InternalOnly,
    TestOnly,
    Cyclic,
    UnusedDependency,
    UndeclaredDependency,
    UnresolvedImport,
    VersionSkew,
    Duplicate,
    PrivateTypeLeak,
    Untested,
    Crap,
    Boundary,
    Metric,
    Pattern,
}

impl Check {
    pub const ALL: &'static [Check] = &[
        Check::Unused,
        Check::InternalOnly,
        Check::TestOnly,
        Check::Cyclic,
        Check::UnusedDependency,
        Check::UndeclaredDependency,
        Check::UnresolvedImport,
        Check::VersionSkew,
        Check::Duplicate,
        Check::PrivateTypeLeak,
        Check::Untested,
        Check::Crap,
        Check::Boundary,
        Check::Metric,
        Check::Pattern,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unused => "unused",
            Self::InternalOnly => "internal-only",
            Self::TestOnly => "test-only",
            Self::Cyclic => "cyclic",
            Self::UnusedDependency => "unused-dependency",
            Self::UndeclaredDependency => "undeclared-dependency",
            Self::UnresolvedImport => "unresolved-import",
            Self::VersionSkew => "version-skew",
            Self::Duplicate => "duplicate",
            Self::PrivateTypeLeak => "private-type-leak",
            Self::Untested => "untested",
            Self::Crap => "crap",
            Self::Boundary => "boundary",
            Self::Metric => "metric",
            Self::Pattern => "pattern",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Severity {
    Error,
    Warning,
    Info,
}

impl Severity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Confidence {
    Certain,
    Probable,
    Possible,
}

impl Confidence {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Certain => "certain",
            Self::Probable => "probable",
            Self::Possible => "possible",
        }
    }
}

/// What a finding asks of its reader, in the order a page shows the piles.
/// `kndo::triage` holds the rule that puts each finding in one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Pile {
    /// kndo has a safe fix planned for it.
    FixNow,
    /// A warning or an error kndo will not edit, so a person decides.
    Review,
    /// One of several findings of one check about one name outside their
    /// files, which a single change answers together.
    OneCause,
    /// Information that asks for nothing.
    Noted,
}

impl Pile {
    pub const ALL: [Pile; 4] = [Pile::FixNow, Pile::Review, Pile::OneCause, Pile::Noted];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FixNow => "fix now",
            Self::Review => "review",
            Self::OneCause => "one cause",
            Self::Noted => "noted",
        }
    }
}

bitflags! {
    /// Reachability colors for a file or symbol in a single pass.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct ReachColors: u8 {
        const PRODUCTION = 0b001;
        const TEST       = 0b010;
        const TOOLING    = 0b100;
    }
}

impl ReachColors {
    pub const fn primary_label(self) -> &'static str {
        if self.contains(Self::PRODUCTION) {
            "production"
        } else if self.contains(Self::TEST) {
            "test-only"
        } else if self.contains(Self::TOOLING) {
            "tooling-only"
        } else {
            "unreachable"
        }
    }
}

/// Stable, span-independent identity of what a finding is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Subject {
    File {
        path: ProjectPath,
    },
    Symbol {
        path: ProjectPath,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<SmolStr>,
        name: SmolStr,
        #[serde(default, skip_serializing_if = "is_zero")]
        nth: u32,
    },
    Dependency {
        unit: SmolStr,
        package: SmolStr,
    },
    Import {
        path: ProjectPath,
        specifier: SmolStr,
    },
    Cycle {
        files: Vec<ProjectPath>,
    },
    Unit {
        unit: SmolStr,
    },
    Dir {
        path: ProjectPath,
    },
    Repo,
}

fn is_zero(v: &u32) -> bool {
    *v == 0
}

impl Subject {
    pub fn render(&self) -> String {
        match self {
            Self::File { path } => path.to_string(),
            Self::Symbol {
                path,
                owner,
                name,
                nth,
            } => {
                let mut s = match owner {
                    Some(o) => format!("{path}#{o}.{name}"),
                    None => format!("{path}#{name}"),
                };
                if *nth > 0 {
                    s.push_str(&format!("[{nth}]"));
                }
                s
            }
            Self::Dependency { unit, package } => format!("{unit} -> {package}"),
            Self::Import { path, specifier } => format!("{path} import \"{specifier}\""),
            Self::Cycle { files } => files
                .iter()
                .map(|p| p.as_str())
                .collect::<Vec<_>>()
                .join(" -> "),
            Self::Unit { unit } => unit.to_string(),
            Self::Dir { path } => path.to_string(),
            Self::Repo => "repo".to_string(),
        }
    }

    pub fn path(&self) -> Option<&ProjectPath> {
        match self {
            Self::File { path }
            | Self::Symbol { path, .. }
            | Self::Import { path, .. }
            | Self::Dir { path } => Some(path),
            Self::Cycle { files } => files.first(),
            Self::Dependency { .. } | Self::Unit { .. } | Self::Repo => None,
        }
    }
}

/// Stable hash-derived identifier for baselines & suppressions (never depends on line numbers).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FindingId(SmolStr);

impl FindingId {
    pub fn derive(check: Check, rule_id: Option<&str>, subject: &Subject) -> Self {
        let mut h = blake3::Hasher::new();
        h.update(check.as_str().as_bytes());
        h.update(&[0]);
        if let Some(rid) = rule_id {
            h.update(rid.as_bytes());
            h.update(&[0]);
        }
        let kind_tag: &[u8] = match subject {
            Subject::File { .. } => b"file:",
            Subject::Symbol { .. } => b"sym:",
            Subject::Dependency { .. } => b"dep:",
            Subject::Import { .. } => b"imp:",
            Subject::Cycle { .. } => b"cyc:",
            Subject::Unit { .. } => b"unit:",
            Subject::Dir { .. } => b"dir:",
            Subject::Repo => b"repo:",
        };
        h.update(kind_tag);
        h.update(subject.render().as_bytes());
        let hex = h.finalize().to_hex();
        Self(SmolStr::new(&hex[..16]))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Finding {
    pub id: FindingId,
    pub check: Check,
    pub severity: Severity,
    pub confidence: Confidence,
    pub subject: Subject,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<LineSpan>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<SmolStr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<SmolStr>,
    /// The findings this one holds only because of: what uses, imports or
    /// exposes its subject is itself unused, or internal-only, so this one is
    /// true only while those are. Sorted, without repeats.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<FindingId>,
    /// The findings whose code is all that makes this one hold: it is true
    /// while that code stays, and no longer holds once every one of them is
    /// fixed or removed. Sorted, without repeats.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolved_by: Vec<FindingId>,
}

impl Finding {
    pub fn new(
        check: Check,
        severity: Severity,
        confidence: Confidence,
        subject: Subject,
        lines: Option<LineSpan>,
        message: impl Into<String>,
    ) -> Self {
        let id = FindingId::derive(check, None, &subject);
        Self {
            id,
            check,
            severity,
            confidence,
            subject,
            lines,
            message: message.into(),
            rule_id: None,
            pack: None,
            depends_on: Vec::new(),
            resolved_by: Vec::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn for_rule(
        check: Check,
        rule_id: impl Into<SmolStr>,
        pack: Option<SmolStr>,
        severity: Severity,
        confidence: Confidence,
        subject: Subject,
        lines: Option<LineSpan>,
        message: impl Into<String>,
    ) -> Self {
        let rule_id = rule_id.into();
        let id = FindingId::derive(check, Some(rule_id.as_str()), &subject);
        Self {
            id,
            check,
            severity,
            confidence,
            subject,
            lines,
            message: message.into(),
            rule_id: Some(rule_id),
            pack,
            depends_on: Vec::new(),
            resolved_by: Vec::new(),
        }
    }

    /// Records that this finding holds only while `dependencies` hold, so it is
    /// never more confident than the least confident of them.
    pub fn depend_on<'a>(&mut self, dependencies: impl IntoIterator<Item = &'a Finding>) {
        for dependency in dependencies {
            self.depends_on.push(dependency.id.clone());
            self.confidence = self.confidence.max(dependency.confidence);
        }
        self.depends_on.sort();
        self.depends_on.dedup();
    }

    /// Records that this finding stops holding once every one of `findings`
    /// is fixed or removed.
    pub fn resolve_by<'a>(&mut self, findings: impl IntoIterator<Item = &'a Finding>) {
        self.resolved_by
            .extend(findings.into_iter().map(|f| f.id.clone()));
        self.resolved_by.sort();
        self.resolved_by.dedup();
    }
}

pub fn sort_findings(findings: &mut [Finding]) {
    findings.sort_by(|a, b| {
        (
            a.severity,
            a.check,
            a.subject.path().map(ProjectPath::as_str).unwrap_or(""),
            a.id.as_str(),
        )
            .cmp(&(
                b.severity,
                b.check,
                b.subject.path().map(ProjectPath::as_str).unwrap_or(""),
                b.id.as_str(),
            ))
    });
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Health {
    pub files: u64,
    pub symbols: u64,
    /// The files the liveness flood reached from the project's entry points.
    /// Zero with files present means kndo found no entry point, so any
    /// reference counts as use and only code nothing refers to is unused.
    #[serde(default)]
    pub live_files: u64,
    pub unused_files: u64,
    pub unused_symbols: u64,
    pub cycles: u64,
    pub resolution: ResolutionStats,
}

impl Health {
    /// Whether the project has files and the flood reached none of them
    /// (see [`Health::live_files`]).
    pub fn found_no_entry(&self) -> bool {
        self.files > 0 && self.live_files == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Report {
    pub findings: Vec<Finding>,
    pub suppressed: u64,
    pub counts: BTreeMap<Check, u64>,
    pub health: Health,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DiffReport {
    pub added: Vec<Finding>,
    pub fixed: Vec<FindingId>,
    pub unchanged: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum RuleTrigger {
    /// Symbol carries a marker/decorator/attribute matching `pattern` (`*` wildcard).
    Marker(SmolStr),
    /// Symbol name matches `pattern` (optionally restricted to specific `FileRole`s; empty = all roles).
    Name {
        pattern: SmolStr,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        roles: Vec<FileRole>,
    },
    /// Symbol's owner extends/implements a type matching `base`.
    InheritsFrom {
        base: SmolStr,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        member: Option<SmolStr>,
    },
    /// Project-relative file path matches a `*` wildcard pattern (e.g. `"*vite.config.*"`).
    FilePath(SmolStr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum RuleEffect {
    ProductionRoot,
    TestRoot,
    ToolingRoot,
    Witness,
    Exempt,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unused_symbol(name: &str, confidence: Confidence) -> Finding {
        Finding::new(
            Check::Unused,
            Severity::Warning,
            confidence,
            Subject::Symbol {
                path: ProjectPath::new("src/a.rs"),
                owner: None,
                name: SmolStr::new(name),
                nth: 0,
            },
            None,
            format!("function `{name}` is never used"),
        )
    }

    #[test]
    fn depend_on_keeps_ids_sorted_once_and_the_least_confidence() {
        let a = unused_symbol("a", Confidence::Certain);
        let b = unused_symbol("b", Confidence::Probable);
        let mut finding = unused_symbol("c", Confidence::Certain);

        finding.depend_on([&b, &a, &b]);

        let mut expected = vec![a.id.clone(), b.id.clone()];
        expected.sort();
        assert_eq!(finding.depends_on, expected);
        assert_eq!(finding.confidence, Confidence::Probable);
    }
}
