//! End-to-end tests for deterministic autofixing and the syntax guard.
#![cfg(test)]

use kndo::analyze::CheckOptions;
use kndo::{
    Check, DiskSource, FileOp, FindingId, Fix, FixOptions, FixSafety, Kndo, LineDelta, Pile,
    ProjectPath, Span, Subject, TextEdit,
};

#[test]
fn ts_safe_fixes_unused_internal_only_and_type_only_cycle() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"name":"ts-fix","private":true,"main":"src/index.ts"}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/index.ts"),
        "import { runA } from './a';\nexport function main() { return runA(); }\n",
    )
    .unwrap();
    // `a.ts` imports value `makeB` from `b.ts` and exports `interface AConfig` + `runA` +
    // an internal-only `localHelper` + an unused `deadFn` with JSDoc!
    std::fs::write(
        dir.path().join("src/a.ts"),
        r#"import { makeB } from './b';

export interface AConfig {
  id: number;
}

export function localHelper(): number {
  return 7;
}

/** Dead doc comment that should be removed with deadFn. */
export function deadFn(): number {
  return 999;
}

export function runA(): number {
  return makeB({ id: localHelper() });
}
"#,
    )
    .unwrap();
    // `b.ts` creates a load-time cycle with `a.ts`, but ONLY uses `AConfig` in a type position!
    std::fs::write(
        dir.path().join("src/b.ts"),
        r#"import { AConfig } from './a';

export function makeB(cfg: AConfig): number {
  return cfg.id + 1;
}
"#,
    )
    .unwrap();
    // Completely unreachable file.
    std::fs::write(
        dir.path().join("src/orphan.ts"),
        "export function neverImported() { return 0; }\n",
    )
    .unwrap();

    let ws = Kndo::builder()
        .source(DiskSource::new(dir.path()).unwrap())
        .no_cache()
        .build()
        .unwrap();

    // 1. Dry-run previews unified diff without modifying disk.
    let dry = ws.apply_fixes(&FixOptions::default(), true).unwrap();
    assert!(dry.dry_run);
    assert!(
        dry.applied.len() >= 4,
        "expected unused file, unused fn, internal-only, and cyclic type-import fixes: {:?}",
        dry.applied
    );
    assert!(dry.unified_diff.contains("import type { AConfig }"));
    assert!(
        dir.path().join("src/orphan.ts").exists(),
        "dry-run must not delete files"
    );

    // 2. Apply safe fixes for real.
    let applied = ws.apply_fixes(&FixOptions::default(), false).unwrap();
    assert!(!applied.dry_run);
    assert!(
        applied.skipped.is_empty(),
        "unexpected skips: {:?}",
        applied.skipped
    );
    assert!(
        !dir.path().join("src/orphan.ts").exists(),
        "orphan.ts should be deleted"
    );

    let a_after = std::fs::read_to_string(dir.path().join("src/a.ts")).unwrap();
    assert!(
        !a_after.contains("deadFn"),
        "deadFn should be removed:\n{a_after}"
    );
    assert!(
        !a_after.contains("Dead doc comment"),
        "JSDoc should be removed:\n{a_after}"
    );
    assert!(
        a_after.contains("function localHelper()")
            && !a_after.contains("export function localHelper()"),
        "internal-only export should be stripped:\n{a_after}"
    );

    let b_after = std::fs::read_to_string(dir.path().join("src/b.ts")).unwrap();
    assert!(
        b_after.contains("import type { AConfig } from './a';"),
        "cycle import should become import type:\n{b_after}"
    );

    // 3. Re-checking the workspace after safe autofix should produce 0 findings!
    let ws2 = Kndo::builder()
        .source(DiskSource::new(dir.path()).unwrap())
        .no_cache()
        .build()
        .unwrap();
    let rep2 = ws2.check(CheckOptions::only([
        Check::Unused,
        Check::InternalOnly,
        Check::Cyclic,
    ]));
    assert!(
        rep2.findings.is_empty(),
        "expected zero remaining findings after autofix, got: {:?}",
        rep2.findings
    );
}

#[test]
fn rust_safe_and_unsafe_fixes_and_cargo_dep_removal() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        r#"[package]
name = "rust-fix-demo"
version = "0.1.0"
edition = "2024"
publish = false

[dependencies]
serde_json = "1.0"
"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/main.rs"),
        r#"mod util;

fn main() {
    let _ = util::expose();
}
"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/util.rs"),
        r#"struct Hidden(i32);

pub fn file_only() -> i32 {
    1
}

pub fn expose() -> Hidden {
    Hidden(file_only())
}

/// Dead helper doc.
fn dead_helper() -> i32 {
    0
}
"#,
    )
    .unwrap();

    let ws = Kndo::builder()
        .source(DiskSource::new(dir.path()).unwrap())
        .no_cache()
        .build()
        .unwrap();

    let opts = FixOptions {
        include_unsafe: true,
        ..FixOptions::default()
    };
    let outcome = ws.apply_fixes(&opts, false).unwrap();
    assert!(
        !outcome.applied.is_empty(),
        "expected rust fixes to apply: {:?}",
        outcome
    );

    let util_after = std::fs::read_to_string(dir.path().join("src/util.rs")).unwrap();
    assert!(
        !util_after.contains("dead_helper"),
        "dead_helper should be deleted:\n{util_after}"
    );
    assert!(
        !util_after.contains("Dead helper doc"),
        "doc comment should be deleted:\n{util_after}"
    );
    assert!(
        util_after.contains("fn file_only()") && !util_after.contains("pub fn file_only()"),
        "file-only pub should become private:\n{util_after}"
    );
    assert!(
        util_after.contains("struct Hidden(i32)"),
        "unpublished crate must NOT emit PrivateTypeLeak on private type:\n{util_after}"
    );

    let cargo_after = std::fs::read_to_string(dir.path().join("Cargo.toml")).unwrap();
    assert!(
        !cargo_after.contains("serde_json"),
        "unused Cargo dep should be removed in --unsafe mode:\n{cargo_after}"
    );
    assert!(
        toml::from_str::<toml::Value>(&cargo_after).is_ok(),
        "Cargo.toml must remain valid TOML:\n{cargo_after}"
    );

    // Published Rust library crate emits PrivateTypeLeak and promotes leaked type in --unsafe mode.
    let lib_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(lib_dir.path().join("src")).unwrap();
    std::fs::write(
        lib_dir.path().join("Cargo.toml"),
        r#"[package]
name = "rust-pub-leak-demo"
version = "0.1.0"
edition = "2024"
"#,
    )
    .unwrap();
    std::fs::write(
        lib_dir.path().join("src/lib.rs"),
        r#"struct Hidden(i32);

pub fn expose() -> Hidden {
    Hidden(1)
}

pub struct Api;

impl Api {
    pub fn leak_method(&self) -> Hidden {
        Hidden(2)
    }
}
"#,
    )
    .unwrap();
    let lib_ws = Kndo::builder()
        .source(DiskSource::new(lib_dir.path()).unwrap())
        .no_cache()
        .build()
        .unwrap();
    let lib_rep = lib_ws.check(CheckOptions::only([Check::PrivateTypeLeak]));
    assert_eq!(
        lib_rep.findings.len(),
        2,
        "expected both free function and method PrivateTypeLeak findings in published library: {:?}",
        lib_rep.findings
    );
    assert!(
        lib_rep.findings.iter().any(|f| matches!(
            &f.subject,
            kndo::Subject::Symbol { owner: Some(o), name, .. } if o == "Api" && name == "leak_method"
        )),
        "method PrivateTypeLeak must populate owner on Subject::Symbol: {:?}",
        lib_rep.findings
    );
    let lib_outcome = lib_ws.apply_fixes(&opts, false).unwrap();
    assert!(!lib_outcome.applied.is_empty());
    let lib_after = std::fs::read_to_string(lib_dir.path().join("src/lib.rs")).unwrap();
    assert!(
        lib_after.contains("pub struct Hidden"),
        "leaked private type in published library should be promoted to pub in --unsafe mode:\n{lib_after}"
    );
}

