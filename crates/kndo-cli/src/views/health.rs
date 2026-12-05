//! `kndo health` as a Surco `Doc`: how far kndo resolved the graph, by kind
//! of reference and by language, and what there is to clean.
//!
//! The verdict's caution mark is earned only by what the page then shows: an
//! ambiguous reference, or a language in which nothing resolved. The bar under
//! it splits the counted references; the references table below is its
//! legend, each row led by the glyph that draws its part, and the language
//! bars read the same way. `--dig` adds the spans kndo could not parse.

use crate::views::check::Rerun;
use crate::views::finding::plural;
use crate::views::{counted, titled_column, workspace_name};
use kndo::{
    Check, FindingId, FixOptions, FixSafety, LanguageResolution, Report, ResolutionStats, Subject,
    Workspace,
};
use std::collections::HashSet;
use surco_core::bars::{BAR_WIDTH, FineBar, fine_bar};
use surco_core::components::{
    Cell, Column, Headline, Holds, Next, Row, Segment, StatusMark, Table,
};
use surco_core::glyphs::Plow;
use surco_core::{Block, Depth, Doc, Element, Glyphs, Mark};
use surco_tokens::Tone;

/// Inputs for `kndo health`: the report of a default `kndo check`, whose
/// health the page reads, and how the reader ran the command.
pub struct HealthViewCtx<'a> {
    pub ws: &'a Workspace,
    pub report: &'a Report,
    pub depth: Depth,
    pub rerun: &'a Rerun,
    /// The glyphs the page is drawn in, for the language bars.
    pub glyphs: Glyphs,
}

/// Build the Surco `Doc` for `kndo health`.
pub fn health_doc(ctx: HealthViewCtx<'_>) -> Doc {
    let health = &ctx.report.health;
    let resolution = &health.resolution;
    let languages = ctx.ws.resolution_by_language();
    let unresolved = languages.iter().any(nothing_resolved);
    let mark = match resolution.ambiguous > 0 || unresolved {
        true => Mark::Caution,
        false => Mark::Done,
    };
    let headline = Headline::new(mark, workspace_name(ctx.ws), "")
        .fact(format!(
            "{:.1}% resolved",
            resolution.decided_ratio() * 100.0
        ))
        .fact(counted(health.files as usize, "file"))
        .fact(counted(health.symbols as usize, "symbol"));
    let cleanup = Cleanup::new(ctx.ws, ctx.report);
    let doc = Doc::new()
        .with(headline)
        .with(Block::Element(references_bar(resolution)))
        .with(references_table(resolution, ctx.depth))
        .with(languages_table(&languages, ctx.glyphs))
        .with(cleanup_table(ctx.report, &cleanup));
    let next = next(ctx.rerun, ctx.report, &cleanup);
    match next.is_empty() {
        true => doc,
        false => doc.with(next),
    }
}

