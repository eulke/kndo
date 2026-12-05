//! `kndo check` as a Surco `Doc`: a verdict on the first line, then the
//! findings in the piles [`Triage`] sorts them into by what each asks of the
//! reader.
//!
//! One page, three listings. The default sums each pile up and closes it with
//! the command that opens it. `--only` lists every finding of the checks it
//! names as two-line rows. `--full` opens every pile: warnings and errors with
//! their source and what kndo knows about them, info findings as rows. `--dig`
//! adds how the graph resolved and each finding's id. Every listing draws a
//! finding through [`finding_row`], so a finding reads the same wherever it
//! shows up, `--diff` and `--baseline` included. `--only cyclic` keeps its
//! diagram page.

use crate::views::finding::{
    RowLayout, cause_description, changed_lines, check_description, finding_row, fix_description,
    indented_mark, no_fix_reason, owner_of, path_of, place_of, plural, severity_noun,
    shared_severity, signed_delta, symbol_of,
};
use crate::views::{
    cache_label, counted, finding_label, format_cycle_chain, one_row, workspace_name,
};
use kndo::analyze::CheckOptions;
use kndo::{
    Check, Confidence, DiffReport, FileOp, FileRole, Finding, FindingId, Fix, FixOptions, FixPlan,
    FixSafety, Group, ImportResolution, ImportShape, ImportTiming, NoFix, NodeRef, Pile,
    PlannedFix, ProjectPath, Receiver, RefKind, Report, Resolution, Severity, Span, Subject,
    SymbolId, Triage, Workspace,
};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;
use surco_core::components::{
    Cell, Column, Fix as SurcoFix, Gist, Headline, Holds, Labelled, Marked, Next, Noted, Place,
    Problem, Row, Severity as SurcoSeverity, Table,
};
use surco_core::diagram::{Diagram, Direction, Flowchart, Node as DiagramNode, Stroke};
use surco_core::figures;
use surco_core::width::INDENT;
use surco_core::{Block, Depth, Doc, Line, Mark};
use surco_tokens::{Syntax, Tone};

/// Source files read for snippets, by path, so each is read once per page.
type Sources = HashMap<ProjectPath, String>;

/// How the reader ran `kndo check`, so every command the page prints opens
/// the same project with the same flags.
#[derive(Debug, Clone, Default)]
pub struct Rerun {
    /// The project path as typed, quoted for a shell; empty for `.`.
    path: String,
    /// The checks `--only` named, in the order typed; empty when all ran.
    pub only: Vec<Check>,
    /// Flags that change which findings `kndo check` reports.
    pub check_flags: Vec<String>,
    /// The subset of [`Rerun::check_flags`] that `kndo fix` accepts.
    pub fix_flags: Vec<String>,
}

impl Rerun {
    /// A rerun of the project at `path`, as the reader typed it.
    pub fn new(path: &Path) -> Self {
        let path = match path == Path::new(".") {
            true => String::new(),
            false => shell_word(&path.to_string_lossy()),
        };
        Self {
            path,
            ..Self::default()
        }
    }

    pub(crate) fn check(&self, only: &[Check], depth: Option<&str>) -> String {
        let mut said = vec!["kndo check".to_string()];
        said.extend(self.path_arg());
        if !only.is_empty() {
            said.push(format!("--only {}", join_checks(only)));
        }
        said.extend(depth.map(str::to_string));
        said.extend(self.check_flags.iter().cloned());
        said.join(" ")
    }

    pub(crate) fn fix(&self, mode: &str) -> String {
        let mut said = vec!["kndo fix".to_string()];
        said.extend((!mode.is_empty()).then(|| mode.to_string()));
        said.extend(self.path_arg());
        if !self.only.is_empty() {
            said.push(format!("--only {}", join_checks(&self.only)));
        }
        said.extend(self.fix_flags.iter().cloned());
        said.join(" ")
    }