#[test]
fn go_unexport_rename_and_css_dead_style_deletion() {
    // 1. Go `--unsafe` unexport renames declaration AND call site cleanly (non-published `package main`).
    let go_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        go_dir.path().join("main.go"),
        "package main\n\nfunc Compute() int {\n\treturn 42\n}\n\nfunc DeadGo() int {\n\treturn 0\n}\n\nfunc main() {\n\t_ = Compute()\n}\n",
    )
    .unwrap();

    let go_ws = Kndo::builder()
        .source(DiskSource::new(go_dir.path()).unwrap())
        .no_cache()
        .build()
        .unwrap();
    let go_outcome = go_ws
        .apply_fixes(
            &FixOptions {
                include_unsafe: true,
                ..FixOptions::default()
            },
            false,
        )
        .unwrap();
    assert!(!go_outcome.applied.is_empty());
    let main_after = std::fs::read_to_string(go_dir.path().join("main.go")).unwrap();
    assert!(
        main_after.contains("_ = compute()"),
        "Go call site should be renamed:\n{main_after}"
    );
    assert!(
        main_after.contains("func compute()"),
        "Go decl should be renamed:\n{main_after}"
    );
    assert!(
        !main_after.contains("DeadGo"),
        "DeadGo should be deleted:\n{main_after}"
    );

    // 2. CSS dead styles deleted cleanly.
    let css_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        css_dir.path().join("index.html"),
        r#"<!doctype html><link rel="stylesheet" href="app.css"><div class="btn">Hi</div>"#,
    )
    .unwrap();
    std::fs::write(
        css_dir.path().join("app.css"),
        ".btn { color: red; }\n.dead-btn { color: blue; }\n@keyframes deadSpin { from {} to {} }\n",
    )
    .unwrap();
    let css_ws = Kndo::builder()
        .source(DiskSource::new(css_dir.path()).unwrap())
        .no_cache()
        .build()
        .unwrap();
    let css_outcome = css_ws.apply_fixes(&FixOptions::default(), false).unwrap();
    assert!(css_outcome.applied.len() >= 2);
    let css_after = std::fs::read_to_string(css_dir.path().join("app.css")).unwrap();
    assert!(
        css_after.contains(".btn"),
        "live .btn must remain:\n{css_after}"
    );
    assert!(
        !css_after.contains(".dead-btn"),
        ".dead-btn should be deleted:\n{css_after}"
    );
    assert!(
        !css_after.contains("deadSpin"),
        "deadSpin should be deleted:\n{css_after}"
    );
}

#[test]
fn manifest_unused_dep_removal_preserves_valid_json_and_toml() {
    // 1. package.json: remove LAST dependency and strip trailing comma from previous entry.
    let npm_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(npm_dir.path().join("src")).unwrap();
    std::fs::write(
        npm_dir.path().join("package.json"),
        r#"{
  "name": "dep-clean",
  "private": true,
  "main": "src/index.ts",
  "dependencies": {
    "chalk": "^5.0.0",
    "left-pad": "^1.0.0"
  }
}
"#,
    )
    .unwrap();
    std::fs::write(
        npm_dir.path().join("src/index.ts"),
        "import chalk from 'chalk';\nexport const msg = chalk.green('ok');\n",
    )
    .unwrap();

    let npm_ws = Kndo::builder()
        .source(DiskSource::new(npm_dir.path()).unwrap())
        .no_cache()
        .build()
        .unwrap();
    let npm_out = npm_ws
        .apply_fixes(
            &FixOptions {
                include_unsafe: true,
                check_options: CheckOptions::only([Check::UnusedDependency]),
                ..FixOptions::default()
            },
            false,
        )
        .unwrap();
    assert_eq!(npm_out.applied.len(), 1);
    let pkg_after = std::fs::read_to_string(npm_dir.path().join("package.json")).unwrap();
    assert!(
        !pkg_after.contains("left-pad"),
        "left-pad must be removed:\n{pkg_after}"
    );
    assert!(
        pkg_after.contains("\"chalk\""),
        "chalk must remain:\n{pkg_after}"
    );
    assert!(
        serde_json::from_str::<serde_json::Value>(&pkg_after).is_ok(),
        "package.json must stay valid JSON (no dangling comma):\n{pkg_after}"
    );

    // 2. pyproject.toml: remove unused PEP 508 dep while keeping valid TOML.
    let py_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(py_dir.path().join("demo")).unwrap();
    std::fs::write(
        py_dir.path().join("pyproject.toml"),
        r#"[project]
name = "demo"
dependencies = [
  "requests>=2.0",
  "unused-pkg>=1.0",
]
"#,
    )
    .unwrap();
    std::fs::write(
        py_dir.path().join("demo/__init__.py"),
        "import requests\n\ndef fetch():\n    return requests.get('https://example.com')\n",
    )
    .unwrap();
    let py_ws = Kndo::builder()
        .source(DiskSource::new(py_dir.path()).unwrap())
        .no_cache()
        .build()
        .unwrap();
    let py_out = py_ws
        .apply_fixes(
            &FixOptions {
                include_unsafe: true,
                check_options: CheckOptions::only([Check::UnusedDependency]),
                ..FixOptions::default()
            },
            false,
        )
        .unwrap();
    assert_eq!(py_out.applied.len(), 1);
    let pyproj_after = std::fs::read_to_string(py_dir.path().join("pyproject.toml")).unwrap();
    assert!(!pyproj_after.contains("unused-pkg"));
    assert!(toml::from_str::<toml::Value>(&pyproj_after).is_ok());
}

