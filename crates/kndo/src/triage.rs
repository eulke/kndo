//! What each finding of a [`Report`] asks of its reader, as four piles.
//!
//! One rule puts every finding in exactly one [`Pile`], tried in this order:
//!
//! 1. A planned fix whose safety is `Safe`: [`Pile::FixNow`].
//! 2. A subject naming something outside its file (an import specifier, a
//!    package) that at least one other finding of the same check names too,
//!    among the findings rule 1 left: [`Pile::OneCause`], one group per check
//!    and name. Symbol, file and cycle subjects never group.
//! 3. A warning or an error: [`Pile::Review`].
//! 4. Anything else: [`Pile::Noted`].
//!
//! The other piles group their findings per check. `kndo check`, `kndo fix`
//! and `kndo explore` all read these piles, so a finding sits in the same
//! pile on every page that shows it.

use crate::fix::LineDelta;
pub use kndo_model::Pile;
use kndo_model::{Check, Finding, FindingId, Fix, FixSafety, NoFix, Report, Severity, Subject};
use smol_str::SmolStr;
use std::collections::HashMap;

/// A planned fix with the lines it would add and remove.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFix {
    pub fix: Fix,
    pub lines: LineDelta,
}

/// The findings of one pile that share a check and, in [`Pile::OneCause`],
/// the name outside their files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub pile: Pile,
    pub check: Check,
    /// The import specifier or package every finding names; `Some` only in
    /// [`Pile::OneCause`].
    pub name: Option<SmolStr>,
    /// Indexes into the findings of the report the triage was made from, in
    /// report order.
    pub findings: Vec<usize>,
}

impl Group {
    /// Where the group's findings live: how many sit under each directory
    /// (or file) one step below the directory they all share, most first.
    /// `findings` are the findings of the report the triage was made from.
    pub fn directory_counts(&self, findings: &[Finding]) -> Vec<(String, usize)> {
        let paths: Vec<Vec<&str>> = self
            .findings
            .iter()
            .filter_map(|&at| findings.get(at)?.subject.path())
            .map(|path| path.as_str().split('/').collect())
            .collect();
        let Some(first) = paths.first() else {
            return Vec::new();
        };
        let shared = (0..)
            .take_while(|&depth| {
                paths
                    .iter()
                    .all(|path| path.len() > depth + 1 && path.get(depth) == first.get(depth))
            })
            .count();
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for &place in paths.iter().filter_map(|path| path.get(shared)) {
            *counts.entry(place).or_default() += 1;
        }
        let mut by_place: Vec<(String, usize)> = counts
            .into_iter()
            .map(|(place, count)| (place.to_string(), count))
            .collect();
        by_place.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        by_place
    }
}

/// Every finding of a report in its pile, with the fix planned for it or
/// why there is none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Triage {
    /// In print order: by pile, then by where each group's first finding
    /// stands in the report.
    groups: Vec<Group>,
    /// The planned fix of each finding, by the finding's index.
    fixes: Vec<Option<PlannedFix>>,
    /// Why no fix is planned for each finding without one, by the
    /// finding's index.
    no_fix: Vec<Option<NoFix>>,
}

/// Why no fix is planned for a finding the planner said nothing about.
static NO_EDIT: NoFix = NoFix::NoEdit;

