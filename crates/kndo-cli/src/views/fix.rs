//! `kndo fix` as a Surco `Doc`, and the `kndo fix -i` review.
//!
//! The page opens with what the run did: a dry run writes nothing, a run
//! without `--dry-run` writes every fix it planned. A dry run names every
//! fix, grouped by check in the order [`Triage`] gives: a group whose fixes
//! each edit one line in place lists one row per file with the names it
//! edits, any other group one row per fix, largest first. The form follows
//! the lines each fix changes, never the check. Findings kndo will not edit
//! sit under `left alone` with the reason.
//!
//! After writing, kndo analyses the project again and says what is left:
//! how many findings remain, and which are new, by finding id, against the
//! analysis the fixes were planned from. A dry run never runs that second
//! analysis.

use crate::views::check::Rerun;
use crate::views::counted;
use crate::views::finding::{
    cascade_said, fix_verb, lead, left_by, name_of, named, no_fix_said, path_of, place_of, plural,
    signed, with_facts,
};
use kndo::{
    Check, Confidence, FileOp, Finding, FindingId, Fix, FixOutcome, FixSafety, FixVerification,
    LineDelta, PlannedFix, ProjectPath, Report, Severity, Triage, Workspace,
    certain_enough_to_edit,
};
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;
use surco_core::components::{
    Cell, Column, Gist, Headline, Holds, Marked, Next, Prose, Row, Table,
};
use surco_core::figures;
use surco_core::width::INDENT;
use surco_core::{Block, Depth, Doc, Line, Mark};
use surco_tokens::Tone;

/// A fix kndo planned and the finding it answers, with what it edits said
/// while the workspace still holds it.
#[derive(Debug, Clone)]
pub struct Fixing {
    finding: Finding,
    planned: PlannedFix,
    /// What the fix edits, its kind before its name: method `push_commit`.
    what: String,
}

impl Fixing {
    /// The fixes `triage` planned that `keep` accepts, in the order the
    /// triage gives. `ws` is the workspace `report` was raised in.
    pub fn listed(
        ws: &Workspace,
        report: &Report,
        triage: &Triage,
        keep: impl Fn(&Fix) -> bool,
    ) -> Vec<Fixing> {
        triage
            .groups()
            .iter()
            .flat_map(|group| &group.findings)
            .filter_map(|&at| {
                let planned = triage.fix(at)?;
                let finding = report.findings.get(at)?;
                keep(&planned.fix).then(|| Fixing {
                    finding: finding.clone(),
                    planned: planned.clone(),
                    what: named(ws, finding),
                })
            })
            .collect()
    }

    /// The file the fix edits first.
    fn path(&self) -> Option<&ProjectPath> {
        self.planned.fix.ops.first().map(FileOp::path)
    }

    /// The file and line the fix edits: the finding's place, or the file
    /// the fix edits when the finding names no file.
    fn place(&self) -> (String, u32) {
        let line = self.finding.lines.map_or(0, |lines| lines.start);
        match (path_of(&self.finding.subject), self.path()) {
            (Some(path), _) | (None, Some(path)) => (path.to_string(), line),
            (None, None) => (place_of(&self.finding), line),
        }
    }

    fn size(&self) -> usize {
        self.planned.lines.added + self.planned.lines.removed
    }
}

/// What the syntax guard read in the files the fixes edit.
#[derive(Debug, Clone, Default)]
pub struct Parsed {
    /// By grammar: how many edits it read, and the syntax errors left in
    /// each file they edit.
    grammars: BTreeMap<&'static str, (usize, BTreeMap<ProjectPath, usize>)>,
    /// Manifest edits, by what their reader checked: `JSON valid`.
    manifests: BTreeMap<&'static str, usize>,
    /// Fixes that delete a whole file, which leave nothing to parse.
    deletes: usize,
    /// Whether kndo read the files again after writing them.
    again: bool,
}

impl Parsed {
    /// Each fix checked on its own before anything is written.
    pub fn planned(ws: &Workspace, fixes: &[Fix]) -> Self {
        let mut parsed = Self::default();
        for fix in fixes {
            let Ok(preview) = ws.inspect_fix(fix) else {
                continue;
            };
            match preview.verification {
                FixVerification::TreeSitter {
                    language_id,
                    after_errors,
                    ..
                } => parsed.read(language_id, preview.path, after_errors),
                FixVerification::ManifestValid { label } => {
                    *parsed.manifests.entry(label).or_default() += 1;
                }
                FixVerification::NotApplicable | FixVerification::Rejected { .. } => {
                    parsed.deletes += usize::from(deletes(fix));
                }
            }
        }
        parsed
    }

    /// The files each written fix edits, read again from disk. `ws` reads
    /// the project as written.
    pub fn written(ws: &Workspace, fixes: &[Fix]) -> Self {
        let mut parsed = Self {
            again: true,
            ..Self::default()
        };
        for fix in fixes {
            let edited = fix.ops.iter().find_map(|op| match op {
                FileOp::Edit(edit) => Some(&edit.path),
                FileOp::DeleteFile { .. } => None,
            });
            let Some(path) = edited else {
                parsed.deletes += usize::from(deletes(fix));
                continue;
            };
            if let Some((grammar, errors)) = ws.syntax_errors(path) {
                parsed.read(grammar, path.clone(), errors);
            } else if let Some(root) = ws.root_dir()
                && let Ok(bytes) = std::fs::read(root.join(path.as_str()))
                && let Some(Ok(label)) = ws.validate_manifest_bytes(path, &bytes)
            {
                *parsed.manifests.entry(label).or_default() += 1;
            }
        }
        parsed
    }

    fn read(&mut self, grammar: &'static str, path: ProjectPath, errors: usize) {
        let (edits, files) = self.grammars.entry(grammar).or_default();
        *edits += 1;
        files.insert(path, errors);
    }

