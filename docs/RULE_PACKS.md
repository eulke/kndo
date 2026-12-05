# Rule Packs Guide: Project Knowledge, Graph Assertions & Composition

`kndo`'s **RulePack** system is a purely declarative TOML/JSON configuration model (`kndo_model::RulePack`) that teaches `kndo` about runtimes, package managers, tooling, frameworks, architectural boundaries, metrics, and code patterns — with **zero scripting runtime** and **zero coupling to `kndo` internals**.

Every rule pack can contain three declarative sections:

1. **Project Knowledge**: `[workspace]`, `[runtime]`, `[[files]]`, `[[configs]]`, `[[implied_deps]]`, `[[liveness]]`.
2. **Graph Assertions**: `[[boundaries]]`, `[[metrics]]`, `[[patterns]]` (emitting first-class `boundary`, `metric`, and `pattern` findings with `rule_id`).
3. **Overrides**: `[overrides]` (`disable_checks`, `disable_rules`, `severity`, `exempt_paths`, `exempt_symbols`).

---

## 1. Zero-Ceremony Local Packs (`.kndo/packs/*.toml`)

Drop any `.toml` file into `.kndo/packs/` and `kndo` discovers and activates it automatically across CLI, `--diff`, `--staged`, `kndo-mcp`, and Rust library consumers:

```toml
# .kndo/packs/architecture.toml
# [pack] is optional; id defaults to "architecture" (filename stem) and is active by default.

[[boundaries]]
id = "no-ui-to-db"
description = "UI modules must not import database internals directly"
severity = "error"
from = ["src/ui/**"]
forbid_imports_to = ["src/db/**"]

[[patterns]]
id = "no-eval"
severity = "warning"
forbid_calls = ["eval"]
```

- All sections are optional — declare only what you need.
- Edits to `.kndo/packs/*.toml` trigger automatic live reload in `kndo-mcp`.
- Opt out of any auto-discovered or built-in pack via `disable_packs = ["architecture"]` in `kndo.toml`.

---

## 2. Project Configuration (`kndo.toml`)

`kndo.toml` uses the exact same `RulePack` schema at the root, plus three project-level settings:

```toml
# Automatically activate built-in packs whose [pack.detect] matches this repo (default: true)
auto_packs = true

# Opt out of specific auto-detected or .kndo/packs/*.toml packs by ID
disable_packs = ["version-skew-pack"]

# CRAP complexity-risk threshold when running with --coverage (default: 30.0)
crap_threshold = 30.0

[pack]
extends = ["nextjs", "./packs/team-rules.toml"]

[overrides]
disable_checks = ["version-skew"]
disable_rules = ["max-fan-out"]
exempt_paths = ["src/generated/**"]
exempt_symbols = ["*LegacyAdapter*"]

[overrides.severity]
no-ui-to-db = "error"
```

Run `kndo init .` to generate a clean starter `kndo.toml`. Unknown top-level keys are rejected with an actionable error.

---

## 3. Atomic `[pack.detect]` & DAG `extends` Composition

### Pack Metadata & `[pack.detect]`

```toml
[pack]
id = "acme-nextjs"
name = "Acme Next.js"
description = "Acme internal Next.js conventions and boundaries"
ecosystem = "js"   # Family: "js", "python", "jvm", "rust", "go", "swift"
extends = [
  "nextjs",
  { pack = "./shared-rules.toml", only = ["boundaries", "no-eval"], disable = ["noisy-rule"] },
]
only = []          # Optional allowlist of section names or rule IDs
disable = []       # Optional list of inherited section names or rule IDs to suppress

[pack.detect]
any_dependencies = ["next"]
all_dependencies = ["react", "react-dom"]
any_files = ["next.config.*"]
any_imports = ["next/*"]
any_markers = ["use client"]
any_ecosystems = ["js"]
```

- **Logical AND across predicates**: all non-empty `[pack.detect]` fields must match for the pack to auto-detect.
- **Keyword shortcuts**:
  - `detect = "always"` — always active when `auto_packs = true`.
  - `detect = "from-extends"` — active when `extends` is non-empty and at least one parent pack detects as active.
- **Defaults when `detect` is omitted**: `false` for built-in store packs (opt-in/abstract unless extended or passed via `--pack`), `true` for `.kndo/packs/*.toml` and `kndo.toml`.

### DAG Inheritance, Partial Reuse & Precedence

