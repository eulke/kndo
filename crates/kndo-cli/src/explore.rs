//! `kndo explore`: the findings as a queue to work through, full screen.
//!
//! The list holds the piles [`Triage`] sorts findings into, in the order a
//! reader works them: `review` first, since kndo will not edit those, then
//! `fix now`, `one cause` and `noted`. The pile the selection is in shows every
//! row. Where the screen holds a rail beside the detail, every other pile
//! shows its first rows; where it holds one pane, only its heading. `one
//! cause` and `noted` list one row per group, and `enter` opens a group to
//! its findings.
//!
//! A selected finding opens as `kndo check --full` opens it: beside the rail
//! when the screen holds both, under its row after `enter` when it holds one
//! pane.
//!
//! Two keys write, and nothing else does. `f` puts the finding's planned fix
//! on the card `kndo fix -i` shows; `s` asks for a reason and writes the
//! inline `kndo-ignore` comment that keeps the finding (see [`kndo::keep`]).
//! Both write through the library's syntax guard, then the page analyses
//! the project again.
//!
//! Surco windows a list from the heading above it, so every list on the page
//! is a heading followed by its rows: piles, files under their directory,
//! symbols under their file.

use crate::views;
use crate::views::check::{
    EdgeListHint, FindingDetail, all_fixes_options, load_source_cached, node_of,
};
use crate::views::finding::{
    RowLayout, cause_description, check_description, finding_list_lines, finding_row,
    kind_and_name, no_fix_reason, plural, severity_mark,
};
use crate::views::fix::{DiffAction, FixCard, Proposal};
use crate::views::graph::{EdgeDirection, impact_doc, usages_doc};
use kndo::analyze::CheckOptions;
use kndo::{
    Confidence, Finding, Fix, FixPlan, KeepPlan, LineSpan, NoFix, Pile, ProjectPath, Report,
    Severity, SymbolKind, Triage, Visibility, Workspace, dependency_fixes,
};
use std::collections::{HashMap, HashSet};
use surco_cli::{ColorWhen, TerminalEnv};
use surco_core::components::{
    Code, Headline, KeyList, Labelled, Legend, Lines, Meter, Noted, Overlay, Prose, Region, Screen,
    Side, SideWidth, StatusMark, TypedAnswer, TypedRow,
};
use surco_core::width::INDENT;
use surco_core::{
    App, Asked, Asks, Boxes, Cells, Depth, Doc, Edit, Element, Hidden, Input, LaysRegion, Leaving,
    Line, Mark, Markup, NoopPerformer, Paned, Piece, Press, Sight, Step, Stroke, TextField, View,
    Within, window_rows,
};
use surco_tokens::{Space, Syntax, Tone, TypeRole};
use surco_tui::{Config, Failure};

/// Launch the interactive `kndo explore` TUI for `ws`.
pub fn run_explore(ws: Workspace, color: ColorWhen) -> Result<(), String> {
    let env = TerminalEnv::detect();
    let config =
        Config::new(env.glyphs(), env.paint(true, color), env.motion()).with_minimum(60, 14);
    let app = ExploreApp::new(ws);
    map_explore_result(surco_tui::run(app, NoopPerformer, config))
}

fn map_explore_result(result: Result<Leaving, Failure>) -> Result<(), String> {
    match result {
        Ok(Leaving::Done) => Ok(()),
        Ok(Leaving::Interrupted) => Err("interactive exploration interrupted".to_string()),
        Err(err) => Err(err.to_string()),
    }
}

/// The piles in the order a reader works them: what kndo will not edit
/// first, then what it would.
const PILE_ORDER: [Pile; 4] = [Pile::Review, Pile::FixNow, Pile::OneCause, Pile::Noted];

/// The rows a pile the selection is not in shows beside the detail, and the
/// most rows an opened finding keeps above it in one pane.
const SHOWN_ROWS: usize = 3;

/// What the list holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExploreView {
    Triage,
    Files,
    Symbols,
}

impl ExploreView {
    const ALL: [ExploreView; 3] = [
        ExploreView::Triage,
        ExploreView::Files,
        ExploreView::Symbols,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Triage => "triage",
            Self::Files => "files",
            Self::Symbols => "symbols",
        }
    }

    const fn key(self) -> char {
        match self {
            Self::Triage => '1',
            Self::Files => '2',
            Self::Symbols => '3',
        }
    }
}

/// A row of the triage list a reader can select.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Entry {
    /// A finding, by its index in the report.
    Finding(usize),
    /// A group of `one cause` or `noted`, by its place in the pile.
    Group(Pile, usize),
}

/// What the detail says about the selected row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Detail {
    /// The row's overview: a finding as `kndo check --full` opens it, a group,
    /// a file, a symbol.
    Overview,
    Uses,
    UsedBy,
    Impact,
}

/// The overlay the page shows over the list, if any.
enum ActiveOverlay {
    None,
    Help,
    Filter,
    /// The card `kndo fix -i` shows, for the selected finding's fix.
    Fix(Box<FixCard>),
    /// A reason for the comment that keeps `finding`, by its index in the
    /// report.
    Keep {
        finding: usize,
        plan: KeepPlan,
        reason: TextField,
    },
}

struct FileItem {
    path: ProjectPath,
    language: String,
    symbols_count: usize,
    imports_count: usize,
    imported_by_count: usize,
    search_text: String,
}

struct SymbolItem {
    selector: String,
    path: ProjectPath,
    name: String,
    kind: SymbolKind,
    visibility: Visibility,
    lines: LineSpan,
    uses_count: usize,
    used_by_count: usize,
    cyclomatic: u32,
    search_text: String,
}

/// One analysis of the project and what the page lists from it.
struct Analysis {
    ws: Workspace,
    report: Report,
    triage: Triage,
    /// The pile each finding sits in, by its index in the report.
    piles: Vec<Pile>,
    /// What the filter matches each finding against, lowercased.
    search_texts: Vec<String>,
    files: Vec<FileItem>,
    symbols: Vec<SymbolItem>,
}

impl Analysis {
    fn new(ws: Workspace) -> Self {
        let report = ws.check(CheckOptions::default());
        let every = all_fixes_options(&CheckOptions::default(), Confidence::Possible);
        let plan = FixPlan::new(&ws, &report, &every).unwrap_or_default();
        let triage = ws.triage(&report, &plan);
        let mut piles = vec![Pile::Noted; report.findings.len()];
        for group in triage.groups() {
            for &at in &group.findings {
                if let Some(pile) = piles.get_mut(at) {
                    *pile = group.pile;
                }
            }
        }
        let search_texts = report
            .findings
            .iter()
            .map(|f| {
                format!(
                    "{} {} {} {}",
                    views::finding_label(f),
                    views::format_subject_short(&f.subject, f.lines),
                    f.message,
                    f.confidence.as_str()
                )
                .to_lowercase()
            })
            .collect();

        let graph = ws.graph();
        let mut files: Vec<FileItem> = graph
            .files
            .iter()
            .map(|file| FileItem {
                path: file.path.clone(),
                language: file.ir.language.to_string(),
                symbols_count: file.ir.symbols.len(),
                imports_count: graph.file_imports.get(file.id.index()).map_or(0, Vec::len),
                imported_by_count: graph
                    .file_imported_by
                    .get(file.id.index())
                    .map_or(0, Vec::len),
                search_text: format!("{} {}", file.path, file.ir.language).to_lowercase(),
            })
            .collect();
        files.sort_by(|a, b| {
            (a.path.dir(), a.path.file_name()).cmp(&(b.path.dir(), b.path.file_name()))
        });
        let mut symbols: Vec<SymbolItem> = graph
            .all_symbols()
            .map(|(sid, symbol)| {
                let selector = graph.format_symbol(sid);
                SymbolItem {
                    search_text: format!("{selector} {}", symbol.kind.as_str()).to_lowercase(),
                    selector,
                    path: graph.file(sid.file).path.clone(),
                    name: symbol.name.to_string(),
                    kind: symbol.kind,
                    visibility: symbol.visibility,
                    lines: graph.symbol_line_span(sid),
                    uses_count: graph.outgoing_for(sid).len(),
                    used_by_count: graph.incoming_for(sid).len(),
                    cyclomatic: u32::from(symbol.cyclomatic),
                }
            })
            .collect();
        symbols.sort_by(|a, b| {
            (a.path.as_str(), a.lines.start).cmp(&(b.path.as_str(), b.lines.start))
        });
        Self {
            ws,
            report,
            triage,
            piles,
            search_texts,
            files,
            symbols,
        }
    }

    fn finding_detail(&self) -> FindingDetail<'_> {
        FindingDetail {
            ws: &self.ws,
            findings: &self.report.findings,
            edge_list_hint: EdgeListHint::Key,
        }
    }
}

#[derive(Debug, PartialEq)]
struct ListSection {
    heading: String,
    items: Vec<ListRow>,
}