impl Triage {
    /// Sorts the findings of `report` into piles, given the fixes planned
    /// for them and why the others have none, by finding; one the planner
    /// said nothing about has no edit. A fix for a finding `report` does
    /// not hold is dropped.
    pub fn new(report: &Report, fixes: Vec<PlannedFix>, no_fix: HashMap<FindingId, NoFix>) -> Self {
        let at_of: HashMap<&FindingId, usize> = report
            .findings
            .iter()
            .enumerate()
            .map(|(at, f)| (&f.id, at))
            .collect();
        let mut planned: Vec<Option<PlannedFix>> = report.findings.iter().map(|_| None).collect();
        for fix in fixes {
            if let Some(slot) = at_of
                .get(&fix.fix.finding_id)
                .and_then(|&at| planned.get_mut(at))
            {
                *slot = Some(fix);
            }
        }
        let safe = |at: usize| {
            planned
                .get(at)
                .and_then(Option::as_ref)
                .is_some_and(|p| p.fix.safety == FixSafety::Safe)
        };

        let mut naming: HashMap<(Check, &str), usize> = HashMap::new();
        for (at, f) in report.findings.iter().enumerate() {
            if let Some(name) = outside_name(&f.subject)
                && !safe(at)
            {
                *naming.entry((f.check, name)).or_default() += 1;
            }
        }

        let mut groups: Vec<Group> = Vec::new();
        let mut group_of: HashMap<(Pile, Check, Option<&str>), usize> = HashMap::new();
        for (at, f) in report.findings.iter().enumerate() {
            let shared_name = outside_name(&f.subject)
                .filter(|name| naming.get(&(f.check, *name)).is_some_and(|&n| n > 1));
            let (pile, name) = if safe(at) {
                (Pile::FixNow, None)
            } else if shared_name.is_some() {
                (Pile::OneCause, shared_name)
            } else if f.severity == Severity::Info {
                (Pile::Noted, None)
            } else {
                (Pile::Review, None)
            };
            let key = (pile, f.check, name);
            match group_of.get(&key).and_then(|&group| groups.get_mut(group)) {
                Some(group) => group.findings.push(at),
                None => {
                    group_of.insert(key, groups.len());
                    groups.push(Group {
                        pile,
                        check: f.check,
                        name: name.map(SmolStr::new),
                        findings: vec![at],
                    });
                }
            }
        }
        groups.sort_by_key(|group| group.pile);

        let no_fix = report
            .findings
            .iter()
            .zip(&planned)
            .map(|(f, fix)| match fix {
                Some(_) => None,
                None => Some(no_fix.get(&f.id).cloned().unwrap_or(NoFix::NoEdit)),
            })
            .collect();
        Self {
            groups,
            fixes: planned,
            no_fix,
        }
    }

    /// Every group, in print order.
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    /// The groups of `pile`, in print order.
    pub fn pile(&self, pile: Pile) -> impl Iterator<Item = &Group> {
        self.groups.iter().filter(move |group| group.pile == pile)
    }

    /// How many findings `pile` holds.
    pub fn count(&self, pile: Pile) -> usize {
        self.pile(pile).map(|group| group.findings.len()).sum()
    }

    /// The fix planned for the finding at `finding` in the report, if any.
    pub fn fix(&self, finding: usize) -> Option<&PlannedFix> {
        self.fixes.get(finding)?.as_ref()
    }

    /// The fix planned for the finding at `finding` in the report, or why
    /// there is none.
    pub fn planned(&self, finding: usize) -> Result<&PlannedFix, &NoFix> {
        match self.fix(finding) {
            Some(planned) => Ok(planned),
            None => Err(self
                .no_fix
                .get(finding)
                .and_then(Option::as_ref)
                .unwrap_or(&NO_EDIT)),
        }
    }

    /// Lines the fixes planned for `group`'s findings would add and remove.
    pub fn lines(&self, group: &Group) -> LineDelta {
        group
            .findings
            .iter()
            .filter_map(|&at| self.fix(at))
            .map(|planned| planned.lines)
            .sum()
    }
}

