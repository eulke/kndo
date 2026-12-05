# Working in kndo

kndo is a deterministic static code-graph, dead-code/health analyzer, and syntax-verified autofixer for polyglot repositories. One resolved `CodeGraph` powers CLI commands (`kndo`), the live-reloading stdio MCP server (`kndo-mcp`), and embedded Rust library consumers (`kndo`).

## Where knowledge lives

A fact has one home. Read it there, and update it there in the commit that changes behavior; write nothing the code, its tests, and its `//!` already say.

1. A closed set (check kinds, IR fields, RulePack triggers/effects, Fix ops): the type in `kndo-model` that defines it — never duplicated in prose.
2. An architectural invariant: an automated test (such as `crates/kndo/tests/architecture_guard.rs`), failing with an actionable message.
3. How a module works or why it rejects an alternative: its `//!` doc comment. One item or subtlety: its `///` or an inline comment at that line.
4. What users do and rely on: `README.md` and `docs/` (`CLI.md`, `AUTOFIX.md`, `MCP.md`, `RULE_PACKS.md`).
5. Contributor workflow and release mechanics: `CONTRIBUTING.md`. Why something changed: the commit message.

Delete stale prose rather than letting it drift; git keeps the history.

## Architecture invariants

- **Zero language coupling in shared crates:** `kndo-model`, `kndo-syntax`, `kndo-graph`, and `kndo-analyze` must never hardcode language names, file extensions, ecosystem names, or Tree-sitter grammar node kinds. Everything language- or ecosystem-specific lives strictly in `crates/kndo-languages`. Enforced by `cargo test -p kndo --test architecture_guard`.
- **Safe Rust:** every crate inherits `[workspace.lints]` from the root `Cargo.toml` (`[lints] workspace = true`), which forbids `unsafe` and denies code that can panic or exit. Write code that cannot panic (`get`, iterators, `split_at_checked`, pattern matching, the error the path already returns); a proven invariant takes `#[expect(clippy::<lint>, reason = "<the invariant>")]` on the smallest item that needs it, never an `allow` or a crate- or module-level `expect`. Tests stay short through the root `clippy.toml`; every integration test file starts with `#![cfg(test)]` so its helpers count as test code. Enforced by `cargo test -p kndo --test architecture_guard`, whose `PENDING_LINT_CRATES` list only shrinks.
- **Unified built-in & stdlib catalogs:** all 9 languages load built-in types, values, stdlib modules, and universal members through the exact same `BuiltinCatalog` (`crates/kndo-languages/src/builtins.rs`) backed by `crates/kndo-languages/data/builtins/<lang>.toml`. Never add hardcoded `match` lists in `<lang>/mod.rs`; refresh catalogs reproducibly via `python3 scripts/sync-builtins.py --container` (Podman default, Docker fallback, using `scripts/sync-builtins.Containerfile`, automated monthly by `.github/workflows/sync-builtins.yml`).
- **Cache byte-identity:** warm `.kndo/cache/ir-v1.bin` runs must produce byte-identical output to `--no-cache`. Whenever you change imperative extraction hooks outside `.scm` files, bump `Language::extractor_version()` so cached `FileIR` entries invalidate automatically.
- **Syntax-verified autofixes:** every language/manifest edit proposed by `kndo fix` must pass Tree-sitter's `count_syntax_errors` guard (or `serde_json`/`toml` validation for manifests) before writing to disk.
- **Prefer reading more over disabling checks:** when reducing false positives, prefer parsing real evidence from manifests, tooling configs, or syntax rather than weakening checks or hardcoding exemptions.

## Commands

Run before opening or updating a pull request (matching `.github/workflows/ci.yml`):

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test -p kndo --test architecture_guard --locked
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo test --workspace --locked
cargo build --release --locked --bin kndo --bin kndo-mcp
./target/release/kndo check . --fail-on warning
./target/release/kndo fix . --dry-run
```

For fast inner loops, target a single crate or integration test binary:

```sh
cargo test -p kndo --test end_to_end
cargo test -p kndo --test autofix
cargo test -p kndo --test hardening
cargo test -p kndo-languages --test queries
cargo test -p kndo-mcp --test mcp
```

## How to work

- Use English for documentation, comments, UI text, and examples.
- Use Conventional Commits (`feat(...)`, `fix(...)`, `docs(...)`, `ci(...)`, `refactor(...)`, `test(...)`).
- Stage paths deliberately when sharing a working tree with uncommitted user edits.
- Never manually push release tags: releases publish automatically when a PR that bumps `[workspace.package].version` in `Cargo.toml` merges into `main` (`.github/workflows/release.yml`).
- Verify precision or performance changes with real measurements (before/after resolution precision, findings delta, warm/cold timings, and byte-identity).
