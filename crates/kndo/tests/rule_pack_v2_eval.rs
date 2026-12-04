//! End-to-end integration tests for `RulePackV2` Block A, Block B (Level 1), Block C,
//! `kndo-ignore` comma-separated & `rule_id` matching, `Baseline`/`DiffReport`,
//! `format.rs` `rule_id` rendering, `filter_report_by_paths` (`Subject::Dir`), and
//! warm `.kndo/cache/ir-v1.bin` byte-identity.

use kndo::analyze::{Baseline, CheckOptions, diff_baseline, diff_reports};
use kndo::format::{render_diff_compact, render_report_compact};
use kndo::{
    BoundaryRule, CallMatcher, Check, DiskSource, FileRole, ImpliedDepRule, Kndo, LivenessRule,
    MetricMeasure, MetricRule, MetricTarget, OverrideRules, PackMeta, PatternRule, ProjectPath,
    RuleEffect, RulePackV2, RuleTrigger, RuntimeRules, Severity, Subject, SymbolKind,
    SymbolMatcher, SymbolRequirement, Visibility, filter_report_by_paths,
};
use smol_str::SmolStr;
use std::collections::{BTreeMap, HashSet};

fn make_ts_pack(id: &str) -> RulePackV2 {
    RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new(id),
            ecosystem: Some(SmolStr::new("js")),
            ..PackMeta::default()
        },
        ..RulePackV2::default()
    }
}

#[test]
fn rule_pack_v2_end_to_end_blocks_suppression_baseline_format_and_cache_identity() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/ui")).unwrap();
    std::fs::create_dir_all(root.join("src/db")).unwrap();
    std::fs::create_dir_all(root.join("src/shared")).unwrap();

    std::fs::write(
        root.join("package.json"),
        r#"{
  "name": "v2-e2e",
  "version": "1.0.0",
  "main": "src/index.ts",
  "dependencies": {
    "evil-pkg": "1.0.0"
  }
}"#,
    )
    .unwrap();

    std::fs::write(
        root.join("src/index.ts"),
        r#"export { renderView, ignoredView } from './ui/view';
export { sharedOk } from './shared/ok';
"#,
    )
    .unwrap();

    // UI layer:
    // - imports `node:fs` (covered by `[runtime]`)
    // - imports `../db/repo` (violates `forbid_imports_to` & `allow_only_imports_to`)
    // - imports `evil-pkg` (violates `forbid_packages`)
    // - calls `legacyApi` (violates `no-legacy-calls` via `CallMatcher::Name`)
    // - calls `eval("1+1")` (violates `forbid_calls = ["eval"]`)
    // - `ignoredView` suppresses BOTH `unused` and `no-legacy-calls` via comma-separated `kndo-ignore`!
    std::fs::write(
        root.join("src/ui/view.ts"),
        r#"import * as nodeFs from 'node:fs';
import { queryDb, legacyApi } from '../db/repo';
import { sharedOk } from '../shared/ok';
import { helper } from './helper';
import * as evil from 'evil-pkg';

export function renderView(a: number, b: number, c: number): CustomGlobal {
    void nodeFs;
    void sharedOk;
    void evil;
    helper();
    // kndo-ignore: no-eval
    eval('1+1');
    if (a > 0 && b > 0 && c > 0) {
        return queryDb();
    }
    return legacyApi();
}

export function ignoredView(): void {
    // kndo-ignore: unused, no-legacy-calls -- intentional legacy bridge
    legacyApi();
}
"#,
    )
    .unwrap();

    // Line-1 file-level suppression for boundary rule in ui/suppressed.ts
    std::fs::write(
        root.join("src/ui/suppressed.ts"),
        r#"// kndo-ignore: no-ui-to-db
import { queryDb } from '../db/repo';
export function suppressedBridge(): void {
    queryDb();
}
"#,
    )
    .unwrap();

    std::fs::write(
        root.join("src/ui/helper.ts"),
        r#"export function helper(): void {}
"#,
    )
    .unwrap();

    std::fs::write(
        root.join("src/db/repo.ts"),
        r#"export function queryDb(): CustomGlobal {
    return globalHook;
}

/** @deprecated */
export function legacyApi(): CustomGlobal {
    return globalHook;
}
"#,
    )
    .unwrap();

    std::fs::write(
        root.join("src/shared/ok.ts"),
        r#"export function sharedOk(): number {
    return 1;
}
"#,
    )
    .unwrap();

    // Non-source file in `project_files` caught by `forbid_extensions = [".txt"]`
    std::fs::write(root.join("src/ui/notes.txt"), "forbidden\n").unwrap();

    let mut pack = make_ts_pack("corp-arch");
    pack.runtime = RuntimeRules {
        stdlib_prefixes: vec![SmolStr::new("node:")],
        builtin_types: vec![SmolStr::new("CustomGlobal")],
        builtin_values: vec![SmolStr::new("globalHook")],
        ..RuntimeRules::default()
    };
    pack.boundaries = vec![BoundaryRule {
        id: SmolStr::new("no-ui-to-db"),
        description: Some(SmolStr::new("UI must not import DB")),
        severity: Severity::Error,
        from: vec![SmolStr::new("src/ui/**")],
        forbid_imports_to: vec![SmolStr::new("src/db/**")],
        allow_only_imports_to: vec![SmolStr::new("src/shared/**")],
        forbid_packages: vec![SmolStr::new("evil-*")],
        public_entries_only: false,
        roles: Vec::new(),
    }];
    pack.metrics = vec![
        MetricRule {
            id: SmolStr::new("max-params"),
            description: None,
            severity: Severity::Warning,
            target: MetricTarget::Symbol,
            measure: MetricMeasure::ParamCount,
            max: 2,
            scope: vec![SmolStr::new("src/ui/**")],
            roles: Vec::new(),
        },
        MetricRule {
            id: SmolStr::new("max-dir-files"),
            description: None,
            severity: Severity::Info,
            target: MetricTarget::Dir,
            measure: MetricMeasure::FileCount,
            max: 2,
            scope: vec![SmolStr::new("src/ui/**")],
            roles: Vec::new(),
        },
    ];
    pack.patterns = vec![
        PatternRule {
            id: SmolStr::new("no-eval"),
            description: None,
            severity: Severity::Error,
            scope: Vec::new(),
            roles: Vec::new(),
            forbid_calls: vec![CallMatcher::Name(SmolStr::new("eval"))],
            match_symbol: None,
            require: None,
            forbid_extensions: Vec::new(),
            max_name_len: None,
        },
        PatternRule {
            id: SmolStr::new("no-legacy-calls"),
            description: None,
            severity: Severity::Warning,
            scope: Vec::new(),
            roles: Vec::new(),
            forbid_calls: vec![CallMatcher::Name(SmolStr::new("legacyApi"))],
            match_symbol: None,
            require: None,
            forbid_extensions: Vec::new(),
            max_name_len: None,
        },
        PatternRule {
            id: SmolStr::new("no-txt"),
            description: None,
            severity: Severity::Warning,
            scope: vec![SmolStr::new("src/ui/**")],
            roles: Vec::new(),
            forbid_calls: Vec::new(),
            match_symbol: None,
            require: None,
            forbid_extensions: vec![SmolStr::new("txt")],
            max_name_len: None,
        },
        PatternRule {
            id: SmolStr::new("short-names"),
            description: None,
            severity: Severity::Info,
            scope: vec![SmolStr::new("src/shared/**")],
            roles: Vec::new(),
            forbid_calls: Vec::new(),
            match_symbol: Some(SymbolMatcher {
                kind: Some(SymbolKind::Function),
                visibility: Some(Visibility::Exported),
                ..SymbolMatcher::default()
            }),
            require: Some(SymbolRequirement {
                max_params: Some(1),
                ..SymbolRequirement::default()
            }),
            forbid_extensions: Vec::new(),
            max_name_len: Some(6),
        },
    ];

    // 1. No-cache run
    let ws_nocache = Kndo::builder()
        .source(DiskSource::new(root).unwrap())
        .no_cache()
        .with_rule_pack_v2(pack.clone())
        .build()
        .unwrap();
    let rep_nocache = ws_nocache.check(CheckOptions::default());

    // 2. Cold + Warm cache runs must produce byte-identical JSON output!
    let ws_cold = Kndo::builder()
        .source(DiskSource::new(root).unwrap())
        .with_rule_pack_v2(pack.clone())
        .build()
        .unwrap();
    let rep_cold = ws_cold.check(CheckOptions::default());

    let ws_warm = Kndo::builder()
        .source(DiskSource::new(root).unwrap())
        .with_rule_pack_v2(pack.clone())
        .build()
        .unwrap();
    assert_eq!(
        ws_warm.graph().cache_stats.misses,
        0,
        "warm run must hit cache on all files"
    );
    let rep_warm = ws_warm.check(CheckOptions::default());

    let json_nocache = serde_json::to_string(&rep_nocache).unwrap();
    let json_cold = serde_json::to_string(&rep_cold).unwrap();
    let json_warm = serde_json::to_string(&rep_warm).unwrap();
    assert_eq!(json_nocache, json_cold);
    assert_eq!(json_nocache, json_warm);

    // 3. Verify suppressions (`eval` + `ignoredView` deprecated call + line-1 `suppressed.ts` boundary)
    assert_eq!(
        rep_warm.suppressed, 3,
        "expected 3 suppressed findings, got: {:?}",
        rep_warm.findings
    );

    // Verify `node:fs` runtime stdlib suppressed undeclared-dependency
    assert!(
        !rep_warm
            .findings
            .iter()
            .any(|f| f.check == Check::UndeclaredDependency),
        "runtime stdlib prefix `node:` must prevent undeclared-dependency: {:?}",
        rep_warm.findings
    );

    // Verify active Block B findings
    let has_rule = |rid: &str, pred: &dyn Fn(&Subject) -> bool| -> bool {
        rep_warm
            .findings
            .iter()
            .any(|f| f.rule_id.as_deref() == Some(rid) && pred(&f.subject))
    };
    assert!(has_rule("no-ui-to-db", &|s| matches!(
        s,
        Subject::Import { path, specifier } if path.as_str() == "src/ui/view.ts" && specifier == "../db/repo"
    )));
    assert!(has_rule("no-ui-to-db", &|s| matches!(
        s,
        Subject::Import { path, specifier } if path.as_str() == "src/ui/view.ts" && specifier == "evil-pkg"
    )));
    assert!(has_rule("max-params", &|s| matches!(
        s,
        Subject::Symbol { name, .. } if name == "renderView"
    )));
    assert!(has_rule("max-dir-files", &|s| matches!(
        s,
        Subject::Dir { path } if path.as_str() == "src/ui"
    )));
    assert!(has_rule("no-legacy-calls", &|s| matches!(
        s,
        Subject::Symbol { name, .. } if name == "renderView"
    )));
    assert!(has_rule("no-txt", &|s| matches!(
        s,
        Subject::File { path } if path.as_str() == "src/ui/notes.txt"
    )));
    assert!(has_rule("short-names", &|s| matches!(
        s,
        Subject::Symbol { name, .. } if name == "sharedOk"
    )));

    // 4. Compact formatting includes `check/rule_id`
    let rendered = render_report_compact(&rep_warm);
    assert!(rendered.contains("boundary/no-ui-to-db"), "{rendered}");
    assert!(rendered.contains("metric/max-dir-files"), "{rendered}");
    assert!(rendered.contains("pattern/no-txt"), "{rendered}");

    // 5. `filter_report_by_paths` retains `Subject::Dir` when a file inside that dir changed
    let mut filtered = rep_warm.clone();
    let changed = HashSet::from([ProjectPath::new("src/ui/helper.ts")]);
    filter_report_by_paths(&mut filtered, &changed);
    assert!(
        filtered
            .findings
            .iter()
            .any(|f| matches!(&f.subject, Subject::Dir { path } if path.as_str() == "src/ui")),
        "Subject::Dir finding must be retained when a child file changed: {:?}",
        filtered.findings
    );

    // 6. Baseline + DiffReport roundtrip & Block C override severity/disable_rules
    let baseline = Baseline::from_report(&rep_warm);
    let diff_same = diff_baseline(&baseline, &rep_warm);
    assert!(diff_same.added.is_empty() && diff_same.fixed.is_empty());
    assert_eq!(diff_same.unchanged, rep_warm.findings.len() as u64);

    let mut overridden_pack = pack.clone();
    overridden_pack.overrides = OverrideRules {
        disable_rules: vec![SmolStr::new("no-txt")],
        severity: BTreeMap::from([(SmolStr::new("max-params"), Severity::Error)]),
        exempt_paths: vec![SmolStr::new("src/shared/**")],
        ..OverrideRules::default()
    };
    let rep_overridden = ws_warm.check(CheckOptions::default().with_rule_pack_v2(overridden_pack));
    // Note: ws_warm already holds `pack`, and merged opts runs both; disabling `no-txt` in
    // overrides disables `no-txt` across all packs, `max-params` becomes `Error`, and `src/shared/**` is exempted!
    assert!(
        !rep_overridden
            .findings
            .iter()
            .any(|f| f.rule_id.as_deref() == Some("no-txt"))
    );
    assert!(!rep_overridden.findings.iter().any(|f| {
        f.subject
            .path()
            .is_some_and(|p| p.as_str().starts_with("src/shared"))
    }));
    assert!(
        rep_overridden
            .findings
            .iter()
            .find(|f| f.rule_id.as_deref() == Some("max-params"))
            .is_some_and(|f| f.severity == Severity::Error)
    );

    let diff_ov = diff_reports(&rep_warm, &rep_overridden);
    assert!(!diff_ov.fixed.is_empty());
    let diff_text = render_diff_compact(&diff_ov);
    assert!(diff_text.contains("fixed"), "{diff_text}");
}