    /// What the guard found, said for `fixes` fixes: `all 40 edits parse
    /// with 0 syntax errors (tree-sitter-rust)`.
    fn said(&self, fixes: usize) -> Vec<String> {
        let mut said = Vec::new();
        let read: usize = self.grammars.values().map(|(edits, _)| edits).sum();
        if read > 0 {
            let errors: usize = self
                .grammars
                .values()
                .flat_map(|(_, files)| files.values())
                .sum();
            let verb = match (self.again, read) {
                (true, _) => "parsed again",
                (false, 1) => "parses",
                (false, _) => "parse",
            };
            let found = match errors {
                0 => "0 syntax errors".to_string(),
                n => format!(
                    "the {n} syntax {} their files already had",
                    plural(n, "error", "errors")
                ),
            };
            let mut line = format!("{} {verb} with {found}", every(read, fixes, "edit"));
            if !self.again {
                let grammars: Vec<String> = self
                    .grammars
                    .keys()
                    .map(|grammar| format!("tree-sitter-{grammar}"))
                    .collect();
                line.push_str(&format!(" ({})", grammars.join(", ")));
            }
            said.push(line);
        }
        for (label, &count) in &self.manifests {
            let are = plural(count, "is", "are");
            said.push(format!(
                "{} {are} {label}",
                every(count, fixes, "manifest edit")
            ));
        }
        if self.deletes > 0 {
            said.push(format!(
                "{} deleted whole",
                every(self.deletes, fixes, "file")
            ));
        }
        said
    }
}

/// `count` of `noun` out of `of`: `the edit`, `both edits`, `all 40 edits`,
/// `3 edits`.
fn every(count: usize, of: usize, noun: &str) -> String {
    match (count, of) {
        (1, 1) => format!("the {noun}"),
        (2, 2) => format!("both {noun}s"),
        (count, of) if count == of => format!("all {count} {noun}s"),
        (count, _) => counted(count, noun),
    }
}

fn deletes(fix: &Fix) -> bool {
    fix.ops
        .iter()
        .any(|op| matches!(op, FileOp::DeleteFile { .. }))
}

/// The project analysed again after the fixes were written.
pub struct Left {
    pub report: Report,
    pub triage: Triage,
}

/// Everything the `kndo fix` page says.
pub struct FixViewCtx<'a> {
    pub name: String,
    /// The analysis the first round of fixes was planned from.
    pub before: &'a Report,
    pub before_triage: &'a Triage,
    /// The fixes the run wrote, or would write on a dry run, in triage order.
    pub fixed: &'a [Fixing],
    /// Unsafe fixes left out because the run had no `--unsafe`.
    pub gated: &'a [Fixing],
    pub outcome: &'a FixOutcome,
    pub parsed: &'a Parsed,
    /// Fixes the reader skipped in `kndo fix -i`: the file and the fix title.
    pub user_skipped: &'a [(ProjectPath, String)],
    /// The second analysis; `None` on a dry run.
    pub left: Option<&'a Left>,
    pub cascade: bool,
    /// Whether the project sits in a git work tree, so `git diff` reads it.
    pub in_git: bool,
    pub depth: Depth,
    pub elapsed: Duration,
    pub rerun: &'a Rerun,
}

/// The `kndo fix` page.
pub fn fix_doc(ctx: &FixViewCtx<'_>) -> Doc {
    let outcome = ctx.outcome;
    let mut doc = Doc::new().with(headline(ctx));
    let mut changed = Vec::new();
    let lines = diff_lines(&outcome.unified_diff);
    if !signed(lines).is_empty() {
        changed.push(format!("{} lines", signed(lines)));
    }
    changed.extend(ctx.parsed.said(outcome.applied.len()));
    if !changed.is_empty() {
        // Wrapped rather than cut: every part of the line is a fact.
        doc = doc.with(Gist {
            said: changed.join(" · "),
            on_one_row: false,
        });
    }

    let full = ctx.depth.reaches(Depth::Full);
    if outcome.dry_run || full {
        for batch in batches(ctx.fixed) {
            doc = doc
                .with(Block::Heading(batch.heading()))
                .with(fix_table(&batch.fixes));
        }
    }
    doc = not_written(doc, ctx);
    if outcome.dry_run {
        if !ctx.gated.is_empty() {
            let gated: Vec<&Fixing> = ctx.gated.iter().collect();
            doc = doc
                .with(Block::Heading(format!(
                    "left out · {} {}: kndo writes them only with --unsafe",
                    ctx.gated.len(),
                    plural(ctx.gated.len(), "unsafe fix", "unsafe fixes")
                )))
                .with(fix_table(&gated));
        }
        for (heading, names) in left_alone(ctx.before, ctx.before_triage) {
            doc = doc.with(Block::Heading(heading)).with(Prose(names));
        }
    }
    if let Some(left) = ctx.left {
        doc = what_is_left(doc, ctx, left);
    }
    if full && !outcome.unified_diff.trim().is_empty() {
        doc = doc
            .with(Block::Heading(format!(
                "diff · {}",
                counted(outcome.unified_diff.lines().count(), "line")
            )))
            .with(Block::Lines(
                outcome.unified_diff.lines().map(diff_line).collect(),
            ));
    }
    let next = next(ctx);
    if !next.steps.is_empty() {
        doc = doc.with(next);
    }
    doc
}

/// The first line: a dry run or what was written, how many fixes in how
/// many files, and how long it took.
fn headline(ctx: &FixViewCtx<'_>) -> Headline {
    let outcome = ctx.outcome;
    let fixes = outcome.applied.len();
    let files = counted(
        outcome.files_modified.len() + outcome.files_deleted.len(),
        "file",
    );
    let unsafe_fixes = outcome
        .applied
        .iter()
        .filter(|fix| fix.safety == FixSafety::Unsafe)
        .count();
    let name = ctx.name.clone();
    let mut headline = match (outcome.dry_run, fixes) {
        (true, 0) => Headline::new(Mark::Absent, name, "dry run")
            .fact("no fix to write")
            .fact("nothing written"),
        (true, _) => {
            let planned = match unsafe_fixes {
                0 => counted(fixes, "safe fix"),
                some => format!("{} ({some} unsafe)", counted(fixes, "fix")),
            };
            Headline::new(Mark::Absent, name, "dry run")
                .fact(format!("{planned} in {files}"))
                .fact("nothing written")
        }
        (false, 0) => match outcome.skipped.is_empty() && ctx.user_skipped.is_empty() {
            true => Headline::new(Mark::Done, name, "finished").fact("nothing to fix"),
            false => Headline::new(Mark::Caution, name, "finished").fact("nothing written"),
        },
        (false, _) => {
            let mark = match outcome.skipped.is_empty() {
                true => Mark::Done,
                false => Mark::Caution,
            };
            let mut written = format!("{} written in {files}", counted(fixes, "fix"));
            if unsafe_fixes > 0 {
                written.push_str(&format!(" ({unsafe_fixes} unsafe)"));
            }
            Headline::new(mark, name, "finished").fact(written)
        }
    };
    if ctx.cascade && !outcome.dry_run {
        headline = headline.fact(counted(outcome.iterations as usize, "round"));
    }
    headline.edge(figures::latency(ctx.elapsed))
}