#[test]
fn one_round_cleans_a_dead_file_and_the_dependency_only_it_imports() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{
  "name": "one-round",
  "private": true,
  "main": "src/index.ts",
  "dependencies": {
    "chalk": "^5.0.0",
    "left-pad": "^1.0.0"
  }
}
"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/index.ts"),
        "import chalk from 'chalk';\nexport function main() { return chalk.green('ok'); }\n",
    )
    .unwrap();
    // Unreachable `src/orphan.ts` is the sole importer of `left-pad`, so the first analysis
    // reports both, and one round deletes the file and removes the dependency.
    std::fs::write(
        dir.path().join("src/orphan.ts"),
        "import leftPad from 'left-pad';\nexport function unused() { return leftPad('a', 3); }\n",
    )
    .unwrap();

    let ws = Kndo::builder()
        .source(DiskSource::new(dir.path()).unwrap())
        .build()
        .unwrap();

    let outcome = ws
        .apply_fixes(
            &FixOptions {
                include_unsafe: true,
                check_options: CheckOptions::only([Check::Unused, Check::UnusedDependency]),
                ..FixOptions::default()
            },
            false,
        )
        .unwrap();

    assert_eq!(outcome.applied.len(), 2, "{outcome:?}");
    assert!(outcome.skipped.is_empty(), "{outcome:?}");
    assert!(
        !dir.path().join("src/orphan.ts").exists(),
        "orphan.ts should be deleted"
    );
    let pkg_after = std::fs::read_to_string(dir.path().join("package.json")).unwrap();
    assert!(
        !pkg_after.contains("left-pad"),
        "the round should remove left-pad, only orphan.ts imported it:\n{pkg_after}"
    );
    assert!(
        serde_json::from_str::<serde_json::Value>(&pkg_after).is_ok(),
        "package.json must remain valid JSON:\n{pkg_after}"
    );
}

#[test]
fn syntax_guard_rejects_broken_edit_and_preserves_file_intact() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"name":"guard","private":true,"main":"src/index.ts"}"#,
    )
    .unwrap();
    let original = "export function main() {\n  return 42;\n}\n";
    std::fs::write(dir.path().join("src/index.ts"), original).unwrap();

    let ws = Kndo::builder()
        .source(DiskSource::new(dir.path()).unwrap())
        .no_cache()
        .build()
        .unwrap();

    // Synthesize a corrupted edit that deletes `{` and breaks TypeScript syntax!
    let brace_pos = original.find('{').unwrap() as u32;
    let bad_fix = Fix {
        finding_id: FindingId::derive(
            Check::Unused,
            None,
            &Subject::File {
                path: ProjectPath::new("src/index.ts"),
            },
        ),
        check: Check::Unused,
        title: "corrupted edit".to_string(),
        safety: FixSafety::Safe,
        ops: vec![FileOp::Edit(TextEdit {
            path: ProjectPath::new("src/index.ts"),
            span: Span::new(brace_pos, brace_pos + 1),
            replacement: String::new(),
        })],
    };

    let outcome = ws.apply_selected_fixes(&[], &[bad_fix], false).unwrap();
    assert!(
        outcome.applied.is_empty(),
        "broken edit must not be applied"
    );
    assert_eq!(outcome.skipped.len(), 1);
    assert!(
        outcome.skipped[0].reason.contains("syntax guard"),
        "expected syntax guard rejection reason, got: {:?}",
        outcome.skipped[0]
    );
    let on_disk = std::fs::read_to_string(dir.path().join("src/index.ts")).unwrap();
    assert_eq!(
        on_disk, original,
        "disk file must remain untouched on syntax guard rejection"
    );
}

#[test]
fn triage_puts_safe_fixes_in_fix_now_with_the_lines_each_check_changes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"name":"ts-triage","private":true,"main":"src/index.ts"}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/index.ts"),
        "import { runA } from './a';\nexport function main() { return runA(); }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/a.ts"),
        r#"export function localHelper(): number {
  return 7;
}

/** Dead doc comment that goes with deadFn. */
export function deadFn(): number {
  return 999;
}

export function runA(): number {
  return localHelper();
}
"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/orphan.ts"),
        "export function neverImported() { return 0; }\n",
    )
    .unwrap();

    let ws = Kndo::builder()
        .source(DiskSource::new(dir.path()).unwrap())
        .no_cache()
        .build()
        .unwrap();
    let report = ws.check(CheckOptions::default());
    let plan = kndo::FixPlan::new(&ws, &report, &FixOptions::default()).unwrap();

    let triage = ws.triage(&report, &plan);

    let fix_now: Vec<(Check, usize, LineDelta)> = triage
        .pile(Pile::FixNow)
        .map(|group| (group.check, group.findings.len(), triage.lines(group)))
        .collect();
    // `deadFn` goes with its doc comment and one of the two blank lines around
    // it (5 lines), `orphan.ts` with its 1 line; `export` comes off `localHelper`.
    assert_eq!(
        fix_now,
        vec![
            (
                Check::Unused,
                2,
                LineDelta {
                    added: 0,
                    removed: 6
                }
            ),
            (
                Check::InternalOnly,
                1,
                LineDelta {
                    added: 1,
                    removed: 1
                }
            ),
        ]
    );
    let total: usize = Pile::ALL.iter().map(|&pile| triage.count(pile)).sum();
    assert_eq!(total, report.findings.len());
}

/// kndo narrows an export only when it is certain nothing else reaches it.
/// The analysis lowers an `internal-only` finding only through code whose
/// own fix the planner then lacks, so the report here is lowered by hand.
#[test]
fn a_probable_internal_only_finding_gets_no_fix() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"name":"narrow","private":true,"main":"src/index.ts"}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/index.ts"),
        "import { run } from './a';\nexport function main() { return run(); }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/a.ts"),
        "export function helper(): number {\n  return 7;\n}\n\n\
         export function run(): number {\n  return helper();\n}\n",
    )
    .unwrap();
    let ws = open(dir.path());
    let mut report = ws.check(CheckOptions::default());
    let narrows = |report: &kndo::Report| {
        ws.plan_fixes_for_report(report, &FixOptions::default())
            .unwrap()
            .iter()
            .any(|fix| fix.check == Check::InternalOnly)
    };
    assert!(narrows(&report));
    for finding in &mut report.findings {
        if finding.check == Check::InternalOnly {
            finding.confidence = kndo::Confidence::Probable;
        }
    }
    assert!(!narrows(&report));
}

/// A TypeScript project with an unused method in a class, an unused
/// dependency and a stylesheet, for the keep tests.
fn keep_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"name":"keep","private":true,"main":"src/index.ts","dependencies":{"left-pad":"1.0.0"}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/index.ts"),
        "import { Shape } from './shape';\nexport function main() { return new Shape().area(); }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/shape.ts"),
        "export class Shape {\n  area(): number {\n    return 1;\n  }\n\n  \
         perimeter(): number {\n    return 4;\n  }\n}\n\n\
         export const banner = `\nkept text\n`;\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/look.css"),
        "/* a note\n   that spans lines */\n.card { color: red; }\n",
    )
    .unwrap();
    dir
}

fn open(dir: &std::path::Path) -> kndo::Workspace {
    Kndo::builder()
        .source(DiskSource::new(dir).unwrap())
        .no_cache()
        .build()
        .unwrap()
}

