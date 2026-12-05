use crate::rule_packs::{LoadedLocalPack, PackInspect, PackSummary, count_pack_rules};
use crate::{
    Check, DetectKeyword, DetectSpec, DiffReport, EdgeView, Finding, Health, ImpactResult,
    NodeDescription, Report, RulePack, SearchHit, Severity, Subject,
};
use serde_json::{Value, json};
use std::collections::HashSet;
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
    if report.health.found_no_entry() {
        out.push_str(
            "kndo found no entry point, so only code nothing refers to is reported unused\n",
        );
    }
    for f in &report.findings {
        let loc = match f.lines {
            Some(l) => format!("{}:{}", f.subject.render(), l.start),
            None => f.subject.render(),
        };
        let check_label = match &f.rule_id {
            Some(rid) => format!("{}/{rid}", f.check.as_str()),
            None => f.check.as_str().to_string(),
        };
        let _ = writeln!(
            out,
            "  [{} {} {}] {} — {}",
            f.severity.as_str(),
            check_label,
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
        "files: {}\nsymbols: {}\nlive_files: {}\nunused_files: {}\nunused_symbols: {}\ncycles: {}\nresolution_decided: {:.1}% (project={}, external={}, ambiguous={}, locals_discarded={}, unread_spans={})\n",
        h.files,
        h.symbols,
        h.live_files,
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
        let check_label = match &f.rule_id {
            Some(rid) => format!("{}/{rid}", f.check.as_str()),
            None => f.check.as_str().to_string(),
        };
        let _ = writeln!(
            out,
            "  + [{} {}] {} — {}",
            check_label,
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
        "kndo fix: {} {verb}, {} skipped | {} files modified, {} files deleted",
        outcome.applied.len(),
        outcome.skipped.len(),
        outcome.files_modified.len(),
        outcome.files_deleted.len(),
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
    for c in &outcome.covered {
        let _ = writeln!(
            out,
            "  [covered {}] {} — {}",
            c.finding_id.as_str(),
            c.title,
            c.reason
        );
    }
    if !outcome.unified_diff.is_empty() {
        out.push('\n');
        out.push_str(&outcome.unified_diff);
    }
    out
}

const SARIF_SCHEMA: &str = "https://json.schemastore.org/sarif-2.1.0.json";
const SARIF_VERSION: &str = "2.1.0";

/// Render a full `Report` as SARIF v2.1.0 JSON.
pub fn render_report_sarif(report: &Report) -> String {
    render_sarif_runs(&report.findings, Some(report.suppressed), None)
}

/// Render a `DiffReport` (from `--diff` or `--baseline`) as SARIF v2.1.0 JSON,
/// tagging every emitted finding with `baselineState: "new"`.
pub fn render_diff_sarif(diff: &DiffReport) -> String {
    render_sarif_runs(&diff.added, None, Some("new"))
}

fn sarif_rule_id(f: &Finding) -> String {
    match &f.rule_id {
        Some(rid) => format!("{}/{rid}", f.check.as_str()),
        None => f.check.as_str().to_string(),
    }
}

fn sarif_level(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "note",
    }
}

fn check_short_description(check: Check) -> &'static str {
    match check {
        Check::Unused => "Unused file or symbol unreachable from entrypoints",
        Check::InternalOnly => "Exported symbol referenced only within its declaring file",
        Check::TestOnly => "Production code reachable only from test entrypoints",
        Check::Cyclic => "Load-time import cycle between files",
        Check::UnusedDependency => "Declared dependency not imported or invoked by workspace",
        Check::UndeclaredDependency => "Imported external package missing from manifest",
        Check::UnresolvedImport => "Import specifier could not be resolved",
        Check::VersionSkew => "Dependency pinned to conflicting versions across workspace units",
        Check::Duplicate => "Structurally identical callable implementation",
        Check::PrivateTypeLeak => "Public API signature exposes a private type",
        Check::Untested => "Live production callable with zero test coverage",
        Check::Crap => "Live callable exceeding CRAP complexity-risk threshold",
        Check::Boundary => "Architectural boundary rule violation",
        Check::Metric => "Code graph metric threshold exceeded",
        Check::Pattern => "Declarative pattern assertion violation",
    }
}