    fn explore(&self) -> String {
        std::iter::once("kndo explore".to_string())
            .chain(self.path_arg())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn baseline(&self) -> String {
        std::iter::once("kndo baseline".to_string())
            .chain(self.path_arg())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// A graph query (`uses`, `used-by`, `impact`) about `selector` in this project.
    pub(crate) fn graph(&self, command: &str, selector: &str) -> String {
        match self.path_arg() {
            Some(root) => format!("kndo {command} {} --root {root}", shell_word(selector)),
            None => format!("kndo {command} {}", shell_word(selector)),
        }
    }

    /// `kndo find` for `query` in this project, among symbols of `kind`
    /// when one is named, showing up to `limit` matches.
    pub(crate) fn find(&self, query: &str, kind: Option<&str>, limit: Option<usize>) -> String {
        let mut said = vec![format!("kndo find {}", shell_word(query))];
        said.extend(self.path_arg().map(|root| format!("--root {root}")));
        said.extend(kind.map(|kind| format!("--kind {}", shell_word(kind))));
        said.extend(limit.map(|limit| format!("--limit {limit}")));
        said.join(" ")
    }

    /// `git diff` over this project.
    pub(crate) fn git_diff(&self) -> String {
        match self.path_arg() {
            Some(root) => format!("git -C {root} diff"),
            None => "git diff".to_string(),
        }
    }

    fn path_arg(&self) -> Option<String> {
        (!self.path.is_empty()).then(|| self.path.clone())
    }
}

fn join_checks(checks: &[Check]) -> String {
    checks
        .iter()
        .map(|check| check.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

/// `raw` as one shell word: as is when every character is safe unquoted,
/// otherwise in single quotes. A `#` past the first character starts no
/// comment, so selectors stay bare.
pub fn shell_word(raw: &str) -> String {
    let bare = |(at, c): (usize, char)| {
        c.is_ascii_alphanumeric() || "@%+=:,./_-".contains(c) || (c == '#' && at > 0)
    };
    match !raw.is_empty() && raw.chars().enumerate().all(bare) {
        true => raw.to_string(),
        false => format!("'{}'", raw.replace('\'', r"'\''")),
    }
}

/// What `check_doc` needs beyond the report: timing, depth, the threshold
/// the exit code follows, and how the reader ran the command.
pub struct CheckViewCtx<'a> {
    pub ws: &'a Workspace,
    pub report: &'a Report,
    pub depth: Depth,
    pub elapsed: Duration,
    pub no_cache: bool,
    pub min_confidence: Confidence,
    /// `--fail-on`: the least severity that exits 1; `None` never fails.
    pub fail_on: Option<Severity>,
    pub check_options: &'a CheckOptions,
    pub rerun: &'a Rerun,
}

/// Build the Surco `Doc` for `kndo check`.
pub fn check_doc(ctx: CheckViewCtx<'_>) -> Doc {
    let plan = FixPlan::new(
        ctx.ws,
        ctx.report,
        &all_fixes_options(ctx.check_options, ctx.min_confidence),
    )
    .unwrap_or_default();
    if is_cycle_only_focus(&ctx.rerun.only, &ctx.report.findings) {
        return cycle_focus_doc(&ctx, &plan);
    }
    let triage = ctx.ws.triage(ctx.report, &plan);
    let mut doc = Doc::new()
        .with(verdict(&ctx))
        .with(resolution_summary(ctx.report));
    // Without an entry point any reference counts as use: said before the
    // findings it changes.
    if ctx.report.health.found_no_entry() {
        doc = doc.with(Gist {
            said: "kndo found no entry point, so only code nothing refers to is reported unused"
                .to_string(),
            on_one_row: false,
        });
    }
    if ctx.depth == Depth::Dig {
        doc = append_graph_and_resolution(doc, ctx.ws, ctx.report, ctx.no_cache);
    }
    if ctx.report.findings.is_empty() {
        return doc;
    }
    let page = Page::new(&ctx, &triage, Listing::new(ctx.depth, ctx.rerun));
    let mut sources = Sources::new();
    for pile in Pile::ALL {
        doc = page.pile(doc, pile, &mut sources);
    }
    let next = page.next();
    match next.is_empty() {
        true => doc,
        false => doc.with(next),
    }
}

/// Every fix kndo could plan for a report of `check_options`, unsafe ones
/// included, one round deep, so a page can say which findings have one.
pub(crate) fn all_fixes_options(
    check_options: &CheckOptions,
    min_confidence: Confidence,
) -> FixOptions {
    FixOptions {
        check_options: CheckOptions {
            checks: check_options.checks.clone(),
            packs: check_options.packs.clone(),
            custom_checks: Vec::new(),
            coverage: check_options.coverage.clone(),
            crap_threshold: check_options.crap_threshold,
        },
        min_confidence,
        include_unsafe: true,
        delete_files: true,
        only_paths: None,
    }
}

/// The first line: whether the run failed against `--fail-on`, how many
/// findings reached it, and how long it took on which cache.
fn verdict(ctx: &CheckViewCtx<'_>) -> Headline {
    let findings = &ctx.report.findings;
    let name = workspace_name(ctx.ws);
    let noun = |count: usize| match ctx.rerun.only.as_slice() {
        [check] => check.as_str().to_string(),
        _ => plural(count, "finding", "findings").to_string(),
    };
    let headline = match ctx.fail_on {
        Some(threshold) => {
            let flag = format!("--fail-on {}", threshold.as_str());
            let reached = findings
                .iter()
                .filter(|f| kndo::severity_rank(f.severity) >= kndo::severity_rank(threshold))
                .count();
            match (reached, findings.len()) {
                (0, 0) => Headline::new(Mark::Done, name, "finished")
                    .fact(format!("no findings reach {flag}")),
                (0, all) => Headline::new(Mark::Caution, name, "finished")
                    .fact(format!("{all} {}, none reach {flag}", noun(all))),
                (reached, _) => Headline::new(Mark::Failed, name, "failed")
                    .fact(format!("{reached} {} reach {flag}", noun(reached))),
            }
        }
        None => match findings.len() {
            0 => Headline::new(Mark::Done, name, "finished").fact("no findings"),
            all => Headline::new(Mark::Caution, name, "finished")
                .fact(format!("{all} {}, --fail-on none", noun(all))),
        },
    };
    headline.edge(format!(
        "{} · {}",
        figures::latency(ctx.elapsed),
        cache_label(ctx.ws, ctx.no_cache)
    ))
}

/// The line under the verdict: how much of the graph kndo resolved, over
/// how many files and symbols.
fn resolution_summary(report: &Report) -> Gist {
    let pct = report.health.resolution.decided_ratio() * 100.0;
    let mut said = format!(
        "{pct:.1}% resolved · {} · {}",
        counted(report.health.files as usize, "file"),
        counted(report.health.symbols as usize, "symbol")
    );
    if report.suppressed > 0 {
        said.push_str(&format!(" · {} suppressed", report.suppressed));
    }
    one_row(said)
}

/// How much of each pile the page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Listing {
    /// Each pile in a few lines, closed by the command that opens it.
    Summary,
    /// Every finding of the checks `--only` named, one two-line row each.
    Rows,
    /// Every finding: warnings and errors with their source and facts.
    Full,
}

impl Listing {
    fn new(depth: Depth, rerun: &Rerun) -> Self {
        match (depth, rerun.only.is_empty()) {
            (Depth::Full | Depth::Dig, _) => Self::Full,
            (Depth::Glance, false) => Self::Rows,
            (Depth::Glance, true) => Self::Summary,
        }
    }
}

/// The findings, their piles, and how the page shows them.
struct Page<'a> {
    ws: &'a Workspace,
    findings: &'a [Finding],
    triage: &'a Triage,
    rerun: &'a Rerun,
    depth: Depth,
    listing: Listing,
}

impl<'a> Page<'a> {
    fn new(ctx: &CheckViewCtx<'a>, triage: &'a Triage, listing: Listing) -> Self {
        Self {
            ws: ctx.ws,
            findings: &ctx.report.findings,
            triage,
            rerun: ctx.rerun,
            depth: ctx.depth,
            listing,
        }
    }