/// A finding kndo did not raise, on `path` at `line`, to test where a keep
/// comment would land.
fn finding_at(path: &str, line: u32) -> kndo::Finding {
    kndo::Finding::new(
        Check::Unused,
        kndo::Severity::Warning,
        kndo::Confidence::Probable,
        Subject::File {
            path: ProjectPath::new(path),
        },
        Some(kndo::LineSpan::new(line, line)),
        "made up",
    )
}

#[test]
fn keep_writes_the_comment_above_the_finding_and_the_finding_leaves_the_report() {
    let dir = keep_repo();
    let ws = open(dir.path());
    let report = ws.check(CheckOptions::default());
    let perimeter = report
        .findings
        .iter()
        .find(|f| f.check == Check::Unused && f.message.contains("perimeter"))
        .expect("`perimeter` is reported unused");

    let plan = ws.plan_keep(perimeter).unwrap();
    assert_eq!((plan.path().as_str(), plan.line()), ("src/shape.ts", 6));
    assert_eq!(
        plan.comment("kept for the plugin API"),
        "// kndo-ignore: unused -- kept for the plugin API"
    );
    ws.apply_keep(&plan, "  kept for the plugin API ").unwrap();

    let written = std::fs::read_to_string(dir.path().join("src/shape.ts")).unwrap();
    assert!(
        written.contains(
            "  }\n\n  // kndo-ignore: unused -- kept for the plugin API\n  perimeter(): number {"
        ),
        "the comment sits on its own line above the method, indented like it:\n{written}"
    );
    let after = ws
        .reopen_after_edits()
        .unwrap()
        .check(CheckOptions::default());
    assert!(
        after.findings.iter().all(|f| f.id != perimeter.id),
        "the kept finding leaves the report"
    );
    assert_eq!(after.findings.len(), report.findings.len() - 1);
}

#[test]
fn keep_refuses_a_finding_with_no_line_and_writes_nothing() {
    let dir = keep_repo();
    let ws = open(dir.path());
    let report = ws.check(CheckOptions::default());
    let dependency = report
        .findings
        .iter()
        .find(|f| matches!(f.subject, Subject::Dependency { .. }))
        .expect("`left-pad` is reported unused");
    assert_eq!(ws.plan_keep(dependency), Err(kndo::KeepRefused::NoLine));

    let mut whole_file = finding_at("src/shape.ts", 1);
    whole_file.lines = None;
    assert_eq!(ws.plan_keep(&whole_file), Err(kndo::KeepRefused::NoLine));
    assert_eq!(
        ws.plan_keep(&finding_at("README.md", 1)),
        Err(kndo::KeepRefused::NoComment {
            path: ProjectPath::new("README.md")
        })
    );
}

#[test]
fn keep_refuses_an_empty_or_multi_line_reason_and_writes_nothing() {
    let dir = keep_repo();
    let ws = open(dir.path());
    let before = std::fs::read_to_string(dir.path().join("src/shape.ts")).unwrap();
    let plan = ws.plan_keep(&finding_at("src/shape.ts", 6)).unwrap();
    for reason in ["", "   ", "first line\nsecond line"] {
        assert!(
            matches!(
                ws.apply_keep(&plan, reason),
                Err(kndo::KeepRefused::Reason(_))
            ),
            "reason {reason:?} is refused"
        );
    }
    let css = ws.plan_keep(&finding_at("src/look.css", 3)).unwrap();
    assert_eq!(
        ws.apply_keep(&css, "ends */ early")
            .unwrap_err()
            .to_string(),
        "a reason cannot hold `*/`, which ends the comment"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/shape.ts")).unwrap(),
        before
    );
}

#[test]
fn keep_refuses_an_edit_that_does_not_parse_clean_or_lands_in_a_string() {
    let dir = keep_repo();
    let ws = open(dir.path());
    let css_before = std::fs::read_to_string(dir.path().join("src/look.css")).unwrap();
    let ts_before = std::fs::read_to_string(dir.path().join("src/shape.ts")).unwrap();

    // Line 2 sits inside a block comment: the new comment's `*/` ends it
    // early and leaves the rest of the note as broken CSS.
    let inside_note = ws.plan_keep(&finding_at("src/look.css", 2)).unwrap();
    let refused = ws.apply_keep(&inside_note, "kept").unwrap_err();
    assert!(
        matches!(&refused, kndo::KeepRefused::Unverified(why) if why.contains("syntax guard")),
        "expected the syntax guard to refuse, got {refused}"
    );

    // Line 13 sits inside a template string: a comment there changes the text.
    let inside_string = ws.plan_keep(&finding_at("src/shape.ts", 13)).unwrap();
    let refused = ws.apply_keep(&inside_string, "kept").unwrap_err();
    assert_eq!(
        refused.to_string(),
        "line 13 of `src/shape.ts` is inside code or a string, where a comment would change it"
    );

    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/look.css")).unwrap(),
        css_before
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/shape.ts")).unwrap(),
        ts_before
    );
}

#[test]
fn keep_goes_after_a_byte_order_mark_and_ends_its_line_as_the_file_does() {
    let dir = keep_repo();
    std::fs::write(
        dir.path().join("src/marked.ts"),
        "\u{feff}export const a = 1;\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/crlf.ts"),
        "export const a = 1;\r\nexport const b = 2",
    )
    .unwrap();
    let ws = open(dir.path());

    let first_line = ws.plan_keep(&finding_at("src/marked.ts", 1)).unwrap();
    ws.apply_keep(&first_line, "kept").unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/marked.ts")).unwrap(),
        "\u{feff}// kndo-ignore: unused -- kept\nexport const a = 1;\n",
        "the mark stays the first thing in the file"
    );

    let last_line = ws.plan_keep(&finding_at("src/crlf.ts", 2)).unwrap();
    ws.apply_keep(&last_line, "kept").unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/crlf.ts")).unwrap(),
        "export const a = 1;\r\n// kndo-ignore: unused -- kept\r\nexport const b = 2",
        "a last line with no ending takes the ending the file uses"
    );
}

#[test]
fn keep_refuses_a_line_under_an_older_keep_and_a_language_it_cannot_check() {
    let dir = keep_repo();
    let kept = "// kndo-ignore: duplicate -- on purpose\nexport function twin() {}\n";
    std::fs::write(dir.path().join("src/kept.ts"), kept).unwrap();
    std::fs::write(dir.path().join("src/page.html"), "<p>hello</p>\n").unwrap();
    let ws = open(dir.path());

    let refused = ws.plan_keep(&finding_at("src/kept.ts", 2)).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "line 1 already holds a `kndo-ignore` comment: add `unused` to its list"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/kept.ts")).unwrap(),
        kept
    );
    assert_eq!(
        ws.plan_keep(&finding_at("src/page.html", 1)),
        Err(kndo::KeepRefused::NoComment {
            path: ProjectPath::new("src/page.html")
        })
    );
}

