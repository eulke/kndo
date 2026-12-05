//! Adversarial hardening, composition, manifest-tool, and CI-filtering tests.
#![cfg(test)]

use kndo::analyze::CheckOptions;
use kndo::{
    CacheConfig, Check, Confidence, DiskSource, FileRule, Kndo, LivenessRule, PackExtend, PackMeta,
    ProjectPath, RuleEffect, RulePack, RuleTrigger, Severity, rule_packs,
};
use smol_str::SmolStr;
use std::collections::HashSet;
use std::process::Command;

#[test]
fn empty_repository_returns_clean_report() {
    let dir = tempfile::tempdir().unwrap();
    let ws = Kndo::open(dir.path()).unwrap();
    let report = ws.check(CheckOptions::default());
    assert!(report.findings.is_empty());
    assert_eq!(report.health.files, 0);
}

#[test]
fn binary_oversized_and_invalid_utf8_files_are_safely_skipped() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"name":"hardening","private":true,"main":"src/index.ts"}"#,
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/index.ts"),
        "export function main() { return 1; }\n",
    )
    .unwrap();
    // 1. Binary blob disguised as `.ts` (contains NUL bytes)
    std::fs::write(
        dir.path().join("src/blob.ts"),
        b"\x00\x01\x02PNG\x00\x00not actually typescript",
    )
    .unwrap();
    // 2. Oversized > 2 MiB minified bundle
    let big = "export const x = 1;\n".repeat(120_000); // ~2.4 MB
    assert!(big.len() > 2 * 1024 * 1024);
    std::fs::write(dir.path().join("src/huge.min.js"), big).unwrap();
    // 3. Invalid UTF-8 bytes in `.ts`
    std::fs::write(
        dir.path().join("src/latin1.ts"),
        b"export const bad = \"\xff\xfe\xfd\";\n",
    )
    .unwrap();

    let ws = Kndo::builder()
        .source(DiskSource::new(dir.path()).unwrap())
        .no_cache()
        .build()
        .unwrap();
    let report = ws.check(CheckOptions::default());
    // `huge.min.js` is excluded at discovery; `blob.ts` is skipped as generated;
    // neither should crash or trigger false unused findings.
    let paths: Vec<_> = report
        .findings
        .iter()
        .filter_map(|f| f.subject.path().map(|p| p.as_str().to_string()))
        .collect();
    assert!(
        !paths
            .iter()
            .any(|p| p.contains("huge.min.js") || p.contains("blob.ts")),
        "binary/oversized files should be skipped cleanly, got: {paths:?}"
    );
}

#[cfg(unix)]
#[test]
fn symlink_directory_loop_terminates_cleanly() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/sub")).unwrap();
    std::fs::write(
        dir.path().join("src/main.go"),
        "package main\nfunc main() {}\n",
    )
    .unwrap();
    symlink(dir.path().join("src"), dir.path().join("src/sub/loop")).unwrap();

    let ws = Kndo::builder()
        .source(DiskSource::new(dir.path()).unwrap())
        .no_cache()
        .build()
        .unwrap();
    assert_eq!(ws.graph().files.len(), 1);
}

#[test]
fn gitignore_and_kndoignore_work_without_git_dir() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".gitignore"), "ignored_by_git/\n").unwrap();
    std::fs::write(
        dir.path().join(".kndoignore"),
        "generated/*\n!generated/keep.ts\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("ignored_by_git")).unwrap();
    std::fs::create_dir_all(dir.path().join("generated")).unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("ignored_by_git/skip.ts"),
        "export const a = 1;\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("generated/drop.ts"),
        "export const b = 2;\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("generated/keep.ts"),
        "export const c = 3;\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/index.ts"),
        "import { c } from '../generated/keep';\nconsole.log(c);\n",
    )
    .unwrap();

    let ws = Kndo::builder()
        .source(DiskSource::new(dir.path()).unwrap())
        .no_cache()
        .build()
        .unwrap();
    let files: HashSet<&str> = ws.graph().files.iter().map(|f| f.path.as_str()).collect();
    assert!(files.contains("src/index.ts"), "files: {files:?}");
    assert!(
        files.contains("generated/keep.ts"),
        "negated file should stay: {files:?}"
    );
    assert!(
        !files.contains("ignored_by_git/skip.ts"),
        "gitignore must apply without .git"
    );
    assert!(
        !files.contains("generated/drop.ts"),
        "kndoignore must exclude generated/"
    );
}

