# CLI Reference & CI Recipes

Every `kndo` command runs over the exact same resolved `CodeGraph` and incremental IR cache (`.kndo/cache/ir-v1.bin`). Running `kndo` with no subcommand defaults to `kndo check .` (while honoring global flags). `kndo --help` and `kndo help` render the grouped command overview; pass `<subcommand> --help` or `kndo help <subcommand>` for subcommand-specific flags (place global flags before `help` when using `kndo help`).

---

## Global Options

| Flag | Default | Description |
|---|---|---|
| `--full` | `false` | Expand output with source snippets (`-->`/`^^^`), fix rationale, the whole unified diff (`fix`), `(extends: ...)` inheritance (`packs`), and all undetected packs in active ecosystems (`init`) |
| `--dig` | `false` | Include resolution telemetry, stable 16-char finding IDs, unparsed spans (`health`), full `trace` node labels, and uncapped `impact` trees (overrides `--full` if both are passed) |
| `--format <FMT>` | `text` | Output format: `text`, `json`, `markdown`, or `html` (`kndo check` also takes `sarif`) |
| `--color <WHEN>` | `auto` | Color mode: `auto`, `always`, or `never` (honors `NO_COLOR`, `CLICOLOR`/`CLICOLOR_FORCE`, `TERM=dumb`, `SURCO_LOOK`, `SURCO_GLYPHS=ascii`, and `COLUMNS`) |
| `--no-cache` | `false` | Bypass `.kndo/cache/ir-v1.bin` and re-extract from scratch (`--format json` is byte-identical; text output reflects timing and `warm` vs `no-cache` telemetry) |

---

## Commands

### `kndo init [PATH]`

Inspects manifests, files, imports, and markers in `PATH`, notes auto-detected built-in packs, and writes a clean `kndo.toml` (`[pack]`, `[overrides]`, `# auto_packs = false`).

```sh
kndo init .            # create kndo.toml and show detected rule packs checklist (refuses to overwrite)
kndo init . --dry-run  # print raw kndo.toml in text mode (or checklist/JSON under markdown, html, json)
kndo init . --force    # overwrite existing kndo.toml
kndo init . --full     # include all undetected packs in active ecosystems
```

### `kndo packs [PATH]` & `kndo packs inspect <ID>`

Lists the built-in rule pack catalog alongside any local `.kndo/packs/*.toml` packs, marking detected and active packs, or inspects one pack's resolved DAG inheritance chain and effective rules.

```sh
kndo packs .                           # list built-in + local .kndo/packs/*.toml packs
kndo packs . --detected                # show only auto-detected built-in packs
kndo packs . --full                    # include `(extends: ...)` inheritance chains
kndo packs . --format json             # machine-readable catalog
kndo packs inspect nextjs              # inspect DAG extends chain & rules summary
kndo packs inspect arch --path .       # inspect a local .kndo/packs/arch.toml pack
kndo packs inspect nextjs --format json
```

### `kndo check [PATH]`

Runs static analysis checks and renders findings (`text`, `json`, `markdown`, `html`, or SARIF v2.1.0 with `sarif`).

The first line is the verdict: `failed` when findings reach `--fail-on` (exit `1`), `finished` otherwise, with the count measured against that threshold, the run time, and the cache state. The line under it says how much of the graph resolved, over how many files and symbols. When kndo finds no entry point, a line under those says so: any reference then counts as use, even one from unused code, so only code nothing refers to is reported unused (`--format json` gives `health.live_files`, the files reached from an entry point, as `0`). A run without findings prints those lines and nothing else.

Findings follow in four piles, sorted by what they ask of you. A pile with nothing in it is left out.

| Pile | Holds | Default view |
|---|---|---|
| `fix now` | findings with a safe fix | one row per check with the lines its fixes add and remove, then `kndo fix --dry-run <path>` |
| `review` | warnings and errors without a safe fix | every finding, two lines each |
| `one cause` | findings that name the same outside thing (an import, a package), at least two of them | the cause once, its first place and source line, where the rest sit, then `kndo check <path> --only <check>` |
| `noted` | info findings that ask for nothing | one row per check with where they sit, then `kndo check <path> --only <checks>` |

A finding always reads as two lines: the message, then `path:line`, the owner (`› Type`) when it has one, the check, the confidence, and `safe fix`/`unsafe fix` when kndo planned one. Every command the page prints repeats the path and the flags you passed.

A reference from code that is itself `unused` does not count as use. A finding that holds only because of such code says so (``function `window_of` is only used by `windowed`, which is unused``), is never more confident than the `unused` findings it names, and lists their ids in `depends_on` under `--format json`. A `private-type-leak`, `version-skew`, `duplicate` or `undeclared-dependency` finding keeps its message and lists under `resolved_by` the findings whose fixes together end it, when it holds only while code they remove or narrow stays. An unused file that used code imports names that file instead (``file `src/stale.ts` is imported by `src/main.ts`, which uses nothing from it``) and gets no fix; `--full` says `no fix` with ``remove the import in `src/main.ts` first``. So does an `unused` or `internal-only` symbol that an import in used code still names, since removing or narrowing it breaks that import.

