# kndo

Deterministic, embeddable static code-graph and waste/health analysis engine for polyglot repositories.

- **One unified `CodeGraph`** powering both code navigation (`find`, `describe`, `uses`, `used-by`, `trace`, `impact`) and waste/health analyses (`unused`, `internal-only`, `test-only`, `cyclic`, `unused-dependency`, `undeclared-dependency`, `unresolved-import`, `version-skew`, `private-type-leak`, `duplicate`, `untested`, `crap`).
- **Real cross-file `SymbolId -> SymbolId` resolution** with explicit 3-way outcomes (`Project`, `External`, `Ambiguous`) — never falls back to fuzzy name-matching across the whole repo.
- **Embeddable Rust library first (`kndo`)**, with thin `kndo-cli` and `kndo-mcp` frontends over the exact same `Workspace` API.
- **Zero language coupling in shared crates:** `kndo-model`, `kndo-syntax`, `kndo-graph`, and `kndo-analyze` are 100% blind to specific languages, ecosystems, and grammar node kinds (enforced by [`architecture_guard.rs`](crates/kndo/tests/architecture_guard.rs)).
- **Deterministic incremental IR cache** (`.kndo/cache/ir-v1.bin` or in-memory `MemoryIrCache`): warm runs are byte-identical to `--no-cache` runs and auto-invalidate whenever source files, `.scm` queries, or `SyntaxProfile` change.

---

## Supported Languages & Manifests

All languages are feature-gated (`default` enables all 9; embedders can select any subset via Cargo features):

| Feature | Extensions | Manifest Reader | Key Resolution Capabilities |
|---|---|---|---|
| `lang-go` | `.go` | `go.mod`, `go.work` | Co-compiled packages, receiver methods across files, embedded structs, structural interfaces, `//go:build` |
| `lang-ts` | `.ts`, `.tsx`, `.mts`, `.cts`, `.js`, `.jsx`, `.mjs`, `.cjs` | `package.json`, `tsconfig.json`, `jsconfig.json`, `pnpm-workspace.yaml` | Barrel re-exports (`export * from`), path aliases, monorepo workspaces, `import type` erasure, asset imports |
| `lang-rust` | `.rs` | `Cargo.toml` (members, crates, targets) | `mod foo;` mounts, recursive `use`/`pub use` trees, `impl` methods & `Self`, `#[test]`/`#[cfg(test)]` |
| `lang-java` | `.java` | `pom.xml`, `build.gradle(.kts)`, `settings.gradle(.kts)` | Co-compiled packages, inheritance/overrides, Maven/Gradle multi-module, cross-language Java↔Kotlin |
| `lang-kotlin` | `.kt`, `.kts` | Shared `ecosystem-jvm` (`pom.xml`, Gradle) | Co-compiled packages, implicit owner members, `override`, cross-language Kotlin↔Java |
| `lang-python` | `.py`, `.pyi` | `pyproject.toml` (PEP 621/Poetry/Hatch/PEP 735), `requirements*.txt`, `setup.cfg` | `__init__.py` barrels & `__all__`, `if TYPE_CHECKING:` (`TypeOnly`), `self.attr` in `__init__`, PEP 604 `X \| None`, PyPI↔import aliases |
| `lang-swift` | `.swift` | `Package.swift` | Co-compiled Swift targets, out-of-body `extension` members, `@testable import`, `@main`, XCTest/`@Test` |
| `lang-css` | `.css` | — | Custom properties (`--*`), `@keyframes`, `.class` selectors, `var()` & `animation` refs, `@import`/`url()` |
| `lang-html` | `.html`, `.htm` | — | `<script src>`, `<link rel="stylesheet">`, `class="..."` -> CSS linking, embedded `<script>`/`<style>`, `index.html` roots |

---

## Architecture (8 Crates)

