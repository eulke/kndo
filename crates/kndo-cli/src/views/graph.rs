//! The graph commands as Surco `Doc`s: `kndo find`, `describe`, `uses`,
//! `used-by`, `trace` and `impact`.
//!
//! A place in a file reads `path:43`, or `path:43-58` for a range.

use crate::views::check::Rerun;
use crate::views::{counted, one_row};
use kndo::{
    FileId, ImpactResult, LineSpan, NodeDescription, NodeRef, ProjectPath, SearchHit, SymbolId,
    Usage, Usages, Workspace,
};
use std::collections::{HashSet, VecDeque};
use surco_core::components::{
    Cell, Column, Headline, Holds, Labelled, Marked, Next, Row, Table, Title,
};
use surco_core::diagram::{Diagram, Direction, Flowchart, Node as DiagramNode, Stroke};
use surco_core::element::{TreeNode, tree};
use surco_core::{Block, Depth, Doc, Line, Mark};
use surco_tokens::{Syntax, Tone};

/// What `kndo find` was asked, what it found, and how the reader ran it.
pub struct FindViewCtx<'a> {
    pub query: &'a str,
    /// `--kind`, when the reader named one.
    pub kind: Option<&'a str>,
    /// `--limit`: the most matches the library returned.
    pub limit: usize,
    /// The matches in the library's rank order.
    pub hits: &'a [SearchHit],
    pub rerun: &'a Rerun,
}

/// Build the Surco `Doc` for `kndo find`: how many matched, then one row per
/// match with its kind, its name inside its file, and where it is.
pub fn find_doc(ctx: FindViewCtx<'_>) -> Doc {
    let Some(first) = ctx.hits.first() else {
        return no_match(&ctx);
    };
    let files = ctx.hits.iter().filter(|hit| is_file(hit)).count();
    let symbols = ctx.hits.len() - files;
    let matched = match (files, symbols) {
        (0, symbols) => counted(symbols, "symbol"),
        (files, 0) => counted(files, "file"),
        (files, symbols) => format!(
            "{} and {}",
            counted(files, "file"),
            counted(symbols, "symbol")
        ),
    };
    let verb = match ctx.hits.len() {
        1 => "matches",
        _ => "match",
    };
    // At the limit the library may have left matches out, so the count is
    // of the first ones.
    let said = match ctx.hits.len() == ctx.limit {
        true => format!("the first {matched} that {verb} `{}`", ctx.query),
        false => format!("{matched} {verb} `{}`", ctx.query),
    };
    let title = Title::named(Line::new().plain(said));
    let table = Table::new(vec![
        Column::new("kind", Holds::Words),
        Column::new("name", Holds::Words),
        Column::new("place", Holds::Prose),
    ])
    .rows(ctx.hits.iter().map(|hit| {
        Row::new(vec![
            Cell::toned(Tone::Muted, hit.kind.as_str()),
            Cell::plain(name_in_file(hit)),
            Cell::plain(match hit.lines {
                Some(lines) => format!("{}:{}", hit.path, lines.start),
                None => String::new(),
            }),
        ])
    }));
    let said = match is_file(first) {
        true => "who imports the file".to_string(),
        false => format!("who refers to the {}", first.kind),
    };
    let mut next = Next::new().step(ctx.rerun.graph("used-by", &first.selector), said);
    if ctx.hits.len() == ctx.limit {
        next = next.step(
            ctx.rerun.find(ctx.query, ctx.kind, Some(ctx.limit * 2)),
            format!("see past the first {}", ctx.limit),
        );
    }
    Doc::new().with(title).with(table).with(next)
}

/// No match says so, how `kndo find` matches, and, under `--kind`, how to
/// look in every kind.
fn no_match(ctx: &FindViewCtx<'_>) -> Doc {
    let nothing = match ctx.kind {
        Some(kind) => format!("no {kind} matches `{}`", ctx.query),
        None => format!("nothing matches `{}`", ctx.query),
    };
    let doc = Doc::new()
        .with(Title::named(Line::new().plain(nothing)))
        .with(one_row(
            "try part of the name; find matches any path or name that contains it".to_string(),
        ));
    match ctx.kind {
        Some(_) => doc.with(Next::one(
            ctx.rerun.find(ctx.query, None, None),
            "look in every kind",
        )),
        None => doc,
    }
}

