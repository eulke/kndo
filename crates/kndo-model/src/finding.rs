use crate::id::{LineSpan, ProjectPath};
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
        }
    }

    pub fn path(&self) -> Option<&ProjectPath> {
        match self {
            Self::File { path } | Self::Symbol { path, .. } | Self::Import { path, .. } => {
                Some(path)
            }
            Self::Cycle { files } => files.first(),
            Self::Dependency { .. } => None,
        }
    }
}

/// Stable hash-derived identifier for baselines & suppressions (never depends on line numbers).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FindingId(SmolStr);

impl FindingId {
    pub fn derive(check: Check, subject: &Subject) -> Self {
        let mut h = blake3::Hasher::new();
        h.update(check.as_str().as_bytes());
        h.update(&[0]);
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
        let id = FindingId::derive(check, &subject);
        Self {
            id,
            check,
            severity,
            confidence,
            subject,
            lines,
            message: message.into(),
        }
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
    pub unused_files: u64,
    pub unused_symbols: u64,
    pub cycles: u64,
    pub resolution: ResolutionStats,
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

/// Declarative framework rule pack: pure data, zero code execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RulePack {
    pub name: SmolStr,
    /// Optional human-readable description shown in pack catalogs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<SmolStr>,
    /// Optional ecosystem tag (e.g. `"npm"`, `"python"`, `"jvm"`, `"cargo"`, `"go"`, `"swift"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ecosystem: Option<SmolStr>,
    /// Parent rule packs to compose before this pack's own rules (resolved recursively, cycle-safe).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extends: Vec<SmolStr>,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Rule {
    pub id: SmolStr,
    pub trigger: RuleTrigger,
    pub effect: RuleEffect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum RuleTrigger {
    /// Symbol carries a marker/decorator/attribute matching `pattern` (`*` wildcard).
    Marker(SmolStr),
    /// Symbol name matches `pattern` (optionally only in test files).
    Name {
        pattern: SmolStr,
        #[serde(default)]
        test_files_only: bool,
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