#[test]
fn concurrent_disk_cache_writes_are_safe_and_deterministic() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"name":"concurrent","private":true,"main":"src/index.ts"}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/index.ts"),
        "import { ok } from './util';\nexport function run() { return ok(); }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/util.ts"),
        "export function ok() { return 42; }\nexport function dead() { return 0; }\n",
    )
    .unwrap();

    let baseline = Kndo::builder()
        .source(DiskSource::new(dir.path()).unwrap())
        .no_cache()
        .build()
        .unwrap()
        .check(CheckOptions::default());

    let root = dir.path().to_path_buf();
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let p = root.clone();
            std::thread::spawn(move || {
                let ws = Kndo::builder()
                    .source(DiskSource::new(&p).unwrap())
                    .cache(CacheConfig::Default)
                    .build()
                    .unwrap();
                ws.check(CheckOptions::default())
            })
        })
        .collect();

    for h in handles {
        let rep = h.join().unwrap();
        assert_eq!(rep.findings, baseline.findings);
    }
}

#[test]
fn rule_pack_extends_handles_diamonds_cycles_and_file_paths() {
    // Diamond + cycle: A extends [B, C, nextjs], B extends [D], C extends [D, A]
    let pack_a = RulePack {
        pack: PackMeta {
            id: SmolStr::new_static("a"),
            extends: vec![
                PackExtend::Id(SmolStr::new_static("b")),
                PackExtend::Id(SmolStr::new_static("c")),
                PackExtend::Id(SmolStr::new_static("nextjs")),
            ],
            ..PackMeta::default()
        },
        liveness: vec![LivenessRule {
            id: SmolStr::new_static("a:custom"),
            trigger: RuleTrigger::Marker(SmolStr::new_static("*CustomA")),
            effect: RuleEffect::ProductionRoot,
            roles: Vec::new(),
        }],
        ..RulePack::default()
    };
    let pack_b = RulePack {
        pack: PackMeta {
            id: SmolStr::new_static("b"),
            extends: vec![PackExtend::Id(SmolStr::new_static("d"))],
            ..PackMeta::default()
        },
        ..RulePack::default()
    };
    let pack_c = RulePack {
        pack: PackMeta {
            id: SmolStr::new_static("c"),
            extends: vec![
                PackExtend::Id(SmolStr::new_static("d")),
                PackExtend::Id(SmolStr::new_static("a")),
            ],
            ..PackMeta::default()
        },
        ..RulePack::default()
    };
    let pack_d = RulePack {
        pack: PackMeta {
            id: SmolStr::new_static("d"),
            ..PackMeta::default()
        },
        files: vec![FileRule {
            id: Some(SmolStr::new_static("d:file")),
            pattern: SmolStr::new_static("*custom.config.*"),
            role: None,
            effect: Some(RuleEffect::ToolingRoot),
        }],
        ..RulePack::default()
    };

    let expanded = rule_packs::expand_packs(vec![pack_a, pack_b, pack_c, pack_d]).unwrap();
    let names: Vec<&str> = expanded.iter().map(|p| p.pack.id.as_str()).collect();
    // `d` and `react` (pulled transitively via `nextjs`) each appear exactly once, and cycle terminates.
    assert_eq!(
        names.iter().filter(|&&n| n == "d").count(),
        1,
        "names: {names:?}"
    );
    assert_eq!(
        names.iter().filter(|&&n| n == "react").count(),
        1,
        "names: {names:?}"
    );
    assert_eq!(
        names.iter().filter(|&&n| n == "nextjs").count(),
        1,
        "names: {names:?}"
    );
    assert_eq!(
        names.iter().filter(|&&n| n == "a").count(),
        1,
        "names: {names:?}"
    );

    // Verify `FilePath` / `[[files]]` keeps config files alive via auto-detected `vite` pack.
    let ws = Kndo::from_memory([
        (
            "package.json",
            r#"{"name":"app","private":true,"main":"src/index.ts","devDependencies":{"vite":"^6.0.0"}}"#,
        ),
        ("vite.config.ts", "export default { base: '/' };\n"),
        ("src/index.ts", "export function main() {}\n"),
    ])
    .unwrap();
    assert!(ws.detected_pack_ids().iter().any(|id| id == "vite"));
    let report = ws.check(CheckOptions::only([Check::Unused]));
    assert!(
        report.findings.is_empty(),
        "vite.config.ts should be ToolingRoot under auto-detected vite pack: {:?}",
        report.findings
    );
}