fn is_file(hit: &SearchHit) -> bool {
    hit.lines.is_none() && hit.selector == hit.path.as_str()
}

/// A match as its file names it: `Owner.name` for a symbol, the path for a file.
fn name_in_file(hit: &SearchHit) -> &str {
    hit.selector
        .strip_prefix(hit.path.as_str())
        .and_then(|rest| rest.strip_prefix('#'))
        .unwrap_or(&hit.selector)
}

/// Build the Surco `Doc` for `kndo describe`.
pub fn describe_doc(desc: &NodeDescription) -> Doc {
    let subject = match (desc.selector.split_once('#'), desc.lines) {
        (Some((path, symbol)), Some(lines)) => format!("{} › {symbol}", place(path, lines)),
        _ => desc.selector.clone(),
    };
    let mut headline = Headline::running(subject).fact(desc.kind.as_str());
    if let Some(vis) = desc.visibility {
        headline = headline.fact(vis.as_str());
    }
    if desc.selector.split_once('#').is_none()
        && let Some(lines) = desc.lines
    {
        headline = headline.fact(counted(lines.end as usize, "line"));
    }

    let mut details = Labelled::new()
        .row(
            Line::new().push(Tone::Muted, "uses"),
            Some(desc.uses_count.to_string()),
        )
        .row(
            Line::new().push(Tone::Muted, "used by"),
            Some(desc.used_by_count.to_string()),
        );
    if !desc.supertypes.is_empty() {
        details = details.row(
            Line::new().push(Tone::Muted, "supertypes"),
            Some(desc.supertypes.join(", ")),
        );
    }

    let mut doc = Doc::new().with(headline).with(details);
    if !desc.members.is_empty() {
        doc = doc
            .with(Block::Heading(format!("members ({})", desc.members.len())))
            .with(Marked::new(Mark::Absent, desc.members.clone()));
    }

    let next = Next::new()
        .step(
            format!("kndo uses {}", desc.selector),
            "list direct outgoing dependencies",
        )
        .step(
            format!("kndo used-by {}", desc.selector),
            "list direct incoming references",
        )
        .step(
            format!("kndo impact {}", desc.selector),
            "compute transitive blast radius",
        );

    doc.with(next)
}

/// `path:43`, or `path:43-58` when `lines` spans more than one.
fn place(path: &str, lines: LineSpan) -> String {
    match lines.start == lines.end {
        true => format!("{path}:{}", lines.start),
        false => format!("{path}:{}-{}", lines.start, lines.end),
    }
}

/// Which way `kndo used-by` and `kndo uses` read a node's edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeDirection {
    /// `kndo used-by`: what refers to the node, each line in the file that
    /// refers.
    UsedBy,
    /// `kndo uses`: what the node refers to. Each line is in the node's own
    /// file, not the far one a group is headed by, so the page leaves lines
    /// out; `--format json` keeps them.
    Uses,
}

/// The most files a default `used-by`/`uses` page opens; `--full` opens all.
const SHOWN_FILES: usize = 3;
/// The most symbols a default page lists under one file.
const SHOWN_SYMBOLS: usize = 3;