/// The name outside its own file a subject points at, if any.
fn outside_name(subject: &Subject) -> Option<&str> {
    match subject {
        Subject::Import { specifier, .. } => Some(specifier.as_str()),
        Subject::Dependency { package, .. } => Some(package.as_str()),
        Subject::File { .. }
        | Subject::Symbol { .. }
        | Subject::Cycle { .. }
        | Subject::Unit { .. }
        | Subject::Dir { .. }
        | Subject::Repo => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kndo_model::{Confidence, FileOp, Health, LineSpan, ProjectPath};
    use std::collections::BTreeMap;

    fn symbol(
        check: Check,
        severity: Severity,
        confidence: Confidence,
        path: &str,
        name: &str,
    ) -> Finding {
        Finding::new(
            check,
            severity,
            confidence,
            Subject::Symbol {
                path: ProjectPath::new(path),
                owner: None,
                name: SmolStr::new(name),
                nth: 0,
            },
            Some(LineSpan::new(1, 1)),
            format!("`{name}`"),
        )
    }

    fn import(path: &str, specifier: &str) -> Finding {
        Finding::new(
            Check::UnresolvedImport,
            Severity::Warning,
            Confidence::Certain,
            Subject::Import {
                path: ProjectPath::new(path),
                specifier: SmolStr::new(specifier),
            },
            Some(LineSpan::new(1, 1)),
            format!("import `{specifier}` in `{path}` could not be resolved"),
        )
    }

    fn report(findings: Vec<Finding>) -> Report {
        Report {
            findings,
            suppressed: 0,
            counts: BTreeMap::new(),
            health: Health::default(),
        }
    }

    fn planned(f: &Finding, safety: FixSafety, added: usize, removed: usize) -> PlannedFix {
        PlannedFix {
            fix: Fix {
                finding_id: f.id.clone(),
                check: f.check,
                title: String::new(),
                safety,
                ops: vec![FileOp::DeleteFile {
                    path: f
                        .subject
                        .path()
                        .cloned()
                        .unwrap_or_else(|| ProjectPath::new("")),
                }],
            },
            lines: LineDelta { added, removed },
        }
    }

    fn piles(triage: &Triage, findings: &[Finding]) -> Vec<(Pile, Vec<String>)> {
        triage
            .groups()
            .iter()
            .map(|group| {
                let messages = group
                    .findings
                    .iter()
                    .map(|&at| findings[at].message.clone())
                    .collect();
                (group.pile, messages)
            })
            .collect()
    }

    #[test]
    fn every_finding_lands_in_exactly_one_pile() {
        let certain_unused = symbol(
            Check::Unused,
            Severity::Warning,
            Confidence::Certain,
            "src/a.rs",
            "gone",
        );
        let probable_unused = symbol(
            Check::Unused,
            Severity::Warning,
            Confidence::Probable,
            "src/b.rs",
            "maybe",
        );
        let exported = symbol(
            Check::InternalOnly,
            Severity::Info,
            Confidence::Certain,
            "src/a.rs",
            "KEPT",
        );
        let test_only = symbol(
            Check::TestOnly,
            Severity::Info,
            Confidence::Certain,
            "src/c.rs",
            "helper",
        );
        let first_crate = import("tests/one.rs", "crate");
        let second_crate = import("tests/two.rs", "crate");
        let lone_import = import("src/d.rs", "missing");
        let unused_dep = Finding::new(
            Check::UnusedDependency,
            Severity::Warning,
            Confidence::Probable,
            Subject::Dependency {
                unit: SmolStr::new("app"),
                package: SmolStr::new("left-pad"),
            },
            None,
            "dependency `left-pad` is never imported",
        );
        let fixes = vec![
            planned(&certain_unused, FixSafety::Safe, 0, 17),
            planned(&exported, FixSafety::Safe, 1, 1),
            planned(&unused_dep, FixSafety::Unsafe, 0, 1),
        ];
        let report = report(vec![
            certain_unused,
            probable_unused,
            first_crate,
            second_crate,
            lone_import,
            unused_dep,
            exported,
            test_only,
        ]);

        let triage = Triage::new(&report, fixes, HashMap::new());

        let total: usize = Pile::ALL.iter().map(|&pile| triage.count(pile)).sum();
        assert_eq!(total, report.findings.len());
        assert_eq!(
            Pile::ALL.map(|pile| triage.count(pile)),
            [2, 3, 2, 1],
            "fix now, review, one cause, noted"
        );
        assert_eq!(
            piles(&triage, &report.findings),
            vec![
                (Pile::FixNow, vec!["`gone`".to_string()]),
                (Pile::FixNow, vec!["`KEPT`".to_string()]),
                (Pile::Review, vec!["`maybe`".to_string()]),
                (
                    Pile::Review,
                    vec!["import `missing` in `src/d.rs` could not be resolved".to_string()]
                ),
                (
                    Pile::Review,
                    vec!["dependency `left-pad` is never imported".to_string()]
                ),
                (
                    Pile::OneCause,
                    vec![
                        "import `crate` in `tests/one.rs` could not be resolved".to_string(),
                        "import `crate` in `tests/two.rs` could not be resolved".to_string(),
                    ]
                ),
                (Pile::Noted, vec!["`helper`".to_string()]),
            ]
        );
        let cause = triage.pile(Pile::OneCause).next().expect("one cause group");
        assert_eq!(cause.check, Check::UnresolvedImport);
        assert_eq!(cause.name.as_deref(), Some("crate"));
    }

    #[test]
    fn symbols_with_one_name_in_two_files_never_share_a_cause() {
        let report = report(vec![
            symbol(
                Check::Unused,
                Severity::Warning,
                Confidence::Probable,
                "src/a.rs",
                "run",
            ),
            symbol(
                Check::Unused,
                Severity::Warning,
                Confidence::Probable,
                "src/b.rs",
                "run",
            ),
        ]);

        let triage = Triage::new(&report, Vec::new(), HashMap::new());

        assert_eq!(triage.count(Pile::Review), 2);
        assert_eq!(triage.count(Pile::OneCause), 0);
    }

    #[test]
    fn fix_now_tallies_the_lines_of_its_fixes_per_check() {
        let a = symbol(
            Check::Unused,
            Severity::Warning,
            Confidence::Certain,
            "src/a.rs",
            "a",
        );
        let b = symbol(
            Check::Unused,
            Severity::Warning,
            Confidence::Certain,
            "src/b.rs",
            "b",
        );
        let c = symbol(
            Check::InternalOnly,
            Severity::Info,
            Confidence::Certain,
            "src/c.rs",
            "C",
        );
        let fixes = vec![
            planned(&a, FixSafety::Safe, 0, 17),
            planned(&b, FixSafety::Safe, 2, 9),
            planned(&c, FixSafety::Safe, 1, 1),
        ];
        let report = report(vec![a, b, c]);

        let triage = Triage::new(&report, fixes, HashMap::new());

        let tallies: Vec<(Check, usize, LineDelta)> = triage
            .pile(Pile::FixNow)
            .map(|group| (group.check, group.findings.len(), triage.lines(group)))
            .collect();
        assert_eq!(
            tallies,
            vec![
                (
                    Check::Unused,
                    2,
                    LineDelta {
                        added: 2,
                        removed: 26
                    }
                ),
                (
                    Check::InternalOnly,
                    1,
                    LineDelta {
                        added: 1,
                        removed: 1
                    }
                ),
            ]
        );
        assert_eq!(triage.fix(0).map(|p| p.lines.removed), Some(17));
    }

    #[test]
    fn directory_counts_count_findings_one_step_below_the_directory_they_share() {
        let report = report(vec![
            import("crates/engine/tests/a.rs", "crate"),
            import("crates/engine/tests/b.rs", "crate"),
            import("crates/ui/tests/c.rs", "crate"),
            import("crates/tui/tests/walked/d.rs", "crate"),
        ]);

        let triage = Triage::new(&report, Vec::new(), HashMap::new());
        let cause = triage.pile(Pile::OneCause).next().expect("one cause group");

        assert_eq!(
            cause.directory_counts(&report.findings),
            vec![
                ("engine".to_string(), 2),
                ("tui".to_string(), 1),
                ("ui".to_string(), 1),
            ]
        );
    }
}
