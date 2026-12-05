# kndo

**kndo** is a fast, deterministic code-graph, dead-code analyzer, and syntax-verified autofixer for polyglot repositories.

It builds one real cross-file `SymbolId -> SymbolId` graph across your codebase and uses it for everything: finding dead code, checking unused dependencies, breaking import cycles, navigating callers and blast radius, and deterministically fixing safe issues — locally, in CI, or inside AI coding agents via MCP.

- **Real resolution, not name-guessing.** Every reference resolves to `Project`, `External`, or `Ambiguous`. When syntax is ambiguous, `kndo` degrades gracefully instead of reporting false positives.
- **Deterministic & fast.** An incremental content-addressed IR cache (`.kndo/cache/ir-v1.bin`) makes warm runs take **12–90 ms** on typical repositories while staying byte-identical to `--no-cache`.
- **Safe deterministic autofixes.** `kndo fix` names every fix it plans (`--dry-run`), separates `Safe` vs opt-in `--unsafe` edits, re-parses every modified file with Tree-sitter before writing so it never leaves broken syntax on disk, and plans and writes every fix from one analysis, which already says what the fixes leave behind.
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

**1. Initialize `kndo.toml`**

```sh
kndo init .
```

`kndo` automatically detects frameworks, runtimes, package managers, tooling, and doc generators from your manifests, files, imports, and markers, and ships composable **rule packs** (`runtimes`, `package_managers`, `tooling`, `docs`, `frameworks`). Run `kndo packs .` anytime to browse the catalog and local `.kndo/packs/*.toml` packs, or `kndo packs inspect <id>` to inspect a pack's DAG inheritance chain.

**2. Analyze your repository**

```sh
kndo check .              # a verdict, then findings grouped by what they ask of you
kndo check . --full       # every finding with its source, its fix or why there is none, and its id
kndo check . --dig        # plus how the graph resolved
```