/// Build the Surco `Doc` for `kndo used-by` or `kndo uses`: the node and how
/// many references, split outside and in tests, then one group per file at
/// the far end, largest first. By default the largest few groups outside
/// tests show, the node's own file as one line, and the rest are counted;
/// `--full` lists every group, outside tests first, and for `used-by` the
/// line of every reference.
pub fn usages_doc(usages: &Usages, direction: EdgeDirection, depth: Depth) -> Doc {
    let groups = groups(usages);
    let mut doc = Doc::new().with(Title::named(usages_title(usages, direction, &groups)));
    if groups.is_empty() {
        return doc;
    }
    let whole_files = usages.usages.iter().all(|usage| usage.line.is_none());
    if direction == EdgeDirection::UsedBy || groups.iter().any(|group| group.in_test) {
        doc = doc.with(one_row(test_split(&groups, whole_files)));
    }
    let full = depth.reaches(Depth::Full);
    let (outside, inside): (Vec<&Group>, Vec<&Group>) =
        groups.iter().partition(|group| !group.in_test);
    let shown: Vec<&Group> = match (full, outside.is_empty()) {
        (true, _) => outside.iter().chain(&inside).copied().collect(),
        (false, false) => outside.iter().take(SHOWN_FILES).copied().collect(),
        (false, true) => inside.iter().take(SHOWN_FILES).copied().collect(),
    };
    let lines = direction == EdgeDirection::UsedBy;
    for group in &shown {
        doc = group.append_to(doc, full, lines);
    }
    if full {
        return doc;
    }

    let left_out = |side: &[&Group]| -> (usize, usize) {
        let left = side
            .iter()
            .filter(|group| !shown.iter().any(|shown| shown.file == group.file));
        left.fold((0, 0), |(files, references), group| {
            (files + 1, references + group.usages.len())
        })
    };
    let some_shown = |in_test: bool| shown.iter().any(|group| group.in_test == in_test);
    let mut said: Vec<Line> = Vec::new();
    for (in_test, side) in [(false, &outside), (true, &inside)] {
        let (files, references) = left_out(side);
        if files == 0 {
            continue;
        }
        let files = match (in_test, some_shown(in_test)) {
            (false, true) => format!("{files} more {}", plural_word(files, "file")),
            (false, false) => counted(files, "file"),
            (true, true) => format!("{files} more test {}", plural_word(files, "file")),
            (true, false) => counted(files, "test file"),
        };
        // Outside tests is worth saying only where some usages are in them.
        let files = match (in_test, inside.is_empty()) {
            (false, false) => format!("{files} outside tests"),
            _ => files,
        };
        let left = match whole_files {
            true => format!("… {files}"),
            false => format!("… {files}, {}", counted(references, "reference")),
        };
        said.push(Line::new().push(Tone::Muted, left));
    }
    let symbols_left = shown
        .iter()
        .any(|group| !group.own_file && group.symbols.len() > SHOWN_SYMBOLS);
    let more = match (whole_files, direction) {
        (true, _) => (!said.is_empty()).then_some("lists every file"),
        (false, EdgeDirection::UsedBy) => Some("lists every reference with its line"),
        (false, EdgeDirection::Uses) => {
            (!said.is_empty() || symbols_left).then_some("lists every symbol")
        }
    };
    if let Some(more) = more {
        let hint = match said.pop() {
            Some(last) => last.push(Tone::Muted, " · "),
            None => Line::new(),
        };
        said.push(
            hint.push(Tone::Command, "--full")
                .push(Tone::Muted, format!(" {more}")),
        );
    }
    doc.with(Block::Lines(said))
}