#[test]
fn keep_refuses_a_line_inside_markup_the_first_grammar_cannot_read() {
    let dir = keep_repo();
    let view = "export const View = () => (\n  <p>\n    hello\n  </p>\n);\n";
    std::fs::write(dir.path().join("src/view.js"), view).unwrap();
    let ws = open(dir.path());

    let inside_markup = ws.plan_keep(&finding_at("src/view.js", 3)).unwrap();
    let refused = ws.apply_keep(&inside_markup, "kept").unwrap_err();
    assert!(
        matches!(refused, kndo::KeepRefused::Unverified(_)),
        "a comment among the children of an element would be drawn as text, got {refused}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/view.js")).unwrap(),
        view
    );
}

/// Two removals that overlap are written as one when the result parses, and
/// when it does not, the one that comes second is skipped for the next run
/// rather than written over the first.
#[test]
fn overlapping_removals_that_break_syntax_once_joined_skip_the_second() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"name":"joined","private":true,"main":"src/index.ts"}"#,
    )
    .unwrap();
    let original = "export const v = (1) + (2);\n";
    std::fs::write(dir.path().join("src/index.ts"), original).unwrap();
    let ws = Kndo::builder()
        .source(DiskSource::new(dir.path()).unwrap())
        .no_cache()
        .build()
        .unwrap();
    // Each removal parses on its own (`(2)` or `(1)` is left); together
    // they leave `export const v = );`.
    let at = |text: &str| original.find(text).unwrap() as u32;
    let removal = |name: &str, start: u32, end: u32| Fix {
        finding_id: FindingId::derive(
            Check::Unused,
            None,
            &Subject::File {
                path: ProjectPath::new(name),
            },
        ),
        check: Check::Unused,
        title: format!("remove {name}"),
        safety: FixSafety::Safe,
        ops: vec![FileOp::Edit(TextEdit {
            path: ProjectPath::new("src/index.ts"),
            span: Span::new(start, end),
            replacement: String::new(),
        })],
    };
    let first = removal("first", at("(1)"), at("(2)"));
    let second = removal("second", at(") +"), at(");"));
    let outcome = ws
        .apply_selected_fixes(&[], &[first, second], false)
        .unwrap();
    let titles: Vec<&str> = outcome.applied.iter().map(|f| f.title.as_str()).collect();
    assert_eq!(titles, ["remove first"]);
    let skipped: Vec<&str> = outcome.skipped.iter().map(|s| s.reason.as_str()).collect();
    assert_eq!(
        skipped,
        [
            "syntax guard rejected edit in `src/index.ts` (0 -> 1 parse errors), \
             once joined with the removal it overlaps; run `kndo fix` again"
        ]
    );
    assert_eq!(outcome.skipped[0].kind, kndo::SkipKind::Overlap);
    let json = serde_json::to_value(&outcome.skipped[0]).unwrap();
    assert_eq!(json["kind"], "overlap");
    let on_disk = std::fs::read_to_string(dir.path().join("src/index.ts")).unwrap();
    assert_eq!(on_disk, "export const v = (2);\n");
}

/// A project of `files` on disk, and its workspace.
fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, kndo::Workspace) {
    let dir = tempfile::tempdir().unwrap();
    for (path, text) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let ws = open(dir.path());
    (dir, ws)
}

/// An `unused` finding about the file `path`, for fixes made by hand.
fn file_finding(path: &str) -> kndo::Finding {
    kndo::Finding::new(
        Check::Unused,
        kndo::Severity::Warning,
        kndo::Confidence::Certain,
        Subject::File {
            path: ProjectPath::new(path),
        },
        None,
        format!("`{path}` is unused"),
    )
}

fn fix_for(finding: &kndo::Finding, ops: Vec<FileOp>) -> Fix {
    Fix {
        finding_id: finding.id.clone(),
        check: finding.check,
        title: format!("fix {}", finding.subject.render()),
        safety: FixSafety::Safe,
        ops,
    }
}

fn edit(path: &str, start: u32, end: u32, replacement: &str) -> FileOp {
    FileOp::Edit(TextEdit {
        path: ProjectPath::new(path),
        span: Span::new(start, end),
        replacement: replacement.to_string(),
    })
}

fn delete(path: &str) -> FileOp {
    FileOp::DeleteFile {
        path: ProjectPath::new(path),
    }
}

fn read(dir: &tempfile::TempDir, path: &str) -> String {
    std::fs::read_to_string(dir.path().join(path)).unwrap()
}

/// Removals that overlap are written as the union of their spans, through
/// any chain of overlaps, and nothing outside it goes.
#[test]
fn overlapping_removals_delete_exactly_the_union_of_their_spans() {
    let (dir, ws) = project(&[("index.ts", "//abcdefghij\nconst KEEP=1;\n")]);
    let (a, b) = (file_finding("a"), file_finding("b"));
    let fixes = [
        fix_for(&a, vec![edit("index.ts", 4, 10, "")]),
        fix_for(
            &b,
            vec![edit("index.ts", 2, 5, ""), edit("index.ts", 9, 12, "")],
        ),
    ];
    let outcome = ws.apply_selected_fixes(&[], &fixes, false).unwrap();
    assert_eq!(outcome.applied.len(), 2, "{outcome:?}");
    assert_eq!(read(&dir, "index.ts"), "//\nconst KEEP=1;\n");
}

/// A fix is written whole or not at all: an edit the guard turns back keeps
/// the file its fix deletes, and the fix that needs that file gone waits.
#[test]
fn a_fix_the_guard_turns_back_deletes_no_file() {
    let (dir, ws) = project(&[
        ("index.ts", "const KEEP=1;\n"),
        ("gone.ts", "const KEEP=2;\n"),
    ]);
    let a = file_finding("gone.ts");
    let mut b = file_finding("index.ts");
    b.depends_on = vec![a.id.clone()];
    let fixes = [
        fix_for(&a, vec![delete("gone.ts"), edit("index.ts", 0, 0, "}")]),
        fix_for(&b, vec![edit("index.ts", 11, 12, "3")]),
    ];
    let outcome = ws.apply_selected_fixes(&[a, b], &fixes, false).unwrap();
    assert!(outcome.applied.is_empty(), "{outcome:?}");
    assert!(outcome.files_deleted.is_empty(), "{outcome:?}");
    assert!(dir.path().join("gone.ts").exists());
    assert_eq!(read(&dir, "index.ts"), "const KEEP=1;\n");
    let reasons: Vec<(kndo::SkipKind, &str)> = outcome
        .skipped
        .iter()
        .map(|s| (s.kind, s.reason.as_str()))
        .collect();
    assert_eq!(
        reasons,
        [
            (
                kndo::SkipKind::SyntaxGuard,
                "syntax guard rejected edit in `index.ts` (0 -> 1 parse errors)"
            ),
            (
                kndo::SkipKind::MissingDependency,
                "needs the fix for `gone.ts`, which is not written"
            )
        ]
    );
}

