use crate::{DiffReport, EdgeView, Health, ImpactResult, NodeDescription, Report, SearchHit};
use std::fmt::Write;

/// Compact, token-thrifty rendering shared by CLI (terminal) and MCP.
pub fn render_report_compact(report: &Report) -> String {
    let mut out = String::new();
    let r = &report.health.resolution;
    let pct = r.decided_ratio() * 100.0;
    let _ = writeln!(
        out,
        "kndo: {} findings ({} suppressed) | {} files, {} symbols | resolution {:.1}% ({} project, {} external, {} ambiguous, {} locals discarded)",
        report.findings.len(),
        report.suppressed,
        report.health.files,
        report.health.symbols,
        pct,
        r.resolved_project,
        r.resolved_external,
        r.ambiguous,
        r.locals_discarded,
    );
    for f in &report.findings {
        let loc = match f.lines {
            Some(l) => format!("{}:{}", f.subject.render(), l.start),
            None => f.subject.render(),
        };
        let _ = writeln!(
            out,
            "  [{} {} {}] {} — {}",
            f.severity.as_str(),
            f.check.as_str(),
            f.id.as_str(),
            loc,
            f.message
        );
    }
    out
}

pub fn render_health_compact(h: &Health) -> String {
    let r = &h.resolution;
    format!(
        "files: {}\nsymbols: {}\nunused_files: {}\nunused_symbols: {}\ncycles: {}\nresolution_decided: {:.1}% (project={}, external={}, ambiguous={}, locals_discarded={}, unread_spans={})\n",
        h.files,
        h.symbols,
        h.unused_files,
        h.unused_symbols,
        h.cycles,
        r.decided_ratio() * 100.0,
        r.resolved_project,
        r.resolved_external,
        r.ambiguous,
        r.locals_discarded,
        r.unread_spans,
    )
}

pub fn render_diff_compact(diff: &DiffReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "diff: +{} added, -{} fixed, {} unchanged",
        diff.added.len(),
        diff.fixed.len(),
        diff.unchanged
    );
    for f in &diff.added {
        let _ = writeln!(
            out,
            "  + [{} {}] {} — {}",
            f.check.as_str(),
            f.id.as_str(),
            f.subject.render(),
            f.message
        );
    }
    for id in &diff.fixed {
        let _ = writeln!(out, "  - fixed {}", id.as_str());
    }
    out
}

pub fn render_hits_compact(hits: &[SearchHit]) -> String {
    let mut out = String::new();
    for h in hits {
        match h.lines {
            Some(l) => {
                let _ = writeln!(out, "{} ({}, L{}-{})", h.selector, h.kind, l.start, l.end);
            }
            None => {
                let _ = writeln!(out, "{} ({})", h.selector, h.kind);
            }
        }
    }
    if out.is_empty() {
        out.push_str("(no matches)\n");
    }
    out
}

pub fn render_description_compact(d: &NodeDescription) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{} ({})", d.selector, d.kind);
    if let Some(vis) = d.visibility {
        let _ = writeln!(out, "  visibility: {}", vis.as_str());
    }
    if let Some(l) = d.lines {
        let _ = writeln!(out, "  lines: {}-{}", l.start, l.end);
    }
    let _ = writeln!(
        out,
        "  uses: {}, used_by: {}",
        d.uses_count, d.used_by_count
    );
    if !d.supertypes.is_empty() {
        let _ = writeln!(out, "  supertypes: {}", d.supertypes.join(", "));
    }
    if !d.members.is_empty() {
        let _ = writeln!(out, "  members ({}):", d.members.len());
        for m in &d.members {
            let _ = writeln!(out, "    - {m}");
        }
    }
    out
}

pub fn render_edges_compact(edges: &[EdgeView]) -> String {
    let mut out = String::new();
    for e in edges {
        let _ = writeln!(out, "{} -> {} (L{})", e.from, e.to, e.line);
    }
    if out.is_empty() {
        out.push_str("(none)\n");
    }
    out
}

pub fn render_impact_compact(impact: &ImpactResult) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "impact of {}: {} files, {} symbols",
        impact.root,
        impact.affected_files.len(),
        impact.affected_symbols.len()
    );
    for f in &impact.affected_files {
        let _ = writeln!(out, "  file: {f}");
    }
    for s in &impact.affected_symbols {
        let _ = writeln!(out, "  symbol: {s}");
    }
    out
}

pub fn render_fix_outcome_compact(outcome: &kndo_model::FixOutcome) -> String {
    let mut out = String::new();
    let verb = if outcome.dry_run {
        "planned (dry-run)"
    } else {
        "applied"
    };
    let _ = writeln!(
        out,
        "kndo fix: {} {verb}, {} skipped | {} files modified, {} files deleted (iterations: {})",
        outcome.applied.len(),
        outcome.skipped.len(),
        outcome.files_modified.len(),
        outcome.files_deleted.len(),
        outcome.iterations,
    );
    for f in &outcome.applied {
        let _ = writeln!(
            out,
            "  [{} {} {}] {}",
            f.safety.as_str(),
            f.check.as_str(),
            f.finding_id.as_str(),
            f.title
        );
    }
    for s in &outcome.skipped {
        let _ = writeln!(
            out,
            "  [skipped {}] {} — {}",
            s.finding_id.as_str(),
            s.title,
            s.reason
        );
    }
    if !outcome.unified_diff.is_empty() {
        out.push('\n');
        out.push_str(&outcome.unified_diff);
    }
    out
}