```text
kndo-model      Pure serializable IR, manifest, resolution, finding, and RulePack types (optional `schema`)
kndo-syntax     Generic 4-pass Tree-sitter `.scm` extractor, SyntaxProfile, unread spans, kndo-ignore, cyclomatic & Type-2 clone fingerprint
kndo-languages  Feature-gated `.scm` queries + semantic hooks, ecosystem ManifestReaders, built-in framework RulePacks
kndo-graph      FileSource (Disk/Git/Memory), incremental IrCache (Disk/Memory), parallel extraction, O(1)-indexed cross-file resolver, CodeGraph queries
kndo-analyze    Single-pass ReachColors liveness, 12 standalone pure checks, coverage ingestion (LCOV/GoCover/Cobertura/JaCoCo), Baseline & DiffReport
kndo            Public embeddable facade (`Kndo`, `Workspace`, `WorkspaceBuilder`, `kndo.toml`, compact formatters, `rule_packs`)
kndo-cli        Thin CLI binary (`kndo`)
kndo-mcp        Thin stdio JSON-RPC MCP server (`kndo-mcp`) holding cached `Workspace`s
```

---

## Quick Start (CLI)

```sh
# Generate a tailored `kndo.toml` with auto-detected framework presets
kndo init .

# Explore the 36 built-in RulePack store presets (highlights auto-detected ones)
kndo packs .

# Run all checks on the current repository (uses `.kndo/cache/ir-v1.bin` automatically)
kndo check .

# Fast PR / CI gate: check only files touched since `main`, probable+ confidence, fail on warnings/errors
kndo check . --since main --min-confidence probable --fail-on warning

# Deterministic autofix (preview diff first, apply Safe fixes with Tree-sitter syntax guard, or cascade + unsafe)
kndo fix . --dry-run
kndo fix . --cascade
kndo fix . -i
kndo fix . --unsafe --cascade --since main

# Run a specific subset of checks, with framework presets and coverage reports
kndo check . --only unused,cyclic,duplicate,untested,crap \
  --preset fastapi \
  --pack ./packs/my-company.toml \
  --coverage coverage/lcov.info

# Compare against full git snapshot diff, staged index, or saved baseline
kndo check . --diff main
kndo check . --staged
kndo baseline .
kndo check . --baseline

# Project health & resolution accuracy telemetry
kndo health .

# Bypass incremental cache (output is guaranteed byte-identical)
kndo --no-cache check . --format json

# Graph navigation over the exact same CodeGraph
kndo find Client --kind type
kndo describe src/client.ts#Client.send
kndo uses src/index.ts#main
kndo used-by src/client.ts#Client.send
kndo trace src/index.ts#main src/db.ts#Pool.query
kndo impact src/client.ts#Client
```

---

## Embedding as a Rust Library

Install `kndo` with only the languages and features you need:

```toml
[dependencies]
kndo = { version = "0.1", default-features = false, features = ["analyze", "lang-ts", "lang-rust"] }
```

Use both navigation queries and selective/standalone analyses over the same resolved graph:

```rust
use kndo::analyze::{self, CheckOptions, CoverageMap};
use kndo::{CacheConfig, Check, Kndo, MemoryIrCache};
use std::sync::Arc;

// 1. Open from disk (or `Kndo::from_memory(...)`, `Kndo::from_git(...)`, `Kndo::from_staged(...)`)
let ws = Kndo::open(".")?;

// 2. Navigate the resolved CodeGraph
let callers = ws.used_by("src/client.ts#Client.send");
let blast = ws.impact("src/client.ts#Client");

// 3. Run full or selective analyses, with presets, custom packs, or coverage
let cov = CoverageMap::from_auto(&std::fs::read_to_string("lcov.info")?);
let report = ws.check(
    CheckOptions::only([Check::Unused, Check::Duplicate, Check::Crap])
        .with_rule_pack(kndo::rule_packs::nextjs())
        .with_coverage(cov),
);

// 4. Or call pure analysis functions directly on `&CodeGraph`
let cycles = analyze::cyclic(ws.graph());
let clones = analyze::duplicate(ws.graph());

// 5. Editors / servers can reuse an in-memory cache across incremental edits
let mem_cache = Arc::new(MemoryIrCache::new());
let ws = Kndo::builder()
    .source(kndo::MemorySource::new().with_file("src/a.ts", "export function main() {}"))
    .cache(CacheConfig::Custom(mem_cache))
    .build()?;
```

