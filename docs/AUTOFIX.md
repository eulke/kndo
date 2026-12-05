# Deterministic Autofix Guide (`kndo fix`)

`kndo fix` repairs findings that have a **100% deterministic, unambiguous source edit**, modeled after `ruff --fix`, `biome check --write`, and `cargo fix`.

---

## Safety Guarantees

1. **Two explicit tiers (`Safe` vs `Unsafe`).** By default, `kndo fix` applies **only `Safe` fixes**. Opt-in fixes that can affect dynamic loading, reflection, or symbol naming require `--unsafe`.
2. **Tree-sitter syntax guard.** Before writing any modified file to disk, `kndo` re-parses the resulting bytes with that language's Tree-sitter grammar. If an edit introduces even a single new parse error (`ERROR` / missing node), the edit is rejected and named under `skipped` with the reason, and the original file stays untouched. The line under the page's headline says what the guard read (`all 40 edits parse with 0 syntax errors (tree-sitter-rust)`); after writing, kndo reads each written file again (`parsed again`).
3. **Manifest parse validation.** Removing a dependency from `package.json`, `Cargo.toml`, or `pyproject.toml` is validated with `serde_json` / `toml` before writing (including stripping trailing commas in JSON when deleting the last item), said as `JSON valid` or `TOML valid` on the page and on the `fix -i` card.
4. **Multi-file atomicity & atomic disk writes.** Multi-file fixes (such as Go package-wide unexport renames) succeed or skip as one unit, and modified files are written via sibling temp file + atomic `rename`, keeping their permissions. Every path is checked to stay inside the project before anything is written. If a write or deletion fails partway (a read-only directory, say), every file the run already wrote or deleted is put back as it was, and the error names the file that failed and any it could not put back.
5. **Preview first.** `--dry-run` computes the exact edits, runs the syntax guard, and names every planned fix without touching disk. `--full` adds the whole unified diff.

---

## Usage

```sh
# 1. Name every planned fix without modifying any files (--full adds the whole diff)
kndo fix . --dry-run

# 2. Write Safe fixes only, then see what is left
kndo fix .

# 3. Decide each fix on a card: the finding, where it is, the change, the guard's verdict
kndo fix . -i

# 4. Include Unsafe fixes (unused deps, fields/variants, Go renames, private-type promotion)
kndo fix . --unsafe

# 5. Only fix files touched in your current PR
kndo fix . --since origin/main

# 6. Edit files in place without deleting whole unused files
kndo fix . --no-delete-files
```

---

## Reading the Page

A dry run opens with `◌ <project> · dry run · 40 safe fixes in 30 files · nothing written`, then the lines the fixes add and remove and what the syntax guard read. Every planned fix is named, grouped by check in the order `kndo check` lists them:

- A group whose fixes each edit one line in place (`make private · 31 internal-only in 21 files`) lists one row per file with the names it edits.
- Any other group (`remove · 9 unused`) lists one row per fix, largest first: `path:line`, what it removes (``method `push_commit` ``), and its lines.
- `left alone` names the findings kndo will not edit, with the reason (``4 unused are `probable`: kndo edits only what it is certain about``).
- `left out` names the unsafe fixes a run without `--unsafe` does not write; `skipped` names the fixes kndo could not write, with the reason.
- `next` gives the commands to write them, decide each one (`-i`), or read the whole diff (`--dry-run --full`), with your path and flags.

After writing, the page opens with `✓ <project> · finished · 40 fixes written in 30 files`, and `what is left` says how many findings the fixes leave: the findings of the one analysis the fixes were planned from, minus those the written fixes answer, those whose code a written fix removes, and those that held only because of findings that are all gone. kndo does not analyse the project again to say it; `kndo check` afterwards reports the same findings, repeats and all. There are three exceptions. The page names the first two once the write changed code. A metric is kept as it was measured, and the next `kndo check` measures it again. In a project where kndo finds no entry point, any reference counts as use, even one from code a fix removes, so code that only the removed code used shows on the next `kndo check`; `kndo check` says it found no entry point under its first two lines. The third the page cannot name. A call kndo cannot resolve because two types declare a member of that name resolves once a fix removes one of the two, and the next `kndo check` reports what follows from it: a method only tests call, for one. A dry run writes nothing and has no `what is left`.

```text
what is left · 273 findings: 86 warnings, 187 info
  the 4 `probable` unused and the 77 unresolved-import are as they were
```

---

## Interactive Review (`-i`)

`kndo fix -i` asks about each eligible fix on a card under `◆ kndo fix · needs you · fix 1 of 40 · safe`. The card opens with the finding's message, then where it is (`path:line › Owner · check · confidence`), then the lines the edit changes, then what the guard found (`verified  the file parses with 0 syntax errors after the edit (tree-sitter-rust)`, or `package.json is JSON valid after the edit`). A longer change shows two lines above the finding's line and three from it on, and says how many lines it leaves out; `kndo fix --dry-run --full` prints them all. Each option says what choosing it does. Chosen fixes are written when the review ends, and the page that follows names the ones you skipped under `skipped by you`. A fix that needs one you skipped gets no card, since kndo would not write it; the page lists it under `skipped` with what it needed.