    /// `pile` under its heading; nothing at all when it holds no finding.
    fn pile(&self, mut doc: Doc, pile: Pile, sources: &mut Sources) -> Doc {
        let groups: Vec<&Group> = self.triage.pile(pile).collect();
        if groups.is_empty() {
            return doc;
        }
        doc = doc.with(Block::Heading(self.heading(pile, &groups)));
        match (self.listing, pile) {
            (Listing::Summary, Pile::FixNow) => doc
                .with(self.tally(&groups, pile))
                .with(one_row(self.rerun.fix("--dry-run"))),
            (Listing::Summary, Pile::Noted) => {
                let checks: Vec<Check> = groups.iter().map(|group| group.check).collect();
                doc.with(self.tally(&groups, pile))
                    .with(one_row(self.rerun.check(&checks, None)))
            }
            (Listing::Summary, Pile::OneCause) => {
                for group in &groups {
                    doc = doc
                        .with(Block::Lines(self.finding_detail().cause(group, sources)))
                        .with(one_row(self.rerun.check(&[group.check], None)));
                }
                doc
            }
            (Listing::Summary, Pile::Review) | (Listing::Rows, _) => doc.with(Block::Lines(
                groups
                    .iter()
                    .flat_map(|group| &group.findings)
                    .flat_map(|&at| self.row(at))
                    .collect(),
            )),
            (Listing::Full, _) => self.full_listing(doc, &groups, sources),
        }
    }

    /// A pile's heading: its name, how many it holds, and what it asks.
    fn heading(&self, pile: Pile, groups: &[&Group]) -> String {
        let members: Vec<&Finding> = groups
            .iter()
            .flat_map(|group| &group.findings)
            .filter_map(|&at| self.findings.get(at))
            .collect();
        let count = members.len();
        if self.listing == Listing::Full {
            return format!("{} · {count}", pile.as_str());
        }
        let severity = shared_severity(&members);
        let counted = match (self.listing, self.rerun.only.len()) {
            (Listing::Rows, 1) => count.to_string(),
            _ => format!("{count} {}", severity_noun(severity, count)),
        };
        let one = count == 1;
        let said = match pile {
            Pile::FixNow if self.listing == Listing::Summary => format!(
                "{} a safe fix, each edit parsed again before it is written",
                plural(count, "has", "have")
            ),
            Pile::FixNow => format!("{} a safe fix", plural(count, "has", "have")),
            Pile::Review
                if groups
                    .iter()
                    .flat_map(|group| &group.findings)
                    .all(|&at| self.triage.planned(at) == Err(&NoFix::Uncertain)) =>
            {
                format!(
                    "kndo is not certain about, so it will not edit {}",
                    if one { "it" } else { "them" }
                )
            }
            Pile::Review => "kndo has no safe fix for".to_string(),
            Pile::OneCause => match groups.len() {
                1 => format!(
                    "that {} the same {}",
                    plural(count, "is", "are"),
                    severity_noun(severity, 1)
                ),
                causes => format!("that come down to {causes} causes"),
            },
            Pile::Noted => format!("that {} for nothing", plural(count, "asks", "ask")),
        };
        format!("{} · {counted} {said}", pile.as_str())
    }

    /// One row per check: how many, the check, what it fixes or finds, and
    /// the lines the fixes change or where the findings sit.
    fn tally(&self, groups: &[&Group], pile: Pile) -> Table {
        let fixes = pile == Pile::FixNow;
        let (said, aside) = match fixes {
            true => (Holds::Rest, Holds::Figure),
            false => (Holds::Words, Holds::Rest),
        };
        Table::new(vec![
            Column::new("", Holds::Figure),
            Column::new("", Holds::Words),
            Column::new("", said),
            Column::new("", aside),
        ])
        .rows(groups.iter().map(|group| {
            let (said, aside) = match fixes {
                true => (
                    fix_description(group.check),
                    changed_lines(self.triage.lines(group)),
                ),
                false => (
                    check_description(group.check),
                    self.finding_detail().directory_summary(group),
                ),
            };
            Row::new(vec![
                Cell::plain(group.findings.len().to_string()),
                Cell::toned(Tone::Strong, group.check.as_str()),
                Cell::plain(said),
                Cell::toned(Tone::Muted, aside),
            ])
        }))
    }

    /// Every finding of a pile opened: warnings and errors with their source
    /// and facts, a group with one cause with its source once and one place a
    /// line, info findings as rows at the end.
    fn full_listing(&self, mut doc: Doc, groups: &[&Group], sources: &mut Sources) -> Doc {
        let mut quiet: Vec<Line> = Vec::new();
        for group in groups {
            let Some((head, rest)) = group.findings.split_first() else {
                continue;
            };
            let Some(head) = self.findings.get(*head) else {
                continue;
            };
            if head.severity == Severity::Info {
                quiet.extend(group.findings.iter().flat_map(|&at| self.row(at)));
                continue;
            }
            if group.name.is_some() {
                let others = std::iter::once(Line::new().plain(INDENT).plain(INDENT).push(
                    Tone::Muted,
                    format!("and {} more, one to a line", rest.len()),
                ))
                .chain(
                    rest.iter()
                        .filter_map(|&at| self.findings.get(at))
                        .map(|f| {
                            let line = Line::new()
                                .plain(INDENT)
                                .plain(INDENT)
                                .plain(INDENT)
                                .plain(place_of(f));
                            match self.depth == Depth::Dig {
                                true => line.push(Tone::Muted, format!(" · {}", f.id.as_str())),
                                false => line,
                            }
                        }),
                );
                doc = doc
                    .with(self.finding_detail().problem(head, sources))
                    .with(Block::Lines(others.collect()));
                continue;
            }
            for &at in &group.findings {
                let Some(f) = self.findings.get(at) else {
                    continue;
                };
                if f.severity == Severity::Info {
                    quiet.extend(self.row(at));
                    continue;
                }
                let detail = self.finding_detail();
                let problem = detail.problem(f, sources);
                let facts = detail.facts(f, self.triage.planned(at), &problem);
                doc = doc.with(problem).with(facts);
            }
        }
        match quiet.is_empty() {
            true => doc,
            false => doc.with(Block::Lines(quiet)),
        }
    }

    fn finding_detail(&self) -> FindingDetail<'a> {
        FindingDetail {
            ws: self.ws,
            findings: self.findings,
            edge_list_hint: EdgeListHint::Command(self.rerun),
        }
    }

    fn row(&self, at: usize) -> Vec<Line> {
        let Some(f) = self.findings.get(at) else {
            return Vec::new();
        };
        finding_row(
            f,
            self.triage.fix(at),
            RowLayout::Page {
                with_id: self.depth == Depth::Dig,
            },
        )
    }