- **`--only <checks>`**: every finding of those checks as two-line rows, under the same piles.
- **`--full`**: every pile opened. Warnings and errors show their source (`-->`/`^^^`), then `used by` and `uses` (with the `kndo used-by`/`kndo uses` command), the `fix` or why there is `no fix`, the inline `kndo-ignore` comment that would `keep it` (when the finding has a line to put it above), and the stable `id`. A `one cause` group shows its source once and then one `path:line` per finding. Info findings stay two-line rows; a duplicate's message says where the other body is.
- **`--dig`**: everything `--full` prints, plus the `graph & resolution` section (files, packs, references, resolved) and the id on every row.
- **`--only cyclic` (or `--only cycle`)**: flowchart diagram (`-->` load-time, `-.->` type-only edge) and edge breakdown (`--full` opens the findings as above; `--dig` adds resolution telemetry).
- **`--diff` and `--baseline`**: added findings as the same two-line rows (`--dig` adds ids), and the ids of fixed findings.

```sh
kndo check .
kndo check . --full
kndo check . --only unused,cyclic,unused-dependency,boundary,metric,pattern
kndo check . --min-confidence probable --fail-on warning
kndo check . --since origin/main
kndo check . --diff origin/main --format sarif
kndo check . --staged
kndo check . --baseline --format sarif
kndo check . --pack nextjs --pack ./packs/team.toml
kndo check . --coverage coverage/lcov.info --crap-threshold 25
```

**Key flags:**

| Flag | Default | Description |
|---|---|---|
| `--since <GIT_REF>` | — | Fast PR mode: keep only findings in files modified since `<GIT_REF>` plus uncommitted changes |
| `--diff <GIT_REF>` | — | Full two-snapshot semantic diff comparing `HEAD` against `<GIT_REF>` |
| `--staged` | `false` | Analyze the git staged index instead of the working tree |
| `--baseline` | `false` | Report only new findings compared to `.kndo/baseline.json` |
| `--only <LIST>` | all (15) | Comma-separated subset of checks (`unused`, `internal-only`, `test-only`, `cyclic`, `unused-dependency`, `undeclared-dependency`, `unresolved-import`, `version-skew`, `private-type-leak`, `duplicate`, `untested`, `crap`, `boundary`, `metric`, `pattern`) |
| `--min-confidence <LVL>` | `possible` | Minimum confidence to report: `certain`, `probable`, or `possible` |
| `--fail-on <SEV>` | `info` | Minimum severity that causes exit code `1`: `error`, `warning`, `info`, or `none` |
| `--coverage <FILE>` | — | Ingest coverage report(s) to enable `untested` and `crap` (auto-detects LCOV, GoCover, Cobertura XML, JaCoCo XML; repeatable) |
| `--crap-threshold <N>` | `30.0` | CRAP complexity-risk threshold |
| `--pack <ID_OR_FILE>` | — | Enable a built-in pack ID (e.g. `react`, `nextjs`) or `.toml`/`.json` file (repeatable) |

`kndo check` also accepts the global `--format sarif` (SARIF v2.1.0, including `--diff` and `--baseline`); every other command rejects it.

### `kndo fix [PATH]`