#[test]
fn rule_pack_v2_implied_deps_liveness_roles_and_transitive_inheritance_e2e() {
    let ws = Kndo::from_memory([
        (
            "package.json",
            br#"{
  "name": "liveness-v2",
  "private": true,
  "main": "src/index.ts",
  "dependencies": {
    "my-orm": "^1.0.0",
    "orm-plugin": "^1.0.0"
  }
}"#
            .as_slice(),
        ),
        ("orm.config.json", br#"{"dialect":"sqlite"}"#.as_slice()),
        (
            "src/index.ts",
            br#"import 'my-orm';
export class BaseWidget {
    render(): void {}
}
export class MidWidget extends BaseWidget {}
"#,
        ),
        (
            "src/widgets/leaf.ts",
            br#"import { MidWidget } from '../index';
export class LeafWidget extends MidWidget {
    mount(): void {}
}
"#,
        ),
        (
            "src/docs/guide.ts",
            br#"export function docOnlySample(): void {}
"#,
        ),
    ])
    .unwrap();

    let mut pack = make_ts_pack("framework-v2");
    pack.files = vec![kndo::FileRule {
        id: Some(SmolStr::new("docs-role")),
        pattern: SmolStr::new("src/docs/**"),
        role: Some(FileRole::Docs),
        effect: Some(RuleEffect::ToolingRoot),
    }];
    pack.implied_deps = vec![ImpliedDepRule {
        id: Some(SmolStr::new("orm-plugin-implied")),
        when_dep: Some(SmolStr::new("my-orm")),
        when_file: Some(SmolStr::new("orm.config.json")),
        implies: vec![SmolStr::new("orm-plugin")],
        satisfies_unused: true,
        satisfies_undeclared: false,
    }];
    pack.liveness = vec![LivenessRule {
        id: SmolStr::new("widget-lifecycle"),
        trigger: RuleTrigger::InheritsFrom {
            base: SmolStr::new("BaseWidget"),
            member: Some(SmolStr::new("mount")),
        },
        effect: RuleEffect::ProductionRoot,
        roles: vec![FileRole::Production],
    }];

    // Pass pack to BOTH GraphBuilder (for [[files]].role) and CheckOptions!
    let ws2 = Kndo::builder()
        .source(kndo::MemorySource::from_entries([
            (
                "package.json",
                br#"{
  "name": "liveness-v2",
  "private": true,
  "main": "src/index.ts",
  "dependencies": {
    "my-orm": "^1.0.0",
    "orm-plugin": "^1.0.0"
  }
}"#
                .as_slice(),
            ),
            ("orm.config.json", br#"{"dialect":"sqlite"}"#.as_slice()),
            (
                "src/index.ts",
                br#"import 'my-orm';
export class BaseWidget {
    render(): void {}
}
export class MidWidget extends BaseWidget {}
"#
                .as_slice(),
            ),
            (
                "src/widgets/leaf.ts",
                br#"import { MidWidget } from '../index';
export class LeafWidget extends MidWidget {
    mount(): void {}
}
"#
                .as_slice(),
            ),
            (
                "src/docs/guide.ts",
                br#"export function docOnlySample(): void {}
"#
                .as_slice(),
            ),
        ]))
        .no_cache()
        .with_rule_pack_v2(pack)
        .build()
        .unwrap();
    let _ = ws;

    let report = ws2.check(CheckOptions::default());
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.check == Check::UnusedDependency),
        "orm-plugin must be satisfied by [[implied_deps]]: {:?}",
        report.findings
    );
    assert!(
        !report.findings.iter().any(|f| {
            f.check == Check::Unused
                && (f.subject.render().contains("LeafWidget.mount")
                    || f.subject.render().contains("docOnlySample"))
        }),
        "transitive InheritsFrom (`LeafWidget -> MidWidget -> BaseWidget`) and Docs role must keep symbols live: {:?}",
        report.findings
    );
}

#[test]
fn rust_cross_file_marked_call_and_runtime_overlay_e2e() {
    let ws = Kndo::from_memory([
        (
            "Cargo.toml",
            br#"[package]
name = "marked-calls"
version = "0.1.0"
edition = "2024"
"#
            .as_slice(),
        ),
        (
            "src/main.rs",
            br#"mod legacy;

fn main() {
    legacy::old_api();
    legacy::older_api();
    legacy::eq_api();
    legacy::bare_api();
    // kndo-ignore: no-deprecated-calls
    legacy::old_api();
}
"#
            .as_slice(),
        ),
        (
            "src/legacy.rs",
            br#"#[deprecated(note = "use new_api")]
pub fn old_api() {}

#[deprecated(since = "1.0.0", note = "use new_api")]
pub fn older_api() {}

#[deprecated = "use new_api"]
pub fn eq_api() {}

#[deprecated]
pub fn bare_api() {}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let mut pack = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("rust-arch"),
            ecosystem: Some(SmolStr::new("rust")),
            ..PackMeta::default()
        },
        ..RulePackV2::default()
    };
    pack.patterns.push(PatternRule {
        id: SmolStr::new("no-deprecated-calls"),
        description: None,
        severity: Severity::Warning,
        scope: Vec::new(),
        roles: Vec::new(),
        forbid_calls: vec![CallMatcher::Marked {
            marker: SmolStr::new("deprecated"),
        }],
        match_symbol: None,
        require: None,
        forbid_extensions: Vec::new(),
        max_name_len: None,
    });

    let report = ws.check(CheckOptions::default().with_rule_pack_v2(pack));
    assert_eq!(
        report.suppressed, 1,
        "fifth call in main() must be suppressed"
    );
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|f| f.rule_id.as_deref() == Some("no-deprecated-calls"))
            .count(),
        4,
        "expected 4 unsuppressed cross-file #[deprecated] call findings (note, since+note, =, bare): {:?}",
        report.findings
    );
}