/// The three kinds of counted reference, each with the status whose glyph
/// and tone draw its part of the bar and lead its row.
fn reference_kinds(r: &ResolutionStats) -> [(StatusMark, &'static str, u64); 3] {
    [
        (
            StatusMark::new(Mark::Done, "in the project"),
            "resolved",
            r.resolved_project,
        ),
        (
            StatusMark::new(Mark::Running, "external"),
            "resolved",
            r.resolved_external,
        ),
        (
            StatusMark::new(Mark::Absent, "ambiguous"),
            "kndo could not pin them to one target",
            r.ambiguous,
        ),
    ]
}

/// The counted references side by side: twice a language bar, so each cell
/// is two and a half percent of them.
fn references_bar(r: &ResolutionStats) -> Element {
    let total = r.total_cross_file().max(1) as f64;
    let parts = reference_kinds(r).map(|(status, _, count)| {
        let thousandths = (count as f64 / total * 1000.0).round() as u32;
        Segment::new(status, thousandths)
    });
    Element::bar_segmented(parts).cells(2 * BAR_WIDTH)
}

/// The legend of the bar: each kind of reference, how many, its share of the
/// counted ones, and whether it counts as resolved. Locals, and with `--dig`
/// the spans kndo could not parse, stand under them, not counted.
fn references_table(r: &ResolutionStats, depth: Depth) -> Table {
    let mut table = Table::new(vec![
        Column::new("", Holds::State),
        titled_column("references", Holds::Words),
        titled_column("count", Holds::Figure),
        titled_column("share", Holds::Figure),
        Column::new("", Holds::Rest),
    ]);
    let kinds = reference_kinds(r);
    let counts: Vec<u64> = kinds.iter().map(|(_, _, count)| *count).collect();
    let shares = shares(&counts);
    for ((status, said, count), share) in kinds.into_iter().zip(shares) {
        let glyph = Glyphs::Unicode.furrow(status.plow).to_string();
        let ambiguous = status.plow == Plow::Ahead;
        let share_tone = match ambiguous && count > 0 {
            true => Tone::Caution,
            false => Tone::Plain,
        };
        let said_tone = match ambiguous {
            true => Tone::Plain,
            false => Tone::Muted,
        };
        table = table.row(Row::new(vec![
            Cell::toned(status.tone(), glyph),
            Cell::plain(status.label.as_str()),
            Cell::plain(count.to_string()),
            Cell::toned(share_tone, share),
            Cell::toned(said_tone, said),
        ]));
    }
    let mut uncounted = vec![("locals, not counted", r.locals_discarded, "")];
    if depth == Depth::Dig {
        uncounted.push((
            "unparsed, not counted",
            r.unread_spans,
            "spans kndo could not parse",
        ));
    }
    for (said, count, what) in uncounted {
        table = table.row(Row::new(vec![
            Cell::plain(""),
            Cell::toned(Tone::Muted, said),
            Cell::toned(Tone::Muted, count.to_string()),
            Cell::plain(""),
            Cell::toned(Tone::Muted, what),
        ]));
    }
    table
}

fn nothing_resolved(language: &LanguageResolution) -> bool {
    let r = &language.resolution;
    r.total_cross_file() > 0 && r.resolved_project + r.resolved_external == 0
}

/// Each language: its files, the share of its counted references that
/// resolved, and that share as a bar; a caution where nothing resolved.
fn languages_table(languages: &[LanguageResolution], glyphs: Glyphs) -> Table {
    let mut table = Table::new(vec![
        titled_column("language", Holds::Words),
        titled_column("files", Holds::Figure),
        titled_column("resolved", Holds::Figure),
        Column::new("", Holds::Words),
        Column::new("", Holds::Rest),
    ]);
    for language in languages {
        let r = &language.resolution;
        let resolved = r.resolved_project + r.resolved_external;
        let (share_tone, bar_tone, note) = match nothing_resolved(language) {
            true => (
                Tone::Caution,
                Tone::Faint,
                format!("{} nothing in it resolved", glyphs.mark(Mark::Caution)),
            ),
            false => (Tone::Plain, Tone::Done, String::new()),
        };
        table = table.row(Row::new(vec![
            Cell::plain(language.language.as_str()),
            Cell::plain(language.files.to_string()),
            Cell::toned(share_tone, share_or_whole(resolved, r.total_cross_file())),
            Cell::toned(bar_tone, bar(r.decided_ratio(), glyphs)),
            Cell::toned(Tone::Caution, note),
        ]));
    }
    table
}

/// `ratio` of a whole drawn as a fine bar of [`BAR_WIDTH`] cells, the cells
/// it leaves empty drawn as the empty track.
fn bar(ratio: f64, glyphs: Glyphs) -> String {
    let filled = match fine_bar(ratio, 1.0, BAR_WIDTH, glyphs) {
        FineBar::Measured(drawn) => drawn,
        FineBar::Cut { .. } => glyphs
            .fine_steps()
            .iter()
            .last()
            .map_or_else(String::new, |full| full.to_string().repeat(BAR_WIDTH)),
    };
    let empty = BAR_WIDTH.saturating_sub(filled.chars().count());
    format!("{filled}{}", glyphs.bar_empty().to_string().repeat(empty))
}

/// `part` of `whole` as a percentage with one decimal.
fn share(part: u64, whole: u64) -> String {
    match whole {
        0 => String::new(),
        whole => {
            let tenths = (part as f64 / whole as f64 * 1000.0).round() as u64;
            format_share(part, whole, tenths)
        }
    }
}

/// Each of `parts` as a percentage of their sum with one decimal, rounded
/// so the shares add up to 100.0%: each part gets the tenths it fills, and
/// the tenths left over go to the parts that came closest to one more.
fn shares(parts: &[u64]) -> Vec<String> {
    let whole: u64 = parts.iter().sum();
    if whole == 0 {
        return vec![String::new(); parts.len()];
    }
    let mut tenths: Vec<u64> = parts.iter().map(|part| part * 1000 / whole).collect();
    let left = 1000 - tenths.iter().sum::<u64>();
    let mut closest: Vec<(&mut u64, u64)> = tenths
        .iter_mut()
        .zip(parts.iter().map(|part| part * 1000 % whole))
        .collect();
    closest.sort_by_key(|&(_, rest)| std::cmp::Reverse(rest));
    for (filled, _) in closest.into_iter().take(left as usize) {
        *filled += 1;
    }
    parts
        .iter()
        .zip(tenths)
        .map(|(&part, tenths)| format_share(part, whole, tenths))
        .collect()
}

/// `tenths` of a percent of `whole` as written, never rounded to none or to
/// all: a part too small to show reads `<0.1%`, a part short of the whole by
/// too little `>99.9%`.
fn format_share(part: u64, whole: u64, tenths: u64) -> String {
    match tenths {
        0 if part > 0 => "<0.1%".to_string(),
        1000 if part < whole => ">99.9%".to_string(),
        tenths => format!("{}.{}%", tenths / 10, tenths % 10),
    }
}

/// [`share`], and the whole of nothing read as all of it, as the graph's
/// resolved ratio reads it.
fn share_or_whole(part: u64, whole: u64) -> String {
    match whole {
        0 => "100.0%".to_string(),
        whole => share(part, whole),
    }
}

/// How many of the findings [`cleanup_table`] counts have a safe fix, by row.
struct Cleanup {
    unused_symbols: usize,
    unused_files: usize,
    cycles: usize,
}

impl Cleanup {
    /// The safe fixes `kndo fix` would plan by default for the unused and
    /// cyclic findings of `report`.
    fn new(ws: &Workspace, report: &Report) -> Self {
        let mut cleanup = report.clone();
        cleanup
            .findings
            .retain(|f| matches!(f.check, Check::Unused | Check::Cyclic));
        let fixed: HashSet<FindingId> = ws
            .plan_fixes_for_report(&cleanup, &FixOptions::default())
            .unwrap_or_default()
            .into_iter()
            .filter(|fix| fix.safety == FixSafety::Safe)
            .map(|fix| fix.finding_id)
            .collect();
        let count = |wanted: fn(Check, &Subject) -> bool| {
            cleanup
                .findings
                .iter()
                .filter(|f| fixed.contains(&f.id) && wanted(f.check, &f.subject))
                .count()
        };
        Self {
            unused_symbols: count(|check, subject| {
                check == Check::Unused && matches!(subject, Subject::Symbol { .. })
            }),
            unused_files: count(|check, subject| {
                check == Check::Unused && matches!(subject, Subject::File { .. })
            }),
            cycles: count(|check, _| check == Check::Cyclic),
        }
    }

    fn total(&self) -> usize {
        self.unused_symbols + self.unused_files + self.cycles
    }

    /// The checks with a safe fix, as `kndo fix --only` names them.
    fn checks(&self) -> Vec<Check> {
        let mut checks = Vec::new();
        if self.unused_symbols + self.unused_files > 0 {
            checks.push(Check::Unused);
        }
        if self.cycles > 0 {
            checks.push(Check::Cyclic);
        }
        checks
    }
}

/// What there is to clean: unused symbols and files, each out of all there
/// are, and import cycles, with how many have a safe fix.
fn cleanup_table(report: &Report, cleanup: &Cleanup) -> Table {
    let health = &report.health;
    let fixable = |count: usize| match count {
        0 => String::new(),
        count => format!("{count} {} a safe fix", plural(count, "has", "have")),
    };
    let rows = [
        (
            "unused symbols",
            health.unused_symbols,
            health.symbols.to_string(),
            cleanup.unused_symbols,
        ),
        (
            "unused files",
            health.unused_files,
            health.files.to_string(),
            cleanup.unused_files,
        ),
        (
            "import cycles",
            health.cycles,
            String::new(),
            cleanup.cycles,
        ),
    ];
    Table::new(vec![
        titled_column("to clean", Holds::Words),
        titled_column("count", Holds::Figure),
        titled_column("of", Holds::Figure),
        Column::new("", Holds::Rest),
    ])
    .rows(rows.into_iter().map(|(said, count, of, fixes)| {
        Row::new(vec![
            Cell::plain(said),
            Cell::plain(count.to_string()),
            Cell::plain(of),
            Cell::plain(fixable(fixes)),
        ])
    }))
}

/// The safe fixes as a diff, when there is one, and every finding.
fn next(rerun: &Rerun, report: &Report, cleanup: &Cleanup) -> Next {
    let mut next = Next::new();
    if cleanup.total() > 0 {
        let mut fixes = rerun.clone();
        fixes.only = cleanup.checks();
        let said = match cleanup.cycles {
            0 => format!(
                "see the {} {} as a diff",
                cleanup.total(),
                plural(cleanup.total(), "removal", "removals")
            ),
            _ => format!("see the {} as a diff", counted(cleanup.total(), "safe fix")),
        };
        next.push(fixes.fix("--dry-run"), said);
    }
    let findings = report.findings.len();
    if findings > 0 {
        next.push(
            rerun.check(&[], None),
            format!(
                "the {}, by what they ask of you",
                counted(findings, "finding")
            ),
        );
    }
    next
}