#[derive(Debug, PartialEq)]
enum ListRow {
    Item {
        selected: bool,
        indent: bool,
        wide: Line,
        narrow: Option<Line>,
        detail: Option<Doc>,
    },
    HiddenAbove(usize),
    More(usize),
}

/// Sectioned list piece that formats rows to the active pane width and keeps
/// the selected item in sight inside a bounded region.
#[derive(Debug, PartialEq)]
struct ExploreList {
    sections: Vec<ListSection>,
}

impl ExploreList {
    fn render_lines(&self, to: &Cells) -> (Vec<Line>, Option<usize>) {
        let mut out = Vec::new();
        let mut pointer = None;
        let under = INDENT.repeat(2);
        let detail_ctx = to.inset(under.len());
        for (idx, section) in self.sections.iter().enumerate() {
            if idx > 0 {
                out.push(Line::new());
            }
            out.push(
                to.cut(&Line::new().push(Tone::Strong, to.text(&section.heading).into_owned())),
            );
            for item in &section.items {
                match item {
                    ListRow::HiddenAbove(skip) => {
                        if let Some(hidden) = Line::hidden(*skip, Hidden::Above, to.glyphs) {
                            out.push(to.cut(&Line::new().plain(INDENT).then(hidden)));
                        }
                    }
                    ListRow::More(count) => {
                        out.push(to.cut(&Line::new().plain(INDENT).push(
                            Tone::Muted,
                            format!("{} {count} more", to.glyphs.ellipsis()),
                        )));
                    }
                    ListRow::Item {
                        selected,
                        indent,
                        wide,
                        narrow,
                        detail,
                    } => {
                        let mut lead = Line::pointed(*selected, to.glyphs);
                        if *indent {
                            lead = lead.plain(INDENT);
                        }
                        let avail = to.width.cells().saturating_sub(to.measure(&lead.text()));
                        let row = match narrow {
                            Some(short) if to.measure(&wide.text()) > avail => short.clone(),
                            _ => wide.clone(),
                        };
                        if *selected {
                            pointer = Some(out.len());
                        }
                        out.push(to.cut(&lead.then(row).on_the_selection(*selected)));
                        if let Some(doc) = detail {
                            for line in doc.cells(&detail_ctx) {
                                let indented = match line.text().is_empty() {
                                    true => line,
                                    false => line.under(&under),
                                };
                                out.push(to.cut(&indented));
                            }
                        }
                    }
                }
            }
        }
        (out, pointer)
    }
}

impl Piece for ExploreList {
    fn cells(&self, to: &Cells) -> Vec<Line> {
        self.render_lines(to).0
    }

    fn markup(&self, to: &Markup) -> String {
        let mut parts = Vec::new();
        for section in &self.sections {
            let mut lines = vec![format!("### {}", section.heading)];
            for item in &section.items {
                match item {
                    ListRow::Item { wide, detail, .. } => {
                        lines.push(format!("- {}", wide.text()));
                        if let Some(doc) = detail {
                            let body = doc.markup(&to.following());
                            if !body.trim().is_empty() {
                                lines.push(body);
                            }
                        }
                    }
                    ListRow::HiddenAbove(skip) if *skip > 0 => {
                        lines.push(format!("- ... {skip} above"));
                    }
                    ListRow::More(count) => {
                        lines.push(format!("- ... {count} more"));
                    }
                    ListRow::HiddenAbove(_) => {}
                }
            }
            parts.push(lines.join("\n"));
        }
        parts.join("\n\n")
    }

    fn boxes(&self, to: &Boxes) -> Element {
        let mut children = Vec::new();
        for (s_idx, section) in self.sections.iter().enumerate() {
            children.push(Element::Text {
                lines: vec![Line::new().push(Tone::Strong, section.heading.as_str())],
                role: TypeRole::Title3,
                wrap: true,
            });
            for (r_idx, item) in section.items.iter().enumerate() {
                if let ListRow::Item { wide, detail, .. } = item {
                    children.push(Element::Text {
                        lines: vec![wide.clone()],
                        role: TypeRole::Body,
                        wrap: false,
                    });
                    if let Some(doc) = detail {
                        children.push(doc.boxes(&to.within(&format!("s{s_idx}r{r_idx}"))));
                    }
                }
            }
        }
        Element::Stack {
            axis: surco_core::Axis::Vertical,
            gap: Space::Xs,
            align: surco_core::Align::Stretch,
            wrap: false,
            children,
        }
    }

    fn lays_region(&self) -> Option<&dyn LaysRegion> {
        Some(self)
    }
}

impl LaysRegion for ExploreList {
    fn lay(&self, to: &Cells, within: &Within<'_>) -> Paned {
        let (lines, pointer) = self.render_lines(to);
        window_rows(to, &lines, within.rows, Sight::FollowingPointer, pointer)
    }
}

/// Interactive TUI application state for `kndo explore`.
pub struct ExploreApp {
    name: String,
    analysis: Analysis,
    view: ExploreView,
    /// The selected row of the triage list.
    selected: Option<Entry>,
    /// The selected row of the files and the symbols lists, among those the
    /// filter keeps.
    cursor: [usize; 2],
    /// The groups opened to their findings.
    expanded_groups: HashSet<(Pile, usize)>,
    /// Whether the selected row's detail is opened under it, in one pane.
    detail_open: bool,
    detail: Detail,
    scroll_top: usize,
    max_scroll: usize,
    filter_query: String,
    filter_input: TextField,
    overlay: ActiveOverlay,
    status: Option<Noted>,
    /// Set when a write failed, or went through and the analysis after it
    /// failed: the page may then show the project as it was before the
    /// write, so its lines and offsets are not safe to edit from.
    stale: bool,
}

impl ExploreApp {
    /// Build an [`ExploreApp`] from an analyzed [`Workspace`].
    pub fn new(ws: Workspace) -> Self {
        let name = views::workspace_name(&ws);
        let mut app = Self {
            name,
            analysis: Analysis::new(ws),
            view: ExploreView::Triage,
            selected: None,
            cursor: [0; 2],
            expanded_groups: HashSet::new(),
            detail_open: false,
            detail: Detail::Overview,
            scroll_top: 0,
            max_scroll: 0,
            filter_query: String::new(),
            filter_input: TextField::holding(""),
            overlay: ActiveOverlay::None,
            status: None,
            stale: false,
        };
        app.selected = app.sequence().first().copied();
        if app.selected.is_none() {
            app.view = ExploreView::Files;
        }
        app
    }

    fn needle(&self) -> String {
        self.filter_query.trim().to_lowercase()
    }

    fn matches(&self, at: usize) -> bool {
        let needle = self.needle();
        needle.is_empty()
            || self
                .analysis
                .search_texts
                .get(at)
                .is_some_and(|text| text.contains(&needle))
    }

    /// The findings of `group` the filter keeps.
    fn members(&self, group: &kndo::Group) -> Vec<usize> {
        group
            .findings
            .iter()
            .copied()
            .filter(|&at| self.matches(at))
            .collect()
    }

    /// The rows of `pile` a reader can select, in order: findings, or for
    /// `one cause` and `noted` each group and, when opened, its findings.
    fn entries(&self, pile: Pile) -> Vec<Entry> {
        let mut entries = Vec::new();
        for (index, group) in self.analysis.triage.pile(pile).enumerate() {
            let members = self.members(group);
            if members.is_empty() {
                continue;
            }
            match pile {
                Pile::Review | Pile::FixNow => {
                    entries.extend(members.into_iter().map(Entry::Finding))
                }
                Pile::OneCause | Pile::Noted => {
                    entries.push(Entry::Group(pile, index));
                    if self.expanded_groups.contains(&(pile, index)) {
                        entries.extend(members.into_iter().map(Entry::Finding));
                    }
                }
            }
        }
        entries
    }

    /// Every row a reader can select, pile after pile.
    fn sequence(&self) -> Vec<Entry> {
        PILE_ORDER
            .iter()
            .flat_map(|&pile| self.entries(pile))
            .collect()
    }

    /// The selected triage row, or the first when the selected one is gone.
    fn selected_entry(&self) -> Option<Entry> {
        let sequence = self.sequence();
        self.selected
            .filter(|entry| sequence.contains(entry))
            .or_else(|| sequence.first().copied())
    }

    fn pile_of(&self, entry: Entry) -> Pile {
        match entry {
            Entry::Finding(at) => self.analysis.piles.get(at).copied().unwrap_or(Pile::Noted),
            Entry::Group(pile, _) => pile,
        }
    }

    fn group(&self, pile: Pile, index: usize) -> Option<&kndo::Group> {
        self.analysis.triage.pile(pile).nth(index)
    }

