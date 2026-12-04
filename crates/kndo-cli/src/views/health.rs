//! `kndo health` Surco `Doc` view: headline, per-language resolution bars, waste & structure, concerns.

use crate::views::{counted, workspace_name};
use kndo::{Health, Workspace};
use std::collections::BTreeMap;
use surco_core::components::{Concern, Fix as SurcoFix, Headline, Labelled, Next};
use surco_core::element::{bar, hstack, text, text_toned, vstack};
use surco_core::{Block, Depth, Doc, Line, Mark};
use surco_tokens::Tone;

/// Build the Surco `Doc` for `kndo health`.
pub fn health_doc(ws: &Workspace, health: &Health, depth: Depth) -> Doc {
    let r = &health.resolution;
    let pct = r.decided_ratio() * 100.0;
    let overall_tone = if pct >= 90.0 {
        Tone::Done
    } else {
        Tone::Caution
    };
    let head_mark = if health.cycles == 0 && pct >= 90.0 {
        Mark::Done
    } else {
        Mark::Caution
    };

    let headline = Headline::new(head_mark, workspace_name(ws), "")
        .fact_toned(overall_tone, format!("{pct:.1}% resolved"))
        .fact(format!(
            "{} · {}",
            counted(health.files as usize, "file"),
            counted(health.symbols as usize, "symbol")
        ));

    let mut doc = Doc::new().with(headline);

    // Per-language resolution bars via Element::VStack + HStack + bar(pct, 100.0).cells(20)
    let mut per_lang: BTreeMap<String, (u64, u64, usize)> = BTreeMap::new();
    for gf in &ws.graph().files {
        let lang = display_language(gf.ir.language.as_str());
        let entry = per_lang.entry(lang).or_insert((0, 0, 0));
        entry.2 += 1;
        for res in &gf.ref_resolutions {
            if res.is_ambiguous() {
                entry.1 += 1;
            } else {
                entry.0 += 1;
            }
        }
    }

    if !per_lang.is_empty() {
        let mut langs: Vec<(String, u64, u64, usize)> = per_lang
            .into_iter()
            .map(|(lang, (decided, ambig, files))| (lang, decided, ambig, files))
            .collect();
        langs.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.0.cmp(&b.0)));

        let name_w = langs
            .iter()
            .map(|(l, _, _, _)| l.chars().count())
            .max()
            .unwrap_or(10)
            .max(10);

        let rows = langs
            .into_iter()
            .map(|(lang, decided, ambig, files)| {
                let total = decided + ambig;
                let lang_pct = if total == 0 {
                    100.0
                } else {
                    (decided as f64 / total as f64) * 100.0
                };
                let tone = if lang_pct >= 90.0 {
                    Tone::Done
                } else {
                    Tone::Caution
                };
                let file_word = if files == 1 { "file" } else { "files" };
                hstack([
                    text(format!("  {lang:<name_w$}")),
                    bar(lang_pct, 100.0).toned(tone).cells(20),
                    text_toned(Tone::Strong, format!("{lang_pct:>5.1}%")),
                    text_toned(Tone::Muted, format!("{files:>3} {file_word}")),
                ])
                .gap(2)
            })
            .collect::<Vec<_>>();

        doc = doc
            .with(Block::Heading("resolution by language".to_string()))
            .with(Block::Element(vstack(rows)));
    }

    let file_pct = if health.files == 0 {
        0.0
    } else {
        (health.unused_files as f64 / health.files as f64) * 100.0
    };
    let sym_pct = if health.symbols == 0 {
        0.0
    } else {
        (health.unused_symbols as f64 / health.symbols as f64) * 100.0
    };

    let waste = Labelled::new()
        .row(
            Line::new().push(Tone::Muted, "unused files"),
            Some(format!("{} ({file_pct:.1}% of repo)", health.unused_files)),
        )
        .row(
            Line::new().push(Tone::Muted, "unused symbols"),
            Some(format!(
                "{} ({sym_pct:.1}% of symbols)",
                health.unused_symbols
            )),
        )
        .row(
            Line::new().push(Tone::Muted, "import cycles"),
            Some(health.cycles.to_string()),
        );

    doc = doc
        .with(Block::Heading("waste & structure".to_string()))
        .with(waste);

    if depth.reaches(Depth::Dig) {
        let breakdown = Labelled::new()
            .row(
                Line::new().push(Tone::Muted, "resolved project"),
                Some(r.resolved_project.to_string()),
            )
            .row(
                Line::new().push(Tone::Muted, "resolved external"),
                Some(r.resolved_external.to_string()),
            )
            .row(
                Line::new().push(Tone::Muted, "ambiguous"),
                Some(r.ambiguous.to_string()),
            )
            .row(
                Line::new().push(Tone::Muted, "locals discarded"),
                Some(r.locals_discarded.to_string()),
            )
            .row(
                Line::new().push(Tone::Muted, "unread spans"),
                Some(r.unread_spans.to_string()),
            );
        doc = doc
            .with(Block::Heading("resolution breakdown".to_string()))
            .with(breakdown);
    }

    if health.cycles > 0 {
        let concern = Concern::new(
            format!(
                "{} detected in repository",
                counted(health.cycles as usize, "import cycle")
            ),
            "circular imports complicate tree-shaking and can cause initialization-order bugs",
            SurcoFix::said("kndo check --only cyclic --full"),
        );
        doc = doc
            .with(Block::Heading("concerns".to_string()))
            .with(concern);
    } else if health.unused_files > 0 || health.unused_symbols > 0 {
        let concern = Concern::new(
            format!(
                "{} and {} unreachable from entry points",
                counted(health.unused_files as usize, "unused file"),
                counted(health.unused_symbols as usize, "unused symbol")
            ),
            "dead code adds bundle weight and slows maintenance",
            SurcoFix::said("kndo fix --dry-run"),
        );
        doc = doc
            .with(Block::Heading("concerns".to_string()))
            .with(concern);
    }

    let mut next = Next::new();
    if health.cycles > 0 {
        next = next.step(
            "kndo check --only cyclic --full",
            "inspect circular dependency edges",
        );
    }
    next = next.step("kndo check", "list all diagnostic findings");
    if !depth.reaches(Depth::Dig) {
        next = next.step("kndo health --dig", "include raw resolution counters");
    }
    doc.with(next)
}

fn display_language(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "typescript" => "TypeScript".to_string(),
        "javascript" => "JavaScript".to_string(),
        "rust" => "Rust".to_string(),
        "python" => "Python".to_string(),
        "go" => "Go".to_string(),
        "java" => "Java".to_string(),
        "kotlin" => "Kotlin".to_string(),
        "swift" => "Swift".to_string(),
        "css" => "CSS".to_string(),
        "html" => "HTML".to_string(),
        other => other.to_string(),
    }
}