/// Lines the whole diff adds and removes.
fn diff_lines(diff: &str) -> LineDelta {
    parse_diff_line_counts(diff)
        .into_values()
        .map(|(added, removed)| LineDelta {
            added: added as usize,
            removed: removed as usize,
        })
        .sum()
}

/// Fixes of one check and one safety, the way the page lists them.
struct Batch<'a> {
    check: Check,
    safety: FixSafety,
    fixes: Vec<&'a Fixing>,
}

impl Batch<'_> {
    /// The batch's verb, how many fixes of which check, and the lines they
    /// change: `remove · 9 unused · −117`.
    fn heading(&self) -> String {
        let mut said = format!(
            "{} · {} {}",
            fix_verb(self.check),
            self.fixes.len(),
            self.check.as_str()
        );
        if in_place(&self.fixes) {
            let files: HashSet<Option<&ProjectPath>> =
                self.fixes.iter().map(|fix| fix.path()).collect();
            said.push_str(&format!(" in {}", counted(files.len(), "file")));
        }
        if self.safety == FixSafety::Unsafe {
            said.push_str(" · unsafe");
        }
        let lines = signed(self.fixes.iter().map(|fix| fix.planned.lines).sum());
        if !lines.is_empty() {
            said.push_str(&format!(" · {lines}"));
        }
        said
    }
}

/// `fixed` grouped by check and safety, each group where its first fix
/// stands.
fn batches(fixed: &[Fixing]) -> Vec<Batch<'_>> {
    let mut batches: Vec<Batch<'_>> = Vec::new();
    for fixing in fixed {
        let (check, safety) = (fixing.planned.fix.check, fixing.planned.fix.safety);
        match batches
            .iter_mut()
            .find(|batch| batch.check == check && batch.safety == safety)
        {
            Some(batch) => batch.fixes.push(fixing),
            None => batches.push(Batch {
                check,
                safety,
                fixes: vec![fixing],
            }),
        }
    }
    batches
}

/// Whether every fix edits one line in place, so the fixes read best one
/// file at a time.
fn in_place(fixes: &[&Fixing]) -> bool {
    fixes.iter().all(|fix| {
        fix.planned.lines
            == LineDelta {
                added: 1,
                removed: 1,
            }
    })
}

/// Every fix named: one row per file with the names it edits when each fix
/// edits one line in place, otherwise one row per fix, largest first.
fn fix_table(fixes: &[&Fixing]) -> Table {
    if in_place(fixes) {
        let mut files: BTreeMap<String, Vec<&Fixing>> = BTreeMap::new();
        for fix in fixes {
            files.entry(fix.place().0).or_default().push(fix);
        }
        let mut files: Vec<(String, Vec<&Fixing>)> = files.into_iter().collect();
        files.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        return Table::new(vec![
            Column::new("", Holds::Words),
            Column::new("", Holds::Prose),
        ])
        .rows(files.into_iter().map(|(path, mut fixes)| {
            fixes.sort_by_key(|fix| fix.place().1);
            let names: Vec<String> = fixes
                .iter()
                .map(|fix| format!("`{}`", name_of(&fix.finding)))
                .collect();
            Row::new(vec![Cell::plain(path), Cell::plain(names.join(" "))])
        }));
    }
    let mut fixes = fixes.to_vec();
    fixes.sort_by(|a, b| {
        b.size()
            .cmp(&a.size())
            .then_with(|| a.place().cmp(&b.place()))
    });
    Table::new(vec![
        Column::new("", Holds::Words),
        Column::new("", Holds::Rest),
        Column::new("", Holds::Figure),
    ])
    .rows(fixes.into_iter().map(|fix| {
        let (path, line) = fix.place();
        let place = match line {
            0 => path,
            line => format!("{path}:{line}"),
        };
        Row::new(vec![
            Cell::plain(place),
            Cell::plain(fix.what.as_str()),
            Cell::toned(Tone::Muted, signed(fix.planned.lines)),
        ])
    }))
}

/// Fixes kndo planned but did not write: those the guard turned back, and
/// those the reader skipped in `kndo fix -i`.
fn not_written(mut doc: Doc, ctx: &FixViewCtx<'_>) -> Doc {
    let skipped = &ctx.outcome.skipped;
    if !skipped.is_empty() {
        doc = doc
            .with(Block::Heading(format!(
                "skipped · {} kndo could not write",
                counted(skipped.len(), "fix")
            )))
            .with(Marked::new(
                Mark::Caution,
                skipped
                    .iter()
                    .map(|skip| format!("{}: {}", skip.title, skip.reason))
                    .collect::<Vec<_>>(),
            ));
    }
    if !ctx.user_skipped.is_empty() {
        doc = doc
            .with(Block::Heading(format!(
                "skipped by you · {}",
                counted(ctx.user_skipped.len(), "fix")
            )))
            .with(Marked::new(
                Mark::Skipped,
                ctx.user_skipped
                    .iter()
                    .map(|(path, title)| format!("{path} · {title}"))
                    .collect::<Vec<_>>(),
            ));
    }
    doc
}

/// Findings kndo plans no fix for because it is not certain enough to edit,
/// per check and confidence: the heading with the reason, and the names.
fn left_alone(report: &Report, triage: &Triage) -> Vec<(String, String)> {
    let mut groups: Vec<((Check, Confidence), Vec<&Finding>)> = Vec::new();
    for (at, finding) in report.findings.iter().enumerate() {
        if triage.fix(at).is_some() || certain_enough_to_edit(finding) {
            continue;
        }
        let key = (finding.check, finding.confidence);
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, members)) => members.push(finding),
            None => groups.push((key, vec![finding])),
        }
    }
    groups
        .into_iter()
        .map(|((check, confidence), members)| {
            let heading = format!(
                "left alone · {} {} {} `{}`: {}",
                members.len(),
                check.as_str(),
                plural(members.len(), "is", "are"),
                confidence.as_str(),
                no_fix_said(members[0])
            );
            let names: Vec<String> = members
                .iter()
                .map(|f| format!("`{}`", name_of(f)))
                .collect();
            (heading, names.join(" "))
        })
        .collect()
}

