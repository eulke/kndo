//! Surco `Doc` views for `init`, `packs`, `baseline`, `find`, `describe`, `uses`, `used-by`.

use crate::views::counted;
use kndo::rule_packs::{self, PackSummary, PresetSignal};
use kndo::{EdgeView, NodeDescription, SearchHit, Workspace};
use std::collections::HashSet;
use std::path::Path;
use surco_core::components::{
    Cell, Check as SurcoCheck, Checklist, Column, Fields, Found, Headline, Holds, Labelled, Marked,
    Next, Noted, Row, Table,
};
use surco_core::{Block, Depth, Doc, Line, Mark};
use surco_tokens::Tone;

/// Build the Surco `Doc` for `kndo init`.
pub fn init_doc(ws: &Workspace, dry_run: bool, depth: Depth) -> Doc {
    let signals: Vec<PresetSignal> = ws.detect_preset_signals();
    let detected_count = signals.iter().filter(|s| s.detected).count();

    let headline = Headline::done("kndo.toml").fact(if dry_run {
        "preview from detected project signals"
    } else {
        "created from detected project signals"
    });

    let active_ecosystems: HashSet<&str> = signals
        .iter()
        .filter(|s| s.detected)
        .map(|s| s.ecosystem)
        .collect();

    let mut checks = Vec::new();
    for sig in signals.iter().filter(|s| s.detected) {
        checks.push(SurcoCheck::new(Found::Holds, sig.name, sig.reason.clone()));
    }

    let undetected_limit = if depth.reaches(Depth::Full) {
        usize::MAX
    } else {
        3
    };
    let mut undetected_added = 0usize;
    for sig in signals.iter().filter(|s| !s.detected) {
        if !active_ecosystems.is_empty() && !active_ecosystems.contains(sig.ecosystem) {
            continue;
        }
        if undetected_added >= undetected_limit {
            break;
        }
        checks.push(SurcoCheck::new(
            Found::NotApplicable,
            sig.name,
            sig.reason.clone(),
        ));
        undetected_added += 1;
    }
    if checks.is_empty() {
        for sig in signals.iter().take(3) {
            checks.push(SurcoCheck::new(
                Found::NotApplicable,
                sig.name,
                sig.reason.clone(),
            ));
        }
    }

    let mut checklist = Checklist::default();
    checklist.extend(checks);

    let first_gloss = if detected_count == 0 {
        "run analysis with default configuration".to_string()
    } else {
        format!(
            "run first analysis with {}",
            counted(detected_count, "detected preset")
        )
    };

    let next = Next::new().step("kndo check", first_gloss).step(
        "kndo packs",
        format!(
            "browse all {} built-in framework packs",
            rule_packs::AVAILABLE.len()
        ),
    );

    Doc::new()
        .with(headline)
        .with(Block::Heading("detected rule packs".to_string()))
        .with(checklist)
        .with(next)
}

/// Build the Surco `Doc` for `kndo packs`.
pub fn packs_doc(catalog: &[PackSummary], detected_set: &HashSet<&str>, depth: Depth) -> Doc {
    let detected_count = catalog
        .iter()
        .filter(|p| detected_set.contains(p.name.as_str()))
        .count();

    let headline = Headline::done(format!("{} rule packs", catalog.len()))
        .fact(format!("{detected_count} detected"));

    let doc = Doc::new().with(headline);

    if catalog.is_empty() {
        return doc
            .with(Noted::new(Mark::Absent, "no matching rule packs"))
            .with(Next::one("kndo packs", "list all built-in framework packs"));
    }

    // Keep pack names in `Holds::Words` so names like `nextjs` are never clipped.
    let mut table = Table::new(vec![
        Column::new("name", Holds::Words),
        Column::new("ecosystem", Holds::Words),
        Column::new("rules", Holds::Words),
        Column::new("description", Holds::Rest),
    ]);

    for p in catalog {
        let is_detected = detected_set.contains(p.name.as_str());
        let mark = if is_detected {
            Mark::Done
        } else {
            Mark::Absent
        };
        table = table.row(Row::marked(
            mark,
            vec![
                Cell::toned(
                    if is_detected {
                        Tone::Strong
                    } else {
                        Tone::Plain
                    },
                    p.name.as_str(),
                ),
                Cell::toned(Tone::Muted, p.ecosystem.as_str()),
                Cell::toned(Tone::Muted, counted(p.rule_count, "rule")),
                Cell::plain(p.description.as_str()),
            ],
        ));
    }

    let mut doc = doc.with(table);
    if depth.reaches(Depth::Full) {
        let mut inheritance = Fields::new();
        for p in catalog {
            if !p.extends.is_empty() {
                inheritance = inheritance.push_if(
                    p.name.as_str(),
                    format!("(extends: {})", p.extends.join(", ")),
                );
            }
        }
        if !inheritance.is_empty() {
            doc = doc
                .with(Block::Heading("inheritance".to_string()))
                .with(inheritance);
        }
    }

    doc.with(Next::one(
        "kndo init",
        "generate kndo.toml with detected presets",
    ))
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