    /// The selected finding and its index in the report, when a finding is
    /// selected.
    fn selected_finding(&self) -> Option<(usize, &Finding)> {
        match (self.view, self.selected_entry()) {
            (ExploreView::Triage, Some(Entry::Finding(at))) => {
                Some((at, self.analysis.report.findings.get(at)?))
            }
            _ => None,
        }
    }

    fn files(&self) -> Vec<&FileItem> {
        let needle = self.needle();
        self.analysis
            .files
            .iter()
            .filter(|file| file.search_text.contains(&needle))
            .collect()
    }

    fn symbols(&self) -> Vec<&SymbolItem> {
        let needle = self.needle();
        self.analysis
            .symbols
            .iter()
            .filter(|symbol| symbol.search_text.contains(&needle))
            .collect()
    }

    fn selected_file(&self) -> Option<&FileItem> {
        let files = self.files();
        files
            .get(self.cursor[0].min(files.len().saturating_sub(1)))
            .copied()
    }

    fn selected_symbol(&self) -> Option<&SymbolItem> {
        let symbols = self.symbols();
        symbols
            .get(self.cursor[1].min(symbols.len().saturating_sub(1)))
            .copied()
    }

    /// The selector of the graph node the selected row names, for `u`, `b`
    /// and `i`.
    fn selected_node(&self) -> Option<String> {
        match self.view {
            ExploreView::Triage => {
                let (_, f) = self.selected_finding()?;
                node_of(&self.analysis.ws, &f.subject).map(|node| node.selector)
            }
            ExploreView::Files => self.selected_file().map(|file| file.path.to_string()),
            ExploreView::Symbols => self.selected_symbol().map(|symbol| symbol.selector.clone()),
        }
    }

    /// Where the selected row sits in its pile: the pile, which, of how many.
    fn position(&self) -> Option<(Pile, usize, usize)> {
        let entry = self.selected_entry()?;
        let pile = self.pile_of(entry);
        let rows: Vec<Entry> = match entry {
            Entry::Group(..) => self
                .entries(pile)
                .into_iter()
                .filter(|e| matches!(e, Entry::Group(..)))
                .collect(),
            Entry::Finding(_) => self
                .analysis
                .triage
                .pile(pile)
                .flat_map(|group| self.members(group))
                .map(Entry::Finding)
                .collect(),
        };
        let at = rows.iter().position(|row| *row == entry)?;
        Some((pile, at + 1, rows.len()))
    }

    // Moving.

    fn step(&mut self, by: isize) {
        self.scroll_top = 0;
        match self.view {
            ExploreView::Triage => {
                let sequence = self.sequence();
                let Some(last) = sequence.len().checked_sub(1) else {
                    self.selected = None;
                    return;
                };
                let at = self
                    .selected_entry()
                    .and_then(|entry| sequence.iter().position(|e| *e == entry))
                    .unwrap_or(0);
                let to = at.saturating_add_signed(by).min(last);
                self.selected = sequence.get(to).copied();
            }
            ExploreView::Files | ExploreView::Symbols => {
                let len = match self.view {
                    ExploreView::Files => self.files().len(),
                    _ => self.symbols().len(),
                };
                let last = len.saturating_sub(1);
                let [files_cursor, symbols_cursor] = &mut self.cursor;
                let cursor = match self.view {
                    ExploreView::Files => files_cursor,
                    _ => symbols_cursor,
                };
                *cursor = (*cursor).min(last).saturating_add_signed(by).min(last);
            }
        }
    }

    fn go_to(&mut self, view: ExploreView) {
        self.view = view;
        self.detail = Detail::Overview;
        self.detail_open = false;
        self.scroll_top = 0;
    }

    fn apply_filter(&mut self, query: String) {
        self.filter_query = query;
        self.selected = self.sequence().first().copied();
        self.cursor = [0; 2];
        self.scroll_top = 0;
    }

    // Acting.

    /// `f`: the card for the selected finding's fix, or why it has none.
    fn ask_fix(&mut self) {
        if self.refuse_if_stale() {
            return;
        }
        let Some((at, _)) = self.selected_finding() else {
            return;
        };
        let planned = match self.analysis.triage.planned(at) {
            Ok(planned) => planned,
            Err(no_fix) => {
                let said = format!("no fix · {}", no_fix_reason(no_fix));
                self.status = Some(Noted::new(Mark::Skipped, said));
                return;
            }
        };
        let planned_fixes: Vec<Fix> = (0..self.analysis.report.findings.len())
            .filter_map(|at| self.analysis.triage.fix(at))
            .map(|planned| planned.fix.clone())
            .collect();
        let Some(mut with) = dependency_fixes(
            &self.analysis.ws,
            &self.analysis.report.findings,
            &planned_fixes,
            &planned.fix,
        ) else {
            let said = format!("no fix · {}", no_fix_reason(&NoFix::MissingDependency));
            self.status = Some(Noted::new(Mark::Skipped, said));
            return;
        };
        let fixes = [with.remove(0)];
        match Proposal::from_fixes(&self.analysis.ws, &self.analysis.report, &fixes) {
            Ok(mut proposals) if !proposals.is_empty() => {
                let card = FixCard::new(proposals.remove(0), with, (0, 1), 0, 0);
                self.overlay = ActiveOverlay::Fix(Box::new(card));
            }
            Ok(_) => {}
            Err(why) => self.status = Some(Noted::new(Mark::Failed, why)),
        }
    }

    /// `s`: ask for the reason that keeps the selected finding, or say why
    /// no comment can keep it.
    fn ask_keep(&mut self) {
        if self.refuse_if_stale() {
            return;
        }
        let Some((at, f)) = self.selected_finding() else {
            return;
        };
        match self.analysis.ws.plan_keep(f) {
            Ok(plan) => {
                self.overlay = ActiveOverlay::Keep {
                    finding: at,
                    plan,
                    reason: TextField::holding(""),
                };
            }
            Err(refused) => {
                self.status = Some(Noted::new(
                    Mark::Skipped,
                    format!("nothing written · {refused}"),
                ));
            }
        }
    }

    /// Whether the page is stale, older than the files on disk, saying so
    /// when it is.
    fn refuse_if_stale(&mut self) -> bool {
        if self.stale {
            self.status = Some(Noted::new(
                Mark::Failed,
                "nothing written · this page is older than the last write: quit and open it again",
            ));
        }
        self.stale
    }

    /// Write `fixes`, the selected finding's and those it needs, saying
    /// what was written and what was not.
    fn write_fixes(&mut self, fixes: &[Fix]) {
        let outcome = match self.analysis.ws.apply_selected_fixes(
            &self.analysis.report.findings,
            fixes,
            false,
        ) {
            Ok(outcome) => outcome,
            Err(err) => {
                // What is on disk may no longer be what the page shows.
                self.stale = true;
                self.status = Some(Noted::new(Mark::Failed, err.to_string()));
                return;
            }
        };
        let Some(first) = outcome.applied.first() else {
            let why = outcome
                .skipped
                .first()
                .map_or("", |skip| skip.reason.as_str());
            self.status = Some(Noted::new(Mark::Failed, format!("nothing written · {why}")));
            return;
        };
        let written: Vec<String> = outcome
            .files_modified
            .iter()
            .chain(&outcome.files_deleted)
            .map(ToString::to_string)
            .collect();
        let mut said = match outcome.applied.len() {
            1 => first.title.clone(),
            n => format!("{} and {} more", first.title, views::counted(n - 1, "fix")),
        };
        said.push_str(&format!(" · written to {}", written.join(", ")));
        if let Some(skip) = outcome.skipped.first() {
            said.push_str(&format!(" · not written: {}: {}", skip.title, skip.reason));
        }
        self.reanalyze(said);
    }

    fn write_keep(&mut self, plan: &KeepPlan, reason: &str) {
        match self.analysis.ws.apply_keep(plan, reason) {
            Ok(()) => {
                let said = format!(
                    "kept with `{}` above {}:{}",
                    plan.comment(reason),
                    plan.path(),
                    plan.line()
                );
                self.reanalyze(said);
            }
            Err(refused) => {
                self.status = Some(Noted::new(
                    Mark::Failed,
                    format!("nothing written · {refused}"),
                ));
            }
        }
    }

    /// Analyse the project again after a write, keeping the selection at the
    /// same place in the queue, and say `written` with what is left.
    fn reanalyze(&mut self, written: String) {
        let place = self
            .selected_entry()
            .and_then(|entry| self.sequence().iter().position(|e| *e == entry))
            .unwrap_or(0);
        match self.analysis.ws.reopen_after_edits() {
            Ok(ws) => {
                self.analysis = Analysis::new(ws);
                self.expanded_groups.clear();
                let sequence = self.sequence();
                self.selected = sequence
                    .get(place.min(sequence.len().saturating_sub(1)))
                    .copied();
                let left = self.analysis.report.findings.len();
                self.status = Some(Noted::new(
                    Mark::Done,
                    format!(
                        "{left} {} left · {written}",
                        plural(left, "finding", "findings")
                    ),
                ));
            }
            Err(err) => {
                self.stale = true;
                self.status = Some(Noted::new(
                    Mark::Failed,
                    format!("{written} · kndo could not analyse the project again: {err}"),
                ));
            }
        }
        self.detail = Detail::Overview;
        self.scroll_top = 0;
    }

