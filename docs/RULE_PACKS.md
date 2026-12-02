# Authoring, Publishing, and Installing RulePacks

A `RulePack` is a purely declarative set of rules telling `kndo`'s liveness engine how a framework, runtime, or internal convention invokes symbols indirectly (decorators, annotations, base classes, naming conventions, lifecycle hooks) so `kndo` never reports false positives and traces reachability through framework entrypoints.

`RulePack`s have **zero coupling to `kndo`'s internals**: they are plain data (`kndo_model::RulePack`) serializable to TOML or JSON. Anyone can author and distribute a pack from an independent repository in two ways:

1. **Declarative file pack (`.toml` or `.json`)** — works with the `kndo` CLI, `kndo-mcp`, `kndo.toml`, and Rust embedders with **zero Rust compilation**.
2. **Rust crate pack (`kndo-pack-*`)** — depends only on the tiny `kndo-model` crate (no Tree-sitter grammars) and installs via `cargo add`.

---

## 1. RulePack Schema

Every rule has three fields:

- `id`: stable unique identifier (e.g. `"nestjs:controller"`).
- `trigger`: matches a declaration or file in the `CodeGraph`:
  - **`marker`** (`string`, `*` wildcards): matches any decorator, attribute, or annotation attached to the symbol (e.g. `"*Controller"`, `"app.*"`, `"*tokio::main*"`).
  - **`name`** (`{ pattern, test_files_only }`): matches the symbol's name (`*` wildcards), optionally restricted to test files.
  - **`inherits-from`** (`{ base, member? }`): matches types extending/implementing `base` (`*` wildcards), or a specific `member` method/field on any subtype of `base` (e.g. `base = "View"`, `member = "body"`).
  - **`file-path`** (`string`, `*` wildcards): matches a project-relative file path (e.g. `"*vite.config.*"`, `"*app/*page.*"`, `"*.stories.*"`), rooting the file itself and its top-level exported symbols.
- `extends` (optional `string[]` on `RulePack`): recursively composes parent packs (built-in store names or other loaded custom packs) before this pack's own rules. Diamond dependencies are deduplicated and cycles terminate safely.
- `description` & `ecosystem` (optional `string` metadata): displayed by `kndo packs`.
- `effect`: how matching symbols participate in single-pass liveness:
  - `"production-root"`: roots the symbol (and everything it calls) with `PRODUCTION` reachability.
  - `"test-root"`: roots the symbol with `TEST` reachability.
  - `"tooling-root"`: roots the symbol with `TOOLING` reachability.
  - `"witness"`: keeps a member alive **only if its enclosing owner type is alive** (ideal for lifecycle hooks like React `render` or SwiftUI `View.body` — dead components are still caught!).
  - `"exempt"`: exempts the symbol from `unused` / `untested` / `crap` without propagating production reachability.

---

## 2. Option A — Standalone TOML / JSON Pack (Installable Without Rust)

### Create a pack repository (e.g. `github.com/acme/kndo-pack-nestjs`)

Create `kndo-pack.toml` at the repository root:

```toml
name = "nestjs"

[[rules]]
id = "nestjs:module"
effect = "production-root"
[rules.trigger]
marker = "*Module"

[[rules]]
id = "nestjs:controller"
effect = "production-root"
[rules.trigger]
marker = "*Controller"

[[rules]]
id = "nestjs:injectable"
effect = "production-root"
[rules.trigger]
marker = "*Injectable"

[[rules]]
id = "nestjs:route"
effect = "production-root"
[rules.trigger]
marker = "*Get"

[[rules]]
id = "nestjs:lifecycle-init"
effect = "witness"
[rules.trigger.inherits-from]
base = "OnModuleInit"
member = "onModuleInit"
```

Equivalent JSON (`kndo-pack.json`):

```json
{
  "name": "nestjs",
  "rules": [
    {
      "id": "nestjs:controller",
      "trigger": { "marker": "*Controller" },
      "effect": "production-root"
    },
    {
      "id": "nestjs:lifecycle-init",
      "trigger": {
        "inherits-from": { "base": "OnModuleInit", "member": "onModuleInit" }
      },
      "effect": "witness"
    }
  ]
}
```

### Distribute it from another repository

Because it is just a data file, you can publish it through whatever ecosystem your consumers already use:

- **npm package** (`@acme/kndo-pack-nestjs` containing `kndo-pack.toml`):
  ```sh
  npm install --save-dev @acme/kndo-pack-nestjs
  ```
- **Git submodule / vendored file**:
  ```sh
  git submodule add https://github.com/acme/kndo-pack-nestjs .kndo-packs/nestjs
  ```
- **Direct file in repo** (for internal team conventions): `./packs/acme.toml`.

### Install & enable it in any project

In `kndo.toml`:

```toml
presets = ["react"]
pack_files = [
  "node_modules/@acme/kndo-pack-nestjs/kndo-pack.toml",
  "./packs/internal-jobs.toml",
]
```

Or pass it directly via CLI:

```sh
kndo check . --pack node_modules/@acme/kndo-pack-nestjs/kndo-pack.toml
```

Or load it from Rust:

```rust
let pack = kndo::load_rule_pack("packs/nestjs.toml")?;
let report = ws.check(kndo::analyze::CheckOptions::default().with_rule_pack(pack));
```

---

## 3. Option B — Distributable Rust Crate Pack (`cargo add`)

For Rust consumers embedding `kndo`, publish a lightweight crate depending **only** on `kndo-model`:

```toml
# Cargo.toml of `kndo-pack-nestjs`
[package]
name = "kndo-pack-nestjs"
version = "0.1.0"
edition = "2024"

[dependencies]
kndo-model = "0.1"
smol_str = "0.3"
```

```rust
// src/lib.rs of `kndo-pack-nestjs`
use kndo_model::{Rule, RuleEffect, RulePack, RuleTrigger};
use smol_str::SmolStr;

pub fn pack() -> RulePack {
    RulePack {
        name: SmolStr::new_static("nestjs"),
        description: Some(SmolStr::new_static("NestJS decorators and lifecycle hooks")),
        ecosystem: Some(SmolStr::new_static("npm")),
        extends: vec![],
        rules: vec![
            Rule {
                id: SmolStr::new_static("nestjs:controller"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("*Controller")),
                effect: RuleEffect::ProductionRoot,
            },
            Rule {
                id: SmolStr::new_static("nestjs:on-module-init"),
                trigger: RuleTrigger::InheritsFrom {
                    base: SmolStr::new_static("OnModuleInit"),
                    member: Some(SmolStr::new_static("onModuleInit")),
                },
                effect: RuleEffect::Witness,
            },
        ],
    }
}
```

Consumers install and wire it in two lines:

```sh
cargo add kndo kndo-pack-nestjs
```

```rust
let ws = kndo::Kndo::builder()
    .source(kndo::DiskSource::new(".")?)
    .with_rule_pack(kndo_pack_nestjs::pack())
    .build()?;
```

---

## 4. Built-in RulePack Store (36 Presets) & Auto-Detection

`kndo` ships with **36 curated, composable presets** in `kndo::rule_packs` across all 6 ecosystems:

| Ecosystem | Built-in Presets |
|---|---|
| **JS / TS (`npm`)** | `react`, `nextjs` *(extends `react`)*, `vite`, `vitest`, `jest`, `playwright`, `storybook`, `vue`, `nuxt` *(extends `vue`)*, `svelte`, `angular`, `nestjs`, `express`, `prisma`, `astro` |
| **Python** | `fastapi` *(extends `pydantic`)*, `flask`, `django`, `pytest`, `celery`, `pydantic` |
| **JVM (Java & Kotlin)** | `spring`, `ktor`, `quarkus`, `junit`, `android` |
| **Rust (`cargo`)** | `axum` *(extends `tokio`)*, `actix`, `tokio`, `clap`, `serde` |
| **Go** | `gin`, `cobra`, `grpc` |
| **Swift** | `swiftui`, `uikit` |

Discover and inspect presets for any repo:

```sh
kndo packs .            # list all 36 store packs and mark [detected] ones
kndo packs . --detected # show only packs auto-detected from manifests/imports
kndo init .             # generate kndo.toml pre-populated with detected presets
```

Compose your own company pack on top of store packs:

```toml
name = "acme-web"
description = "Acme internal Next.js + Prisma + Storybook stack"
ecosystem = "npm"
extends = ["nextjs", "prisma", "storybook"]

[[rules]]
id = "acme:cron"
effect = "production-root"
[rules.trigger]
marker = "*AcmeCron*"
```

Detected presets are enabled automatically by default (`auto_presets = true`); customize via `kndo.toml` (`presets = [...]` or `auto_presets = false`), CLI (`--preset ...`), or Rust (`kndo::rule_packs::nextjs()`).

---

## 5. Testing a Custom Pack

Because `Kndo::from_memory` runs the full pipeline without touching disk, you can unit-test any pack in milliseconds:

```rust
let ws = kndo::Kndo::from_memory([
    ("kndo.toml", b"pack_files = [\"./kndo-pack.toml\"]\n".as_slice()),
    ("kndo-pack.toml", include_bytes!("../kndo-pack.toml").as_slice()),
    ("src/users.controller.ts", b"@Controller()\nexport class UsersController {}\n".as_slice()),
])?;
let report = ws.check(kndo::analyze::CheckOptions::only([kndo::Check::Unused]));
assert!(report.findings.is_empty());
```
