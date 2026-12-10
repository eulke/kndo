//! Top-level `kndo --help` document using Surco `Wordmark` + grouped command tables.

use kndo::rule_packs;
use surco_core::Doc;
use surco_core::components::{Cell, Column, Heading, Holds, Row, Table, Wordmark};
use surco_tokens::Tone;

fn command_group(entries: impl IntoIterator<Item = (&'static str, String)>) -> Table {
    Table::new(vec![
        Column::new("", Holds::Words),
        Column::new("", Holds::Prose),
    ])
    .rows(
        entries
            .into_iter()
            .map(|(cmd, desc)| Row::new(vec![Cell::toned(Tone::Strong, cmd), Cell::plain(desc)])),
    )
}

/// Build the branded `kndo --help` Surco document matching `kndo-surco-ux.html`.
pub fn help_doc() -> Doc {
    let wordmark = Wordmark::new(["█▄▀ █▄ █ █▀▄ █▀█", "█ █ █ ▀█ █▄▀ █▄█"], "kndo")
        .version(env!("CARGO_PKG_VERSION"))
        .tagline("deterministic code graph & dead-code analyzer");

    let diagnose = command_group([
        (
            "kndo check [path]",
            "find unused code, deps, cycles, clones & CRAP hotspots".to_string(),
        ),
        (
            "kndo health [path]",
            "how far references resolved, and what to clean".to_string(),
        ),
        (
            "kndo baseline [path]",
            "snapshot current findings for incremental adoption".to_string(),
        ),
    ]);

    let clean = command_group([
        (
            "kndo fix [path]",
            "apply Tree-sitter-verified autofixes (-i, --dry-run)".to_string(),
        ),
        (
            "kndo init [path]",
            "detect frameworks and generate kndo.toml".to_string(),
        ),
        (
            "kndo packs",
            format!(
                "list {} built-in rule packs and local .kndo/packs",
                rule_packs::all_builtin_packs().len()
            ),
        ),
    ]);

    let explore = command_group([
        (
            "kndo explore [path]",
            "full-screen browser of the graph and findings".to_string(),
        ),
        (
            "kndo find <query>",
            "search files and symbols across 9 languages".to_string(),
        ),
        (
            "kndo describe <selector>",
            "inspect visibility, lines & edges of a node".to_string(),
        ),
        (
            "kndo uses <selector>",
            "direct outgoing dependencies of a file or symbol".to_string(),
        ),
        (
            "kndo used-by <selector>",
            "direct incoming references to a file or symbol".to_string(),
        ),
        (
            "kndo trace <from> <to>",
            "shortest dependency path between two nodes".to_string(),
        ),
        (
            "kndo impact <selector>",
            "transitive blast radius of changing a file or symbol".to_string(),
        ),
    ]);

    let options = command_group([
        (
            "--full",
            "source snippets, context & fix rationale".to_string(),
        ),
        (
            "--dig",
            "stable finding IDs, cache & resolution traces".to_string(),
        ),
        (
            "--format <fmt>",
            "text | json | markdown | html".to_string(),
        ),
        ("--color <when>", "auto | always | never".to_string()),
        ("--no-cache", "bypass .kndo/cache/ir-v1.bin".to_string()),
    ]);

    Doc::new()
        .with(wordmark)
        .with(Heading::new("diagnose"))
        .with(diagnose)
        .with(Heading::new("clean"))
        .with(clean)
        .with(Heading::new("explore"))
        .with(explore)
        .with(Heading::new("depth & output (shared across commands)"))
        .with(options)
}