/// `path › Symbol · used by 74 references in 21 files`; for a file,
/// `path · imported by 21 files`.
fn usages_title(usages: &Usages, direction: EdgeDirection, groups: &[Group<'_>]) -> Line {
    let node = match usages.node.split_once('#') {
        Some((path, symbol)) => format!("{path} › {symbol}"),
        None => usages.node.clone(),
    };
    let files = counted(groups.len(), "file");
    let references = usages.usages.len();
    let whole_files = usages.usages.iter().all(|usage| usage.line.is_none());
    let said = match (direction, references, whole_files) {
        (EdgeDirection::UsedBy, 0, _) => "nothing refers to it".to_string(),
        (EdgeDirection::Uses, 0, _) => "refers to nothing in the project".to_string(),
        (EdgeDirection::UsedBy, _, true) => format!("imported by {files}"),
        (EdgeDirection::Uses, _, true) => format!("imports {files}"),
        (EdgeDirection::UsedBy, references, false) => {
            format!("used by {} in {files}", counted(references, "reference"))
        }
        (EdgeDirection::Uses, references, false) => {
            let symbols: usize = groups.iter().map(|group| group.symbols.len()).sum();
            let times = match references {
                1 => "once".to_string(),
                references => format!("{references} times"),
            };
            format!(
                "refers {times} to {} in {files}",
                counted(symbols, "symbol")
            )
        }
    };
    Line::new()
        .push(Tone::Strong, node)
        .push(Tone::Muted, " · ")
        .plain(said)
}

/// `48 outside tests in 13 files · 26 in tests in 8 files`; for whole files,
/// `13 files outside tests · 8 files in tests`.
fn test_split(groups: &[Group<'_>], whole_files: bool) -> String {
    let side = |in_test: bool| {
        let side = groups.iter().filter(|group| group.in_test == in_test);
        side.fold((0, 0), |(files, references), group| {
            (files + 1, references + group.usages.len())
        })
    };
    let said = |(files, references): (usize, usize), place: &str| match (files, whole_files) {
        (0, _) => format!("none {place}"),
        (files, true) => format!("{} {place}", counted(files, "file")),
        (files, false) => format!("{references} {place} in {}", counted(files, "file")),
    };
    format!(
        "{} · {}",
        said(side(false), "outside tests"),
        said(side(true), "in tests")
    )
}

fn plural_word(n: usize, singular: &str) -> String {
    match n {
        1 => singular.to_string(),
        _ => format!("{singular}s"),
    }
}

/// The usages at one far file, and the symbols there they come from or go to.
struct Group<'a> {
    file: &'a ProjectPath,
    in_test: bool,
    /// The far file is the node's own.
    own_file: bool,
    usages: Vec<&'a Usage>,
    /// Each symbol with the lines of its usages, most usages first.
    symbols: Vec<(&'a str, Vec<u32>)>,
}

/// The node's usages grouped by far file: most usages first, then by path.
fn groups(usages: &Usages) -> Vec<Group<'_>> {
    let mut groups: Vec<Group> = Vec::new();
    for usage in &usages.usages {
        match groups.iter_mut().find(|group| *group.file == usage.file) {
            Some(group) => group.add(usage),
            None => {
                let mut group = Group {
                    file: &usage.file,
                    in_test: usage.in_test,
                    own_file: usage.file == usages.file,
                    usages: Vec::new(),
                    symbols: Vec::new(),
                };
                group.add(usage);
                groups.push(group);
            }
        }
    }
    for group in &mut groups {
        for (_, lines) in &mut group.symbols {
            lines.sort_unstable();
        }
        group.symbols.sort_by(|a, b| {
            b.1.len()
                .cmp(&a.1.len())
                .then(a.1.first().cmp(&b.1.first()))
        });
    }
    groups.sort_by(|a, b| b.usages.len().cmp(&a.usages.len()).then(a.file.cmp(b.file)));
    groups
}

impl<'a> Group<'a> {
    /// Adds `usage`, and its line under the symbol it comes from or goes to.
    fn add(&mut self, usage: &'a Usage) {
        self.usages.push(usage);
        let Some(line) = usage.line else {
            return;
        };
        let symbol = usage.symbol.as_deref().unwrap_or("top-level code");
        match self.symbols.iter_mut().find(|(name, _)| *name == symbol) {
            Some((_, lines)) => lines.push(line),
            None => self.symbols.push((symbol, vec![line])),
        }
    }

    /// The group under `doc`: its file and count as a heading, then its
    /// symbols with how many usages each. With `lines`, the first symbol says
    /// where its first usage is, or with `--full` every symbol gives every
    /// line. By default the node's own file is the heading alone.
    fn append_to(&self, doc: Doc, full: bool, lines: bool) -> Doc {
        let count = self.usages.len();
        let heading = match (self.symbols.is_empty(), self.own_file) {
            (true, _) => self.file.to_string(),
            (false, true) => format!("{} · {count}, its own file", self.file),
            (false, false) => format!("{} · {count}", self.file),
        };
        let doc = doc.with(Block::Heading(heading));
        if self.symbols.is_empty() || (self.own_file && !full) {
            return doc;
        }
        let (listed, rest) = match full {
            true => (self.symbols.as_slice(), &[][..]),
            false => self
                .symbols
                .split_at_checked(SHOWN_SYMBOLS)
                .unwrap_or((&self.symbols, &[])),
        };
        let mut table = Table::new(vec![
            Column::new("symbol", Holds::Words),
            Column::new("references", Holds::Words),
            Column::new("lines", Holds::Prose),
        ]);
        for (at, (symbol, at_lines)) in listed.iter().enumerate() {
            let where_ = match (lines, full, at_lines.first()) {
                (false, _, _) => String::new(),
                (true, true, _) => at_lines
                    .iter()
                    .map(|line| format!(":{line}"))
                    .collect::<Vec<_>>()
                    .join(" "),
                (true, false, Some(first)) if at == 0 => format!("first at :{first}"),
                (true, false, _) => String::new(),
            };
            table = table.row(Row::new(vec![
                Cell::plain(*symbol),
                Cell::plain(counted(at_lines.len(), "reference")),
                Cell::toned(Tone::Muted, where_),
            ]));
        }
        if !rest.is_empty() {
            let references = rest.iter().map(|(_, lines)| lines.len()).sum();
            table = table.row(Row::new(vec![
                Cell::toned(Tone::Muted, format!("… {} more", rest.len())),
                Cell::toned(Tone::Muted, counted(references, "reference")),
            ]));
        }
        doc.with(table)
    }
}

/// Build the Surco `Doc` for `kndo trace <from> <to>`.
pub fn trace_doc(ws: &Workspace, from: &str, to: &str, path: &[String], depth: Depth) -> Doc {
    let hops = path.len().saturating_sub(1);
    let headline = Headline::running("trace")
        .fact(counted(hops, "hop"))
        .fact(format!("{} nodes", path.len()));

    let mut chart = Flowchart::new(Direction::Right);
    for (idx, label) in path.iter().enumerate() {
        let short = if depth.reaches(Depth::Dig) {
            label.clone()
        } else {
            compact_node_label(label)
        };
        chart.add_node(DiagramNode::new(format!("n{idx}"), short));
        if idx > 0 {
            chart.link_ids(
                &format!("n{}", idx - 1),
                &format!("n{idx}"),
                Stroke::Arrow,
                None,
            );
        }
    }

    let mut steps = Labelled::new();
    for (from, to) in path.iter().zip(path.iter().skip(1)) {
        let step_line = lookup_edge_line(ws, from, to);
        let label = match step_line {
            Some(line) => format!("{from}:{line}"),
            None => from.clone(),
        };
        steps = steps.row(Line::new().push(Tone::Muted, label), Some(to.as_str()));
    }

    let mut doc = Doc::new()
        .with(headline)
        .with(Diagram::from_flowchart(chart));
    if !steps.rows.is_empty() {
        doc = doc.with(Block::Heading("path".to_string())).with(steps);
    }

    doc.with(Next::one(
        format!("kndo impact {from}"),
        format!("compute transitive blast radius of {from} (to {to})"),
    ))
}

/// Build the Surco `Doc` for `kndo impact <selector>`.
pub fn impact_doc(ws: &Workspace, selector: &str, res: &ImpactResult, depth: Depth) -> Doc {
    let headline = Headline::running("impact")
        .fact(res.root.as_str())
        .fact_toned(
            if res.affected_files.is_empty() {
                Tone::Done
            } else {
                Tone::Caution
            },
            counted(res.affected_files.len(), "file"),
        )
        .fact(counted(res.affected_symbols.len(), "symbol"));

    let root_node = build_impact_tree(ws, selector, &res.root, depth);

    let next = Next::new()
        .step(
            format!("kndo describe {}", res.root),
            "inspect visibility, lines & edges",
        )
        .step(
            format!("kndo used-by {}", res.root),
            "list direct callers / importers",
        );

    Doc::new()
        .with(headline)
        .with(Block::Element(tree(vec![root_node])))
        .with(next)
}

pub(crate) fn build_impact_tree(
    ws: &Workspace,
    selector: &str,
    root_label: &str,
    depth: Depth,
) -> TreeNode {
    let graph = ws.graph();
    let max_nodes = if depth.reaches(Depth::Dig) {
        usize::MAX
    } else {
        60
    };

    match graph.resolve_selector(selector) {
        Some(NodeRef::Symbol(root_sid)) => {
            build_symbol_bfs_tree(ws, root_sid, root_label, max_nodes)
        }
        Some(NodeRef::File(root_fid)) => build_file_bfs_tree(ws, root_fid, root_label, max_nodes),
        None => TreeNode::line(styled_selector_line(root_label, None, true)),
    }
}

struct BfsSymbolNode {
    label: String,
    hop: usize,
    line: u32,
    children: Vec<usize>,
}

fn build_symbol_bfs_tree(
    ws: &Workspace,
    root_sid: SymbolId,
    root_label: &str,
    max_nodes: usize,
) -> TreeNode {
    let graph = ws.graph();
    let mut visited: HashSet<SymbolId> = HashSet::new();
    visited.insert(root_sid);

    let mut arena = vec![BfsSymbolNode {
        label: root_label.to_string(),
        hop: 0,
        line: 0,
        children: Vec::new(),
    }];
    let mut frontier: VecDeque<(usize, usize, SymbolId)> = VecDeque::new();
    frontier.push_back((0, 0, root_sid));
    let mut emitted = 0usize;

    while let Some((parent_idx, parent_hop, target)) = frontier.pop_front() {
        if emitted >= max_nodes {
            break;
        }
        let mut raw: Vec<(String, Option<SymbolId>, u32)> = graph
            .incoming_for(target)
            .iter()
            .map(|edge| {
                let ff = graph.file(edge.from_file);
                let line = ff.line_of(edge.span.start);
                let label = match edge.from_symbol {
                    Some(fs) => graph.format_symbol(fs),
                    None => ff.path.to_string(),
                };
                (label, edge.from_symbol, line)
            })
            .collect();
        raw.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.cmp(&b.2)));
        raw.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);

        let child_hop = parent_hop + 1;
        for (label, from_sym, line) in raw {
            if emitted >= max_nodes {
                break;
            }
            if let Some(fs) = from_sym
                && !visited.insert(fs)
            {
                continue;
            }
            emitted += 1;
            let child_idx = arena.len();
            arena.push(BfsSymbolNode {
                label,
                hop: child_hop,
                line,
                children: Vec::new(),
            });
            if let Some(parent) = arena.get_mut(parent_idx) {
                parent.children.push(child_idx);
            }
            if let Some(fs) = from_sym {
                frontier.push_back((child_idx, child_hop, fs));
            }
        }
    }

    match arena.first() {
        Some(root) => assemble_symbol_tree(&arena, root),
        None => TreeNode::line(styled_selector_line(root_label, None, true)),
    }
}

