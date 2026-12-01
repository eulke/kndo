# Contributing to kndo

Thanks for contributing to `kndo`! This repository is a clean 8-crate Rust workspace with strict architectural boundaries enforced by automated tests.

---

## Workspace Architecture

```text
crates/kndo-model      Pure serializable IR, manifest, finding, RulePack, and Fix types
crates/kndo-syntax     Generic Tree-sitter .scm extractor, SyntaxProfile, Language & ManifestReader traits
crates/kndo-languages  Feature-gated .scm queries, semantic/fix hooks, ManifestReaders, 36-pack RulePack store
crates/kndo-graph      FileSource (Disk/Git/Memory), IrCache (Disk/Memory), parallel extraction & resolution, CodeGraph
crates/kndo-analyze    Single-pass ReachColors liveness, 12 standalone pure checks, coverage, Baseline & DiffReport
crates/kndo            Embeddable public facade (Kndo, Workspace, kndo.toml, autofix engine, compact formatters)
crates/kndo-cli        Thin CLI frontend (`kndo`)
crates/kndo-mcp        Thin stdio MCP server (`kndo-mcp`) with live incremental disk reload
```

### Core Invariant: Zero Language Coupling in Shared Crates

`kndo-model`, `kndo-syntax`, `kndo-graph`, and `kndo-analyze` must never hardcode language names, file extensions, ecosystem names, or Tree-sitter grammar node kinds. Everything language-specific belongs strictly inside `crates/kndo-languages`.

This rule is enforced on every PR by `crates/kndo/tests/architecture_guard.rs`.

---

## Toolchain & Local Verification

The Rust toolchain is pinned in [`rust-toolchain.toml`](rust-toolchain.toml) (`1.98.0` with `rustfmt` and `clippy`).

Run the same checks CI runs before opening a pull request:

```sh
# 1. Architecture guard (zero language coupling in shared crates)
cargo test -p kndo --test architecture_guard

# 2. Full workspace test suite (end-to-end, autofix, hardening, queries, MCP)
cargo test --workspace

# 3. Strict clippy (zero warnings)
cargo clippy --workspace --all-targets -- -D warnings

# 4. Rustdoc warning check
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps

# 5. Dogfood kndo on itself
cargo run --release --bin kndo -- check . --fail-on warning
cargo run --release --bin kndo -- fix . --dry-run
```

---

## Commits & Pull Requests

- Use [Conventional Commits](https://www.conventionalcommits.org/): `<type>(<scope>): <subject>` (e.g. `feat(rust): ...`, `fix(analyze): ...`, `docs(cli): ...`). Release notes are generated automatically from commit history via [`cliff.toml`](cliff.toml).
- Keep PRs focused and include targeted tests in `crates/kndo/tests/` (`end_to_end.rs`, `autofix.rs`, `hardening.rs`) or `crates/kndo-languages/tests/queries.rs`.
- When changing a language's extraction hooks (outside `.scm` files), bump `Language::extractor_version()` so cached `.kndo/cache/ir-v1.bin` entries invalidate automatically.

---

## Release Process

Releases are fully automated from a single `vX.Y.Z` git tag via [`.github/workflows/release.yml`](.github/workflows/release.yml):

1. Runs `.github/workflows/ci.yml` as a mandatory gate (`workflow_call`).
2. Builds release archives (`kndo` + `kndo-mcp`) across 4 targets (`x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `x86_64-apple-darwin`, `aarch64-apple-darwin`) and verifies each binary in a clean container/runner.
3. Publishes the GitHub Release with `checksums.txt` and `git-cliff` release notes.
4. Renders [`packaging/homebrew/kndo.rb.tmpl`](packaging/homebrew/kndo.rb.tmpl) with exact SHA-256 hashes and pushes `Formula/kndo.rb` to `eulke/homebrew-tap` (using `secrets.HOMEBREW_TAP_TOKEN`).