fn render_sarif_runs(
    findings: &[Finding],
    suppressed: Option<u64>,
    baseline_state: Option<&str>,
) -> String {
    let mut seen_rules: HashSet<String> = HashSet::new();
    let mut rules: Vec<Value> = Vec::new();
    let mut results: Vec<Value> = Vec::with_capacity(findings.len());

    for f in findings {
        let rid = sarif_rule_id(f);
        if seen_rules.insert(rid.clone()) {
            let mut rule_props = serde_json::Map::new();
            rule_props.insert("check".into(), json!(f.check.as_str()));
            if let Some(ref custom_rid) = f.rule_id {
                rule_props.insert("rule_id".into(), json!(custom_rid.as_str()));
            }
            if let Some(ref pack) = f.pack {
                rule_props.insert("pack".into(), json!(pack.as_str()));
            }
            let short_desc = match &f.rule_id {
                Some(custom_rid) => {
                    format!("{} ({custom_rid})", check_short_description(f.check))
                }
                None => check_short_description(f.check).to_string(),
            };
            rules.push(json!({
                "id": rid,
                "shortDescription": { "text": short_desc },
                "properties": rule_props,
            }));
        }

        let locations = match f.subject.path() {
            Some(path) => {
                let mut phys = serde_json::Map::new();
                phys.insert("artifactLocation".into(), json!({ "uri": path.as_str() }));
                if let Some(lines) = f.lines {
                    let start = lines.start.max(1);
                    let end = lines.end.max(start);
                    phys.insert(
                        "region".into(),
                        json!({
                            "startLine": start,
                            "endLine": end,
                        }),
                    );
                }
                json!([{ "physicalLocation": phys }])
            }
            None => {
                let kind = match &f.subject {
                    Subject::Dependency { .. } => "dependency",
                    Subject::Unit { .. } => "unit",
                    Subject::Repo => "repository",
                    _ => "symbol",
                };
                json!([{
                    "logicalLocations": [{
                        "name": f.subject.render(),
                        "kind": kind,
                    }]
                }])
            }
        };

        let mut res_props = serde_json::Map::new();
        res_props.insert("check".into(), json!(f.check.as_str()));
        res_props.insert("confidence".into(), json!(f.confidence.as_str()));
        if let Some(ref custom_rid) = f.rule_id {
            res_props.insert("ruleId".into(), json!(custom_rid.as_str()));
        }
        if let Some(ref pack) = f.pack {
            res_props.insert("pack".into(), json!(pack.as_str()));
        }

        let mut result_obj = serde_json::Map::new();
        result_obj.insert("ruleId".into(), json!(rid));
        result_obj.insert("level".into(), json!(sarif_level(f.severity)));
        result_obj.insert("message".into(), json!({ "text": f.message }));
        result_obj.insert("fingerprints".into(), json!({ "kndo/v1": f.id.as_str() }));
        result_obj.insert("locations".into(), locations);
        if let Subject::Cycle { files } = &f.subject
            && files.len() > 1
        {
            let related: Vec<Value> = files
                .iter()
                .enumerate()
                .skip(1)
                .map(|(idx, p)| {
                    json!({
                        "id": idx,
                        "physicalLocation": {
                            "artifactLocation": { "uri": p.as_str() }
                        }
                    })
                })
                .collect();
            result_obj.insert("relatedLocations".into(), json!(related));
        }
        if let Some(state) = baseline_state {
            result_obj.insert("baselineState".into(), json!(state));
        }
        result_obj.insert("properties".into(), Value::Object(res_props));

        results.push(Value::Object(result_obj));
    }

    let mut invocation = serde_json::Map::new();
    invocation.insert("executionSuccessful".into(), json!(true));
    if let Some(count) = suppressed {
        invocation.insert("properties".into(), json!({ "suppressedCount": count }));
    }

    let sarif = json!({
        "$schema": SARIF_SCHEMA,
        "version": SARIF_VERSION,
        "runs": [{
            "tool": {
                "driver": {
                    "name": "kndo",
                    "version": env!("CARGO_PKG_VERSION"),
                    "rules": rules,
                }
            },
            "results": results,
            "invocations": [Value::Object(invocation)],
        }]
    });

    serde_json::to_string_pretty(&sarif).unwrap_or_default()
}