#[test]
fn ts_cyclic_aliases_stdlib_prefix_boundary_and_disable_file_role_e2e() {
    // 1. Real TS cyclic private type aliases (`type A = B[]; type B = A[]`) vs non-cyclic `type Safe = Pub`
    let ws_alias = Kndo::from_memory([
        (
            "package.json",
            br#"{
  "name": "cyclic-leak-lib",
  "version": "1.0.0",
  "main": "src/index.ts"
}"#
            .as_slice(),
        ),
        (
            "src/index.ts",
            br#"export interface Pub { x: number }
type A = B[];
type B = A[];
type Safe = Pub;

export function leakCycle(): A {
    return [];
}

export function safeFn(): Safe {
    return { x: 1 };
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();
    let rep_alias = ws_alias.check(CheckOptions::only([Check::PrivateTypeLeak]));
    let leak_subjects: Vec<String> = rep_alias
        .findings
        .iter()
        .map(|f| f.subject.render())
        .collect();
    assert_eq!(
        leak_subjects,
        vec!["src/index.ts#leakCycle"],
        "real TS cyclic private type aliases must trigger PrivateTypeLeak without flagging Safe: {:?}",
        rep_alias.findings
    );

    // 2. `RuntimeRules.stdlib_prefixes = ["fs"]` matches `fs` & `fs/promises`, NOT `fs-extra`
    let mut rt_pack = make_ts_pack("fs-runtime");
    rt_pack.runtime = RuntimeRules {
        stdlib_prefixes: vec![SmolStr::new("fs")],
        ..RuntimeRules::default()
    };
    let ws_rt = Kndo::builder()
        .source(kndo::MemorySource::from_entries([
            (
                "package.json",
                br#"{
  "name": "rt-boundary",
  "private": true,
  "main": "src/index.ts"
}"#
                .as_slice(),
            ),
            (
                "src/index.ts",
                br#"import 'fs';
import 'fs/promises';
import 'fs-extra';
export const ok = 1;
"#
                .as_slice(),
            ),
        ]))
        .no_cache()
        .with_rule_pack_v2(rt_pack)
        .build()
        .unwrap();
    let rep_rt = ws_rt.check(CheckOptions::only([Check::UndeclaredDependency]));
    let undeclared: Vec<String> = rep_rt.findings.iter().map(|f| f.subject.render()).collect();
    assert_eq!(
        undeclared,
        vec!["rt-boundary -> fs-extra"],
        "stdlib_prefixes=[\"fs\"] must suppress `fs` and `fs/promises` but NOT `fs-extra`: {:?}",
        rep_rt.findings
    );

    // 3. `[overrides].disable_rules` disables `[[files]].role` in `config_extract`
    let mut role_pack = make_ts_pack("docs-override");
    role_pack.files = vec![kndo::FileRule {
        id: Some(SmolStr::new("mark-docs")),
        pattern: SmolStr::new("src/docs/**"),
        role: Some(FileRole::Docs),
        effect: None,
    }];
    role_pack.overrides = OverrideRules {
        disable_rules: vec![SmolStr::new("mark-docs")],
        ..OverrideRules::default()
    };
    let ws_role = Kndo::builder()
        .source(kndo::MemorySource::from_entries([
            (
                "package.json",
                br#"{
  "name": "disable-role",
  "private": true,
  "main": "src/index.ts"
}"#
                .as_slice(),
            ),
            ("src/index.ts", br#"export const main = 1;"#.as_slice()),
            (
                "src/docs/guide.ts",
                br#"export function docSample(): number { return 42; }"#.as_slice(),
            ),
        ]))
        .no_cache()
        .with_rule_pack_v2(role_pack)
        .build()
        .unwrap();
    assert_eq!(
        ws_role
            .graph()
            .file_by_path(&ProjectPath::new("src/docs/guide.ts"))
            .unwrap()
            .ir
            .role,
        FileRole::Production,
        "disable_rules=[\"mark-docs\"] must prevent [[files]].role from setting Docs"
    );
    let rep_role = ws_role.check(CheckOptions::only([Check::Unused]));
    assert!(
        rep_role
            .findings
            .iter()
            .any(|f| f.subject.render() == "src/docs/guide.ts"),
        "disabled mark-docs role must leave src/docs/guide.ts as Unused Production: {:?}",
        rep_role.findings
    );
}

#[test]
fn rule_pack_v2_dag_detect_local_packs_and_config_extract_fixes() {
    use kndo::rule_packs::{DetectContext, LoadedLocalPack, eval_detect, resolve_workspace_packs};
    use kndo::{
        DependencySpec, DetectKeyword, DetectPredicates, DetectSpec, FileSource, GitSource,
        ManifestRole, PackExtend, UnitKind, UnitSpec, WorkspaceDepPolicy,
    };
    use std::process::Command;

    // 1. Atomic `[detect]` evaluation: Always, FromExtends, logical AND predicates, empty -> false, None -> default.
    let units = vec![UnitSpec {
        name: SmolStr::new("web"),
        ecosystem: SmolStr::new("js"),
        kind: UnitKind::Library,
        root_dir: ProjectPath::new(""),
        source_roots: Vec::new(),
        excludes: Vec::new(),
        entries: Vec::new(),
        surface: kndo::ApiSurface::Private,
        subpackage_separator: Some('/'),
        module_path: None,
        dependencies: vec![
            DependencySpec {
                name: SmolStr::new("Next"),
                import_names: Vec::new(),
                version: None,
                scope: kndo::DepScope::Runtime,
                is_workspace_local: false,
            },
            DependencySpec {
                name: SmolStr::new("react"),
                import_names: Vec::new(),
                version: None,
                scope: kndo::DepScope::Runtime,
                is_workspace_local: false,
            },
        ],
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    }];
    let paths = vec![ProjectPath::new("apps/web/next.config.mjs")];
    let imports = vec![SmolStr::new("next/link")];
    let markers = vec![SmolStr::new("use client")];
    let ctx = DetectContext {
        paths: &paths,
        units: &units,
        imports: &imports,
        markers: &markers,
    };

    let parent_match = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("parent-match"),
            detect: Some(DetectSpec::Predicates(DetectPredicates {
                any_dependencies: vec![SmolStr::new("next")],
                all_dependencies: vec![SmolStr::new("next"), SmolStr::new("react")],
                any_files: vec![SmolStr::new("next.config.*")],
                any_imports: vec![SmolStr::new("next/*")],
                any_markers: vec![SmolStr::new("use client")],
                any_ecosystems: vec![SmolStr::new("JS")],
            })),
            ..PackMeta::default()
        },
        ..RulePackV2::default()
    };
    let parent_miss = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("parent-miss"),
            detect: Some(DetectSpec::Predicates(DetectPredicates {
                any_dependencies: vec![SmolStr::new("next")],
                any_files: vec![SmolStr::new("nonexistent.config.*")],
                ..DetectPredicates::default()
            })),
            ..PackMeta::default()
        },
        ..RulePackV2::default()
    };
    let from_ext_hit = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("from-ext-hit"),
            extends: vec![PackExtend::Id(SmolStr::new("parent-match"))],
            detect: Some(DetectSpec::Keyword(DetectKeyword::FromExtends)),
            ..PackMeta::default()
        },
        ..RulePackV2::default()
    };
    let always_pack = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("always-on"),
            detect: Some(DetectSpec::Keyword(DetectKeyword::Always)),
            ..PackMeta::default()
        },
        ..RulePackV2::default()
    };
    let empty_pred_pack = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("empty-pred"),
            detect: Some(DetectSpec::Predicates(DetectPredicates::default())),
            ..PackMeta::default()
        },
        ..RulePackV2::default()
    };
    let resolver_fn = |id: &str| -> Option<(RulePackV2, bool)> {
        match id {
            "parent-match" => Some((parent_match.clone(), false)),
            "parent-miss" => Some((parent_miss.clone(), false)),
            _ => None,
        }
    };
    assert!(eval_detect(&parent_match, false, &ctx, &resolver_fn));
    assert!(!eval_detect(&parent_miss, false, &ctx, &resolver_fn));
    assert!(eval_detect(&from_ext_hit, false, &ctx, &resolver_fn));
    assert!(eval_detect(&always_pack, false, &ctx, &resolver_fn));
    assert!(!eval_detect(&empty_pred_pack, true, &ctx, &resolver_fn));
    assert!(!eval_detect(
        &RulePackV2::default(),
        false,
        &ctx,
        &resolver_fn
    ));
    assert!(eval_detect(
        &RulePackV2::default(),
        true,
        &ctx,
        &resolver_fn
    ));

    // 2. Arbitrary DAG `extends` (A -> B -> C), cycle protection (X <-> Y), diamond dedup,
    //    `only`/`disable`, local relative path ref, and child-overrides-parent precedence.
    let shared_base_bytes = br#"
[pack]
id = "shared-base"

[[metrics]]
id = "shared-fanout"
target = "file"
measure = "fan-out"
max = 100