    /// What to run next, by how deep the page went.
    fn next(&self) -> Next {
        let fix_now = self.triage.count(Pile::FixNow);
        let review = self.triage.count(Pile::Review);
        let only = &self.rerun.only;
        let see_fixes = format!("see the {} as a diff", counted(fix_now, "safe fix"));
        let mut next = Next::new();
        match (self.depth, self.listing) {
            (Depth::Dig, _) => {
                next.push(
                    self.rerun.baseline(),
                    format!(
                        "snapshot these {} into .kndo/baseline.json",
                        counted(self.findings.len(), "finding")
                    ),
                );
                if fix_now > 0 {
                    next.push(self.rerun.fix("--dry-run"), see_fixes);
                }
            }
            (_, Listing::Full) => {
                if fix_now > 0 {
                    next.push(self.rerun.fix("-i"), "decide each fix, one at a time");
                }
                next.push(
                    self.rerun.check(only, Some("--dig")),
                    "add how kndo resolved the graph",
                );
            }
            (_, Listing::Rows) => {
                if fix_now > 0 {
                    next.push(self.rerun.fix("--dry-run"), see_fixes);
                }
                next.push(
                    self.rerun.check(only, Some("--full")),
                    "each one with its code and its id",
                );
            }
            (_, Listing::Summary) => {
                if fix_now > 0 {
                    next.push(self.rerun.fix("--dry-run"), see_fixes);
                    next.push(self.rerun.fix("-i"), "decide each fix, one at a time");
                }
                if review > 0 {
                    next.push(
                        self.rerun.explore(),
                        format!(
                            "walk the {review} that {} review",
                            plural(review, "needs", "need")
                        ),
                    );
                }
                if fix_now == 0 && review == 0 {
                    next.push(
                        self.rerun.check(only, Some("--full")),
                        "each finding with its code and its id",
                    );
                }
            }
        }
        next
    }
}

/// How a page opens findings, so `kndo check --full` and `kndo explore`
/// say one the same way: a warning or error with its source and what kndo
/// knows about it, a group with one cause said once.
pub(crate) struct FindingDetail<'a> {
    pub ws: &'a Workspace,
    pub findings: &'a [Finding],
    /// What the `used by` and `uses` facts point at to list the edges.
    pub edge_list_hint: EdgeListHint<'a>,
}

/// What the `used by` and `uses` facts point at to list a node's edges.
pub(crate) enum EdgeListHint<'a> {
    /// The command that lists them, run in this project.
    Command(&'a Rerun),
    /// The key that lists them on the page itself: `u` for uses, `b` for
    /// used by.
    Key,
}

impl FindingDetail<'_> {
    /// Where a group's findings sit, most first: every place when four or
    /// fewer, else the first three and how many more.
    pub(crate) fn directory_summary(&self, group: &Group) -> String {
        let counts = group.directory_counts(self.findings);
        let shown = match counts.len() {
            0..=4 => counts.len(),
            _ => 3,
        };
        let mut said: Vec<String> = counts
            .iter()
            .take(shown)
            .map(|(place, count)| format!("{place} {count}"))
            .collect();
        if counts.len() > shown {
            said.push(format!("{} more", counts.len() - shown));
        }
        said.join(" · ")
    }

    /// A group of findings with one cause, said once: the cause and how far
    /// it reaches, its first place and line of source, and where the rest sit.
    pub(crate) fn cause(&self, group: &Group, sources: &mut Sources) -> Vec<Line> {
        let members: Vec<&Finding> = group
            .findings
            .iter()
            .filter_map(|&at| self.findings.get(at))
            .collect();
        let Some(first) = members.first() else {
            return Vec::new();
        };
        let name = group.name.as_deref().unwrap_or_default();
        let said = indented_mark(first.severity).plain(format!(
            "{}, in {}",
            cause_description(group.check, name),
            self.count_places(&members)
        ));
        let mut place = Line::new()
            .plain(INDENT)
            .plain(INDENT)
            .plain(place_of(first));
        if let Some(source) = source_line(self.ws, first, sources) {
            place = place.push(Tone::Muted, " · ").plain(source);
        }
        place = place.push(
            Tone::Muted,
            format!(
                " · {} · {}",
                finding_label(first),
                first.confidence.as_str()
            ),
        );
        let places = Line::new()
            .plain(INDENT)
            .plain(INDENT)
            .push(Tone::Muted, self.directory_summary(group));
        vec![said, place, places]
    }

    /// How many files (test files when every one is a test) or units the
    /// findings sit in.
    pub(crate) fn count_places(&self, members: &[&Finding]) -> String {
        let paths: BTreeSet<&ProjectPath> =
            members.iter().filter_map(|f| path_of(&f.subject)).collect();
        if paths.is_empty() {
            let units: BTreeSet<String> = members
                .iter()
                .filter_map(|f| match &f.subject {
                    Subject::Dependency { unit, .. } => Some(unit.to_string()),
                    _ => None,
                })
                .collect();
            return counted(units.len(), "unit");
        }
        let graph = self.ws.graph();
        let tests = paths.iter().all(|path| {
            graph
                .file_by_path(path)
                .is_some_and(|file| file.ir.role == FileRole::Test)
        });
        counted(paths.len(), if tests { "test file" } else { "file" })
    }

    /// A warning or error with its source; the owner, when it has one, beside
    /// the marked name.
    pub(crate) fn problem(&self, f: &Finding, sources: &mut Sources) -> Problem {
        let severity = match f.severity {
            Severity::Error => SurcoSeverity::Error,
            Severity::Warning | Severity::Info => SurcoSeverity::Warning,
        };
        let mut problem = build_problem(self.ws, f, severity, None, sources);
        if let (Some(place), Some(owner)) = (problem.at.as_mut(), owner_of(f))
            && place.note.is_none()
        {
            place.note = Some(format!("› {owner}"));
        }
        problem
    }

    /// What kndo knows about one finding: who uses it and what it uses, the
    /// fix or why there is none, how to keep it, and its id.
    pub(crate) fn facts(
        &self,
        f: &Finding,
        planned: Result<&PlannedFix, &NoFix>,
        problem: &Problem,
    ) -> Labelled {
        let lead = match &problem.at {
            Some(place) => format!("{INDENT}{} ", place.pad()),
            None => format!("{INDENT}{INDENT}"),
        };
        let label = |word: &str| Line::new().plain(lead.as_str()).push(Tone::Muted, word);
        let mut facts = Labelled::new();
        if let Some(node) = node_of(self.ws, &f.subject) {
            let (used_by, uses) = node.edge_counts(self.ws);
            facts = facts
                .row(
                    label("used by"),
                    Some(self.edge_fact(used_by, "used-by", &node)),
                )
                .row(label("uses"), Some(self.edge_fact(uses, "uses", &node)));
        }
        facts = match planned {
            Ok(planned) => {
                let word = match planned.fix.safety {
                    FixSafety::Safe => "fix",
                    FixSafety::Unsafe => "unsafe fix",
                };
                facts.row(label(word), Some(self.fix_summary(planned)))
            }
            Err(no_fix) => facts.row(label("no fix"), Some(no_fix_reason(no_fix))),
        };
        if let Ok(plan) = self.ws.plan_keep(f) {
            facts = facts.row(
                label("keep it"),
                Some(format!(
                    "{}, on the line above",
                    plan.comment("why it stays")
                )),
            );
        }
        facts.row(label("id"), Some(f.id.as_str()))
    }

    /// `count` edges one way, and the command that lists them when the
    /// selector names this very node.
    fn edge_fact(&self, (count, noun): (usize, &str), command: &str, node: &Node) -> String {
        match (count, node.selector_is_exact, &self.edge_list_hint) {
            (0, _, _) => "nothing in the graph".to_string(),
            (count, true, EdgeListHint::Command(rerun)) => format!(
                "{} · {}",
                counted(count, noun),
                rerun.graph(command, &node.selector)
            ),
            (count, true, EdgeListHint::Key) => {
                let key = match command {
                    "uses" => 'u',
                    _ => 'b',
                };
                format!("{} · press {key} to list them", counted(count, noun))
            }
            (count, false, _) => counted(count, noun),
        }
    }

    /// The planned edit: what it does, which lines, and how many it changes.
    fn fix_summary(&self, planned: &PlannedFix) -> String {
        let mut said = vec![planned.fix.title.clone()];
        said.extend(self.edited_lines(&planned.fix));
        let delta = signed_delta(planned.lines);
        if !delta.is_empty() {
            said.push(delta);
        }
        said.join(" · ")
    }

    /// The lines a fix edits, when it edits one file and deletes none.
    fn edited_lines(&self, fix: &Fix) -> Option<String> {
        let edits = fix
            .ops
            .iter()
            .map(|op| match op {
                FileOp::Edit(edit) => Some(edit),
                FileOp::DeleteFile { .. } => None,
            })
            .collect::<Option<Vec<_>>>()?;
        let path = &edits.first()?.path;
        if edits.iter().any(|edit| &edit.path != path) {
            return None;
        }
        let file = self.ws.graph().file_by_path(path)?;
        let start = edits
            .iter()
            .map(|edit| file.line_of(edit.span.start))
            .min()?;
        let end = edits
            .iter()
            .map(|edit| file.line_of(edit.span.end.saturating_sub(1).max(edit.span.start)))
            .max()?;
        Some(match start == end {
            true => format!("line {start}"),
            false => format!("lines {start} to {end}"),
        })
    }
}