#[test]
fn manifest_tool_invocations_prevent_false_unused_deps_across_ecosystems() {
    // 1. npm: `typescript` invoked via `tsc` in scripts, `@tsconfig/node20` via `tsconfig#extends`,
    //    `eslint` via `eslintConfig` & `prettier` via `prettier` block (`ConfigRule::emit_value`);
    //    `left-pad` is truly unused Runtime dep.
    let ws = Kndo::from_memory([
        (
            "package.json",
            r#"{
              "name": "web",
              "private": true,
              "main": "src/index.ts",
              "scripts": { "typecheck": "tsc --noEmit" },
              "eslintConfig": { "root": true },
              "prettier": { "semi": true },
              "dependencies": { "left-pad": "^1.0.0" },
              "devDependencies": {
                "typescript": "^5.0.0",
                "eslint": "^9.0.0",
                "prettier": "^3.0.0",
                "@tsconfig/node20": "^20.0.0",
                "unused-dev-tool": "^1.0.0"
              }
            }"#,
        ),
        (
            "tsconfig.json",
            r#"{ "extends": "@tsconfig/node20/tsconfig.json" }"#,
        ),
        ("src/index.ts", "export function main() { return 1; }\n"),
    ])
    .unwrap();

    let report = ws.check(CheckOptions::only([Check::UnusedDependency]));
    let unused_pkgs: HashSet<&str> = report
        .findings
        .iter()
        .filter_map(|f| match &f.subject {
            kndo::Subject::Dependency { package, .. } => Some(package.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        !unused_pkgs.contains("typescript"),
        "tsc script should satisfy typescript"
    );
    assert!(
        !unused_pkgs.contains("eslint"),
        "eslintConfig should satisfy eslint via eslint pack emit_value"
    );
    assert!(
        !unused_pkgs.contains("prettier"),
        "prettier config block should satisfy prettier via prettier pack emit_value"
    );
    assert!(
        !unused_pkgs.contains("@tsconfig/node20"),
        "tsconfig extends should satisfy @tsconfig/node20"
    );
    assert!(
        unused_pkgs.contains("left-pad"),
        "real unused runtime dep must be reported"
    );
    assert!(
        unused_pkgs.contains("unused-dev-tool"),
        "uninvoked dev dep still reported at Possible confidence"
    );

    // Filtering by `--min-confidence probable` keeps runtime `left-pad` and drops dev `unused-dev-tool`.
    let mut filtered = report.clone();
    kndo::filter_report_by_confidence(&mut filtered, Confidence::Probable);
    let probable_pkgs: HashSet<&str> = filtered
        .findings
        .iter()
        .filter_map(|f| match &f.subject {
            kndo::Subject::Dependency { package, .. } => Some(package.as_str()),
            _ => None,
        })
        .collect();
    assert!(probable_pkgs.contains("left-pad"));
    assert!(!probable_pkgs.contains("unused-dev-tool"));

    // 2. Python: `[tool.ruff]` and `[tool.mypy]` satisfy dev dependencies.
    let py_ws = Kndo::from_memory([
        (
            "pyproject.toml",
            r#"
[project]
name = "demo"
dependencies = ["requests>=2.0"]

[project.optional-dependencies]
dev = ["ruff>=0.5", "mypy>=1.0", "pytest>=8.0"]

[tool.ruff]
line-length = 100

[tool.mypy]
strict = true
"#,
        ),
        ("demo/__init__.py", "import requests\n"),
    ])
    .unwrap();
    let py_rep = py_ws.check(CheckOptions::only([Check::UnusedDependency]));
    let py_unused: HashSet<&str> = py_rep
        .findings
        .iter()
        .filter_map(|f| match &f.subject {
            kndo::Subject::Dependency { package, .. } => Some(package.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        !py_unused.contains("ruff"),
        "[tool.ruff] should satisfy ruff"
    );
    assert!(
        !py_unused.contains("mypy"),
        "[tool.mypy] should satisfy mypy"
    );
    assert!(
        !py_unused.contains("requests"),
        "imported runtime dep must be used"
    );
    assert!(py_ws.detected_pack_ids().iter().any(|id| id == "pytest"));
}

#[test]
fn git_since_filtering_and_fail_on_thresholds_work() {
    let dir = tempfile::tempdir().unwrap();
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .env("GIT_AUTHOR_NAME", "kndo")
            .env("GIT_AUTHOR_EMAIL", "kndo@example.com")
            .env("GIT_COMMITTER_NAME", "kndo")
            .env("GIT_COMMITTER_EMAIL", "kndo@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {:?} failed: {:?}", args, out);
    };
    run_git(&["init", "-q"]);
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"name":"git-demo","private":true,"main":"src/index.ts"}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/index.ts"),
        "export function main() { return 1; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/old_dead.ts"),
        "export function legacyDead() { return 0; }\n",
    )
    .unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-q", "-m", "init"]);

    // Add a new dead file in the working tree without touching `src/old_dead.ts`.
    std::fs::write(
        dir.path().join("src/new_dead.ts"),
        "export function freshDead() { return 0; }\n",
    )
    .unwrap();

    let ws = Kndo::builder()
        .source(DiskSource::new(dir.path()).unwrap())
        .no_cache()
        .build()
        .unwrap();
    let mut report = ws.check(CheckOptions::only([Check::Unused]));
    let changed = kndo::git_changed_files(dir.path(), "HEAD").unwrap();
    assert!(changed.contains(&ProjectPath::new("src/new_dead.ts")));
    assert!(!changed.contains(&ProjectPath::new("src/old_dead.ts")));

    kndo::filter_report_by_paths(&mut report, &changed);
    assert!(!report.findings.is_empty());
    assert!(
        report
            .findings
            .iter()
            .all(|f| f.subject.path() == Some(&ProjectPath::new("src/new_dead.ts")))
    );

    // Fail-on threshold checks: `Unused` is Warning, so Error passes while Warning/Info fail.
    assert!(!kndo::should_fail_findings(&report.findings, None));
    assert!(!kndo::should_fail_findings(
        &report.findings,
        Some(Severity::Error)
    ));
    assert!(kndo::should_fail_findings(
        &report.findings,
        Some(Severity::Warning)
    ));
    assert!(kndo::should_fail_findings(
        &report.findings,
        Some(Severity::Info)
    ));
}