/// Render the built-in and local `.kndo/packs/*.toml` catalog as compact text.
pub fn render_pack_catalog_text(
    catalog: &[PackSummary],
    local_packs: &[LoadedLocalPack],
    detected: &HashSet<String>,
    active: &HashSet<String>,
    only_detected: bool,
) -> String {
    let mut out = String::new();
    let local_entries: Vec<&LoadedLocalPack> = local_packs
        .iter()
        .filter(|lp| {
            lp.path
                .as_ref()
                .is_some_and(|p| p.as_str().starts_with(".kndo/packs/"))
        })
        .collect();

    if !only_detected && !local_entries.is_empty() {
        for lp in &local_entries {
            let id = lp.pack.pack.id.as_str();
            let eco = lp.pack.pack.ecosystem.as_deref().unwrap_or("generic");
            let rules = count_pack_rules(&lp.pack);
            let active_tag = if active.contains(&id.to_ascii_lowercase()) {
                " [active]"
            } else {
                ""
            };
            let path_label = lp.path.as_ref().map(|p| p.as_str()).unwrap_or("local");
            let desc = lp.pack.pack.description.as_deref().unwrap_or("");
            let _ = writeln!(
                out,
                "{:<16} {:<10} {:<8} {:>2} rules [local]{} ({}) — {}",
                id, "local", eco, rules, active_tag, path_label, desc
            );
        }
    }

    let mut matched_builtin = 0usize;
    for p in catalog {
        let is_detected = detected.contains(p.id.as_str());
        if only_detected && !is_detected {
            continue;
        }
        matched_builtin += 1;
        let is_active = active.contains(&p.id.to_ascii_lowercase());
        let mut tags = String::new();
        if is_detected {
            tags.push_str(" [detected]");
        }
        if is_active {
            tags.push_str(" [active]");
        }
        let ext = if p.extends.is_empty() {
            String::new()
        } else {
            format!(" (extends: {})", p.extends.join(", "))
        };
        let _ = writeln!(
            out,
            "{:<16} {:<16} {:<8} {:>2} rules{}{} — {}",
            p.id,
            p.category,
            p.ecosystem.as_deref().unwrap_or("generic"),
            p.rule_count,
            tags,
            ext,
            p.description.as_deref().unwrap_or("")
        );
    }

    if matched_builtin == 0 && (only_detected || local_entries.is_empty()) {
        out.push_str("no matching packs\n");
    }
    out
}

/// Render the built-in and local `.kndo/packs/*.toml` catalog as structured JSON.
pub fn render_pack_catalog_json(
    catalog: &[PackSummary],
    local_packs: &[LoadedLocalPack],
    detected: &HashSet<String>,
    active: &HashSet<String>,
    only_detected: bool,
) -> Value {
    let mut payload: Vec<Value> = Vec::new();
    if !only_detected {
        for lp in local_packs {
            let Some(ref p) = lp.path else {
                continue;
            };
            if !p.as_str().starts_with(".kndo/packs/") {
                continue;
            }
            let id = lp.pack.pack.id.as_str();
            let extends: Vec<&str> = lp
                .pack
                .pack
                .extends
                .iter()
                .map(|e| match e {
                    kndo_model::PackExtend::Id(s) => s.as_str(),
                    kndo_model::PackExtend::Filtered { target, .. } => target.as_str(),
                })
                .collect();
            payload.push(json!({
                "id": id,
                "category": "local",
                "origin": "local",
                "path": p.as_str(),
                "ecosystem": lp.pack.pack.ecosystem.as_deref().unwrap_or("generic"),
                "extends": extends,
                "rules": count_pack_rules(&lp.pack),
                "detected": false,
                "active": active.contains(&id.to_ascii_lowercase()),
                "description": lp.pack.pack.description.as_deref().unwrap_or(""),
            }));
        }
    }
    for p in catalog {
        let is_detected = detected.contains(p.id.as_str());
        if only_detected && !is_detected {
            continue;
        }
        payload.push(json!({
            "id": p.id,
            "category": p.category,
            "origin": "builtin",
            "path": p.rel_path,
            "ecosystem": p.ecosystem.as_deref().unwrap_or("generic"),
            "extends": p.extends,
            "rules": p.rule_count,
            "detected": is_detected,
            "active": active.contains(&p.id.to_ascii_lowercase()),
            "description": p.description.as_deref().unwrap_or(""),
        }));
    }
    Value::Array(payload)
}

