# CLI Reference & CI Recipes

Every `kndo` command runs over the exact same resolved `CodeGraph` and incremental IR cache (`.kndo/cache/ir-v1.bin`). Pass `--no-cache` globally to bypass the cache (output is guaranteed byte-identical).

---

## Commands

### `kndo init [PATH]`

Inspects manifests and external imports in `PATH`, detects matching presets from the 36-pack store, and writes `kndo.toml`.

```sh
kndo init .            # create kndo.toml (refuses to overwrite existing file)
kndo init . --dry-run  # preview generated kndo.toml on stdout
kndo init . --force    # overwrite existing kndo.toml
```

### `kndo packs [PATH]`

Lists the built-in RulePack Store and marks packs auto-detected for `PATH` with `[detected]`.

```sh
kndo packs .                 # show all 36 packs
kndo packs . --detected      # show only packs detected in this project
kndo packs . --format json   # machine-readable catalog
```

### `kndo check [PATH]`

Runs static analysis checks and prints findings (`text` or `json`).

```sh
kndo check .
kndo check . --only unused,cyclic,unused-dependency
kndo check . --min-confidence probable --fail-on warning
kndo check . --since origin/main
kndo check . --diff origin/main
kndo check . --staged
kndo check . --baseline
kndo check . --preset nextjs --preset prisma --pack ./packs/team.toml
kndo check . --coverage coverage/lcov.info --crap-threshold 25
```

**Key flags:**

| Flag | Default | Description |
|---|---|---|
| `--since <GIT_REF>` | — | Fast PR mode: keep only findings in files modified since `<GIT_REF>` plus uncommitted changes |
| `--diff <GIT_REF>` | — | Full two-snapshot semantic diff comparing `HEAD` against `<GIT_REF>` |
| `--staged` | `false` | Analyze the git staged index instead of the working tree |
| `--baseline` | `false` | Report only new findings compared to `.kndo/baseline.json` |
| `--only <LIST>` | all | Comma-separated subset of checks (`unused`, `internal-only`, `test-only`, `cyclic`, `unused-dependency`, `undeclared-dependency`, `unresolved-import`, `version-skew`, `private-type-leak`, `duplicate`, `untested`, `crap`) |
| `--min-confidence <LVL>` | `possible` | Minimum confidence to report: `certain`, `probable`, or `possible` |
| `--fail-on <SEV>` | `info` | Minimum severity that causes exit code `1`: `error`, `warning`, `info`, or `none` |
| `--coverage <FILE>` | — | Ingest coverage report(s) to enable `untested` and `crap` (auto-detects LCOV, GoCover, Cobertura XML, JaCoCo XML; repeatable) |
| `--crap-threshold <N>` | `30.0` | CRAP complexity-risk threshold |
| `--preset <NAME>` | — | Enable a built-in RulePack preset (repeatable) |
| `--pack <FILE>` | — | Load an external `.toml` or `.json` RulePack file (repeatable) |
| `--format <FMT>` | `text` | `text` (compact) or `json` |

### `kndo fix [PATH]`

Deterministically fixes eligible findings with Tree-sitter syntax verification. See [AUTOFIX.md](AUTOFIX.md) for the complete guide.

```sh
kndo fix . --dry-run
kndo fix .
kndo fix . -i
kndo fix . --cascade --since origin/main
kndo fix . --unsafe --cascade
```

### `kndo health [PATH]`

Prints aggregate project telemetry: file count, symbol count, dead files/symbols, import cycles, and reference resolution breakdown (`project`, `external`, `ambiguous`, `locals discarded`).

```sh
kndo health .
kndo health . --format json
```

### `kndo baseline [PATH]`

Saves the current finding IDs to `.kndo/baseline.json`. Commit this file to adopt `kndo` incrementally on legacy codebases — future `kndo check . --baseline` runs only fail on newly introduced findings.

### Graph Navigation

All navigation commands accept selectors of the form `path`, `path#Symbol`, or `path#Owner.member` (plus `--root <PATH>` and `--format text|json`):

```sh
kndo find Router --kind type --limit 20
kndo describe src/router.ts#Router.dispatch
kndo uses src/index.ts#main
kndo used-by src/router.ts#Router.dispatch
kndo trace src/index.ts#main src/db.ts#Pool.query
kndo impact src/router.ts#Router
```

---

## Exit Codes

| Code | Meaning |
|---:|---|
| `0` | Success (no findings at or above `--fail-on`, or non-failing command like `health`, `find`, `init`, `packs`, `fix`) |
| `1` | Findings met or exceeded `--fail-on` severity threshold |
| `2` | CLI usage, configuration (`kndo.toml`), git, or IO error |

---

## CI Recipes

### GitHub Actions — Fast PR Gate (`--since`)

```yaml
name: Code Health
on: [pull_request]

jobs:
  kndo:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0
      - name: Install kndo
        run: curl -fsSL https://raw.githubusercontent.com/eulke/kndo/main/install.sh | sh
      - name: Check changed files
        run: ~/.local/bin/kndo check . --since origin/${{ github.base_ref }} --min-confidence probable --fail-on warning
```

### GitHub Actions — Whole-Repo Gate with Baseline

```yaml
- name: Check against baseline
  run: ~/.local/bin/kndo check . --baseline --fail-on warning
```

### Pre-commit Hook (Staged Index Only)

```sh
kndo check . --staged --min-confidence probable --fail-on warning
```