/// What the second analysis found: how many findings remain, the new ones
/// grouped by check and file, and the warnings that were there before.
fn what_is_left(doc: Doc, ctx: &FixViewCtx<'_>, left: &Left) -> Doc {
    let findings = &left.report.findings;
    let heading = match findings.len() {
        0 => "what is left · no findings".to_string(),
        n => format!(
            "what is left · {}: {}",
            counted(n, "finding"),
            by_severity(findings)
        ),
    };
    let before: HashSet<&FindingId> = ctx.before.findings.iter().map(|f| &f.id).collect();
    let mut lines = Vec::new();
    for group in new_groups(left, &before) {
        lines.extend(group.lines(ctx, left));
    }
    lines.extend(
        as_they_were(findings, &before)
            .map(|said| Line::new().plain(INDENT).push(Tone::Muted, said)),
    );
    let doc = doc.with(Block::Heading(heading));
    match lines.is_empty() {
        true => doc,
        false => doc.with(Block::Lines(lines)),
    }
}

/// `86 warnings, 187 info`.
fn by_severity(findings: &[Finding]) -> String {
    [
        (Severity::Error, "error", "errors"),
        (Severity::Warning, "warning", "warnings"),
        (Severity::Info, "info", "info"),
    ]
    .into_iter()
    .filter_map(|(severity, one, many)| {
        let count = findings.iter().filter(|f| f.severity == severity).count();
        (count > 0).then(|| format!("{count} {}", plural(count, one, many)))
    })
    .collect::<Vec<_>>()
    .join(", ")
}

/// New findings of one check in one file, at one confidence, sharing
/// whether kndo has a fix for them.
struct NewGroup {
    check: Check,
    place: String,
    path: Option<ProjectPath>,
    findings: Vec<usize>,
}

fn new_groups(left: &Left, before: &HashSet<&FindingId>) -> Vec<NewGroup> {
    type Key = (Check, String, Confidence, Option<FixSafety>);
    let mut groups: Vec<(Key, NewGroup)> = Vec::new();
    for (at, finding) in left.report.findings.iter().enumerate() {
        if before.contains(&finding.id) {
            continue;
        }
        let path = path_of(&finding.subject).cloned();
        let place = match &path {
            Some(path) => path.to_string(),
            None => place_of(finding),
        };
        let key: Key = (
            finding.check,
            place.clone(),
            finding.confidence,
            left.triage.fix(at).map(|planned| planned.fix.safety),
        );
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, group)) => group.findings.push(at),
            None => groups.push((
                key,
                NewGroup {
                    check: finding.check,
                    place,
                    path,
                    findings: vec![at],
                },
            )),
        }
    }
    groups.into_iter().map(|(_, group)| group).collect()
}

impl NewGroup {
    /// Three lines: how many are new and the fix that left them, where they
    /// are with what kndo knows of them, and their names.
    fn lines(&self, ctx: &FixViewCtx<'_>, left: &Left) -> [Line; 3] {
        let members: Vec<&Finding> = self
            .findings
            .iter()
            .filter_map(|&at| left.report.findings.get(at))
            .collect();
        let first = members[0];
        let mut said = format!("{} new {}", self.findings.len(), self.check.as_str());
        let here: Vec<&Fixing> = ctx
            .fixed
            .iter()
            .filter(|fix| self.path.is_some() && fix.path() == self.path.as_ref())
            .collect();
        let same: Vec<&Fixing> = here
            .iter()
            .copied()
            .filter(|fix| fix.planned.fix.check == self.check)
            .collect();
        let by = match same.is_empty() {
            true => here,
            false => same,
        };
        if let Some(fix) = by.first() {
            let names = match by.len() {
                1 => format!("`{}`", name_of(&fix.finding)),
                n => format!("`{}` and {} more", name_of(&fix.finding), n - 1),
            };
            said.push(' ');
            said.push_str(&left_by(fix.planned.fix.check, &names, by.len()));
        }
        let planned: Vec<&PlannedFix> = self
            .findings
            .iter()
            .filter_map(|&at| left.triage.fix(at))
            .collect();
        let fix = planned.first().map(|first| {
            (
                first.fix.safety,
                planned.iter().map(|planned| planned.lines).sum(),
            )
        });
        let place = with_facts(
            Line::new().plain(INDENT).plain(INDENT).plain(&self.place),
            &crate::views::finding_label(first),
            first.confidence.as_str(),
            fix,
        );
        let mut by_line = members.clone();
        by_line.sort_by_key(|f| f.lines.map(|lines| lines.start));
        let names: Vec<String> = by_line
            .iter()
            .map(|f| format!("`{}`", name_of(f)))
            .collect();
        [
            lead(first.severity).plain(said),
            place,
            Line::new()
                .plain(INDENT)
                .plain(INDENT)
                .plain(names.join(" ")),
        ]
    }
}

/// The warnings and errors that were there before the fixes, per check:
/// `the 4 `probable` unused and the 77 unresolved-import are as they were`.
fn as_they_were(findings: &[Finding], before: &HashSet<&FindingId>) -> Option<String> {
    let mut groups: Vec<(Check, Vec<&Finding>)> = Vec::new();
    for finding in findings {
        if finding.severity == Severity::Info || !before.contains(&finding.id) {
            continue;
        }
        match groups.iter_mut().find(|(check, _)| *check == finding.check) {
            Some((_, members)) => members.push(finding),
            None => groups.push((finding.check, vec![finding])),
        }
    }
    let total: usize = groups.iter().map(|(_, members)| members.len()).sum();
    let said: Vec<String> = groups
        .iter()
        .map(|(check, members)| {
            let confidence = members[0].confidence;
            let shared = members.iter().all(|f| f.confidence == confidence);
            match shared && confidence != Confidence::Certain {
                true => format!(
                    "the {} `{}` {}",
                    members.len(),
                    confidence.as_str(),
                    check.as_str()
                ),
                false => format!("the {} {}", members.len(), check.as_str()),
            }
        })
        .collect();
    let (last, rest) = said.split_last()?;
    let listed = match rest.is_empty() {
        true => last.clone(),
        false => format!("{} and {last}", rest.join(", ")),
    };
    Some(format!(
        "{listed} {}",
        plural(total, "is as it was", "are as they were")
    ))
}