    // Answering.

    fn handle_paste(&mut self, text: &str) -> Step<()> {
        match &mut self.overlay {
            ActiveOverlay::Filter => {
                self.filter_input.paste(text);
                Step::handled()
            }
            ActiveOverlay::Keep { reason, .. } => {
                reason.paste(text);
                Step::handled()
            }
            ActiveOverlay::None | ActiveOverlay::Help | ActiveOverlay::Fix(_) => Step::ignored(),
        }
    }

    fn handle_stroke(&mut self, stroke: Stroke) -> Step<()> {
        match std::mem::replace(&mut self.overlay, ActiveOverlay::None) {
            ActiveOverlay::None => {
                self.status = None;
                self.handle_page_stroke(stroke)
            }
            ActiveOverlay::Help => {
                if !matches!(stroke, Stroke::Decline | Stroke::Char('?' | 'q')) {
                    self.overlay = ActiveOverlay::Help;
                }
                Step::handled()
            }
            ActiveOverlay::Filter => match self.filter_input.press(stroke) {
                Edit::Editing => {
                    self.overlay = ActiveOverlay::Filter;
                    Step::handled()
                }
                Edit::Answered(typed) => {
                    self.apply_filter(typed.value);
                    Step::handled()
                }
                Edit::Declined => Step::handled(),
                Edit::Interrupted => Step::leave(Leaving::Interrupted),
            },
            ActiveOverlay::Fix(mut card) => match card.take(Asked::Key(stroke)) {
                Press::Stay | Press::Moved => {
                    self.overlay = ActiveOverlay::Fix(card);
                    Step::handled()
                }
                Press::Answer(action) => {
                    match action {
                        DiffAction::Apply | DiffAction::ApplyAllSafe => {
                            self.write_fixes(&card.fixes());
                        }
                        DiffAction::Skip | DiffAction::Quit => {
                            self.status = Some(Noted::new(Mark::Skipped, "nothing written"));
                        }
                    }
                    Step::handled()
                }
                Press::Decline => {
                    self.status = Some(Noted::new(Mark::Skipped, "nothing written"));
                    Step::handled()
                }
                Press::Interrupt => Step::leave(Leaving::Interrupted),
            },
            ActiveOverlay::Keep {
                finding,
                plan,
                mut reason,
            } => match reason.press(stroke) {
                Edit::Editing => {
                    self.overlay = ActiveOverlay::Keep {
                        finding,
                        plan,
                        reason,
                    };
                    Step::handled()
                }
                Edit::Answered(typed) if typed.value.trim().is_empty() => {
                    self.status = Some(Noted::new(
                        Mark::Skipped,
                        "nothing written · a keep needs a reason",
                    ));
                    Step::handled()
                }
                Edit::Answered(typed) => {
                    self.write_keep(&plan, &typed.value);
                    Step::handled()
                }
                Edit::Declined => {
                    self.status = Some(Noted::new(Mark::Skipped, "nothing written"));
                    Step::handled()
                }
                Edit::Interrupted => Step::leave(Leaving::Interrupted),
            },
        }
    }

    fn handle_page_stroke(&mut self, stroke: Stroke) -> Step<()> {
        match stroke {
            Stroke::Char('q') => return Step::leave(Leaving::Done),
            Stroke::Decline => {
                if self.detail != Detail::Overview {
                    self.detail = Detail::Overview;
                    self.scroll_top = 0;
                } else if self.detail_open {
                    self.detail_open = false;
                } else if !self.filter_query.is_empty() {
                    self.apply_filter(String::new());
                    self.filter_input = TextField::holding("");
                } else {
                    return Step::leave(Leaving::Done);
                }
            }
            Stroke::Char('?') => self.overlay = ActiveOverlay::Help,
            Stroke::Char('/') => {
                self.filter_input = TextField::holding(&self.filter_query);
                self.overlay = ActiveOverlay::Filter;
            }
            Stroke::Char(key @ '1'..='3') => {
                if let Some(view) = ExploreView::ALL.into_iter().find(|view| view.key() == key) {
                    self.go_to(view);
                }
            }
            Stroke::Up | Stroke::Char('k') => self.step(-1),
            Stroke::Down | Stroke::Char('j') => self.step(1),
            Stroke::Home => self.step(isize::MIN / 2),
            Stroke::End => self.step(isize::MAX / 2),
            Stroke::PageUp => self.scroll_top = self.scroll_top.saturating_sub(8),
            Stroke::PageDown => self.scroll_top = (self.scroll_top + 8).min(self.max_scroll),
            Stroke::Enter => match (self.view, self.selected_entry()) {
                (ExploreView::Triage, Some(Entry::Group(pile, index))) => {
                    if !self.expanded_groups.remove(&(pile, index)) {
                        self.expanded_groups.insert((pile, index));
                    }
                }
                _ => {
                    self.detail_open = !self.detail_open || self.detail != Detail::Overview;
                    self.detail = Detail::Overview;
                    self.scroll_top = 0;
                }
            },
            Stroke::Char('f') => self.ask_fix(),
            Stroke::Char('s') => self.ask_keep(),
            Stroke::Char(key @ ('u' | 'b' | 'i')) if self.selected_node().is_some() => {
                self.detail = match key {
                    'u' => Detail::Uses,
                    'b' => Detail::UsedBy,
                    _ => Detail::Impact,
                };
                self.detail_open = true;
                self.scroll_top = 0;
            }
            _ => return Step::ignored(),
        }
        Step::handled()
    }

    // Drawing the list.

    fn list(&self, single_pane: bool, inline_detail: Option<Doc>) -> Doc {
        match self.view {
            ExploreView::Triage => self.triage_list(single_pane, inline_detail),
            ExploreView::Files => self.files_list(inline_detail),
            ExploreView::Symbols => self.symbols_list(inline_detail),
        }
    }

    fn empty_list(&self, what: &str) -> Doc {
        let said = match self.filter_query.is_empty() {
            true => format!("no {what}"),
            false => format!("no {what} match `{}`", self.filter_query),
        };
        Doc::new().with(Noted::new(Mark::Done, said))
    }

    fn triage_list(&self, single_pane: bool, mut inline_detail: Option<Doc>) -> Doc {
        let selected = self.selected_entry();
        let current = selected.map(|entry| self.pile_of(entry));
        let mut sections = Vec::new();
        for pile in PILE_ORDER {
            let entries = self.entries(pile);
            if entries.is_empty() {
                continue;
            }
            let count: usize = self
                .analysis
                .triage
                .pile(pile)
                .map(|group| self.members(group).len())
                .sum();
            let items = match (Some(pile) == current, single_pane) {
                (true, _) => self.current_rows(&entries, selected, inline_detail.take()),
                (false, true) => Vec::new(),
                (false, false) => self.first_rows(pile, &entries),
            };
            sections.push(ListSection {
                heading: format!("{} · {count}", pile.as_str()),
                items,
            });
        }
        match sections.is_empty() {
            true => self.empty_list("findings"),
            false => Doc::new().with(ExploreList { sections }),
        }
    }

    /// Every row of the pile the selection is in; in one pane with the
    /// selected row opened, at most [`SHOWN_ROWS`] above it.
    fn current_rows(
        &self,
        entries: &[Entry],
        selected: Option<Entry>,
        mut inline_detail: Option<Doc>,
    ) -> Vec<ListRow> {
        let at = entries.iter().position(|entry| Some(*entry) == selected);
        let skip = match (inline_detail.is_some(), at) {
            (true, Some(at)) => at.saturating_sub(SHOWN_ROWS),
            _ => 0,
        };
        let mut rows = Vec::new();
        if skip > 0 {
            rows.push(ListRow::HiddenAbove(skip));
        }
        for &entry in entries.iter().skip(skip) {
            let on = Some(entry) == selected;
            let detail = match on {
                true => inline_detail.take(),
                false => None,
            };
            rows.push(self.entry_row(entry, on, detail));
        }
        rows
    }

    /// A pile the selection is not in, beside the detail: its first rows,
    /// groups closed, and how many more.
    fn first_rows(&self, pile: Pile, entries: &[Entry]) -> Vec<ListRow> {
        let closed: Vec<Entry> = entries
            .iter()
            .copied()
            .filter(|entry| {
                matches!(pile, Pile::Review | Pile::FixNow) || matches!(entry, Entry::Group(..))
            })
            .collect();
        let mut rows: Vec<ListRow> = closed
            .iter()
            .take(SHOWN_ROWS)
            .map(|&entry| self.entry_row(entry, false, None))
            .collect();
        if closed.len() > SHOWN_ROWS {
            rows.push(ListRow::More(closed.len() - SHOWN_ROWS));
        }
        rows
    }