[[boundaries]]
id = "shared-boundary"
from = ["src/**"]
forbid_imports_to = ["src/forbidden/**"]
"#;
    let pack_c = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("pack-c"),
            extends: vec![PackExtend::Id(SmolStr::new("./shared/base.toml"))],
            ..PackMeta::default()
        },
        metrics: vec![MetricRule {
            id: SmolStr::new("m-depth"),
            description: None,
            severity: Severity::Warning,
            target: MetricTarget::File,
            measure: MetricMeasure::FanOut,
            max: 50,
            scope: Vec::new(),
            roles: Vec::new(),
        }],
        ..RulePackV2::default()
    };
    let pack_b = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("pack-b"),
            extends: vec![PackExtend::Filtered {
                target: SmolStr::new("pack-c"),
                only: vec![SmolStr::new("metrics")],
                disable: vec![SmolStr::new("shared-fanout")],
            }],
            ..PackMeta::default()
        },
        ..RulePackV2::default()
    };
    let pack_a = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("pack-a"),
            extends: vec![
                PackExtend::Id(SmolStr::new("pack-b")),
                PackExtend::Id(SmolStr::new("pack-c")),
            ],
            ..PackMeta::default()
        },
        metrics: vec![MetricRule {
            id: SmolStr::new("m-depth"),
            description: None,
            severity: Severity::Error,
            target: MetricTarget::File,
            measure: MetricMeasure::FanOut,
            max: 12,
            scope: Vec::new(),
            roles: Vec::new(),
        }],
        ..RulePackV2::default()
    };
    let cyc_x = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("cyc-x"),
            extends: vec![PackExtend::Id(SmolStr::new("cyc-y"))],
            ..PackMeta::default()
        },
        ..RulePackV2::default()
    };
    let cyc_y = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("cyc-y"),
            extends: vec![PackExtend::Id(SmolStr::new("cyc-x"))],
            ..PackMeta::default()
        },
        ..RulePackV2::default()
    };
    let locals = vec![
        LoadedLocalPack {
            path: Some(ProjectPath::new(".kndo/packs/pack-a.toml")),
            pack: pack_a,
            default_active: true,
        },
        LoadedLocalPack {
            path: Some(ProjectPath::new(".kndo/packs/pack-b.toml")),
            pack: pack_b,
            default_active: false,
        },
        LoadedLocalPack {
            path: Some(ProjectPath::new(".kndo/packs/pack-c.toml")),
            pack: pack_c,
            default_active: false,
        },
        LoadedLocalPack {
            path: Some(ProjectPath::new(".kndo/packs/cyc-x.toml")),
            pack: cyc_x,
            default_active: true,
        },
        LoadedLocalPack {
            path: Some(ProjectPath::new(".kndo/packs/cyc-y.toml")),
            pack: cyc_y,
            default_active: true,
        },
    ];
    let resolved = resolve_workspace_packs(&locals, false, &[], &ctx, &|p| {
        (p.as_str() == ".kndo/packs/shared/base.toml").then(|| shared_base_bytes.to_vec())
    })
    .unwrap();
    let active_ids: Vec<&str> = resolved
        .active_packs
        .iter()
        .map(|p| p.pack.id.as_str())
        .collect();
    // Parents emitted before children; `pack-c` emitted once after unfiltered diamond; cycle terminates cleanly.
    assert!(active_ids.contains(&"shared-base"), "{active_ids:?}");
    assert!(active_ids.contains(&"pack-b"), "{active_ids:?}");
    assert!(active_ids.contains(&"pack-c"), "{active_ids:?}");
    assert!(active_ids.contains(&"pack-a"), "{active_ids:?}");
    assert!(active_ids.contains(&"cyc-x") && active_ids.contains(&"cyc-y"));
    // Child `pack-a` overrides `m-depth` (max = 12) over `pack-c` (max = 50); only 1 `m-depth` remains!
    let m_depth_rules: Vec<u64> = resolved
        .active_packs
        .iter()
        .flat_map(|p| p.metrics.iter())
        .filter(|m| m.id == "m-depth")
        .map(|m| m.max)
        .collect();
    assert_eq!(m_depth_rules, vec![12]);

    // 3. `.kndo/packs/*.toml` zero-ceremony auto-discovery + `ConfigRule.id` `disable_rules` +
    //    `emit_value` + `LineList` + `disable_packs` + `GitSource::list_local_packs` + `parse_workspace`.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join(".kndo/packs")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();

    // Zero-ceremony local pack: NO [pack] header! Uses `emit_value` + `line-list` + `disable_rules` on ConfigRule.id!
    std::fs::write(
        root.join(".kndo/packs/custom.toml"),
        r#"
[[configs]]
id = "pkg-eslint-const"
files = ["package.json"]
extractor = "json"
paths = ["customEnabledCfg"]
emit = "tool-invocation"
emit_value = "custom-enabled-tool"

[[configs]]
id = "disabled-cfg-rule"
files = ["package.json"]
extractor = "json"
paths = ["customDisabledCfg"]
emit = "tool-invocation"
emit_value = "custom-disabled-tool"

[[configs]]
id = "disabled-source-cfg-rule"
files = ["src/index.ts"]
extractor = "source-imports-and-strings"
paths = ["*forbidden-tool*"]
emit = "tool-invocation"

[[configs]]
id = "extra-deps"
files = ["extra-deps.txt"]
extractor = "line-list"
emit = "dependency"

[overrides]
disable_rules = ["disabled-cfg-rule", "disabled-source-cfg-rule"]
"#,
    )
    .unwrap();
    std::fs::write(
        root.join(".kndo/packs/disabled-one.toml"),
        r#"
[[patterns]]
id = "should-not-run"
forbid_calls = ["helper"]
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("kndo.toml"),
        "auto_packs = false\ndisable_packs = [\"disabled-one\"]\n",
    )
    .unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{
  "name": "local-packs-e2e",
  "private": true,
  "main": "src/index.ts",
  "customEnabledCfg": { "root": true },
  "customDisabledCfg": { "semi": true },
  "devDependencies": {
    "custom-enabled-tool": "^9.0.0",
    "custom-disabled-tool": "^3.0.0"
  }
}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("extra-deps.txt"),
        "# comment\nunused-line-dep==1.2.3 # inline\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/index.ts"),
        "const t = 'forbidden-tool';\nexport function helper() { return t; }\n",
    )
    .unwrap();

    let ws = Kndo::open(root).unwrap();
    // `.kndo/packs/*.toml` must NOT leak into `project_files`.
    assert!(
        !ws.graph()
            .project_files
            .iter()
            .any(|p| p.as_str().starts_with(".kndo/")),
        "project_files must keep .kndo/ ignored: {:?}",
        ws.graph().project_files
    );
    let unit = &ws.graph().units[0];
    // `customEnabledCfg` -> `emit_value = "custom-enabled-tool"` fired, `disabled-cfg-rule` (`custom-disabled-tool`) skipped,
    // `disabled-source-cfg-rule` (`forbidden-tool`) skipped!
    assert!(
        unit.tool_invocations
            .iter()
            .any(|t| t == "custom-enabled-tool"),
        "emit_value must emit `custom-enabled-tool`: {:?}",
        unit.tool_invocations
    );
    assert!(
        !unit
            .tool_invocations
            .iter()
            .any(|t| t == "custom-disabled-tool"),
        "overrides.disable_rules must suppress pre-extract ConfigRule.id: {:?}",
        unit.tool_invocations
    );
    assert!(
        !unit.tool_invocations.iter().any(|t| t == "forbidden-tool"),
        "overrides.disable_rules must suppress post-cache ConfigRule.id: {:?}",
        unit.tool_invocations
    );
    // `LineList` emitted `unused-line-dep` dependency onto unit!
    assert!(
        unit.dependencies
            .iter()
            .any(|d| d.name == "unused-line-dep"),
        "line-list must extract dependency: {:?}",
        unit.dependencies
    );

    let rep = ws.check(CheckOptions::default());
    // `disabled-one` pack was disabled via `disable_packs`, so `should-not-run` did not fire.
    assert!(
        !rep.findings
            .iter()
            .any(|f| f.rule_id.as_deref() == Some("should-not-run"))
    );
    // `custom-enabled-tool` was satisfied by `emit_value`, while `custom-disabled-tool` (disabled rule) and `unused-line-dep` are unused!
    let unused_deps: HashSet<&str> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::UnusedDependency)
        .filter_map(|f| match &f.subject {
            Subject::Dependency { package, .. } => Some(package.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        !unused_deps.contains("custom-enabled-tool"),
        "{unused_deps:?}"
    );
    assert!(
        unused_deps.contains("custom-disabled-tool"),
        "{unused_deps:?}"
    );
    assert!(unused_deps.contains("unused-line-dep"), "{unused_deps:?}");

    // 4. Verify `GitSource::list_local_packs` discovers `.kndo/packs/*.toml` in staged & committed trees.
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_AUTHOR_NAME", "kndo")
            .env("GIT_AUTHOR_EMAIL", "kndo@example.com")
            .env("GIT_COMMITTER_NAME", "kndo")
            .env("GIT_COMMITTER_EMAIL", "kndo@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {:?} failed: {:?}", args, out);
    };
    run_git(&["init", "-q"]);
    run_git(&["add", "-A"]);
    let staged_packs = GitSource::staged(root).list_local_packs().unwrap();
    assert_eq!(
        staged_packs,
        vec![
            ProjectPath::new(".kndo/packs/custom.toml"),
            ProjectPath::new(".kndo/packs/disabled-one.toml"),
        ]
    );
    run_git(&["commit", "-q", "-m", "init"]);
    let tree_packs = GitSource::tree(root, "HEAD").list_local_packs().unwrap();
    assert_eq!(tree_packs, staged_packs);

    // 5. Verify `ManifestReader::parse_workspace` default delegation works cleanly.
    let readers = kndo_languages::default_manifest_readers();
    let npm = readers.iter().find(|r| r.ecosystem() == "js").unwrap();
    let md = npm.parse_workspace(&[ProjectPath::new("package.json")], &|p| {
        std::fs::read(root.join(p.as_str())).ok()
    });
    assert_eq!(md.units.len(), 1);
    assert_eq!(md.units[0].name, "local-packs-e2e");
}