/// The commands that come next, with the path and flags the reader typed.
fn next(ctx: &FixViewCtx<'_>) -> Next {
    let outcome = ctx.outcome;
    let fixes = outcome.applied.len();
    let mut next = Next::new();
    let mut cascades = false;
    if outcome.dry_run && fixes > 0 {
        next.push(
            ctx.rerun.fix(""),
            format!("write the {}", counted(fixes, "fix")),
        );
        next.push(ctx.rerun.fix("-i"), "decide each one");
        if !ctx.depth.reaches(Depth::Full) {
            next.push(
                ctx.rerun.fix("--dry-run --full"),
                format!(
                    "the whole diff, {}",
                    counted(outcome.unified_diff.lines().count(), "line")
                ),
            );
        }
    }
    if let Some(left) = ctx.left {
        let before: HashSet<&FindingId> = ctx.before.findings.iter().map(|f| &f.id).collect();
        let fresh: Vec<&PlannedFix> = left
            .report
            .findings
            .iter()
            .enumerate()
            .filter(|(_, f)| !before.contains(&f.id))
            .filter_map(|(at, _)| left.triage.fix(at))
            .filter(|planned| planned.fix.safety == FixSafety::Safe)
            .collect();
        if !fresh.is_empty() && !ctx.cascade {
            let check = fresh[0].fix.check;
            let one_check = fresh.iter().all(|planned| planned.fix.check == check);
            next.push(
                ctx.rerun.fix("--cascade"),
                cascade_said(one_check.then_some(check), fresh.len()),
            );
            cascades = true;
        }
        if ctx.in_git && fixes > 0 {
            next.push(ctx.rerun.git_diff(), "read what was written");
        }
        let remain = left.report.findings.len();
        if remain > 0 {
            next.push(
                ctx.rerun.check(&ctx.rerun.only, None),
                format!("the {remain} that remain"),
            );
        }
    }
    if !ctx.gated.is_empty() {
        next.push(
            ctx.rerun.fix("--unsafe --dry-run"),
            format!(
                "see the {} {} left out",
                ctx.gated.len(),
                plural(ctx.gated.len(), "unsafe fix", "unsafe fixes")
            ),
        );
    }
    let overlapped = outcome
        .skipped
        .iter()
        .filter(|skip| skip.reason.contains("--cascade"))
        .count();
    if overlapped > 0 && !ctx.cascade && !cascades {
        next.push(
            ctx.rerun.fix("--cascade"),
            format!(
                "write the {} that overlapped, a round at a time",
                overlapped
            ),
        );
    }
    next
}

/// A line of the unified diff in the tone of what it does.
fn diff_line(line: &str) -> Line {
    let tone = if line.starts_with("--- ") || line.starts_with("+++ ") || line.starts_with("@@") {
        Tone::Muted
    } else if line.starts_with('+') {
        Tone::Added
    } else if line.starts_with('-') {
        Tone::Removed
    } else {
        Tone::Plain
    };
    Line::new().push(tone, line)
}

use kndo::FixPreview;
use surco_cli::interact::{
    DiffAction, DiffFix, DiffReviewer, NoAnswer, PromptHost, emit_noted, hold,
};
use surco_core::components::Noted;

/// Outcome of an interactive [`review_fixes_interactively`] session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteractiveReview {
    pub chosen: Vec<Fix>,
    pub user_skipped: Vec<(ProjectPath, String)>,
    pub quit_early: bool,
    pub cancelled: bool,
}

/// Build a [`DiffFix`] card payload from a planned [`Fix`] and its [`FixPreview`].
pub fn build_diff_fix(
    index: usize,
    total: usize,
    fix: &Fix,
    preview: &FixPreview,
    finding: Option<&Finding>,
) -> DiffFix {
    let mut df = DiffFix::new(&fix.title, preview.path.as_str(), &preview.proposed)
        .header("kndo fix")
        .progress(index + 1, total)
        .safe(fix.safety == FixSafety::Safe)
        .start_line(preview.start_line);

    if let Some(line) = preview.line {
        df = df.line(line);
    }
    if let Some(reason) = concise_reason(fix, preview, finding) {
        df = df.reason(reason);
    }
    if let Some(existing) = &preview.existing {
        df = df.existing(existing.clone());
    }
    if let Some(detail) = preview.verification.verified_detail() {
        df = df.verified(detail);
    }
    df
}

/// Drive interactive `kndo fix -i` confirmation over `surco_cli::interact::DiffReviewer`.
pub fn review_fixes_interactively<H: PromptHost + ?Sized>(
    host: &mut H,
    items: &[(Fix, DiffFix)],
) -> Result<InteractiveReview, String> {
    if items.is_empty() {
        return Ok(InteractiveReview::default());
    }
    if !host.is_attended() {
        return Err(
            "interactive fix review (`kndo fix -i`) requires an interactive terminal (use `--dry-run` to preview or omit `-i` to apply safe fixes)".to_string(),
        );
    }

    let mut review = InteractiveReview::default();
    let mut auto_accept_safe = false;

    for (idx, (fix, diff_fix)) in items.iter().enumerate() {
        if auto_accept_safe && fix.safety == FixSafety::Safe {
            review.chosen.push(fix.clone());
            continue;
        }

        let remaining_safe = items[idx + 1..]
            .iter()
            .filter(|(f, _)| f.safety == FixSafety::Safe)
            .count();
        let allow_all = fix.safety == FixSafety::Safe && remaining_safe > 0;
        let mut reviewer = DiffReviewer::new(diff_fix.clone()).allow_apply_all(allow_all);

        let decision = match hold(host, &mut reviewer) {
            Ok(decision) => decision,
            Err(NoAnswer::Declined) => {
                review.chosen.clear();
                review.user_skipped.clear();
                review.cancelled = true;
                return Ok(review);
            }
            Err(NoAnswer::Interrupted) => {
                return Err("interactive fix review interrupted".to_string());
            }
            Err(NoAnswer::Unreadable(err)) => {
                return Err(format!("interactive fix review failed: {err}"));
            }
            Err(NoAnswer::Failed(msg)) => {
                return Err(format!("interactive fix review failed: {msg}"));
            }
        };

        if let Ok((columns, _)) = host.size() {
            let look = host.look(columns);
            let noted = match decision.action {
                DiffAction::Apply => Noted::new(Mark::Done, format!("applied {}", diff_fix.path)),
                DiffAction::Skip => Noted::new(Mark::Skipped, format!("skipped {}", diff_fix.path)),
                DiffAction::ApplyAllSafe => Noted::new(
                    Mark::Done,
                    format!("applied {} and remaining safe fixes", diff_fix.path),
                ),
                DiffAction::Quit => Noted::new(Mark::Caution, "stopped interactive review"),
            };
            let _ = emit_noted(host, &noted, &look);
        }

        match decision.action {
            DiffAction::Apply => {
                review.chosen.push(fix.clone());
            }
            DiffAction::Skip => {
                review
                    .user_skipped
                    .push((ProjectPath::new(&diff_fix.path), fix.title.clone()));
            }
            DiffAction::ApplyAllSafe => {
                review.chosen.push(fix.clone());
                auto_accept_safe = true;
            }
            DiffAction::Quit => {
                for (rem_fix, rem_df) in &items[idx..] {
                    if auto_accept_safe && rem_fix.safety == FixSafety::Safe {
                        review.chosen.push(rem_fix.clone());
                    } else {
                        review
                            .user_skipped
                            .push((ProjectPath::new(&rem_df.path), rem_fix.title.clone()));
                    }
                }
                review.quit_early = true;
                break;
            }
        }
    }

    Ok(review)
}