---

## Configuration (`kndo.toml`)

`kndo.toml` is always read through `FileSource` (so disk, `--staged`, `--diff <ref>`, MCP, and `MemorySource` honor the exact same config):

```toml
# Built-in RulePack Store (36 presets — run `kndo packs` to list all & auto-detected)
presets = ["nextjs", "vitest", "prisma"]

# Or auto-detect recommended store presets dynamically on every run:
# auto_presets = true

# External RulePack files (.toml or .json) — local or installed via npm / git submodule / vendor
pack_files = [
  "./packs/internal-jobs.toml",
  "node_modules/@acme/kndo-pack-nestjs/kndo-pack.toml",
]

[checks]
disabled = ["internal-only"]
crap_threshold = 30.0

# Inline custom rules (composable via `extends = [...]`, see docs/RULE_PACKS.md)
[[rules]]
name = "my-app"
extends = ["react"]

[[rules.rules]]
id = "my-app:webhook"
effect = "production-root"
[rules.rules.trigger]
marker = "*WebhookHandler*"
```

Exclude paths using standard `.gitignore` or a dedicated `.kndoignore` (gitignore syntax, including `!negation`). Binary files, symlink loops, and oversized bundles (> 2 MiB) are skipped automatically.

Inline suppressions work in any language comment:

```ts
// kndo-ignore: unused
export function keptForReflection() {}

// kndo-ignore: *
function suppressAllChecksOnNextLine() {}
```

---

## Built-in Checks

| Check | Flag Name | Description |
|---|---|---|
| `Check::Unused` | `unused` | Unreachable files and declarations (respects `RulePack`s, witnesses, and published surfaces) |
| `Check::InternalOnly` | `internal-only` | Exported symbols only referenced within their own file/unit |
| `Check::TestOnly` | `test-only` | Production symbols only reachable from test roots |
| `Check::Cyclic` | `cyclic` | Load-time file import cycles (excludes `TypeOnly` and `Lazy` imports) |
| `Check::UnusedDependency` | `unused-dependency` | Runtime manifest dependencies never imported by any file in the unit |
| `Check::UndeclaredDependency` | `undeclared-dependency` | External packages imported in code but missing from the unit's manifest |
| `Check::UnresolvedImport` | `unresolved-import` | Imports that match no project file, stdlib module, or external package |
| `Check::VersionSkew` | `version-skew` | Same external dependency pinned to conflicting versions across workspace units |
| `Check::PrivateTypeLeak` | `private-type-leak` | Exported functions/signatures exposing non-exported types |
| `Check::Duplicate` | `duplicate` | Structurally identical callable bodies (alpha-normalized Type-1 + Type-2 clones) |
| `Check::Untested` | `untested` | Live production callables with 0% coverage (active when `--coverage` is supplied) |
| `Check::Crap` | `crap` | Live production callables with CRAP score $C^2(1 - \text{cov})^3 + C \ge \text{threshold}$ |

---

## Extending `kndo`

- **Framework & custom `RulePack`s** (authoring, publishing in another repository, and installing via TOML/JSON or Rust crate): see [`docs/RULE_PACKS.md`](docs/RULE_PACKS.md).
- **Custom checks:** implement `kndo::analyze::CustomCheck` and register with `CheckOptions::with_custom_check(...)`.
- **Custom languages & manifests:** implement `kndo::Language` (`.scm` queries or `extract_custom`) and `kndo::ManifestReader`, then register via `Kndo::builder().with_language(...).with_manifest_reader(...)`.
- **MCP server:** run `kndo-mcp` over stdio exposing `check`, `plan_fixes`, `apply_fixes`, `packs`, `health`, `find`, `describe`, `uses`, `used_by`, `trace`, and `impact` with live incremental disk-change auto-reload backed by `DiskIrCache`.
