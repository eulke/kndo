//! One analysis says everything a round of fixes leaves behind: after writing
//! every fix planned for the first report, in one round, a second analysis of
//! the edited project holds exactly what `remaining_findings` reads from the
//! first report, ids and all: its findings minus the ones whose fix was
//! written, minus the ones whose subject sat inside code a written fix
//! removed. Nothing new, nothing else missing, and no fix removes what code
//! that stays still uses, nor leaves an import that stays naming nothing.
//! Each project pairs a fix with the checks its edit could change, and runs
//! as `kndo fix` and as `kndo fix --unsafe`. It holds only where kndo finds
//! an entry point: without one any reference counts as use, so code only
//! removed code used first shows in the second analysis. It does not hold
//! for a call two members could answer: once a fix removes one of them the
//! call resolves, and what follows from it first shows in the second.
#![cfg(test)]

use kndo::analyze::CheckOptions;
use kndo::{
    Check, Confidence, DiskSource, Finding, FindingId, Fix, FixOptions, FixOutcome,
    ImportResolution, ImportShape, Kndo, Report, Visibility, Workspace, remaining_findings,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

fn open(dir: &Path) -> Workspace {
    Kndo::builder()
        .source(DiskSource::new(dir).unwrap())
        .no_cache()
        .build()
        .unwrap()
}

/// One round of `kndo fix` on a project: the report it read, what it
/// wrote, the report of the edited project, and the imports that named a
/// symbol before the round and name nothing after it.
struct Round {
    first: Report,
    written: FixOutcome,
    /// What the library says the round leaves, read from `first`.
    remaining: Vec<Finding>,
    second: Report,
    dangling: Vec<String>,
}

impl Round {
    fn finding(&self, rendered: &str) -> Option<&Finding> {
        self.first
            .findings
            .iter()
            .find(|f| f.subject.render() == rendered)
    }

    fn wrote_fix_for(&self, rendered: &str) -> bool {
        self.finding(rendered).is_some_and(|f| {
            self.written
                .applied
                .iter()
                .any(|fix| fix.finding_id == f.id)
        })
    }
}

/// Writes `files`, analyses once, writes every fix planned for that report
/// (the unsafe ones too when `include_unsafe`) in one round, analyses again.
fn one_round(files: &[(&str, &str)], include_unsafe: bool) -> Round {
    let dir = tempfile::tempdir().unwrap();
    for (path, text) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let ws = open(dir.path());
    let first = ws.check(CheckOptions::default());
    let opts = FixOptions {
        include_unsafe,
        ..FixOptions::default()
    };
    let fixes = ws.plan_fixes_for_report(&first, &opts).unwrap();
    let written = ws
        .apply_selected_fixes(&first.findings, &fixes, false)
        .unwrap();
    let remaining = remaining_findings(&ws, &first.findings, &written.applied);
    let edited = open(dir.path());
    let second = edited.check(CheckOptions::default());
    let after = import_bindings(&edited);
    let dangling = import_bindings(&ws)
        .into_iter()
        .filter(|(binding, named)| *named && after.get(binding) == Some(&false))
        .map(|(binding, _)| binding)
        .collect();
    Round {
        first,
        written,
        remaining,
        second,
        dangling,
    }
}

/// Every name an import binds or re-exports, as `file: specifier name`, and
/// whether a file the import resolves to declares a symbol by that name that
/// the import can see: any in its own file, one visible beyond its file in
/// another.
fn import_bindings(ws: &Workspace) -> BTreeMap<String, bool> {
    let graph = ws.graph();
    let mut bindings = BTreeMap::new();
    for file in &graph.files {
        for (import, resolution) in file.ir.imports.iter().zip(&file.import_resolutions) {
            let (ImportShape::Bindings(names) | ImportShape::Reexport(names)) = &import.shape
            else {
                continue;
            };
            for name in names {
                let named = matches!(resolution, ImportResolution::Files(targets)
                if targets.iter().any(|&t| graph.file(t).ir.symbols.iter().any(|s| {
                    (s.name == name.imported || s.exported_as.as_ref() == Some(&name.imported))
                        && (t == file.id || s.visibility > Visibility::File)
                })));
                let binding = format!("{}: {} {}", file.path, import.specifier, name.imported);
                bindings.insert(binding, named);
            }
        }
    }
    bindings
}

fn describe(f: &Finding) -> String {
    format!("{} {}: {}", f.check.as_str(), f.subject.render(), f.message)
}

/// Asserts the invariant of this file on `round`.
fn assert_holds(round: &Round, mode: &str) {
    let written = &round.written.applied;
    let fixed: BTreeSet<&FindingId> = written.iter().map(|fix| &fix.finding_id).collect();
    let expected: BTreeSet<&FindingId> = round.remaining.iter().map(|f| &f.id).collect();
    let gone = |f: &Finding| !expected.contains(&f.id);
    let second: BTreeSet<&FindingId> = round.second.findings.iter().map(|f| &f.id).collect();
    let new: Vec<String> = round
        .second
        .findings
        .iter()
        .filter(|f| !expected.contains(&f.id))
        .map(describe)
        .collect();
    let missing: Vec<String> = round
        .first
        .findings
        .iter()
        .filter(|f| expected.contains(&f.id) && !second.contains(&f.id))
        .map(describe)
        .collect();
    // A fix whose finding depends on code that stays removes what it uses.
    let orphaned: Vec<String> = round
        .first
        .findings
        .iter()
        .filter(|f| fixed.contains(&f.id))
        .flat_map(|f| {
            f.depends_on.iter().filter_map(move |d| {
                let dependency = round.first.findings.iter().find(|g| &g.id == d)?;
                (!gone(dependency)).then(|| format!("{} <- {}", describe(f), describe(dependency)))
            })
        })
        .collect();
    assert!(
        new.is_empty() && missing.is_empty() && orphaned.is_empty() && round.dangling.is_empty(),
        "{mode}: one round broke the invariant\nnew:\n{}\nmissing:\n{}\nwritten while what it \
         depends on stays:\n{}\nimports naming nothing:\n{}\nwritten: {:?}\nskipped: {:?}",
        new.join("\n"),
        missing.join("\n"),
        orphaned.join("\n"),
        round.dangling.join("\n"),
        written.iter().map(|fix| &fix.title).collect::<Vec<_>>(),
        round.written.skipped
    );
}

/// Runs `files` through a round of `kndo fix` and one of `kndo fix --unsafe`,
/// asserts the invariant on each, and returns both rounds.
fn assert_one_round_holds(files: &[(&str, &str)]) -> (Round, Round) {
    let safe = one_round(files, false);
    assert_holds(&safe, "kndo fix");
    let unsafe_too = one_round(files, true);
    assert_holds(&unsafe_too, "kndo fix --unsafe");
    (safe, unsafe_too)
}

/// unused × unused (a chain, a dead cycle, the constructor of an unused
/// class), internal-only × unused (a caller in a live file, an unused file
/// importing it, an unused barrel re-exporting it, an unused exported
/// signature naming a type), unused-dependency × unused (an import in an
/// unused file, a `require` inside an unused function).
#[test]
fn typescript_unused_code_is_reported_with_what_only_it_uses() {
    let files = [
        (
            "package.json",
            "{\n  \"name\": \"one-round\",\n  \"private\": true,\n  \"main\": \"src/index.ts\",\n  \
             \"dependencies\": {\n    \"chalk\": \"5.0.0\"\n  },\n  \
             \"devDependencies\": {\n    \"left-pad\": \"1.0.0\"\n  }\n}\n",
        ),
        (
            "src/index.ts",
            "import { report } from './report';\n\
             import { Row, rowCount } from './rows';\n\
             export function main(): number {\n  \
               return report() + rowCount() + new Row().size();\n\
             }\n",
        ),
        (
            "src/report.ts",
            "import { tally } from './rows';\n\n\
             export function report(): number {\n  return 1;\n}\n\n\
             function windowed(): number {\n  return windowOf(2);\n}\n\n\
             function windowOf(n: number): number {\n  return n * 2;\n}\n\n\
             function ping(n: number): number {\n  return n > 0 ? pong(n - 1) : 0;\n}\n\n\
             function pong(n: number): number {\n  return ping(n);\n}\n\n\
             class Legacy {\n  constructor() {\n    setup();\n  }\n}\n\n\
             function setup(): void {}\n\n\
             function pad(): string {\n  const leftPad = require('left-pad');\n  \
               return leftPad('a', 3);\n}\n\n\
             function legacyTally(): number {\n  return tally();\n}\n",
        ),
        (
            "src/rows.ts",
            "export class Row {\n  size(): number {\n    return 2;\n  }\n}\n\n\
             export interface Cell {\n  n: number;\n}\n\n\
             function cellSize(): number {\n  const cell: Cell = { n: 1 };\n  return cell.n;\n}\n\n\
             export function rowCount(): number {\n  \
               return count() + tally() + shared().length + cellSize();\n}\n\n\
             export function legacyCell(): Cell {\n  return { n: 0 };\n}\n\n\
             export function count(): number {\n  return 1;\n}\n\n\
             export function tally(): number {\n  return 4;\n}\n\n\
             export function shared(): string {\n  return 'x';\n}\n",
        ),
        (
            "src/old.ts",
            "import { count } from './rows';\n\
             import chalk from 'chalk';\n\
             export function oldCount(): number {\n  return count() + chalk.length;\n}\n",
        ),
        ("src/barrel.ts", "export { shared } from './rows';\n"),
    ];
    let (_, unsafe_too) = assert_one_round_holds(&files);
    assert!(unsafe_too.wrote_fix_for("one-round -> chalk"));
    assert!(unsafe_too.wrote_fix_for("one-round -> left-pad"));
}

/// test-only × unused (an ambiguous call inside an unused function),
/// unused-dependency × unused (a qualified path inside an unused function),
/// unused × unused (a type only the field of an unused struct names).
#[test]
fn rust_unused_code_is_reported_with_what_only_it_uses() {
    let files = [
        (
            "Cargo.toml",
            "[package]\nname = \"one-round\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [dependencies]\nserde_json = \"1\"\n",
        ),
        (
            "src/main.rs",
            "mod footing;\nmod heading;\nmod marked;\n\nuse marked::Marked;\n\n\
             fn main() {\n    \
               println!(\"{} {}\", Marked { item: true }.size(), heading::Heading.is_item());\n}\n\n\
             fn listed(rows: &[Marked], from: usize) -> usize {\n    \
               let items_in =\n        \
                 |range: std::ops::Range<usize>| rows[range].iter().filter(|row| row.is_item()).count();\n    \
               items_in(from..rows.len())\n}\n\n\
             fn encoded() -> String {\n    serde_json::to_string(&1).unwrap_or_default()\n}\n\n\
             #[cfg(test)]\nmod tests {\n    use super::*;\n\n    \
               #[test]\n    fn marks_an_item() {\n        \
                 assert!(Marked { item: true }.is_item());\n    }\n}\n",
        ),
        (
            "src/marked.rs",
            "pub struct Marked {\n    pub item: bool,\n}\n\n\
             impl Marked {\n    pub fn size(&self) -> usize {\n        1\n    }\n\n    \
               pub(crate) fn is_item(&self) -> bool {\n        self.item\n    }\n}\n",
        ),
        (
            "src/footing.rs",
            "struct Footing {\n    above: Above,\n}\n\nstruct Above {\n    lines: usize,\n}\n",
        ),
        (
            "src/heading.rs",
            "pub struct Heading;\n\n\
             impl Heading {\n    pub fn is_item(&self) -> bool {\n        false\n    }\n}\n",
        ),
    ];
    let (safe, unsafe_too) = assert_one_round_holds(&files);
    assert!(unsafe_too.wrote_fix_for("one-round -> serde_json"));
    // Only an unsafe fix removes the field, but the struct's removal takes it.
    assert!(safe.wrote_fix_for("src/footing.rs#Above"));
}

/// unused × unused: an unused file goes with the unused files that import
/// it; one that used code imports stays, and so does what only it uses.
#[test]
fn typescript_an_unused_file_goes_only_with_its_importers() {
    let files = [
        (
            "package.json",
            "{\n  \"name\": \"one-round\",\n  \"private\": true,\n  \"main\": \"src/index.ts\"\n}\n",
        ),
        (
            "src/index.ts",
            "import { stale } from './stale';\nimport { run } from './run';\n\n\
             export function main(): number {\n  return run();\n}\n",
        ),
        (
            "src/run.ts",
            "export function run(): number {\n  return 1;\n}\n\n\
             export function forStale(): number {\n  return 2;\n}\n",
        ),
        (
            "src/stale.ts",
            "import { forStale } from './run';\n\n\
             export function stale(): number {\n  return forStale();\n}\n",
        ),
        (
            "src/old.ts",
            "import { older } from './older';\n\n\
             export function old(): number {\n  return older();\n}\n",
        ),
        (
            "src/older.ts",
            "export function older(): number {\n  return 3;\n}\n",
        ),
    ];
    let (safe, _) = assert_one_round_holds(&files);
    assert!(safe.wrote_fix_for("src/old.ts"));
    assert!(safe.wrote_fix_for("src/older.ts"));
    assert!(!safe.wrote_fix_for("src/stale.ts"));
    assert!(!safe.wrote_fix_for("src/run.ts#forStale"));
}

/// internal-only × internal-only: a type only the signature of an
/// internal-only function exposes is internal-only too, and both narrow in
/// one round. internal-only × unused: an export only an unused function in a
/// file with an unresolved import uses is probable, and nothing narrows it.
#[test]
fn typescript_internal_only_exports_narrow_in_one_round() {
    let files = [
        (
            "package.json",
            "{\n  \"name\": \"one-round\",\n  \"private\": true,\n  \"main\": \"src/main.ts\"\n}\n",
        ),
        (
            "src/main.ts",
            "import { area } from './shape';\nimport { kept } from './old';\n\n\
             export function main(): number {\n  return area() + kept();\n}\n",
        ),
        (
            "src/shape.ts",
            "export interface Shape {\n  side: number;\n}\n\n\
             export function makeShape(): Shape {\n  return { side: 2 };\n}\n\n\
             export function helper(): number {\n  return 3;\n}\n\n\
             export function area(): number {\n  return makeShape().side * helper();\n}\n",
        ),
        (
            "src/old.ts",
            "import { helper } from './shape';\nimport { gone } from './missing';\n\n\
             export function kept(): number {\n  return 1;\n}\n\n\
             function legacy(): number {\n  return helper() + gone();\n}\n",
        ),
    ];
    let (safe, _) = assert_one_round_holds(&files);
    assert!(safe.wrote_fix_for("src/shape.ts#makeShape"));
    assert!(safe.wrote_fix_for("src/shape.ts#Shape"));
    let helper = safe.finding("src/shape.ts#helper").unwrap();
    assert_eq!(helper.confidence, Confidence::Probable);
    assert!(!safe.wrote_fix_for("src/old.ts#legacy"));
    assert!(!safe.wrote_fix_for("src/shape.ts#helper"));
}

/// internal-only × unused: an export only its file and an unused function
/// in another file use narrows to its file, as the analysis weighs it.
#[test]
fn swift_internal_only_narrows_to_the_file_once_unused_code_goes() {
    let files = [
        (
            "Package.swift",
            "// swift-tools-version:5.7\nimport PackageDescription\n\n\
             let package = Package(\n    name: \"one-round\",\n    targets: [\n        \
               .executableTarget(name: \"App\", path: \"Sources/App\")\n    ]\n)\n",
        ),
        ("Sources/App/main.swift", "print(area() + kept())\n"),
        (
            "Sources/App/Shapes.swift",
            "public func area() -> Int {\n    return helper() * 2\n}\n\n\
             public func helper() -> Int {\n    return 3\n}\n",
        ),
        (
            "Sources/App/Old.swift",
            "func kept() -> Int {\n    return 1\n}\n\n\
             private func legacy() -> Int {\n    return helper()\n}\n",
        ),
    ];
    let (safe, _) = assert_one_round_holds(&files);
    assert!(
        safe.written
            .applied
            .iter()
            .any(|fix| fix.title == "narrow visibility of `helper` to `private`"),
        "{:?}",
        safe.written.applied
    );
}

/// cyclic × cyclic: converting one import to type-only breaks a cycle of two
/// files, but leaves a smaller cycle in a component of three, so kndo
/// converts nothing there. unused × unused: an interface only an unused
/// field names stays while the field, whose removal is unsafe, does.
#[test]
fn typescript_a_cycle_converts_only_when_one_import_breaks_it() {
    let files = [
        (
            "package.json",
            "{\n  \"name\": \"one-round\",\n  \"private\": true,\n  \"main\": \"src/main.ts\"\n}\n",
        ),
        (
            "src/main.ts",
            "import { b } from './b';\nimport { c } from './c';\nimport { e } from './e';\n\n\
             export function main(): number {\n  return b() + c() + e();\n}\n",
        ),
        (
            "src/a.ts",
            "import { B } from './b';\n\nexport interface A {\n  b: B;\n}\n\n\
             export function a(x: A): number {\n  return 1;\n}\n",
        ),
        (
            "src/b.ts",
            "import { a, A } from './a';\nimport { c } from './c';\n\n\
             export interface B {\n  n: number;\n}\n\n\
             export function b(): number {\n  const x: A = { b: { n: 1 } };\n  return a(x) + c();\n}\n",
        ),
        (
            "src/c.ts",
            "import { b } from './b';\n\nexport function c(): number {\n  return 3;\n}\n\n\
             export function cb(): number {\n  return b();\n}\n",
        ),
        (
            "src/d.ts",
            "import { E } from './e';\n\nexport interface D {\n  e: E;\n}\n\n\
             export function d(x: D): number {\n  return x.e.n;\n}\n",
        ),
        (
            "src/e.ts",
            "import { d } from './d';\n\nexport interface E {\n  n: number;\n}\n\n\
             export function e(): number {\n  return d({ e: { n: 1 } });\n}\n",
        ),
    ];
    let (safe, _) = assert_one_round_holds(&files);
    let cycle_fixes: Vec<&str> = safe
        .written
        .applied
        .iter()
        .filter(|fix| fix.check == Check::Cyclic)
        .map(|fix| fix.title.as_str())
        .collect();
    assert_eq!(cycle_fixes.len(), 1, "{cycle_fixes:?}");
    assert!(
        cycle_fixes.iter().all(|t| t.contains("`./e`")),
        "{cycle_fixes:?}"
    );
    assert!(!safe.wrote_fix_for("src/b.ts#B"));
}

/// private-type-leak × internal-only: a leak through an export only its
/// file uses is resolved by narrowing that export and ends with it, while the
/// leak through an export used elsewhere stays, and promoting its type keeps
/// that type exposed. duplicate × unused: a duplicate of unused code is
/// resolved by removing that code.
#[test]
fn typescript_leaks_and_duplicates_end_with_the_code_that_holds_them() {
    let files = [
        (
            "package.json",
            "{\n  \"name\": \"one-round\",\n  \"version\": \"1.0.0\",\n  \"main\": \"src/index.ts\"\n}\n",
        ),
        (
            "src/index.ts",
            "import { area } from './shape';\nimport { makeBox } from './box';\nimport { scaled } from './scale';\n\n\
             export function total(): number {\n  return area() + makeBox().w + scaled(2);\n}\n",
        ),
        (
            "src/shape.ts",
            "interface Shape {\n  side: number;\n}\n\n\
             export function makeShape(): Shape {\n  return { side: 2 };\n}\n\n\
             export function area(): number {\n  return makeShape().side;\n}\n",
        ),
        (
            "src/box.ts",
            "interface Box {\n  w: number;\n}\n\n\
             export function makeBox(): Box {\n  return { w: 1 };\n}\n",
        ),
        (
            "src/scale.ts",
            "export function scaled(n: number): number {\n  if (n > 1) {\n    return n * 2;\n  }\n  if (n < -1) {\n    return n * 3;\n  }\n  return n;\n}\n",
        ),
        (
            "src/old.ts",
            "function oldScaled(n: number): number {\n  if (n > 1) {\n    return n * 2;\n  }\n  if (n < -1) {\n    return n * 3;\n  }\n  return n;\n}\n",
        ),
    ];
    let safe = one_round(&files, false);
    assert_holds(&safe, "kndo fix");
    let unsafe_too = one_round(&files, true);
    assert_holds(&unsafe_too, "kndo fix --unsafe");
    let resolved_by = |check: Check| -> Vec<(String, Vec<&FindingId>)> {
        safe.first
            .findings
            .iter()
            .filter(|f| f.check == check)
            .map(|f| (f.subject.render(), f.resolved_by.iter().collect()))
            .collect()
    };
    let id_of = |check: Check, rendered: &str| {
        let finding = safe
            .first
            .findings
            .iter()
            .find(|f| f.check == check && f.subject.render() == rendered);
        &finding.unwrap().id
    };
    assert_eq!(
        resolved_by(Check::PrivateTypeLeak),
        [
            ("src/box.ts#makeBox".to_string(), Vec::new()),
            (
                "src/shape.ts#makeShape".to_string(),
                vec![id_of(Check::InternalOnly, "src/shape.ts#makeShape")]
            ),
        ]
    );
    let narrowing = id_of(Check::InternalOnly, "src/shape.ts#makeShape");
    assert!(
        safe.written
            .applied
            .iter()
            .any(|fix| &fix.finding_id == narrowing)
    );
    assert!(unsafe_too.wrote_fix_for("src/box.ts#makeBox"));
    // Narrowing `makeShape` ends its leak, so no run promotes `Shape` for it.
    let ended = id_of(Check::PrivateTypeLeak, "src/shape.ts#makeShape");
    assert!(
        unsafe_too
            .written
            .applied
            .iter()
            .all(|fix| &fix.finding_id != ended)
    );
    assert_eq!(
        resolved_by(Check::Duplicate),
        [(
            "src/scale.ts#scaled".to_string(),
            vec![id_of(Check::Unused, "src/old.ts")]
        )]
    );
}

/// version-skew × unused-dependency: a skew only a declaration nothing
/// imports holds is resolved by removing that declaration, and ends with it.
#[test]
fn typescript_a_skew_ends_with_the_unused_dependency_that_holds_it() {
    let manifest = |name: &str, version: &str| {
        format!(
            "{{\n  \"name\": \"{name}\",\n  \"private\": true,\n  \"main\": \"src/index.ts\",\n  \
             \"dependencies\": {{\n    \"left-pad\": \"{version}\"\n  }}\n}}\n"
        )
    };
    let (a, b) = (manifest("a", "1.0.0"), manifest("b", "1.3.0"));
    let files = [
        (
            "package.json",
            "{\n  \"name\": \"one-round\",\n  \"private\": true,\n  \"workspaces\": [\"packages/*\"]\n}\n",
        ),
        ("packages/a/package.json", a.as_str()),
        (
            "packages/a/src/index.ts",
            "import leftPad from 'left-pad';\n\n\
             export function main(): string {\n  return leftPad('a', 3);\n}\n",
        ),
        ("packages/b/package.json", b.as_str()),
        (
            "packages/b/src/index.ts",
            "export function main(): number {\n  return 1;\n}\n",
        ),
    ];
    let (_, unsafe_too) = assert_one_round_holds(&files);
    assert!(unsafe_too.wrote_fix_for("b -> left-pad"));
    let unused = unsafe_too.finding("b -> left-pad").unwrap();
    let skew = unsafe_too.finding("workspace -> left-pad").unwrap();
    assert_eq!(skew.resolved_by, std::slice::from_ref(&unused.id));
}

/// undeclared-dependency × unused: a package only unused code imports is
/// resolved by removing that code, and ends with it. Code the user keeps
/// stays, and so does what it imports.
#[test]
fn typescript_an_undeclared_package_ends_with_the_unused_code_importing_it() {
    let files = [
        (
            "package.json",
            "{\n  \"name\": \"one-round\",\n  \"private\": true,\n  \"main\": \"src/main.ts\"\n}\n",
        ),
        (
            "src/main.ts",
            "import { used, kept } from './lib';\n\n\
             export function main(): string {\n  return used() + kept();\n}\n",
        ),
        (
            "src/old.ts",
            "import { pad } from 'left-pad-x';\n\n\
             export function padded(): string {\n  return pad('a');\n}\n",
        ),
        (
            "src/lib.ts",
            "import { pad } from 'left-pad-x';\n\n\
             export function used(): string {\n  return pad('b');\n}\n\n\
             export function kept(): string {\n  return 'k';\n}\n\n\
             function neverCalled(): string {\n  const fs = require('fs-extra-x');\n  \
               return fs.name;\n}\n\n\
             // kndo-ignore: unused -- kept for a plugin\n\
             function forPlugin(): string {\n  const y = require('yaml-x');\n  return y.name;\n}\n",
        ),
    ];
    let (safe, _) = assert_one_round_holds(&files);
    let never_called = safe.finding("src/lib.ts#neverCalled").unwrap();
    let mut undeclared: Vec<(String, &[FindingId])> = safe
        .first
        .findings
        .iter()
        .filter(|f| f.check == Check::UndeclaredDependency)
        .map(|f| (f.subject.render(), f.resolved_by.as_slice()))
        .collect();
    undeclared.sort();
    assert_eq!(
        undeclared,
        [
            (
                "one-round -> fs-extra-x".to_string(),
                std::slice::from_ref(&never_called.id)
            ),
            ("one-round -> left-pad-x".to_string(), &[][..]),
            ("one-round -> yaml-x".to_string(), &[][..]),
        ]
    );
    assert!(safe.wrote_fix_for("src/lib.ts#neverCalled"));
}

/// unused × import: a symbol that an import in used code names gets no fix,
/// however unused it is, and no export narrows from under such an import:
/// either edit breaks the import. An import in an unused file goes with the
/// file, so the symbol it names goes in the same round.
#[test]
fn typescript_a_symbol_an_import_names_goes_only_with_the_import() {
    let files = [
        (
            "package.json",
            "{\n  \"name\": \"one-round\",\n  \"private\": true,\n  \"main\": \"src/main.ts\"\n}\n",
        ),
        (
            "src/main.ts",
            "import { a } from './a';\nimport { other } from './h';\n\n\
             export function main(): number {\n  return a() + other();\n}\n",
        ),
        (
            "src/h.ts",
            "export function helper(): number {\n  return 2;\n}\n\n\
             export function inner(): number {\n  return 4;\n}\n\n\
             export function other(): number {\n  return 3 + inner();\n}\n\n\
             export function legacy(): number {\n  return 5;\n}\n",
        ),
        (
            "src/a.ts",
            "import { helper, inner } from './h';\n\n\
             export function a(): number {\n  return 1;\n}\n\n\
             function old(): number {\n  return helper();\n}\n",
        ),
        (
            "src/stale.ts",
            "import { legacy } from './h';\n\n\
             export function stale(): number {\n  return 1;\n}\n",
        ),
    ];
    let (safe, _) = assert_one_round_holds(&files);
    assert!(safe.wrote_fix_for("src/a.ts#old"));
    assert!(!safe.wrote_fix_for("src/h.ts#helper"));
    assert!(
        safe.finding("src/h.ts#inner")
            .is_some_and(|f| f.check == Check::InternalOnly)
    );
    assert!(!safe.wrote_fix_for("src/h.ts#inner"));
    let stale = safe.finding("src/stale.ts").unwrap();
    let legacy = safe.finding("src/h.ts#legacy").unwrap();
    assert_eq!(legacy.depends_on, std::slice::from_ref(&stale.id));
    assert!(safe.wrote_fix_for("src/stale.ts"));
    assert!(safe.wrote_fix_for("src/h.ts#legacy"));
}

/// The rule holds at write time: a fix is written only with the fixes that
/// remove what it depends on, so when the fix that deletes `src/stale.ts`
/// is not among those written, the fix that removes the `legacy` it imports
/// is not written either, and the run says what it needed.
#[test]
fn typescript_a_fix_is_written_only_with_what_it_depends_on() {
    let dir = tempfile::tempdir().unwrap();
    for (path, text) in [
        (
            "package.json",
            "{\n  \"name\": \"one-round\",\n  \"private\": true,\n  \"main\": \"src/main.ts\"\n}\n",
        ),
        (
            "src/main.ts",
            "import { other } from './h';\n\nexport function main(): number {\n  return other();\n}\n",
        ),
        (
            "src/h.ts",
            "export function other(): number {\n  return 3;\n}\n\n\
             export function legacy(): number {\n  return 5;\n}\n",
        ),
        (
            "src/stale.ts",
            "import { legacy } from './h';\n\nexport function stale(): number {\n  return legacy();\n}\n",
        ),
    ] {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let ws = open(dir.path());
    let report = ws.check(CheckOptions::default());
    let fixes = ws
        .plan_fixes_for_report(&report, &FixOptions::default())
        .unwrap();
    let id_of = |rendered: &str| {
        let finding = report
            .findings
            .iter()
            .find(|f| f.subject.render() == rendered);
        finding.unwrap().id.clone()
    };
    let (stale, legacy) = (id_of("src/stale.ts"), id_of("src/h.ts#legacy"));
    assert!(fixes.iter().any(|fix| fix.finding_id == legacy));
    let without_stale: Vec<Fix> = fixes
        .into_iter()
        .filter(|fix| fix.finding_id != stale)
        .collect();
    for dry_run in [true, false] {
        let outcome = ws
            .apply_selected_fixes(&report.findings, &without_stale, dry_run)
            .unwrap();
        assert!(outcome.applied.is_empty(), "{outcome:?}");
        let skipped: Vec<(&FindingId, &str)> = outcome
            .skipped
            .iter()
            .map(|skip| (&skip.finding_id, skip.reason.as_str()))
            .collect();
        assert_eq!(
            skipped,
            [(
                &legacy,
                "needs the fix for `src/stale.ts`, which is not written"
            )]
        );
    }
    let h = std::fs::read_to_string(dir.path().join("src/h.ts")).unwrap();
    assert!(h.contains("legacy"), "{h}");
}

/// unused × unused: a type used through a re-export keeps the module it is
/// nested in, so no fix removes the module from under the re-export.
#[test]
fn rust_a_used_type_keeps_the_module_it_is_nested_in() {
    let files = [
        (
            "Cargo.toml",
            "[package]\nname = \"one-round\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "src/main.rs",
            "mod app;\nmod screen;\n\nfn main() {\n    app::run();\n}\n",
        ),
        (
            "src/app.rs",
            "pub(crate) fn run() {\n    let _events = crate::screen::Events::new();\n}\n",
        ),
        (
            "src/screen.rs",
            "#[cfg(unix)]\npub(crate) use unix_events::UnixEvents as Events;\n\n\
             #[cfg(not(unix))]\npub(crate) use fallback_events::FallbackEvents as Events;\n\n\
             #[cfg(unix)]\nmod unix_events {\n    pub(crate) struct UnixEvents;\n\n    \
               impl UnixEvents {\n        pub(crate) fn new() -> Self {\n            Self\n        \
               }\n    }\n}\n\n\
             #[cfg(not(unix))]\nmod fallback_events {\n    pub(crate) struct FallbackEvents;\n\n    \
               impl FallbackEvents {\n        pub(crate) fn new() -> Self {\n            Self\n        \
               }\n    }\n}\n",
        ),
    ];
    let (safe, _) = assert_one_round_holds(&files);
    assert!(safe.finding("src/screen.rs#unix_events").is_none());
    assert!(safe.finding("src/screen.rs#fallback_events").is_none());
}

/// unused × unused, nested: each unused module goes whole, rather than the
/// type inside it going while the module that only uses it stays.
#[test]
fn rust_an_unused_module_goes_before_the_code_nested_in_it() {
    let module = |name: &str, item: &str, make: &str| {
        format!(
            "pub(crate) mod {name} {{\n    pub(crate) struct {item};\n\n    \
               impl {item} {{\n        pub(crate) fn {make}() -> Self {{\n            \
               Self\n        }}\n    }}\n}}\n"
        )
    };
    let extra = format!(
        "{}\n{}",
        module("events", "Thing", "make"),
        module("older", "Other", "build")
    );
    let files = [
        (
            "Cargo.toml",
            "[package]\nname = \"one-round\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "src/main.rs",
            "mod extra;\n\nfn main() {\n    println!(\"{}\", 1);\n}\n",
        ),
        ("src/extra.rs", extra.as_str()),
    ];
    let (safe, _) = assert_one_round_holds(&files);
    assert!(safe.wrote_fix_for("src/extra.rs#events"));
    assert!(safe.wrote_fix_for("src/extra.rs#older"));
    // The fixes for the code nested in them go with them: not written, and
    // not skipped either.
    assert!(
        safe.written.skipped.is_empty(),
        "{:?}",
        safe.written.skipped
    );
    let covered: Vec<(&str, &str)> = safe
        .written
        .covered
        .iter()
        .map(|fix| (fix.title.as_str(), fix.reason.as_str()))
        .collect();
    assert_eq!(
        covered,
        [
            (
                "remove unused type `Other`",
                "inside `older`, which is removed in this run"
            ),
            (
                "remove unused method `build`",
                "inside `older`, which is removed in this run"
            ),
            (
                "remove unused type `Thing`",
                "inside `events`, which is removed in this run"
            ),
            (
                "remove unused method `make`",
                "inside `events`, which is removed in this run"
            ),
        ]
    );
}

/// unused-dependency × unused-dependency: the removals of two entries side
/// by side in a manifest overlap at the comma between them, so they are
/// written as one removal, with no blank line left where they were.
#[test]
fn typescript_adjacent_dependencies_go_as_one_removal() {
    let files = [
        (
            "package.json",
            "{\n  \"name\": \"a\",\n  \"version\": \"1.0.0\",\n  \"main\": \"src/main.ts\",\n  \
             \"dependencies\": {\n    \"chalk\": \"^5.0.0\",\n    \"left-pad\": \"^1.3.0\"\n  }\n}\n",
        ),
        (
            "src/main.ts",
            "export function main(): number {\n  return 1;\n}\n\nmain();\n",
        ),
    ];
    let (_, with_unsafe) = assert_one_round_holds(&files);
    let written = &with_unsafe.written;
    assert_eq!(written.applied.len(), 2, "{written:?}");
    assert!(written.skipped.is_empty(), "{:?}", written.skipped);
    let changed: Vec<&str> = written
        .unified_diff
        .lines()
        .filter(|line| !line.starts_with("---") && !line.starts_with("+++"))
        .filter(|line| line.starts_with('-') || line.starts_with('+'))
        .collect();
    assert_eq!(
        changed,
        [
            "-    \"chalk\": \"^5.0.0\",",
            "-    \"left-pad\": \"^1.3.0\""
        ]
    );
}

/// unused-dependency × unused (an import inside an unused function). The
/// manifest fixer removes a dependency written on its own line of the array.
#[test]
fn python_unused_code_is_reported_with_what_only_it_uses() {
    let files = [
        (
            "pyproject.toml",
            "[project]\nname = \"one-round\"\nversion = \"0.1.0\"\n\
             dependencies = [\n    \"requests\",\n]\n\n\
             [project.scripts]\none-round = \"app.main:main\"\n",
        ),
        ("app/__init__.py", ""),
        (
            "app/main.py",
            "def main():\n    return 1\n\n\n\
             def _fetched():\n    import requests\n\n    \
               return requests.get(\"https://example.com\")\n",
        ),
    ];
    let (safe, unsafe_too) = assert_one_round_holds(&files);
    assert!(safe.wrote_fix_for("app/main.py#_fetched"));
    assert!(!safe.wrote_fix_for("one-round -> requests"));
    assert!(unsafe_too.wrote_fix_for("one-round -> requests"));
}