/// Render a pack's `[pack.detect]` spec as one line (`any_dependencies=next & ...`).
pub fn format_detect_spec(detect: Option<&DetectSpec>) -> String {
    match detect {
        None => "none".to_string(),
        Some(DetectSpec::Keyword(DetectKeyword::Always)) => "always".to_string(),
        Some(DetectSpec::Keyword(DetectKeyword::FromExtends)) => "from-extends".to_string(),
        Some(DetectSpec::Predicates(p)) => {
            let mut parts = Vec::new();
            if !p.any_ecosystems.is_empty() {
                parts.push(format!("any_ecosystems={}", p.any_ecosystems.join(",")));
            }
            if !p.any_dependencies.is_empty() {
                parts.push(format!("any_dependencies={}", p.any_dependencies.join(",")));
            }
            if !p.all_dependencies.is_empty() {
                parts.push(format!("all_dependencies={}", p.all_dependencies.join(",")));
            }
            if !p.any_files.is_empty() {
                parts.push(format!("any_files={}", p.any_files.join(",")));
            }
            if !p.any_imports.is_empty() {
                parts.push(format!("any_imports={}", p.any_imports.join(",")));
            }
            if !p.any_markers.is_empty() {
                parts.push(format!("any_markers={}", p.any_markers.join(",")));
            }
            if parts.is_empty() {
                "empty predicates".to_string()
            } else {
                parts.join(" & ")
            }
        }
    }
}

struct PackSummaryCounts {
    workspace_entries: usize,
    runtime_entries: usize,
    files: usize,
    configs: usize,
    implied_deps: usize,
    liveness: usize,
    boundaries: usize,
    metrics: usize,
    patterns: usize,
    overrides: usize,
}

fn summarize_resolved_packs(packs: &[RulePack]) -> PackSummaryCounts {
    let mut c = PackSummaryCounts {
        workspace_entries: 0,
        runtime_entries: 0,
        files: 0,
        configs: 0,
        implied_deps: 0,
        liveness: 0,
        boundaries: 0,
        metrics: 0,
        patterns: 0,
        overrides: 0,
    };
    for p in packs {
        c.workspace_entries += p.workspace.config_files.len()
            + p.workspace.member_paths.len()
            + usize::from(p.workspace.dep_policy.is_some())
            + p.workspace.ignore_dirs.len()
            + p.workspace.entry_globs.len()
            + p.workspace.subpackage_kinds.len();
        c.runtime_entries += p.runtime.builtin_types.len()
            + p.runtime.builtin_values.len()
            + p.runtime.stdlib_modules.len()
            + p.runtime.stdlib_prefixes.len()
            + p.runtime.universal_members.len()
            + p.runtime.ignore_dirs.len();
        c.files += p.files.len();
        c.configs += p.configs.len();
        c.implied_deps += p.implied_deps.len();
        c.liveness += p.liveness.len();
        c.boundaries += p.boundaries.len();
        c.metrics += p.metrics.len();
        c.patterns += p.patterns.len();
        c.overrides += p.overrides.disable_checks.len()
            + p.overrides.disable_rules.len()
            + p.overrides.severity.len()
            + p.overrides.exempt_paths.len()
            + p.overrides.exempt_symbols.len();
    }
    c
}

