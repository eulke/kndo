//! One analysis reports everything a round of fixes leaves behind: after
//! applying every fix planned for the first report, a second analysis of the
//! edited project raises no finding the first one did not. Each project pairs
//! a check with the fix that removes the unused code its evidence came from.
#![cfg(test)]

use kndo::analyze::CheckOptions;
use kndo::{DiskSource, FixOptions, Kndo, Workspace};
use std::collections::BTreeSet;
use std::path::Path;

fn open(dir: &Path) -> Workspace {
    Kndo::builder()
        .source(DiskSource::new(dir).unwrap())
        .no_cache()
        .build()
        .unwrap()
}

/// Writes `files`, analyses once, applies every planned fix in one round and
/// analyses again; fails naming each finding the second analysis adds.
fn assert_one_round_raises_nothing_new(files: &[(&str, &str)]) {
    let dir = tempfile::tempdir().unwrap();
    for (path, text) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    let ws = open(dir.path());
    let first = ws.check(CheckOptions::default());
    let opts = FixOptions {
        include_unsafe: true,
        ..FixOptions::default()
    };
    let fixes = ws.plan_fixes_for_report(&first, &opts).unwrap();
    let outcome = ws.apply_selected_fixes(&fixes, false).unwrap();
    assert!(
        !outcome.applied.is_empty() && outcome.skipped.is_empty(),
        "expected every planned fix to apply: {:?}",
        outcome.skipped
    );

    let second = open(dir.path()).check(CheckOptions::default());
    let reported: BTreeSet<_> = first.findings.iter().map(|f| &f.id).collect();
    let new: Vec<String> = second
        .findings
        .iter()
        .filter(|f| !reported.contains(&f.id))
        .map(|f| format!("{} {}: {}", f.check.as_str(), f.subject.render(), f.message))
        .collect();
    assert!(
        new.is_empty(),
        "one round raised new findings:\n{}",
        new.join("\n")
    );
}

/// unused × unused (a chain, a dead cycle, the constructor of an unused
/// class), internal-only × unused (a caller in a live file, an unused file
/// importing it, an unused barrel re-exporting it, an unused exported
/// signature naming a type), unused-dependency × unused (an import in an
/// unused file, a `require` inside an unused function).
#[test]
fn typescript_unused_code_is_reported_with_what_only_it_uses() {
    assert_one_round_raises_nothing_new(&[
        (
            "package.json",
            r#"{"name":"one-round","private":true,"main":"src/index.ts",
                "dependencies":{"left-pad":"1.0.0","chalk":"5.0.0"}}"#,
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
    ]);
}

/// test-only × unused (an ambiguous call inside an unused function),
/// unused-dependency × unused (a qualified path inside an unused function).
#[test]
fn rust_unused_code_is_reported_with_what_only_it_uses() {
    assert_one_round_raises_nothing_new(&[
        (
            "Cargo.toml",
            "[package]\nname = \"one-round\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [dependencies]\nserde_json = \"1\"\n",
        ),
        (
            "src/main.rs",
            "mod heading;\nmod marked;\n\nuse marked::Marked;\n\n\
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
            "src/heading.rs",
            "pub struct Heading;\n\n\
             impl Heading {\n    pub fn is_item(&self) -> bool {\n        false\n    }\n}\n",
        ),
    ]);
}

/// unused-dependency × unused (an import inside an unused function).
#[test]
fn python_unused_code_is_reported_with_what_only_it_uses() {
    assert_one_round_raises_nothing_new(&[
        (
            "pyproject.toml",
            "[project]\nname = \"one-round\"\nversion = \"0.1.0\"\n\
             dependencies = [\"requests\"]\n\n\
             [project.scripts]\none-round = \"app.main:main\"\n",
        ),
        ("app/__init__.py", ""),
        (
            "app/main.py",
            "def main():\n    return 1\n\n\n\
             def _fetched():\n    import requests\n\n    \
               return requests.get(\"https://example.com\")\n",
        ),
    ]);
}