Deterministically fixes eligible findings with Tree-sitter and manifest verification. A dry run names every planned fix, grouped by check, and the findings it leaves alone with the reason. Every fix is planned from one analysis and written in one go. After writing, kndo says what is left, read from that same analysis: how many findings remain once the written fixes and the code they remove are gone. See [AUTOFIX.md](AUTOFIX.md#reading-the-page) for the page, safety tiers, and the `-i` card.

```sh
kndo fix . --dry-run            # name every planned fix without writing (--full adds the whole diff)
kndo fix .                      # write Safe fixes, then say what is left
kndo fix . -i                   # decide each fix on a card
kndo fix . --no-delete-files    # edit existing files without deleting unreachable files
kndo fix . --since origin/main
kndo fix . --unsafe --pack ./packs/team.toml
```

### `kndo health [PATH]`

How far kndo resolved the project, and what there is to clean. The first line gives the share of references resolved, the files, and the symbols; its mark is a caution only when the page shows why (an ambiguous reference, or a language where nothing resolved).

Three tables follow:

- **references**: the bar under the first line split into references to the project, external ones, and ambiguous ones kndo could not pin to one target, each row led by the glyph that draws its part, with its count and share (the shares add up to 100%). Locals stand under them, not counted.
- **language**: each language's files, the share of its references that resolved, and that share as a bar. A language where nothing resolved says so.
- **to clean**: unused symbols out of all symbols, unused files out of all files, and import cycles, each with how many have a safe fix.

`next` offers `kndo fix --dry-run --only <checks>` when a safe fix exists, and `kndo check` for every finding, with the path you typed. `--dig` adds the spans kndo could not parse. `--format json` prints the `Health` object.

```sh
kndo health .
kndo health . --dig
kndo health . --format json
```

### `kndo baseline [PATH]`

Saves the current finding IDs to `.kndo/baseline.json`. Commit this file to adopt `kndo` incrementally on legacy codebases — future `kndo check . --baseline` runs only fail on newly introduced findings.

### Graph Navigation

All navigation commands accept selectors of the form `path`, `path#Symbol`, or `path#Owner.member` (plus `--root <PATH>` and global `--format text|json|markdown|html`). A place in a file reads `path:43`, or `path:43-58` for a range.

- `find` says how many files and symbols match, then one row per match: its kind, its name inside its file (`Surface.curtain`), and `path:line`, in rank order. `next` offers `kndo used-by` for the first match; at `--limit` it counts the first matches and offers a larger limit. With no match it says so and what to try.
- `used-by` opens with the node and how many references it has in how many files, then how many come from outside tests and from tests (by the referring file's role). One group per referring file follows, largest first: the file and its count, then the referring symbols with their counts and where the first one is. By default the largest three files outside tests show, the node's own file as one line, and a last line counts the files and references left out, tests included. `--full` lists every file, outside tests first, with the line of every reference. A file selector lists the files that import it.
- `uses` reads the other way: the files and symbols the node refers to, with how many references go to each. Its lines are in the node's own file, so the page leaves them out (`--format json` keeps them); `--full` lists every file and symbol.
- `describe` names the node by its place (`path:43-58 › Symbol`), kind and visibility; a file by its path and length.
- `trace` renders a dependency flowchart (`--dig` expands node labels to full selectors).
- `impact` renders a transitive blast-radius tree; each direct reference reads `path:line › Symbol` (capped at 60 nodes unless `--dig` is passed).

`--format json` keeps each command's data as it was: `find` the matches, `used-by`/`uses` one `{from, to, line}` edge per reference, `describe` the node.

```sh
kndo find Router --kind type --limit 20
kndo describe src/router.ts#Router.dispatch
kndo uses src/index.ts#main
kndo used-by src/router.ts#Router.dispatch
kndo trace src/index.ts#main src/db.ts#Pool.query
kndo impact src/router.ts#Router
```

### `kndo explore [PATH]`

The findings as a queue to work through, full screen. The trail reads `kndo › <project> › triage`, and the counts at the top right are `kndo check`'s verdict.

- The list holds the piles `kndo check` sorts findings into, in the order you work them: `review`, `fix now`, `one cause`, `noted`. Each pile is a heading with its count. The pile the pointer is in shows every row; beside the detail, every other pile shows its first three rows and `… N more`. `one cause` lists one row per cause and `noted` one row per check; `Enter` opens a group to its findings.
- From `102` columns the list is a rail on the left third, and the pointed finding opens beside it as `kndo check --full` opens it: the message, the source with its caret, `used by`, `uses`, the `fix` or why there is `no fix`, the comment that would `keep it`, and the `id`. Below `102` columns the list is the only pane, and `Enter` opens the pointed finding under its row.
- `2` lists files under their directory and `3` lists symbols under their file; `1` comes back to the queue.
- Two keys write, and nothing else does. `f` shows the pointed finding's fix on the card `kndo fix -i` shows, with a `with` line for each fix it needs (the fixes that remove the code its finding depends on), and `y` writes them together through the same syntax guard; a finding without a fix says why, in `kndo check --full`'s words. `s` asks for a one-line reason and writes the inline `kndo-ignore` comment that keeps the finding (see [Rule Packs §6](RULE_PACKS.md#6-overrides--inline-kndo-ignore)). An empty reason or `Esc` writes nothing. After either write the project is analysed again and the queue updates.
- The legend names only the keys that work on the pointed row, after where the pointer is: `review 2 of 4`.
- Requires an interactive TTY and at least `60x14` cells. Exits `2` without a TTY or with `--format json`.

| Key | Action |
|---|---|
| `↑` / `↓` / `j` / `k` / `Home` / `End` | Move the pointer |
| `Enter` | Open or close a group; below `102` columns, open or close the pointed row under it |
| `f` | The pointed finding's fix on the `kndo fix -i` card (`y` writes it, `Esc` writes nothing) |
| `s` | Keep the pointed finding with an inline `kndo-ignore` comment and your reason |
| `u` / `b` / `i` | What the pointed row uses, what uses it, what changing it reaches |
| `PageUp` / `PageDown` | Scroll the detail |
| `/` | Filter the list by path, name, check, or words of a message; the trail shows it |
| `1` / `2` / `3` | Triage, files, symbols |
| `?` | The keys |
| `Esc` | Back one step: from `u`/`b`/`i`, from an opened row, from the filter, then leave (`exit 0`) |
| `q` | Leave (`exit 0`) |
| `Ctrl-C` | Interrupt and exit (`exit 2`), restoring the terminal |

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

### GitHub Actions — SARIF Code Scanning Upload (`--format sarif`)

```yaml
- name: Generate SARIF report
  run: ~/.local/bin/kndo check . --baseline --format sarif --fail-on none > kndo.sarif
- name: Upload SARIF to GitHub Code Scanning
  uses: github/codeql-action/upload-sarif@v3
  with:
    sarif_file: kndo.sarif
```

### Pre-commit Hook (Staged Index Only)

```sh
kndo check . --staged --min-confidence probable --fail-on warning
```