/// A fix that loses an overlap to one turned back for what it needs is
/// written after all, and so is the fix that needs it.
#[test]
fn a_fix_turned_back_for_what_it_needs_leaves_room_for_the_others() {
    let (dir, ws) = project(&[("index.ts", "const KEEP=1;\n")]);
    let missing = file_finding("missing.ts");
    let mut a = file_finding("a");
    a.depends_on = vec![missing.id.clone()];
    let b = file_finding("b");
    let mut c = file_finding("c");
    c.depends_on = vec![b.id.clone()];
    let fixes = [
        fix_for(&a, vec![edit("index.ts", 11, 12, "2")]),
        fix_for(&b, vec![edit("index.ts", 11, 12, "3")]),
        fix_for(&c, vec![edit("index.ts", 6, 10, "NAME")]),
    ];
    let findings = [missing, a.clone(), b.clone(), c.clone()];
    let outcome = ws.apply_selected_fixes(&findings, &fixes, false).unwrap();
    assert_eq!(read(&dir, "index.ts"), "const NAME=3;\n");
    let applied: Vec<&FindingId> = outcome.applied.iter().map(|f| &f.finding_id).collect();
    assert_eq!(applied, [&b.id, &c.id]);
    let skipped: Vec<(&FindingId, &str)> = outcome
        .skipped
        .iter()
        .map(|s| (&s.finding_id, s.reason.as_str()))
        .collect();
    assert_eq!(
        skipped,
        [(
            &a.id,
            "needs the fix for `missing.ts`, which is not written"
        )]
    );
}

/// An edit inside a file another fix deletes goes with the file, while the
/// rest of its fix is written.
#[test]
fn an_edit_in_a_deleted_file_goes_with_it_and_the_rest_of_its_fix_is_written() {
    let (dir, ws) = project(&[
        ("index.ts", "const KEEP=1;\n"),
        ("gone.ts", "const KEEP=2;\n"),
    ]);
    let (a, b) = (file_finding("gone.ts"), file_finding("index.ts"));
    let fixes = [
        fix_for(&a, vec![delete("gone.ts")]),
        fix_for(
            &b,
            vec![edit("index.ts", 11, 12, "3"), edit("gone.ts", 11, 12, "4")],
        ),
    ];
    let outcome = ws.apply_selected_fixes(&[a, b], &fixes, false).unwrap();
    assert_eq!(outcome.applied.len(), 2, "{outcome:?}");
    assert!(outcome.covered.is_empty(), "{outcome:?}");
    assert_eq!(outcome.applied.last().unwrap().ops.len(), 1);
    assert_eq!(read(&dir, "index.ts"), "const KEEP=3;\n");
    assert!(!dir.path().join("gone.ts").exists());
}

/// Removals nested three deep are written outermost first whatever order
/// they come in: when the outermost is turned back, the middle one is
/// written and the edit inside it goes with it.
#[test]
fn nested_removals_are_written_outermost_first_at_every_depth() {
    let text = "function outer() {\n  function middle() { return 1; }\n}\nexport const v = 2;\n";
    let (dir, ws) = project(&[("index.ts", text)]);
    let at = |s: &str| text.find(s).unwrap() as u32;
    let (inner, middle, outer) = (
        file_finding("inner"),
        file_finding("middle"),
        file_finding("outer"),
    );
    let one = at("1;");
    let middle_end = at("}\n}") + 1;
    let fixes = [
        // Replaces the `1` inside `middle`.
        fix_for(&inner, vec![edit("index.ts", one, one + 1, "7")]),
        fix_for(
            &middle,
            vec![edit("index.ts", at("function middle"), middle_end, "")],
        ),
        // Leaves the closing brace of `outer` behind, which does not parse.
        fix_for(&outer, vec![edit("index.ts", 0, middle_end, "")]),
    ];
    let outcome = ws.apply_selected_fixes(&[], &fixes, false).unwrap();
    let titles = |list: &[kndo::SkippedFix]| -> Vec<String> {
        list.iter().map(|s| s.title.clone()).collect()
    };
    let applied: Vec<&str> = outcome.applied.iter().map(|f| f.title.as_str()).collect();
    assert_eq!(applied, ["fix middle"], "{outcome:?}");
    assert_eq!(titles(&outcome.covered), ["fix inner"]);
    assert_eq!(titles(&outcome.skipped), ["fix outer"]);
    assert_eq!(
        read(&dir, "index.ts"),
        "function outer() {\n  \n}\nexport const v = 2;\n"
    );
}

/// A dependency counts as removed only by what is written: a fix for a file
/// finding that edits the file, rather than delete it, removes none of the
/// code in it.
#[test]
fn a_dependency_is_removed_only_by_what_is_written() {
    let (dir, ws) = project(&[
        ("index.ts", "const KEEP=1;\n"),
        ("x.ts", "export function helper() { return 1; }\n"),
    ]);
    let file = file_finding("x.ts");
    let helper = kndo::Finding::new(
        Check::Unused,
        kndo::Severity::Warning,
        kndo::Confidence::Certain,
        Subject::Symbol {
            path: ProjectPath::new("x.ts"),
            owner: None,
            name: "helper".into(),
            nth: 0,
        },
        Some(kndo::LineSpan::new(1, 1)),
        "function `helper` is unused",
    );
    let mut user = file_finding("index.ts");
    user.depends_on = vec![helper.id.clone()];
    let one = "export function helper() { return ".len() as u32;
    let fixes = [
        fix_for(&file, vec![edit("x.ts", one, one + 1, "2")]),
        fix_for(&user, vec![edit("index.ts", 11, 12, "3")]),
    ];
    let findings = [file.clone(), helper, user.clone()];
    let outcome = ws.apply_selected_fixes(&findings, &fixes, false).unwrap();
    let applied: Vec<&FindingId> = outcome.applied.iter().map(|f| &f.finding_id).collect();
    assert_eq!(applied, [&file.id]);
    let skipped: Vec<(&FindingId, &str)> = outcome
        .skipped
        .iter()
        .map(|s| (&s.finding_id, s.reason.as_str()))
        .collect();
    assert_eq!(
        skipped,
        [(&user.id, "needs the fix for `helper`, which is not written")]
    );
    assert_eq!(read(&dir, "index.ts"), "const KEEP=1;\n");
}

/// A write that fails partway puts back every file the call already wrote
/// or deleted: the function a deleted file imports is not left removed
/// while the file stays.
#[cfg(unix)]
#[test]
fn a_write_that_fails_partway_puts_back_what_it_wrote() {
    use std::os::unix::fs::PermissionsExt;
    let h = "export function other(): number { return 3; }\n\
             export function legacy(): number { return 4; }\n";
    let (dir, ws) = project(&[
        (
            "package.json",
            r#"{"name":"needs","private":true,"main":"src/main.ts"}"#,
        ),
        (
            "src/main.ts",
            "import { other } from './h';\nexport function main(): number { return other(); }\n",
        ),
        ("src/h.ts", h),
        (
            "src/locked/stale.ts",
            "import { legacy } from '../h';\nexport function stale(): number { return legacy(); }\n",
        ),
    ]);
    let locked = dir.path().join("src/locked");
    let mode = |m| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o555);
    // Someone allowed to write anywhere cannot be made to fail this way.
    if std::fs::write(locked.join("probe"), "").is_ok() {
        mode(0o755);
        return;
    }
    let result = ws.apply_fixes(&FixOptions::default(), false);
    mode(0o755);
    let err = result.expect_err("the deletion fails");
    assert!(err.to_string().contains("src/locked/stale.ts"), "{err}");
    assert_eq!(read(&dir, "src/h.ts"), h);
    assert!(dir.path().join("src/locked/stale.ts").exists());
    let left: Vec<_> = std::fs::read_dir(dir.path().join("src"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left.len(), 3, "no temporary file is left: {left:?}");
}

