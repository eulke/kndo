# Deterministic Autofix Guide (`kndo fix`)

`kndo fix` repairs findings that have a **100% deterministic, unambiguous source edit**, modeled after `ruff --fix`, `biome check --write`, and `cargo fix`.

---

## Safety Guarantees

1. **Two explicit tiers (`Safe` vs `Unsafe`).** By default, `kndo fix` applies **only `Safe` fixes**. Opt-in fixes that can affect dynamic loading, reflection, or symbol naming require `--unsafe`.
2. **Tree-sitter syntax guard.** Before writing any modified file to disk, `kndo` re-parses the resulting bytes with that language's Tree-sitter grammar. If an edit introduces even a single new parse error (`ERROR` / missing node), the edit is automatically rejected and reported as `skipped (syntax guard)` — the original file stays untouched. Passed edits show `tree-sitter-<lang>: 0 errors` in `fix -i` review cards.
3. **Manifest parse validation.** Removing a dependency from `package.json`, `Cargo.toml`, or `pyproject.toml` is validated with `serde_json` / `toml` before writing (including stripping trailing commas in JSON when deleting the last item), surfacing `JSON valid` or `TOML valid` badges in `fix` summaries and `fix -i` review cards.
4. **Multi-file atomicity & atomic disk writes.** Multi-file fixes (such as Go package-wide unexport renames) succeed or skip as one unit, and modified files are written via sibling temp file + atomic `rename`.
5. **Preview first.** `--dry-run` computes the exact edits, runs the syntax guard, and prints a diffstat and unified diff (capped at 40 lines unless `--full` is passed) without touching disk.

---

## Usage

```sh
# 1. Preview diffstat and unified diff without modifying any files
kndo fix . --dry-run

# 2. Apply Safe fixes only
kndo fix .

# 3. Interactive review (shows a DiffReviewer card per fix with word-diff & verification badge)
kndo fix . -i

# 4. Fixed-point cascade (re-runs via warm DiskIrCache to clean newly orphaned code/deps)
kndo fix . --cascade

# 5. Include Unsafe fixes (unused deps, fields/variants, Go renames, private-type promotion)
kndo fix . --unsafe --cascade

# 6. Only fix files touched in your current PR
kndo fix . --since origin/main --cascade

# 7. Edit files in place without deleting whole unused files
kndo fix . --no-delete-files
```

---

## Interactive Review (`-i`)

`kndo fix -i` presents an inline `DiffReviewer` card for each eligible fix, showing the `safe`/`unsafe` pill, file path and line number, word-diff hunk, syntax/manifest verification badge (`tree-sitter-<lang>: 0 errors`, `JSON valid`, or `TOML valid`; omitted for file deletions), and action list.

| Key | Action |
|---|---|
| `y` | Apply this fix |
| `n` | Skip this fix |
| `a` | Apply this and all remaining `Safe` fixes (shown when the current fix is `Safe` and more `Safe` fixes remain; under `--unsafe`, `Unsafe` fixes still prompt individually) |
| `q` | Stop review early, applying already-confirmed fixes (including trailing `Safe` fixes covered by an earlier `a`) and exiting `0` |
| `↑` / `↓` / `j` / `k` / `Tab` / `Shift-Tab` / `1`–`4` + `Enter` | Move between action rows and confirm the highlighted action |
| `Esc` | Cancel the interactive session with **zero** files modified (exits `0`) |
| `Ctrl-C` / EOF | Interrupt and exit `2` without applying that round |

- **Non-TTY behavior:** when eligible fixes exist, `kndo fix -i` requires an interactive terminal and exits `2` otherwise (if `0` eligible fixes exist, it exits `0` without requiring a TTY).
- **`--cascade -i`:** after applying a non-cancelled round, `kndo` re-opens the workspace and prompts for newly exposed fixes (up to 10 passes).

---

## What Gets Fixed

### `Safe` (applied by default)

| Check | Languages / Scope | Edit performed |
|---|---|---|
| `unused` (file) | All languages (non-generated, `Certain`) | Deletes the unreachable file (disable with `--no-delete-files`) |
| `unused` (symbol) | TS/JS, Rust, Go, Python, Java, Kotlin, Swift | Removes undecorated top-level/method declaration together with contiguous doc-comments (`///`, `/** ... */`, `//`, `#`) |
| `unused` (CSS) | CSS | Removes unused `--custom-property`, `@keyframes`, or `.class` rule (only when sole selector — shared `.live, .dead` rules are never touched) |
| `internal-only` | TS/JS, Rust, Java, Kotlin, Swift | Narrows visibility (`export fn` → `fn`, `pub` → private or `pub(crate)`, `public` → package-private/`internal`) |
| `cyclic` (type-only edge) | TypeScript / JS | Converts `import { Foo } from './a'` → `import type { Foo } from './a'` when every direct reference across that cycle edge is in a type position |

### `Unsafe` (requires `--unsafe`)

| Check | Languages / Scope | Edit performed |
|---|---|---|
| `unused-dependency` | `package.json`, `Cargo.toml`, `pyproject.toml` | Surgically removes the unused dependency entry while preserving formatting and comments |
| `unused` (fields, enum variants, decorated symbols) | All languages | Removes the member (adjusting trailing commas) or decorated declaration |
| `internal-only` (Go) | Go | Renames `Foo` → `foo` at the declaration and every resolved package reference site (only when no collision or keyword conflict exists) |
| `private-type-leak` | TS/JS, Rust, Java, Kotlin, Swift | Promotes the leaked private type to public (`export`, `pub`, `public`) |

### Intentionally Diagnostic-Only (Never Autofixed)

- `cyclic` (runtime value cycles), `duplicate`, `test-only`, `undeclared-dependency`, `unresolved-import`, `version-skew`, `untested`, `crap`, `boundary`, `metric`, `pattern` — these require an architectural or domain decision rather than a mechanical edit.

---

## How `--cascade` Works

Deleting one dead piece of code often exposes more dead code (for example, deleting an unreachable file `src/orphan.ts` in Round 1 reveals that `left-pad` in `package.json` is now an `unused-dependency` in Round 2).

With `--cascade`, `kndo` re-opens the workspace using `.kndo/cache/ir-v1.bin` (~15–30 ms warm rebuild) and repeats until no more eligible fixes remain (capped at 10 iterations for safety).
