use crate::checks;
use crate::coverage::{self, CoverageMap, DEFAULT_CRAP_THRESHOLD};
use crate::liveness::{Liveness, compute_liveness};
use crate::packs::{self, OverrideSet};
use crate::unused_code::{UnusedCode, compute_unused_code};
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
    pub packs: Vec<RulePack>,
    pub custom_checks: Vec<Box<dyn CustomCheck>>,
    pub coverage: Option<CoverageMap>,
    pub crap_threshold: f64,
}

impl Default for CheckOptions {
    fn default() -> Self {
        Self {
            checks: Check::ALL.iter().copied().collect(),
            packs: Vec::new(),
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
            packs: Vec::new(),
            custom_checks: Vec::new(),
            coverage: None,
            crap_threshold: DEFAULT_CRAP_THRESHOLD,
        }
    }

    pub fn with_pack(mut self, pack: RulePack) -> Self {
        self.packs.push(pack);
        self
    }

    pub fn with_packs(mut self, packs: impl IntoIterator<Item = RulePack>) -> Self {
        self.packs.extend(packs);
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

/// Run the requested checks over a resolved `CodeGraph`, applying pack overrides and
/// inline `kndo-ignore` suppressions, and returning a deterministic `Report`.
pub fn run_checks(graph: &CodeGraph, opts: &CheckOptions) -> Report {
    let overrides = OverrideSet::from_packs(&opts.packs);
    let liveness = compute_liveness(graph, &opts.packs);
    let unused = compute_unused_code(graph, &liveness, &opts.packs);
    let runs = |check| opts.checks.contains(&check) && !overrides.is_check_disabled(check);
    let not_kept = |f: &&Finding| !overrides.is_exempt(graph, f) && !is_suppressed(graph, f);
    let internal_only = match runs(Check::InternalOnly) {
        true => checks::internal_only(graph, &liveness, &unused, &opts.packs),
        false => Vec::new(),
    };
    let unused_dependencies = match runs(Check::UnusedDependency) {
        true => checks::unused_dependencies(graph, &unused, &opts.packs),
        false => Vec::new(),
    };
    // What the user does not keep, which kndo narrows or removes.
    let narrowed: Vec<&Finding> = internal_only.iter().filter(not_kept).collect();
    let removed: Vec<&Finding> = unused_dependencies.iter().filter(not_kept).collect();
    let mut raw: Vec<Finding> = Vec::new();

    for &check in &opts.checks {
        if overrides.is_check_disabled(check) {
            continue;
        }
        match check {
            Check::Unused => raw.extend(unused.findings().iter().cloned()),
            Check::InternalOnly => raw.extend(internal_only.iter().cloned()),
            Check::TestOnly => {
                raw.extend(checks::test_only(graph, &liveness, &unused, &opts.packs))
            }
            Check::Cyclic => raw.extend(checks::cyclic(graph)),
            Check::UnusedDependency => raw.extend(unused_dependencies.iter().cloned()),
            Check::UndeclaredDependency => {
                raw.extend(checks::undeclared_dependencies(graph, &unused, &opts.packs));
            }
            Check::UnresolvedImport => {
                raw.extend(checks::unresolved_imports(graph, &opts.packs));
            }
            Check::VersionSkew => raw.extend(checks::version_skew(graph, &removed)),
            Check::PrivateTypeLeak => {
                raw.extend(checks::private_type_leak(
                    graph, &liveness, &unused, &narrowed,
                ));
            }
            Check::Duplicate => raw.extend(checks::duplicate(graph, &liveness, &unused)),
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
            Check::Boundary => {
                raw.extend(packs::evaluate_boundaries(graph, &opts.packs, &overrides));
            }
            Check::Metric => {
                raw.extend(packs::evaluate_metrics(graph, &opts.packs, &overrides));
            }
            Check::Pattern => {
                raw.extend(packs::evaluate_patterns(graph, &opts.packs, &overrides));
            }
        }
    }
    for custom in &opts.custom_checks {
        for f in custom.run(graph, &liveness) {
            if !overrides.is_check_disabled(f.check)
                && !overrides.is_rule_disabled(f.rule_id.as_deref())
            {
                raw.push(f);
            }
        }
    }

    // Apply pack overrides (`severity`, `exempt_paths`, `exempt_symbols`) and
    // inline `kndo-ignore` comment suppressions.
    let mut findings = Vec::with_capacity(raw.len());
    let mut suppressed = 0u64;
    for mut f in raw {
        overrides.apply_severity(&mut f);
        if overrides.is_exempt(graph, &f) {
            continue;
        }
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

    let health = compute_health(graph, &unused);
    Report {
        findings,
        suppressed,
        counts,
        health,
    }
}

pub fn compute_health(graph: &CodeGraph, unused: &UnusedCode) -> Health {
    let unused_findings = unused.findings();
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
        live_files: unused.live_files() as u64,
        unused_files,
        unused_symbols,
        cycles,
        resolution: graph.stats.clone(),
    }
}

pub(crate) fn is_suppressed(graph: &CodeGraph, finding: &Finding) -> bool {
    let Some(path) = finding.subject.path() else {
        return false;
    };
    let Some(file) = graph.file_by_path(path) else {
        return false;
    };
    let check_name = finding.check.as_str();
    file.ir.suppressions.iter().any(|s| {
        let cat_ok = s.category == "*"
            || s.category == check_name
            || finding
                .rule_id
                .as_deref()
                .is_some_and(|rid| s.category == rid);
        let line_ok = match finding.lines {
            Some(lines) => s.line == lines.start || s.line + 1 == lines.start,
            None => s.line == 1,
        };
        cat_ok && line_ok
    })
}