/// The source line a finding starts on, trimmed.
fn source_line(ws: &Workspace, f: &Finding, sources: &mut Sources) -> Option<String> {
    let path = path_of(&f.subject)?;
    let line = f.lines?.start as usize;
    let text = load_source_cached(ws, path, sources)?;
    let said = extract_line_at(text, line)?.trim();
    (!said.is_empty()).then(|| said.to_string())
}

/// The graph node a finding is about, and the selector that names it.
pub(crate) struct Node {
    pub(crate) node_ref: NodeRef,
    pub(crate) selector: String,
    /// Whether the selector resolves to this node and not to an overload
    /// declared before it.
    pub(crate) selector_is_exact: bool,
}

impl Node {
    /// Edges into the node and out of it, each with what it counts.
    fn edge_counts(&self, ws: &Workspace) -> ((usize, &'static str), (usize, &'static str)) {
        let graph = ws.graph();
        match self.node_ref {
            NodeRef::Symbol(sid) => {
                let uses: BTreeSet<SymbolId> = graph
                    .outgoing_for(sid)
                    .iter()
                    .map(|edge| edge.to_symbol)
                    .collect();
                (
                    (graph.incoming_for(sid).len(), "reference"),
                    (uses.len(), "symbol"),
                )
            }
            NodeRef::File(file) => (
                (
                    graph.file_imported_by.get(file.index()).map_or(0, Vec::len),
                    "file",
                ),
                (
                    graph.file_imports.get(file.index()).map_or(0, Vec::len),
                    "file",
                ),
            ),
        }
    }
}

pub(crate) fn node_of(ws: &Workspace, subject: &Subject) -> Option<Node> {
    let graph = ws.graph();
    match subject {
        Subject::Symbol {
            path,
            owner,
            name,
            nth,
        } => {
            let sid = symbol_of(ws, path, owner.as_deref(), name, *nth)?;
            let selector = match owner {
                Some(owner) => format!("{path}#{owner}.{name}"),
                None => format!("{path}#{name}"),
            };
            let selector_is_exact = graph.resolve_selector(&selector) == Some(NodeRef::Symbol(sid));
            Some(Node {
                node_ref: NodeRef::Symbol(sid),
                selector,
                selector_is_exact,
            })
        }
        Subject::File { path } => Some(Node {
            node_ref: NodeRef::File(graph.file_by_path(path)?.id),
            selector: path.to_string(),
            selector_is_exact: true,
        }),
        _ => None,
    }
}

/// How the graph resolved, for `--dig`.
fn append_graph_and_resolution(doc: Doc, ws: &Workspace, report: &Report, no_cache: bool) -> Doc {
    let r = &report.health.resolution;
    let pct = r.decided_ratio() * 100.0;
    let cs = &ws.graph().cache_stats;

    let files_val = if no_cache {
        format!("{} analyzed (cache disabled)", report.health.files)
    } else {
        format!(
            "{} analyzed ({} cache hits · .kndo/cache/ir-v1.bin)",
            report.health.files, cs.hits
        )
    };

    let packs: Vec<&str> = ws
        .active_packs()
        .iter()
        .filter(|p| !p.pack.id.is_empty())
        .map(|p| p.pack.id.as_str())
        .collect();
    let packs_val = if packs.is_empty() {
        "none".to_string()
    } else {
        packs.join(" · ")
    };

    let refs_val = format!(
        "{} project · {} external · {} ambiguous · {} locals",
        r.resolved_project, r.resolved_external, r.ambiguous, r.locals_discarded
    );
    let resolved_val = format!("{pct:.1}% ({} unread spans)", r.unread_spans);

    let meta = Labelled::new()
        .row(
            Line::new().plain(INDENT).push(Tone::Muted, "files"),
            Some(files_val),
        )
        .row(
            Line::new().plain(INDENT).push(Tone::Muted, "packs"),
            Some(packs_val),
        )
        .row(
            Line::new().plain(INDENT).push(Tone::Muted, "references"),
            Some(refs_val),
        )
        .row(
            Line::new().plain(INDENT).push(Tone::Muted, "resolved"),
            Some(resolved_val),
        );

    doc.with(Block::Heading("graph & resolution".to_string()))
        .with(meta)
}