| Key | Action |
|---|---|
| `y` | Choose this fix |
| `n` | Skip this fix |
| `a` | Choose this and every `Safe` fix after it (shown when the current fix is `Safe` and more `Safe` fixes remain; under `--unsafe`, `Unsafe` fixes still prompt individually) |
| `q` | Stop the review, write the fixes chosen so far (including trailing `Safe` fixes covered by an earlier `a`), and exit `0` |
| `↑` / `↓` / `j` / `k` / `Tab` / `Shift-Tab` / `1`–`4` + `Enter` | Move between action rows and confirm the highlighted action |
| `Esc` | Cancel the interactive session with **zero** files modified (exits `0`) |
| `Ctrl-C` / EOF | Interrupt and exit `2` without writing anything |

- **Non-TTY behavior:** when eligible fixes exist, `kndo fix -i` requires an interactive terminal and exits `2` otherwise (if `0` eligible fixes exist, it exits `0` without requiring a TTY).

---

## What Gets Fixed

### `Safe` (applied by default)

| Check | Languages / Scope | Edit performed |
|---|---|---|
| `unused` (file) | All languages (non-generated, `Certain`) | Deletes the unreachable file (disable with `--no-delete-files`). A file that used code still imports gets no fix: remove that import first |
| `unused` (symbol) | TS/JS, Rust, Go, Python, Java, Kotlin, Swift | Removes undecorated top-level/method declaration together with contiguous doc-comments (`///`, `/** ... */`, `//`, `#`). A symbol that an import in used code names gets no fix: remove that import first |
| `unused` (CSS) | CSS | Removes unused `--custom-property`, `@keyframes`, or `.class` rule (only when sole selector — shared `.live, .dead` rules are never touched) |
| `internal-only` | TS/JS, Rust, Java, Kotlin, Swift (`Certain`) | Narrows visibility (`export fn` → `fn`, `pub` → private or `pub(crate)`, `public` → package-private/`internal`), to the file when only the file uses the symbol once the unused code its finding depends on goes. A symbol that an import in another used file names gets no fix |
| `cyclic` (type-only edge) | TypeScript / JS | Converts `import { Foo } from './a'` → `import type { Foo } from './a'` when every direct reference across that cycle edge is in a type position and the cycle's files load no other cycle without it |

### `Unsafe` (requires `--unsafe`)

| Check | Languages / Scope | Edit performed |
|---|---|---|
| `unused-dependency` | `package.json`, `Cargo.toml`, `pyproject.toml` | Surgically removes the unused dependency entry while preserving formatting and comments |
| `unused` (fields, enum variants, decorated symbols) | All languages | Removes the member (adjusting trailing commas) or decorated declaration |
| `internal-only` (Go) | Go | Renames `Foo` → `foo` at the declaration and every resolved package reference site (only when no collision or keyword conflict exists) |
| `private-type-leak` | TS/JS, Rust, Java, Kotlin, Swift | Promotes every private type the finding names to public (`export`, `pub`, `public`) in one fix, or writes none when one of them has no edit |

A finding that lists `depends_on` gets its fix written only together with a fix that removes the code of each finding it depends on, its own or one that removes the code it sits in, and that fix is as unsafe as the safest such fix: kndo never removes what code that stays still uses. The rule holds when the fixes are written, whoever writes them (`kndo fix`, `kndo fix -i`, `kndo explore`, MCP `apply_fixes`): a fix the syntax guard or an overlap turns back, or one you skip, turns back the fixes that need it, before anything is written. Each is listed under `skipped` with what it needed (``needs the fix for `src/stale.ts`, which is not written``).

### Intentionally Diagnostic-Only (Never Autofixed)

- `cyclic` (runtime value cycles), `duplicate`, `test-only`, `undeclared-dependency`, `unresolved-import`, `version-skew`, `untested`, `crap`, `boundary`, `metric`, `pattern` — these require an architectural or domain decision rather than a mechanical edit.

---

## What One Run Leaves

One analysis already reports what fixing it leaves behind: code and files only unused code uses or imports, dependencies only unused code imports, and types only an internal-only signature exposes, each listing in `depends_on` the findings it goes with. So `kndo fix` plans every fix from one analysis and writes them in one go, and where kndo finds an entry point, what it writes leaves no finding that analysis did not name. The exception is a call two members could answer: once a fix removes one of them the call resolves, and what follows from it first shows on the next `kndo check`. A fix whose edits sit in code another fix of the same run removes goes with that code: it is not written and not skipped, and a dry run names it under `removed with the code they sit in` (`--format json` lists it under `covered`, with the code it sits in). Two removals that overlap, such as two neighbouring entries of a manifest, are written as one removal under the syntax guard. A fix can still be skipped, for example an edit that overlaps an edit that is no removal, or two removals the guard rejects once joined; its reason says to run `kndo fix` again. In `--format json` each skipped or covered fix carries a `kind` beside its `reason`: `overlap` (the next run writes it), `missing-dependency`, `syntax-guard`, `unsafe-path`, `unreadable`, `invalid-edit`, or `covered`. A finding that other findings resolve gets no fix of its own: a leak through an export the same report says to remove or narrow ends with that fix, and its type is not promoted.