- **Arbitrary DAG `extends`**: parents expand before children in topological post-order with cycle protection and diamond deduplication.
- **Relative path references**: `"./base.toml"` or `"../shared/pack.toml"` resolve relative to the referencing pack file.
- **Partial reuse (`only` & `disable`)**: filter by section names (`workspace`, `runtime`, `files`, `configs`, `implied_deps`, `liveness`, `boundaries`, `metrics`, `patterns`, `overrides`) or specific rule `id`s, either per-edge (`{ pack = "...", only = [...], disable = [...] }`) or on `[pack]`.
- **Child-overrides-parent precedence**: when a child pack defines a rule with the same non-empty `id` as a parent, the child's definition wins.

Inspect any pack's resolved DAG chain and effective rules:

```sh
kndo packs .
kndo packs . --detected
kndo packs inspect nextjs
kndo packs inspect architecture --path . --format json
```

---

## 4. Ecosystem, Framework & Project Knowledge

### `[workspace]`

Controls monorepo/workspace discovery and exclusions during graph assembly:

```toml
[workspace]
config_files = ["pnpm-workspace.yaml"]
member_paths = ["packages.*"]
dep_policy = "inherit-root-dev-deps"   # or "strict-per-unit"
ignore_dirs = [".next", "out"]
entry_globs = ["app/**/page.tsx"]

[[workspace.subpackage_kinds]]
pattern = "examples/*"
kind = "example"                       # "library" | "application" | "test" | "example" | "tooling"
```

### `[runtime]`

Extends the language's runtime/stdlib knowledge cleanly without touching `kndo-languages` Rust code:

```toml
[runtime]
builtin_types = ["JSX"]
builtin_values = ["fetch"]
stdlib_modules = ["node:fs"]
stdlib_prefixes = ["node:"]
universal_members = ["toString"]
ignore_dirs = [".turbo"]
```

### `[[files]]`

Assigns `FileRole` (`production`, `test`, `fixture`, `example`, `docs`, `tooling`, `bench`, `generated`) and/or liveness `effect` by path glob:

```toml
[[files]]
id = "app-fixtures"
pattern = "**/fixtures/**"
role = "fixture"
effect = "tooling-root"
```

### `[[configs]]`

Language-agnostic structured config extractors run during graph assembly:

- `extractor`: `"json"` (`"jsonc"`, `"json-path"`), `"yaml"` (`"yaml-path"`), `"toml"` (`"toml-path"`), `"css_at_rule"`, `"source-imports-and-strings"`, `"line-list"`.
- `emit`: `"tool-invocation"`, `"launched-file"`, `"path-alias"`, `"dependency"`, `"entry"`, `"file-role"`.
- Optional: `emit_value`, `role`, `strip_prefix`, `add_prefix`.

```toml
[[configs]]
id = "next-config-entries"
files = ["next.config.*"]
extractor = "source-imports-and-strings"
paths = ["./*"]
emit = "launched-file"
strip_prefix = "./"
add_prefix = "src/"
```

### `[[implied_deps]]`

Models peer/generated dependencies so `unused-dependency` and `undeclared-dependency` stay accurate:

```toml
[[implied_deps]]
id = "prisma-client"
when_dep = "prisma"
when_file = "prisma/schema.prisma"
implies = ["@prisma/client"]
satisfies_unused = true
satisfies_undeclared = true
```

### `[[liveness]]`

Seeds reachability roots, witnesses, and exemptions from symbols or files:

- `effect`: `"production-root"`, `"test-root"`, `"tooling-root"`, `"witness"`, `"exempt"`.
- `roles`: optional `FileRole` filter (`["production"]`, `["test"]`, etc.).
- `trigger`:
  - `marker = "*Controller"` (decorators, attributes, annotations)
  - `name = { pattern = "GET", roles = ["production"] }`
  - `inherits-from = { base = "Component", member = "render" }`
  - `file-path = "*app/*page.*"`

---

## 5. Declarative Graph Assertions

Graph assertion rules evaluate directly over the resolved `CodeGraph` and emit first-class `Finding`s for `boundary`, `metric`, and `pattern`:

### `[[boundaries]]` (`Check::Boundary`)

```toml
[[boundaries]]
id = "no-ui-to-db"
description = "UI layer must not import DB layer or pg directly"
severity = "error"                     # "error" | "warning" | "info"
from = ["src/ui/**"]
forbid_imports_to = ["src/db/**"]
allow_only_imports_to = ["src/shared/**"]
forbid_packages = ["pg"]
public_entries_only = true
roles = ["production"]
```

### `[[metrics]]` (`Check::Metric`)

```toml
[[metrics]]
id = "max-fan-out"
description = "Keep file import fan-out bounded"
severity = "warning"
target = "file"                        # "file" | "dir" | "symbol" | "unit" | "repo"
measure = "fan-out"                    # "fan-out" | "fan-in" | "blast-radius" | "cyclomatic" | "param-count" | "unit-deps" | "file-count" | "count"
max = 15
scope = ["src/**"]
roles = ["production"]
```