fn assemble_symbol_tree(arena: &[BfsSymbolNode], item: &BfsSymbolNode) -> TreeNode {
    let children: Vec<TreeNode> = item
        .children
        .iter()
        .filter_map(|&child_idx| arena.get(child_idx))
        .map(|child| assemble_symbol_tree(arena, child))
        .collect();
    if item.hop == 0 {
        return TreeNode::line(styled_selector_line(&item.label, None, true)).children(children);
    }
    let (line, ann) = match item.hop {
        1 => (Some(item.line), "(direct)".to_string()),
        hop => (None, format!("(hop {hop})")),
    };
    TreeNode::line(styled_selector_line(&item.label, line, item.hop == 1))
        .annotation(Line::new().push(Tone::Muted, ann))
        .children(children)
}

struct BfsFileNode {
    label: String,
    hop: usize,
    line: Option<u32>,
    children: Vec<usize>,
}

fn build_file_bfs_tree(
    ws: &Workspace,
    root_fid: FileId,
    root_label: &str,
    max_nodes: usize,
) -> TreeNode {
    let graph = ws.graph();
    let mut visited: HashSet<FileId> = HashSet::new();
    visited.insert(root_fid);

    let mut arena = vec![BfsFileNode {
        label: root_label.to_string(),
        hop: 0,
        line: None,
        children: Vec::new(),
    }];
    let mut frontier: VecDeque<(usize, usize, FileId)> = VecDeque::new();
    frontier.push_back((0, 0, root_fid));
    let mut emitted = 0usize;

    while let Some((parent_idx, parent_hop, target)) = frontier.pop_front() {
        if emitted >= max_nodes {
            break;
        }
        let mut callers: Vec<(String, FileId, Option<u32>)> = graph
            .file_imported_by
            .get(target.index())
            .into_iter()
            .flatten()
            .filter(|&&fid| !visited.contains(&fid))
            .map(|&fid| {
                let gf = graph.file(fid);
                let line = gf.ir.imports.iter().zip(&gf.import_resolutions).find_map(
                    |(imp, res)| match res {
                        kndo::ImportResolution::Files(targets) if targets.contains(&target) => {
                            Some(gf.line_of(imp.span.start))
                        }
                        _ => None,
                    },
                );
                (gf.path.to_string(), fid, line)
            })
            .collect();
        callers.sort_by(|a, b| a.0.cmp(&b.0));
        callers.dedup_by(|a, b| a.1 == b.1);

        let child_hop = parent_hop + 1;
        for (label, fid, line) in callers {
            if emitted >= max_nodes {
                break;
            }
            if !visited.insert(fid) {
                continue;
            }
            emitted += 1;
            let child_idx = arena.len();
            arena.push(BfsFileNode {
                label,
                hop: child_hop,
                line,
                children: Vec::new(),
            });
            if let Some(parent) = arena.get_mut(parent_idx) {
                parent.children.push(child_idx);
            }
            frontier.push_back((child_idx, child_hop, fid));
        }
    }

    match arena.first() {
        Some(root) => assemble_file_tree(&arena, root),
        None => TreeNode::line(styled_selector_line(root_label, None, true)),
    }
}