/// Render a `PackInspect` payload (DAG inheritance chain, origin, and rules summary) as text.
pub fn render_pack_inspect_text(inspect: &PackInspect) -> String {
    let mut out = String::new();
    let eco = inspect.pack.pack.ecosystem.as_deref().unwrap_or("generic");
    let cat = inspect.category.as_deref().unwrap_or("general");
    let _ = writeln!(
        out,
        "pack: {} (origin={}, category={}, ecosystem={})",
        inspect.id, inspect.source_kind, cat, eco
    );
    if let Some(ref name) = inspect.pack.pack.name {
        let _ = writeln!(out, "name: {name}");
    }
    if let Some(ref rel) = inspect.rel_path {
        let _ = writeln!(out, "path: {rel}");
    }
    if let Some(ref desc) = inspect.pack.pack.description {
        let _ = writeln!(out, "description: {desc}");
    }
    let _ = writeln!(
        out,
        "detect: {}",
        format_detect_spec(inspect.pack.pack.detect.as_ref())
    );
    let chain = if inspect.extends_chain.is_empty() {
        inspect.id.to_string()
    } else {
        inspect
            .extends_chain
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(" -> ")
    };
    let _ = writeln!(out, "extends_chain: {chain}");
    if !inspect.pack.pack.only.is_empty() {
        let _ = writeln!(out, "only: {}", inspect.pack.pack.only.join(", "));
    }
    if !inspect.pack.pack.disable.is_empty() {
        let _ = writeln!(out, "disable: {}", inspect.pack.pack.disable.join(", "));
    }

    let s = summarize_resolved_packs(&inspect.resolved_packs);
    let _ = writeln!(
        out,
        "knowledge: workspace={}, runtime={}, files={}, configs={}, implied_deps={}, liveness={}",
        s.workspace_entries, s.runtime_entries, s.files, s.configs, s.implied_deps, s.liveness
    );
    let _ = writeln!(
        out,
        "assertions: boundaries={}, metrics={}, patterns={}",
        s.boundaries, s.metrics, s.patterns
    );
    let _ = writeln!(out, "overrides: {}", s.overrides);

    for rp in &inspect.resolved_packs {
        let pid = if rp.pack.id.is_empty() {
            inspect.id.as_str()
        } else {
            rp.pack.id.as_str()
        };
        for r in &rp.files {
            let id = r.id.as_deref().unwrap_or("-");
            let _ = writeln!(out, "  [file {pid}:{id}] pattern={}", r.pattern);
        }
        for r in &rp.configs {
            let id = r.id.as_deref().unwrap_or("-");
            let _ = writeln!(out, "  [config {pid}:{id}] files={}", r.files.join(","));
        }
        for r in &rp.implied_deps {
            let id = r.id.as_deref().unwrap_or("-");
            let _ = writeln!(
                out,
                "  [implied-dep {pid}:{id}] implies={}",
                r.implies.join(",")
            );
        }
        for r in &rp.liveness {
            let _ = writeln!(out, "  [liveness {pid}:{}]", r.id);
        }
        for r in &rp.boundaries {
            let _ = writeln!(
                out,
                "  [boundary {pid}:{}] severity={}",
                r.id,
                r.severity.as_str()
            );
        }
        for r in &rp.metrics {
            let _ = writeln!(
                out,
                "  [metric {pid}:{}] severity={}, max={}",
                r.id,
                r.severity.as_str(),
                r.max
            );
        }
        for r in &rp.patterns {
            let _ = writeln!(
                out,
                "  [pattern {pid}:{}] severity={}",
                r.id,
                r.severity.as_str()
            );
        }
    }
    out
}