#[test]
fn builtin_packs_stage0_ignore_dirs_configs_and_starters_e2e() {
    // 1. Node runtime (`node:fs`, `process`, `Buffer`), ESLint/Prettier `emit_value`, TypeScript `tsc`.
    let js_ws = Kndo::from_memory([
        (
            "package.json",
            r#"{
              "name": "node-app",
              "private": true,
              "main": "src/index.ts",
              "scripts": { "build": "tsc --noEmit" },
              "eslintConfig": { "env": { "node": true } },
              "prettier": { "singleQuote": true },
              "devDependencies": {
                "typescript": "^5.5.0",
                "eslint": "^9.0.0",
                "prettier": "^3.3.0"
              }
            }"#,
        ),
        (
            "src/index.ts",
            r#"import fs from 'node:fs';
export function readCfg(): Buffer {
    return fs.readFileSync(process.cwd() + '/cfg.json');
}
"#,
        ),
    ])
    .unwrap();
    assert!(js_ws.detected_pack_ids().iter().any(|id| id == "node"));
    assert!(js_ws.detected_pack_ids().iter().any(|id| id == "eslint"));
    assert!(js_ws.detected_pack_ids().iter().any(|id| id == "prettier"));
    assert!(
        js_ws
            .detected_pack_ids()
            .iter()
            .any(|id| id == "typescript")
    );
    let js_rep = js_ws.check(CheckOptions::only([
        Check::UndeclaredDependency,
        Check::UnusedDependency,
        Check::UnresolvedImport,
    ]));
    assert!(
        js_rep.findings.is_empty(),
        "Node + ESLint + Prettier + TypeScript packs must cleanly resolve everything: {:?}",
        js_rep.findings
    );

    // 2. Stage 0 `ignore_dirs` via file-based detection (`tox.ini` -> `.tox`, `Podfile` -> `Pods`)
    //    plus `pytest` `conftest.py` via `pytest.toml`.
    let py_ws = Kndo::from_memory([
        (
            "pyproject.toml",
            r#"[project]
name = "app"
dependencies = []
[project.optional-dependencies]
dev = ["pytest>=8.0"]
"#,
        ),
        ("tox.ini", "[tox]\nenvlist = py312\n"),
        (
            ".tox/py312/lib/dead_tox.py",
            "def should_be_ignored(): pass\n",
        ),
        ("app/__init__.py", "def ok(): return 1\n"),
        ("app/__main__.py", "from . import ok\nprint(ok())\n"),
        ("tests/conftest.py", "import pytest\n"),
        (
            "tests/test_app.py",
            "from app import ok\ndef test_ok(): assert ok() == 1\n",
        ),
    ])
    .unwrap();
    assert!(py_ws.detected_pack_ids().iter().any(|id| id == "tox"));
    assert!(py_ws.detected_pack_ids().iter().any(|id| id == "pytest"));
    let py_rep = py_ws.check(CheckOptions::only([
        Check::Unused,
        Check::UnusedDependency,
        Check::UndeclaredDependency,
    ]));
    assert!(
        py_rep.findings.is_empty(),
        "tox Stage 0 ignore_dirs, __main__.py entry, and pytest conftest must leave 0 findings: {:?}",
        py_rep.findings
    );

    // 3. Spring Boot & Quarkus starter transitive deps live in `data/packs/frameworks/{spring,quarkus}.toml`.
    let jvm_ws = Kndo::from_memory([
        (
            "pom.xml",
            r#"<project>
  <groupId>com.acme</groupId>
  <artifactId>web-demo</artifactId>
  <version>1.0.0</version>
  <dependencies>
    <dependency>
      <groupId>org.springframework.boot</groupId>
      <artifactId>spring-boot-starter-web</artifactId>
      <version>3.3.0</version>
    </dependency>
  </dependencies>
</project>"#,
        ),
        (
            "src/main/java/com/acme/WebApp.java",
            r#"package com.acme;
import org.springframework.web.bind.annotation.RestController;
import org.springframework.web.bind.annotation.GetMapping;
import com.fasterxml.jackson.databind.ObjectMapper;

@RestController
public class WebApp {
    @GetMapping("/hi")
    public String hi() { return new ObjectMapper().toString(); }
}
"#,
        ),
    ])
    .unwrap();
    assert!(jvm_ws.detected_pack_ids().iter().any(|id| id == "spring"));
    let jvm_rep = jvm_ws.check(CheckOptions::only([
        Check::UndeclaredDependency,
        Check::UnusedDependency,
    ]));
    assert!(
        jvm_rep.findings.is_empty(),
        "spring-boot-starter-web [[implied_deps]] must satisfy jackson & spring.web and mark starter used: {:?}",
        jvm_rep.findings
    );
}