/// Build the Surco `Doc` for `kndo check --diff` or `kndo check --baseline`.
pub fn diff_doc(
    ws: &Workspace,
    diff: &DiffReport,
    kind_label: &str,
    elapsed: Duration,
    depth: Depth,
) -> Doc {
    let errors = diff
        .added
        .iter()
        .filter(|f| f.severity == Severity::Error)
        .count();
    let mark = if errors > 0 {
        Mark::Failed
    } else if !diff.added.is_empty() {
        Mark::Caution
    } else {
        Mark::Done
    };

    let headline = Headline::new(mark, format!("{} ({kind_label})", workspace_name(ws)), "")
        .fact_toned(
            if diff.added.is_empty() {
                Tone::Done
            } else {
                Tone::Failed
            },
            format!("+{} added", diff.added.len()),
        )
        .fact_toned(Tone::Done, format!("-{} fixed", diff.fixed.len()))
        .fact(format!("{} unchanged", diff.unchanged))
        .edge(figures::latency(elapsed));

    let mut doc = Doc::new().with(headline);

    if diff.added.is_empty() && diff.fixed.is_empty() {
        doc = doc.with(Noted::new(Mark::Done, "no finding changes"));
    }

    if !diff.added.is_empty() {
        let rows: Vec<Line> = diff
            .added
            .iter()
            .flat_map(|f| {
                finding_row(
                    f,
                    None,
                    RowLayout::Page {
                        with_id: depth == Depth::Dig,
                    },
                )
            })
            .collect();
        doc = doc
            .with(Block::Heading(format!("added ({})", diff.added.len())))
            .with(Block::Lines(rows));
    }

    if !diff.fixed.is_empty() {
        let items: Vec<String> = diff
            .fixed
            .iter()
            .map(|id| id.as_str().to_string())
            .collect();
        doc = doc
            .with(Block::Heading(format!("fixed ({})", diff.fixed.len())))
            .with(Marked::new(Mark::Done, items));
    }

    let mut next = Next::new();
    if !diff.added.is_empty() {
        next = next.step(
            "kndo check --full",
            "inspect newly added findings in context",
        );
    } else if kind_label == "baseline" {
        next = next.step("kndo baseline", "refresh .kndo/baseline.json if desired");
    }
    if !next.steps.is_empty() {
        doc = doc.with(next);
    }

    doc
}

fn is_cycle_only_focus(only: &[Check], findings: &[Finding]) -> bool {
    only == [Check::Cyclic]
        && findings
            .iter()
            .all(|f| f.check == Check::Cyclic && matches!(f.subject, Subject::Cycle { .. }))
}

struct CycleEdgeDetail {
    from: String,
    to: String,
    line: Option<u32>,
    bindings: String,
    type_only: bool,
    safe_fix: bool,
}

fn cycle_focus_doc(ctx: &CheckViewCtx<'_>, plan: &FixPlan) -> Doc {
    let ws = ctx.ws;
    let findings = &ctx.report.findings;
    let fix_safety_by_id: HashMap<FindingId, FixSafety> = plan
        .fixes
        .iter()
        .map(|fix| (fix.finding_id.clone(), fix.safety))
        .collect();
    let safe_fix_count = plan
        .fixes
        .iter()
        .filter(|fix| fix.safety == FixSafety::Safe)
        .count();
    let edge = format!(
        "{} · {}",
        figures::latency(ctx.elapsed),
        cache_label(ws, ctx.no_cache)
    );

    if findings.is_empty() {
        return Doc::new()
            .with(
                Headline::done(workspace_name(ws))
                    .fact_toned(Tone::Done, "0 import cycles")
                    .edge(edge),
            )
            .with(Noted::new(Mark::Done, "no import cycles detected"))
            .with(Next::one(
                Rerun {
                    only: Vec::new(),
                    ..ctx.rerun.clone()
                }
                .check(&[], None),
                "run all diagnostic checks",
            ));
    }

    let mut headline = Headline::failed(counted(findings.len(), "import cycle")).edge(edge);
    if let Some(Finding {
        subject: Subject::Cycle { files },
        ..
    }) = findings.first()
        && findings.len() == 1
    {
        headline = headline.fact(format!("{} modules", files.len()));
    }

    let mut doc = Doc::new().with(headline);

    for f in findings {
        let Subject::Cycle { files } = &f.subject else {
            continue;
        };
        let ordered_files = order_cycle_files(ws, files);
        let has_safe_fix = fix_safety_by_id.get(&f.id).copied() == Some(FixSafety::Safe);
        let edges = inspect_cycle_edges(ws, &ordered_files, has_safe_fix);

        let mut chart = Flowchart::new(Direction::Right);
        for (idx, path) in ordered_files.iter().enumerate() {
            let short = strip_extension(path.as_str());
            chart.add_node(DiagramNode::new(format!("n{idx}"), short));
        }
        for (idx, edge) in edges.iter().enumerate() {
            let next_idx = (idx + 1) % ordered_files.len();
            let stroke = if edge.type_only {
                Stroke::Dotted
            } else {
                Stroke::Arrow
            };
            let label = if edge.type_only {
                Some("type-only edge".to_string())
            } else {
                None
            };
            chart.link_ids(&format!("n{idx}"), &format!("n{next_idx}"), stroke, label);
        }

        doc = doc.with(Diagram::from_flowchart(chart));

        let mut edge_lines = Vec::new();
        for edge in &edges {
            let loc = match edge.line {
                Some(l) => format!("{}:{l}", edge.from),
                None => edge.from.clone(),
            };
            let mut line = Line::new()
                .plain("  ")
                .plain(loc)
                .push(Tone::Muted, " → ")
                .push(Tone::Strong, edge.to.as_str());
            if !edge.bindings.is_empty() {
                line = line.plain("  ").push(
                    if edge.type_only {
                        Tone::Code(Syntax::Type)
                    } else {
                        Tone::Code(Syntax::Function)
                    },
                    edge.bindings.as_str(),
                );
            }
            if edge.safe_fix {
                line = line.plain("  ").push(Tone::Done, "✓ safe fix: import type");
            } else if edge.type_only {
                line = line.plain("  ").push(Tone::Muted, "type-only");
            }
            edge_lines.push(line);
        }
        if !edge_lines.is_empty() {
            doc = doc
                .with(Block::Heading("edges".to_string()))
                .with(Block::Lines(edge_lines));
        }
    }

    if ctx.depth.reaches(Depth::Full) {
        let triage = ws.triage(ctx.report, plan);
        let page = Page::new(ctx, &triage, Listing::Full);
        let mut sources = Sources::new();
        for pile in Pile::ALL {
            doc = page.pile(doc, pile, &mut sources);
        }
    }
    if ctx.depth.reaches(Depth::Dig) {
        doc = append_graph_and_resolution(doc, ws, ctx.report, ctx.no_cache);
    }

    let only = &ctx.rerun.only;
    let mut next = Next::new();
    if safe_fix_count > 0 {
        next = next.step(
            ctx.rerun.fix(""),
            "convert type-only cycle edges to `import type`",
        );
    }
    if !ctx.depth.reaches(Depth::Full) {
        next = next.step(
            ctx.rerun.check(only, Some("--full")),
            "show cycle import source locations",
        );
    } else if !ctx.depth.reaches(Depth::Dig) {
        next = next.step(
            ctx.rerun.check(only, Some("--dig")),
            "include stable finding IDs and resolution stats",
        );
    } else if let Some(Finding {
        subject: Subject::Cycle { files },
        ..
    }) = findings.first()
    {
        let ordered = order_cycle_files(ws, files);
        if let Some(first) = ordered.first() {
            next = next.step(
                ctx.rerun.graph("impact", first.as_str()),
                "inspect transitive blast radius of cycle module",
            );
        }
    }
    if !next.steps.is_empty() {
        doc = doc.with(next);
    }
    doc
}