#[test]
fn apply_selected_fixes_rejects_parent_traversal_and_symlink_escape() {
    use kndo::{FileOp, FindingId, Fix, FixSafety, Span, Subject, TextEdit};

    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, b"keep").unwrap();

    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{"name":"containment","private":true,"main":"src/index.ts"}"#,
    )
    .unwrap();
    std::fs::write(root.join("src/index.ts"), "export function main() {}\n").unwrap();
    // Same-named file inside root must NOT be aliased by `../secret.txt`.
    std::fs::write(root.join("secret.txt"), b"inside-keep").unwrap();

    // 1. Direct `..` in `ProjectPath::new` is rejected (normalized to empty) and not aliased.
    assert_eq!(ProjectPath::new("../secret.txt").as_str(), "");
    assert_eq!(ProjectPath::new("src/../../secret.txt").as_str(), "");
    assert_eq!(ProjectPath::new("src/../lib.rs").as_str(), "lib.rs");

    // 2. Deserialized `Fix` bypassing `ProjectPath::new` with `../secret.txt` (Edit + DeleteFile).
    let raw_edit_fix: Fix = serde_json::from_value(serde_json::json!({
        "finding_id": FindingId::derive(Check::Unused, None, &Subject::File { path: ProjectPath::new("src/index.ts") }),
        "check": "unused",
        "title": "traversal edit",
        "safety": "safe",
        "ops": [{
            "kind": "edit",
            "path": "../secret.txt",
            "span": { "start": 0, "end": 4 },
            "replacement": "pwned"
        }]
    }))
    .unwrap();
    let raw_del_fix: Fix = serde_json::from_value(serde_json::json!({
        "finding_id": FindingId::derive(Check::Unused, None, &Subject::File { path: ProjectPath::new("src/index.ts") }),
        "check": "unused",
        "title": "traversal delete",
        "safety": "safe",
        "ops": [{
            "kind": "delete-file",
            "path": "../secret.txt"
        }]
    }))
    .unwrap();

    let ws = Kndo::builder()
        .source(DiskSource::new(root).unwrap())
        .no_cache()
        .build()
        .unwrap();

    let trav_outcome = ws
        .apply_selected_fixes(&[], &[raw_edit_fix, raw_del_fix], false)
        .unwrap();
    assert!(trav_outcome.applied.is_empty(), "{trav_outcome:?}");
    assert_eq!(trav_outcome.skipped.len(), 2, "{trav_outcome:?}");
    assert_eq!(std::fs::read(&secret).unwrap(), b"keep");
    assert_eq!(
        std::fs::read(root.join("secret.txt")).unwrap(),
        b"inside-keep"
    );

    // 3. Symlink file and symlink parent directory inside workspace pointing outside.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        symlink(&secret, root.join("src/link_file.ts")).unwrap();
        symlink(outside.path(), root.join("src/link_dir")).unwrap();

        let ws_sym = Kndo::builder()
            .source(DiskSource::new(root).unwrap())
            .no_cache()
            .build()
            .unwrap();

        let mk_edit = |rel: &str| Fix {
            finding_id: FindingId::derive(
                Check::Unused,
                None,
                &Subject::File {
                    path: ProjectPath::new(rel),
                },
            ),
            check: Check::Unused,
            title: format!("edit {rel}"),
            safety: FixSafety::Safe,
            ops: vec![FileOp::Edit(TextEdit {
                path: ProjectPath::new(rel),
                span: Span::new(0, 4),
                replacement: "pwned".to_string(),
            })],
        };
        let mk_del = |rel: &str| Fix {
            finding_id: FindingId::derive(
                Check::Unused,
                None,
                &Subject::File {
                    path: ProjectPath::new(rel),
                },
            ),
            check: Check::Unused,
            title: format!("del {rel}"),
            safety: FixSafety::Safe,
            ops: vec![FileOp::DeleteFile {
                path: ProjectPath::new(rel),
            }],
        };

        let sym_fixes = vec![
            mk_edit("src/link_file.ts"),
            mk_del("src/link_file.ts"),
            mk_edit("src/link_dir/secret.txt"),
            mk_del("src/link_dir/secret.txt"),
        ];
        let sym_outcome = ws_sym.apply_selected_fixes(&[], &sym_fixes, false).unwrap();
        assert!(sym_outcome.applied.is_empty(), "{sym_outcome:?}");
        assert_eq!(sym_outcome.skipped.len(), 4, "{sym_outcome:?}");
        assert!(
            sym_outcome
                .skipped
                .iter()
                .all(|s| s.reason.contains("symlink")),
            "{:?}",
            sym_outcome.skipped
        );
        assert_eq!(std::fs::read(&secret).unwrap(), b"keep");
        assert!(root.join("src/link_file.ts").symlink_metadata().is_ok());
    }
}
