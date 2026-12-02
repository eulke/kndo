use crate::checks;
use crate::coverage::{self, CoverageMap, DEFAULT_CRAP_THRESHOLD};
use crate::liveness::{Liveness, compute_liveness};
use kndo_graph::CodeGraph;
use kndo_model::{Check, Finding, Health, Report, RulePack, sort_findings};
use std::collections::{BTreeMap, BTreeSet};

/// Trait allowing downstream clients to plug custom analyses directly into `run_checks`.
pub trait CustomCheck: Send + Sync {
    fn name(&self) -> &str;
    fn run(&self, graph: &CodeGraph, liveness: &Liveness) -> Vec<Finding>;
}

/// Options controlling which checks & rule packs execute.
pub struct CheckOptions {
    pub checks: BTreeSet<Check>,
    pub rule_packs: Vec<RulePack>,
    pub custom_checks: Vec<Box<dyn CustomCheck>>,
    pub coverage: Option<CoverageMap>,
    pub crap_threshold: f64,
}

impl Default for CheckOptions {
    fn default() -> Self {
        Self {
            checks: Check::ALL.iter().copied().collect(),
            rule_packs: Vec::new(),
            custom_checks: Vec::new(),
            coverage: None,
            crap_threshold: DEFAULT_CRAP_THRESHOLD,
        }
    }
}

impl CheckOptions {
    /// Run only a specific subset of checks (ergonomic for clients embedding kndo).
    pub fn only(checks: impl IntoIterator<Item = Check>) -> Self {
        Self {
            checks: checks.into_iter().collect(),
            rule_packs: Vec::new(),
            custom_checks: Vec::new(),
            coverage: None,
            crap_threshold: DEFAULT_CRAP_THRESHOLD,
        }
    }

    pub fn with_rule_pack(mut self, pack: RulePack) -> Self {
        self.rule_packs.push(pack);
        self
    }

    pub fn with_custom_check(mut self, check: impl CustomCheck + 'static) -> Self {
        self.custom_checks.push(Box::new(check));
        self
    }

    pub fn with_coverage(mut self, coverage: CoverageMap) -> Self {
        self.coverage = Some(coverage);
        self
    }

    pub fn with_crap_threshold(mut self, threshold: f64) -> Self {
        self.crap_threshold = threshold;
        self
    }
}

/// Run the requested checks over a resolved `CodeGraph`, applying inline suppressions
/// and returning a deterministic `Report`.
pub fn run_checks(graph: &CodeGraph, opts: &CheckOptions) -> Report {
    let liveness = compute_liveness(graph, &opts.rule_packs);
    let mut raw: Vec<Finding> = Vec::new();

    for &check in &opts.checks {
        match check {
            Check::Unused => raw.extend(checks::unused(graph, &liveness)),
            Check::InternalOnly => raw.extend(checks::internal_only(graph, &liveness)),
            Check::TestOnly => raw.extend(checks::test_only(graph, &liveness)),
            Check::Cyclic => raw.extend(checks::cyclic(graph)),
            Check::UnusedDependency => raw.extend(checks::unused_dependencies(graph)),
            Check::UndeclaredDependency => raw.extend(checks::undeclared_dependencies(graph)),
            Check::UnresolvedImport => raw.extend(checks::unresolved_imports(graph)),
            Check::VersionSkew => raw.extend(checks::version_skew(graph)),
            Check::PrivateTypeLeak => raw.extend(checks::private_type_leak(graph, &liveness)),
            Check::Duplicate => raw.extend(checks::duplicate(graph)),
            Check::Untested => {
                if let Some(ref cov) = opts.coverage {
                    raw.extend(coverage::untested(graph, &liveness, cov));
                }
            }
            Check::Crap => {
                if let Some(ref cov) = opts.coverage {
                    raw.extend(coverage::crap(graph, &liveness, cov, opts.crap_threshold));
                }
            }
        }
    }
    for custom in &opts.custom_checks {
        raw.extend(custom.run(graph, &liveness));
    }

    // Apply inline `kndo-ignore` comment suppressions.
    let mut findings = Vec::with_capacity(raw.len());
    let mut suppressed = 0u64;
    for f in raw {
        if is_suppressed(graph, &f) {
            suppressed += 1;
        } else {
            findings.push(f);
        }
    }

    sort_findings(&mut findings);

    let mut counts: BTreeMap<Check, u64> = BTreeMap::new();
    for f in &findings {
        *counts.entry(f.check).or_insert(0) += 1;
    }

    let health = compute_health(graph, &liveness);
    Report {
        findings,
        suppressed,
        counts,
        health,
    }
}

pub fn compute_health(graph: &CodeGraph, liveness: &Liveness) -> Health {
    let unused_findings = checks::unused(graph, liveness);
    let unused_files = unused_findings
        .iter()
        .filter(|f| matches!(f.subject, kndo_model::Subject::File { .. }))
        .count() as u64;
    let unused_symbols = unused_findings
        .iter()
        .filter(|f| matches!(f.subject, kndo_model::Subject::Symbol { .. }))
        .count() as u64;
    let cycles = checks::cyclic(graph).len() as u64;
    let symbols: u64 = graph.files.iter().map(|f| f.ir.symbols.len() as u64).sum();

    Health {
        files: graph.files.len() as u64,
        symbols,
        unused_files,
        unused_symbols,
        cycles,
        resolution: graph.stats.clone(),
    }
}

fn is_suppressed(graph: &CodeGraph, finding: &Finding) -> bool {
    let Some(path) = finding.subject.path() else {
        return false;
    };
    let Some(file) = graph.file_by_path(path) else {
        return false;
    };
    let Some(lines) = finding.lines else {
        return false;
    };
    let check_name = finding.check.as_str();
    file.ir.suppressions.iter().any(|s| {
        let cat_ok = s.category == "*" || s.category == check_name;
        let line_ok = s.line == lines.start || s.line + 1 == lines.start;
        cat_ok && line_ok
    })
}
