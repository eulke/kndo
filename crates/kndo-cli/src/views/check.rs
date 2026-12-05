//! `kndo check` Surco `Doc` views: `Glance`, `--full`, `--dig`, `--diff`/`--baseline`, and `--only cycle`.

use crate::views::{
    cache_label, counted, finding_label, format_cycle_chain, format_subject_short, workspace_name,
};
use kndo::analyze::CheckOptions;
use kndo::{
    Check, Confidence, DeclIdx, DiffReport, Finding, FindingId, FixOptions, FixSafety,
    ImportResolution, ImportShape, ImportTiming, ProjectPath, Receiver, RefKind, Report,
    Resolution, Severity, Span, Subject, SymbolId, Workspace,
};
use std::collections::HashMap;
use surco_core::components::{
    Cell, Column, FindingList, FindingRow, Fix as SurcoFix, Headline, Holds, Labelled, Marked,
    Next, Noted, Place, Problem, Row, Segment, SegmentBar, Severity as SurcoSeverity, StatusMark,
    Table,
};
use surco_core::diagram::{Diagram, Direction, Flowchart, Node as DiagramNode, Stroke};
use surco_core::{Block, Depth, Doc, Line, Mark};
use surco_tokens::{Syntax, Tone};

/// Context passed into `check_doc` so telemetry, depth, and fixability stay in sync.
pub struct CheckViewCtx<'a> {
    pub ws: &'a Workspace,
    pub report: &'a Report,
    pub depth: Depth,
    pub elapsed_ms: u128,
    pub no_cache: bool,
    pub min_confidence: Confidence,
    pub only: Option<&'a str>,
    pub check_options: &'a CheckOptions,
}

/// Build the Surco `Doc` for `kndo check`.
pub fn check_doc(ctx: CheckViewCtx<'_>) -> Doc {
    let ws = ctx.ws;
    let report = ctx.report;

    // Plan fixes once for this already-computed report to show fixability tags.
    let fix_opts = FixOptions {
        check_options: CheckOptions {
            checks: ctx.check_options.checks.clone(),
            packs: ctx.check_options.packs.clone(),
            custom_checks: Vec::new(),
            coverage: ctx.check_options.coverage.clone(),
            crap_threshold: ctx.check_options.crap_threshold,
        },
        min_confidence: ctx.min_confidence,
        include_unsafe: true,
        delete_files: true,
        cascade: false,
        max_iterations: 1,
        only_paths: None,
    };
    let planned_fixes = ws
        .plan_fixes_for_report(report, &fix_opts)
        .unwrap_or_default();
    let mut fix_safety_by_id: HashMap<FindingId, FixSafety> = HashMap::new();
    for fix in &planned_fixes {
        fix_safety_by_id.insert(fix.finding_id.clone(), fix.safety);
    }
    let safe_fix_count = planned_fixes
        .iter()
        .filter(|f| f.safety == FixSafety::Safe)
        .count();

    if is_cycle_only_focus(ctx.only, &report.findings) {
        return cycle_focus_doc(&ctx, &fix_safety_by_id, safe_fix_count);
    }

    let errors = report
        .findings
        .iter()
        .filter(|f| f.severity == Severity::Error)
        .count();
    let warnings = report
        .findings
        .iter()
        .filter(|f| f.severity == Severity::Warning)
        .count();
    let infos = report
        .findings
        .iter()
        .filter(|f| f.severity == Severity::Info)
        .count();

    let head_mark = if errors > 0 {
        Mark::Failed
    } else if warnings > 0 {
        Mark::Caution
    } else if infos > 0 {
        Mark::Running
    } else {
        Mark::Done
    };

    let mut headline = Headline::new(head_mark, workspace_name(ws), "");
    if report.findings.is_empty() {
        headline = headline.fact_toned(Tone::Done, "0 findings");
    } else {
        if errors > 0 {
            headline = headline.fact_toned(Tone::Failed, counted(errors, "error"));
        }
        if warnings > 0 {
            headline = headline.fact_toned(Tone::Caution, counted(warnings, "warning"));
        }
        if infos > 0 {
            headline = headline.fact(format!("{infos} info"));
        }
    }
    if report.suppressed > 0 {
        headline = headline.fact(format!("{} suppressed", report.suppressed));
    }
    headline = headline.edge(format!(
        "{} ms · {}",
        ctx.elapsed_ms,
        cache_label(ws, ctx.no_cache)
    ));

    let mut doc = Doc::new().with(headline);

    if ctx.depth == Depth::Glance || ctx.depth == Depth::Dig {
        let r = &report.health.resolution;
        let pct = r.decided_ratio() * 100.0;
        let bar = SegmentBar::weighted([
            Segment::new(
                StatusMark::new(Mark::Done, "project"),
                saturate_u32(r.resolved_project),
            ),
            Segment::new(
                StatusMark::new(Mark::Running, "external"),
                saturate_u32(r.resolved_external),
            ),
            Segment::new(
                StatusMark::new(Mark::Absent, "ambiguous"),
                saturate_u32(r.ambiguous),
            ),
        ])
        .label(format!(
            "{pct:.1}% resolved · {} · {}",
            counted(report.health.files as usize, "file"),
            counted(report.health.symbols as usize, "symbol")
        ));
        doc = doc.with(bar);
    }

    if ctx.depth == Depth::Dig {
        doc = append_dig_sections(doc, ws, report, ctx.no_cache);
    } else if ctx.depth == Depth::Full {
        doc = append_full_sections(doc, ws, report, &fix_safety_by_id);
    } else {
        doc = append_glance_sections(doc, report, &fix_safety_by_id);
    }

    let mut next = Next::new();
    match ctx.depth {
        Depth::Glance => {
            if safe_fix_count > 0 {
                next = next.step(
                    "kndo fix --dry-run",
                    format!(
                        "preview {} (Tree-sitter verified)",
                        counted(safe_fix_count, "safe fix")
                    ),
                );
            }
            if !report.findings.is_empty() {
                next = next.step("kndo check --full", "show source context and fix rationale");
            }
        }
        Depth::Full => {
            if safe_fix_count > 0 {
                next = next.step("kndo fix -i", "review and apply each fix interactively");
            }
            next = next.step(
                "kndo check --dig",
                "include stable finding IDs and resolution stats",
            );
        }
        Depth::Dig => {
            next = next.step(
                "kndo baseline",
                format!(
                    "snapshot current {} into .kndo/baseline.json",
                    counted(report.findings.len(), "finding")
                ),
            );
            if safe_fix_count > 0 {
                next = next.step(
                    "kndo fix --dry-run",
                    format!("preview {}", counted(safe_fix_count, "safe fix")),
                );
            }
        }
    }

    if !next.steps.is_empty() {
        doc = doc.with(next);
    }
    doc
}