The first line says whether the run `failed` against `--fail-on` or `finished`, and how many findings reached it. Findings follow in four piles: `fix now` (a safe fix exists), `review` (warnings with no safe fix), `one cause` (many findings with one outside cause, such as an import that never resolves), and `noted` (info that asks for nothing). Each summarized pile ends with the command that opens it. See [docs/CLI.md](docs/CLI.md#kndo-check-path).

**3. Preview and apply safe deterministic fixes**

```sh
kndo fix . --dry-run      # every planned fix, named and grouped by check, without touching disk
kndo fix .                # write Safe fixes with Tree-sitter syntax verification, then see what is left
kndo fix . -i             # decide each fix on a card (y/n/a/q or Esc)
```

**4. Navigate your codebase from the same graph**

```sh
kndo explore .                              # work through the findings: f fixes, s keeps with a reason
kndo find Client --kind type
kndo used-by src/client.ts#Client.send
kndo trace src/index.ts#main src/db.ts#Pool.query
kndo impact src/client.ts#Client
```

---

## Commands at a Glance

| Command | What it does |
|---|---|
| `kndo init [PATH]` | Auto-detect rule packs and generate `kndo.toml` (`--dry-run`, `--force`) |
| `kndo packs [PATH]` | Browse built-in rule packs and local `.kndo/packs/*.toml` packs, marking detected and active ones (`--detected`) |
| `kndo packs inspect <ID>` | Inspect a built-in or local pack's DAG `extends` chain and rules summary |
| `kndo check [PATH]` | Run all 15 checks (dead code, cycles, dependencies, duplicates, coverage, and declarative graph assertions); default when running `kndo`; `--format sarif` for code scanning |
| `kndo fix [PATH]` | Deterministically fix findings (`--dry-run`, `-i`, `--unsafe`, `--since`, `--pack`, `--no-delete-files`) |
| `kndo health [PATH]` | How far references resolved, by kind and by language, and what there is to clean |
| `kndo baseline [PATH]` | Snapshot current findings to `.kndo/baseline.json` for gradual adoption |
| `kndo explore [PATH]` | Work through the findings as a queue (`review`, `fix now`, `one cause`, `noted`): `f` writes a fix, `s` keeps a finding with a reason; files and symbols views |
| `kndo find <QUERY>` | Search files and symbols by name: kind, name and `path:line` per match (`--kind`, `--limit`) |
| `kndo describe <SEL>` | Inspect one file or symbol (`path`, `path#name`, `path#Owner.name`) |
| `kndo uses <SEL>` | Direct dependencies of a file or symbol, grouped by file |
| `kndo used-by <SEL>` | Direct references to a file or symbol, grouped by referring file, with tests counted apart (`--full` for every line) |
| `kndo trace <A> <B>` | Shortest dependency path between two files or symbols |
| `kndo impact <SEL>` | Transitive blast radius of changing or deleting a file or symbol |

All commands accept global `--full`, `--dig`, `--format text|json|markdown|html` (plus `sarif` on `check`), `--color auto|always|never`, and `--no-cache`. Full flag reference and recipes: **[docs/CLI.md](docs/CLI.md)**.

---

## Checks & Autofix Coverage

| Check | What it detects | `kndo fix` support |
|---|---|---|
| `unused` | Unreachable files, declarations, and CSS rules/tokens, including code only other unused code refers to | **Safe** (files, undecorated symbols, CSS) · **Unsafe** (fields, enum variants, decorated) |
| `internal-only` | Exported symbols only used inside their own file | **Safe** (TS/JS, Rust, Java, Kotlin, Swift) · **Unsafe** (Go package-wide unexport rename) |
| `cyclic` | Load-time import cycles (excludes `import type` and lazy imports) | **Safe** when a cycle edge is used only in type positions (`import` → `import type`) |
| `unused-dependency` | Declared dependencies never imported or invoked in scripts/tools/features | **Unsafe** (surgical removal in `package.json`, `Cargo.toml`, `pyproject.toml`) |
| `private-type-leak` | Exported callables exposing private types in their signature | **Unsafe** (promotes leaked private type to public) |
| `test-only` | Production code only reachable from test roots | Diagnostic |
| `undeclared-dependency` | External packages imported in code but missing from manifest | Diagnostic |
| `unresolved-import` | Imports matching no project file, stdlib, or external package | Diagnostic |
| `version-skew` | Same external dependency pinned to conflicting versions across workspace | Diagnostic |
| `duplicate` | Structurally identical callable bodies (alpha-normalized Type-1/Type-2 clones) | Diagnostic |
| `untested` | Live production callables with 0% coverage (requires `--coverage`) | Diagnostic |
| `crap` | Live callables with CRAP score $\ge$ threshold (requires `--coverage`) | Diagnostic |
| `boundary` | Declarative `[[boundaries]]` import/package/public-entry violations | Diagnostic |
| `metric` | Declarative `[[metrics]]` thresholds (`fan-out`, `fan-in`, `blast-radius`, `cyclomatic`, `param-count`, `unit-deps`, `file-count`, `count`) | Diagnostic |
| `pattern` | Declarative `[[patterns]]` rules (`forbid_calls`, `match_symbol` + `require`, `forbid_extensions`, `max_name_len`) | Diagnostic |

A reference from unused code is not evidence of use, so one run reports what removing that code would leave behind: the declarations, files, exports, test-only symbols and dependencies that only unused code uses or imports, and the types only an internal-only signature exposes. Such a finding names that code in its message and lists those findings in `depends_on`, and `kndo fix` writes its fix only together with theirs. A private-type leak, version skew, duplicate or undeclared dependency that holds only while such code stays is still reported, and lists in `resolved_by` the findings whose fixes together end it: the unused code importing an undeclared package, the unused declarations behind a skew, the unused bodies a duplicate repeats, the export a leak runs through. An unused file that used code still imports, or a symbol that such an import names, gets no fix until that import goes.

Details on safety levels, the syntax guard, and what one run leaves: **[docs/AUTOFIX.md](docs/AUTOFIX.md)**.

---

## CI & Pull Request Gate

Gate PRs in milliseconds without flagging legacy debt (and export SARIF v2.1.0 with `--format sarif`):

```yaml
- name: Run kndo on changed files
  run: kndo check . --since origin/main --min-confidence probable --fail-on warning
```

Or use a full two-snapshot semantic diff (`kndo check . --diff origin/main --format sarif`) or a saved baseline (`kndo baseline .` + `kndo check . --baseline --format sarif`). Exit codes are standard: `0` clean, `1` threshold breached, `2` CLI/IO/config error.

---

## AI Coding Agents (MCP Server)

`kndo-mcp` exposes the exact same `Workspace` over stdio JSON-RPC (12 tools: `check`, `plan_fixes`, `apply_fixes`, `packs`, `packs_inspect`, `health`, `find`, `describe`, `uses`, `used_by`, `trace`, `impact`) and **automatically reloads when source files, `kndo.toml`, or `.kndo/packs/*.toml` change on disk** using `DiskIrCache`.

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

### `kndo.toml` & `.kndo/packs/*.toml`

Loaded through `FileSource`, so CLI, `--staged`, `--diff`, MCP, and embedded Rust consumers always honor the exact same configuration. Built-in packs auto-detect by default (`auto_packs = true`), and any `.toml` dropped into `.kndo/packs/` is auto-discovered:

```toml
# Optional: disable auto-detection or opt out of specific pack IDs
# auto_packs = false
# disable_packs = ["..."]
crap_threshold = 30.0

[pack]
extends = ["nextjs", "./packs/internal-jobs.toml"]

[[boundaries]]
id = "no-ui-to-db"
severity = "error"
from = ["src/ui/**"]
forbid_imports_to = ["src/db/**"]

[overrides]
disable_checks = ["version-skew"]
```

### `.kndoignore` & inline suppressions

- Exclude paths with `.gitignore` or a dedicated `.kndoignore` (standard gitignore syntax, including `!negation`). Binary files, symlink loops, and oversized bundles (> 2 MiB) are skipped automatically.
- Suppress an individual declaration or rule ID in any language comment (supports comma-separated checks and `rule_id`s):

```ts
// kndo-ignore: unused, no-legacy-calls -- kept for reflection
export function keptForReflection() {}

// kndo-ignore: *
function suppressAllChecksOnNextLine() {}
```

- `kndo explore` writes this comment for you: point at a finding, press `s`, and give a one-line reason.

---

## Documentation

- **[Documentation Index](docs/README.md)** — Overview of all guides
- **[CLI Reference & CI Recipes](docs/CLI.md)** — Every command, flag, SARIF output, coverage format, and CI workflow
- **[Deterministic Autofix Guide](docs/AUTOFIX.md)** — `Safe` vs `Unsafe`, syntax guard, what one run leaves, and interactive mode
- **[MCP Server Guide](docs/MCP.md)** — Connecting AI agents (`kndo-mcp`, 12 tools) and live-reload workflows
- **[Rule Packs Guide](docs/RULE_PACKS.md)** — `.kndo/packs/*.toml`, `kndo.toml`, DAG `extends`, project knowledge, graph assertions, and overrides
- **[Contributing](CONTRIBUTING.md)** — Architecture, local verification, and release process

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
