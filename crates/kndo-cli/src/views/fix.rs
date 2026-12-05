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
//!
//! `kndo fix -i` asks about one fix at a time on a Surco card: the finding's
//! message, where it is, the lines the edit changes, and what the syntax
//! guard found. Surco's card has no key that unfolds a cut change, so the
//! card says how many lines it leaves out, and `--dry-run --full` shows them.

use crate::views::check::Rerun;
use crate::views::counted;
use crate::views::finding::{
    RowLayout, UNCERTAIN, append_facts, cascade_hint, finding_row, fix_verb, indented_mark,
    kind_and_name, name_of, new_findings_origin, path_of, place_of, plural, signed_delta,
};
use kndo::fix::RUN_AGAIN;
use kndo::{
    Check, Confidence, FileOp, Finding, FindingId, Fix, FixOutcome, FixPreview, FixSafety,
    FixVerification, LineDelta, PlannedFix, ProjectPath, Report, Severity, SkippedFix, Triage,
    Workspace, certain_enough_to_edit, drop_fixes_missing_dependencies,
};
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;
use surco_cli::Terminal;
use surco_cli::interact::{
    CardAction, CardOutcome, CardPrompt, DiffAction, NoAnswer, PromptHost, emit_noted, hold,
};
use surco_core::components::{
    Cell, Column, Gist, Headline, Holds, Legend, Marked, Next, Noted, Prose, Row, Table,
};
use surco_core::figures;
use surco_core::width::INDENT;
use surco_core::{Answerable, Block, Depth, Doc, Glyphs, InAscii, Line, Look, Mark, Press, Stroke};
use surco_tokens::Tone;

/// A fix kndo planned and the finding it answers, with what it edits said
/// while the workspace still holds it.
#[derive(Debug, Clone)]
pub struct FixEntry {
    finding: Finding,
    planned: PlannedFix,
    /// What the fix edits, its kind before its name: method `push_commit`.
    target: String,
}

