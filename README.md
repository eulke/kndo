# kndo

**kndo** is a fast, deterministic code-graph, dead-code analyzer, and syntax-verified autofixer for polyglot repositories.

It builds one real cross-file `SymbolId -> SymbolId` graph across your codebase and uses it for everything: finding dead code, checking unused dependencies, breaking import cycles, navigating callers and blast radius, and deterministically fixing safe issues — locally, in CI, or inside AI coding agents via MCP.

- **Real resolution, not name-guessing.** Every reference resolves to `Project`, `External`, or `Ambiguous`. When syntax is ambiguous, `kndo` degrades gracefully instead of reporting false positives.
- **Deterministic & fast.** An incremental content-addressed IR cache (`.kndo/cache/ir-v1.bin`) makes warm runs take **12–90 ms** on typical repositories while staying byte-identical to `--no-cache`.
- **Safe deterministic autofixes.** `kndo fix` previews unified diffs (`--dry-run`), separates `Safe` vs opt-in `--unsafe` edits, supports fixed-point `--cascade` cleanup, and re-parses every modified file with Tree-sitter before writing so it never leaves broken syntax on disk.
- **Runs anywhere.** Ships as a single static CLI (`kndo`), a live-reloading stdio MCP server (`kndo-mcp`), and an embeddable Rust library (`kndo`) with zero daemon and zero cloud account.

---

## Install

### Homebrew (macOS & Linux)

```sh
brew install eulke/tap/kndo
```

Installs both `kndo` and `kndo-mcp`.

### Shell installer (macOS & Linux, no Rust required)

Downloads a precompiled release binary (static `musl` on Linux), verifies its SHA-256 checksum against `checksums.txt`, and installs `kndo` and `kndo-mcp` to `~/.local/bin` (override with `KNDO_INSTALL_DIR` or pin a version with `KNDO_VERSION=v0.1.0`):

```sh
curl -fsSL https://raw.githubusercontent.com/eulke/kndo/main/install.sh | sh
```

### From source (Rust 1.98+)

```sh
git clone https://github.com/eulke/kndo.git
cd kndo
cargo build --release --bin kndo --bin kndo-mcp
```

### Embed as a Rust library

Select only the languages and features you need:

```toml
[dependencies]
kndo = { version = "0.1", default-features = false, features = ["analyze", "lang-ts", "lang-rust"] }
```

---

## Quickstart (60 seconds)

**1. Initialize `kndo.toml` with auto-detected framework presets**

```sh
kndo init .
```

`kndo` inspects your manifests and imports, matches them against its **36 built-in framework RulePacks** (`nextjs`, `react`, `vite`, `vitest`, `fastapi`, `django`, `spring`, `ktor`, `axum`, `swiftui`, ...), and writes a clean `kndo.toml`. Run `kndo packs .` anytime to browse the full catalog.

**2. Analyze your repository**

```sh
kndo check .
```

**3. Preview and apply safe deterministic fixes**

```sh
kndo fix . --dry-run      # inspect exact unified diffs without touching disk
kndo fix .                # apply Safe fixes with Tree-sitter syntax verification
kndo fix . -i             # review each fix in an interactive DiffReviewer card (y/n/a/q or Esc)
kndo fix . --cascade      # clean newly orphaned code until fixed point
```

**4. Navigate your codebase from the same graph**

```sh
kndo explore .                              # interactive full-screen code-graph & findings TUI
kndo find Client --kind type
kndo used-by src/client.ts#Client.send
kndo trace src/index.ts#main src/db.ts#Pool.query
kndo impact src/client.ts#Client
```

---

## Commands at a Glance