    fn entry_row(&self, entry: Entry, on: bool, detail: Option<Doc>) -> ListRow {
        let indent = matches!(
            entry,
            Entry::Finding(at)
                if matches!(
                    self.analysis.piles.get(at),
                    Some(Pile::OneCause | Pile::Noted)
                )
        );
        let (wide, narrow) = match entry {
            Entry::Finding(at) => match self.analysis.report.findings.get(at) {
                Some(f) => {
                    let (wide, narrow) = finding_list_lines(f);
                    (wide, Some(narrow))
                }
                None => (Line::new(), None),
            },
            Entry::Group(pile, index) => self.group_row_lines(pile, index),
        };
        ListRow::Item {
            selected: on,
            indent,
            wide,
            narrow,
            detail,
        }
    }

    /// A group in one row: the cause and where it reaches for `one cause`,
    /// the check and how many for `noted`.
    fn group_row_lines(&self, pile: Pile, index: usize) -> (Line, Option<Line>) {
        let Some(group) = self.group(pile, index) else {
            return (Line::new(), None);
        };
        let members = self.members(group);
        let findings = &self.analysis.report.findings;
        let severity = members
            .first()
            .and_then(|&at| findings.get(at))
            .map_or(Severity::Info, |f| f.severity);
        let check = group.check.as_str();
        let (said, short) = match pile {
            Pile::OneCause => {
                let name = group.name.as_deref().unwrap_or_default();
                let reach = self.analysis.finding_detail().count_places(
                    &members
                        .iter()
                        .filter_map(|&at| findings.get(at))
                        .collect::<Vec<_>>(),
                );
                (
                    severity_mark(severity)
                        .plain(cause_description(group.check, name))
                        .push(Tone::Muted, format!("  {reach}")),
                    severity_mark(severity)
                        .plain(format!("`{name}`"))
                        .push(Tone::Muted, format!("  {reach}")),
                )
            }
            _ => (
                severity_mark(severity).plain(check).push(
                    Tone::Muted,
                    format!("  {} · {}", members.len(), check_description(group.check)),
                ),
                severity_mark(severity)
                    .plain(check)
                    .push(Tone::Muted, format!("  {}", members.len())),
            ),
        };
        (said, Some(short))
    }

    fn files_list(&self, mut inline_detail: Option<Doc>) -> Doc {
        let files = self.files();
        if files.is_empty() {
            return self.empty_list("files");
        }
        let selected = self.cursor[0].min(files.len() - 1);
        let mut counts: HashMap<&ProjectPath, usize> = HashMap::new();
        for f in &self.analysis.report.findings {
            if let Some(path) = f.subject.path() {
                *counts.entry(path).or_default() += 1;
            }
        }
        let mut sections = Vec::new();
        let mut items: Vec<ListRow> = Vec::new();
        let mut dir: Option<&str> = None;
        for (at, file) in files.iter().enumerate() {
            if dir != Some(file.path.dir()) {
                if let Some(dir) = dir {
                    sections.push(ListSection {
                        heading: dir_label(dir),
                        items,
                    });
                    items = Vec::new();
                }
                dir = Some(file.path.dir());
            }
            let on = at == selected;
            let mut row = Line::new().plain(file.path.file_name());
            match counts.get(&file.path) {
                Some(&count) => {
                    row = row.push(
                        Tone::Muted,
                        format!("  {count} {}", plural(count, "finding", "findings")),
                    );
                }
                None => row = row.push(Tone::Muted, format!("  {}", file.language)),
            }
            items.push(ListRow::Item {
                selected: on,
                indent: false,
                wide: row,
                narrow: None,
                detail: match on {
                    true => inline_detail.take(),
                    false => None,
                },
            });
        }
        if let Some(dir) = dir {
            sections.push(ListSection {
                heading: dir_label(dir),
                items,
            });
        }
        Doc::new().with(ExploreList { sections })
    }

    fn symbols_list(&self, mut inline_detail: Option<Doc>) -> Doc {
        let symbols = self.symbols();
        if symbols.is_empty() {
            return self.empty_list("symbols");
        }
        let selected = self.cursor[1].min(symbols.len() - 1);
        let mut sections = Vec::new();
        let mut items: Vec<ListRow> = Vec::new();
        let mut file: Option<&ProjectPath> = None;
        for (at, symbol) in symbols.iter().enumerate() {
            if file != Some(&symbol.path) {
                if let Some(file) = file {
                    sections.push(ListSection {
                        heading: file.to_string(),
                        items,
                    });
                    items = Vec::new();
                }
                file = Some(&symbol.path);
            }
            let on = at == selected;
            let row = Line::new()
                .push(Tone::Code(Syntax::Function), symbol.name.as_str())
                .push(
                    Tone::Muted,
                    format!("  {} :{}", symbol.kind.as_str(), symbol.lines.start),
                );
            items.push(ListRow::Item {
                selected: on,
                indent: false,
                wide: row,
                narrow: None,
                detail: match on {
                    true => inline_detail.take(),
                    false => None,
                },
            });
        }
        if let Some(file) = file {
            sections.push(ListSection {
                heading: file.to_string(),
                items,
            });
        }
        Doc::new().with(ExploreList { sections })
    }

    // Drawing the detail.

    /// What the selected row opens to; nothing when no row is selected, since
    /// the list says why.
    fn detail(&self) -> Doc {
        if self.detail != Detail::Overview {
            return self.graph(self.selected_node());
        }
        let detail = match self.view {
            ExploreView::Triage => match self.selected_entry() {
                Some(Entry::Finding(at)) => Some(self.finding_detail(at)),
                Some(Entry::Group(pile, index)) => Some(self.group_detail(pile, index)),
                None => None,
            },
            ExploreView::Files => self.selected_file().map(|file| self.file_detail(file)),
            ExploreView::Symbols => self
                .selected_symbol()
                .map(|symbol| self.symbol_detail(symbol)),
        };
        detail.unwrap_or_default()
    }

    /// A finding as `kndo check --full` opens it: a warning or error with
    /// its source, an info finding as its row, then what kndo knows of it.
    fn finding_detail(&self, at: usize) -> Doc {
        let Some(f) = self.analysis.report.findings.get(at) else {
            return Doc::new();
        };
        let detail = self.analysis.finding_detail();
        let mut sources = HashMap::new();
        let problem = detail.problem(f, &mut sources);
        let facts = detail.facts(f, self.analysis.triage.planned(at), &problem);
        let doc = match f.severity {
            Severity::Info => Doc::new().with(Lines::new(finding_row(
                f,
                self.analysis.triage.fix(at),
                RowLayout::Page { with_id: false },
            ))),
            Severity::Error | Severity::Warning => Doc::new().with(problem),
        };
        doc.with(facts)
    }

    fn group_detail(&self, pile: Pile, index: usize) -> Doc {
        let Some(group) = self.group(pile, index) else {
            return Doc::new();
        };
        let detail = self.analysis.finding_detail();
        match pile {
            Pile::OneCause => {
                let mut sources = HashMap::new();
                Doc::new().with(Lines::new(detail.cause(group, &mut sources)))
            }
            _ => {
                let members = self.members(group);
                let severity = members
                    .first()
                    .and_then(|&at| self.analysis.report.findings.get(at))
                    .map_or(Severity::Info, |f| f.severity);
                Doc::new().with(Lines::new(vec![
                    views::finding::indented_mark(severity).plain(format!(
                        "{} {} · {}",
                        members.len(),
                        group.check.as_str(),
                        check_description(group.check)
                    )),
                    Line::new()
                        .plain(INDENT)
                        .plain(INDENT)
                        .push(Tone::Muted, detail.directory_summary(group)),
                ]))
            }
        }
    }

    fn graph(&self, selector: Option<String>) -> Doc {
        let Some(selector) = selector else {
            return Doc::new().with(Noted::new(Mark::Absent, "this row names no graph node"));
        };
        let ws = &self.analysis.ws;
        let doc = match self.detail {
            Detail::Uses => ws
                .usages_in(&selector)
                .map(|usages| usages_doc(&usages, EdgeDirection::Uses, Depth::Full)),
            Detail::UsedBy => ws
                .usages_of(&selector)
                .map(|usages| usages_doc(&usages, EdgeDirection::UsedBy, Depth::Full)),
            Detail::Impact => ws
                .impact(&selector)
                .map(|res| impact_doc(ws, &selector, &res, Depth::Full)),
            Detail::Overview => None,
        };
        doc.unwrap_or_else(|| {
            Doc::new().with(Noted::new(Mark::Caution, format!("not found: {selector}")))
        })
    }