fn order_cycle_files(ws: &Workspace, files: &[ProjectPath]) -> Vec<ProjectPath> {
    if files.len() < 2 {
        return files.to_vec();
    }
    let graph = ws.graph();
    let Some(ids) = files
        .iter()
        .map(|p| graph.file_by_path(p).map(|gf| gf.id))
        .collect::<Option<Vec<kndo::FileId>>>()
    else {
        return files.to_vec();
    };
    let Some(&first) = ids.first() else {
        return files.to_vec();
    };

    fn loads(graph: &kndo::CodeGraph, from: kndo::FileId, to: kndo::FileId) -> bool {
        graph.file_imports.get(from.index()).is_some_and(|imports| {
            imports
                .iter()
                .any(|&(t, timing)| t == to && timing == ImportTiming::Load)
        })
    }

    // Find a Hamiltonian cycle among `ids` using Load-time imports.
    fn dfs(
        cur: kndo::FileId,
        ids: &[kndo::FileId],
        graph: &kndo::CodeGraph,
        order: &mut Vec<usize>,
    ) -> bool {
        if order.len() == ids.len() {
            return ids.first().is_some_and(|&first| loads(graph, cur, first));
        }
        for (next_idx, &next) in ids.iter().enumerate() {
            if order.contains(&next_idx) || !loads(graph, cur, next) {
                continue;
            }
            order.push(next_idx);
            if dfs(next, ids, graph, order) {
                return true;
            }
            order.pop();
        }
        false
    }

    let mut order = vec![0];
    if dfs(first, &ids, graph, &mut order) {
        order
            .into_iter()
            .filter_map(|i| files.get(i).cloned())
            .collect()
    } else {
        files.to_vec()
    }
}

fn inspect_cycle_edges(
    ws: &Workspace,
    cycle_files: &[ProjectPath],
    finding_has_safe_fix: bool,
) -> Vec<CycleEdgeDetail> {
    let mut details = Vec::with_capacity(cycle_files.len());
    for (from_path, to_path) in cycle_files.iter().zip(cycle_files.iter().cycle().skip(1)) {
        let from_file = ws.graph().file_by_path(from_path);
        let to_file = ws.graph().file_by_path(to_path);

        let mut line = None;
        let mut bindings = String::new();
        let mut type_only = false;

        if let (Some(ff), Some(tf)) = (from_file, to_file)
            && let Some((imp, _)) = ff.ir.imports.iter().zip(&ff.import_resolutions).find(|(imp, res)| {
                imp.timing == ImportTiming::Load
                    && matches!(res, ImportResolution::Files(targets) if targets.contains(&tf.id))
            })
        {
            line = Some(ff.line_of(imp.span.start));
            bindings = summarize_import_shape(&imp.shape);

            let mut refs_to_target = 0usize;
            let mut all_type = true;
            for (r, res) in ff.ir.references.iter().zip(&ff.ref_resolutions) {
                if r.span.start >= imp.span.start && r.span.end <= imp.span.end {
                    continue;
                }
                if !matches!(r.receiver, Receiver::None) {
                    continue;
                }
                if let Resolution::Project(targets) = res
                    && targets.iter().any(|sid| sid.file == tf.id)
                {
                    refs_to_target += 1;
                    if r.kind != RefKind::Type {
                        all_type = false;
                        break;
                    }
                }
            }
            type_only = refs_to_target > 0 && all_type;
        }

        details.push(CycleEdgeDetail {
            from: from_path.to_string(),
            to: to_path.to_string(),
            line,
            bindings,
            type_only,
            safe_fix: type_only && finding_has_safe_fix,
        });
    }
    details
}