#[test]
fn implied_deps_import_verified_unused_case_insensitive_and_starters() {
    // 1. Spring Boot starter-web + Spring Boot 4 starter-webmvc-test: used when implied packages
    //    are imported, and flagged unused when none of their implied packages are imported.
    let spring_used = Kndo::from_memory([
        (
            "pom.xml",
            r#"<project>
  <groupId>com.acme</groupId>
  <artifactId>pet-demo</artifactId>
  <version>1.0.0</version>
  <dependencies>
    <dependency>
      <groupId>org.springframework.boot</groupId>
      <artifactId>spring-boot-starter-web</artifactId>
      <version>4.0.0</version>
    </dependency>
    <dependency>
      <groupId>org.springframework.boot</groupId>
      <artifactId>spring-boot-starter-webmvc-test</artifactId>
      <version>4.0.0</version>
      <scope>test</scope>
    </dependency>
  </dependencies>
</project>"#,
        ),
        (
            "src/main/java/com/acme/WebApp.java",
            r#"package com.acme;
import org.springframework.web.bind.annotation.RestController;
@RestController
public class WebApp {}
"#,
        ),
        (
            "src/test/java/com/acme/WebAppTests.java",
            r#"package com.acme;
import org.junit.jupiter.api.Test;
import org.mockito.Mock;
class WebAppTests { @Test void ok() {} }
"#,
        ),
    ])
    .unwrap();
    let spring_used_rep = spring_used.check(CheckOptions::only([
        Check::UnusedDependency,
        Check::UndeclaredDependency,
    ]));
    assert!(
        spring_used_rep.findings.is_empty(),
        "actively imported Spring starters must produce 0 unused/undeclared findings: {:?}",
        spring_used_rep.findings
    );

    let spring_unused = Kndo::from_memory([
        (
            "pom.xml",
            r#"<project>
  <groupId>com.acme</groupId>
  <artifactId>pet-unused</artifactId>
  <version>1.0.0</version>
  <dependencies>
    <dependency>
      <groupId>org.springframework.boot</groupId>
      <artifactId>spring-boot-starter-web</artifactId>
      <version>4.0.0</version>
    </dependency>
  </dependencies>
</project>"#,
        ),
        (
            "src/main/java/com/acme/Plain.java",
            r#"package com.acme;
public class Plain { public static void main(String[] args) {} }
"#,
        ),
    ])
    .unwrap();
    let spring_unused_rep = spring_unused.check(CheckOptions::only([Check::UnusedDependency]));
    assert_eq!(
        spring_unused_rep.findings.len(),
        1,
        "unimported spring-boot-starter-web must still be flagged unused-dependency: {:?}",
        spring_unused_rep.findings
    );
    assert!(
        matches!(
            &spring_unused_rep.findings[0].subject,
            Subject::Dependency { package, .. } if package == "org.springframework.boot:spring-boot-starter-web"
        ),
        "{:?}",
        spring_unused_rep.findings
    );

    // 2. Python case-insensitive `when_dep` (`pyyaml` vs `PyYAML`) + `Pillow` (`PIL`):
    //    used when `yaml`/`PIL` imported, flagged unused when not imported.
    let py_used = Kndo::from_memory([
        (
            "pyproject.toml",
            r#"[project]
name = "py-alias-used"
dependencies = ["pyyaml>=6.0", "Pillow>=10.0"]
"#,
        ),
        (
            "app/main.py",
            "import yaml\nfrom PIL import Image\n_ = (yaml, Image)\n",
        ),
    ])
    .unwrap();
    let py_used_rep = py_used.check(CheckOptions::only([
        Check::UnusedDependency,
        Check::UndeclaredDependency,
    ]));
    assert!(
        py_used_rep.findings.is_empty(),
        "case-insensitive pyyaml + Pillow with imports must produce 0 findings: {:?}",
        py_used_rep.findings
    );

    let py_unused = Kndo::from_memory([
        (
            "pyproject.toml",
            r#"[project]
name = "py-alias-unused"
dependencies = ["PyYAML>=6.0", "Pillow>=10.0"]
"#,
        ),
        ("app/main.py", "def run() -> int:\n    return 1\n"),
    ])
    .unwrap();
    let py_unused_rep = py_unused.check(CheckOptions::only([Check::UnusedDependency]));
    let unused_pkgs: HashSet<&str> = py_unused_rep
        .findings
        .iter()
        .filter_map(|f| match &f.subject {
            Subject::Dependency { package, .. } => Some(package.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        unused_pkgs,
        HashSet::from(["PyYAML", "Pillow"]),
        "unimported PyYAML/Pillow must be flagged unused-dependency: {:?}",
        py_unused_rep.findings
    );
}

#[test]
fn filtered_diamond_dag_preserves_child_override_in_both_edge_orders() {
    use kndo::PackExtend;
    use kndo::rule_packs::{DetectContext, LoadedLocalPack, resolve_workspace_packs};

    let make_metric_pack =
        |id: &str, extends: Vec<PackExtend>, metric: Option<(u64, Severity)>| RulePackV2 {
            pack: PackMeta {
                id: SmolStr::new(id),
                extends,
                ..PackMeta::default()
            },
            metrics: metric
                .into_iter()
                .map(|(max, severity)| MetricRule {
                    id: SmolStr::new("metric-from-d"),
                    description: None,
                    severity,
                    target: MetricTarget::File,
                    measure: MetricMeasure::FanOut,
                    max,
                    scope: Vec::new(),
                    roles: Vec::new(),
                })
                .collect(),
            ..RulePackV2::default()
        };

    let d = make_metric_pack("d", vec![], Some((100, Severity::Warning)));
    let c = make_metric_pack(
        "c",
        vec![PackExtend::Id(SmolStr::new("d"))],
        Some((0, Severity::Error)),
    );
    let b = make_metric_pack("b", vec![PackExtend::Id(SmolStr::new("d"))], None);

    // Probe 1.2c order: `C` (unfiltered -> D) BEFORE `{ target = "B", only = ["metrics"] }`
    let a_c_first = make_metric_pack(
        "a",
        vec![
            PackExtend::Id(SmolStr::new("c")),
            PackExtend::Filtered {
                target: SmolStr::new("b"),
                only: vec![SmolStr::new("metrics")],
                disable: Vec::new(),
            },
        ],
        None,
    );
    // Reverse order: `{ target = "B", only = ["metrics"] }` BEFORE `C`
    let a_b_first = make_metric_pack(
        "a",
        vec![
            PackExtend::Filtered {
                target: SmolStr::new("b"),
                only: vec![SmolStr::new("metrics")],
                disable: Vec::new(),
            },
            PackExtend::Id(SmolStr::new("c")),
        ],
        None,
    );

    let ctx = DetectContext::default();
    for a in [a_c_first, a_b_first] {
        let locals = vec![
            LoadedLocalPack {
                path: None,
                pack: a,
                default_active: true,
            },
            LoadedLocalPack {
                path: None,
                pack: b.clone(),
                default_active: false,
            },
            LoadedLocalPack {
                path: None,
                pack: c.clone(),
                default_active: false,
            },
            LoadedLocalPack {
                path: None,
                pack: d.clone(),
                default_active: false,
            },
        ];
        let res = resolve_workspace_packs(&locals, false, &[], &ctx, &|_| None).unwrap();
        let kept: Vec<(u64, Severity)> = res
            .active_packs
            .iter()
            .flat_map(|p| p.metrics.iter())
            .filter(|m| m.id == "metric-from-d")
            .map(|m| (m.max, m.severity))
            .collect();
        assert_eq!(
            kept,
            vec![(0, Severity::Error)],
            "filtered diamond must never clobber C's child override: {:?}",
            res.active_packs
                .iter()
                .map(|p| p.pack.id.as_str())
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn detect_from_extends_resolves_local_relative_paths_and_pack_flag_preserves_dir() {
    // 1. `kndo.toml` with `detect = "from-extends"` + `extends = ["./shared/base.toml"]` -> `./child.toml`.
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("shared")).unwrap();
    std::fs::create_dir_all(root.join("src/ui")).unwrap();
    std::fs::create_dir_all(root.join("src/db")).unwrap();

    std::fs::write(
        root.join("package.json"),
        r#"{"name": "from-ext-paths", "private": true, "main": "src/ui/a.ts"}"#,
    )
    .unwrap();
    std::fs::write(root.join("src/db/repo.ts"), "export const q = 1;\n").unwrap();
    std::fs::write(
        root.join("src/ui/a.ts"),
        "import { q } from '../db/repo';\nexport const x = q;\n",
    )
    .unwrap();
    std::fs::write(
        root.join("shared/child.toml"),
        r#"
[pack]
id = "shared-child"

[[boundaries]]
id = "no-ui-db"
severity = "error"
from = ["src/ui/**"]
forbid_imports_to = ["src/db/**"]
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("shared/base.toml"),
        r#"
[pack]
id = "shared-base"
detect = "from-extends"
extends = ["./child.toml"]
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("kndo.toml"),
        r#"
auto_packs = false

[pack]
detect = "from-extends"
extends = ["./shared/base.toml"]
"#,
    )
    .unwrap();

    let ws = Kndo::open(root).unwrap();
    let rep = ws.check(CheckOptions::only([Check::Boundary]));
    assert!(
        rep.findings
            .iter()
            .any(|f| f.rule_id.as_deref() == Some("no-ui-db")),
        "kndo.toml from-extends -> ./shared/base.toml -> ./child.toml must activate boundary: {:?}",
        rep.findings
    );

    // 2. Explicit `load_rule_pack` (simulating `--pack <file>`) both in-workspace and out-of-workspace.
    let ext_dir = tempfile::tempdir().unwrap();
    let ext_shared = ext_dir.path().join("shared");
    std::fs::create_dir_all(&ext_shared).unwrap();
    std::fs::write(
        ext_shared.join("child.toml"),
        r#"
[pack]
id = "ext-child"

[[boundaries]]
id = "ext-no-ui-db"
severity = "error"
from = ["src/ui/**"]
forbid_imports_to = ["src/db/**"]
"#,
    )
    .unwrap();
    std::fs::write(
        ext_shared.join("base.toml"),
        r#"
[pack]
id = "ext-base"
extends = ["./child.toml"]
"#,
    )
    .unwrap();

    let ws_dir = tempfile::tempdir().unwrap();
    let ws_root = ws_dir.path();
    std::fs::create_dir_all(ws_root.join("shared")).unwrap();
    std::fs::create_dir_all(ws_root.join("src/ui")).unwrap();
    std::fs::create_dir_all(ws_root.join("src/db")).unwrap();
    std::fs::write(
        ws_root.join("package.json"),
        r#"{"name": "pack-flag-test", "private": true, "main": "src/ui/a.ts"}"#,
    )
    .unwrap();
    std::fs::write(ws_root.join("src/db/repo.ts"), "export const q = 1;\n").unwrap();
    std::fs::write(
        ws_root.join("src/ui/a.ts"),
        "import { q } from '../db/repo';\nexport const x = q;\n",
    )
    .unwrap();
    std::fs::write(
        ws_root.join("shared/child.toml"),
        std::fs::read_to_string(root.join("shared/child.toml")).unwrap(),
    )
    .unwrap();
    std::fs::write(
        ws_root.join("shared/base.toml"),
        std::fs::read_to_string(root.join("shared/base.toml")).unwrap(),
    )
    .unwrap();

    // 2a. In-workspace explicit `--pack` path:
    let in_pack = kndo::load_rule_pack(ws_root.join("shared/base.toml")).unwrap();
    let in_ws = Kndo::builder()
        .source(DiskSource::new(ws_root).unwrap())
        .no_cache()
        .with_rule_pack_v2(in_pack)
        .build()
        .unwrap();
    let in_rep = in_ws.check(CheckOptions::only([Check::Boundary]));
    assert!(
        in_rep
            .findings
            .iter()
            .any(|f| f.rule_id.as_deref() == Some("no-ui-db")),
        "in-workspace load_rule_pack must resolve ./child.toml relative to shared/: {:?}",
        in_rep.findings
    );

    // 2b. Out-of-workspace explicit `--pack` path:
    let out_pack = kndo::load_rule_pack(ext_shared.join("base.toml")).unwrap();
    let out_ws = Kndo::builder()
        .source(DiskSource::new(ws_root).unwrap())
        .no_cache()
        .with_rule_pack_v2(out_pack)
        .build()
        .unwrap();
    let out_rep = out_ws.check(CheckOptions::only([Check::Boundary]));
    assert!(
        out_rep
            .findings
            .iter()
            .any(|f| f.rule_id.as_deref() == Some("ext-no-ui-db")),
        "out-of-workspace load_rule_pack must resolve ./child.toml relative to external shared/: {:?}",
        out_rep.findings
    );
}

#[test]
fn stage2_overrides_disable_rules_suppresses_stage1_config_rule() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join(".kndo/packs")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();

    // Stage 1 pack (detected by `any_files = ["package.json"]`) emits `lodash` as tool-invocation.
    std::fs::write(
        root.join(".kndo/packs/stage1.toml"),
        r#"
[pack]
id = "stage1-pack"

[pack.detect]
any_files = ["package.json"]

[[configs]]
id = "pre-cfg"
files = ["package.json"]
extractor = "json"
paths = ["customToolFlag"]
emit = "tool-invocation"
emit_value = "lodash"
"#,
    )
    .unwrap();

    // Stage 2 pack (detected ONLY post-extract by `any_imports = ["trigger-mod"]`) disables `pre-cfg`.
    std::fs::write(
        root.join(".kndo/packs/stage2.toml"),
        r#"
[pack]
id = "stage2-pack"

[pack.detect]
any_imports = ["trigger-mod"]

[overrides]
disable_rules = ["pre-cfg"]
"#,
    )
    .unwrap();

    std::fs::write(root.join("kndo.toml"), "auto_packs = false\n").unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{
  "name": "stage2-disable",
  "private": true,
  "main": "src/index.ts",
  "customToolFlag": true,
  "dependencies": {
    "lodash": "^4.17.21",
    "trigger-mod": "^1.0.0"
  }
}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("src/index.ts"),
        "import x from 'trigger-mod';\nexport const out = x;\n",
    )
    .unwrap();

    let ws = Kndo::open(root).unwrap();
    assert!(
        !ws.graph().units[0]
            .tool_invocations
            .iter()
            .any(|t| t == "lodash"),
        "Stage 2 overrides.disable_rules must undo Stage 1 `pre-cfg` emission: {:?}",
        ws.graph().units[0].tool_invocations
    );
    let rep = ws.check(CheckOptions::only([Check::UnusedDependency]));
    assert!(
        rep.findings.iter().any(|f| matches!(
            &f.subject,
            Subject::Dependency { package, .. } if package == "lodash"
        )),
        "lodash must be flagged unused-dependency once Stage 2 disables `pre-cfg`: {:?}",
        rep.findings
    );
}

#[test]
fn pip_requirements_normalizes_separators_and_monorepo_subpackage_configs_fire() {
    // 1. `pip-requirements` `ConfigEmitKind::Dependency` with `normalize_import_separators = true`
    let py_ws = Kndo::from_memory([
        (
            "pyproject.toml",
            r#"[project]
name = "req-sep"
dependencies = []
"#,
        ),
        ("requirements.txt", "my-lib>=1.2.0\n"),
        ("app/__init__.py", "import my_lib\n_ = my_lib\n"),
    ])
    .unwrap();
    let py_rep = py_ws.check(CheckOptions::only([
        Check::UnusedDependency,
        Check::UndeclaredDependency,
    ]));
    assert!(
        py_rep.findings.is_empty(),
        "my-lib>=1.2.0 in requirements.txt must match `import my_lib`: {:?}",
        py_rep.findings
    );

    // 2. Monorepo subpackage `apps/web/package.json` `eslintConfig` emits `eslint` tool invocation.
    let mono_ws = Kndo::from_memory([
        (
            "package.json",
            r#"{ "name": "mono-root", "private": true }"#,
        ),
        (
            "apps/web/package.json",
            r#"{
  "name": "@mono/web",
  "private": true,
  "main": "src/index.ts",
  "eslintConfig": { "env": { "browser": true } },
  "devDependencies": { "eslint": "^9.0.0" }
}"#,
        ),
        ("apps/web/src/index.ts", "export const web = 1;\n"),
    ])
    .unwrap();
    let web_unit = mono_ws
        .graph()
        .units
        .iter()
        .find(|u| u.name == "@mono/web")
        .expect("apps/web unit");
    assert!(
        web_unit.tool_invocations.iter().any(|t| t == "eslint"),
        "apps/web/package.json eslintConfig must emit eslint tool invocation: {:?}",
        web_unit.tool_invocations
    );
    let mono_rep = mono_ws.check(CheckOptions::only([Check::UnusedDependency]));
    assert!(
        mono_rep.findings.is_empty(),
        "monorepo apps/web eslint devDependency must be satisfied by apps/web/package.json#eslintConfig: {:?}",
        mono_rep.findings
    );
}

#[test]
fn python_and_ts_cross_file_deprecated_marker_e2e() {
    // 1. Python PEP 702 `@warnings.deprecated`, `@typing_extensions.deprecated`, and `@deprecated`
    let py_ws = Kndo::from_memory([
        (
            "pyproject.toml",
            "[project]\nname = \"py-depr\"\ndependencies = []\n",
        ),
        (
            "app/legacy.py",
            r#"import warnings
import typing_extensions

@warnings.deprecated("use new_a")
def old_a():
    return 1

@typing_extensions.deprecated("use new_b")
def old_b():
    return 2

@deprecated("use new_c")
def old_c():
    return 3
"#,
        ),
        (
            "app/main.py",
            r#"from app.legacy import old_a, old_b, old_c

def run():
    old_a()
    old_b()
    # kndo-ignore: no-py-deprecated
    old_c()
"#,
        ),
    ])
    .unwrap();

    let mut py_pack = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("py-depr"),
            ecosystem: Some(SmolStr::new("python")),
            ..PackMeta::default()
        },
        ..RulePackV2::default()
    };
    py_pack.patterns.push(PatternRule {
        id: SmolStr::new("no-py-deprecated"),
        description: None,
        severity: Severity::Warning,
        scope: Vec::new(),
        roles: Vec::new(),
        forbid_calls: vec![CallMatcher::Marked {
            marker: SmolStr::new("deprecated"),
        }],
        match_symbol: None,
        require: None,
        forbid_extensions: Vec::new(),
        max_name_len: None,
    });
    let py_rep = py_ws.check(CheckOptions::only([Check::Pattern]).with_rule_pack_v2(py_pack));
    assert_eq!(
        py_rep.suppressed, 1,
        "expected kndo-ignore on old_c() to suppress 1 finding"
    );
    let py_hits: Vec<_> = py_rep
        .findings
        .iter()
        .filter(|f| f.rule_id.as_deref() == Some("no-py-deprecated"))
        .collect();
    assert_eq!(
        py_hits.len(),
        2,
        "expected exact marker=\"deprecated\" to match @warnings.deprecated and @typing_extensions.deprecated cross-file: {:?}",
        py_rep.findings
    );

    // 2. TypeScript JSDoc `/** @deprecated */` cross-file `{ marker = "deprecated" }`
    let ts_ws = Kndo::from_memory([
        (
            "package.json",
            r#"{"name":"ts-depr","private":true,"main":"src/index.ts"}"#,
        ),
        (
            "src/legacy.ts",
            "/** @deprecated use v2 */\nexport function legacyHelper() { return 1; }\n",
        ),
        (
            "src/index.ts",
            "import { legacyHelper } from './legacy';\nexport function main() { return legacyHelper(); }\n",
        ),
    ])
    .unwrap();
    let mut ts_pack = make_ts_pack("ts-depr");
    ts_pack.patterns.push(PatternRule {
        id: SmolStr::new("no-ts-deprecated"),
        description: None,
        severity: Severity::Warning,
        scope: Vec::new(),
        roles: Vec::new(),
        forbid_calls: vec![CallMatcher::Marked {
            marker: SmolStr::new("deprecated"),
        }],
        match_symbol: None,
        require: None,
        forbid_extensions: Vec::new(),
        max_name_len: None,
    });
    let ts_rep = ts_ws.check(CheckOptions::only([Check::Pattern]).with_rule_pack_v2(ts_pack));
    assert_eq!(
        ts_rep
            .findings
            .iter()
            .filter(|f| f.rule_id.as_deref() == Some("no-ts-deprecated"))
            .count(),
        1,
        "expected cross-file TS JSDoc @deprecated call finding: {:?}",
        ts_rep.findings
    );
}