    fn file_detail(&self, file: &FileItem) -> Doc {
        let headline = Headline::new(Mark::Running, file.path.as_str(), &file.language)
            .fact(views::counted(file.symbols_count, "symbol"))
            .fact(format!("imports {}", file.imports_count))
            .fact(format!("imported by {}", file.imported_by_count));
        let mut doc = Doc::new().with(headline);
        let rows: Vec<Line> = self
            .analysis
            .report
            .findings
            .iter()
            .enumerate()
            .filter(|(_, f)| f.subject.path() == Some(&file.path))
            .flat_map(|(at, f)| {
                finding_row(
                    f,
                    self.analysis.triage.fix(at),
                    RowLayout::Page { with_id: false },
                )
            })
            .collect();
        if !rows.is_empty() {
            doc = doc.with(Lines::new(rows));
        }
        let mut sources = HashMap::new();
        if let Some(text) = load_source_cached(&self.analysis.ws, &file.path, &mut sources) {
            let (snippet, start, total) = window_source(text, 1, 0, 50);
            if !snippet.is_empty() {
                let mut code = Code::whole(file.path.as_str(), None, &snippet).start_line(start);
                if total > 50 {
                    code = code.cut(50, views::counted(total, "line"));
                }
                doc = doc.with(code);
            }
        }
        doc
    }

    fn symbol_detail(&self, symbol: &SymbolItem) -> Doc {
        let headline = Headline::new(Mark::Running, symbol.name.as_str(), symbol.kind.as_str())
            .fact(symbol.visibility.as_str())
            .fact(format!("{}:{}", symbol.path, symbol.lines.start));
        let label = |word: &str| Line::new().push(Tone::Muted, word);
        let facts = Labelled::new()
            .row(label("selector"), Some(symbol.selector.as_str()))
            .row(label("uses"), Some(symbol.uses_count.to_string()))
            .row(label("used by"), Some(symbol.used_by_count.to_string()))
            .row(label("complexity"), Some(symbol.cyclomatic.to_string()));
        let mut doc = Doc::new().with(headline).with(facts);
        let mut sources = HashMap::new();
        if let Some(text) = load_source_cached(&self.analysis.ws, &symbol.path, &mut sources) {
            let lines = (symbol.lines.end.saturating_sub(symbol.lines.start) as usize + 1).min(36);
            let (snippet, start, _) = window_source(text, symbol.lines.start as usize, 0, lines);
            if !snippet.is_empty() {
                doc = doc.with(Code::whole(symbol.path.as_str(), None, &snippet).start_line(start));
            }
        }
        doc
    }

    // Drawing the screen.

    fn legend(&self, single_pane: bool) -> Legend {
        match &self.overlay {
            ActiveOverlay::Fix(card) => return card.legend().clone(),
            ActiveOverlay::Keep { .. } => {
                return Legend::new()
                    .key(Stroke::Enter, "write it")
                    .key(Stroke::Decline, "write nothing");
            }
            ActiveOverlay::Filter => {
                return Legend::new()
                    .key(Stroke::Enter, "apply")
                    .key(Stroke::Decline, "cancel");
            }
            ActiveOverlay::Help => return Legend::new().key(Stroke::Decline, "close"),
            ActiveOverlay::None => {}
        }
        let mut legend = Legend::new().arrows("move");
        match (self.view, self.selected_entry()) {
            (ExploreView::Triage, Some(Entry::Group(pile, index))) => {
                let open = self.expanded_groups.contains(&(pile, index));
                legend = legend.key(Stroke::Enter, if open { "close" } else { "open" });
            }
            (ExploreView::Triage, Some(Entry::Finding(_))) => {
                if single_pane {
                    legend = legend.key(
                        Stroke::Enter,
                        if self.detail_open { "close" } else { "open" },
                    );
                }
                legend = legend
                    .key(Stroke::Char('f'), "fix")
                    .key(Stroke::Char('s'), "keep");
            }
            (ExploreView::Triage, None) => {}
            (ExploreView::Files | ExploreView::Symbols, _) => {
                if single_pane {
                    legend = legend.key(
                        Stroke::Enter,
                        if self.detail_open { "close" } else { "open" },
                    );
                }
            }
        }
        if self.selected_node().is_some() {
            legend = legend
                .key(Stroke::Char('u'), "uses")
                .key(Stroke::Char('b'), "used by")
                .key(Stroke::Char('i'), "impact");
        }
        if self.detail != Detail::Overview {
            legend = legend.key(Stroke::Decline, "back");
        }
        legend = legend.key(Stroke::Char('/'), "filter");
        for view in ExploreView::ALL {
            if view != self.view {
                legend = legend.key(Stroke::Char(view.key()), view.name());
            }
        }
        legend
            .key(Stroke::Char('?'), "keys")
            .key(Stroke::Char('q'), "quit")
    }

    fn help(&self) -> Overlay {
        let keys = KeyList::with_legend(
            Legend::new()
                .arrows("move")
                .pair(Stroke::Char('j'), Stroke::Char('k'), "move")
                .key(
                    Stroke::Enter,
                    "open the row: a finding, a group, a file, a symbol",
                )
                .key(
                    Stroke::Char('f'),
                    "the fix kndo planned, on the card kndo fix -i shows",
                )
                .key(
                    Stroke::Char('s'),
                    "keep the finding: a kndo-ignore comment with your reason",
                )
                .key(Stroke::Char('u'), "what the row uses")
                .key(Stroke::Char('b'), "what uses it")
                .key(Stroke::Char('i'), "what a change reaches")
                .pair(Stroke::PageUp, Stroke::PageDown, "scroll the detail")
                .key(Stroke::Char('/'), "filter the list")
                .key(Stroke::Char('1'), "triage")
                .key(Stroke::Char('2'), "files")
                .key(Stroke::Char('3'), "symbols")
                .key(Stroke::Decline, "back, clear the filter, or leave")
                .key(Stroke::Char('q'), "leave"),
        )
        .said(
            "Work through the findings: f writes a fix, s keeps a finding with a reason. \
             Nothing else writes.",
        );
        Overlay::new("kndo explore keys", Doc::new().with(keys))
            .legend(Legend::new().key(Stroke::Decline, "close"))
    }

    fn keep_overlay(&self, finding: usize, plan: &KeepPlan, reason: &TextField) -> Overlay {
        let name = self
            .analysis
            .report
            .findings
            .get(finding)
            .map(|f| kind_and_name(&self.analysis.ws, f))
            .unwrap_or_default();
        let asked = Line::new().plain(format!(
            "kndo writes `{}` above line {} of {}",
            plan.comment("<reason>"),
            plan.line(),
            plan.path()
        ));
        let answer = TypedAnswer::new(asked, TypedRow::from_field("reason: ", reason))
            .placeholder("why it stays")
            .hint("enter writes it · an empty reason or esc writes nothing");
        Overlay::new(format!("keep {name}"), Doc::new().with(answer)).legend(
            Legend::new()
                .key(Stroke::Enter, "write it")
                .key(Stroke::Decline, "write nothing"),
        )
    }

    fn append_tally(&self, mut screen: Screen) -> Screen {
        let findings = &self.analysis.report.findings;
        let failed = kndo::should_fail_findings(findings, Some(Severity::Info));
        let mut first = true;
        for (severity, word, words) in [
            (Severity::Error, "error", "errors"),
            (Severity::Warning, "warning", "warnings"),
            (Severity::Info, "info", "info"),
        ] {
            let count = findings.iter().filter(|f| f.severity == severity).count();
            if count == 0 {
                continue;
            }
            let mark = match (first && failed, severity) {
                (true, _) | (_, Severity::Error) => Mark::Failed,
                (_, Severity::Warning) => Mark::Caution,
                (_, Severity::Info) => Mark::Absent,
            };
            screen = screen.tally(StatusMark::new(mark, word).with_plural(words), count);
            first = false;
        }
        match first {
            true => screen.tally(
                StatusMark::new(Mark::Done, "finding").with_plural("findings"),
                0,
            ),
            false => screen,
        }
    }
}

fn dir_label(dir: &str) -> String {
    match dir.is_empty() {
        true => ".".to_string(),
        false => dir.to_string(),
    }
}

impl App for ExploreApp {
    type News = ();
    type Effect = ();

    fn update(&mut self, input: Input<Self::News>) -> Step<Self::Effect> {
        match input {
            Input::Laid(laid) => {
                self.max_scroll = laid.main.last_first;
                self.scroll_top = self.scroll_top.min(self.max_scroll);
                Step::handled()
            }
            Input::Key(Stroke::Interrupt) => Step::leave(Leaving::Interrupted),
            Input::Key(stroke) => self.handle_stroke(stroke),
            Input::Paste(text) => self.handle_paste(&text),
            Input::Closing(_) => Step::leave(Leaving::Interrupted),
            _ => Step::ignored(),
        }
    }