/// Build the Surco `Doc` for `kndo check --diff` or `kndo check --baseline`.
pub fn diff_doc(
    ws: &Workspace,
    diff: &DiffReport,
    kind_label: &str,
    elapsed_ms: u128,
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
        .edge(format!("{elapsed_ms} ms"));

    let mut doc = Doc::new().with(headline);

    if diff.added.is_empty() && diff.fixed.is_empty() {
        doc = doc.with(Noted::new(Mark::Done, "no finding changes"));
    }

    if !diff.added.is_empty() {
        let rows: Vec<FindingRow> = diff
            .added
            .iter()
            .map(|f| {
                let mark = match f.severity {
                    Severity::Error => Mark::Failed,
                    Severity::Warning => Mark::Caution,
                    Severity::Info => Mark::Absent,
                };
                FindingRow::new(
                    mark,
                    finding_label(f),
                    format_subject_short(&f.subject, f.lines),
                )
                .noted(f.confidence.as_str())
            })
            .collect();
        doc = doc
            .with(Block::Heading(format!("added ({})", diff.added.len())))
            .with(FindingList::new(rows));

        if depth.reaches(Depth::Dig) {
            let mut table = Table::new(vec![
                Column::new("id", Holds::Id),
                Column::new("check", Holds::Words),
                Column::new("target", Holds::Rest),
            ]);
            for f in &diff.added {
                let mark = match f.severity {
                    Severity::Error => Mark::Failed,
                    Severity::Warning => Mark::Caution,
                    Severity::Info => Mark::Absent,
                };
                table = table.row(Row::marked(
                    mark,
                    vec![
                        Cell::toned(Tone::Muted, f.id.as_str()),
                        Cell::toned(Tone::Strong, finding_label(f)),
                        Cell::plain(format_subject_short(&f.subject, f.lines)),
                    ],
                ));
            }
            doc = doc
                .with(Block::Heading("added finding IDs".to_string()))
                .with(table);
        }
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

fn is_cycle_only_focus(only: Option<&str>, findings: &[Finding]) -> bool {
    let Some(raw) = only else {
        return false;
    };
    let parts: Vec<&str> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let targets_cycle = parts.len() == 1 && matches!(parts[0], "cycle" | "cyclic");
    targets_cycle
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

fn cycle_focus_doc(
    ctx: &CheckViewCtx<'_>,
    fix_safety_by_id: &HashMap<FindingId, FixSafety>,
    safe_fix_count: usize,
) -> Doc {
    let ws = ctx.ws;
    let findings = &ctx.report.findings;

    if findings.is_empty() {
        return Doc::new()
            .with(
                Headline::done(workspace_name(ws))
                    .fact_toned(Tone::Done, "0 import cycles")
                    .edge(format!(
                        "{} ms · {}",
                        ctx.elapsed_ms,
                        cache_label(ws, ctx.no_cache)
                    )),
            )
            .with(Noted::new(Mark::Done, "no import cycles detected"))
            .with(Next::one("kndo check", "run all diagnostic checks"));
    }

    let mut headline = Headline::failed(counted(findings.len(), "import cycle")).edge(format!(
        "{} ms · {}",
        ctx.elapsed_ms,
        cache_label(ws, ctx.no_cache)
    ));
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
        doc = append_full_sections(doc, ws, ctx.report, fix_safety_by_id);
    }
    if ctx.depth.reaches(Depth::Dig) {
        doc = append_dig_sections(doc, ws, ctx.report, ctx.no_cache);
    }

    let mut next = Next::new();
    if safe_fix_count > 0 {
        next = next.step(
            "kndo fix --only cyclic",
            "convert type-only cycle edges to `import type`",
        );
    }
    if !ctx.depth.reaches(Depth::Full) {
        next = next.step(
            "kndo check --only cyclic --full",
            "show cycle import source locations",
        );
    } else if !ctx.depth.reaches(Depth::Dig) {
        next = next.step(
            "kndo check --only cyclic --dig",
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
                format!("kndo impact {first}"),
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
    let fids: Vec<Option<kndo::FileId>> = files
        .iter()
        .map(|p| graph.file_by_path(p).map(|gf| gf.id))
        .collect();
    if fids.iter().any(Option::is_none) {
        return files.to_vec();
    }
    let ids: Vec<kndo::FileId> = fids.into_iter().flatten().collect();
    let n = ids.len();

    // Find a Hamiltonian cycle among `ids` using Load-time imports.
    fn dfs(
        cur_idx: usize,
        ids: &[kndo::FileId],
        graph: &kndo::CodeGraph,
        used: &mut [bool],
        order: &mut Vec<usize>,
    ) -> bool {
        if order.len() == ids.len() {
            let cur_fid = ids[cur_idx];
            let first_fid = ids[order[0]];
            return graph.file_imports[cur_fid.index()]
                .iter()
                .any(|&(t, timing)| t == first_fid && timing == ImportTiming::Load);
        }
        let cur_fid = ids[cur_idx];
        for (next_idx, &next_fid) in ids.iter().enumerate() {
            if used[next_idx] {
                continue;
            }
            let has_edge = graph.file_imports[cur_fid.index()]
                .iter()
                .any(|&(t, timing)| t == next_fid && timing == ImportTiming::Load);
            if has_edge {
                used[next_idx] = true;
                order.push(next_idx);
                if dfs(next_idx, ids, graph, used, order) {
                    return true;
                }
                order.pop();
                used[next_idx] = false;
            }
        }
        false
    }

    let mut used = vec![false; n];
    used[0] = true;
    let mut order = vec![0];
    if dfs(0, &ids, graph, &mut used, &mut order) {
        order.into_iter().map(|i| files[i].clone()).collect()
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
    for i in 0..cycle_files.len() {
        let from_path = &cycle_files[i];
        let to_path = &cycle_files[(i + 1) % cycle_files.len()];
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

fn append_glance_sections(
    mut doc: Doc,
    report: &Report,
    fix_safety_by_id: &HashMap<FindingId, FixSafety>,
) -> Doc {
    if report.findings.is_empty() {
        return doc.with(Noted::new(Mark::Done, "no findings reported"));
    }

    let errors: Vec<&Finding> = report
        .findings
        .iter()
        .filter(|f| f.severity == Severity::Error)
        .collect();
    let warnings: Vec<&Finding> = report
        .findings
        .iter()
        .filter(|f| f.severity == Severity::Warning)
        .collect();
    let infos: Vec<&Finding> = report
        .findings
        .iter()
        .filter(|f| f.severity == Severity::Info)
        .collect();

    if !errors.is_empty() {
        let rows = errors
            .iter()
            .map(|f| build_finding_row(f, Mark::Failed, fix_safety_by_id))
            .collect();
        doc = doc
            .with(Block::Heading("errors".to_string()))
            .with(FindingList::new(rows));
    }

    if !warnings.is_empty() {
        let rows = warnings
            .iter()
            .map(|f| build_finding_row(f, Mark::Caution, fix_safety_by_id))
            .collect();
        doc = doc
            .with(Block::Heading("warnings".to_string()))
            .with(FindingList::new(rows));
    }

    if !infos.is_empty() {
        const INFO_CAP: usize = 5;
        let rows: Vec<FindingRow> = infos
            .iter()
            .take(INFO_CAP)
            .map(|f| build_finding_row(f, Mark::Absent, fix_safety_by_id))
            .collect();
        let mut list = FindingList::new(rows);
        if infos.len() > INFO_CAP {
            let rem = infos.len() - INFO_CAP;
            list = list.more(format!(
                "{rem} more info findings (run with --full to list all with source snippets)"
            ));
        }
        doc = doc
            .with(Block::Heading(format!("info ({})", infos.len())))
            .with(list);
    }

    doc
}

fn build_finding_row(
    f: &Finding,
    mark: Mark,
    fix_safety_by_id: &HashMap<FindingId, FixSafety>,
) -> FindingRow {
    let title = format_subject_short(&f.subject, f.lines);
    let mut row = FindingRow::new(mark, finding_label(f), title);
    match fix_safety_by_id.get(&f.id).copied() {
        Some(FixSafety::Safe) => {
            row = row.badged(Mark::Done, "safe fix");
        }
        Some(FixSafety::Unsafe) => {
            row = row.noted("unsafe fix");
        }
        None => {
            if let Subject::Cycle { files } = &f.subject {
                row = row.noted(format!("{}-file cycle", files.len()));
            }
        }
    }
    row
}

fn append_full_sections(
    mut doc: Doc,
    ws: &Workspace,
    report: &Report,
    fix_safety_by_id: &HashMap<FindingId, FixSafety>,
) -> Doc {
    if report.findings.is_empty() {
        return doc.with(Noted::new(Mark::Done, "no findings reported"));
    }

    let mut source_cache: HashMap<ProjectPath, String> = HashMap::new();
    let mut info_rows: Vec<FindingRow> = Vec::new();

    for f in &report.findings {
        let sev = match f.severity {
            Severity::Error => SurcoSeverity::Error,
            Severity::Warning => SurcoSeverity::Warning,
            Severity::Info => {
                // `surco_core::components::Severity` only has Error/Warning; preserve Info
                // findings accurately in a full untruncated `FindingList` section below.
                info_rows.push(build_finding_row(f, Mark::Absent, fix_safety_by_id));
                continue;
            }
        };

        let prob = build_problem(
            ws,
            f,
            sev,
            fix_safety_by_id.get(&f.id).copied(),
            &mut source_cache,
        );
        doc = doc.with(prob);
    }

    if !info_rows.is_empty() {
        doc = doc
            .with(Block::Heading(format!("info ({})", info_rows.len())))
            .with(FindingList::new(info_rows));
    }

    doc
}

fn append_dig_sections(mut doc: Doc, ws: &Workspace, report: &Report, no_cache: bool) -> Doc {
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
    let decided_val = format!("{pct:.1}% ({} unread spans)", r.unread_spans);

    let meta = Labelled::new()
        .row(Line::new().push(Tone::Muted, "files"), Some(files_val))
        .row(Line::new().push(Tone::Muted, "packs"), Some(packs_val))
        .row(Line::new().push(Tone::Muted, "references"), Some(refs_val))
        .row(Line::new().push(Tone::Muted, "decided"), Some(decided_val));

    doc = doc
        .with(Block::Heading("graph & resolution".to_string()))
        .with(meta);

    if report.findings.is_empty() {
        return doc.with(Noted::new(Mark::Done, "no findings reported"));
    }

    let mut table = Table::new(vec![
        Column::new("id", Holds::Id),
        Column::new("check", Holds::Words),
        Column::new("confidence", Holds::Words),
        Column::new("target", Holds::Rest),
    ]);

    for f in &report.findings {
        let mark = match f.severity {
            Severity::Error => Mark::Failed,
            Severity::Warning => Mark::Caution,
            Severity::Info => Mark::Absent,
        };
        table = table.row(Row::marked(
            mark,
            vec![
                Cell::toned(Tone::Muted, f.id.as_str()),
                Cell::toned(Tone::Strong, finding_label(f)),
                Cell::plain(f.confidence.as_str()),
                Cell::plain(format_subject_short(&f.subject, f.lines)),
            ],
        ));
    }

    doc.with(Block::Heading(
        "findings (stable IDs for baseline & inline suppression)".to_string(),
    ))
    .with(table)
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
            let gf = ws.graph().file_by_path(path)?;
            let mut seen = 0u32;
            let mut matched_span: Option<Span> = None;
            for (i, sym) in gf.ir.symbols.iter().enumerate() {
                if sym.name != name.as_str() {
                    continue;
                }
                let sid = SymbolId::new(gf.id, DeclIdx(i as u32));
                let sym_owner = ws
                    .graph()
                    .symbol_owner(sid)
                    .map(|o| ws.graph().symbol(o).name.as_str());
                if sym_owner != owner.as_deref() {
                    continue;
                }
                if seen == *nth {
                    matched_span = Some(sym.name_span);
                    break;
                }
                seen += 1;
            }
            if let Some(span) = matched_span {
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

fn saturate_u32(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}