fn summarize_import_shape(shape: &ImportShape) -> String {
    match shape {
        ImportShape::Bindings(bs) => bs
            .iter()
            .take(3)
            .map(|b| b.imported.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        ImportShape::Namespace { local } => format!("* as {local}"),
        ImportShape::Glob => "*".to_string(),
        ImportShape::SideEffect => "side-effect".to_string(),
        ImportShape::Reexport(bs) => bs
            .iter()
            .take(3)
            .map(|b| b.imported.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        ImportShape::ReexportAll => "* (re-export)".to_string(),
        ImportShape::Mount | ImportShape::TestMount => "mod".to_string(),
        ImportShape::Include => "include".to_string(),
    }
}

pub(crate) fn build_problem(
    ws: &Workspace,
    f: &Finding,
    sev: SurcoSeverity,
    fix_safety: Option<FixSafety>,
    source_cache: &mut HashMap<ProjectPath, String>,
) -> Problem {
    let summary = format!("{} ({})", f.message, f.confidence.as_str());
    let mut prob = Problem::tagged(sev, finding_label(f), summary);

    if let Some(place) = resolve_place(ws, f, source_cache) {
        prob = prob.at(place).washed();
    }
    if f.check == Check::Cyclic {
        prob = prob.so("circular module initialization can yield undefined bindings at runtime");
    }
    match fix_safety {
        Some(FixSafety::Safe) => {
            prob = prob.fix(SurcoFix::said(format!(
                "safe fix available · kndo fix --only {}",
                f.check.as_str()
            )));
        }
        Some(FixSafety::Unsafe) => {
            prob = prob.fix(SurcoFix::said(format!(
                "opt-in unsafe fix available · kndo fix --unsafe --only {}",
                f.check.as_str()
            )));
        }
        None => {}
    }
    prob
}

pub(crate) fn resolve_place(
    ws: &Workspace,
    f: &Finding,
    source_cache: &mut HashMap<ProjectPath, String>,
) -> Option<Place> {
    match &f.subject {
        Subject::Symbol {
            path,
            owner,
            name,
            nth,
        } => {
            if let Some(sid) = symbol_of(ws, path, owner.as_deref(), name, *nth) {
                let span = ws.graph().symbol(sid).name_span;
                return place_from_span(ws, path, span, source_cache);
            }
            let line = f.lines.map_or(1, |l| l.start as usize);
            place_at_line(ws, path, line, source_cache)
        }
        Subject::Import { path, specifier } => {
            if let Some(gf) = ws.graph().file_by_path(path)
                && let Some(imp) = gf
                    .ir
                    .imports
                    .iter()
                    .find(|imp| imp.specifier == specifier.as_str())
                && let Some(p) = place_from_span(ws, path, imp.span, source_cache)
            {
                return Some(p);
            }
            let line = f.lines.map_or(1, |l| l.start as usize);
            place_at_line(ws, path, line, source_cache)
        }
        Subject::Cycle { files } => {
            let ordered = order_cycle_files(ws, files);
            let first = ordered.first()?;
            if let Some(second) = ordered.get(1)
                && let Some(ff) = ws.graph().file_by_path(first)
                && let Some(tf) = ws.graph().file_by_path(second)
                && let Some((imp, _)) =
                    ff.ir.imports.iter().zip(&ff.import_resolutions).find(|(imp, res)| {
                        imp.timing == ImportTiming::Load
                            && matches!(res, ImportResolution::Files(targets) if targets.contains(&tf.id))
                    })
                && let Some(p) = place_from_span(ws, first, imp.span, source_cache)
            {
                return Some(p.with_note(format_cycle_chain(&ordered)));
            }
            place_at_line(ws, first, 1, source_cache)
                .map(|p| p.with_note(format_cycle_chain(&ordered)))
        }
        Subject::File { path } => place_at_line(ws, path, 1, source_cache),
        Subject::Dependency { .. } | Subject::Unit { .. } | Subject::Dir { .. } | Subject::Repo => {
            None
        }
    }
}

fn place_from_span(
    ws: &Workspace,
    path: &ProjectPath,
    span: Span,
    source_cache: &mut HashMap<ProjectPath, String>,
) -> Option<Place> {
    let gf = ws.graph().file_by_path(path)?;
    let line_num = gf.line_of(span.start) as usize;
    let line_start = gf
        .line_starts
        .get(line_num.saturating_sub(1))
        .copied()
        .unwrap_or(0) as usize;
    let text = load_source_cached(ws, path, source_cache)?;
    let line_text = extract_line_at(text, line_num)?;
    let rel_start = (span.start as usize)
        .saturating_sub(line_start)
        .min(line_text.len());
    let safe_start = floor_char_boundary(line_text, rel_start);
    let rel_end = (span.end as usize)
        .saturating_sub(line_start)
        .min(line_text.len())
        .max(safe_start);
    let safe_end = floor_char_boundary(line_text, rel_end);
    let expanded_line = line_text.replace('\t', "    ");
    let expanded_before = line_text[..safe_start].replace('\t', "    ");
    let expanded_target = line_text[safe_start..safe_end].replace('\t', "    ");
    let col = expanded_before.chars().count() + 1;
    let len = expanded_target.chars().count().max(1);
    Some(Place::new(path.as_str(), line_num, col).with_source(expanded_line, len))
}

fn place_at_line(
    ws: &Workspace,
    path: &ProjectPath,
    line_num: usize,
    source_cache: &mut HashMap<ProjectPath, String>,
) -> Option<Place> {
    let line_num = line_num.max(1);
    if let Some(text) = load_source_cached(ws, path, source_cache)
        && let Some(line_text) = extract_line_at(text, line_num)
    {
        let expanded = line_text.replace('\t', "    ");
        let len = expanded.trim().chars().count().max(1);
        return Some(Place::new(path.as_str(), line_num, 1).with_source(expanded, len));
    }
    Some(Place::new(path.as_str(), line_num, 1))
}

pub(crate) fn load_source_cached<'a>(
    ws: &Workspace,
    path: &ProjectPath,
    source_cache: &'a mut HashMap<ProjectPath, String>,
) -> Option<&'a str> {
    if !source_cache.contains_key(path) {
        let bytes = ws.read_source(path).ok()?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        source_cache.insert(path.clone(), text);
    }
    source_cache.get(path).map(String::as_str)
}

fn extract_line_at(text: &str, one_based_line: usize) -> Option<&str> {
    text.lines()
        .nth(one_based_line.saturating_sub(1))
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn strip_extension(path: &str) -> &str {
    match path.rsplit_once('.') {
        Some((stem, ext)) if !ext.contains('/') => stem,
        _ => path,
    }
}
