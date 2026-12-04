# CLI Reference & CI Recipes

Every `kndo` command runs over the exact same resolved `CodeGraph` and incremental IR cache (`.kndo/cache/ir-v1.bin`). Running `kndo` with no subcommand defaults to `kndo check .` (while honoring global flags). `kndo --help` and `kndo help` render the grouped command overview; pass `<subcommand> --help` or `kndo help <subcommand>` for subcommand-specific flags (place global flags before `help` when using `kndo help`).

---

## Global Options

| Flag | Default | Description |
|---|---|---|
| `--full` | `false` | Expand output with source snippets (`-->`/`^^^`), fix rationale, complete diffs (`fix`), `(extends: ...)` inheritance (`packs`), and all ecosystem presets (`init`) |
| `--dig` | `false` | Include resolution telemetry, stable 16-char finding IDs, raw resolution counters (`health`), full `trace` node labels, and uncapped `impact` trees (overrides `--full` if both are passed) |
| `--format <FMT>` | `text` | Output format: `text`, `json`, `markdown`, or `html` |
| `--color <WHEN>` | `auto` | Color mode: `auto`, `always`, or `never` (honors `NO_COLOR`, `CLICOLOR`/`CLICOLOR_FORCE`, `TERM=dumb`, `SURCO_LOOK`, `SURCO_GLYPHS=ascii`, and `COLUMNS`) |
| `--no-cache` | `false` | Bypass `.kndo/cache/ir-v1.bin` and re-extract from scratch (`--format json` is byte-identical; text output reflects timing and `warm` vs `no-cache` telemetry) |

---

## Commands

### `kndo init [PATH]`

Inspects manifests and external imports in `PATH`, detects matching presets from the 36-pack store, and writes `kndo.toml`.

```sh
kndo init .            # create kndo.toml and show detected RulePacks checklist (refuses to overwrite)
kndo init . --dry-run  # print raw kndo.toml in text mode (or checklist/JSON under markdown, html, json)
kndo init . --force    # overwrite existing kndo.toml
kndo init . --full     # include all undetected presets in active ecosystems
```

### `kndo packs [PATH]`

Lists the built-in RulePack Store and marks packs auto-detected for `PATH`.

```sh
kndo packs .                 # show all 36 packs
kndo packs . --detected      # show only packs detected in this project
kndo packs . --full          # include `(extends: ...)` inheritance chains
kndo packs . --format json   # machine-readable catalog
```

### `kndo check [PATH]`

Runs static analysis checks and renders findings (`text`, `json`, `markdown`, or `html`).

- **Default (`Glance`)**: resolution bar, errors/warnings, and top 5 info findings.
- **`--full`**: `Problem` blocks with source snippets (`-->`/`^^^`), fix hints, and the complete `info` list.
- **`--dig`**: `graph & resolution` summary and stable 16-char finding IDs for baselines and inline suppressions.
- **`--only cyclic` (or `--only cycle`)**: flowchart diagram (`-->` load-time, `-.->` type-only edge) and edge breakdown (`--full` adds snippets; `--dig` adds resolution telemetry and IDs).

```sh
kndo check .
kndo check . --full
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

### `kndo fix [PATH]`

Deterministically fixes eligible findings with Tree-sitter and manifest verification. See [AUTOFIX.md](AUTOFIX.md) for safety tiers, verification badges, `--cascade`, and `-i` `DiffReviewer` keybindings.

```sh
kndo fix . --dry-run            # preview diffstat and unified diff (capped at 40 lines; --full prints all)
kndo fix .                      # apply Safe fixes
kndo fix . -i                   # interactive DiffReviewer review per fix
kndo fix . --no-delete-files    # edit existing files without deleting unreachable files
kndo fix . --cascade --since origin/main
kndo fix . --unsafe --cascade
```

### `kndo health [PATH]`

Prints aggregate project telemetry: overall resolution percentage, per-language resolution bars, `waste & structure` counts, and concerns (`--dig` adds the full `resolution breakdown` counters).

```sh
kndo health .
kndo health . --dig
kndo health . --format json
```

### `kndo baseline [PATH]`

Saves the current finding IDs to `.kndo/baseline.json`. Commit this file to adopt `kndo` incrementally on legacy codebases — future `kndo check . --baseline` runs only fail on newly introduced findings.

### Graph Navigation

All navigation commands accept selectors of the form `path`, `path#Symbol`, or `path#Owner.member` (plus `--root <PATH>` and global `--format text|json|markdown|html`):

- `trace` renders a dependency flowchart (`--dig` expands node labels to full selectors).
- `impact` renders a transitive blast-radius tree (capped at 60 nodes unless `--dig` is passed).

```sh
kndo find Router --kind type --limit 20
kndo describe src/router.ts#Router.dispatch
kndo uses src/index.ts#main
kndo used-by src/router.ts#Router.dispatch
kndo trace src/index.ts#main src/db.ts#Pool.query
kndo impact src/router.ts#Router
```

### `kndo explore [PATH]`

Launches an interactive full-screen code-graph and findings browser in your terminal.

- Requires an interactive TTY and at least `60x14` terminal cells (the left list pane collapses to a single-line status summary below `102` columns).
- Exits with code `2` when run without a TTY or with `--format json`.

| Key | Action |
|---|---|
| `1` / `2` / `3` | Switch list tab (`Findings` / `Files` / `Symbols`) |
| `j` / `k` / `↑` / `↓` / `Home` / `End` | Move selection in list pane or scroll detail pane |
| `Tab` / `Shift-Tab` | Switch focus between list and detail panes |
| `o` | Cycle sort order for the active list |
| `v` | Cycle detail view (`Overview` → `Uses` → `Used-By` → `Impact`) |
| `u` / `b` / `i` / `Enter` | Jump directly to `Uses` / `Used-By` / `Impact` / `Overview` |
| `PageUp` / `PageDown` | Scroll detail pane by 8 lines |
| `/` | Filter items by path, symbol, check, or message (`Enter` applies, `Esc` cancels) |
| `?` | Toggle keybinding help overlay |
| `Esc` | Close help overlay, clear active filter, or quit (`exit 0`) |
| `q` | Quit immediately (`exit 0`) |
| `Ctrl-C` | Interrupt and exit (`exit 2`), restoring terminal state |

---

## Exit Codes

| Code | Meaning |
|---:|---|
| `0` | Success (no findings at or above `--fail-on`, non-failing commands including `health`, `find`, `init`, `packs`, `fix`, `explore` on `q`/`Esc`, and `fix -i` `Esc` cancel) |
| `1` | Findings met or exceeded `--fail-on` severity threshold |
| `2` | CLI usage, configuration (`kndo.toml`), git, IO error, non-TTY `fix -i` / `explore`, `explore --format json`, or `Ctrl-C` in interactive modes |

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