fn assemble_file_tree(arena: &[BfsFileNode], item: &BfsFileNode) -> TreeNode {
    let children: Vec<TreeNode> = item
        .children
        .iter()
        .filter_map(|&child_idx| arena.get(child_idx))
        .map(|child| assemble_file_tree(arena, child))
        .collect();
    if item.hop == 0 {
        return TreeNode::line(styled_selector_line(&item.label, None, true)).children(children);
    }
    let (line, ann) = match item.hop {
        1 => (item.line, "(direct)".to_string()),
        hop => (None, format!("(hop {hop})")),
    };
    TreeNode::line(styled_selector_line(&item.label, line, item.hop == 1))
        .annotation(Line::new().push(Tone::Muted, ann))
        .children(children)
}

/// `selector` as `path › name`, the path read as `path:line` when the
/// reference's line is known.
fn styled_selector_line(selector: &str, line: Option<u32>, emphasize: bool) -> Line {
    let tone = if emphasize { Tone::Strong } else { Tone::Plain };
    let (path, sym) = match selector.split_once('#') {
        Some((path, sym)) => (path, Some(sym)),
        None => (selector, None),
    };
    let path = match line {
        Some(line) => format!("{path}:{line}"),
        None => path.to_string(),
    };
    match sym {
        Some(sym) => Line::new()
            .push(tone, path)
            .push(Tone::Faint, " › ")
            .push(Tone::Code(Syntax::Function), sym),
        None => Line::new().push(tone, path),
    }
}

fn lookup_edge_line(ws: &Workspace, from: &str, to: &str) -> Option<u32> {
    ws.uses(from)?
        .into_iter()
        .find(|e| e.to == to)
        .map(|e| e.line)
}

fn compact_node_label(label: &str) -> String {
    if let Some((path, sym)) = label.split_once('#') {
        let base = ProjectPath::new(path);
        let file = base.as_str().rsplit('/').next().unwrap_or(base.as_str());
        format!("{file}#{sym}")
    } else {
        label.to_string()
    }
}
