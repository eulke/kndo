//! Surco `Doc` views for `init`, `packs`, `baseline`, `find`, `describe`, `uses`, `used-by`.

use crate::views::counted;
use kndo::format::format_detect_spec;
use kndo::rule_packs::{self, LoadedLocalPack, PackInspect, PackSummary};
use kndo::{EdgeView, NodeDescription, SearchHit};
use std::collections::HashSet;
use std::path::Path;
use surco_core::components::{
    Cell, Check as SurcoCheck, Checklist, Column, Fields, Found, Headline, Holds, Labelled, Marked,
    Next, Noted, Row, Table,
};
use surco_core::{Block, Depth, Doc, Line, Mark};
use surco_tokens::Tone;

/// Build the Surco `Doc` for `kndo init`, explaining each detected pack by its `[pack.detect]` spec.
pub fn init_doc(detected: &[&str], dry_run: bool, depth: Depth) -> Doc {
    let headline = Headline::done("kndo.toml").fact(if dry_run {
        "preview from detected project signals"
    } else {
        "created from detected project signals"
    });

    let catalog = rule_packs::catalog();
    let detected_set: HashSet<&str> = detected.iter().copied().collect();
    let active_ecosystems: HashSet<&str> = catalog
        .iter()
        .filter(|p| detected_set.contains(p.id.as_str()))
        .filter_map(|p| p.ecosystem.as_deref())
        .collect();

    let mut checks = Vec::new();
    for id in detected {
        let reason = rule_packs::entry_by_id(id)
            .map(|e| {
                format!(
                    "detect: {}",
                    format_detect_spec(e.pack.pack.detect.as_ref())
                )
            })
            .unwrap_or_default();
        checks.push(SurcoCheck::new(Found::Holds, *id, reason));
    }

    let undetected_limit = if depth.reaches(Depth::Full) {
        usize::MAX
    } else {
        3
    };
    let undetected = catalog
        .iter()
        .filter(|p| !detected_set.contains(p.id.as_str()))
        .filter(|p| {
            active_ecosystems.is_empty()
                || p.ecosystem
                    .as_deref()
                    .is_some_and(|eco| active_ecosystems.contains(eco))
        })
        .take(undetected_limit);
    for p in undetected {
        checks.push(SurcoCheck::new(
            Found::NotApplicable,
            p.id.as_str(),
            "not detected (enable later in kndo.toml)",
        ));
    }

    let mut checklist = Checklist::default();
    checklist.extend(checks);

    let first_gloss = if detected.is_empty() {
        "run analysis with default configuration".to_string()
    } else {
        format!(
            "run first analysis with {}",
            counted(detected.len(), "detected pack")
        )
    };

    let next = Next::new().step("kndo check", first_gloss).step(
        "kndo packs",
        format!(
            "browse all {} built-in rule packs",
            rule_packs::all_builtin_packs().len()
        ),
    );

    Doc::new()
        .with(headline)
        .with(Block::Heading("detected rule packs".to_string()))
        .with(checklist)
        .with(next)
}

/// Inputs for the `kndo packs` view: built-in catalog, local packs, and per-pack state.
pub struct PacksViewCtx<'a> {
    pub catalog: &'a [PackSummary],
    pub local_packs: &'a [LoadedLocalPack],
    pub detected: &'a HashSet<String>,
    pub active: &'a HashSet<String>,
    pub only_detected: bool,
    pub depth: Depth,
}

struct PackRow<'a> {
    id: &'a str,
    local: bool,
    ecosystem: &'a str,
    rules: usize,
    description: &'a str,
    extends: Vec<&'a str>,
    detected: bool,
    active: bool,
}

