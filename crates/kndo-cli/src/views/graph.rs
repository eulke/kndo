//! The graph commands as Surco `Doc`s: `kndo find`, `trace` and `impact`.
//!
//! A place in a file reads `path:43`, or `path:43-58` for a range.

use crate::views::check::Rerun;
use crate::views::{counted, one_row};
use kndo::{FileId, ImpactResult, NodeRef, ProjectPath, SearchHit, SymbolId, Workspace};
use std::collections::{HashSet, VecDeque};
use surco_core::components::{Cell, Column, Headline, Holds, Labelled, Next, Row, Table, Title};
use surco_core::diagram::{Diagram, Direction, Flowchart, Node as DiagramNode, Stroke};
use surco_core::element::{TreeNode, tree};
use surco_core::{Block, Depth, Doc, Line};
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
    for pair in path.windows(2) {
        let step_line = lookup_edge_line(ws, &pair[0], &pair[1]);
        let label = match step_line {
            Some(line) => format!("{}:{}", pair[0], line),
            None => pair[0].clone(),
        };
        steps = steps.row(Line::new().push(Tone::Muted, label), Some(pair[1].as_str()));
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
        None => TreeNode::line(styled_selector_line(root_label, true)),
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
    let mut frontier: VecDeque<(usize, SymbolId)> = VecDeque::new();
    frontier.push_back((0, root_sid));
    let mut emitted = 0usize;

    while let Some((parent_idx, target)) = frontier.pop_front() {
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

        let child_hop = arena[parent_idx].hop + 1;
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
            arena[parent_idx].children.push(child_idx);
            if let Some(fs) = from_sym {
                frontier.push_back((child_idx, fs));
            }
        }
    }

    assemble_symbol_tree(&arena, 0)
}

fn assemble_symbol_tree(arena: &[BfsSymbolNode], idx: usize) -> TreeNode {
    let item = &arena[idx];
    let children: Vec<TreeNode> = item
        .children
        .iter()
        .map(|&child_idx| assemble_symbol_tree(arena, child_idx))
        .collect();
    if item.hop == 0 {
        return TreeNode::line(styled_selector_line(&item.label, true)).children(children);
    }
    let ann = if item.hop == 1 {
        format!("(direct · L{})", item.line)
    } else {
        format!("(hop {})", item.hop)
    };
    TreeNode::line(styled_selector_line(&item.label, item.hop == 1))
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
    let mut frontier: VecDeque<(usize, FileId)> = VecDeque::new();
    frontier.push_back((0, root_fid));
    let mut emitted = 0usize;

    while let Some((parent_idx, target)) = frontier.pop_front() {
        if emitted >= max_nodes {
            break;
        }
        let mut callers: Vec<(String, FileId, Option<u32>)> = graph.file_imported_by
            [target.index()]
        .iter()
        .filter(|&&fid| !visited.contains(&fid))
        .map(|&fid| {
            let gf = graph.file(fid);
            let line = gf
                .ir
                .imports
                .iter()
                .zip(&gf.import_resolutions)
                .find_map(|(imp, res)| match res {
                    kndo::ImportResolution::Files(targets) if targets.contains(&target) => {
                        Some(gf.line_of(imp.span.start))
                    }
                    _ => None,
                });
            (gf.path.to_string(), fid, line)
        })
        .collect();
        callers.sort_by(|a, b| a.0.cmp(&b.0));
        callers.dedup_by(|a, b| a.1 == b.1);

        let child_hop = arena[parent_idx].hop + 1;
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
            arena[parent_idx].children.push(child_idx);
            frontier.push_back((child_idx, fid));
        }
    }

    assemble_file_tree(&arena, 0)
}

fn assemble_file_tree(arena: &[BfsFileNode], idx: usize) -> TreeNode {
    let item = &arena[idx];
    let children: Vec<TreeNode> = item
        .children
        .iter()
        .map(|&child_idx| assemble_file_tree(arena, child_idx))
        .collect();
    if item.hop == 0 {
        return TreeNode::line(styled_selector_line(&item.label, true)).children(children);
    }
    let ann = match (item.hop, item.line) {
        (1, Some(l)) => format!("(direct · L{l})"),
        (1, None) => "(direct)".to_string(),
        (h, _) => format!("(hop {h})"),
    };
    TreeNode::line(styled_selector_line(&item.label, item.hop == 1))
        .annotation(Line::new().push(Tone::Muted, ann))
        .children(children)
}

fn styled_selector_line(selector: &str, emphasize: bool) -> Line {
    let tone = if emphasize { Tone::Strong } else { Tone::Plain };
    if let Some((path, sym)) = selector.split_once('#') {
        Line::new()
            .push(tone, path)
            .push(Tone::Faint, " › ")
            .push(Tone::Code(Syntax::Function), sym)
    } else {
        Line::new().push(tone, selector)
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