fn concise_reason(fix: &Fix, preview: &FixPreview, finding: Option<&Finding>) -> Option<String> {
    let base = match finding {
        Some(f) if !f.message.trim().is_empty() => truncate_chars(f.message.trim(), 72),
        _ => fix.check.as_str().to_string(),
    };
    let extra = if preview.files_touched > 1 {
        Some(format!("{} files", preview.files_touched))
    } else if preview.edits_count > 1 {
        Some(format!("{} edits", preview.edits_count))
    } else {
        None
    };
    Some(match extra {
        Some(tag) => format!("{base}; {tag}"),
        None => base,
    })
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

fn parse_hunk_header(line: &str) -> Option<(usize, usize)> {
    let rest = line.strip_prefix("@@ -")?;
    let (old_part, after_old) = rest.split_once(" +")?;
    let (new_part, _) = after_old.split_once(" @@")?;
    let old_cnt = old_part
        .split_once(',')
        .map_or(Some(1), |(_, c)| c.parse::<usize>().ok())?;
    let new_cnt = new_part
        .split_once(',')
        .map_or(Some(1), |(_, c)| c.parse::<usize>().ok())?;
    Some((old_cnt, new_cnt))
}

fn parse_diff_line_counts(unified_diff: &str) -> BTreeMap<String, (u64, u64)> {
    let mut counts: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut current: Option<String> = None;
    let mut in_hunk: Option<(usize, usize)> = None;

    for line in unified_diff.lines() {
        if let Some((ref mut old_rem, ref mut new_rem)) = in_hunk {
            if line.starts_with('\\') {
                continue;
            }
            if let Some(ref path) = current {
                let entry = counts.entry(path.clone()).or_insert((0, 0));
                if line.starts_with('+') {
                    entry.0 += 1;
                    *new_rem = new_rem.saturating_sub(1);
                } else if line.starts_with('-') {
                    entry.1 += 1;
                    *old_rem = old_rem.saturating_sub(1);
                } else {
                    *old_rem = old_rem.saturating_sub(1);
                    *new_rem = new_rem.saturating_sub(1);
                }
            } else {
                if line.starts_with('+') {
                    *new_rem = new_rem.saturating_sub(1);
                } else if line.starts_with('-') {
                    *old_rem = old_rem.saturating_sub(1);
                } else {
                    *old_rem = old_rem.saturating_sub(1);
                    *new_rem = new_rem.saturating_sub(1);
                }
            }
            if *old_rem == 0 && *new_rem == 0 {
                in_hunk = None;
            }
            continue;
        }

        if let Some(rest) = line.strip_prefix("--- ") {
            let p = rest.strip_prefix("a/").unwrap_or(rest).trim();
            if p != "/dev/null" {
                current = Some(p.to_string());
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("+++ ") {
            let p = rest.strip_prefix("b/").unwrap_or(rest).trim();
            if p != "/dev/null" {
                current = Some(p.to_string());
            }
            continue;
        }
        if let Some(hunk) = parse_hunk_header(line) {
            if hunk != (0, 0) {
                in_hunk = Some(hunk);
            }
            continue;
        }
    }

    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use kndo::{Check, FileOp, FixOptions, FixVerification, Kndo, Span, Subject, TextEdit};
    use surco_cli::interact::MockHost;
    use surco_core::{Glyphs, Look, Stroke};
    use surco_test::TestDriver;

    fn sample_ts_workspace() -> kndo::Workspace {
        Kndo::from_memory([
            (
                "package.json",
                r#"{
  "name": "demo",
  "private": true,
  "main": "src/entry.ts",
  "dependencies": {
    "chalk": "^5.0.0",
    "left-pad": "^1.3.0"
  }
}
"#,
            ),
            (
                "src/entry.ts",
                r#"import chalk from "chalk";
import { roundCents } from "./calc";

console.log(chalk.green("ok"), roundCents(1.234));
"#,
            ),
            (
                "src/calc.ts",
                r#"// Internal rounding helper
export function roundCents(n: number): number {
  return Math.round(n * 100) / 100;
}
export function helperUsed(): number {
  return roundCents(2);
}
"#,
            ),
            (
                "src/dead.ts",
                r#"export function neverCalled(): number {
  return 42;
}
"#,
            ),
        ])
        .expect("workspace")
    }

    #[test]
    fn inspect_fix_produces_treesitter_manifest_rejected_and_delete_previews() {
        let ws = sample_ts_workspace();
        let report = ws.check(kndo::analyze::CheckOptions::default());
        let finding_by_id: BTreeMap<_, _> = report.findings.iter().map(|f| (&f.id, f)).collect();
        let fixes = ws
            .plan_fixes_for_report(
                &report,
                &FixOptions {
                    include_unsafe: true,
                    ..FixOptions::default()
                },
            )
            .expect("plan fixes");

        let mut saw_ts = false;
        let mut saw_manifest = false;
        let mut saw_delete = false;

        for f in &fixes {
            let preview = ws.inspect_fix(f).expect("inspect fix");
            let df = build_diff_fix(
                0,
                fixes.len(),
                f,
                &preview,
                finding_by_id.get(&f.finding_id).copied(),
            );
            assert_eq!(df.header.as_deref(), Some("kndo fix"));
            match &preview.verification {
                FixVerification::TreeSitter {
                    language_id,
                    after_errors,
                    ..
                } => {
                    assert_eq!(*language_id, "typescript");
                    assert_eq!(*after_errors, 0);
                    assert_eq!(
                        preview.verification.verified_detail().as_deref(),
                        Some("tree-sitter-typescript: 0 errors")
                    );
                    saw_ts = true;
                }
                FixVerification::ManifestValid { label } => {
                    assert_eq!(*label, "JSON valid");
                    assert_eq!(
                        preview.verification.verified_detail().as_deref(),
                        Some("JSON valid")
                    );
                    saw_manifest = true;
                }
                FixVerification::NotApplicable => {
                    if matches!(f.ops.first(), Some(FileOp::DeleteFile { .. })) {
                        assert!(preview.proposed.is_empty());
                        assert!(preview.existing.is_some());
                        saw_delete = true;
                    }
                }
                FixVerification::Rejected { reason } => {
                    panic!("unexpected rejection for valid fix: {reason}");
                }
            }
        }
        assert!(saw_ts, "expected Tree-sitter verified TS fix");
        assert!(saw_manifest, "expected JSON valid manifest fix");
        assert!(saw_delete, "expected DeleteFile fix preview");

        // Construct a fix that breaks TypeScript syntax and verify Rejected
        let bad_fix = Fix {
            finding_id: kndo::FindingId::derive(
                Check::Unused,
                None,
                &Subject::File {
                    path: ProjectPath::new("src/calc.ts"),
                },
            ),
            check: Check::Unused,
            title: "broken edit".to_string(),
            safety: FixSafety::Safe,
            ops: vec![FileOp::Edit(TextEdit {
                path: ProjectPath::new("src/calc.ts"),
                span: Span::new(26, 42),
                replacement: "(((".to_string(),
            })],
        };
        let bad_preview = ws.inspect_fix(&bad_fix).expect("inspect bad fix");
        assert!(matches!(
            bad_preview.verification,
            FixVerification::Rejected { .. }
        ));
        assert!(bad_preview.verification.verified_detail().is_none());
    }

    #[test]
    fn parse_diff_line_counts_handles_double_dash_and_plus_code_lines() {
        let diff = "\
--- a/src/query.sql
+++ b/src/query.sql
@@ -1,3 +1,3 @@
 SELECT 1;
--- legacy SQL comment
+++ added marker line
 SELECT 2;
";
        let counts = parse_diff_line_counts(diff);
        assert_eq!(counts.get("src/query.sql"), Some(&(1, 1)));
        assert_eq!(counts.len(), 1);
    }

    fn make_test_items() -> Vec<(Fix, DiffFix)> {
        let f1 = Fix {
            finding_id: kndo::FindingId::derive(
                Check::InternalOnly,
                None,
                &Subject::File {
                    path: ProjectPath::new("src/orders/calc.ts"),
                },
            ),
            check: Check::InternalOnly,
            title: "Remove unused export keyword from `roundCents`".to_string(),
            safety: FixSafety::Safe,
            ops: vec![FileOp::Edit(TextEdit {
                path: ProjectPath::new("src/orders/calc.ts"),
                span: Span::new(0, 7),
                replacement: String::new(),
            })],
        };
        let df1 = DiffFix::new(
            &f1.title,
            "src/orders/calc.ts",
            "// Internal rounding helper\nfunction roundCents(n: number): number {\n  return Math.round(n * 100) / 100;\n}",
        )
        .header("kndo fix")
        .progress(1, 3)
        .safe(true)
        .line(19)
        .start_line(18)
        .reason("only used inside this file")
        .existing("// Internal rounding helper\nexport function roundCents(n: number): number {\n  return Math.round(n * 100) / 100;\n}")
        .verified("tree-sitter-typescript: 0 errors");

        let f2 = Fix {
            finding_id: kndo::FindingId::derive(
                Check::Unused,
                None,
                &Subject::File {
                    path: ProjectPath::new("src/auth/legacy.ts"),
                },
            ),
            check: Check::Unused,
            title: "Remove unused function `deadFn`".to_string(),
            safety: FixSafety::Safe,
            ops: vec![FileOp::Edit(TextEdit {
                path: ProjectPath::new("src/auth/legacy.ts"),
                span: Span::new(0, 10),
                replacement: String::new(),
            })],
        };
        let df2 = DiffFix::new(&f2.title, "src/auth/legacy.ts", "")
            .header("kndo fix")
            .progress(2, 3)
            .safe(true)
            .line(10)
            .start_line(10)
            .reason("never referenced")
            .existing("export function deadFn() { return 1; }")
            .verified("tree-sitter-typescript: 0 errors");

        let f3 = Fix {
            finding_id: kndo::FindingId::derive(
                Check::UnusedDependency,
                None,
                &Subject::Dependency {
                    unit: "demo".into(),
                    package: "moment".into(),
                },
            ),
            check: Check::UnusedDependency,
            title: "Remove unused dependency `moment`".to_string(),
            safety: FixSafety::Unsafe,
            ops: vec![FileOp::Edit(TextEdit {
                path: ProjectPath::new("package.json"),
                span: Span::new(0, 10),
                replacement: String::new(),
            })],
        };
        let df3 = DiffFix::new(&f3.title, "package.json", "")
            .header("kndo fix")
            .progress(3, 3)
            .safe(false)
            .line(8)
            .start_line(8)
            .reason("declared but never imported")
            .existing("    \"moment\": \"^2.30.1\",")
            .verified("JSON valid");

        vec![(f1, df1), (f2, df2), (f3, df3)]
    }

    #[test]
    fn diff_reviewer_renders_card_and_ascii_via_test_driver() {
        let items = make_test_items();
        let reviewer = DiffReviewer::new(items[0].1.clone()).allow_apply_all(true);
        let driver = TestDriver::interact(reviewer, 96, 26).expect("interact driver");
        driver.check_contains("kndo fix").expect("header");
        driver.check_contains("needs you").expect("pill");
        driver
            .check_contains("src/orders/calc.ts:19")
            .expect("location");
        driver
            .check_contains("tree-sitter-typescript: 0 errors")
            .expect("verification");
        driver
            .check_contains("apply all")
            .expect("apply all option");

        let ascii_host = MockHost::new(90, 26)
            .with_look(Look {
                glyphs: Glyphs::Ascii,
                ..Look::default()
            })
            .with_attended(true);
        let reviewer_ascii = DiffReviewer::new(items[0].1.clone()).allow_apply_all(true);
        let ascii_driver =
            TestDriver::interact_with_host(reviewer_ascii, ascii_host).expect("ascii driver");
        ascii_driver.check_ascii().expect("pure ASCII card");
    }

    #[test]
    fn review_fixes_interactively_handles_y_n_a_q_esc_ctrl_c_eof_and_unattended() {
        let items = make_test_items();

        // Unattended non-TTY returns error
        let mut unattended = MockHost::new(90, 26).with_attended(false);
        let err = review_fixes_interactively(&mut unattended, &items).unwrap_err();
        assert!(err.contains("requires an interactive terminal"), "{err}");

        // Empty items returns cleanly even when unattended
        let empty = review_fixes_interactively(&mut unattended, &[]).expect("empty ok");
        assert!(empty.chosen.is_empty());
        assert!(!empty.cancelled);

        // `y`, `n`, `y` across safe + unsafe
        let mut host_yny = MockHost::new(96, 26);
        host_yny.push_strokes([
            Stroke::Insert('y'),
            Stroke::Insert('n'),
            Stroke::Insert('y'),
        ]);
        let run_yny = TestDriver::run_interact(host_yny, |h| {
            Ok(review_fixes_interactively(h, &items).expect("yny"))
        })
        .expect("run yny");
        assert_eq!(run_yny.scrollback().len(), 3);
        let res_yny = run_yny.into_result().expect("yny result");
        assert_eq!(res_yny.chosen.len(), 2);
        assert_eq!(res_yny.user_skipped.len(), 1);

        // `a` on Safe item 1 auto-accepts Safe item 2, then prompts on Unsafe item 3 (`n`)
        let mut host_a_n = MockHost::new(96, 26);
        host_a_n.push_strokes([Stroke::Insert('a'), Stroke::Insert('n')]);
        let run_a_n = TestDriver::run_interact(host_a_n, |h| {
            Ok(review_fixes_interactively(h, &items).expect("a then n"))
        })
        .expect("run a_n");
        let res_a_n = run_a_n.into_result().expect("a_n result");
        assert_eq!(res_a_n.chosen.len(), 2);
        assert_eq!(res_a_n.user_skipped.len(), 1);
        assert_eq!(res_a_n.user_skipped[0].0.as_str(), "package.json");

        // `y` then `q` applies first and skips remaining 2
        let mut host_yq = MockHost::new(96, 26);
        host_yq.push_strokes([Stroke::Insert('y'), Stroke::Insert('q')]);
        let res_yq = review_fixes_interactively(&mut host_yq, &items).expect("yq");
        assert_eq!(res_yq.chosen.len(), 1);
        assert_eq!(res_yq.user_skipped.len(), 2);
        assert!(res_yq.quit_early);

        // `Esc` (`Stroke::Decline`) cancels with zero chosen
        let mut host_esc = MockHost::new(96, 26);
        host_esc.push_strokes([Stroke::Insert('y'), Stroke::Decline]);
        let res_esc = review_fixes_interactively(&mut host_esc, &items).expect("esc");
        assert!(res_esc.cancelled);
        assert!(res_esc.chosen.is_empty());

        // `Ctrl-C` (`Stroke::Interrupt`) aborts with error
        let mut host_int = MockHost::new(96, 26);
        host_int.push_stroke(Stroke::Interrupt);
        let err_int = review_fixes_interactively(&mut host_int, &items).unwrap_err();
        assert!(err_int.contains("interrupted"), "{err_int}");

        // UnexpectedEof returns error
        let mut host_eof = MockHost::new(96, 26).with_eof_on_empty(true);
        let err_eof = review_fixes_interactively(&mut host_eof, &items).unwrap_err();
        assert!(err_eof.contains("failed"), "{err_eof}");
    }

    #[test]
    fn review_fixes_interactively_a_then_q_applies_trailing_safe_and_skips_unsafe() {
        let mut items = make_test_items();
        // Reorder to [Safe, Unsafe, Safe]
        items.swap(1, 2);
        assert_eq!(items[0].0.safety, FixSafety::Safe);
        assert_eq!(items[1].0.safety, FixSafety::Unsafe);
        assert_eq!(items[2].0.safety, FixSafety::Safe);

        // `a` on Safe[0], then `q` on Unsafe[1] -> both Safe items chosen, Unsafe[1] skipped
        let mut host_aq = MockHost::new(96, 26);
        host_aq.push_strokes([Stroke::Insert('a'), Stroke::Insert('q')]);
        let run_aq = TestDriver::run_interact(host_aq, |h| {
            Ok(review_fixes_interactively(h, &items).expect("a then q"))
        })
        .expect("run a_q");
        let res_aq = run_aq.into_result().expect("a_q result");
        assert!(res_aq.quit_early);
        assert!(!res_aq.cancelled);
        assert_eq!(res_aq.chosen.len(), 2);
        assert_eq!(res_aq.chosen[0].title, items[0].0.title);
        assert_eq!(res_aq.chosen[1].title, items[2].0.title);
        assert_eq!(res_aq.user_skipped.len(), 1);
        assert_eq!(res_aq.user_skipped[0].0.as_str(), "package.json");
        assert_eq!(res_aq.chosen.len() + res_aq.user_skipped.len(), items.len());

        // `y` on Safe[0], then `q` on Unsafe[1] -> only Safe[0] chosen; Unsafe[1] and Safe[2] skipped
        let mut host_yq = MockHost::new(96, 26);
        host_yq.push_strokes([Stroke::Insert('y'), Stroke::Insert('q')]);
        let res_yq = review_fixes_interactively(&mut host_yq, &items).expect("y then q");
        assert!(res_yq.quit_early);
        assert_eq!(res_yq.chosen.len(), 1);
        assert_eq!(res_yq.user_skipped.len(), 2);

        // `a` on Safe[0], then `Esc` on Unsafe[1] -> cancelled, 0 chosen
        let mut host_a_esc = MockHost::new(96, 26);
        host_a_esc.push_strokes([Stroke::Insert('a'), Stroke::Decline]);
        let res_a_esc = review_fixes_interactively(&mut host_a_esc, &items).expect("a then esc");
        assert!(res_a_esc.cancelled);
        assert!(res_a_esc.chosen.is_empty());
        assert!(res_a_esc.user_skipped.is_empty());

        // `a` on Safe[0], then `Ctrl-C` on Unsafe[1] -> interrupted error
        let mut host_a_int = MockHost::new(96, 26);
        host_a_int.push_strokes([Stroke::Insert('a'), Stroke::Interrupt]);
        let err_a_int = review_fixes_interactively(&mut host_a_int, &items).unwrap_err();
        assert!(err_a_int.contains("interrupted"), "{err_a_int}");
    }
}