### `[[patterns]]` (`Check::Pattern`)

```toml
[[patterns]]
id = "no-deprecated-calls"
description = "Disallow eval, deprecated cross-file calls, long names, and unannotated controllers"
severity = "warning"
scope = ["src/**"]
roles = ["production"]
forbid_calls = ["eval", { marker = "deprecated" }]
forbid_extensions = [".tmp.ts"]
max_name_len = 64

[patterns.match_symbol]
kind = "function"                      # "function" | "method" | "type" | "field" | "enum-variant" | "variable" | "module" | "css-class" | "css-var" | "css-keyframes"
name = "handle*"
visibility = "exported"

[patterns.require]
visibility = "exported"
max_params = 5
marker = "*Handler*"
return_type = "Response*"
```

---

## 6. `[overrides]` & Inline `kndo-ignore`

Use `[overrides]` in `kndo.toml` or any pack to tune severity or exempt specific checks, rules, paths, or symbols:

```toml
[overrides]
disable_checks = ["version-skew"]
disable_rules = ["max-fan-out"]
exempt_paths = ["src/legacy/**"]
exempt_symbols = ["*Compat*"]

[overrides.severity]
no-ui-to-db = "error"
```

Suppress individual declarations or lines in any language comment using check names, `rule_id`s, comma-separated tokens, or `*`:

```ts
// kndo-ignore: unused, no-legacy-calls -- temporary compatibility bridge
export function legacyBridge() {}

// kndo-ignore: no-ui-to-db
import { queryDb } from '../db/repo';
```

What you keep stays in the source, so the code it needs stays too: what a kept symbol or a kept file (a `kndo-ignore: unused` on its first line) refers to or imports is used, a kept function nested in another keeps the outer one, and the types in the signature of an export kept from `internal-only` stay exported.

`kndo explore` writes this comment for you: point at a finding, press `s`, and give a one-line reason. kndo puts `kndo-ignore: <check or rule_id> -- <reason>` in the file's own comment syntax on a new line above the finding's first line, indented like it. Before writing, it checks that the edited file parses with the new text as a comment and not inside a string, and that kndo reads it back as a keep for that finding; otherwise it writes nothing and says why. A finding with no line to put a comment above, such as a manifest dependency or a whole file, gets no comment. Neither does a finding whose line above already holds a `kndo-ignore` comment, since a new line under that comment would cut it off from its code: add the check to its list instead. HTML files get none, because kndo cannot check a comment there.

---

## 7. Built-in Rule Pack Catalog

Built-in packs live under `crates/kndo-languages/data/packs/` and are organized into five categories:

| Category | Examples | Purpose |
|---|---|---|
| `runtimes` | `node`, `bun`, `deno` | JS/TS runtime globals, built-in module prefixes, and config hooks |
| `package_managers` | `pnpm`, `yarn`, `uv`, `poetry`, `gradle` | Workspace globs, dependency policies, and lockfile/config conventions |
| `tooling` | `pytest`, `vitest`, `jest`, `eslint`, `ruff` | Test runners, linters, bundlers, and tool-config entrypoints |
| `docs` | `storybook`, `typedoc`, `mkdocs`, `docc` | Documentation generators, story files, and example roots |
| `frameworks` | `react`, `nextjs`, `vite`, `fastapi`, `pydantic`, `spring`, `swiftui`, `serde` | Framework entrypoints, decorators, lifecycle witnesses, and build directories |

Browse all built-in and local packs on your project:

```sh
kndo packs .
kndo packs . --detected
kndo packs inspect nextjs
kndo check . --pack react --pack ./packs/team.toml
```

---

## 8. Embedding & Unit-Testing Packs in Rust

```rust
let pack = kndo::load_rule_pack("packs/team.toml")?;
let ws = kndo::Kndo::builder()
    .source(kndo::DiskSource::new(".")?)
    .with_pack(pack)
    .build()?;
let report = ws.check(kndo::analyze::CheckOptions::default());
```

Or test any pack purely in memory with `Kndo::from_memory`:

```rust
let ws = kndo::Kndo::from_memory([
    (".kndo/packs/arch.toml", include_bytes!("../.kndo/packs/arch.toml").as_slice()),
    ("package.json", br#"{"name":"demo","private":true,"main":"src/index.ts"}"#.as_slice()),
    ("src/index.ts", b"export function main() {}\n".as_slice()),
])?;
let report = ws.check(kndo::analyze::CheckOptions::only([kndo::Check::Boundary]));
assert!(report.findings.is_empty());
```