/// Build the Surco `Doc` for `kndo packs`: local `.kndo/packs/*.toml` packs, then built-in packs.
pub fn packs_doc(ctx: PacksViewCtx<'_>) -> Doc {
    let mut rows: Vec<PackRow<'_>> = Vec::new();
    if !ctx.only_detected {
        for lp in ctx.local_packs {
            let Some(path) = lp.path.as_ref() else {
                continue;
            };
            if !path.as_str().starts_with(".kndo/packs/") {
                continue;
            }
            let pack = &lp.pack.pack;
            rows.push(PackRow {
                id: pack.id.as_str(),
                local: true,
                ecosystem: pack.ecosystem.as_deref().unwrap_or("generic"),
                rules: rule_packs::count_pack_rules(&lp.pack),
                description: pack.description.as_deref().unwrap_or(""),
                extends: pack.extends.iter().map(extend_target).collect(),
                detected: false,
                active: ctx.active.contains(&pack.id.to_ascii_lowercase()),
            });
        }
    }
    for p in ctx.catalog {
        let detected = ctx.detected.contains(p.id.as_str());
        if ctx.only_detected && !detected {
            continue;
        }
        rows.push(PackRow {
            id: p.id.as_str(),
            local: false,
            ecosystem: p.ecosystem.as_deref().unwrap_or("generic"),
            rules: p.rule_count,
            description: p.description.as_deref().unwrap_or(""),
            extends: p.extends.iter().map(|e| e.as_str()).collect(),
            detected,
            active: ctx.active.contains(&p.id.to_ascii_lowercase()),
        });
    }

    let detected_count = rows.iter().filter(|r| r.detected).count();
    let active_count = rows.iter().filter(|r| r.active).count();
    let headline = Headline::done(counted(rows.len(), "rule pack"))
        .fact(format!("{detected_count} detected"))
        .fact(format!("{active_count} active"));
    let doc = Doc::new().with(headline);

    if rows.is_empty() {
        return doc
            .with(Noted::new(Mark::Absent, "no matching rule packs"))
            .with(Next::one("kndo packs", "list all built-in rule packs"));
    }

    // Keep pack ids in `Holds::Words` so ids like `nextjs` are never clipped.
    let mut table = Table::new(vec![
        Column::new("id", Holds::Words),
        Column::new("ecosystem", Holds::Words),
        Column::new("rules", Holds::Words),
        Column::new("state", Holds::Words),
        Column::new("description", Holds::Rest),
    ]);
    for r in &rows {
        let state = [
            (r.local, "local"),
            (r.detected, "detected"),
            (r.active, "active"),
        ]
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, word)| *word)
        .collect::<Vec<_>>()
        .join(", ");
        let on = r.detected || r.active;
        let mark = if on { Mark::Done } else { Mark::Absent };
        let tone = if on { Tone::Strong } else { Tone::Plain };
        table = table.row(Row::marked(
            mark,
            vec![
                Cell::toned(tone, r.id),
                Cell::toned(Tone::Muted, r.ecosystem),
                Cell::toned(Tone::Muted, counted(r.rules, "rule")),
                Cell::toned(tone, state),
                Cell::plain(r.description),
            ],
        ));
    }

    let mut doc = doc.with(table);
    if ctx.depth.reaches(Depth::Full) {
        let mut inheritance = Fields::new();
        for r in rows.iter().filter(|r| !r.extends.is_empty()) {
            inheritance = inheritance.push_if(r.id, format!("(extends: {})", r.extends.join(", ")));
        }
        if !inheritance.is_empty() {
            doc = doc
                .with(Block::Heading("inheritance".to_string()))
                .with(inheritance);
        }
    }

    doc.with(
        Next::new()
            .step(
                "kndo packs inspect <id>",
                "show one pack's extends chain and rules",
            )
            .step("kndo init", "generate kndo.toml with detected packs"),
    )
}

/// Build the Surco `Doc` for `kndo packs inspect`: origin, detection, `extends` chain, and rule counts.
pub fn pack_inspect_doc(inspect: &PackInspect, depth: Depth) -> Doc {
    let pack = &inspect.pack.pack;
    let resolved = &inspect.resolved_packs;
    let total_rules: usize = resolved.iter().map(rule_packs::count_pack_rules).sum();
    let headline = Headline::done(inspect.id.as_str())
        .fact(format!("{} pack", inspect.source_kind))
        .fact(counted(total_rules, "rule"));

    let chain = if inspect.extends_chain.is_empty() {
        inspect.id.to_string()
    } else {
        inspect.extends_chain.join(" -> ")
    };
    let facts = Fields::new()
        .push_if("name", pack.name.as_deref().unwrap_or(""))
        .push_if("category", inspect.category.as_deref().unwrap_or(""))
        .push_if("ecosystem", pack.ecosystem.as_deref().unwrap_or("generic"))
        .push_literal("path", inspect.rel_path.as_deref().unwrap_or(""))
        .push_if("description", pack.description.as_deref().unwrap_or(""))
        .push_literal("detect", format_detect_spec(pack.detect.as_ref()))
        .push_literal("extends", chain)
        .push_if("only", pack.only.join(", "))
        .push_if("disable", pack.disable.join(", "));

    let total = |count: fn(&kndo::RulePack) -> usize| -> usize { resolved.iter().map(count).sum() };
    let kinds = [
        ("files", total(|p| p.files.len())),
        ("configs", total(|p| p.configs.len())),
        ("implied deps", total(|p| p.implied_deps.len())),
        ("liveness", total(|p| p.liveness.len())),
        ("boundaries", total(|p| p.boundaries.len())),
        ("metrics", total(|p| p.metrics.len())),
        ("patterns", total(|p| p.patterns.len())),
    ];
    let mut rules = Fields::new();
    for (label, n) in kinds {
        if n > 0 {
            rules = rules.push_if(label, n.to_string());
        }
    }

    let mut doc = Doc::new().with(headline).with(facts);
    if !rules.is_empty() {
        doc = doc.with(Block::Heading("rules".to_string())).with(rules);
    }
    if depth.reaches(Depth::Full) && resolved.len() > 1 {
        let mut per_pack = Fields::new();
        for rp in resolved {
            let id = if rp.pack.id.is_empty() {
                inspect.id.as_str()
            } else {
                rp.pack.id.as_str()
            };
            per_pack = per_pack.push_if(id, counted(rule_packs::count_pack_rules(rp), "rule"));
        }
        doc = doc
            .with(Block::Heading("resolved packs".to_string()))
            .with(per_pack);
    }
    doc.with(Next::one(
        format!("kndo packs inspect {} --format json", inspect.id),
        "list every resolved rule",
    ))
}