    fn view(&self, on: &View) -> Screen {
        let single_pane = !on.beside;
        let main = match (&self.overlay, single_pane) {
            (ActiveOverlay::Fix(card), _) => {
                Region::new(self.detail().with(card.card())).in_sight(Sight::From(self.scroll_top))
            }
            (_, false) => Region::new(self.detail()).in_sight(Sight::From(self.scroll_top)),
            (_, true) => {
                let inline_detail = match self.detail_open || self.detail != Detail::Overview {
                    true => Some(self.detail()),
                    false => None,
                };
                Region::new(self.list(true, inline_detail))
            }
        };
        let mut trail = vec![
            "kndo".to_string(),
            self.name.clone(),
            self.view.name().to_string(),
        ];
        if !self.filter_query.is_empty() {
            trail.push(format!("filter `{}`", self.filter_query));
        }
        let mut screen = Screen::new(main)
            .trail(trail)
            .legend(self.legend(single_pane))
            .title(format!("kndo explore · {}", self.name));
        if !single_pane {
            let list = Region::new(self.list(false, None));
            screen = screen.side(Side::left(list).width(SideWidth::Third).focused(true));
        }
        if matches!(self.overlay, ActiveOverlay::None)
            && self.view == ExploreView::Triage
            && let Some((pile, at, of)) = self.position()
        {
            screen = screen.meter(Meter::new(format!("{} {at} of {of}", pile.as_str())));
        }
        screen = self.append_tally(screen);
        if let Some(status) = &self.status {
            screen = screen.noted(status.clone());
        }
        match &self.overlay {
            ActiveOverlay::Help => screen = screen.overlay(self.help()),
            ActiveOverlay::Filter => {
                let answer = TypedAnswer::new(
                    Line::new().plain("Keep the rows that match:"),
                    TypedRow::from_field("/ ", &self.filter_input),
                )
                .placeholder("a path, a name, a check or words of a message")
                .hint("enter filters · esc cancels");
                screen = screen.overlay(
                    Overlay::new("filter", Doc::new().with(answer)).legend(
                        Legend::new()
                            .key(Stroke::Enter, "apply")
                            .key(Stroke::Decline, "cancel"),
                    ),
                );
            }
            ActiveOverlay::Keep {
                finding,
                plan,
                reason,
            } => {
                screen = screen.overlay(self.keep_overlay(*finding, plan, reason));
            }
            ActiveOverlay::Fix(_) | ActiveOverlay::None => {}
        }
        screen
    }

    fn room_needed(&self, least: (usize, usize), has: (usize, usize)) -> Doc {
        Doc::new().with(Prose::new(format!(
            "kndo explore needs at least {}x{} cells (currently {}x{}): resize terminal or press q to exit.",
            least.0, least.1, has.0, has.1
        )))
    }
}

