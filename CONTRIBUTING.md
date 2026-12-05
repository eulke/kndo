# Contributing to kndo

Thanks for contributing to `kndo`! This repository is a clean 8-crate Rust workspace with strict architectural boundaries enforced by automated tests.

---

## Workspace Architecture

```text
crates/kndo-model      Pure serializable IR, manifest, finding, RulePack, and Fix types
crates/kndo-syntax     Generic Tree-sitter .scm extractor, SyntaxProfile, Language & ManifestReader traits
crates/kndo-languages  Feature-gated .scm queries, semantic/fix hooks, ManifestReaders, RulePack TOML catalog
crates/kndo-graph      FileSource (Disk/Git/Memory), IrCache (Disk/Memory), parallel extraction & resolution, CodeGraph
crates/kndo-analyze    Single-pass ReachColors liveness, 15 checks (12 core + 3 declarative graph assertions), coverage, Baseline & DiffReport
crates/kndo            Embeddable public facade (Kndo, Workspace, kndo.toml, autofix engine, compact & SARIF formatters)
crates/kndo-cli        Thin CLI frontend (`kndo`)
crates/kndo-mcp        Thin stdio MCP server (`kndo-mcp`) with live incremental disk reload
```

### Core Invariant: Zero Language Coupling in Shared Crates

`kndo-model`, `kndo-syntax`, `kndo-graph`, and `kndo-analyze` must never hardcode language names, file extensions, ecosystem names, or Tree-sitter grammar node kinds. Everything language-specific belongs strictly inside `crates/kndo-languages`.

This rule is enforced on every PR by `crates/kndo/tests/architecture_guard.rs`.

### Safe Rust

Every crate inherits the lints in the root [`Cargo.toml`](Cargo.toml)'s `[workspace.lints]` with `[lints] workspace = true`. They forbid `unsafe` and deny production code that can panic or exit. When clippy flags a line, rewrite it so it cannot panic. Where an invariant really holds, state it with `#[expect(clippy::<lint>, reason = "<the invariant>")]` on the smallest item that needs it. Tests are exempt through the root [`clippy.toml`](clippy.toml), and each file in `crates/*/tests/` starts with `#![cfg(test)]` so clippy treats its helpers as test code too. `architecture_guard.rs` fails for a crate that does not inherit the lints.

---

## Toolchain & Local Verification

The Rust toolchain is pinned in [`rust-toolchain.toml`](rust-toolchain.toml) (`1.98.0` with `rustfmt` and `clippy`).

Run the same checks CI runs before opening a pull request:

```sh
# 1. Formatting & architecture guard
cargo fmt --all -- --check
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

- Use [Conventional Commits](https://www.conventionalcommits.org/): `<type>(<scope>): <subject>` (e.g. `feat(rust): ...`, `fix(analyze): ...`, `docs(cli): ...`).
- Keep PRs focused and include targeted tests in `crates/kndo/tests/` (`end_to_end.rs`, `autofix.rs`, `hardening.rs`), `crates/kndo-cli/tests/` (`cli_views.rs`, `explore_and_fix_i.rs`, `broken_pipe.rs`), or `crates/kndo-languages/tests/queries.rs`.
- Built-in types, values, stdlib modules, and universal members for all 9 languages live in `crates/kndo-languages/data/builtins/<lang>.toml` (loaded via `BuiltinCatalog`). Refresh them reproducibly inside the OCI toolchain container with `python3 scripts/sync-builtins.py --container` (uses open-source rootless `podman` by default, falling back to `docker`, built from `scripts/sync-builtins.Containerfile`) and verify canonical formatting with `python3 scripts/sync-builtins.py --check` (automated monthly by `.github/workflows/sync-builtins.yml`).
- When changing a language's extraction hooks (outside `.scm` files), bump `Language::extractor_version()` so cached `.kndo/cache/ir-v1.bin` entries invalidate automatically.

---

## Release Process

Releases follow the exact same PR-driven flow as Yunta — **no manual tags** and no external changelog generator:

1. Open a pull request that bumps `version` under `[workspace.package]` in [`Cargo.toml`](Cargo.toml) (`X.Y.Z`) and merge it into `main` once CI (`ok`) is green.
2. [`.github/workflows/release.yml`](.github/workflows/release.yml) runs on every push to `main`:
   - `plan` checks whether GitHub already has a release for `v<version>`. If it does, nothing is published (CI only runs to refresh `main`'s build caches when `Cargo.toml`, `Cargo.lock`, or `rust-toolchain.toml` changed).
   - If `v<version>` does not exist yet, `release.yml` invokes [`.github/workflows/ci.yml`](.github/workflows/ci.yml) with `release: true` to natively build and verify all 4 targets (`x86_64`/`aarch64` Linux static `musl` + `x86_64`/`aarch64` macOS), skipping redundant lint/test jobs already held on the PR.
   - `release` computes `checksums.txt`, signs build provenance attestations (`actions/attest`), and publishes GitHub Release `v<version>` with GitHub's native release notes (`generate_release_notes: true`), creating the tag at the exact built commit.
   - `update-tap` renders `Formula/kndo.rb` via [`scripts/render-homebrew-formula.sh`](scripts/render-homebrew-formula.sh), verifies `brew style`, `brew audit --strict`, `brew install`, and `brew test` on macOS, and publishes the formula to `eulke/homebrew-tap` via a short-lived GitHub App token (`HOMEBREW_TAP_APP_CLIENT_ID` / `HOMEBREW_TAP_APP_PRIVATE_KEY`).
   - `install` verifies [`install.sh`](install.sh) end-to-end against the published release on Linux and macOS.
