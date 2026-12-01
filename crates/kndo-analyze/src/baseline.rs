use kndo_model::{DiffReport, Finding, FindingId, Report};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Persisted snapshot of accepted finding IDs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Baseline {
    pub ids: BTreeSet<FindingId>,
}

impl Baseline {
    pub fn from_report(report: &Report) -> Self {
        Self {
            ids: report.findings.iter().map(|f| f.id.clone()).collect(),
        }
    }
}

/// Compare two full reports (`base` vs `head`) by stable span-independent `FindingId`.
pub fn diff_reports(base: &Report, head: &Report) -> DiffReport {
    let base_ids: BTreeSet<&FindingId> = base.findings.iter().map(|f| &f.id).collect();
    let head_ids: BTreeSet<&FindingId> = head.findings.iter().map(|f| &f.id).collect();

    let added: Vec<Finding> = head
        .findings
        .iter()
        .filter(|f| !base_ids.contains(&f.id))
        .cloned()
        .collect();
    let fixed: Vec<FindingId> = base_ids
        .iter()
        .filter(|id| !head_ids.contains(*id))
        .map(|id| (*id).clone())
        .collect();
    let unchanged = head
        .findings
        .iter()
        .filter(|f| base_ids.contains(&f.id))
        .count() as u64;

    DiffReport {
        added,
        fixed,
        unchanged,
    }
}

/// Compare a current report against a saved `Baseline`.
pub fn diff_baseline(baseline: &Baseline, current: &Report) -> DiffReport {
    let head_ids: BTreeSet<&FindingId> = current.findings.iter().map(|f| &f.id).collect();
    let added: Vec<Finding> = current
        .findings
        .iter()
        .filter(|f| !baseline.ids.contains(&f.id))
        .cloned()
        .collect();
    let fixed: Vec<FindingId> = baseline
        .ids
        .iter()
        .filter(|id| !head_ids.contains(id))
        .cloned()
        .collect();
    let unchanged = current
        .findings
        .iter()
        .filter(|f| baseline.ids.contains(&f.id))
        .count() as u64;

    DiffReport {
        added,
        fixed,
        unchanged,
    }
}
