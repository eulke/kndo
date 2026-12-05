//! `kndo explore`: the findings as a queue to work through, full screen.
//!
//! The list holds the piles [`Triage`] sorts findings into, in the order a
//! reader works them: `review` first, since kndo will not edit those, then
//! `fix now`, `one cause` and `noted`. The pile the pointer is in shows every
//! row. Where the screen holds a rail beside the detail, every other pile
//! shows its first rows; where it holds one pane, only its heading. `one
//! cause` and `noted` list one row per group, and `enter` opens a group to
//! its findings.
//!
//! A pointed finding opens as `kndo check --full` opens it: beside the rail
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
use crate::views::check::{EdgeListHint, FindingDetail, every_fix, load_source_cached, node_of};
use crate::views::finding::{
    RowLayout, cause_said, finding_row, finds, marked, named, no_fix_said, plural,
};
use crate::views::fix::{FixCard, Proposal};
use crate::views::graph::{EdgeDirection, impact_doc, usages_doc};
use kndo::analyze::CheckOptions;
use kndo::{
    Confidence, Finding, Fix, KeepPlan, LineSpan, Pile, ProjectPath, Report, Severity, SymbolKind,
    Triage, Visibility, Workspace,
};
use std::collections::{HashMap, HashSet};
use surco_cli::interact::DiffAction;
use surco_cli::{ColorWhen, Terminal, TerminalEnv};
use surco_core::components::{
    Code, Headline, KeyList, Labelled, Legend, Measure, Noted, Overlay, Prose, Region, Screen,
    Side, Sight, StatusMark, TypedAnswer, TypedRow,
};
use surco_core::prompt::{Edit, TypedLine};
use surco_core::width::{INDENT, cell_width};
use surco_core::{
    Answerable, Block, Depth, Doc, Glyphs, Hidden, InAscii, Line, Look, Mark, Press, Stroke, Width,
};
use surco_tokens::{Syntax, Tone};
use surco_tui::layout::{SIDE_FROM, inner_columns};
use surco_tui::{Action, App, RunConfig, TerminalFailure, TuiEvent};

/// Launch the interactive `kndo explore` TUI for `ws`.
pub fn run_explore(ws: Workspace, color: ColorWhen) -> Result<(), String> {
    let env = TerminalEnv::detect();
    let config = RunConfig::from_env(&env, color);
    let mut app = ExploreApp::new(ws);
    map_explore_result(surco_tui::run(&mut app, config))
}

fn map_explore_result(result: Result<surco_tui::Exit<()>, TerminalFailure>) -> Result<(), String> {
    match result {
        Ok(surco_tui::Exit::Left | surco_tui::Exit::AskedToEnd(())) => Ok(()),
        Ok(surco_tui::Exit::Interrupted) => Err("interactive exploration interrupted".to_string()),
        Err(err) => Err(err.to_string()),
    }
}

/// The piles in the order a reader works them: what kndo will not edit
/// first, then what it would.
const ORDER: [Pile; 4] = [Pile::Review, Pile::FixNow, Pile::OneCause, Pile::Noted];

/// The rows a pile the pointer is not in shows beside the detail, and the
/// most rows an opened finding keeps above it in one pane.
const SHOWN: usize = 3;

/// What the list holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Triage,
    Files,
    Symbols,
}

impl View {
    const ALL: [View; 3] = [View::Triage, View::Files, View::Symbols];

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

/// A row of the triage list a reader can point at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Entry {
    /// A finding, by its index in the report.
    Finding(usize),
    /// A group of `one cause` or `noted`, by its place in the pile.
    Group(Pile, usize),
}

/// What the detail says about the pointed row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Detail {
    /// The row itself: a finding as `kndo check --full` opens it, a group,
    /// a file, a symbol.
    Itself,
    Uses,
    UsedBy,
    Impact,
}

/// What the page is asking the reader, if anything.
enum Asking {
    Nothing,
    Help,
    Filter,
    /// The card `kndo fix -i` shows, for the pointed finding's fix.
    Fix(Box<FixCard>),
    /// A reason for the comment that keeps finding `at`.
    Keep {
        at: usize,
        plan: KeepPlan,
        reason: TypedLine,
    },
}

struct FileItem {
    path: ProjectPath,
    language: String,
    symbols: usize,
    imports: usize,
    imported_by: usize,
    text: String,
}

struct SymbolItem {
    selector: String,
    path: ProjectPath,
    name: String,
    kind: SymbolKind,
    visibility: Visibility,
    lines: LineSpan,
    uses: usize,
    used_by: usize,
    cyclomatic: u32,
    text: String,
}

/// One analysis of the project and what the page lists from it.
struct Analysis {
    ws: Workspace,
    report: Report,
    triage: Triage,
    /// The pile each finding sits in, by its index in the report.
    piles: Vec<Pile>,
    /// What the filter matches each finding against, lowercased.
    texts: Vec<String>,
    files: Vec<FileItem>,
    symbols: Vec<SymbolItem>,
}

