//! Top-level `kndo --help` document using Surco `Wordmark` + `KeyList`.

use kndo::rule_packs;
use surco_core::Doc;
use surco_core::components::{KeyList, Wordmark};

/// Build the branded `kndo --help` Surco document matching `kndo-surco-ux.html`.
pub fn help_doc() -> Doc {
    let wordmark = Wordmark::new(["█▄▀ █▄ █ █▀▄ █▀█", "█ █ █ ▀█ █▄▀ █▄█"], "kndo")
        .version(env!("CARGO_PKG_VERSION"))
        .tagline("deterministic code graph & dead-code analyzer");

    let diagnose = KeyList::new()
        .said("diagnose")
        .key(
            "kndo check [path]",
            "find unused code, deps, cycles, clones & CRAP hotspots",
        )
        .key(
            "kndo health [path]",
            "resolution accuracy & waste overview by language",
        )
        .key(
            "kndo baseline [path]",
            "snapshot current findings for incremental adoption",
        );

    let clean = KeyList::new()
        .said("clean")
        .key(
            "kndo fix [path]",
            "apply Tree-sitter-verified autofixes (-i, --dry-run)",
        )
        .key(
            "kndo init [path]",
            "detect frameworks and generate kndo.toml",
        )
        .key(
            "kndo packs",
            format!(
                "list {} built-in rule packs and local .kndo/packs",
                rule_packs::all_builtin_packs().len()
            ),
        );

    let explore = KeyList::new()
        .said("explore")
        .key(
            "kndo explore [path]",
            "interactive full-screen code graph and findings browser",
        )
        .key(
            "kndo find <query>",
            "search files and symbols across 9 languages",
        )
        .key(
            "kndo describe <selector>",
            "inspect visibility, lines & edges of a node",
        )
        .key(
            "kndo uses <selector>",
            "direct outgoing dependencies of a file or symbol",
        )
        .key(
            "kndo used-by <selector>",
            "direct incoming references to a file or symbol",
        )
        .key(
            "kndo trace <from> <to>",
            "shortest dependency path between two nodes",
        )
        .key(
            "kndo impact <selector>",
            "transitive blast radius of changing a file or symbol",
        );

    let options = KeyList::new()
        .said("depth & output (shared across commands)")
        .key("--full", "source snippets, context & fix rationale")
        .key("--dig", "stable finding IDs, cache & resolution traces")
        .key("--format <fmt>", "text | json | markdown | html")
        .key("--color <when>", "auto | always | never")
        .key("--no-cache", "bypass .kndo/cache/ir-v1.bin");

    Doc::new()
        .with(wordmark)
        .with(diagnose)
        .with(clean)
        .with(explore)
        .with(options)
}