fn extend_target(e: &kndo::PackExtend) -> &str {
    match e {
        kndo::PackExtend::Id(s) => s.as_str(),
        kndo::PackExtend::Filtered { target, .. } => target.as_str(),
    }
}

/// Build the Surco `Doc` for `kndo baseline`.
pub fn baseline_doc(saved: &Path, finding_count: usize) -> Doc {
    let headline = Headline::done("baseline saved")
        .fact(saved.display().to_string())
        .fact(counted(finding_count, "finding"));

    Doc::new()
        .with(headline)
        .with(Noted::new(
            Mark::Done,
            format!(
                "snapshotted {} into {}",
                counted(finding_count, "finding"),
                saved.display()
            ),
        ))
        .with(Next::one(
            "kndo check --baseline",
            "compare future edits against this baseline",
        ))
}

/// Build the Surco `Doc` for `kndo find`.
pub fn find_doc(query: &str, hits: &[SearchHit]) -> Doc {
    let headline = Headline::done(format!("{} for \"{query}\"", counted(hits.len(), "match")));
    let doc = Doc::new().with(headline);

    if hits.is_empty() {
        return doc.with(Noted::new(Mark::Absent, "no matches"));
    }

    let mut table = Table::new(vec![
        Column::new("selector", Holds::Words),
        Column::new("kind", Holds::Words),
        Column::new("lines", Holds::Rest),
    ]);

    for h in hits {
        let lines_str = match h.lines {
            Some(l) => format!("L{}-{}", l.start, l.end),
            None => String::new(),
        };
        table = table.row(Row::new(vec![
            Cell::toned(Tone::Strong, h.selector.as_str()),
            Cell::toned(Tone::Muted, h.kind.as_str()),
            Cell::toned(Tone::Muted, lines_str),
        ]));
    }

    let next = Next::one(
        format!("kndo describe {}", hits[0].selector),
        "inspect visibility, lines & edges",
    );
    doc.with(table).with(next)
}

/// Build the Surco `Doc` for `kndo describe`.
pub fn describe_doc(desc: &NodeDescription) -> Doc {
    let mut headline = Headline::running(desc.selector.as_str()).fact(desc.kind.as_str());
    if let Some(vis) = desc.visibility {
        headline = headline.fact(vis.as_str());
    }
    if let Some(l) = desc.lines {
        headline = headline.fact(format!("L{}-{}", l.start, l.end));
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

/// Build the Surco `Doc` for `kndo uses` or `kndo used-by`.
pub fn edges_doc(selector: &str, edges: &[EdgeView], incoming: bool) -> Doc {
    let unit_word = if incoming { "caller" } else { "dependency" };
    let headline = Headline::running(selector).fact(counted(edges.len(), unit_word));

    let doc = Doc::new().with(headline);

    if edges.is_empty() {
        return doc.with(Noted::new(Mark::Absent, "none"));
    }

    let mut table = Table::new(vec![
        Column::new("from", Holds::Words),
        Column::new("to", Holds::Words),
        Column::new("line", Holds::Rest),
    ]);

    for e in edges {
        table = table.row(Row::new(vec![
            Cell::plain(e.from.as_str()),
            Cell::toned(Tone::Strong, e.to.as_str()),
            Cell::toned(Tone::Muted, format!("L{}", e.line)),
        ]));
    }

    let next = if incoming {
        Next::one(
            format!("kndo impact {selector}"),
            "compute transitive blast radius",
        )
    } else if let Some(first) = edges.first() {
        Next::one(
            format!("kndo trace {selector} {}", first.to),
            "trace shortest path to first dependency",
        )
    } else {
        Next::one(
            format!("kndo describe {selector}"),
            "inspect visibility, lines & edges",
        )
    };

    doc.with(table).with(next)
}