#[test]
fn block_b_only_disable_boundaries_metrics_patterns_and_kndo_ignore_e2e() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join(".kndo/packs")).unwrap();
    std::fs::create_dir_all(root.join("pkg-a/src/ui")).unwrap();
    std::fs::create_dir_all(root.join("pkg-a/src/db")).unwrap();
    std::fs::create_dir_all(root.join("pkg-b/src/internal")).unwrap();

    std::fs::write(
        root.join("package.json"),
        r#"{ "name": "mono-v2", "private": true, "workspaces": ["pkg-a", "pkg-b"] }"#,
    )
    .unwrap();
    std::fs::write(
        root.join("pkg-a/package.json"),
        r#"{ "name": "@ws/pkg-a", "private": true, "main": "src/index.ts", "dependencies": { "@ws/pkg-b": "workspace:*", "left-pad": "^1.0.0" } }"#,
    )
    .unwrap();
    std::fs::write(
        root.join("pkg-b/package.json"),
        r#"{ "name": "@ws/pkg-b", "version": "1.0.0", "main": "src/index.ts" }"#,
    )
    .unwrap();

    std::fs::write(
        root.join("pkg-b/src/index.ts"),
        "export function publicApi() { return 1; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("pkg-b/src/internal/secret.ts"),
        "export function internalSecret() { return 2; }\n",
    )
    .unwrap();

    std::fs::write(
        root.join("pkg-a/src/db/repo.ts"),
        "export function queryDb() { return 1; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("pkg-a/src/ui/widget.ts"),
        "export function widgetHelper() { return 1; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("pkg-a/src/ui/page.ts"),
        r#"// kndo-ignore: metric
import * as fs from 'node:fs';
import { widgetHelper } from './widget';
// kndo-ignore: boundary
import { queryDb } from '../db/repo';
import { publicApi } from '../../../pkg-b/src/index';
import { internalSecret } from '../../../pkg-b/src/internal/secret';

/** @deprecated */
export function badHandler(a: number, b: number): string {
    widgetHelper();
    queryDb();
    publicApi();
    internalSecret();
    return String(a + b + (fs ? 1 : 0));
}

/** @deprecated */
export function goodHandler(): number {
    return 42;
}

// kndo-ignore: pattern
export function ignoredBad(x: number): string {
    return String(x);
}
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("pkg-a/src/index.ts"),
        "import { badHandler, goodHandler, ignoredBad } from './ui/page';\nexport function run() { return badHandler(1, 2) + goodHandler() + ignoredBad(3); }\n",
    )
    .unwrap();

    // Base pack defines rules A, B, and disabled-by-child C.
    std::fs::write(
        root.join(".kndo/packs/base.toml"),
        r#"
[pack]
id = "base-rules"
ecosystem = "js"

[[patterns]]
id = "base-keep"
severity = "warning"
match_symbol = { marker = "deprecated", kind = "function" }

[[patterns]]
id = "base-drop-via-disable"
severity = "warning"
forbid_calls = ["widgetHelper"]
"#,
    )
    .unwrap();

    // Child pack uses top-level `[pack].disable` and `[pack].only` + full Block B coverage.
    std::fs::write(
        root.join(".kndo/packs/child.toml"),
        r#"
[pack]
id = "child-rules"
ecosystem = "js"
extends = ["base-rules"]
disable = ["base-drop-via-disable"]
only = ["boundaries", "metrics", "req-number-ret", "pure-marker-flag", "base-keep"]

[[boundaries]]
id = "ui-layer-and-entries"
severity = "error"
from = ["pkg-a/src/ui/**"]
allow_only_imports_to = ["pkg-b/**"]
forbid_packages = ["node:fs"]
public_entries_only = true

[[metrics]]
id = "max-file-fan-out"
severity = "warning"
target = "file"
measure = "fan-out"
max = 1
scope = ["pkg-a/src/ui/page.ts"]

[[metrics]]
id = "max-unit-deps"
severity = "warning"
target = "unit"
measure = "unit-deps"
max = 1

[[metrics]]
id = "max-unit-fan-out"
severity = "info"
target = "unit"
measure = "fan-out"
max = 1

[[metrics]]
id = "max-unit-fan-in"
severity = "info"
target = "unit"
measure = "fan-in"
max = 0

[[metrics]]
id = "max-unit-blast"
severity = "info"
target = "unit"
measure = "blast-radius"
max = 0

[[metrics]]
id = "max-repo-count"
severity = "info"
target = "repo"
measure = "count"
max = 2

[[patterns]]
id = "req-number-ret"
severity = "warning"
scope = ["pkg-a/src/ui/page.ts"]
match_symbol = { marker = "deprecated", kind = "function" }
require = { marker = "deprecated", return_type = "number" }

[[patterns]]
id = "pure-marker-flag"
severity = "info"
scope = ["pkg-a/src/ui/page.ts"]
match_symbol = { name = "ignoredBad" }

[[patterns]]
id = "filtered-out-by-pack-only"
severity = "error"
forbid_calls = ["publicApi"]
"#,
    )
    .unwrap();

    std::fs::write(root.join("kndo.toml"), "auto_packs = false\n").unwrap();

    let ws = Kndo::open(root).unwrap();
    let rep = ws.check(CheckOptions::only([
        Check::Boundary,
        Check::Metric,
        Check::Pattern,
    ]));

    // 1. `kndo-ignore` by Block B category:
    //    - `page.ts` line 1 `// kndo-ignore: metric` suppresses `max-file-fan-out`
    //    - `// kndo-ignore: boundary` suppresses `../db/repo` boundary violation
    //    - `// kndo-ignore: pattern` suppresses `ignoredBad` (`pure-marker-flag` + `req-number-ret` on `ignoredBad` if matched)
    assert_eq!(
        rep.suppressed, 3,
        "expected 3 findings suppressed by `kndo-ignore: metric/boundary/pattern`, got suppressed={}, findings={:?}",
        rep.suppressed, rep.findings
    );

    // 2. `[pack].disable` suppressed `base-drop-via-disable` and `[pack].only` dropped `filtered-out-by-pack-only`
    assert!(
        !rep.findings
            .iter()
            .any(|f| f.rule_id.as_deref() == Some("base-drop-via-disable")),
        "[pack].disable must drop inherited `base-drop-via-disable`: {:?}",
        rep.findings
    );
    assert!(
        !rep.findings
            .iter()
            .any(|f| f.rule_id.as_deref() == Some("filtered-out-by-pack-only")),
        "[pack].only must drop `filtered-out-by-pack-only`: {:?}",
        rep.findings
    );

    // 3. `[[boundaries]]`:
    //    - intra-layer `./widget` MUST be allowed (same `from` layer)
    //    - `../../pkg-b/src/index` MUST be allowed (matches `allow_only_imports_to` AND is unit entry)
    //    - `../../pkg-b/src/internal/secret` MUST fire `public_entries_only`
    //    - `node:fs` (Stdlib) MUST fire `forbid_packages`
    let boundary_specs: Vec<&str> = rep
        .findings
        .iter()
        .filter(|f| f.rule_id.as_deref() == Some("ui-layer-and-entries"))
        .filter_map(|f| match &f.subject {
            Subject::Import { specifier, .. } => Some(specifier.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        !boundary_specs.contains(&"./widget"),
        "intra-layer import ./widget must be allowed: {boundary_specs:?}"
    );
    assert!(
        !boundary_specs.contains(&"../../../pkg-b/src/index"),
        "entry import pkg-b/src/index must be allowed: {boundary_specs:?}"
    );
    assert!(
        !boundary_specs.contains(&"../db/repo"),
        "kndo-ignore: boundary must suppress ../db/repo: {boundary_specs:?}"
    );
    assert!(
        boundary_specs.contains(&"../../../pkg-b/src/internal/secret"),
        "public_entries_only must flag internal/secret: {boundary_specs:?}"
    );
    assert!(
        boundary_specs.contains(&"node:fs"),
        "forbid_packages must flag Stdlib node:fs: {boundary_specs:?}"
    );

    // 4. `[[metrics]]` Unit (`UnitDeps`, `FanOut`, `FanIn`, `BlastRadius`) + Repo (`Count`)
    for rid in [
        "max-unit-deps",
        "max-unit-fan-out",
        "max-unit-fan-in",
        "max-unit-blast",
        "max-repo-count",
    ] {
        assert!(
            rep.findings
                .iter()
                .any(|f| f.rule_id.as_deref() == Some(rid)),
            "expected metric `{rid}` to fire: {:?}",
            rep.findings
        );
    }

    // 5. `[[patterns]]`: `req-number-ret` flags `badHandler` (returns string) but NOT `goodHandler` (returns number)
    assert!(
        rep.findings.iter().any(|f| {
            f.rule_id.as_deref() == Some("req-number-ret")
                && matches!(&f.subject, Subject::Symbol { name, .. } if name == "badHandler")
        }),
        "expected req-number-ret on badHandler: {:?}",
        rep.findings
    );
    assert!(
        !rep.findings.iter().any(|f| {
            f.rule_id.as_deref() == Some("req-number-ret")
                && matches!(&f.subject, Subject::Symbol { name, .. } if name == "goodHandler")
        }),
        "goodHandler returns number + has deprecated marker so must pass req-number-ret: {:?}",
        rep.findings
    );
    // `base-keep` (pure `match_symbol` inherited from `base-rules`) fires on `badHandler` & `goodHandler`
    assert!(
        rep.findings.iter().any(|f| {
            f.rule_id.as_deref() == Some("base-keep")
                && matches!(&f.subject, Subject::Symbol { name, .. } if name == "goodHandler")
        }),
        "expected inherited pure match_symbol `base-keep` to fire: {:?}",
        rep.findings
    );
}

#[test]
fn pack_only_filters_inherited_without_starving_diamond_sibling() {
    use kndo::rule_packs::LoadedLocalPack;
    use kndo_model::PackExtend;

    let base_c = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("base-c"),
            ..PackMeta::default()
        },
        patterns: vec![
            PatternRule {
                id: SmolStr::new("c-rule-keep"),
                description: None,
                severity: Severity::Warning,
                scope: Vec::new(),
                roles: Vec::new(),
                forbid_calls: Vec::new(),
                match_symbol: None,
                require: None,
                forbid_extensions: Vec::new(),
                max_name_len: Some(20),
            },
            PatternRule {
                id: SmolStr::new("c-rule-drop"),
                description: None,
                severity: Severity::Warning,
                scope: Vec::new(),
                roles: Vec::new(),
                forbid_calls: Vec::new(),
                match_symbol: None,
                require: None,
                forbid_extensions: Vec::new(),
                max_name_len: Some(30),
            },
        ],
        ..RulePackV2::default()
    };
    let mid_b = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("mid-b"),
            extends: vec![PackExtend::Id(SmolStr::new("base-c"))],
            only: vec![SmolStr::new("c-rule-keep"), SmolStr::new("mid-rule")],
            ..PackMeta::default()
        },
        patterns: vec![PatternRule {
            id: SmolStr::new("mid-rule"),
            description: None,
            severity: Severity::Warning,
            scope: Vec::new(),
            roles: Vec::new(),
            forbid_calls: Vec::new(),
            match_symbol: None,
            require: None,
            forbid_extensions: Vec::new(),
            max_name_len: Some(40),
        }],
        ..RulePackV2::default()
    };
    let leaf_filtered = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("leaf-filtered"),
            extends: vec![PackExtend::Id(SmolStr::new("mid-b"))],
            ..PackMeta::default()
        },
        ..RulePackV2::default()
    };
    let diamond_unfiltered = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("diamond-unfiltered"),
            extends: vec![
                PackExtend::Id(SmolStr::new("mid-b")),
                PackExtend::Id(SmolStr::new("base-c")),
            ],
            ..PackMeta::default()
        },
        ..RulePackV2::default()
    };
    let only_locals = vec![
        LoadedLocalPack {
            path: Some(ProjectPath::new(".kndo/packs/base-c.toml")),
            pack: base_c,
            default_active: false,
        },
        LoadedLocalPack {
            path: Some(ProjectPath::new(".kndo/packs/mid-b.toml")),
            pack: mid_b,
            default_active: false,
        },
        LoadedLocalPack {
            path: Some(ProjectPath::new(".kndo/packs/leaf-filtered.toml")),
            pack: leaf_filtered,
            default_active: false,
        },
        LoadedLocalPack {
            path: Some(ProjectPath::new(".kndo/packs/diamond-unfiltered.toml")),
            pack: diamond_unfiltered,
            default_active: false,
        },
    ];
    let leaf_inspected = kndo::rule_packs::inspect_pack("leaf-filtered", &only_locals, &|_| None)
        .expect("inspect leaf-filtered");
    let leaf_rule_ids: Vec<&str> = leaf_inspected
        .resolved_packs
        .iter()
        .flat_map(|p| p.patterns.iter())
        .map(|r| r.id.as_str())
        .collect();
    assert!(
        leaf_rule_ids.contains(&"c-rule-keep") && leaf_rule_ids.contains(&"mid-rule"),
        "leaf-filtered must keep c-rule-keep and mid-rule: {leaf_rule_ids:?}"
    );
    assert!(
        !leaf_rule_ids.contains(&"c-rule-drop"),
        "[pack].only on mid-b must filter out ancestor c-rule-drop: {leaf_rule_ids:?}"
    );

    let diamond_inspected =
        kndo::rule_packs::inspect_pack("diamond-unfiltered", &only_locals, &|_| None)
            .expect("inspect diamond-unfiltered");
    let diamond_rule_ids: Vec<&str> = diamond_inspected
        .resolved_packs
        .iter()
        .flat_map(|p| p.patterns.iter())
        .map(|r| r.id.as_str())
        .collect();
    assert!(
        diamond_rule_ids.contains(&"c-rule-keep")
            && diamond_rule_ids.contains(&"c-rule-drop")
            && diamond_rule_ids.contains(&"mid-rule"),
        "unfiltered diamond sibling base-c must NOT be starved by mid-b's [pack].only: {diamond_rule_ids:?}"
    );
}