/// One fix promotes every type a leak finding names, so the leak is gone
/// after one run, and two findings that leak the same type both go.
#[test]
fn a_leak_fix_promotes_every_type_its_finding_names() {
    let (dir, ws) = project(&[
        (
            "package.json",
            r#"{"name":"fixture","version":"1.0.0","main":"src/index.ts"}"#,
        ),
        (
            "src/index.ts",
            "interface A {\n  a: number;\n}\n\ninterface B {\n}\n\n\
             export function convert(value: A): B {\n  return { b: value.a };\n}\n\n\
             export function wrap(items: Array<A>): void {}\n",
        ),
    ]);
    let opts = FixOptions {
        check_options: CheckOptions::only([Check::PrivateTypeLeak]),
        include_unsafe: true,
        ..FixOptions::default()
    };
    let before = ws.check(CheckOptions::only([Check::PrivateTypeLeak]));
    assert_eq!(before.findings.len(), 2, "{:?}", before.findings);
    let outcome = ws.apply_fixes(&opts, false).unwrap();
    let titles: Vec<&str> = outcome.applied.iter().map(|f| f.title.as_str()).collect();
    assert_eq!(
        titles,
        [
            "promote leaked private types `A`, `B` to public",
            "promote leaked private type `A` to public"
        ],
        "{outcome:?}"
    );
    assert_eq!(
        read(&dir, "src/index.ts"),
        "export interface A {\n  a: number;\n}\n\nexport interface B {\n}\n\n\
         export function convert(value: A): B {\n  return { b: value.a };\n}\n\n\
         export function wrap(items: Array<A>): void {}\n"
    );
    let after = open(dir.path()).check(CheckOptions::only([Check::PrivateTypeLeak]));
    assert!(after.findings.is_empty(), "{:?}", after.findings);
}

/// Writes every fix planned for `files` and returns the ids of what
/// `remaining_findings` says is left and of what a fresh analysis of the
/// edited project finds, each sorted with its repeats.
fn remaining_and_fresh(files: &[(&str, &str)]) -> (Vec<FindingId>, Vec<FindingId>) {
    remaining_and_fresh_after(files, |ws, report| {
        ws.plan_fixes_for_report(report, &FixOptions::default())
            .unwrap()
    })
}

/// [`remaining_and_fresh`] for the fixes `plan` makes.
fn remaining_and_fresh_after(
    files: &[(&str, &str)],
    plan: impl Fn(&kndo::Workspace, &kndo::Report) -> Vec<Fix>,
) -> (Vec<FindingId>, Vec<FindingId>) {
    let (dir, ws) = project(files);
    let report = ws.check(CheckOptions::default());
    let fixes = plan(&ws, &report);
    let written = ws
        .apply_selected_fixes(&report.findings, &fixes, false)
        .unwrap();
    assert!(!written.applied.is_empty(), "{written:?}");
    let mut remaining: Vec<FindingId> =
        kndo::remaining_findings(&ws, &report.findings, &written.applied)
            .into_iter()
            .map(|f| f.id)
            .collect();
    let mut fresh: Vec<FindingId> = open(dir.path())
        .check(CheckOptions::default())
        .findings
        .into_iter()
        .map(|f| f.id)
        .collect();
    remaining.sort();
    fresh.sort();
    (remaining, fresh)
}

/// A pattern finding counts in `nth` the calls in its enclosing function,
/// not declarations, so it stands where its line says: the second call in
/// a removed function goes with it.
#[test]
fn what_is_left_finds_a_pattern_by_its_line() {
    let (remaining, fresh) = remaining_and_fresh(&[
        (
            "package.json",
            r#"{"name":"pattern","private":true,"main":"index.ts"}"#,
        ),
        (
            ".kndo/packs/calls.toml",
            "[[patterns]]\nid = \"no-eval\"\nseverity = \"warning\"\nforbid_calls = [\"eval\"]\n",
        ),
        (
            "index.ts",
            "function dead() {\n  eval(\"1\");\n  eval(\"2\");\n}\n\n\
             function alive() {\n  eval(\"3\");\n}\n\nalive();\n",
        ),
    ]);
    assert_eq!(remaining, fresh);
}

/// Two imports of one specifier on one line share an id; the one in a
/// removed function goes with it and the other stays.
#[test]
fn what_is_left_tells_two_imports_of_one_specifier_apart() {
    let text = "import { foo } from \"./missing\"; function dead() { return require(\"./missing\"); }\n\
                console.log(foo);\n";
    let files = [
        (
            "package.json",
            r#"{"name":"demo","version":"1.0.0","main":"index.ts","private":true}"#,
        ),
        ("index.ts", text),
    ];
    // `dead` is only `probable` beside an import kndo cannot resolve, so
    // its removal is written by hand.
    let (remaining, fresh) = remaining_and_fresh_after(&files, |_, report| {
        let dead = report
            .findings
            .iter()
            .find(|f| f.subject.render().ends_with("dead"))
            .expect("an unused `dead`");
        let start = text.find("function dead").unwrap() as u32;
        let end = text.find('\n').unwrap() as u32;
        vec![fix_for(dead, vec![edit("index.ts", start, end, "")])]
    });
    assert_eq!(remaining.len(), 1, "{remaining:?}");
    assert_eq!(remaining, fresh);
}

/// A finding whose `resolved_by` findings are all gone goes too, through
/// any chain of them; one with a member that stays, or one this report
/// does not hold, stays.
#[test]
fn what_is_left_drops_a_finding_once_all_that_resolves_it_is_gone() {
    let (_dir, ws) = project(&[("index.ts", "const KEEP=1;\n")]);
    let fixed = file_finding("fixed.ts");
    let staying = file_finding("staying.ts");
    let outside = file_finding("outside.ts");
    let finding = |path: &str, resolved_by: &[&kndo::Finding]| {
        let mut f = file_finding(path);
        f.check = Check::Cyclic;
        f.resolve_by(resolved_by.iter().copied());
        f
    };
    let by_fixed = finding("a.ts", &[&fixed]);
    let by_chain = finding("b.ts", &[&by_fixed]);
    let by_both = finding("c.ts", &[&fixed, &staying]);
    let by_outside = finding("d.ts", &[&outside]);
    let findings = [
        fixed.clone(),
        staying.clone(),
        by_fixed,
        by_chain,
        by_both.clone(),
        by_outside.clone(),
    ];
    let written = [fix_for(&fixed, vec![edit("index.ts", 11, 12, "2")])];
    let left: Vec<FindingId> = kndo::remaining_findings(&ws, &findings, &written)
        .into_iter()
        .map(|f| f.id)
        .collect();
    assert_eq!(left, [staying.id, by_both.id, by_outside.id]);
}