impl Analysis {
    fn of(ws: Workspace) -> Self {
        let report = ws.check(CheckOptions::default());
        let every = every_fix(&CheckOptions::default(), Confidence::Possible);
        let fixes = ws
            .plan_fixes_for_report(&report, &every)
            .unwrap_or_default();
        let triage = ws.triage(&report, fixes);
        let mut piles = vec![Pile::Noted; report.findings.len()];
        for group in triage.groups() {
            for &at in &group.findings {
                if let Some(pile) = piles.get_mut(at) {
                    *pile = group.pile;
                }
            }
        }
        let texts = report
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
                symbols: file.ir.symbols.len(),
                imports: graph.file_imports.get(file.id.index()).map_or(0, Vec::len),
                imported_by: graph
                    .file_imported_by
                    .get(file.id.index())
                    .map_or(0, Vec::len),
                text: format!("{} {}", file.path, file.ir.language).to_lowercase(),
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
                    text: format!("{selector} {}", symbol.kind.as_str()).to_lowercase(),
                    selector,
                    path: graph.file(sid.file).path.clone(),
                    name: symbol.name.to_string(),
                    kind: symbol.kind,
                    visibility: symbol.visibility,
                    lines: graph.symbol_line_span(sid),
                    uses: graph.outgoing_for(sid).len(),
                    used_by: graph.incoming_for(sid).len(),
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
            texts,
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

/// How wide the list is drawn and what goes under its pointed row.
struct Shape {
    /// The cells a row of the list has.
    cells: usize,
    glyphs: Glyphs,
    /// Whether the list is the only pane.
    alone: bool,
    /// The pointed row's detail, when it is opened under the row.
    opened: Vec<Line>,
}

/// Interactive TUI application state for `kndo explore`.
pub struct ExploreApp {
    name: String,
    now: Analysis,
    view: View,
    /// The pointed row of the triage list.
    pointed: Option<Entry>,
    /// The pointed row of the files and the symbols lists, among those the
    /// filter keeps.
    at: [usize; 2],
    /// The groups opened to their findings.
    opened: HashSet<(Pile, usize)>,
    /// Whether the pointed row's detail is opened under it, in one pane.
    open: bool,
    detail: Detail,
    sight: Sight,
    most: usize,
    filter: String,
    typed: TypedLine,
    asking: Asking,
    said: Option<Noted>,
    /// Set when a write went through and the analysis after it failed: the
    /// page then shows the project as it was before the write, so its lines
    /// and offsets are not safe to edit from.
    behind: bool,
}

impl ExploreApp {
    /// Build an [`ExploreApp`] from an analyzed [`Workspace`].
    pub fn new(ws: Workspace) -> Self {
        let name = views::workspace_name(&ws);
        let mut app = Self {
            name,
            now: Analysis::of(ws),
            view: View::Triage,
            pointed: None,
            at: [0; 2],
            opened: HashSet::new(),
            open: false,
            detail: Detail::Itself,
            sight: Sight::default(),
            most: 0,
            filter: String::new(),
            typed: TypedLine::holding(""),
            asking: Asking::Nothing,
            said: None,
            behind: false,
        };
        app.pointed = app.sequence().first().copied();
        if app.pointed.is_none() {
            app.view = View::Files;
        }
        app
    }

    fn needle(&self) -> String {
        self.filter.trim().to_lowercase()
    }

    fn matches(&self, at: usize) -> bool {
        let needle = self.needle();
        needle.is_empty()
            || self
                .now
                .texts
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

    /// The rows of `pile` a reader can point at, in order: findings, or for
    /// `one cause` and `noted` each group and, when opened, its findings.
    fn entries(&self, pile: Pile) -> Vec<Entry> {
        let mut entries = Vec::new();
        for (index, group) in self.now.triage.pile(pile).enumerate() {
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
                    if self.opened.contains(&(pile, index)) {
                        entries.extend(members.into_iter().map(Entry::Finding));
                    }
                }
            }
        }
        entries
    }

    /// Every row a reader can point at, pile after pile.
    fn sequence(&self) -> Vec<Entry> {
        ORDER.iter().flat_map(|&pile| self.entries(pile)).collect()
    }

    /// The pointed triage row, or the first when the pointed one is gone.
    fn entry(&self) -> Option<Entry> {
        let sequence = self.sequence();
        self.pointed
            .filter(|entry| sequence.contains(entry))
            .or_else(|| sequence.first().copied())
    }

    fn pile_of(&self, entry: Entry) -> Pile {
        match entry {
            Entry::Finding(at) => self.now.piles.get(at).copied().unwrap_or(Pile::Noted),
            Entry::Group(pile, _) => pile,
        }
    }

    fn group(&self, pile: Pile, index: usize) -> Option<&kndo::Group> {
        self.now.triage.pile(pile).nth(index)
    }

    /// The pointed finding and its index in the report, when a finding is
    /// pointed at.
    fn finding(&self) -> Option<(usize, &Finding)> {
        match (self.view, self.entry()) {
            (View::Triage, Some(Entry::Finding(at))) => {
                Some((at, self.now.report.findings.get(at)?))
            }
            _ => None,
        }
    }

    fn files(&self) -> Vec<&FileItem> {
        let needle = self.needle();
        self.now
            .files
            .iter()
            .filter(|file| file.text.contains(&needle))
            .collect()
    }

    fn symbols(&self) -> Vec<&SymbolItem> {
        let needle = self.needle();
        self.now
            .symbols
            .iter()
            .filter(|symbol| symbol.text.contains(&needle))
            .collect()
    }

    fn file(&self) -> Option<&FileItem> {
        let files = self.files();
        files
            .get(self.at[0].min(files.len().saturating_sub(1)))
            .copied()
    }

    fn symbol(&self) -> Option<&SymbolItem> {
        let symbols = self.symbols();
        symbols
            .get(self.at[1].min(symbols.len().saturating_sub(1)))
            .copied()
    }

    /// The graph node the pointed row names, for `u`, `b` and `i`.
    fn selector(&self) -> Option<String> {
        match self.view {
            View::Triage => {
                let (_, f) = self.finding()?;
                node_of(&self.now.ws, &f.subject).map(|node| node.selector)
            }
            View::Files => self.file().map(|file| file.path.to_string()),
            View::Symbols => self.symbol().map(|symbol| symbol.selector.clone()),
        }
    }

    /// Where the pointed row sits in its pile: the pile, which, of how many.
    fn position(&self) -> Option<(Pile, usize, usize)> {
        let entry = self.entry()?;
        let pile = self.pile_of(entry);
        let rows: Vec<Entry> = match entry {
            Entry::Group(..) => self
                .entries(pile)
                .into_iter()
                .filter(|e| matches!(e, Entry::Group(..)))
                .collect(),
            Entry::Finding(_) => self
                .now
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
        self.sight.top = 0;
        match self.view {
            View::Triage => {
                let sequence = self.sequence();
                let Some(last) = sequence.len().checked_sub(1) else {
                    self.pointed = None;
                    return;
                };
                let at = self
                    .entry()
                    .and_then(|entry| sequence.iter().position(|e| *e == entry))
                    .unwrap_or(0);
                let to = at.saturating_add_signed(by).min(last);
                self.pointed = sequence.get(to).copied();
            }
            View::Files | View::Symbols => {
                let len = match self.view {
                    View::Files => self.files().len(),
                    _ => self.symbols().len(),
                };
                let last = len.saturating_sub(1);
                let [files_at, symbols_at] = &mut self.at;
                let at = match self.view {
                    View::Files => files_at,
                    _ => symbols_at,
                };
                *at = (*at).min(last).saturating_add_signed(by).min(last);
            }
        }
    }

    fn go_to(&mut self, view: View) {
        self.view = view;
        self.detail = Detail::Itself;
        self.open = false;
        self.sight.top = 0;
    }

    fn filtered(&mut self, filter: String) {
        self.filter = filter;
        self.pointed = self.sequence().first().copied();
        self.at = [0; 2];
        self.sight.top = 0;
    }

    // Acting.

    /// `f`: the card for the pointed finding's fix, or why it has none.
    fn ask_fix(&mut self) {
        if self.refuses_to_write() {
            return;
        }
        let Some((at, f)) = self.finding() else {
            return;
        };
        let Some(planned) = self.now.triage.fix(at) else {
            self.said = Some(Noted::new(
                Mark::Skipped,
                format!("no fix · {}", no_fix_said(f)),
            ));
            return;
        };
        let fixes = [planned.fix.clone()];
        match Proposal::each(&self.now.ws, &self.now.report, &fixes) {
            Ok(mut proposals) if !proposals.is_empty() => {
                let card = FixCard::new(proposals.remove(0), (0, 1), 0, 0);
                self.asking = Asking::Fix(Box::new(card));
            }
            Ok(_) => {}
            Err(why) => self.said = Some(Noted::new(Mark::Failed, why)),
        }
    }

    /// `s`: ask for the reason that keeps the pointed finding, or say why
    /// no comment can keep it.
    fn ask_keep(&mut self) {
        if self.refuses_to_write() {
            return;
        }
        let Some((at, f)) = self.finding() else {
            return;
        };
        match self.now.ws.plan_keep(f) {
            Ok(plan) => {
                self.asking = Asking::Keep {
                    at,
                    plan,
                    reason: TypedLine::holding(""),
                };
            }
            Err(refused) => {
                self.said = Some(Noted::new(
                    Mark::Skipped,
                    format!("nothing written · {refused}"),
                ));
            }
        }
    }

    /// Whether the page is behind the files on disk, saying so when it is.
    fn refuses_to_write(&mut self) -> bool {
        if self.behind {
            self.said = Some(Noted::new(
                Mark::Failed,
                "nothing written · this page is older than the last write: quit and open it again",
            ));
        }
        self.behind
    }

    fn write_fix(&mut self, fix: &Fix) {
        let outcome = match self
            .now
            .ws
            .apply_selected_fixes(std::slice::from_ref(fix), false)
        {
            Ok(outcome) => outcome,
            Err(err) => {
                self.said = Some(Noted::new(Mark::Failed, err.to_string()));
                return;
            }
        };
        if let Some(skipped) = outcome.skipped.first() {
            self.said = Some(Noted::new(
                Mark::Failed,
                format!("nothing written · {}", skipped.reason),
            ));
            return;
        }
        let written: Vec<String> = outcome
            .files_modified
            .iter()
            .chain(&outcome.files_deleted)
            .map(ToString::to_string)
            .collect();
        let said = format!("{} · written to {}", fix.title, written.join(", "));
        self.analyse_again(said);
    }

    fn write_keep(&mut self, plan: &KeepPlan, reason: &str) {
        match self.now.ws.apply_keep(plan, reason) {
            Ok(()) => {
                let said = format!(
                    "kept with `{}` above {}:{}",
                    plan.comment(reason),
                    plan.path(),
                    plan.line()
                );
                self.analyse_again(said);
            }
            Err(refused) => {
                self.said = Some(Noted::new(
                    Mark::Failed,
                    format!("nothing written · {refused}"),
                ));
            }
        }
    }

    /// Analyse the project again after a write, keeping the pointer at the
    /// same place in the queue, and say `written` with what is left.
    fn analyse_again(&mut self, written: String) {
        let place = self
            .entry()
            .and_then(|entry| self.sequence().iter().position(|e| *e == entry))
            .unwrap_or(0);
        match self.now.ws.reopen_after_edits() {
            Ok(ws) => {
                self.now = Analysis::of(ws);
                self.opened.clear();
                let sequence = self.sequence();
                self.pointed = sequence
                    .get(place.min(sequence.len().saturating_sub(1)))
                    .copied();
                let left = self.now.report.findings.len();
                self.said = Some(Noted::new(
                    Mark::Done,
                    format!(
                        "{left} {} left · {written}",
                        plural(left, "finding", "findings")
                    ),
                ));
            }
            Err(err) => {
                self.behind = true;
                self.said = Some(Noted::new(
                    Mark::Failed,
                    format!("{written} · kndo could not analyse the project again: {err}"),
                ));
            }
        }
        self.detail = Detail::Itself;
        self.sight.top = 0;
    }

    // Answering.

    fn pressed(&mut self, stroke: Stroke) -> Action {
        match std::mem::replace(&mut self.asking, Asking::Nothing) {
            Asking::Nothing => {
                self.said = None;
                self.on_the_page(stroke)
            }
            Asking::Help => {
                if !matches!(stroke, Stroke::Decline | Stroke::Insert('?' | 'q')) {
                    self.asking = Asking::Help;
                }
                Action::keep()
            }
            Asking::Filter => match self.typed.apply(stroke) {
                Edit::Editing => {
                    self.asking = Asking::Filter;
                    Action::keep()
                }
                Edit::Answered(typed) => {
                    self.filtered(typed.value);
                    Action::keep()
                }
                Edit::Declined => Action::keep(),
                Edit::Interrupted => Action::interrupt(),
            },
            Asking::Fix(mut card) => match card.press(stroke) {
                Press::Stay | Press::Moved => {
                    self.asking = Asking::Fix(card);
                    Action::keep()
                }
                Press::Answer(outcome) => {
                    match outcome.value {
                        DiffAction::Apply | DiffAction::ApplyAllSafe => self.write_fix(card.fix()),
                        DiffAction::Skip | DiffAction::Quit => {
                            self.said = Some(Noted::new(Mark::Skipped, "nothing written"));
                        }
                    }
                    Action::keep()
                }
                Press::Decline => {
                    self.said = Some(Noted::new(Mark::Skipped, "nothing written"));
                    Action::keep()
                }
                Press::Interrupt => Action::interrupt(),
            },
            Asking::Keep {
                at,
                plan,
                mut reason,
            } => match reason.apply(stroke) {
                Edit::Editing => {
                    self.asking = Asking::Keep { at, plan, reason };
                    Action::keep()
                }
                Edit::Answered(typed) if typed.value.trim().is_empty() => {
                    self.said = Some(Noted::new(
                        Mark::Skipped,
                        "nothing written · a keep needs a reason",
                    ));
                    Action::keep()
                }
                Edit::Answered(typed) => {
                    self.write_keep(&plan, &typed.value);
                    Action::keep()
                }
                Edit::Declined => {
                    self.said = Some(Noted::new(Mark::Skipped, "nothing written"));
                    Action::keep()
                }
                Edit::Interrupted => Action::interrupt(),
            },
        }
    }

    fn on_the_page(&mut self, stroke: Stroke) -> Action {
        match stroke {
            Stroke::Insert('q') => return Action::leave(),
            Stroke::Decline => {
                if self.detail != Detail::Itself {
                    self.detail = Detail::Itself;
                    self.sight.top = 0;
                } else if self.open {
                    self.open = false;
                } else if !self.filter.is_empty() {
                    self.filtered(String::new());
                    self.typed = TypedLine::holding("");
                } else {
                    return Action::leave();
                }
            }
            Stroke::Insert('?') => self.asking = Asking::Help,
            Stroke::Insert('/') => {
                self.typed = TypedLine::holding(&self.filter);
                self.asking = Asking::Filter;
            }
            Stroke::Insert(key @ '1'..='3') => {
                if let Some(view) = View::ALL.into_iter().find(|view| view.key() == key) {
                    self.go_to(view);
                }
            }
            Stroke::Up | Stroke::Insert('k') => self.step(-1),
            Stroke::Down | Stroke::Insert('j') => self.step(1),
            Stroke::Home => self.step(isize::MIN / 2),
            Stroke::End => self.step(isize::MAX / 2),
            Stroke::PageUp => self.sight.top = self.sight.top.saturating_sub(8),
            Stroke::PageDown => self.sight.top = (self.sight.top + 8).min(self.most),
            Stroke::Enter => match (self.view, self.entry()) {
                (View::Triage, Some(Entry::Group(pile, index))) => {
                    if !self.opened.remove(&(pile, index)) {
                        self.opened.insert((pile, index));
                    }
                }
                _ => {
                    self.open = !self.open || self.detail != Detail::Itself;
                    self.detail = Detail::Itself;
                    self.sight.top = 0;
                }
            },
            Stroke::Insert('f') => self.ask_fix(),
            Stroke::Insert('s') => self.ask_keep(),
            Stroke::Insert(key @ ('u' | 'b' | 'i')) if self.selector().is_some() => {
                self.detail = match key {
                    'u' => Detail::Uses,
                    'b' => Detail::UsedBy,
                    _ => Detail::Impact,
                };
                self.open = true;
                self.sight.top = 0;
            }
            _ => {}
        }
        Action::keep()
    }

    // Drawing the list.

    fn list(&self, shape: &Shape) -> Doc {
        match self.view {
            View::Triage => self.triage_list(shape),
            View::Files => self.files_list(shape),
            View::Symbols => self.symbols_list(shape),
        }
    }

    fn none_said(&self, what: &str) -> Doc {
        let said = match self.filter.is_empty() {
            true => format!("no {what}"),
            false => format!("no {what} match `{}`", self.filter),
        };
        Doc::new().with(Noted::new(Mark::Done, said))
    }

    fn triage_list(&self, shape: &Shape) -> Doc {
        let pointed = self.entry();
        let current = pointed.map(|entry| self.pile_of(entry));
        let mut doc = Doc::new();
        for pile in ORDER {
            let entries = self.entries(pile);
            if entries.is_empty() {
                continue;
            }
            let count: usize = self
                .now
                .triage
                .pile(pile)
                .map(|group| self.members(group).len())
                .sum();
            let rows = match (Some(pile) == current, shape.alone) {
                (true, _) => self.current_rows(&entries, pointed, shape),
                (false, true) => Vec::new(),
                (false, false) => self.first_rows(pile, &entries, shape),
            };
            doc = doc
                .with(Block::Heading(format!("{} · {count}", pile.as_str())))
                .with(Block::Rows(rows));
        }
        match doc.is_empty() {
            true => self.none_said("findings"),
            false => doc,
        }
    }

    /// Every row of the pile the pointer is in; in one pane with the
    /// pointed row opened, at most [`SHOWN`] above it.
    fn current_rows(&self, entries: &[Entry], pointed: Option<Entry>, shape: &Shape) -> Vec<Line> {
        let at = entries.iter().position(|entry| Some(*entry) == pointed);
        let skip = match (shape.opened.is_empty(), at) {
            (false, Some(at)) => at.saturating_sub(SHOWN),
            _ => 0,
        };
        let mut rows: Vec<Line> = Line::hidden(skip, Hidden::Above, shape.glyphs)
            .map(|hidden| Line::new().plain(INDENT).then(hidden))
            .into_iter()
            .collect();
        for &entry in entries.iter().skip(skip) {
            let on = Some(entry) == pointed;
            rows.push(self.entry_row(entry, on, shape));
            if on {
                rows.extend(shape.opened.iter().cloned());
            }
        }
        rows
    }

    /// A pile the pointer is not in, beside the detail: its first rows,
    /// groups closed, and how many more.
    fn first_rows(&self, pile: Pile, entries: &[Entry], shape: &Shape) -> Vec<Line> {
        let closed: Vec<Entry> = entries
            .iter()
            .copied()
            .filter(|entry| {
                matches!(pile, Pile::Review | Pile::FixNow) || matches!(entry, Entry::Group(..))
            })
            .collect();
        let mut rows: Vec<Line> = closed
            .iter()
            .take(SHOWN)
            .map(|&entry| self.entry_row(entry, false, shape))
            .collect();
        if closed.len() > SHOWN {
            rows.push(Line::new().plain(INDENT).push(
                Tone::Muted,
                format!("{} {} more", shape.glyphs.ellipsis(), closed.len() - SHOWN),
            ));
        }
        rows
    }

    fn entry_row(&self, entry: Entry, on: bool, shape: &Shape) -> Line {
        let mut lead = Line::pointed(on, shape.glyphs);
        if let Entry::Finding(at) = entry
            && matches!(self.now.piles.get(at), Some(Pile::OneCause | Pile::Noted))
        {
            lead = lead.plain(INDENT);
        }
        let cells = shape.cells.saturating_sub(cell_width(&lead.text()));
        let row = match entry {
            Entry::Finding(at) => match self.now.report.findings.get(at) {
                Some(f) => {
                    finding_row(f, self.now.triage.fix(at), RowLayout::Listed { cells }).remove(0)
                }
                None => Line::new(),
            },
            Entry::Group(pile, index) => self.group_row(pile, index, cells),
        };
        lead.then(row).on_the_selection(on)
    }

    /// A group in one row: the cause and where it reaches for `one cause`,
    /// the check and how many for `noted`.
    fn group_row(&self, pile: Pile, index: usize, cells: usize) -> Line {
        let Some(group) = self.group(pile, index) else {
            return Line::new();
        };
        let members = self.members(group);
        let findings = &self.now.report.findings;
        let severity = members
            .first()
            .and_then(|&at| findings.get(at))
            .map_or(Severity::Info, |f| f.severity);
        let check = group.check.as_str();
        let (said, short) = match pile {
            Pile::OneCause => {
                let name = group.name.as_deref().unwrap_or_default();
                let reach = self.now.finding_detail().reach(
                    &members
                        .iter()
                        .filter_map(|&at| findings.get(at))
                        .collect::<Vec<_>>(),
                );
                (
                    marked(severity)
                        .plain(cause_said(group.check, name))
                        .push(Tone::Muted, format!("  {reach}")),
                    marked(severity)
                        .plain(format!("`{name}`"))
                        .push(Tone::Muted, format!("  {reach}")),
                )
            }
            _ => (
                marked(severity).plain(check).push(
                    Tone::Muted,
                    format!("  {} · {}", members.len(), finds(group.check)),
                ),
                marked(severity)
                    .plain(check)
                    .push(Tone::Muted, format!("  {}", members.len())),
            ),
        };
        match cell_width(&said.text()) <= cells {
            true => said,
            false => short,
        }
    }

    fn files_list(&self, shape: &Shape) -> Doc {
        let files = self.files();
        if files.is_empty() {
            return self.none_said("files");
        }
        let pointed = self.at[0].min(files.len() - 1);
        let mut counts: HashMap<&ProjectPath, usize> = HashMap::new();
        for f in &self.now.report.findings {
            if let Some(path) = f.subject.path() {
                *counts.entry(path).or_default() += 1;
            }
        }
        let mut doc = Doc::new();
        let mut rows: Vec<Line> = Vec::new();
        let mut dir: Option<&str> = None;
        for (at, file) in files.iter().enumerate() {
            if dir != Some(file.path.dir()) {
                if let Some(dir) = dir {
                    doc = doc
                        .with(Block::Heading(dir_said(dir)))
                        .with(Block::Rows(rows));
                    rows = Vec::new();
                }
                dir = Some(file.path.dir());
            }
            let on = at == pointed;
            let mut row = Line::pointed(on, shape.glyphs).plain(file.path.file_name());
            match counts.get(&file.path) {
                Some(&count) => {
                    row = row.push(
                        Tone::Muted,
                        format!("  {count} {}", plural(count, "finding", "findings")),
                    );
                }
                None => row = row.push(Tone::Muted, format!("  {}", file.language)),
            }
            rows.push(row.on_the_selection(on));
            if on {
                rows.extend(shape.opened.iter().cloned());
            }
        }
        if let Some(dir) = dir {
            doc = doc
                .with(Block::Heading(dir_said(dir)))
                .with(Block::Rows(rows));
        }
        doc
    }

    fn symbols_list(&self, shape: &Shape) -> Doc {
        let symbols = self.symbols();
        if symbols.is_empty() {
            return self.none_said("symbols");
        }
        let pointed = self.at[1].min(symbols.len() - 1);
        let mut doc = Doc::new();
        let mut rows: Vec<Line> = Vec::new();
        let mut file: Option<&ProjectPath> = None;
        for (at, symbol) in symbols.iter().enumerate() {
            if file != Some(&symbol.path) {
                if let Some(file) = file {
                    doc = doc
                        .with(Block::Heading(file.to_string()))
                        .with(Block::Rows(rows));
                    rows = Vec::new();
                }
                file = Some(&symbol.path);
            }
            let on = at == pointed;
            rows.push(
                Line::pointed(on, shape.glyphs)
                    .push(Tone::Code(Syntax::Function), symbol.name.as_str())
                    .push(
                        Tone::Muted,
                        format!("  {} :{}", symbol.kind.as_str(), symbol.lines.start),
                    )
                    .on_the_selection(on),
            );
            if on {
                rows.extend(shape.opened.iter().cloned());
            }
        }
        if let Some(file) = file {
            doc = doc
                .with(Block::Heading(file.to_string()))
                .with(Block::Rows(rows));
        }
        doc
    }

    // Drawing the detail.

    /// What the pointed row opens to; nothing when no row is pointed, since
    /// the list says why.
    fn detail(&self) -> Doc {
        if self.detail != Detail::Itself {
            return self.graph(self.selector());
        }
        let detail = match self.view {
            View::Triage => match self.entry() {
                Some(Entry::Finding(at)) => Some(self.finding_detail(at)),
                Some(Entry::Group(pile, index)) => Some(self.group_detail(pile, index)),
                None => None,
            },
            View::Files => self.file().map(|file| self.file_detail(file)),
            View::Symbols => self.symbol().map(|symbol| self.symbol_detail(symbol)),
        };
        detail.unwrap_or_default()
    }

    /// A finding as `kndo check --full` opens it: a warning or error with
    /// its source, an info finding as its row, then what kndo knows of it.
    fn finding_detail(&self, at: usize) -> Doc {
        let Some(f) = self.now.report.findings.get(at) else {
            return Doc::new();
        };
        let detail = self.now.finding_detail();
        let mut sources = HashMap::new();
        let problem = detail.problem(f, &mut sources);
        let facts = detail.facts(f, self.now.triage.fix(at), &problem);
        let doc = match f.severity {
            Severity::Info => Doc::new().with(Block::Lines(finding_row(
                f,
                self.now.triage.fix(at),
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
        let detail = self.now.finding_detail();
        match pile {
            Pile::OneCause => {
                let mut sources = HashMap::new();
                Doc::new().with(Block::Lines(detail.cause(group, &mut sources)))
            }
            _ => {
                let members = self.members(group);
                let severity = members
                    .first()
                    .and_then(|&at| self.now.report.findings.get(at))
                    .map_or(Severity::Info, |f| f.severity);
                Doc::new().with(Block::Lines(vec![
                    views::finding::lead(severity).plain(format!(
                        "{} {} · {}",
                        members.len(),
                        group.check.as_str(),
                        finds(group.check)
                    )),
                    Line::new()
                        .plain(INDENT)
                        .plain(INDENT)
                        .push(Tone::Muted, detail.spread(group)),
                ]))
            }
        }
    }

    fn graph(&self, selector: Option<String>) -> Doc {
        let Some(selector) = selector else {
            return Doc::new().with(Noted::new(Mark::Absent, "this row names no graph node"));
        };
        let ws = &self.now.ws;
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
            Detail::Itself => None,
        };
        doc.unwrap_or_else(|| {
            Doc::new().with(Noted::new(Mark::Caution, format!("not found: {selector}")))
        })
    }

    fn file_detail(&self, file: &FileItem) -> Doc {
        let headline = Headline::new(Mark::Running, file.path.as_str(), &file.language)
            .fact(views::counted(file.symbols, "symbol"))
            .fact(format!("imports {}", file.imports))
            .fact(format!("imported by {}", file.imported_by));
        let mut doc = Doc::new().with(headline);
        let rows: Vec<Line> = self
            .now
            .report
            .findings
            .iter()
            .enumerate()
            .filter(|(_, f)| f.subject.path() == Some(&file.path))
            .flat_map(|(at, f)| {
                finding_row(
                    f,
                    self.now.triage.fix(at),
                    RowLayout::Page { with_id: false },
                )
            })
            .collect();
        if !rows.is_empty() {
            doc = doc.with(Block::Lines(rows));
        }
        let mut sources = HashMap::new();
        if let Some(text) = load_source_cached(&self.now.ws, &file.path, &mut sources) {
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
            .row(label("uses"), Some(symbol.uses.to_string()))
            .row(label("used by"), Some(symbol.used_by.to_string()))
            .row(label("complexity"), Some(symbol.cyclomatic.to_string()));
        let mut doc = Doc::new().with(headline).with(facts);
        let mut sources = HashMap::new();
        if let Some(text) = load_source_cached(&self.now.ws, &symbol.path, &mut sources) {
            let lines = (symbol.lines.end.saturating_sub(symbol.lines.start) as usize + 1).min(36);
            let (snippet, start, _) = window_source(text, symbol.lines.start as usize, 0, lines);
            if !snippet.is_empty() {
                doc = doc.with(Code::whole(symbol.path.as_str(), None, &snippet).start_line(start));
            }
        }
        doc
    }

    /// The detail drawn as lines to go under the pointed row, `cells` wide.
    fn opened(&self, look: &Look, cells: usize) -> Vec<Line> {
        let under = INDENT.repeat(2);
        let look = Look {
            width: Width::exact(cells.saturating_sub(under.len())),
            ..*look
        };
        Terminal::on(look)
            .lines(&self.detail())
            .into_iter()
            .map(|line| match line.text().is_empty() {
                true => line,
                false => line.under(&under),
            })
            .collect()
    }

    // Drawing the screen.

    fn legend(&self, alone: bool) -> Legend {
        match &self.asking {
            Asking::Fix(card) => return card.legend().clone(),
            Asking::Keep { .. } => {
                return Legend::new()
                    .key("enter", "write it")
                    .key("esc", "write nothing");
            }
            Asking::Filter => return Legend::new().key("enter", "apply").key("esc", "cancel"),
            Asking::Help => return Legend::new().key("esc", "close"),
            Asking::Nothing => {}
        }
        let mut legend = Legend::new();
        if self.view == View::Triage
            && let Some((pile, at, of)) = self.position()
        {
            legend = legend.key(pile.as_str(), format!("{at} of {of}"));
        }
        legend = legend.arrows("move");
        match (self.view, self.entry()) {
            (View::Triage, Some(Entry::Group(pile, index))) => {
                let open = self.opened.contains(&(pile, index));
                legend = legend.key("enter", if open { "close" } else { "open" });
            }
            (View::Triage, Some(Entry::Finding(_))) => {
                if alone {
                    legend = legend.key("enter", if self.open { "close" } else { "open" });
                }
                legend = legend.key("f", "fix").key("s", "keep");
            }
            (View::Triage, None) => {}
            (View::Files | View::Symbols, _) => {
                if alone {
                    legend = legend.key("enter", if self.open { "close" } else { "open" });
                }
            }
        }
        if self.selector().is_some() {
            legend = legend
                .key("u", "uses")
                .key("b", "used by")
                .key("i", "impact");
        }
        if self.detail != Detail::Itself {
            legend = legend.key("esc", "back");
        }
        legend = legend.key("/", "filter");
        for view in View::ALL {
            if view != self.view {
                legend = legend.key(view.key().to_string(), view.name());
            }
        }
        legend.key("?", "keys").key("q", "quit")
    }

    fn help(&self) -> Overlay {
        let keys = KeyList {
            said: Some(
                "Work through the findings: f writes a fix, s keeps a finding with a reason. \
                 Nothing else writes."
                    .to_string(),
            ),
            keys: Legend::new()
                .key("↑↓ / j k", "move")
                .key(
                    "enter",
                    "open the row: a finding, a group, a file, a symbol",
                )
                .key("f", "the fix kndo planned, on the card kndo fix -i shows")
                .key(
                    "s",
                    "keep the finding: a kndo-ignore comment with your reason",
                )
                .key(
                    "u / b / i",
                    "what the row uses, what uses it, what a change reaches",
                )
                .key("page up / down", "scroll the detail")
                .key("/", "filter the list")
                .key("1 / 2 / 3", "triage, files, symbols")
                .key("esc", "back, clear the filter, or leave")
                .key("q", "leave"),
        };
        Overlay::new("kndo explore keys", Doc::new().with(keys))
            .legend(Legend::new().key("esc", "close"))
    }

    fn keep_overlay(&self, at: usize, plan: &KeepPlan, reason: &TypedLine) -> Overlay {
        let name = self
            .now
            .report
            .findings
            .get(at)
            .map(|f| named(&self.now.ws, f))
            .unwrap_or_default();
        let asked = Line::new().plain(format!(
            "kndo writes `{}` above line {} of {}",
            plan.comment("<reason>"),
            plan.line(),
            plan.path()
        ));
        let answer = TypedAnswer::new(asked, TypedRow::from_line("reason: ", reason))
            .placeholder("why it stays")
            .hint("enter writes it · an empty reason or esc writes nothing");
        Overlay::new(format!("keep {name}"), Doc::new().with(answer)).legend(
            Legend::new()
                .key("enter", "write it")
                .key("esc", "write nothing"),
        )
    }

    fn with_tally(&self, mut screen: Screen) -> Screen {
        let findings = &self.now.report.findings;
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

fn dir_said(dir: &str) -> String {
    match dir.is_empty() {
        true => ".".to_string(),
        false => dir.to_string(),
    }
}

impl App for ExploreApp {
    type Event = ();

    fn typing(&self) -> bool {
        match &self.asking {
            Asking::Filter | Asking::Keep { .. } => true,
            Asking::Fix(card) => card.typing(),
            Asking::Nothing | Asking::Help => false,
        }
    }

    fn update(&mut self, event: TuiEvent<Self::Event>) -> Action {
        match event {
            TuiEvent::Laid(laid) => {
                self.most = laid.main.most;
                self.sight.top = self.sight.top.min(self.most);
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::Interrupt) => Action::interrupt(),
            TuiEvent::Stroke(stroke) => self.pressed(stroke),
            _ => Action::keep(),
        }
    }

    fn view(&self, look: &Look) -> Screen {
        let cells = look.width.cells();
        let alone = cells < usize::from(inner_columns(SIDE_FROM));
        let terminal = Terminal::on(*look);
        let rail = cells / 3;
        let main_cells = match alone {
            true => cells,
            false => cells.saturating_sub(rail + cell_width(&terminal.edge().text())),
        };
        // A listing region keeps a cell of air on each side of its rows.
        let inside = |cells: usize| cells.saturating_sub(2);
        let main_look = Look {
            width: Width::exact(main_cells),
            ..*look
        };

        let main = match (&self.asking, alone) {
            (Asking::Fix(card), _) => {
                Region::new(self.detail().with(card.card(&main_look))).in_sight(self.sight)
            }
            (_, false) => Region::new(self.detail()).in_sight(self.sight),
            (_, true) => {
                let opened = match self.open || self.detail != Detail::Itself {
                    true => self.opened(look, inside(main_cells)),
                    false => Vec::new(),
                };
                let shape = Shape {
                    cells: inside(main_cells),
                    glyphs: look.glyphs,
                    alone,
                    opened,
                };
                Region::new(self.list(&shape)).listing_items()
            }
        };
        let mut trail = vec![
            "kndo".to_string(),
            self.name.clone(),
            self.view.name().to_string(),
        ];
        if !self.filter.is_empty() {
            trail.push(format!("filter `{}`", self.filter));
        }
        let mut screen = Screen::new(main)
            .trail(trail)
            .legend(self.legend(alone))
            .title(format!("kndo explore · {}", self.name));
        if !alone {
            let shape = Shape {
                cells: inside(rail),
                glyphs: look.glyphs,
                alone,
                opened: Vec::new(),
            };
            let list = Region::new(self.list(&shape))
                .listing_items()
                .measured(Measure::of(rail).from_the_left());
            screen = screen.side(Side::left(list).focused(true));
        }
        screen = self.with_tally(screen);
        if let Some(said) = &self.said {
            screen = screen.noted(said.clone());
        }
        match &self.asking {
            Asking::Help => screen = screen.overlay(self.help()),
            Asking::Filter => {
                let answer = TypedAnswer::new(
                    Line::new().plain("Keep the rows that match:"),
                    TypedRow::from_line("/ ", &self.typed),
                )
                .placeholder("a path, a name, a check or words of a message")
                .hint("enter filters · esc cancels");
                screen = screen.typed(true).overlay(
                    Overlay::new("filter", Doc::new().with(answer))
                        .legend(Legend::new().key("enter", "apply").key("esc", "cancel")),
                );
            }
            Asking::Keep { at, plan, reason } => {
                screen = screen
                    .typed(true)
                    .overlay(self.keep_overlay(*at, plan, reason));
            }
            Asking::Fix(card) if card.typing() => screen = screen.typed(true),
            Asking::Fix(_) | Asking::Nothing => {}
        }
        match look.glyphs {
            Glyphs::Ascii => screen.in_ascii(),
            Glyphs::Unicode => screen,
        }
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
    use surco_test::{TestDriver, TuiDriver};
    use surco_tui::{Exit, Room};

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

    fn driven(columns: u16, rows: u16, look: Look) -> TuiDriver<ExploreApp> {
        TestDriver::tui_with(
            ExploreApp::new(sample_explore_workspace()),
            columns,
            rows,
            RunConfig::new(look),
        )
        .expect("tui driver")
    }

    fn unicode() -> Look {
        Look {
            glyphs: Glyphs::Unicode,
            ..Look::default()
        }
    }

    fn text(driver: &TuiDriver<ExploreApp>) -> String {
        driver.screen().rows.join("\n")
    }

    #[test]
    fn explore_app_renders_navigates_filters_and_preserves_invariants() {
        let look = unicode();
        let mut driver = driven(120, 36, look);
        driver.assert_layout_invariants(&look);
        driver.assert_contains("kndo › explore-demo › triage");
        driver.assert_contains("fix now · ");
        driver.assert_contains("deadHelper");

        driver.press(Stroke::Insert('j')).expect("down");
        driver.assert_layout_invariants(&look);

        // The files list heads each directory, the symbols list each file.
        driver.press(Stroke::Insert('2')).expect("files view");
        driver.assert_contains("kndo › explore-demo › files");
        driver.assert_contains("auth.ts");
        driver.assert_contains("cycle_a.ts");
        driver.press(Stroke::Insert('3')).expect("symbols view");
        driver.assert_contains("src/auth.ts");
        driver.assert_contains("verifyToken");
        driver.assert_contains("requireAuth");

        // What the pointed symbol uses, what uses it, what a change reaches.
        driver.press(Stroke::Insert('u')).expect("uses");
        driver.assert_contains("esc back");
        driver.press(Stroke::Insert('b')).expect("used by");
        driver.press(Stroke::Insert('i')).expect("impact");
        driver.press(Stroke::Decline).expect("back to the symbol");
        driver.assert_not_contains("esc back");

        // Help opens over the page, and esc closes it without leaving.
        driver.press(Stroke::Insert('?')).expect("help");
        driver.assert_contains("kndo explore keys");
        assert!(driver.press(Stroke::Decline).expect("close help").is_none());
        driver.assert_not_contains("kndo explore keys");

        // The filter takes the cursor, narrows the list, and esc clears it.
        driver.press(Stroke::Insert('1')).expect("back to triage");
        driver.press(Stroke::Insert('/')).expect("open filter");
        assert!(driver.cursor().is_some(), "expected filter input cursor");
        driver.type_text("deadHelper\n").expect("apply filter");
        driver.assert_contains("filter `deadHelper`");
        driver.assert_contains("deadHelper");
        driver.assert_not_contains("onlyInternal");
        assert!(
            driver
                .press(Stroke::Decline)
                .expect("clear filter")
                .is_none()
        );
        driver.assert_not_contains("filter `deadHelper`");

        // Below the side width the list is the only pane.
        driver.resize(100, 24).expect("narrow resize");
        assert!(driver.laid().is_some_and(|l| l.side.is_none()));
        driver.assert_layout_invariants(&look);
        driver.assert_contains("enter open");

        driver.resize(59, 14).expect("short cols");
        assert_eq!(driver.room(), Room::Short);
        driver.assert_contains("needs at least 60x14");
        driver.resize(60, 13).expect("short rows");
        assert_eq!(driver.room(), Room::Short);
        driver.assert_contains("needs at least 60x14");

        driver.resize(120, 36).expect("restore size");
        assert_eq!(driver.room(), Room::Enough);
        assert!(driver.laid().is_some_and(|l| l.side.is_some()));

        let exit = driver.press(Stroke::Insert('q')).expect("quit");
        assert_eq!(exit, Some(Exit::Left));
    }

    #[test]
    fn explore_lists_the_piles_review_first_with_rows_under_each() {
        let look = unicode();
        let driver = driven(120, 36, look);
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
        // The detail pane says what `kndo check --full` says of the pointed one.
        assert!(
            screen.contains("no fix  kndo has no edit for this finding"),
            "{screen}"
        );
    }

    #[test]
    fn explore_alone_opens_the_pointed_finding_under_its_row_on_enter() {
        let look = unicode();
        let mut driver = driven(80, 30, look);
        driver.assert_not_contains("used by");
        driver.press(Stroke::Enter).expect("open");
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
        driver.press(Stroke::Decline).expect("close");
        driver.assert_not_contains("enter close");
    }

    #[test]
    fn explore_f_and_s_say_why_when_they_write_nothing() {
        let look = unicode();
        let mut driver = driven(120, 36, look);
        // The import cycle leads the queue, and kndo has no edit for it.
        driver.press(Stroke::Insert('f')).expect("fix");
        driver.assert_contains("no fix · kndo has no edit for this finding");
        // `src/internal.ts` is an unused file: no line takes a comment.
        driver.press(Stroke::Insert('/')).expect("filter");
        driver
            .type_text("src/internal.ts\n")
            .expect("only the file");
        driver.press(Stroke::Insert('s')).expect("keep");
        driver.assert_contains("nothing written · this finding has no line a comment can go above");
        driver.assert_not_contains("reason:");
    }

    #[test]
    fn explore_app_ascii_mode_and_ctrl_c_and_info_fidelity() {
        let ascii_look = Look {
            glyphs: Glyphs::Ascii,
            ..Look::default()
        };
        let mut driver = driven(120, 36, ascii_look);
        driver.assert_ascii();
        driver.assert_layout_invariants(&ascii_look);

        // `onlyInternal` is `internal-only`, an info finding: no warning mark.
        driver.press(Stroke::Insert('/')).expect("filter");
        driver
            .type_text("onlyInternal\n")
            .expect("type onlyInternal");
        driver.assert_contains("onlyInternal");
        driver.assert_contains("info");
        driver.assert_ascii();

        driver.press(Stroke::PageDown).expect("page down");
        driver.press(Stroke::PageUp).expect("page up");

        let exit = driver.press(Stroke::Interrupt).expect("ctrl-c");
        assert_eq!(exit, Some(Exit::Interrupted));
    }

    #[test]
    fn map_explore_result_distinguishes_clean_exit_from_interrupt_and_terminal_failure() {
        assert!(map_explore_result(Ok(Exit::Left)).is_ok());
        assert!(map_explore_result(Ok(Exit::AskedToEnd(()))).is_ok());

        let interrupted = map_explore_result(Ok(Exit::Interrupted)).unwrap_err();
        assert!(interrupted.contains("interrupted"), "{interrupted}");

        let unheld = map_explore_result(Err(TerminalFailure::Unheld(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no tty",
        ))))
        .unwrap_err();
        assert!(unheld.contains("no tty"), "{unheld}");
    }
}