impl FixEntry {
    /// The fixes `triage` planned that `include` accepts, in the order the
    /// triage gives. `ws` is the workspace `report` was raised in.
    pub fn from_triage(
        ws: &Workspace,
        report: &Report,
        triage: &Triage,
        include: impl Fn(&Fix) -> bool,
    ) -> Vec<FixEntry> {
        triage
            .groups()
            .iter()
            .flat_map(|group| &group.findings)
            .filter_map(|&at| {
                let planned = triage.fix(at)?;
                let finding = report.findings.get(at)?;
                include(&planned.fix).then(|| FixEntry {
                    finding: finding.clone(),
                    planned: planned.clone(),
                    target: kind_and_name(ws, finding),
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
pub struct SyntaxGuardSummary {
    /// By grammar: how many edits it read, and the syntax errors left in
    /// each file they edit.
    grammars: BTreeMap<&'static str, (usize, BTreeMap<ProjectPath, usize>)>,
    /// Manifest edits, by what their reader checked: `JSON valid`.
    manifests: BTreeMap<&'static str, usize>,
    /// Fixes that delete a whole file, which leave nothing to parse.
    deleted_files: usize,
    /// Whether kndo read the files again after writing them.
    reparsed: bool,
}

impl SyntaxGuardSummary {
    /// Each fix checked on its own before anything is written.
    pub fn planned(ws: &Workspace, fixes: &[Fix]) -> Self {
        let mut summary = Self::default();
        for fix in fixes {
            let Ok(preview) = ws.inspect_fix(fix) else {
                continue;
            };
            match preview.verification {
                FixVerification::TreeSitter {
                    language_id,
                    after_errors,
                    ..
                } => summary.record(language_id, preview.path, after_errors),
                FixVerification::ManifestValid { label } => {
                    *summary.manifests.entry(label).or_default() += 1;
                }
                FixVerification::NotApplicable | FixVerification::Rejected { .. } => {
                    summary.deleted_files += usize::from(deletes_file(fix));
                }
            }
        }
        summary
    }

    /// The files each written fix edits, read again from disk. `ws` reads
    /// the project as written.
    pub fn written(ws: &Workspace, fixes: &[Fix]) -> Self {
        let mut summary = Self {
            reparsed: true,
            ..Self::default()
        };
        for fix in fixes {
            let edited = fix.ops.iter().find_map(|op| match op {
                FileOp::Edit(edit) => Some(&edit.path),
                FileOp::DeleteFile { .. } => None,
            });
            let Some(path) = edited else {
                summary.deleted_files += usize::from(deletes_file(fix));
                continue;
            };
            if let Some(errors) = ws.syntax_errors(path) {
                summary.record(errors.language_id, path.clone(), errors.count);
            } else if let Some(root) = ws.root_dir()
                && let Ok(bytes) = std::fs::read(root.join(path.as_str()))
                && let Some(Ok(label)) = ws.validate_manifest_bytes(path, &bytes)
            {
                *summary.manifests.entry(label).or_default() += 1;
            }
        }
        summary
    }

    fn record(&mut self, grammar: &'static str, path: ProjectPath, errors: usize) {
        let (edits, files) = self.grammars.entry(grammar).or_default();
        *edits += 1;
        files.insert(path, errors);
    }

    /// What the guard found, said for `fixes` fixes: `all 40 edits parse
    /// with 0 syntax errors (tree-sitter-rust)`.
    fn lines(&self, fixes: usize) -> Vec<String> {
        let mut lines = Vec::new();
        let read: usize = self.grammars.values().map(|(edits, _)| edits).sum();
        if read > 0 {
            let errors: usize = self
                .grammars
                .values()
                .flat_map(|(_, files)| files.values())
                .sum();
            let verb = match (self.reparsed, read) {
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
            let mut line = format!("{} {verb} with {found}", count_phrase(read, fixes, "edit"));
            if !self.reparsed {
                let grammars: Vec<String> = self
                    .grammars
                    .keys()
                    .map(|grammar| format!("tree-sitter-{grammar}"))
                    .collect();
                line.push_str(&format!(" ({})", grammars.join(", ")));
            }
            lines.push(line);
        }
        for (label, &count) in &self.manifests {
            let are = plural(count, "is", "are");
            lines.push(format!(
                "{} {are} {label}",
                count_phrase(count, fixes, "manifest edit")
            ));
        }
        if self.deleted_files > 0 {
            lines.push(format!(
                "{} deleted whole",
                count_phrase(self.deleted_files, fixes, "file")
            ));
        }
        lines
    }
}

/// `count` of `noun` out of `of`: `the edit`, `both edits`, `all 40 edits`,
/// `3 edits`.
fn count_phrase(count: usize, of: usize, noun: &str) -> String {
    match (count, of) {
        (1, 1) => format!("the {noun}"),
        (2, 2) => format!("both {noun}s"),
        (count, of) if count == of => format!("all {count} {noun}s"),
        (count, _) => counted(count, noun),
    }
}

fn deletes_file(fix: &Fix) -> bool {
    fix.ops
        .iter()
        .any(|op| matches!(op, FileOp::DeleteFile { .. }))
}

/// The project analysed again after the fixes were written.
pub struct Reanalysis {
    pub report: Report,
    pub triage: Triage,
}

/// Everything the `kndo fix` page says.
pub struct FixViewCtx<'a> {
    pub name: String,
    /// The analysis the first round of fixes was planned from.
    pub initial_report: &'a Report,
    pub initial_triage: &'a Triage,
    /// The fixes the run wrote, or would write on a dry run, in triage order.
    pub fixes: &'a [FixEntry],
    /// Unsafe fixes left out because the run had no `--unsafe`.
    pub gated_unsafe: &'a [FixEntry],
    pub outcome: &'a FixOutcome,
    pub syntax_guard: &'a SyntaxGuardSummary,
    /// Fixes the reader skipped in `kndo fix -i`: the file and the fix title.
    pub user_skipped: &'a [(ProjectPath, String)],
    /// The second analysis; `None` on a dry run.
    pub reanalysis: Option<&'a Reanalysis>,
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
    let lines = diff_line_delta(&outcome.unified_diff);
    if !signed_delta(lines).is_empty() {
        changed.push(format!("{} lines", signed_delta(lines)));
    }
    changed.extend(ctx.syntax_guard.lines(outcome.applied.len()));
    if !changed.is_empty() {
        // Wrapped rather than cut: every part of the line is a fact.
        doc = doc.with(Gist {
            said: changed.join(" · "),
            on_one_row: false,
        });
    }

    let full = ctx.depth.reaches(Depth::Full);
    if outcome.dry_run || full {
        for batch in batches(ctx.fixes) {
            doc = doc
                .with(Block::Heading(batch.heading()))
                .with(fix_table(&batch.fixes));
        }
        if !outcome.covered.is_empty() {
            let names: Vec<String> = outcome
                .covered
                .iter()
                .map(|covered| {
                    let finding = ctx
                        .initial_report
                        .findings
                        .iter()
                        .find(|f| f.id == covered.finding_id);
                    finding.map_or_else(|| covered.title.clone(), |f| format!("`{}`", name_of(f)))
                })
                .collect();
            doc = doc
                .with(Block::Heading(format!(
                    "removed with the code they sit in · {}",
                    counted(names.len(), "fix")
                )))
                .with(Prose(names.join(" ")));
        }
    }
    doc = append_skipped(doc, ctx);
    if outcome.dry_run {
        if !ctx.gated_unsafe.is_empty() {
            let gated_unsafe: Vec<&FixEntry> = ctx.gated_unsafe.iter().collect();
            doc = doc
                .with(Block::Heading(format!(
                    "left out · {} {}: kndo writes them only with --unsafe",
                    ctx.gated_unsafe.len(),
                    plural(ctx.gated_unsafe.len(), "unsafe fix", "unsafe fixes")
                )))
                .with(fix_table(&gated_unsafe));
        }
        for (heading, names) in uncertain_groups(ctx.initial_report, ctx.initial_triage) {
            doc = doc.with(Block::Heading(heading)).with(Prose(names));
        }
    }
    if let Some(reanalysis) = ctx.reanalysis {
        doc = append_reanalysis(doc, ctx, reanalysis);
    }
    if full && !outcome.unified_diff.trim().is_empty() {
        doc = doc
            .with(Block::Heading(format!(
                "diff · {}",
                counted(outcome.unified_diff.lines().count(), "line")
            )))
            .with(Block::Lines(
                outcome.unified_diff.lines().map(styled_diff_line).collect(),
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
fn diff_line_delta(diff: &str) -> LineDelta {
    parse_diff_lines(diff)
        .iter()
        .map(|row| LineDelta {
            added: usize::from(row.added),
            removed: usize::from(!row.added),
        })
        .sum()
}

/// Fixes of one check and one safety, the way the page lists them.
struct Batch<'a> {
    check: Check,
    safety: FixSafety,
    fixes: Vec<&'a FixEntry>,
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
        if edits_in_place(&self.fixes) {
            let files: HashSet<Option<&ProjectPath>> =
                self.fixes.iter().map(|fix| fix.path()).collect();
            said.push_str(&format!(" in {}", counted(files.len(), "file")));
        }
        if self.safety == FixSafety::Unsafe {
            said.push_str(" · unsafe");
        }
        let lines = signed_delta(self.fixes.iter().map(|fix| fix.planned.lines).sum());
        if !lines.is_empty() {
            said.push_str(&format!(" · {lines}"));
        }
        said
    }
}

/// `fixes` grouped by check and safety, each group where its first fix
/// stands.
fn batches(fixes: &[FixEntry]) -> Vec<Batch<'_>> {
    let mut batches: Vec<Batch<'_>> = Vec::new();
    for entry in fixes {
        let (check, safety) = (entry.planned.fix.check, entry.planned.fix.safety);
        match batches
            .iter_mut()
            .find(|batch| batch.check == check && batch.safety == safety)
        {
            Some(batch) => batch.fixes.push(entry),
            None => batches.push(Batch {
                check,
                safety,
                fixes: vec![entry],
            }),
        }
    }
    batches
}

/// Whether every fix edits one line in place, so the fixes read best one
/// file at a time.
fn edits_in_place(fixes: &[&FixEntry]) -> bool {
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
fn fix_table(fixes: &[&FixEntry]) -> Table {
    if edits_in_place(fixes) {
        let mut files: BTreeMap<String, Vec<&FixEntry>> = BTreeMap::new();
        for fix in fixes {
            files.entry(fix.place().0).or_default().push(fix);
        }
        let mut files: Vec<(String, Vec<&FixEntry>)> = files.into_iter().collect();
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
            Cell::plain(fix.target.as_str()),
            Cell::toned(Tone::Muted, signed_delta(fix.planned.lines)),
        ])
    }))
}

/// Fixes kndo planned but did not write: those the guard turned back, and
/// those the reader skipped in `kndo fix -i`.
fn append_skipped(mut doc: Doc, ctx: &FixViewCtx<'_>) -> Doc {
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
fn uncertain_groups(report: &Report, triage: &Triage) -> Vec<(String, String)> {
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
                "left alone · {} {} {} `{}`: {UNCERTAIN}",
                members.len(),
                check.as_str(),
                plural(members.len(), "is", "are"),
                confidence.as_str(),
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
fn append_reanalysis(doc: Doc, ctx: &FixViewCtx<'_>, reanalysis: &Reanalysis) -> Doc {
    let findings = &reanalysis.report.findings;
    let heading = match findings.len() {
        0 => "what is left · no findings".to_string(),
        n => format!(
            "what is left · {}: {}",
            counted(n, "finding"),
            severity_counts(findings)
        ),
    };
    let initial_ids: HashSet<&FindingId> =
        ctx.initial_report.findings.iter().map(|f| &f.id).collect();
    let mut lines = Vec::new();
    for group in new_groups(reanalysis, &initial_ids) {
        lines.extend(group.lines(ctx, reanalysis).into_iter().flatten());
    }
    lines.extend(
        unchanged_summary(findings, &initial_ids)
            .map(|said| Line::new().plain(INDENT).push(Tone::Muted, said)),
    );
    let doc = doc.with(Block::Heading(heading));
    match lines.is_empty() {
        true => doc,
        false => doc.with(Block::Lines(lines)),
    }
}

/// `86 warnings, 187 info`.
fn severity_counts(findings: &[Finding]) -> String {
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

fn new_groups(reanalysis: &Reanalysis, initial_ids: &HashSet<&FindingId>) -> Vec<NewGroup> {
    type Key = (Check, String, Confidence, Option<FixSafety>);
    let mut groups: Vec<(Key, NewGroup)> = Vec::new();
    for (at, finding) in reanalysis.report.findings.iter().enumerate() {
        if initial_ids.contains(&finding.id) {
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
            reanalysis.triage.fix(at).map(|planned| planned.fix.safety),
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
    fn lines(&self, ctx: &FixViewCtx<'_>, reanalysis: &Reanalysis) -> Option<[Line; 3]> {
        let members: Vec<&Finding> = self
            .findings
            .iter()
            .filter_map(|&at| reanalysis.report.findings.get(at))
            .collect();
        let first = *members.first()?;
        let mut said = format!("{} new {}", self.findings.len(), self.check.as_str());
        let here: Vec<&FixEntry> = ctx
            .fixes
            .iter()
            .filter(|fix| self.path.is_some() && fix.path() == self.path.as_ref())
            .collect();
        let same: Vec<&FixEntry> = here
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
            said.push_str(&new_findings_origin(
                fix.planned.fix.check,
                &names,
                by.len(),
            ));
        }
        let planned: Vec<&PlannedFix> = self
            .findings
            .iter()
            .filter_map(|&at| reanalysis.triage.fix(at))
            .collect();
        let fix = planned.first().map(|first| {
            (
                first.fix.safety,
                planned.iter().map(|planned| planned.lines).sum(),
            )
        });
        let place = append_facts(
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
        Some([
            indented_mark(first.severity).plain(said),
            place,
            Line::new()
                .plain(INDENT)
                .plain(INDENT)
                .plain(names.join(" ")),
        ])
    }
}

/// The warnings and errors that were there before the fixes, per check:
/// `the 4 `probable` unused and the 77 unresolved-import are as they were`.
fn unchanged_summary(findings: &[Finding], initial_ids: &HashSet<&FindingId>) -> Option<String> {
    let mut groups: Vec<(Check, Vec<&Finding>)> = Vec::new();
    for finding in findings {
        if finding.severity == Severity::Info || !initial_ids.contains(&finding.id) {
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
            let shared = members.first().map(|f| f.confidence).filter(|&confidence| {
                confidence != Confidence::Certain
                    && members.iter().all(|f| f.confidence == confidence)
            });
            match shared {
                Some(confidence) => format!(
                    "the {} `{}` {}",
                    members.len(),
                    confidence.as_str(),
                    check.as_str()
                ),
                None => format!("the {} {}", members.len(), check.as_str()),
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
    if let Some(reanalysis) = ctx.reanalysis {
        let initial_ids: HashSet<&FindingId> =
            ctx.initial_report.findings.iter().map(|f| &f.id).collect();
        let fresh: Vec<&PlannedFix> = reanalysis
            .report
            .findings
            .iter()
            .enumerate()
            .filter(|(_, f)| !initial_ids.contains(&f.id))
            .filter_map(|(at, _)| reanalysis.triage.fix(at))
            .filter(|planned| planned.fix.safety == FixSafety::Safe)
            .collect();
        if let Some(first) = fresh.first()
            && !ctx.cascade
        {
            let check = first.fix.check;
            let one_check = fresh.iter().all(|planned| planned.fix.check == check);
            next.push(
                ctx.rerun.fix("--cascade"),
                cascade_hint(one_check.then_some(check), fresh.len()),
            );
            cascades = true;
        }
        if ctx.in_git && fixes > 0 {
            next.push(ctx.rerun.git_diff(), "read what was written");
        }
        let remain = reanalysis.report.findings.len();
        if remain > 0 {
            next.push(
                ctx.rerun.check(&ctx.rerun.only, None),
                format!("the {remain} that remain"),
            );
        }
    }
    if !ctx.gated_unsafe.is_empty() {
        next.push(
            ctx.rerun.fix("--unsafe --dry-run"),
            format!(
                "see the {} {} left out",
                ctx.gated_unsafe.len(),
                plural(ctx.gated_unsafe.len(), "unsafe fix", "unsafe fixes")
            ),
        );
    }
    let overlapped = outcome
        .skipped
        .iter()
        .filter(|skip| skip.reason.ends_with(RUN_AGAIN))
        .count();
    if overlapped > 0 && !outcome.dry_run && !cascades {
        next.push(
            ctx.rerun.fix(""),
            format!("write the {overlapped} that overlapped"),
        );
    }
    next
}

/// A line of the unified diff in the tone of what it does.
fn styled_diff_line(line: &str) -> Line {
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

/// One changed line of a unified diff: the file, its line number (in the
/// file before for a removed line, after for an added one), whether it was
/// added, and its text.
struct DiffLine<'a> {
    path: &'a str,
    line: usize,
    added: bool,
    text: &'a str,
}

/// Every added and removed line of `diff`. Reads each hunk by the line
/// counts its header gives, so a removed line that begins `--` is still a
/// removed line.
fn parse_diff_lines(diff: &str) -> Vec<DiffLine<'_>> {
    let mut lines = Vec::new();
    let mut path = "";
    // Where the hunk stands in the file before and after, and how many of
    // its lines each has left.
    let (mut old, mut new): ((usize, usize), (usize, usize)) = ((0, 0), (0, 0));
    for line in diff.lines() {
        if old.1 > 0 || new.1 > 0 {
            match line.as_bytes().first() {
                Some(b'\\') => {}
                Some(sign @ (b'-' | b'+')) => {
                    let added = *sign == b'+';
                    let side = match added {
                        true => &mut new,
                        false => &mut old,
                    };
                    lines.push(DiffLine {
                        path,
                        line: side.0,
                        added,
                        text: &line[1..],
                    });
                    *side = (side.0 + 1, side.1.saturating_sub(1));
                }
                _ => {
                    old = (old.0 + 1, old.1.saturating_sub(1));
                    new = (new.0 + 1, new.1.saturating_sub(1));
                }
            }
            continue;
        }
        if let Some(named) = line
            .strip_prefix("--- ")
            .or_else(|| line.strip_prefix("+++ "))
        {
            if named != "/dev/null" {
                path = named
                    .strip_prefix("a/")
                    .or_else(|| named.strip_prefix("b/"))
                    .unwrap_or(named);
            }
            continue;
        }
        if let Some((before, after)) = parse_hunk_header(line) {
            (old, new) = (before, after);
        }
    }
    lines
}

/// `@@ -a,b +c,d @@`: where a hunk starts in the file before and after, and
/// how many lines it spans in each.
fn parse_hunk_header(line: &str) -> Option<((usize, usize), (usize, usize))> {
    let rest = line.strip_prefix("@@ -")?;
    let (before, rest) = rest.split_once(" +")?;
    let (after, _) = rest.split_once(" @@")?;
    let span = |part: &str| -> Option<(usize, usize)> {
        match part.split_once(',') {
            Some((at, count)) => Some((at.parse().ok()?, count.parse().ok()?)),
            None => Some((part.parse().ok()?, 1)),
        }
    };
    Some((span(before)?, span(after)?))
}

/// A fix put to the reader in `kndo fix -i`: the fix, the finding it
/// answers, and what writing it would change.
#[derive(Debug, Clone)]
pub struct Proposal {
    pub fix: Fix,
    pub finding: Option<Finding>,
    pub preview: FixPreview,
}

impl Proposal {
    /// One proposal per fix, in the order given. `report` holds the
    /// findings the fixes answer.
    pub fn from_fixes(
        ws: &Workspace,
        report: &Report,
        fixes: &[Fix],
    ) -> Result<Vec<Proposal>, String> {
        fixes
            .iter()
            .map(|fix| {
                Ok(Proposal {
                    finding: report
                        .findings
                        .iter()
                        .find(|f| f.id == fix.finding_id)
                        .cloned(),
                    preview: ws.inspect_fix(fix).map_err(|e| e.to_string())?,
                    fix: fix.clone(),
                })
            })
            .collect()
    }

    /// Where the fix edits and what kndo knows of its finding, as the row
    /// `kndo check` draws it: `path:line › Owner · check · confidence`.
    fn place(&self) -> String {
        if let Some(finding) = &self.finding
            && let Some(row) = finding_row(finding, None, RowLayout::Page { with_id: false }).get(1)
        {
            return row.text().trim().to_string();
        }
        match self.preview.line {
            Some(line) => format!("{}:{line}", self.preview.path),
            None => self.preview.path.to_string(),
        }
    }

    /// The lines the fix changes in the file it edits first, cut to what a
    /// card shows: up to two above the finding's line and three from it
    /// on, each run closed by how many lines it leaves out.
    fn change_lines(&self, room: usize, glyphs: Glyphs) -> Vec<Line> {
        let rows: Vec<DiffLine<'_>> = parse_diff_lines(&self.preview.unified_diff)
            .into_iter()
            .filter(|row| row.path == self.preview.path.as_str())
            .collect();
        let from = self
            .finding
            .as_ref()
            .and_then(|f| f.lines)
            .map_or(0, |lines| lines.start as usize);
        let width = rows
            .iter()
            .map(|row| row.line.to_string().len())
            .max()
            .unwrap_or(1);
        let numbered = |at: String| {
            Line::new()
                .push(Tone::Muted, format!("{INDENT}{at:>width$} "))
                .push(Tone::Faint, format!("{} ", glyphs.gutter()))
        };
        let (above, rest): (Vec<&DiffLine<'_>>, Vec<&DiffLine<'_>>) =
            rows.iter().partition(|row| row.line < from);
        let mut lines = Vec::new();
        for (run, most) in [(above, 2), (rest, 3)] {
            // A run one row longer than `most` shows that row instead of a
            // line saying one more.
            let (shown, hidden) = match run.split_at_checked(most) {
                Some((shown, hidden)) if hidden.len() > 1 => (shown, hidden),
                _ => (run.as_slice(), &[][..]),
            };
            for row in shown {
                let (tone, sign) = match row.added {
                    true => (Tone::Added, "+"),
                    false => (Tone::Removed, "−"),
                };
                lines.push(
                    numbered(row.line.to_string())
                        .push(tone, format!("{sign}{}", row.text))
                        .cut(room, glyphs),
                );
            }
            if !hidden.is_empty() {
                let done = match (
                    hidden.iter().all(|row| !row.added),
                    hidden.iter().all(|row| row.added),
                ) {
                    (true, _) => "removed",
                    (_, true) => "added",
                    _ => "changed",
                };
                lines.push(numbered(String::new()).push(
                    Tone::Muted,
                    format!(
                        "{} {} {done}",
                        glyphs.ellipsis(),
                        counted(hidden.len(), "more line")
                    ),
                ));
            }
        }
        let others = self.preview.files_touched.saturating_sub(1);
        if others > 0 {
            lines.push(numbered(String::new()).push(
                Tone::Muted,
                format!("{} and {} more", glyphs.ellipsis(), counted(others, "file")),
            ));
        }
        lines
    }

    /// What the syntax guard found when it parsed the file after the edit.
    fn verification_line(&self) -> Line {
        let (word, tone, said) = match &self.preview.verification {
            FixVerification::TreeSitter {
                language_id,
                before_errors,
                after_errors,
            } => {
                let mut said = format!(
                    "the file parses with {after_errors} syntax {} after the edit",
                    plural(*after_errors, "error", "errors")
                );
                if *before_errors > 0 {
                    said.push_str(&format!(", {before_errors} before it"));
                }
                said.push_str(&format!(" (tree-sitter-{language_id})"));
                ("verified", Mark::Done.tone(), said)
            }
            FixVerification::ManifestValid { label } => (
                "verified",
                Mark::Done.tone(),
                format!("{} is {label} after the edit", self.preview.path),
            ),
            FixVerification::Rejected { reason } => {
                ("rejected", Mark::Failed.tone(), reason.clone())
            }
            FixVerification::NotApplicable => match deletes_file(&self.fix) {
                true => (
                    "deletes",
                    Tone::Muted,
                    "the whole file, so nothing is left to parse".to_string(),
                ),
                false => (
                    "unparsed",
                    Tone::Muted,
                    "no grammar kndo knows reads this file".to_string(),
                ),
            },
        };
        Line::new().push(tone, word).plain("  ").plain(said)
    }
}

/// One `kndo fix -i` card: a headline saying which fix of how many, above a
/// Surco card that asks about it. `kndo explore` asks about one fix with
/// the same card.
pub(crate) struct FixCard {
    proposal: Proposal,
    /// The fixes written with it, which remove the code its finding depends
    /// on.
    with: Vec<Fix>,
    headline: Headline,
    prompt: CardPrompt<DiffAction>,
    legend: Legend,
}

impl FixCard {
    /// The card for `proposal`, written `with` the fixes it needs, fix `at`
    /// (from 0) of `total`. `chosen` fixes are already set to be written;
    /// `then_safe` safe fixes come after it.
    pub(crate) fn new(
        proposal: Proposal,
        with: Vec<Fix>,
        (at, total): (usize, usize),
        chosen: usize,
        then_safe: usize,
    ) -> Self {
        let safe = proposal.fix.safety == FixSafety::Safe;
        let headline = Headline::new(Mark::NeedsYou, "kndo fix", "needs you")
            .fact(format!("fix {} of {total}", at + 1))
            .fact(proposal.fix.safety.as_str());
        let skip = match at + 1 < total {
            true => format!("leave it and go to fix {} of {total}", at + 2),
            false => "leave it".to_string(),
        };
        let quit = match chosen {
            0 => "stop here: nothing has been written".to_string(),
            n => format!("stop here and write only the {} chosen", counted(n, "fix")),
        };
        let apply = match with.len() {
            0 => format!("write the edit to {}", proposal.preview.path),
            n => format!("write it and the {} it needs", counted(n, "fix")),
        };
        let mut actions = vec![
            CardAction::new("apply", DiffAction::Apply)
                .said(apply)
                .shortcut('y'),
            CardAction::new("skip", DiffAction::Skip)
                .said(skip)
                .shortcut('n'),
        ];
        let mut legend = Legend::new()
            .arrows("choose")
            .key("enter", "confirm")
            .key("y", "apply")
            .key("n", "skip");
        if safe && then_safe > 0 {
            let those = match then_safe == total - at - 1 {
                true => then_safe.to_string(),
                false => counted(then_safe, "safe fix"),
            };
            actions.push(
                CardAction::new("apply all", DiffAction::ApplyAllSafe)
                    .said(format!("write this one and the {those} that remain"))
                    .shortcut('a'),
            );
            legend = legend.key("a", "all");
        }
        actions.push(
            CardAction::new("quit", DiffAction::Quit)
                .said(quit)
                .shortcut('q'),
        );
        let question = match &proposal.finding {
            Some(finding) => finding.message.to_string(),
            None => proposal.fix.title.clone(),
        };
        let prompt = CardPrompt::new(question, actions)
            .about_line(proposal.place())
            .emit_noted(false);
        Self {
            proposal,
            with,
            headline,
            prompt,
            legend: legend.key("q", "quit"),
        }
    }
}

impl FixCard {
    /// The fix the card asks about, then those written with it.
    pub(crate) fn fixes(&self) -> Vec<Fix> {
        let mut fixes = vec![self.proposal.fix.clone()];
        fixes.extend(self.with.iter().cloned());
        fixes
    }

    /// The card itself, without the headline over it, at `look`'s width:
    /// the question, where the fix edits, the lines it changes, what the
    /// syntax guard found, and the choices.
    pub(crate) fn card(&self, look: &Look) -> Block {
        // The card's edge takes two cells of every row.
        let room = look.width.cells().saturating_sub(2);
        let mut card = match self.prompt.block(look) {
            Block::Card(card) => card,
            other => return other,
        };
        card.blocks = vec![
            Block::Lines(self.proposal.change_lines(room, look.glyphs)),
            Block::Lines(vec![self.proposal.verification_line()]),
        ];
        if !self.with.is_empty() {
            card.blocks.push(Block::Lines(
                self.with
                    .iter()
                    .map(|fix| {
                        Line::new()
                            .push(Tone::Muted, "with")
                            .plain("  ")
                            .plain(fix.title.as_str())
                            .cut(room, look.glyphs)
                    })
                    .collect(),
            ));
        }
        card.legend = self.legend.clone();
        Block::Card(card)
    }

    /// The keys the card takes, for a screen's legend.
    pub(crate) fn legend(&self) -> &Legend {
        &self.legend
    }
}

impl Answerable for FixCard {
    type Answer = CardOutcome<DiffAction>;

    fn press(&mut self, stroke: Stroke) -> Press<Self::Answer> {
        self.prompt.press(stroke)
    }

    fn typing(&self) -> bool {
        self.prompt.typing()
    }

    fn block(&self, look: &Look) -> Block {
        let drawn = |block: Block| {
            let block = match look.glyphs {
                Glyphs::Ascii => block.in_ascii(),
                Glyphs::Unicode => block,
            };
            Terminal::on(*look).block(&block)
        };
        let mut lines = drawn(Block::Headline(self.headline.clone()));
        lines.extend(drawn(self.card(look)));
        Block::Lines(lines)
    }
}

/// Outcome of an interactive [`review_fixes_interactively`] session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteractiveReview {
    pub chosen: Vec<Fix>,
    pub user_skipped: Vec<(ProjectPath, String)>,
    /// Fixes the review did not ask about, since a fix each needs was
    /// skipped, with what it needed.
    pub skipped: Vec<SkippedFix>,
    pub quit_early: bool,
    pub cancelled: bool,
}

/// `kndo fix -i`: one card per proposal, in order. Picking `apply all` on a
/// safe fix takes every safe fix after it without asking; unsafe ones still
/// get a card. A fix that needs one the reader skipped gets no card, since
/// kndo would not write it: `findings` are those the fixes answer.
pub fn review_fixes_interactively<H: PromptHost + ?Sized>(
    host: &mut H,
    ws: &Workspace,
    findings: &[Finding],
    proposals: &[Proposal],
) -> Result<InteractiveReview, String> {
    if proposals.is_empty() {
        return Ok(InteractiveReview::default());
    }
    if !host.is_attended() {
        return Err(
            "interactive fix review (`kndo fix -i`) requires an interactive terminal (use `--dry-run` to preview or omit `-i` to apply safe fixes)".to_string(),
        );
    }

    let mut review = InteractiveReview::default();
    let mut auto_accept_safe = false;
    let total = proposals.len();
    let mut declined: HashSet<&FindingId> = HashSet::new();
    for (at, proposal) in proposals.iter().enumerate() {
        let fix = &proposal.fix;
        if auto_accept_safe && fix.safety == FixSafety::Safe {
            review.chosen.push(fix.clone());
            continue;
        }
        if !declined.is_empty() {
            let mut kept: Vec<Fix> = proposals
                .iter()
                .filter(|p| !declined.contains(&p.fix.finding_id))
                .map(|p| p.fix.clone())
                .collect();
            let dropped = drop_fixes_missing_dependencies(ws, findings, &mut kept);
            if let Some(skip) = dropped.into_iter().find(|d| d.finding_id == fix.finding_id) {
                declined.insert(&fix.finding_id);
                review.skipped.push(skip);
                continue;
            }
        }
        let then_safe = proposals
            .iter()
            .skip(at + 1)
            .filter(|later| later.fix.safety == FixSafety::Safe)
            .count();
        let mut card = FixCard::new(
            proposal.clone(),
            Vec::new(),
            (at, total),
            review.chosen.len(),
            then_safe,
        );
        let action = match hold(host, &mut card) {
            Ok(outcome) => outcome.value,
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
            let noted = match action {
                DiffAction::Apply => Noted::new(Mark::Done, format!("apply · {}", fix.title)),
                DiffAction::Skip => Noted::new(Mark::Skipped, format!("skip · {}", fix.title)),
                DiffAction::ApplyAllSafe => Noted::new(
                    Mark::Done,
                    format!(
                        "apply · {} and the {} after it",
                        fix.title,
                        counted(then_safe, "safe fix")
                    ),
                ),
                DiffAction::Quit => Noted::new(Mark::Caution, "stopped the review"),
            };
            let noted = match look.glyphs {
                Glyphs::Ascii => noted.in_ascii(),
                Glyphs::Unicode => noted,
            };
            let _ = emit_noted(host, &noted, &look);
        }

        match action {
            DiffAction::Apply => review.chosen.push(fix.clone()),
            DiffAction::Skip => {
                declined.insert(&fix.finding_id);
                review
                    .user_skipped
                    .push((proposal.preview.path.clone(), fix.title.clone()));
            }
            DiffAction::ApplyAllSafe => {
                review.chosen.push(fix.clone());
                auto_accept_safe = true;
            }
            DiffAction::Quit => {
                for later in proposals.iter().skip(at) {
                    if auto_accept_safe && later.fix.safety == FixSafety::Safe {
                        review.chosen.push(later.fix.clone());
                    } else {
                        review
                            .user_skipped
                            .push((later.preview.path.clone(), later.fix.title.clone()));
                    }
                }
                review.quit_early = true;
                break;
            }
        }
    }
    Ok(review)
}

#[cfg(test)]
pub(crate) mod tests {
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
    fn parse_diff_lines_reads_hunks_by_their_counts() {
        let diff = "\
--- a/src/query.sql
+++ b/src/query.sql
@@ -1,3 +1,3 @@
 SELECT 1;
--- legacy SQL comment
+++ added marker line
 SELECT 2;
";
        let lines = parse_diff_lines(diff);
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|row| row.path == "src/query.sql"));
        assert_eq!((lines[0].line, lines[0].added), (2, false));
        assert_eq!(lines[0].text, "-- legacy SQL comment");
        assert_eq!((lines[1].line, lines[1].added), (2, true));
        assert_eq!(
            diff_line_delta(diff),
            LineDelta {
                added: 1,
                removed: 1
            }
        );
    }

    /// The sample's fixes as `kndo fix -i` puts them: two safe, then the
    /// unsafe manifest edit.
    fn proposals() -> Vec<Proposal> {
        let ws = sample_ts_workspace();
        let report = ws.check(kndo::analyze::CheckOptions::default());
        let mut fixes = ws
            .plan_fixes_for_report(
                &report,
                &FixOptions {
                    include_unsafe: true,
                    ..FixOptions::default()
                },
            )
            .expect("plan fixes");
        fixes.sort_by_key(|fix| fix.safety);
        let proposals = Proposal::from_fixes(&ws, &report, &fixes).expect("proposals");
        let safety: Vec<FixSafety> = proposals.iter().map(|p| p.fix.safety).collect();
        assert_eq!(
            safety,
            [FixSafety::Safe, FixSafety::Safe, FixSafety::Unsafe]
        );
        proposals
    }

    /// A proposal removing an eight-line method under a six-line doc
    /// comment, the finding at its first line.
    fn long_removal() -> Proposal {
        let subject = Subject::Symbol {
            path: ProjectPath::new("src/forge.rs"),
            owner: Some("Forge".into()),
            name: "push_commit".into(),
            nth: 0,
        };
        let finding = Finding::new(
            Check::Unused,
            kndo::Severity::Warning,
            kndo::Confidence::Certain,
            subject,
            Some(kndo::LineSpan::new(16, 23)),
            "method `push_commit` is never used",
        );
        let mut diff =
            "--- a/src/forge.rs\n+++ b/src/forge.rs\n@@ -8,16 +8,2 @@\n     }\n \n".to_string();
        for at in 10..16 {
            diff.push_str(&format!("-    /// doc line {at}\n"));
        }
        for at in 16..24 {
            diff.push_str(&format!("-    body line {at}\n"));
        }
        let fix = Fix {
            finding_id: finding.id.clone(),
            check: Check::Unused,
            title: "remove unused method `push_commit`".to_string(),
            safety: FixSafety::Safe,
            ops: vec![FileOp::Edit(TextEdit {
                path: ProjectPath::new("src/forge.rs"),
                span: Span::new(0, 1),
                replacement: String::new(),
            })],
        };
        Proposal {
            fix,
            finding: Some(finding),
            preview: FixPreview {
                path: ProjectPath::new("src/forge.rs"),
                line: Some(10),
                start_line: 10,
                existing: None,
                proposed: String::new(),
                files_touched: 1,
                edits_count: 1,
                verification: FixVerification::TreeSitter {
                    language_id: "rust",
                    before_errors: 0,
                    after_errors: 0,
                },
                unified_diff: diff,
            },
        }
    }

    fn unicode_host() -> MockHost {
        MockHost::new(100, 30)
            .with_look(Look {
                glyphs: Glyphs::Unicode,
                ..Look::default()
            })
            .with_attended(true)
    }

    #[test]
    fn fix_card_says_the_finding_where_it_is_and_what_the_edit_removes() {
        let proposal = long_removal();
        let card = FixCard::new(proposal.clone(), Vec::new(), (0, 40), 0, 39);
        let driver = TestDriver::interact_with_host(card, unicode_host()).expect("driver");
        for said in [
            "kndo fix · needs you · fix 1 of 40 · safe",
            "method `push_commit` is never used",
            "src/forge.rs:16 › Forge · unused · certain",
            "10 │ −    /// doc line 10",
            "11 │ −    /// doc line 11",
            "│ … 4 more lines removed",
            "16 │ −    body line 16",
            "18 │ −    body line 18",
            "│ … 5 more lines removed",
            "verified  the file parses with 0 syntax errors after the edit (tree-sitter-rust)",
            "apply      write the edit to src/forge.rs",
            "skip       leave it and go to fix 2 of 40",
            "apply all  write this one and the 39 that remain",
            "quit       stop here: nothing has been written",
            "y apply · n skip · a all · q quit",
        ] {
            driver.check_contains(said).expect(said);
        }
        assert!(driver.check_contains("doc line 12").is_err());
        assert!(driver.check_contains("body line 19").is_err());

        let ascii_host = MockHost::new(90, 30)
            .with_look(Look {
                glyphs: Glyphs::Ascii,
                ..Look::default()
            })
            .with_attended(true);
        let card = FixCard::new(proposal.clone(), Vec::new(), (0, 40), 0, 39);
        let ascii_driver = TestDriver::interact_with_host(card, ascii_host).expect("ascii driver");
        ascii_driver.check_ascii().expect("pure ASCII card");
    }

    #[test]
    fn fix_card_quit_says_what_it_writes_once_fixes_are_chosen() {
        let proposals = proposals();
        let last = proposals.last().expect("a proposal");
        let card = FixCard::new(last.clone(), Vec::new(), (2, 3), 2, 0);
        let driver = TestDriver::interact_with_host(card, unicode_host()).expect("driver");
        driver
            .check_contains("fix 3 of 3 · unsafe")
            .expect("unsafe fix");
        driver.check_contains("skip   leave it").expect("skip");
        driver
            .check_contains("stop here and write only the 2 fixes chosen")
            .expect("quit");
        driver
            .check_contains("package.json is JSON valid after the edit")
            .expect("manifest verification");
        assert!(driver.check_contains("apply all").is_err());
    }

    #[test]
    fn review_fixes_interactively_handles_y_n_a_q_esc_ctrl_c_eof_and_unattended() {
        let ws = sample_ts_workspace();
        let items = proposals();

        // Unattended non-TTY returns error
        let mut unattended = MockHost::new(90, 26).with_attended(false);
        let err = review_fixes_interactively(&mut unattended, &ws, &[], &items).unwrap_err();
        assert!(err.contains("requires an interactive terminal"), "{err}");

        // Empty items returns cleanly even when unattended
        let empty = review_fixes_interactively(&mut unattended, &ws, &[], &[]).expect("empty ok");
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
            Ok(review_fixes_interactively(h, &ws, &[], &items).expect("yny"))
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
            Ok(review_fixes_interactively(h, &ws, &[], &items).expect("a then n"))
        })
        .expect("run a_n");
        let res_a_n = run_a_n.into_result().expect("a_n result");
        assert_eq!(res_a_n.chosen.len(), 2);
        assert_eq!(res_a_n.user_skipped.len(), 1);
        assert_eq!(res_a_n.user_skipped[0].0.as_str(), "package.json");

        // `y` then `q` applies first and skips remaining 2
        let mut host_yq = MockHost::new(96, 26);
        host_yq.push_strokes([Stroke::Insert('y'), Stroke::Insert('q')]);
        let res_yq = review_fixes_interactively(&mut host_yq, &ws, &[], &items).expect("yq");
        assert_eq!(res_yq.chosen.len(), 1);
        assert_eq!(res_yq.user_skipped.len(), 2);
        assert!(res_yq.quit_early);

        // `Esc` (`Stroke::Decline`) cancels with zero chosen
        let mut host_esc = MockHost::new(96, 26);
        host_esc.push_strokes([Stroke::Insert('y'), Stroke::Decline]);
        let res_esc = review_fixes_interactively(&mut host_esc, &ws, &[], &items).expect("esc");
        assert!(res_esc.cancelled);
        assert!(res_esc.chosen.is_empty());

        // `Ctrl-C` (`Stroke::Interrupt`) aborts with error
        let mut host_int = MockHost::new(96, 26);
        host_int.push_stroke(Stroke::Interrupt);
        let err_int = review_fixes_interactively(&mut host_int, &ws, &[], &items).unwrap_err();
        assert!(err_int.contains("interrupted"), "{err_int}");

        // UnexpectedEof returns error
        let mut host_eof = MockHost::new(96, 26).with_eof_on_empty(true);
        let err_eof = review_fixes_interactively(&mut host_eof, &ws, &[], &items).unwrap_err();
        assert!(err_eof.contains("failed"), "{err_eof}");
    }

    /// A project where removing `legacy` needs `src/stale.ts`, the only
    /// file that imports it, deleted with it.
    pub(crate) const NEEDS_STALE: [(&str, &str); 4] = [
        (
            "package.json",
            "{\n  \"name\": \"needs\",\n  \"private\": true,\n  \"main\": \"src/main.ts\"\n}\n",
        ),
        (
            "src/main.ts",
            "import { other } from './h';\n\nexport function main(): number {\n  return other();\n}\n",
        ),
        (
            "src/h.ts",
            "export function other(): number {\n  return 3;\n}\n\n\
             export function legacy(): number {\n  return 5;\n}\n",
        ),
        (
            "src/stale.ts",
            "import { legacy } from './h';\n\nexport function stale(): number {\n  return legacy();\n}\n",
        ),
    ];

    #[test]
    fn review_fixes_interactively_asks_nothing_about_a_fix_whose_dependency_was_skipped() {
        let ws = Kndo::from_memory(NEEDS_STALE).expect("workspace");
        let report = ws.check(kndo::analyze::CheckOptions::default());
        let fixes = ws
            .plan_fixes_for_report(&report, &FixOptions::default())
            .expect("plan fixes");
        let mut items = Proposal::from_fixes(&ws, &report, &fixes).expect("proposals");
        // The file first, then the function only it imports.
        items.sort_by_key(|p| p.fix.title.contains("legacy"));
        let titles: Vec<&str> = items.iter().map(|p| p.fix.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "delete unused file `src/stale.ts`",
                "remove unused function `legacy`"
            ]
        );
        let mut host = MockHost::new(96, 26);
        host.push_strokes([Stroke::Insert('n')]);
        let run = TestDriver::run_interact(host, |h| {
            Ok(review_fixes_interactively(h, &ws, &report.findings, &items).expect("n"))
        })
        .expect("run n");
        assert_eq!(run.scrollback().len(), 1, "one card asked");
        let review = run.into_result().expect("n result");
        assert!(review.chosen.is_empty());
        assert_eq!(review.user_skipped.len(), 1);
        let skipped: Vec<(&str, &str)> = review
            .skipped
            .iter()
            .map(|skip| (skip.title.as_str(), skip.reason.as_str()))
            .collect();
        assert_eq!(
            skipped,
            [(
                "remove unused function `legacy`",
                "needs the fix for `src/stale.ts`, which is not written"
            )]
        );
    }

    #[test]
    fn review_fixes_interactively_a_then_q_applies_trailing_safe_and_skips_unsafe() {
        let ws = sample_ts_workspace();
        let mut items = proposals();
        // Reorder to [Safe, Unsafe, Safe]
        items.swap(1, 2);

        // `a` on Safe[0], then `q` on Unsafe[1] -> both Safe items chosen, Unsafe[1] skipped
        let mut host_aq = MockHost::new(96, 26);
        host_aq.push_strokes([Stroke::Insert('a'), Stroke::Insert('q')]);
        let run_aq = TestDriver::run_interact(host_aq, |h| {
            Ok(review_fixes_interactively(h, &ws, &[], &items).expect("a then q"))
        })
        .expect("run a_q");
        let res_aq = run_aq.into_result().expect("a_q result");
        assert!(res_aq.quit_early);
        assert!(!res_aq.cancelled);
        assert_eq!(res_aq.chosen.len(), 2);
        assert_eq!(res_aq.chosen[0].title, items[0].fix.title);
        assert_eq!(res_aq.chosen[1].title, items[2].fix.title);
        assert_eq!(res_aq.user_skipped.len(), 1);
        assert_eq!(res_aq.user_skipped[0].0.as_str(), "package.json");
        assert_eq!(res_aq.chosen.len() + res_aq.user_skipped.len(), items.len());

        // `y` on Safe[0], then `q` on Unsafe[1] -> only Safe[0] chosen; Unsafe[1] and Safe[2] skipped
        let mut host_yq = MockHost::new(96, 26);
        host_yq.push_strokes([Stroke::Insert('y'), Stroke::Insert('q')]);
        let res_yq = review_fixes_interactively(&mut host_yq, &ws, &[], &items).expect("y then q");
        assert!(res_yq.quit_early);
        assert_eq!(res_yq.chosen.len(), 1);
        assert_eq!(res_yq.user_skipped.len(), 2);

        // `a` on Safe[0], then `Esc` on Unsafe[1] -> cancelled, 0 chosen
        let mut host_a_esc = MockHost::new(96, 26);
        host_a_esc.push_strokes([Stroke::Insert('a'), Stroke::Decline]);
        let res_a_esc =
            review_fixes_interactively(&mut host_a_esc, &ws, &[], &items).expect("a then esc");
        assert!(res_a_esc.cancelled);
        assert!(res_a_esc.chosen.is_empty());
        assert!(res_a_esc.user_skipped.is_empty());

        // `a` on Safe[0], then `Ctrl-C` on Unsafe[1] -> interrupted error
        let mut host_a_int = MockHost::new(96, 26);
        host_a_int.push_strokes([Stroke::Insert('a'), Stroke::Interrupt]);
        let err_a_int = review_fixes_interactively(&mut host_a_int, &ws, &[], &items).unwrap_err();
        assert!(err_a_int.contains("interrupted"), "{err_a_int}");
    }
}