/// Render a `PackInspect` payload as structured JSON (including summary counts).
pub fn render_pack_inspect_json(inspect: &PackInspect) -> Value {
    let s = summarize_resolved_packs(&inspect.resolved_packs);
    json!({
        "id": inspect.id,
        "category": inspect.category,
        "rel_path": inspect.rel_path,
        "source_kind": inspect.source_kind,
        "extends_chain": inspect.extends_chain,
        "summary": {
            "knowledge": {
                "workspace": s.workspace_entries,
                "runtime": s.runtime_entries,
                "files": s.files,
                "configs": s.configs,
                "implied_deps": s.implied_deps,
                "liveness": s.liveness,
            },
            "assertions": {
                "boundaries": s.boundaries,
                "metrics": s.metrics,
                "patterns": s.patterns,
            },
            "overrides": s.overrides,
        },
        "pack": inspect.pack,
        "resolved_packs": inspect.resolved_packs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kndo_model::{Confidence, LineSpan, ProjectPath, ResolutionStats};
    use smol_str::SmolStr;
    use std::collections::BTreeMap;

    /// The compact report says when kndo found no entry point, and only
    /// then; the compact health gives the count either way.
    #[test]
    fn compact_output_says_when_kndo_found_no_entry_point() {
        let said = "kndo found no entry point, so only code nothing refers to is reported unused";
        let report = |live_files| Report {
            findings: Vec::new(),
            suppressed: 0,
            counts: BTreeMap::new(),
            health: Health {
                files: 2,
                live_files,
                ..Health::default()
            },
        };
        assert!(render_report_compact(&report(0)).contains(said));
        assert!(!render_report_compact(&report(2)).contains(said));
        assert!(render_health_compact(&report(0).health).contains("\nlive_files: 0\n"));
    }

    /// A health saved before `live_files` existed still reads, as zero.
    #[test]
    fn a_health_without_live_files_still_reads() {
        let mut json = serde_json::to_value(Health::default()).unwrap();
        json.as_object_mut().unwrap().remove("live_files");
        let health: Health = serde_json::from_value(json).unwrap();
        assert_eq!(health.live_files, 0);
    }

    #[test]
    fn sarif_report_and_diff_conform_to_v2_1_0() {
        let mut f_boundary = Finding::for_rule(
            Check::Boundary,
            "no-ui-to-db",
            Some(SmolStr::new_static("arch")),
            Severity::Error,
            Confidence::Certain,
            Subject::Import {
                path: ProjectPath::new("src/ui/view.ts"),
                specifier: SmolStr::new_static("../db/repo"),
            },
            Some(LineSpan { start: 2, end: 2 }),
            "UI must not import DB",
        );
        f_boundary.pack = Some(SmolStr::new_static("arch"));

        let f_cycle = Finding::new(
            Check::Cyclic,
            Severity::Warning,
            Confidence::Probable,
            Subject::Cycle {
                files: vec![ProjectPath::new("src/a.ts"), ProjectPath::new("src/b.ts")],
            },
            None,
            "import cycle a -> b -> a",
        );

        let f_dep = Finding::new(
            Check::UnusedDependency,
            Severity::Info,
            Confidence::Possible,
            Subject::Dependency {
                unit: SmolStr::new_static("web"),
                package: SmolStr::new_static("left-pad"),
            },
            None,
            "unused dependency left-pad",
        );

        let report = Report {
            findings: vec![f_boundary.clone(), f_cycle, f_dep],
            suppressed: 3,
            counts: BTreeMap::new(),
            health: Health {
                files: 4,
                symbols: 10,
                live_files: 4,
                unused_files: 0,
                unused_symbols: 0,
                cycles: 1,
                resolution: ResolutionStats::default(),
            },
        };

        let sarif_str = render_report_sarif(&report);
        let parsed: Value = serde_json::from_str(&sarif_str).unwrap();
        assert_eq!(parsed["version"], "2.1.0");
        assert_eq!(
            parsed["$schema"],
            "https://json.schemastore.org/sarif-2.1.0.json"
        );
        let run = &parsed["runs"][0];
        assert_eq!(run["tool"]["driver"]["name"], "kndo");
        assert_eq!(run["tool"]["driver"]["rules"].as_array().unwrap().len(), 3);
        assert_eq!(run["invocations"][0]["properties"]["suppressedCount"], 3);

        let results = run["results"].as_array().unwrap();
        assert_eq!(results[0]["ruleId"], "boundary/no-ui-to-db");
        assert_eq!(results[0]["level"], "error");
        assert_eq!(
            results[0]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "src/ui/view.ts"
        );
        assert_eq!(
            results[0]["locations"][0]["physicalLocation"]["region"]["startLine"],
            2
        );
        assert_eq!(results[0]["properties"]["pack"], "arch");
        assert_eq!(results[0]["properties"]["ruleId"], "no-ui-to-db");
        assert_eq!(results[0]["properties"]["confidence"], "certain");

        assert_eq!(results[1]["ruleId"], "cyclic");
        assert_eq!(results[1]["level"], "warning");
        assert_eq!(
            results[1]["relatedLocations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "src/b.ts"
        );

        assert_eq!(results[2]["ruleId"], "unused-dependency");
        assert_eq!(results[2]["level"], "note");
        assert_eq!(
            results[2]["locations"][0]["logicalLocations"][0]["kind"],
            "dependency"
        );

        let diff = DiffReport {
            added: vec![f_boundary],
            fixed: Vec::new(),
            unchanged: 1,
        };
        let diff_sarif: Value = serde_json::from_str(&render_diff_sarif(&diff)).unwrap();
        assert_eq!(diff_sarif["runs"][0]["results"][0]["baselineState"], "new");
    }
}