| Command | What it does |
|---|---|
| `kndo init [PATH]` | Auto-detect frameworks and generate `kndo.toml` (`--dry-run`, `--force`) |
| `kndo packs [PATH]` | Browse the 36 built-in RulePacks and highlight `[detected]` ones |
| `kndo check [PATH]` | Run dead-code, cycle, dependency, duplicate, and coverage checks (default when running `kndo`) |
| `kndo fix [PATH]` | Deterministically fix findings (`--dry-run`, `-i`, `--cascade`, `--unsafe`, `--since`, `--no-delete-files`) |
| `kndo health [PATH]` | Summary of files, symbols, dead code, cycles, and per-language resolution accuracy |
| `kndo baseline [PATH]` | Snapshot current findings to `.kndo/baseline.json` for gradual adoption |
| `kndo explore [PATH]` | Interactive full-screen code-graph and findings TUI browser |
| `kndo find <QUERY>` | Search files and symbols (`--kind`, `--limit`) |
| `kndo describe <SEL>` | Inspect one file or symbol (`path`, `path#name`, `path#Owner.name`) |
| `kndo uses <SEL>` | Direct outgoing dependencies of a file or symbol |
| `kndo used-by <SEL>` | Direct incoming callers/references to a file or symbol |
| `kndo trace <A> <B>` | Shortest dependency path between two files or symbols |
| `kndo impact <SEL>` | Transitive blast radius of changing or deleting a file or symbol |

All commands accept global `--full`, `--dig`, `--format text|json|markdown|html`, `--color auto|always|never`, and `--no-cache`. Full flag reference and recipes: **[docs/CLI.md](docs/CLI.md)**.

---

## Checks & Autofix Coverage

| Check | What it detects | `kndo fix` support |
|---|---|---|
| `unused` | Unreachable files, declarations, and CSS rules/tokens | **Safe** (files, undecorated symbols, CSS) · **Unsafe** (fields, enum variants, decorated) |
| `internal-only` | Exported symbols only used inside their own file | **Safe** (TS/JS, Rust, Java, Kotlin, Swift) · **Unsafe** (Go package-wide unexport rename) |
| `cyclic` | Load-time import cycles (excludes `import type` and lazy imports) | **Safe** when a cycle edge is used only in type positions (`import` → `import type`) |
| `unused-dependency` | Declared dependencies never imported or invoked in scripts/tools/features | **Unsafe** (surgical removal in `package.json`, `Cargo.toml`, `pyproject.toml`, `requirements*.txt`) |
| `private-type-leak` | Exported callables exposing private types in their signature | **Unsafe** (promotes leaked private type to public) |
| `test-only` | Production code only reachable from test roots | Diagnostic |
| `undeclared-dependency` | External packages imported in code but missing from manifest | Diagnostic |
| `unresolved-import` | Imports matching no project file, stdlib, or external package | Diagnostic |
| `version-skew` | Same external dependency pinned to conflicting versions across workspace | Diagnostic |
| `duplicate` | Structurally identical callable bodies (alpha-normalized Type-1/Type-2 clones) | Diagnostic |
| `untested` | Live production callables with 0% coverage (requires `--coverage`) | Diagnostic |
| `crap` | Live callables with CRAP score $\ge$ threshold (requires `--coverage`) | Diagnostic |

Details on safety levels, syntax guard, and cascade behavior: **[docs/AUTOFIX.md](docs/AUTOFIX.md)**.

---

## CI & Pull Request Gate

Gate PRs in milliseconds without flagging legacy debt:

```yaml
- name: Run kndo on changed files
  run: kndo check . --since origin/main --min-confidence probable --fail-on warning
```

Or use a full two-snapshot semantic diff (`kndo check . --diff origin/main`) or a saved baseline (`kndo baseline .` + `kndo check . --baseline`). Exit codes are standard: `0` clean, `1` threshold breached, `2` CLI/IO/config error.

---

## AI Coding Agents (MCP Server)

`kndo-mcp` exposes the exact same `Workspace` over stdio JSON-RPC (`check`, `plan_fixes`, `apply_fixes`, `packs`, `health`, `find`, `describe`, `uses`, `used_by`, `trace`, `impact`) and **automatically reloads when files change on disk** using `DiskIrCache`.

Add to Claude Code, Cursor, Codex, or any MCP client:

```json
{
  "mcpServers": {
    "kndo": {
      "command": "kndo-mcp"
    }
  }
}
```

Full setup & agent workflows: **[docs/MCP.md](docs/MCP.md)**.

---

## Supported Languages & Manifests

All 9 languages are feature-gated (`default` enables all):

| Language | Extensions | Manifests & Tooling Read |
|---|---|---|
| **TypeScript / JavaScript** | `.ts`, `.tsx`, `.mts`, `.cts`, `.js`, `.jsx`, `.mjs`, `.cjs` | `package.json` (`exports`, `bin`, `scripts`, tool configs), `tsconfig.json` (`paths`, `extends`, `types`), `pnpm-workspace.yaml` |
| **Rust** | `.rs` | `Cargo.toml` (workspaces, custom targets, `[features]` `dep:*`, `mod` trees, macro fragments) |
| **Go** | `.go` | `go.mod`, `go.work` (co-compiled packages, receivers, embedded structs, structural interfaces) |
| **Python** | `.py`, `.pyi` | `pyproject.toml` (PEP 621/Poetry/Hatch/PEP 735, `[tool.*]`, `[build-system]`), `setup.cfg`, `requirements*.txt` |
| **Java** | `.java` | `pom.xml`, `build.gradle(.kts)`, `settings.gradle(.kts)` (Maven/Gradle modules, Java↔Kotlin interop) |
| **Kotlin** | `.kt`, `.kts` | Shared JVM manifests (`pom.xml`, Gradle), `build.gradle.kts` build roots, Kotlin↔Java interop |
| **Swift** | `.swift` | `Package.swift`, `Package@swift-*.swift` (co-compiled targets, `extension` members, `@testable import`) |
| **CSS** | `.css` | `--custom-properties`, `@keyframes`, `.class` selectors, `var()`/`animation`, `@import` |
| **HTML** | `.html`, `.htm` | `<script src>`, `<link rel="stylesheet">`, `class="..."` → CSS linking, embedded `<script>`/`<style>` |

---

## Configuration & Ignores

### `kndo.toml`

Loaded through `FileSource`, so CLI, `--staged`, `--diff`, MCP, and embedded Rust consumers always honor the exact same config:

```toml
# Built-in RulePack Store (run `kndo packs` to list all 36 presets)
presets = ["nextjs", "vitest", "prisma"]

# Auto-detected store presets are enabled by default; set to false to use only explicit `presets`:
# auto_presets = false

# External composable RulePacks (.toml or .json) from local paths or npm/submodules
pack_files = [
  "./packs/internal-jobs.toml",
  "node_modules/@acme/kndo-pack/kndo-pack.toml",
]

[checks]
disabled = ["version-skew"]
crap_threshold = 30.0
```

### `.kndoignore` & inline suppressions

- Exclude paths with `.gitignore` or a dedicated `.kndoignore` (standard gitignore syntax, including `!negation`). Binary files, symlink loops, and oversized bundles (> 2 MiB) are skipped automatically.
- Suppress an individual declaration in any language comment:

```ts
// kndo-ignore: unused
export function keptForReflection() {}

// kndo-ignore: *
function suppressAllChecksOnNextLine() {}
```

---

## Documentation

- **[Documentation Index](docs/README.md)** — Overview of all guides
- **[CLI Reference & CI Recipes](docs/CLI.md)** — Every command, flag, coverage format, and CI workflow
- **[Deterministic Autofix Guide](docs/AUTOFIX.md)** — `Safe` vs `Unsafe`, syntax guard, cascade, and interactive mode
- **[MCP Server Guide](docs/MCP.md)** — Connecting AI agents (`kndo-mcp`) and live-reload workflows
- **[RulePacks & Store Guide](docs/RULE_PACKS.md)** — All 36 built-in presets, `extends` composition, and authoring/publishing external packs
- **[Contributing](CONTRIBUTING.md)** — Architecture, local verification, and release process

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
