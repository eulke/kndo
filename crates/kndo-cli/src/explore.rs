//! Full-screen interactive code-graph and findings browser (`kndo explore`) on `surco-tui`.

use crate::views;
use kndo::analyze::CheckOptions;
use kndo::{
    Finding, FindingId, FixOptions, FixSafety, LineSpan, ProjectPath, Report, Severity, Subject,
    SymbolKind, Visibility, Workspace,
};
use std::collections::HashMap;
use surco_cli::{ColorWhen, TerminalEnv};
use surco_core::components::{
    Cell, Column, FindingList, FindingRow, Headline, Holds, KeyList, Labelled, Legend, Meter,
    Noted, Overlay, Region, Row, Screen, Severity as SurcoSeverity, Side, Sight, StatusMark, Table,
    TypedAnswer, TypedRow,
};
use surco_core::element::tree;
use surco_core::glyphs::InAscii;
use surco_core::prompt::{Edit, TypedLine};
use surco_core::{Block, Depth, Doc, Glyphs, Line, Look, Mark, Stroke};
use surco_tokens::{Syntax, Tone};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListTab {
    Findings,
    Files,
    Symbols,
}

impl ListTab {
    const fn index(self) -> usize {
        match self {
            Self::Findings => 0,
            Self::Files => 1,
            Self::Symbols => 2,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Findings => "findings",
            Self::Files => "files",
            Self::Symbols => "symbols",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MainTab {
    Overview,
    Uses,
    UsedBy,
    Impact,
}

impl MainTab {
    const fn label(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Uses => "uses",
            Self::UsedBy => "used-by",
            Self::Impact => "impact",
        }
    }

    const fn next(self) -> Self {
        match self {
            Self::Overview => Self::Uses,
            Self::Uses => Self::UsedBy,
            Self::UsedBy => Self::Impact,
            Self::Impact => Self::Overview,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusPane {
    Side,
    Main,
}

impl FocusPane {
    const fn label(self) -> &'static str {
        match self {
            Self::Side => "list",
            Self::Main => "detail",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortMode {
    Default,
    ByLocationOrActivity,
    ByKindOrCheck,
}

impl SortMode {
    const fn next(self) -> Self {
        match self {
            Self::Default => Self::ByLocationOrActivity,
            Self::ByLocationOrActivity => Self::ByKindOrCheck,
            Self::ByKindOrCheck => Self::Default,
        }
    }

    const fn label(self, tab: ListTab) -> &'static str {
        match (tab, self) {
            (ListTab::Findings, Self::Default) => "severity",
            (ListTab::Findings, Self::ByLocationOrActivity) => "path",
            (ListTab::Findings, Self::ByKindOrCheck) => "check",
            (ListTab::Files, Self::Default) => "path",
            (ListTab::Files, Self::ByLocationOrActivity) => "findings",
            (ListTab::Files, Self::ByKindOrCheck) => "edges",
            (ListTab::Symbols, Self::Default) => "path",
            (ListTab::Symbols, Self::ByLocationOrActivity) => "used-by",
            (ListTab::Symbols, Self::ByKindOrCheck) => "complexity",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveOverlay {
    None,
    Help,
    Filter,
}

struct FindingItem {
    finding_idx: usize,
    severity_rank: u8,
    check_str: String,
    short_target: String,
    primary_path: Option<ProjectPath>,
    target_line: usize,
    selector: Option<String>,
    search_text: String,
}

struct FileItem {
    path: ProjectPath,
    language: String,
    symbols_count: usize,
    uses_count: usize,
    used_by_count: usize,
    findings_count: usize,
    errors_count: usize,
    warnings_count: usize,
    search_text: String,
}

struct SymbolItem {
    selector: String,
    path: ProjectPath,
    display_name: String,
    kind: SymbolKind,
    visibility: Visibility,
    lines: LineSpan,
    uses_count: usize,
    used_by_count: usize,
    cyclomatic: u32,
    search_text: String,
}

enum SelectedRef<'a> {
    Finding(&'a FindingItem),
    File(&'a FileItem),
    Symbol(&'a SymbolItem),
}

/// Interactive TUI application state for `kndo explore`.
pub struct ExploreApp {
    ws: Workspace,
    workspace_label: String,
    report: Report,
    fix_safety_by_id: HashMap<FindingId, FixSafety>,
    findings: Vec<FindingItem>,
    files: Vec<FileItem>,
    symbols: Vec<SymbolItem>,
    list_tab: ListTab,
    main_tab: MainTab,
    focus: FocusPane,
    sort_mode: SortMode,
    cursors: [usize; 3],
    main_sight: Sight,
    max_scroll: usize,
    filter_query: String,
    filter_input: TypedLine,
    overlay: ActiveOverlay,
}

impl ExploreApp {
    /// Build an [`ExploreApp`] from an analyzed [`Workspace`].
    pub fn new(ws: Workspace) -> Self {
        let workspace_label = views::workspace_name(&ws);
        let report = ws.check(CheckOptions::default());
        let fix_opts = FixOptions {
            include_unsafe: true,
            ..FixOptions::default()
        };
        let planned_fixes = ws
            .plan_fixes_for_report(&report, &fix_opts)
            .unwrap_or_default();
        let mut fix_safety_by_id: HashMap<FindingId, FixSafety> = HashMap::new();
        for fix in planned_fixes {
            fix_safety_by_id.insert(fix.finding_id, fix.safety);
        }

        let mut findings_per_file: HashMap<ProjectPath, (usize, usize, usize)> = HashMap::new();
        let findings: Vec<FindingItem> = report
            .findings
            .iter()
            .enumerate()
            .map(|(finding_idx, f)| {
                let primary_path = match &f.subject {
                    Subject::Cycle { files } => files.first().cloned(),
                    other => other.path().cloned(),
                };
                if let Some(ref p) = primary_path {
                    let entry = findings_per_file.entry(p.clone()).or_default();
                    entry.0 += 1;
                    match f.severity {
                        Severity::Error => entry.1 += 1,
                        Severity::Warning => entry.2 += 1,
                        Severity::Info => {}
                    }
                }
                let check_str = views::finding_label(f);
                let short_target = views::format_subject_short(&f.subject, f.lines);
                let selector = selector_for_subject(&f.subject);
                let target_line = f.lines.map_or(1, |l| l.start as usize);
                let search_text = format!(
                    "{check_str} {short_target} {} {}",
                    f.message,
                    f.confidence.as_str()
                )
                .to_ascii_lowercase();
                FindingItem {
                    finding_idx,
                    severity_rank: kndo::severity_rank(f.severity),
                    check_str,
                    short_target,
                    primary_path,
                    target_line,
                    selector,
                    search_text,
                }
            })
            .collect();

        let graph = ws.graph();
        let files: Vec<FileItem> = graph
            .files
            .iter()
            .map(|gf| {
                let (findings_count, errors_count, warnings_count) = findings_per_file
                    .get(&gf.path)
                    .copied()
                    .unwrap_or((0, 0, 0));
                let uses_count = graph.file_imports[gf.id.index()].len();
                let used_by_count = graph.file_imported_by[gf.id.index()].len();
                let language = gf.ir.language.to_string();
                let search_text = format!("{} {language}", gf.path).to_ascii_lowercase();
                FileItem {
                    path: gf.path.clone(),
                    language,
                    symbols_count: gf.ir.symbols.len(),
                    uses_count,
                    used_by_count,
                    findings_count,
                    errors_count,
                    warnings_count,
                    search_text,
                }
            })
            .collect();

        let symbols: Vec<SymbolItem> = graph
            .all_symbols()
            .map(|(sid, sym)| {
                let selector = graph.format_symbol(sid);
                let path = graph.file(sid.file).path.clone();
                let lines = graph.symbol_line_span(sid);
                let uses_count = graph.outgoing_for(sid).len();
                let used_by_count = graph.incoming_for(sid).len();
                let search_text = format!(
                    "{selector} {} {}",
                    sym.kind.as_str(),
                    sym.visibility.as_str()
                )
                .to_ascii_lowercase();
                SymbolItem {
                    selector,
                    path,
                    display_name: sym.name.to_string(),
                    kind: sym.kind,
                    visibility: sym.visibility,
                    lines,
                    uses_count,
                    used_by_count,
                    cyclomatic: u32::from(sym.cyclomatic),
                    search_text,
                }
            })
            .collect();

        let list_tab = if findings.is_empty() {
            ListTab::Files
        } else {
            ListTab::Findings
        };

        Self {
            ws,
            workspace_label,
            report,
            fix_safety_by_id,
            findings,
            files,
            symbols,
            list_tab,
            main_tab: MainTab::Overview,
            focus: FocusPane::Side,
            sort_mode: SortMode::Default,
            cursors: [0; 3],
            main_sight: Sight::default(),
            max_scroll: 0,
            filter_query: String::new(),
            filter_input: TypedLine::holding(""),
            overlay: ActiveOverlay::None,
        }
    }

    fn current_cursor(&self) -> usize {
        self.cursors[self.list_tab.index()]
    }

    fn set_current_cursor(&mut self, value: usize) {
        self.cursors[self.list_tab.index()] = value;
    }

    fn ordered_indices(&self, tab: ListTab) -> Vec<usize> {
        let needle = self.filter_query.trim().to_ascii_lowercase();
        let matches = |haystack: &str| needle.is_empty() || haystack.contains(&needle);

        match tab {
            ListTab::Findings => {
                let mut idx: Vec<usize> = (0..self.findings.len())
                    .filter(|&i| matches(&self.findings[i].search_text))
                    .collect();
                idx.sort_by(|&a, &b| {
                    let fa = &self.findings[a];
                    let fb = &self.findings[b];
                    match self.sort_mode {
                        SortMode::Default => fb
                            .severity_rank
                            .cmp(&fa.severity_rank)
                            .then_with(|| fa.short_target.cmp(&fb.short_target)),
                        SortMode::ByLocationOrActivity => fa
                            .primary_path
                            .as_ref()
                            .map_or("", ProjectPath::as_str)
                            .cmp(fb.primary_path.as_ref().map_or("", ProjectPath::as_str))
                            .then_with(|| fa.target_line.cmp(&fb.target_line))
                            .then_with(|| fa.check_str.cmp(&fb.check_str)),
                        SortMode::ByKindOrCheck => fa
                            .check_str
                            .cmp(&fb.check_str)
                            .then_with(|| fb.severity_rank.cmp(&fa.severity_rank))
                            .then_with(|| fa.short_target.cmp(&fb.short_target)),
                    }
                });
                idx
            }
            ListTab::Files => {
                let mut idx: Vec<usize> = (0..self.files.len())
                    .filter(|&i| matches(&self.files[i].search_text))
                    .collect();
                idx.sort_by(|&a, &b| {
                    let fa = &self.files[a];
                    let fb = &self.files[b];
                    match self.sort_mode {
                        SortMode::Default => fa.path.as_str().cmp(fb.path.as_str()),
                        SortMode::ByLocationOrActivity => fb
                            .findings_count
                            .cmp(&fa.findings_count)
                            .then_with(|| fa.path.as_str().cmp(fb.path.as_str())),
                        SortMode::ByKindOrCheck => (fb.used_by_count + fb.uses_count)
                            .cmp(&(fa.used_by_count + fa.uses_count))
                            .then_with(|| fa.path.as_str().cmp(fb.path.as_str())),
                    }
                });
                idx
            }
            ListTab::Symbols => {
                let mut idx: Vec<usize> = (0..self.symbols.len())
                    .filter(|&i| matches(&self.symbols[i].search_text))
                    .collect();
                idx.sort_by(|&a, &b| {
                    let sa = &self.symbols[a];
                    let sb = &self.symbols[b];
                    match self.sort_mode {
                        SortMode::Default => sa
                            .path
                            .as_str()
                            .cmp(sb.path.as_str())
                            .then_with(|| sa.lines.start.cmp(&sb.lines.start)),
                        SortMode::ByLocationOrActivity => sb
                            .used_by_count
                            .cmp(&sa.used_by_count)
                            .then_with(|| sa.selector.cmp(&sb.selector)),
                        SortMode::ByKindOrCheck => sb
                            .cyclomatic
                            .cmp(&sa.cyclomatic)
                            .then_with(|| sa.selector.cmp(&sb.selector)),
                    }
                });
                idx
            }
        }
    }

    fn total_in_active_tab(&self) -> usize {
        match self.list_tab {
            ListTab::Findings => self.findings.len(),
            ListTab::Files => self.files.len(),
            ListTab::Symbols => self.symbols.len(),
        }
    }

    fn clamp_active_cursor(&mut self, len: usize) {
        let cur = self.current_cursor();
        let clamped = if len == 0 { 0 } else { cur.min(len - 1) };
        self.set_current_cursor(clamped);
    }

    fn selected_from_indices<'a>(&'a self, indices: &[usize]) -> Option<(SelectedRef<'a>, usize)> {
        if indices.is_empty() {
            return None;
        }
        let cursor = self.current_cursor().min(indices.len() - 1);
        let raw_idx = indices[cursor];
        let item = match self.list_tab {
            ListTab::Findings => SelectedRef::Finding(&self.findings[raw_idx]),
            ListTab::Files => SelectedRef::File(&self.files[raw_idx]),
            ListTab::Symbols => SelectedRef::Symbol(&self.symbols[raw_idx]),
        };
        Some((item, cursor))
    }

    fn build_side_and_summary(&self, look: &Look, indices: &[usize]) -> (Side, Vec<Block>) {
        let total = self.total_in_active_tab();
        let shown = indices.len();
        let clamped_cursor = if shown == 0 {
            0
        } else {
            self.current_cursor().min(shown - 1)
        };

        let mut side_doc = Doc::new();
        if !self.filter_query.is_empty() {
            side_doc = side_doc.with(Block::Note(surco_core::components::Note(format!(
                "filter: {} ({shown}/{total})",
                self.filter_query
            ))));
        }

        if indices.is_empty() {
            let empty_msg = if self.filter_query.is_empty() {
                format!("no {} in workspace", self.list_tab.label())
            } else {
                format!(
                    "no {} matching `{}`",
                    self.list_tab.label(),
                    self.filter_query
                )
            };
            side_doc = side_doc.with(Block::Lines(vec![Line::new().push(Tone::Muted, empty_msg)]));
        } else {
            match self.list_tab {
                ListTab::Findings => {
                    let rows: Vec<FindingRow> = indices
                        .iter()
                        .map(|&raw_idx| {
                            let item = &self.findings[raw_idx];
                            let f = &self.report.findings[item.finding_idx];
                            let mark = mark_for_severity(f.severity);
                            let mut row = FindingRow::new(
                                mark,
                                item.check_str.as_str(),
                                item.short_target.clone(),
                            );
                            match self.fix_safety_by_id.get(&f.id).copied() {
                                Some(FixSafety::Safe) => row = row.badged(Mark::Done, "safe"),
                                Some(FixSafety::Unsafe) => row = row.noted("unsafe"),
                                None => {}
                            }
                            row
                        })
                        .collect();
                    side_doc = side_doc.with(FindingList::new(rows).pointing_at(clamped_cursor));
                }
                ListTab::Files => {
                    let rows: Vec<Line> = indices
                        .iter()
                        .enumerate()
                        .map(|(pos, &raw_idx)| {
                            let file = &self.files[raw_idx];
                            let mut line = Line::pointed(pos == clamped_cursor, look.glyphs).push(
                                if pos == clamped_cursor {
                                    Tone::Strong
                                } else {
                                    Tone::Plain
                                },
                                file.path.as_str(),
                            );
                            if file.findings_count > 0 {
                                let tone = if file.errors_count > 0 {
                                    Tone::Failed
                                } else if file.warnings_count > 0 {
                                    Tone::Caution
                                } else {
                                    Tone::Muted
                                };
                                line = line
                                    .push(Tone::Muted, " · ")
                                    .push(tone, views::counted(file.findings_count, "finding"));
                            }
                            line
                        })
                        .collect();
                    side_doc = side_doc.with(Block::Rows(rows));
                }
                ListTab::Symbols => {
                    let rows: Vec<Line> = indices
                        .iter()
                        .enumerate()
                        .map(|(pos, &raw_idx)| {
                            let sym = &self.symbols[raw_idx];
                            Line::pointed(pos == clamped_cursor, look.glyphs)
                                .push(Tone::Code(Syntax::Function), sym.display_name.as_str())
                                .push(Tone::Muted, format!("  {}:{}", sym.path, sym.lines.start))
                        })
                        .collect();
                    side_doc = side_doc.with(Block::Rows(rows));
                }
            }
        }

        let edge_label = if self.filter_query.is_empty() {
            format!("{total}")
        } else {
            format!("{shown}/{total}")
        };
        let side_region = Region::new(side_doc)
            .titled([self.list_tab.label(), self.sort_mode.label(self.list_tab)])
            .edge(edge_label)
            .listing_items();

        let selected_label = match self.selected_from_indices(indices) {
            Some((SelectedRef::Finding(f), _)) => format!("{} · {}", f.check_str, f.short_target),
            Some((SelectedRef::File(f), _)) => f.path.to_string(),
            Some((SelectedRef::Symbol(s), _)) => s.selector.clone(),
            None => "none".to_string(),
        };
        let pos_label = if shown == 0 {
            "0/0".to_string()
        } else {
            format!("{}/{}", clamped_cursor + 1, shown)
        };
        let mut collapse_line = Line::new()
            .push(Tone::Strong, self.list_tab.label())
            .push(Tone::Muted, format!(" [{pos_label}] "))
            .push(Tone::Plain, selected_label);
        if !self.filter_query.is_empty() {
            collapse_line = collapse_line
                .push(Tone::Muted, " · ")
                .push(Tone::NeedsYou, format!("filter: {}", self.filter_query));
        }
        let instead = vec![Block::Lines(vec![collapse_line])];

        let side = Side::left(side_region)
            .focused(self.focus == FocusPane::Side)
            .instead(instead.clone());

        (side, instead)
    }

    fn build_main_region(&self, indices: &[usize]) -> Region {
        let Some((selected, _)) = self.selected_from_indices(indices) else {
            let doc = Doc::new().with(Noted::new(
                Mark::Caution,
                "no item selected (press / to adjust filter or 1-3 to switch list)",
            ));
            return Region::new(doc)
                .titled([self.list_tab.label(), self.main_tab.label()])
                .edge(self.focus.label())
                .in_sight(self.main_sight);
        };

        let mut source_cache: HashMap<ProjectPath, String> = HashMap::new();
        let (title_item, selector, doc) = match selected {
            SelectedRef::Finding(item) => {
                let f = &self.report.findings[item.finding_idx];
                let doc = match self.main_tab {
                    MainTab::Overview => self.build_finding_overview(item, f, &mut source_cache),
                    MainTab::Uses => self.build_uses_doc(item.selector.as_deref(), Some(f)),
                    MainTab::UsedBy => self.build_used_by_doc(item.selector.as_deref()),
                    MainTab::Impact => self.build_impact_doc(item.selector.as_deref()),
                };
                (item.short_target.clone(), item.selector.as_deref(), doc)
            }
            SelectedRef::File(file) => {
                let sel = file.path.as_str();
                let doc = match self.main_tab {
                    MainTab::Overview => self.build_file_overview(file, &mut source_cache),
                    MainTab::Uses => self.build_uses_doc(Some(sel), None),
                    MainTab::UsedBy => self.build_used_by_doc(Some(sel)),
                    MainTab::Impact => self.build_impact_doc(Some(sel)),
                };
                (file.path.to_string(), Some(sel), doc)
            }
            SelectedRef::Symbol(sym) => {
                let sel = sym.selector.as_str();
                let doc = match self.main_tab {
                    MainTab::Overview => self.build_symbol_overview(sym, &mut source_cache),
                    MainTab::Uses => self.build_uses_doc(Some(sel), None),
                    MainTab::UsedBy => self.build_used_by_doc(Some(sel)),
                    MainTab::Impact => self.build_impact_doc(Some(sel)),
                };
                (sym.selector.clone(), Some(sel), doc)
            }
        };

        let edge = match selector.and_then(|s| self.ws.describe(s)) {
            Some(desc) => format!(
                "{} | uses {} · used-by {}",
                self.focus.label(),
                desc.uses_count,
                desc.used_by_count
            ),
            None => self.focus.label().to_string(),
        };

        Region::new(doc)
            .titled([title_item.as_str(), self.main_tab.label()])
            .edge(edge)
            .in_sight(self.main_sight)
    }

    fn build_finding_overview(
        &self,
        item: &FindingItem,
        f: &Finding,
        source_cache: &mut HashMap<ProjectPath, String>,
    ) -> Doc {
        let mut doc = Doc::new();
        let fix_safety = self.fix_safety_by_id.get(&f.id).copied();

        match f.severity {
            Severity::Error => {
                doc = doc.with(views::check::build_problem(
                    &self.ws,
                    f,
                    SurcoSeverity::Error,
                    fix_safety,
                    source_cache,
                ));
            }
            Severity::Warning => {
                doc = doc.with(views::check::build_problem(
                    &self.ws,
                    f,
                    SurcoSeverity::Warning,
                    fix_safety,
                    source_cache,
                ));
            }
            Severity::Info => {
                let headline = Headline::new(Mark::Absent, item.check_str.as_str(), "info")
                    .fact(f.confidence.as_str())
                    .edge(item.short_target.as_str());
                let mut info = Labelled::new()
                    .row(
                        Line::new().push(Tone::Muted, "message"),
                        Some(f.message.as_str()),
                    )
                    .row(
                        Line::new().push(Tone::Muted, "target"),
                        Some(item.short_target.as_str()),
                    );
                if let Some(safety) = fix_safety {
                    info = info.row(
                        Line::new().push(Tone::Muted, "autofix"),
                        Some(safety.as_str()),
                    );
                }
                doc = doc.with(headline).with(info);
            }
        }

        if let Some(ref path) = item.primary_path
            && let Some(text) = views::check::load_source_cached(&self.ws, path, source_cache)
        {
            let (snippet, start_line, total_lines) = window_source(text, item.target_line, 8, 24);
            if !snippet.is_empty() {
                let mut code = surco_core::components::Code::whole(
                    path.as_str(),
                    Some(format!("context around line {}", item.target_line)),
                    &snippet,
                )
                .start_line(start_line)
                .uncompared();
                if total_lines > start_line + snippet.lines().count() - 1 {
                    code = code.cut(24, format!("{total_lines} lines in {path}"));
                }
                doc = doc
                    .with(Block::Heading("source context".to_string()))
                    .with(code);
            }
        }

        if let Some(sel) = item.selector.as_deref()
            && let Some(desc) = self.ws.describe(sel)
        {
            let meta = Labelled::new()
                .row(
                    Line::new().push(Tone::Muted, "kind"),
                    Some(desc.kind.as_str()),
                )
                .row(
                    Line::new().push(Tone::Muted, "visibility"),
                    Some(desc.visibility.map_or("unknown", Visibility::as_str)),
                )
                .row(
                    Line::new().push(Tone::Muted, "uses"),
                    Some(desc.uses_count.to_string()),
                )
                .row(
                    Line::new().push(Tone::Muted, "used-by"),
                    Some(desc.used_by_count.to_string()),
                );
            doc = doc
                .with(Block::Heading("node summary".to_string()))
                .with(meta);
        }

        doc
    }

    fn build_file_overview(
        &self,
        file: &FileItem,
        source_cache: &mut HashMap<ProjectPath, String>,
    ) -> Doc {
        let mark = if file.errors_count > 0 {
            Mark::Failed
        } else if file.warnings_count > 0 {
            Mark::Caution
        } else {
            Mark::Done
        };
        let headline = Headline::new(mark, file.path.as_str(), &file.language)
            .fact(views::counted(file.symbols_count, "symbol"))
            .fact(format!("uses {}", file.uses_count))
            .fact(format!("used-by {}", file.used_by_count));

        let meta = Labelled::new()
            .row(
                Line::new().push(Tone::Muted, "language"),
                Some(file.language.as_str()),
            )
            .row(
                Line::new().push(Tone::Muted, "findings"),
                Some(file.findings_count.to_string()),
            )
            .row(
                Line::new().push(Tone::Muted, "imports"),
                Some(file.uses_count.to_string()),
            )
            .row(
                Line::new().push(Tone::Muted, "imported-by"),
                Some(file.used_by_count.to_string()),
            );

        let mut doc = Doc::new().with(headline).with(meta);

        if let Some(text) = views::check::load_source_cached(&self.ws, &file.path, source_cache) {
            let (snippet, start_line, total_lines) = window_source(text, 1, 0, 50);
            if !snippet.is_empty() {
                let mut code = surco_core::components::Code::whole(
                    file.path.as_str(),
                    Some(format!("{total_lines} lines")),
                    &snippet,
                )
                .start_line(start_line)
                .uncompared();
                if total_lines > 50 {
                    code = code.cut(50, format!("{total_lines} total lines"));
                }
                doc = doc
                    .with(Block::Heading("source preview".to_string()))
                    .with(code);
            }
        }

        let file_findings: Vec<FindingRow> = self
            .report
            .findings
            .iter()
            .filter(|f| f.subject.path() == Some(&file.path))
            .map(|f| {
                FindingRow::new(
                    mark_for_severity(f.severity),
                    views::finding_label(f),
                    f.message.clone(),
                )
            })
            .collect();
        if !file_findings.is_empty() {
            doc = doc
                .with(Block::Heading(format!(
                    "file findings ({})",
                    file_findings.len()
                )))
                .with(FindingList::new(file_findings));
        }

        doc
    }

    fn build_symbol_overview(
        &self,
        sym: &SymbolItem,
        source_cache: &mut HashMap<ProjectPath, String>,
    ) -> Doc {
        let headline = Headline::new(Mark::Running, sym.display_name.as_str(), sym.kind.as_str())
            .fact(sym.visibility.as_str())
            .fact(format!("lines {}..{}", sym.lines.start, sym.lines.end))
            .edge(format!("cyclomatic {}", sym.cyclomatic));

        let meta = Labelled::new()
            .row(
                Line::new().push(Tone::Muted, "selector"),
                Some(sym.selector.as_str()),
            )
            .row(
                Line::new().push(Tone::Muted, "uses"),
                Some(sym.uses_count.to_string()),
            )
            .row(
                Line::new().push(Tone::Muted, "used-by"),
                Some(sym.used_by_count.to_string()),
            )
            .row(
                Line::new().push(Tone::Muted, "complexity"),
                Some(sym.cyclomatic.to_string()),
            );

        let mut doc = Doc::new().with(headline).with(meta);

        if let Some(text) = views::check::load_source_cached(&self.ws, &sym.path, source_cache) {
            let line_count =
                (sym.lines.end.saturating_sub(sym.lines.start) as usize + 1).clamp(1, 36);
            let (snippet, start_line, total_lines) =
                window_source(text, sym.lines.start as usize, 1, line_count + 2);
            if !snippet.is_empty() {
                let mut code = surco_core::components::Code::whole(
                    sym.path.as_str(),
                    Some(format!("definition at L{}", sym.lines.start)),
                    &snippet,
                )
                .start_line(start_line)
                .uncompared();
                if total_lines > start_line + snippet.lines().count() - 1 {
                    code = code.cut(38, format!("{total_lines} lines in {}", sym.path));
                }
                doc = doc
                    .with(Block::Heading("definition".to_string()))
                    .with(code);
            }
        }

        doc
    }

    fn build_uses_doc(&self, selector: Option<&str>, finding: Option<&Finding>) -> Doc {
        let Some(sel) = selector else {
            if let Some(f) = finding {
                return Doc::new().with(Noted::new(
                    Mark::Absent,
                    format!("`{}` has no code-graph node selector", f.check.as_str()),
                ));
            }
            return Doc::new().with(Noted::new(Mark::Absent, "no selector for node"));
        };
        let Some(edges) = self.ws.uses(sel) else {
            return Doc::new().with(Noted::new(Mark::Caution, format!("not found: {sel}")));
        };
        let headline = Headline::running("uses")
            .fact(sel)
            .fact(views::counted(edges.len(), "edge"));
        if edges.is_empty() {
            return Doc::new()
                .with(headline)
                .with(Noted::new(Mark::Done, "no outgoing dependencies"));
        }
        let mut table = Table::new(vec![
            Column::new("target", Holds::Rest),
            Column::new("line", Holds::Id),
        ]);
        for e in edges {
            table = table.row(Row::new(vec![
                Cell::toned(Tone::Strong, e.to),
                Cell::toned(Tone::Muted, format!("L{}", e.line)),
            ]));
        }
        Doc::new().with(headline).with(table)
    }

    fn build_used_by_doc(&self, selector: Option<&str>) -> Doc {
        let Some(sel) = selector else {
            return Doc::new().with(Noted::new(Mark::Absent, "no selector for node"));
        };
        let Some(edges) = self.ws.used_by(sel) else {
            return Doc::new().with(Noted::new(Mark::Caution, format!("not found: {sel}")));
        };
        let headline = Headline::running("used-by")
            .fact(sel)
            .fact(views::counted(edges.len(), "caller"));
        if edges.is_empty() {
            return Doc::new()
                .with(headline)
                .with(Noted::new(Mark::Done, "no incoming references"));
        }
        let mut table = Table::new(vec![
            Column::new("caller", Holds::Rest),
            Column::new("line", Holds::Id),
        ]);
        for e in edges {
            table = table.row(Row::new(vec![
                Cell::toned(Tone::Strong, e.from),
                Cell::toned(Tone::Muted, format!("L{}", e.line)),
            ]));
        }
        Doc::new().with(headline).with(table)
    }

    fn build_impact_doc(&self, selector: Option<&str>) -> Doc {
        let Some(sel) = selector else {
            return Doc::new().with(Noted::new(Mark::Absent, "no selector for node"));
        };
        let Some(res) = self.ws.impact(sel) else {
            return Doc::new().with(Noted::new(Mark::Caution, format!("not found: {sel}")));
        };
        let headline = Headline::running("impact")
            .fact(res.root.as_str())
            .fact_toned(
                if res.affected_files.is_empty() {
                    Tone::Done
                } else {
                    Tone::Caution
                },
                views::counted(res.affected_files.len(), "file"),
            )
            .fact(views::counted(res.affected_symbols.len(), "symbol"));

        let root_node = views::graph::build_impact_tree(&self.ws, sel, &res.root, Depth::Full);
        let mut doc = Doc::new()
            .with(headline)
            .with(Block::Element(tree(vec![root_node])));

        if res.affected_files.is_empty() && res.affected_symbols.is_empty() {
            doc = doc.with(Noted::new(Mark::Done, "no transitive dependents"));
        }
        doc
    }
}

impl App for ExploreApp {
    type Event = ();

    fn typing(&self) -> bool {
        self.overlay == ActiveOverlay::Filter
    }

    fn update(&mut self, event: TuiEvent<Self::Event>) -> Action {
        match event {
            TuiEvent::Laid(laid) => {
                self.max_scroll = laid.main.most;
                self.main_sight.top = self.main_sight.top.min(self.max_scroll);
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::Interrupt) => Action::interrupt(),
            TuiEvent::Stroke(stroke) if self.overlay == ActiveOverlay::Filter => {
                match self.filter_input.apply(stroke) {
                    Edit::Editing => Action::keep(),
                    Edit::Answered(typed) => {
                        self.filter_query = typed.value;
                        self.overlay = ActiveOverlay::None;
                        self.set_current_cursor(0);
                        self.main_sight.top = 0;
                        Action::keep()
                    }
                    Edit::Declined => {
                        self.filter_input = TypedLine::holding(&self.filter_query);
                        self.overlay = ActiveOverlay::None;
                        Action::keep()
                    }
                    Edit::Interrupted => Action::interrupt(),
                }
            }
            TuiEvent::Stroke(Stroke::Decline) => {
                if self.overlay == ActiveOverlay::Help {
                    self.overlay = ActiveOverlay::None;
                    Action::keep()
                } else if !self.filter_query.is_empty() {
                    self.filter_query.clear();
                    self.filter_input = TypedLine::holding("");
                    self.set_current_cursor(0);
                    self.main_sight.top = 0;
                    Action::keep()
                } else {
                    Action::leave()
                }
            }
            TuiEvent::Stroke(Stroke::Insert('q')) => Action::leave(),
            TuiEvent::Stroke(Stroke::Insert('?')) => {
                self.overlay = if self.overlay == ActiveOverlay::Help {
                    ActiveOverlay::None
                } else {
                    ActiveOverlay::Help
                };
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::Insert('/')) => {
                self.filter_input = TypedLine::holding(&self.filter_query);
                self.overlay = ActiveOverlay::Filter;
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::Tab | Stroke::BackTab) => {
                self.focus = match self.focus {
                    FocusPane::Side => FocusPane::Main,
                    FocusPane::Main => FocusPane::Side,
                };
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::Insert('1')) => {
                self.list_tab = ListTab::Findings;
                self.main_sight.top = 0;
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::Insert('2')) => {
                self.list_tab = ListTab::Files;
                self.main_sight.top = 0;
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::Insert('3')) => {
                self.list_tab = ListTab::Symbols;
                self.main_sight.top = 0;
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::Insert('o')) => {
                self.sort_mode = self.sort_mode.next();
                self.set_current_cursor(0);
                self.main_sight.top = 0;
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::Insert('v')) => {
                self.main_tab = self.main_tab.next();
                self.main_sight.top = 0;
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::Insert('u')) => {
                self.main_tab = MainTab::Uses;
                self.main_sight.top = 0;
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::Insert('b')) => {
                self.main_tab = MainTab::UsedBy;
                self.main_sight.top = 0;
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::Insert('i')) => {
                self.main_tab = MainTab::Impact;
                self.main_sight.top = 0;
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::Enter) => {
                self.main_tab = MainTab::Overview;
                self.main_sight.top = 0;
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::Up | Stroke::Insert('k')) => {
                if self.focus == FocusPane::Side {
                    let len = self.ordered_indices(self.list_tab).len();
                    self.clamp_active_cursor(len);
                    let cur = self.current_cursor();
                    if cur > 0 {
                        self.set_current_cursor(cur - 1);
                        self.main_sight.top = 0;
                    }
                } else {
                    self.main_sight.top = self.main_sight.top.saturating_sub(1);
                }
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::Down | Stroke::Insert('j')) => {
                if self.focus == FocusPane::Side {
                    let len = self.ordered_indices(self.list_tab).len();
                    self.clamp_active_cursor(len);
                    if len > 0 {
                        let cur = self.current_cursor();
                        if cur + 1 < len {
                            self.set_current_cursor(cur + 1);
                            self.main_sight.top = 0;
                        }
                    }
                } else {
                    self.main_sight.top =
                        self.main_sight.top.saturating_add(1).min(self.max_scroll);
                }
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::PageUp) => {
                self.main_sight.top = self.main_sight.top.saturating_sub(8);
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::PageDown) => {
                self.main_sight.top = self.main_sight.top.saturating_add(8).min(self.max_scroll);
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::Home) => {
                if self.focus == FocusPane::Side {
                    self.set_current_cursor(0);
                }
                self.main_sight.top = 0;
                Action::keep()
            }
            TuiEvent::Stroke(Stroke::End) => {
                if self.focus == FocusPane::Side {
                    let len = self.ordered_indices(self.list_tab).len();
                    if len > 0 {
                        self.set_current_cursor(len - 1);
                        self.main_sight.top = 0;
                    }
                } else {
                    self.main_sight.top = self.max_scroll;
                }
                Action::keep()
            }
            _ => Action::keep(),
        }
    }

    fn view(&self, look: &Look) -> Screen {
        let indices = self.ordered_indices(self.list_tab);
        let (side, _instead) = self.build_side_and_summary(look, &indices);
        let main_region = self.build_main_region(&indices);

        let errors = self
            .report
            .findings
            .iter()
            .filter(|f| f.severity == Severity::Error)
            .count();
        let warnings = self
            .report
            .findings
            .iter()
            .filter(|f| f.severity == Severity::Warning)
            .count();
        let infos = self
            .report
            .findings
            .iter()
            .filter(|f| f.severity == Severity::Info)
            .count();

        let r = &self.report.health.resolution;
        let pct = r.decided_ratio() * 100.0;

        let mut screen = Screen::new(main_region)
            .trail([
                "kndo",
                "explore",
                &self.workspace_label,
                self.list_tab.label(),
            ])
            .side(side)
            .meter(Meter::new(format!(
                "{pct:.1}% resolved · {} files · {} symbols",
                self.files.len(),
                self.symbols.len()
            )))
            .legend(
                Legend::new()
                    .arrows("move")
                    .key("tab", "pane")
                    .key("1-3", "list")
                    .key("v", "view")
                    .key("o", "sort")
                    .key("/", "filter")
                    .key("?", "help")
                    .key("q", "quit"),
            )
            .title(format!(
                "kndo explore · {} · {}",
                self.workspace_label,
                self.list_tab.label()
            ));

        if errors + warnings + infos == 0 {
            screen = screen.tally(
                StatusMark::new(Mark::Done, "finding").with_plural("findings"),
                0,
            );
        } else {
            if errors > 0 {
                screen = screen.tally(
                    StatusMark::new(Mark::Failed, "error").with_plural("errors"),
                    errors,
                );
            }
            if warnings > 0 {
                screen = screen.tally(
                    StatusMark::new(Mark::Caution, "warning").with_plural("warnings"),
                    warnings,
                );
            }
            if infos > 0 {
                screen = screen.tally(
                    StatusMark::new(Mark::Absent, "info").with_plural("info"),
                    infos,
                );
            }
        }

        match self.overlay {
            ActiveOverlay::None => {}
            ActiveOverlay::Help => {
                let keys = KeyList {
                    said: Some(
                        "Navigate code-graph findings, files, and symbols without leaving the terminal."
                            .to_string(),
                    ),
                    keys: Legend::new()
                        .key("j / k / Up / Down", "move selection or scroll focused pane")
                        .key("Tab", "switch focus between list and detail pane")
                        .key("1 / 2 / 3", "switch list: Findings / Files / Symbols")
                        .key("o", "cycle sort order for active list")
                        .key("v / Enter", "cycle detail view / return to Overview")
                        .key("u / b / i", "jump to Uses / Used-By / Impact")
                        .key("PageUp / PageDown", "scroll detail pane by 8 lines")
                        .key("/", "filter items by path, symbol, check, or message")
                        .key("Esc", "close overlay, clear active filter, or quit")
                        .key("q", "quit immediately")
                        .key("Ctrl-C", "interrupt and exit (code 2)"),
                };
                screen = screen.overlay(
                    Overlay::new("kndo explore keybindings", Doc::new().with(keys))
                        .legend(Legend::new().key("esc", "close")),
                );
            }
            ActiveOverlay::Filter => {
                let answer = TypedAnswer::new(
                    Line::new().plain("Match path, symbol, check, or message:"),
                    TypedRow::from_line("/ ", &self.filter_input),
                )
                .placeholder("e.g. unused, cycle, verifyToken")
                .hint("Enter applies filter · Esc cancels");
                screen = screen.typed(true).overlay(
                    Overlay::new("filter items", Doc::new().with(answer))
                        .legend(Legend::new().key("enter", "apply").key("esc", "cancel")),
                );
            }
        }

        if look.glyphs == Glyphs::Ascii {
            screen.in_ascii()
        } else {
            screen
        }
    }

    fn room_needed(&self, least: (usize, usize), has: (usize, usize)) -> Doc {
        Doc::new().with(surco_core::components::Prose::new(format!(
            "kndo explore needs at least {}x{} cells (currently {}x{}): resize terminal or press q to exit.",
            least.0, least.1, has.0, has.1
        )))
    }
}

fn mark_for_severity(sev: Severity) -> Mark {
    match sev {
        Severity::Error => Mark::Failed,
        Severity::Warning => Mark::Caution,
        Severity::Info => Mark::Absent,
    }
}

fn selector_for_subject(subject: &Subject) -> Option<String> {
    match subject {
        Subject::File { path } | Subject::Import { path, .. } => Some(path.to_string()),
        Subject::Symbol {
            path, owner, name, ..
        } => Some(match owner {
            Some(o) => format!("{path}#{o}.{name}"),
            None => format!("{path}#{name}"),
        }),
        Subject::Cycle { files } => files.first().map(ProjectPath::to_string),
        Subject::Dependency { .. } | Subject::Unit { .. } | Subject::Dir { .. } | Subject::Repo => {
            None
        }
    }
}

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
    let end_idx = (start_idx + max_lines).min(total);
    let slice = lines[start_idx..end_idx].join("\n");
    (slice, start_idx + 1, total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kndo::Kndo;
    use surco_test::TestDriver;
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

    #[test]
    fn explore_app_renders_navigates_filters_and_preserves_invariants() {
        let ws = sample_explore_workspace();
        let look = Look::default();
        let mut driver = TestDriver::tui_with(ExploreApp::new(ws), 120, 36, RunConfig::new(look))
            .expect("tui driver");
        driver.assert_layout_invariants(&look);
        driver.assert_contains("kndo");
        driver.assert_contains("explore");
        driver.assert_contains("findings");

        // Navigate findings list (`j`/`k`), switch tabs (`2` Files, `3` Symbols, `1` Findings), cycle sort (`o`)
        driver.press(Stroke::Insert('j')).expect("down");
        driver.assert_layout_invariants(&look);

        driver.press(Stroke::Insert('2')).expect("files tab");
        driver.assert_contains("files");
        driver.assert_contains("src/auth.ts");

        driver.press(Stroke::Insert('3')).expect("symbols tab");
        driver.assert_contains("symbols");
        driver.assert_contains("verifyToken");

        // Jump to Uses (`u`), UsedBy (`b`), Impact (`i`), and cycle (`v`)
        driver.press(Stroke::Insert('u')).expect("uses view");
        driver.assert_contains("uses");
        driver.press(Stroke::Insert('b')).expect("used-by view");
        driver.assert_contains("used-by");
        driver.press(Stroke::Insert('i')).expect("impact view");
        driver.assert_contains("impact");
        driver
            .press(Stroke::Insert('v'))
            .expect("cycle view back to overview");
        driver.assert_contains("overview");

        // Sort (`o`)
        driver.press(Stroke::Insert('o')).expect("sort");
        driver.assert_layout_invariants(&look);

        // Help overlay (`?`) and dismiss with `Esc` without exiting
        driver.press(Stroke::Insert('?')).expect("help");
        driver.assert_contains("kndo explore keybindings");
        let esc_help = driver.press(Stroke::Decline).expect("close help");
        assert!(esc_help.is_none());
        driver.assert_not_contains("kndo explore keybindings");

        // Filter overlay (`/`) places hardware cursor, narrows items, and `Esc` clears filter
        driver.press(Stroke::Insert('1')).expect("back to findings");
        driver.press(Stroke::Insert('/')).expect("open filter");
        assert!(driver.cursor().is_some(), "expected filter input cursor");
        driver.type_text("deadHelper\n").expect("apply filter");
        driver.assert_contains("filter: deadHelper");
        driver.assert_contains("deadHelper");
        let esc_clear = driver.press(Stroke::Decline).expect("clear filter");
        assert!(esc_clear.is_none());
        driver.assert_not_contains("filter: deadHelper");

        // Responsive collapse `< 102` columns
        driver.resize(100, 24).expect("narrow resize");
        assert!(driver.laid().is_some_and(|l| l.side.is_none()));
        driver.assert_layout_invariants(&look);
        driver.assert_contains("findings [1/");

        // Room::Short guard `< 60x14`
        driver.resize(59, 14).expect("short cols");
        assert_eq!(driver.room(), Room::Short);
        driver.assert_contains("needs at least 60x14");

        driver.resize(60, 13).expect("short rows");
        assert_eq!(driver.room(), Room::Short);
        driver.assert_contains("needs at least 60x14");

        // Restore full size
        driver.resize(120, 36).expect("restore size");
        assert_eq!(driver.room(), Room::Enough);
        assert!(driver.laid().is_some_and(|l| l.side.is_some()));

        // Quit cleanly with `q`
        let exit = driver.press(Stroke::Insert('q')).expect("quit");
        assert_eq!(exit, Some(Exit::Left));
    }

    #[test]
    fn explore_app_ascii_mode_and_ctrl_c_and_info_fidelity() {
        let ws = sample_explore_workspace();
        let ascii_look = Look {
            glyphs: Glyphs::Ascii,
            ..Look::default()
        };
        let mut driver =
            TestDriver::tui_with(ExploreApp::new(ws), 120, 36, RunConfig::new(ascii_look))
                .expect("ascii tui");
        driver.assert_ascii();
        driver.assert_layout_invariants(&ascii_look);

        // Filter to `onlyInternal` (`internal-only`, Severity::Info) and verify not mislabeled as warning
        driver.press(Stroke::Insert('/')).expect("filter");
        driver
            .type_text("onlyInternal\n")
            .expect("type onlyInternal");
        driver.assert_contains("onlyInternal");
        driver.assert_contains("info");
        driver.assert_ascii();

        // Focus main pane and scroll
        driver.press(Stroke::Tab).expect("focus main");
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