/// Up to `max_lines` lines of `text` from `context_before` lines above
/// `center_line`, with the first line's number and how many lines `text`
/// has.
fn window_source(
    text: &str,
    center_line: usize,
    context_before: usize,
    max_lines: usize,
) -> (String, usize, usize) {
    let lines: Vec<&str> = text
        .lines()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let total = lines.len();
    if total == 0 {
        return (String::new(), 1, 0);
    }
    let target = center_line.clamp(1, total);
    let start_idx = target.saturating_sub(1 + context_before);
    let slice = lines
        .iter()
        .skip(start_idx)
        .take(max_lines)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    (slice, start_idx + 1, total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kndo::Kndo;
    use surco_cli::Paint;
    use surco_core::{Glyphs, Letters, Motion, Posture, ScreenLaid, Width};
    use surco_test::TerminalDriver;

    struct Driven {
        inner: TerminalDriver<ExploreApp, NoopPerformer>,
        cols: u16,
        rows: u16,
        glyphs: Glyphs,
    }

    impl Driven {
        fn start(app: ExploreApp, cols: u16, rows: u16, glyphs: Glyphs) -> Self {
            Self {
                inner: TerminalDriver::start(app, NoopPerformer, cols, rows, glyphs, Paint::Plain),
                cols,
                rows,
                glyphs,
            }
        }

        fn press(&mut self, stroke: Stroke) -> Option<Leaving> {
            self.inner.key(stroke);
            self.inner.leaving()
        }

        fn type_text(&mut self, text: &str) {
            for ch in text.chars() {
                let stroke = match ch {
                    '\n' | '\r' => Stroke::Enter,
                    other => Stroke::Char(other),
                };
                self.inner.key(stroke);
            }
        }

        fn resize(&mut self, cols: u16, rows: u16) {
            self.cols = cols;
            self.rows = rows;
            self.inner.resize(cols, rows);
        }

        fn text(&self) -> String {
            self.inner.screen_text()
        }

        fn screen_cells(&self) -> surco_core::components::ScreenCells {
            let view = View {
                glyphs: self.glyphs,
                motion: Motion::Still,
                posture: Posture::Terminal,
                beside: usize::from(self.cols) >= surco_tui::BESIDE_MIN_COLUMNS,
            };
            let screen = self.inner.app().view(&view);
            let cells = Cells {
                glyphs: self.glyphs,
                width: Width::of(Some(usize::from(self.cols)), None),
                motion: Motion::Still,
                letters: match self.glyphs {
                    Glyphs::Ascii => Letters::Ascii,
                    Glyphs::Unicode => Letters::AsWritten,
                },
            };
            screen.cells(&cells, usize::from(self.rows))
        }

        fn cursor(&self) -> Option<(usize, usize)> {
            self.screen_cells().caret
        }

        fn laid(&self) -> ScreenLaid {
            self.screen_cells().laid
        }

        fn assert_contains(&self, needle: &str) {
            let screen = self.text();
            assert!(screen.contains(needle), "no `{needle}` in:\n{screen}");
        }

        fn assert_not_contains(&self, needle: &str) {
            let screen = self.text();
            assert!(
                !screen.contains(needle),
                "unexpected `{needle}` in:\n{screen}"
            );
        }

        fn assert_ascii(&self) {
            let screen = self.text();
            assert!(screen.is_ascii(), "non-ASCII in:\n{screen}");
        }

        fn assert_layout_invariants(&self) {
            let sc = self.screen_cells();
            assert!(sc.lines.len() <= usize::from(self.rows));
            let cells = Cells {
                glyphs: self.glyphs,
                width: Width::of(Some(usize::from(self.cols)), None),
                motion: Motion::Still,
                letters: match self.glyphs {
                    Glyphs::Ascii => Letters::Ascii,
                    Glyphs::Unicode => Letters::AsWritten,
                },
            };
            for line in &sc.lines {
                let w = cells.measure(&line.text());
                assert!(
                    w <= usize::from(self.cols),
                    "line width {w} exceeded {}: {:?}",
                    self.cols,
                    line.text()
                );
            }
            if matches!(self.glyphs, Glyphs::Ascii) {
                self.assert_ascii();
            }
        }
    }

    fn sample_explore_workspace() -> Workspace {
        Kndo::from_memory([
            (
                "package.json",
                r#"{
  "name": "explore-demo",
  "main": "src/index.ts",
  "dependencies": {
    "zod": "^3.23.0"
  }
}"#,
            ),
            (
                "src/index.ts",
                r#"import { requireAuth } from "./auth";
import { a } from "./cycle_a";

export function mainEntry(): number {
  requireAuth();
  return a();
}
"#,
            ),
            (
                "src/auth.ts",
                r#"import { z } from "zod";

export function verifyToken(raw: string): boolean {
  return z.string().safeParse(raw).success;
}

export function requireAuth(): boolean {
  return verifyToken("ok");
}

export function deadHelper(): number {
  return 99;
}
"#,
            ),
            (
                "src/internal.ts",
                r#"export function onlyInternal(): number {
  return 7;
}
export function publicCaller(): number {
  return onlyInternal() + 1;
}
"#,
            ),
            (
                "src/cycle_a.ts",
                r#"import { b } from "./cycle_b";
export function a(): number {
  return b();
}
"#,
            ),
            (
                "src/cycle_b.ts",
                r#"import { a } from "./cycle_a";
export function b(): number {
  return a();
}
"#,
            ),
        ])
        .expect("memory workspace")
    }

    fn driven(columns: u16, rows: u16, glyphs: Glyphs) -> Driven {
        Driven::start(
            ExploreApp::new(sample_explore_workspace()),
            columns,
            rows,
            glyphs,
        )
    }

    fn text(driver: &Driven) -> String {
        driver.text()
    }

    #[test]
    fn explore_app_renders_navigates_filters_and_preserves_invariants() {
        let mut driver = driven(120, 36, Glyphs::Unicode);
        driver.assert_layout_invariants();
        driver.assert_contains("kndo › explore-demo › triage");
        driver.assert_contains("fix now · ");
        driver.assert_contains("deadHelper");

        driver.press(Stroke::Char('j'));
        driver.assert_layout_invariants();

        // The files list heads each directory, the symbols list each file.
        driver.press(Stroke::Char('2'));
        driver.assert_contains("kndo › explore-demo › files");
        driver.assert_contains("auth.ts");
        driver.assert_contains("cycle_a.ts");
        driver.press(Stroke::Char('3'));
        driver.assert_contains("src/auth.ts");
        driver.assert_contains("verifyToken");
        driver.assert_contains("requireAuth");

        // What the selected symbol uses, what uses it, what a change reaches.
        driver.press(Stroke::Char('u'));
        driver.assert_contains("esc back");
        driver.press(Stroke::Char('b'));
        driver.press(Stroke::Char('i'));
        driver.press(Stroke::Decline);
        driver.assert_not_contains("esc back");

        // Help opens over the page, and esc closes it without leaving.
        driver.press(Stroke::Char('?'));
        driver.assert_contains("kndo explore keys");
        assert!(driver.press(Stroke::Decline).is_none());
        driver.assert_not_contains("kndo explore keys");

        // The filter takes the cursor, narrows the list, and esc clears it.
        driver.press(Stroke::Char('1'));
        driver.press(Stroke::Char('/'));
        assert!(driver.cursor().is_some(), "expected filter input cursor");
        driver.type_text("deadHelper\n");
        driver.assert_contains("filter `deadHelper`");
        driver.assert_contains("deadHelper");
        driver.assert_not_contains("onlyInternal");
        assert!(driver.press(Stroke::Decline).is_none());
        driver.assert_not_contains("filter `deadHelper`");

        // Below the side width the list is the only pane.
        driver.resize(100, 24);
        assert!(driver.laid().side.is_none());
        driver.assert_layout_invariants();
        driver.assert_contains("enter open");

        // `room_needed` explains the 60x14 minimum cleanly.
        let short_cols = driver
            .inner
            .app()
            .room_needed((60, 14), (59, 14))
            .cells(&Cells::unicode(59))
            .into_iter()
            .map(|l| l.text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(short_cols.contains("needs at least 60x14"), "{short_cols}");
        let short_rows = driver
            .inner
            .app()
            .room_needed((60, 14), (60, 13))
            .cells(&Cells::unicode(60))
            .into_iter()
            .map(|l| l.text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(short_rows.contains("needs at least 60x14"), "{short_rows}");

        driver.resize(120, 36);
        assert!(driver.laid().side.is_some());

        let exit = driver.press(Stroke::Char('q'));
        assert_eq!(exit, Some(Leaving::Done));
    }

    #[test]
    fn explore_lists_the_piles_review_first_with_rows_under_each() {
        let driver = driven(120, 36, Glyphs::Unicode);
        let screen = text(&driver);
        let at = |heading: &str| {
            screen
                .find(heading)
                .unwrap_or_else(|| panic!("no `{heading}` in:\n{screen}"))
        };
        assert!(at("review · 1") < at("fix now · 3"), "{screen}");
        // Each pile is a list of rows, not one row between counts.
        for row in [
            "cycle_b.ts",
            "deadHelper  auth.ts:11",
            "verifyToken  auth.ts:3",
        ] {
            assert!(screen.contains(row), "no `{row}` in:\n{screen}");
        }
        assert!(screen.contains("review 1 of 1"), "{screen}");
        // The detail pane says what `kndo check --full` says of the selected one.
        assert!(
            screen.contains("no fix  kndo has no edit for this finding"),
            "{screen}"
        );
    }

    #[test]
    fn explore_alone_opens_the_selected_finding_under_its_row_on_enter() {
        let mut driver = driven(80, 30, Glyphs::Unicode);
        driver.assert_not_contains("used by");
        driver.press(Stroke::Enter);
        let screen = text(&driver);
        let row = screen
            .lines()
            .position(|line| line.contains('▸'))
            .expect("a pointed row");
        let detail = screen
            .lines()
            .position(|line| line.contains("used by") || line.contains("no fix"))
            .expect("the opened finding");
        assert!(detail > row, "the finding opens under its row:\n{screen}");
        driver.assert_contains("enter close");
        driver.press(Stroke::Decline);
        driver.assert_not_contains("enter close");
    }

    /// `f` on a finding whose fix needs another writes both, and the card
    /// says so before anything is written.
    #[test]
    fn explore_f_writes_a_fix_with_the_fixes_it_needs() {
        let dir = tempfile::tempdir().expect("tempdir");
        for (path, text) in crate::views::fix::tests::NEEDS_STALE {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            std::fs::write(path, text).expect("write");
        }
        let ws = Kndo::builder()
            .source(kndo::DiskSource::new(dir.path()).expect("source"))
            .no_cache()
            .build()
            .expect("workspace");
        let mut driver = Driven::start(ExploreApp::new(ws), 120, 36, Glyphs::Unicode);
        driver.press(Stroke::Char('/'));
        driver.type_text("legacy\n");
        driver.press(Stroke::Char('f'));
        driver.assert_contains("with  delete unused file `src/stale.ts`");
        driver.assert_contains("write it and the 1 fix it needs");
        driver.press(Stroke::Char('y'));
        driver.assert_contains("written to src/h.ts, src/stale.ts");
        assert!(!dir.path().join("src/stale.ts").exists());
        let h = std::fs::read_to_string(dir.path().join("src/h.ts")).expect("h.ts");
        assert!(!h.contains("legacy"), "{h}");
    }

    /// A write that fails leaves the page stale: it writes nothing more
    /// until it is opened again.
    #[cfg(unix)]
    #[test]
    fn explore_writes_nothing_more_after_a_write_fails() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        for (path, text) in crate::views::fix::tests::NEEDS_STALE {
            let (path, text) = match path {
                "src/stale.ts" => ("src/locked/stale.ts", text.replace("'./h'", "'../h'")),
                _ => (path, text.to_string()),
            };
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            std::fs::write(path, text).expect("write");
        }
        let locked = dir.path().join("src/locked");
        let mode = |m| {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(m)).expect("mode")
        };
        mode(0o555);
        // Someone allowed to write anywhere cannot be made to fail this way.
        if std::fs::write(locked.join("probe"), "").is_ok() {
            mode(0o755);
            return;
        }
        let ws = Kndo::builder()
            .source(kndo::DiskSource::new(dir.path()).expect("source"))
            .no_cache()
            .build()
            .expect("workspace");
        let mut driver = Driven::start(ExploreApp::new(ws), 120, 36, Glyphs::Unicode);
        driver.press(Stroke::Char('/'));
        driver.type_text("legacy\n");
        driver.press(Stroke::Char('f'));
        driver.press(Stroke::Char('y'));
        let failed = text(&driver);
        driver.press(Stroke::Char('f'));
        let again = text(&driver);
        mode(0o755);
        assert!(
            failed.contains("could not write `src/locked/stale.ts`"),
            "{failed}"
        );
        assert!(
            again.contains("this page is older than the last write"),
            "{again}"
        );
    }

    #[test]
    fn explore_f_and_s_say_why_when_they_write_nothing() {
        let mut driver = driven(120, 36, Glyphs::Unicode);
        // The import cycle leads the queue, and kndo has no edit for it.
        driver.press(Stroke::Char('f'));
        driver.assert_contains("no fix · kndo has no edit for this finding");
        // `src/internal.ts` is an unused file: no line takes a comment.
        driver.press(Stroke::Char('/'));
        driver.type_text("src/internal.ts\n");
        driver.press(Stroke::Char('s'));
        driver.assert_contains("nothing written · this finding has no line a comment can go above");
        driver.assert_not_contains("reason:");
    }

    #[test]
    fn explore_app_ascii_mode_and_ctrl_c_and_info_fidelity() {
        let mut driver = driven(120, 36, Glyphs::Ascii);
        driver.assert_ascii();
        driver.assert_layout_invariants();

        // `onlyInternal` is `internal-only`, an info finding: no warning mark.
        driver.press(Stroke::Char('/'));
        driver.type_text("onlyInternal\n");
        driver.assert_contains("onlyInternal");
        driver.assert_contains("info");
        driver.assert_ascii();

        driver.press(Stroke::PageDown);
        driver.press(Stroke::PageUp);

        let exit = driver.press(Stroke::Interrupt);
        assert_eq!(exit, Some(Leaving::Interrupted));
    }

    #[test]
    fn map_explore_result_distinguishes_clean_exit_from_interrupt_and_terminal_failure() {
        assert!(map_explore_result(Ok(Leaving::Done)).is_ok());

        let interrupted = map_explore_result(Ok(Leaving::Interrupted)).unwrap_err();
        assert!(interrupted.contains("interrupted"), "{interrupted}");

        let not_tty = map_explore_result(Err(Failure::NotInteractive)).unwrap_err();
        assert!(not_tty.contains("not interactive"), "{not_tty}");

        let unheld = map_explore_result(Err(Failure::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no tty",
        ))))
        .unwrap_err();
        assert!(unheld.contains("no tty"), "{unheld}");
    }
}