/// A metric is kept as it was, whatever the write removed: the next
/// `kndo check` measures it again.
#[test]
fn what_is_left_keeps_a_metric_as_it_was() {
    let (_dir, ws) = project(&[("index.ts", "const KEEP=1;\n"), ("gone.ts", "")]);
    let mut metric = file_finding("gone.ts");
    metric.check = Check::Metric;
    let unused = file_finding("gone.ts");
    let findings = [metric.clone(), unused.clone()];
    let written = [fix_for(&unused, vec![delete("gone.ts")])];
    let left: Vec<FindingId> = kndo::remaining_findings(&ws, &findings, &written)
        .into_iter()
        .map(|f| f.id)
        .collect();
    assert_eq!(left, [metric.id]);
}

/// Without an entry the flood reaches no file, so any reference counts as
/// use: the first report names only `old`, and `helper`, which only `old`
/// calls, shows once `old` is gone. The report says so with no live file.
#[test]
fn without_an_entry_the_report_says_no_file_is_live() {
    let files = [(
        "main.py",
        "def helper():\n    return 2\n\nclass Thing:\n    def old(self):\n        return helper()\n\nif __name__ == \"__main__\":\n    print(Thing())\n",
    )];
    let (dir, ws) = project(&files);
    let report = ws.check(CheckOptions::default());
    assert_eq!(report.health.files, 1);
    assert_eq!(report.health.live_files, 0);
    let named: Vec<String> = report.findings.iter().map(|f| f.subject.render()).collect();
    assert_eq!(named, ["main.py#Thing.old"]);

    let fixes = ws
        .plan_fixes_for_report(&report, &FixOptions::default())
        .unwrap();
    let written = ws
        .apply_selected_fixes(&report.findings, &fixes, false)
        .unwrap();
    assert!(kndo::remaining_findings(&ws, &report.findings, &written.applied).is_empty());
    let fresh: Vec<String> = open(dir.path())
        .check(CheckOptions::default())
        .findings
        .iter()
        .map(|f| f.subject.render())
        .collect();
    assert_eq!(fresh, ["main.py#helper"]);
}

/// With an entry the report counts the files the flood reached.
#[test]
fn with_an_entry_the_report_counts_the_live_files() {
    let (_dir, ws) = project(&[
        (
            "package.json",
            r#"{"name":"rooted","private":true,"main":"src/main.ts"}"#,
        ),
        ("src/main.ts", "import { used } from \"./lib\";\nused();\n"),
        ("src/lib.ts", "export function used() {}\n"),
        ("src/stale.ts", "export function stale() {}\n"),
    ]);
    let health = ws.check(CheckOptions::default()).health;
    assert_eq!((health.files, health.live_files), (3, 2));
}

/// A leak through an export that is itself reported is resolved by that
/// finding's fix. Promoting the leaked type instead would export a type only
/// that export exposes, which the next analysis reports as internal-only.
#[test]
fn a_finding_other_findings_resolve_gets_no_fix_of_its_own() {
    let (dir, ws) = project(&[
        (
            "package.json",
            r#"{"name":"fixture","version":"1.0.0","main":"src/index.ts"}"#,
        ),
        (
            "src/index.ts",
            "import { run } from './run';
import { kept } from './old';
             export function main(): number {
  return run() + kept();
}
",
        ),
        (
            "src/old.ts",
            "import { make } from './run';
import { gone } from './missing';
             export function kept(): number {
  return 0;
}
             function legacy(): number {
  return make().n + gone();
}
",
        ),
        (
            "src/run.ts",
            "interface Shape { n: number }
export function make(): Shape {
  return { n: 0 };
}
             export function run(): number {
  return make().n;
}
",
        ),
    ]);
    let report = ws.check(CheckOptions::default());
    let leak = report
        .findings
        .iter()
        .find(|f| f.check == kndo::Check::PrivateTypeLeak)
        .unwrap();
    let narrowing = report
        .findings
        .iter()
        .find(|f| f.check == kndo::Check::InternalOnly)
        .unwrap();
    assert_eq!(leak.resolved_by, std::slice::from_ref(&narrowing.id));
    // `legacy` is only probably unused, so `make` is not narrowed this run.
    let opts = FixOptions {
        include_unsafe: true,
        ..FixOptions::default()
    };
    let plan = kndo::FixPlan::new(&ws, &report, &opts).unwrap();
    assert_eq!(plan.no_fix.get(&leak.id), Some(&kndo::NoFix::Resolved));
    assert!(plan.fixes.is_empty(), "{:?}", plan.fixes);
    let before = std::fs::read_to_string(dir.path().join("src/run.ts")).unwrap();
    ws.apply_selected_fixes(&report.findings, &plan.fixes, false)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join("src/run.ts")).unwrap(),
        before
    );
}

/// The plan says why each finding without a fix has none: a file this
/// run keeps, a function whose fix needs that file gone, and a cycle kndo
/// has no edit for.
#[test]
fn the_plan_says_why_a_finding_has_no_fix() {
    let (_dir, ws) = project(&[
        (
            "package.json",
            r#"{"name":"needs","private":true,"main":"src/main.ts"}"#,
        ),
        (
            "src/main.ts",
            "import { other } from './h';\nimport { a } from './a';\n\
             export function main(): number { return other() + a(); }\n",
        ),
        (
            "src/a.ts",
            "import { b } from './b';\nexport function a(): number { return b(); }\n",
        ),
        (
            "src/b.ts",
            "import { a } from './a';\nexport function b(): number { return a(); }\n",
        ),
        (
            "src/h.ts",
            "export function other(): number { return 3; }\n\
             export function legacy(): number { return 5; }\n",
        ),
        (
            "src/stale.ts",
            "import { legacy } from './h';\nexport function stale(): number { return legacy(); }\n",
        ),
    ]);
    let report = ws.check(CheckOptions::default());
    let opts = FixOptions {
        delete_files: false,
        ..FixOptions::default()
    };
    let plan = kndo::FixPlan::new(&ws, &report, &opts).unwrap();
    let mut reasons: Vec<(String, &kndo::NoFix)> = report
        .findings
        .iter()
        .filter_map(|f| Some((f.subject.render(), plan.no_fix.get(&f.id)?)))
        .collect();
    reasons.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        reasons,
        [
            ("src/a.ts -> src/b.ts".to_string(), &kndo::NoFix::NoEdit),
            (
                "src/h.ts#legacy".to_string(),
                &kndo::NoFix::MissingDependency
            ),
            ("src/stale.ts".to_string(), &kndo::NoFix::KeepsFiles),
        ]
    );
    assert!(plan.fixes.is_empty(), "{:?}", plan.fixes);
    let triage = ws.triage(&report, &plan);
    let at = report
        .findings
        .iter()
        .position(|f| f.subject.render() == "src/stale.ts")
        .unwrap();
    assert_eq!(triage.planned(at), Err(&kndo::NoFix::KeepsFiles));
}
