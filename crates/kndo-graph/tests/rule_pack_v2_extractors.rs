//! Integration tests for `kndo-graph` M1 features:
//! - All 5 `[[configs]]` extractors (`JsonPath` w/ JSONC, `YamlPath`, `TomlPath`, `CssAtRule`, `SourceImportsAndStrings`)
//! - `ConfigEmitKind`: `ToolInvocation`, `LaunchedFile`, `PathAlias`, `Dependency`, `Entry`, `FileRole`
//! - `[[files]]` role override hook applied post-cache (preserving warm cache byte-identity)
//! - `[workspace]` hooks (`config_files`, `member_paths`, `dep_policy`, `subpackage_kinds`, `entry_globs`, `ignore_dirs`)
//! - `CodeGraph::project_files` inventory retaining non-source files

use kndo_graph::{CacheConfig, DiskIrCache, GraphBuilder, MemorySource};
use kndo_languages::{default_languages, default_manifest_readers};
use kndo_model::{
    ConfigEmitKind, ConfigExtractorKind, ConfigRule, FileRole, LivenessRule, PackMeta, ProjectPath,
    RuleEffect, RulePackV2, RuleTrigger, SubpackageKindRule, UnitKind, WorkspaceDepPolicy,
    WorkspaceRules,
};
use smol_str::SmolStr;

fn make_pack(ecosystem: Option<&str>) -> RulePackV2 {
    RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("test-pack"),
            ecosystem: ecosystem.map(SmolStr::new),
            ..PackMeta::default()
        },
        ..RulePackV2::default()
    }
}

#[test]
fn project_files_retains_non_source_files_and_respects_pack_ignore_dirs() {
    let source = MemorySource::from_entries([
        ("src/app.ts", b"export const x = 1;\n".as_slice()),
        ("README.md", b"# Docs\n".as_slice()),
        ("assets/logo.svg", b"<svg/>\n".as_slice()),
        (
            "generated_cache/stale.ts",
            b"export const y = 2;\n".as_slice(),
        ),
    ]);
    let mut pack = make_pack(Some("js"));
    pack.workspace.ignore_dirs = vec![SmolStr::new("generated_cache")];

    let graph = GraphBuilder::new(&source, default_languages(), default_manifest_readers())
        .with_cache(CacheConfig::Disabled)
        .with_rule_packs_v2(vec![pack])
        .build()
        .unwrap();

    assert!(
        graph
            .project_files
            .contains(&ProjectPath::new("src/app.ts"))
    );
    assert!(graph.project_files.contains(&ProjectPath::new("README.md")));
    assert!(
        graph
            .project_files
            .contains(&ProjectPath::new("assets/logo.svg"))
    );
    assert!(
        !graph
            .project_files
            .contains(&ProjectPath::new("generated_cache/stale.ts")),
        "pack workspace.ignore_dirs must prune ignored directories"
    );
    assert!(graph.file_by_path(&ProjectPath::new("README.md")).is_none());
}

#[test]
fn configs_jsonc_yaml_toml_css_and_source_extractors_emit_all_kinds() {
    let source = MemorySource::from_entries([
        (
            "package.json",
            br#"{"name":"app","private":true,"dependencies":{"react":"^18.0.0"}}"#.as_slice(),
        ),
        (
            "tsconfig.app.json",
            br#"{
                // line comment
                "compilerOptions": {
                    /* block comment */
                    "paths": {
                        "@ui/*": ["src/ui/*"],
                    }
                },
                "include": ["src/boot.ts"],
            }"#
            .as_slice(),
        ),
        (
            ".github/workflows/ci.yml",
            br#"
name: CI
jobs:
  lint:
    steps:
      - name: Run linter
        uses: actions/checkout@v4
        with:
          tool: eslint
      - run: prettier
plugins: [vitest, "playwright"]
"#
            .as_slice(),
        ),
        (
            "pyproject.tool.toml",
            br#"
[tool.kndo]
entry = "src/cli_entry.ts"
deps = ["zod"]
tools = ["ruff"]
"#
            .as_slice(),
        ),
        (
            "styles/main.css",
            br#"
/* @plugin "ignored-in-comment"; */
@import "./tokens.css";
@plugin "@tailwindcss/typography";
@source url('../src/ui/button.ts');
"#
            .as_slice(),
        ),
        (
            "vite.config.ts",
            br#"
import { defineConfig } from 'vite';
// 'commented-out-plugin'
const plugins = ['vite-plugin-pwa', '@vitejs/plugin-react'];
export default defineConfig({ entry: './src/custom_entry.ts' });
"#
            .as_slice(),
        ),
        (
            "src/index.ts",
            b"import { btn } from '@ui/button';\nexport const v = btn;\n".as_slice(),
        ),
        ("src/ui/button.ts", b"export const btn = 1;\n".as_slice()),
        ("src/boot.ts", b"export const boot = 1;\n".as_slice()),
        ("src/cli_entry.ts", b"export const cli = 1;\n".as_slice()),
        (
            "src/custom_entry.ts",
            b"export const custom = 1;\n".as_slice(),
        ),
        ("styles/tokens.css", b".btn { color: red; }\n".as_slice()),
    ]);

    let mut pack = make_pack(Some("js"));
    pack.configs = vec![
        // 1a. JsonPath -> PathAlias
        ConfigRule {
            id: Some(SmolStr::new("tsconfig-paths")),
            files: vec![SmolStr::new("tsconfig.app.json")],
            extractor: ConfigExtractorKind::JsonPath,
            paths: vec![SmolStr::new("compilerOptions.paths.*[*]")],
            emit: ConfigEmitKind::PathAlias,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: None,
            normalize_import_separators: false,
        },
        // 1b. JsonPath -> LaunchedFile
        ConfigRule {
            id: Some(SmolStr::new("tsconfig-include")),
            files: vec![SmolStr::new("tsconfig.app.json")],
            extractor: ConfigExtractorKind::JsonPath,
            paths: vec![SmolStr::new("include[*]")],
            emit: ConfigEmitKind::LaunchedFile,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: None,
            normalize_import_separators: false,
        },
        // 2. YamlPath -> ToolInvocation (nested seq/map + flow seq)
        ConfigRule {
            id: Some(SmolStr::new("ci-tools")),
            files: vec![SmolStr::new(".github/workflows/*.yml")],
            extractor: ConfigExtractorKind::YamlPath,
            paths: vec![
                SmolStr::new("jobs.*.steps[*].with.tool"),
                SmolStr::new("plugins[*]"),
            ],
            emit: ConfigEmitKind::ToolInvocation,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: None,
            normalize_import_separators: false,
        },
        // 3a. TomlPath -> Entry
        ConfigRule {
            id: Some(SmolStr::new("toml-entry")),
            files: vec![SmolStr::new("pyproject.tool.toml")],
            extractor: ConfigExtractorKind::TomlPath,
            paths: vec![SmolStr::new("tool.kndo.entry")],
            emit: ConfigEmitKind::Entry,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: None,
            normalize_import_separators: false,
        },
        // 3b. TomlPath -> Dependency
        ConfigRule {
            id: Some(SmolStr::new("toml-deps")),
            files: vec![SmolStr::new("pyproject.tool.toml")],
            extractor: ConfigExtractorKind::TomlPath,
            paths: vec![SmolStr::new("tool.kndo.deps[*]")],
            emit: ConfigEmitKind::Dependency,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: None,
            normalize_import_separators: false,
        },
        // 4a. CssAtRule -> ToolInvocation (`@plugin`)
        ConfigRule {
            id: Some(SmolStr::new("css-plugins")),
            files: vec![SmolStr::new("styles/*.css")],
            extractor: ConfigExtractorKind::CssAtRule,
            paths: vec![SmolStr::new("plugin")],
            emit: ConfigEmitKind::ToolInvocation,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: None,
            normalize_import_separators: false,
        },
        // 4b. CssAtRule -> LaunchedFile (`@source url(...)`)
        ConfigRule {
            id: Some(SmolStr::new("css-sources")),
            files: vec![SmolStr::new("styles/*.css")],
            extractor: ConfigExtractorKind::CssAtRule,
            paths: vec![SmolStr::new("@source")],
            emit: ConfigEmitKind::LaunchedFile,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: None,
            normalize_import_separators: false,
        },
        // 5a. SourceImportsAndStrings -> ToolInvocation (with strip_prefix/add_prefix & filter)
        ConfigRule {
            id: Some(SmolStr::new("vite-plugins")),
            files: vec![SmolStr::new("vite.config.ts")],
            extractor: ConfigExtractorKind::SourceImportsAndStrings,
            paths: vec![SmolStr::new("*plugin*")],
            emit: ConfigEmitKind::ToolInvocation,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: None,
            normalize_import_separators: false,
        },
        // 5b. SourceImportsAndStrings -> FileRole
        ConfigRule {
            id: Some(SmolStr::new("vite-custom-entry-role")),
            files: vec![SmolStr::new("vite.config.ts")],
            extractor: ConfigExtractorKind::SourceImportsAndStrings,
            paths: vec![SmolStr::new("./src/custom_*.ts")],
            emit: ConfigEmitKind::FileRole,
            role: Some(FileRole::Tooling),
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: None,
            normalize_import_separators: false,
        },
    ];

    let graph = GraphBuilder::new(&source, default_languages(), default_manifest_readers())
        .with_cache(CacheConfig::Disabled)
        .with_rule_packs_v2(vec![pack])
        .build()
        .unwrap();

    // JsonPath PathAlias resolved `@ui/button` -> `src/ui/button.ts`
    let index = graph
        .file_by_path(&ProjectPath::new("src/index.ts"))
        .unwrap();
    assert!(
        index
            .import_resolutions
            .iter()
            .any(|r| matches!(r, kndo_model::ImportResolution::Files(fs) if fs.len() == 1)),
        "PathAlias from JsonPath should resolve `@ui/button`: {:?}",
        index.import_resolutions
    );

    // LaunchedFile from JsonPath & CssAtRule
    let boot_id = graph
        .file_by_path(&ProjectPath::new("src/boot.ts"))
        .unwrap()
        .id;
    let btn_id = graph
        .file_by_path(&ProjectPath::new("src/ui/button.ts"))
        .unwrap()
        .id;
    assert!(graph.launched_files.contains(&boot_id));
    assert!(graph.launched_files.contains(&btn_id));

    // Unit assertions: ToolInvocations (YamlPath, CssAtRule, SourceImportsAndStrings), Dependency (TomlPath), Entry (TomlPath)
    let unit = &graph.units[0];
    for expected_tool in [
        "eslint",
        "vitest",
        "playwright",
        "@tailwindcss/typography",
        "vite-plugin-pwa",
        "@vitejs/plugin-react",
    ] {
        assert!(
            unit.tool_invocations.iter().any(|t| t == expected_tool),
            "missing tool invocation `{expected_tool}` in {:?}",
            unit.tool_invocations
        );
    }
    assert!(
        !unit
            .tool_invocations
            .iter()
            .any(|t| t == "ignored-in-comment" || t == "commented-out-plugin")
    );
    assert!(unit.dependencies.iter().any(|d| d.name == "zod"));
    assert!(unit.entries.contains(&ProjectPath::new("src/cli_entry.ts")));

    // ConfigEmitKind::FileRole applied
    let custom_entry = graph
        .file_by_path(&ProjectPath::new("src/custom_entry.ts"))
        .unwrap();
    assert_eq!(custom_entry.ir.role, FileRole::Tooling);
}

#[test]
fn file_role_rules_do_not_corrupt_warm_disk_cache() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("examples")).unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), "pub fn api() {}\n").unwrap();
    std::fs::write(
        dir.path().join("examples/demo.rs"),
        "fn main() { println!(\"hi\"); }\n",
    )
    .unwrap();

    let cache_dir = dir.path().join(".kndo/cache");
    let source = kndo_graph::DiskSource::new(dir.path()).unwrap();

    // Run 1: Populate disk cache WITHOUT [[files]] role override.
    let g_plain = GraphBuilder::new(&source, default_languages(), default_manifest_readers())
        .with_cache(CacheConfig::Disk(cache_dir.clone()))
        .build()
        .unwrap();
    assert_eq!(
        g_plain
            .file_by_path(&ProjectPath::new("examples/demo.rs"))
            .unwrap()
            .ir
            .role,
        FileRole::Production
    );

    // Run 2: Warm cache WITH [[files]] override -> role must be `Example`, cache still hits!
    let mut pack = make_pack(Some("rust"));
    pack.files.push(kndo_model::FileRule {
        id: Some(SmolStr::new("examples-role")),
        pattern: SmolStr::new("examples/*.rs"),
        role: Some(FileRole::Example),
        effect: Some(RuleEffect::ToolingRoot),
    });

    let g_with_pack = GraphBuilder::new(&source, default_languages(), default_manifest_readers())
        .with_cache(CacheConfig::Disk(cache_dir.clone()))
        .with_rule_packs_v2(vec![pack.clone()])
        .build()
        .unwrap();
    assert_eq!(g_with_pack.cache_stats.hits, 2);
    assert_eq!(
        g_with_pack
            .file_by_path(&ProjectPath::new("examples/demo.rs"))
            .unwrap()
            .ir
            .role,
        FileRole::Example
    );

    // Run 3: Plain run again on same cache -> cached FileIR must STILL be `Production`!
    let disk_cache = DiskIrCache::open(cache_dir);
    let _ = disk_cache;
    let g_plain_again = GraphBuilder::new(&source, default_languages(), default_manifest_readers())
        .with_cache(CacheConfig::Custom(std::sync::Arc::new(DiskIrCache::open(
            dir.path().join(".kndo/cache"),
        ))))
        .build()
        .unwrap();
    assert_eq!(g_plain_again.cache_stats.hits, 2);
    assert_eq!(
        g_plain_again
            .file_by_path(&ProjectPath::new("examples/demo.rs"))
            .unwrap()
            .ir
            .role,
        FileRole::Production
    );
}

#[test]
fn workspace_hooks_apply_dep_policy_subpackage_kinds_and_entry_globs() {
    let source = MemorySource::from_entries([
        (
            "package.json",
            br#"{"name":"root","private":true}"#.as_slice(),
        ),
        (
            "pnpm-workspace.yaml",
            b"packages:\n  - 'packages/*'\n  - 'examples/*'\n".as_slice(),
        ),
        (
            "packages/core/package.json",
            br#"{"name":"@ws/core","private":false}"#.as_slice(),
        ),
        (
            "examples/basic/package.json",
            br#"{"name":"@ws/basic","private":true}"#.as_slice(),
        ),
        (
            "packages/core/index.ts",
            b"export const core = 1;\n".as_slice(),
        ),
        (
            "examples/basic/main.ts",
            b"export const demo = 1;\n".as_slice(),
        ),
        ("scripts/release.ts", b"export const rel = 1;\n".as_slice()),
    ]);

    let mut pack = make_pack(Some("js"));
    pack.workspace = WorkspaceRules {
        config_files: vec![SmolStr::new("pnpm-workspace.yaml")],
        member_paths: vec![SmolStr::new("packages[*]")],
        dep_policy: Some(WorkspaceDepPolicy::StrictPerUnit),
        ignore_dirs: Vec::new(),
        entry_globs: vec![SmolStr::new("scripts/*.ts")],
        subpackage_kinds: vec![SubpackageKindRule {
            pattern: SmolStr::new("examples/*"),
            kind: UnitKind::Example,
        }],
    };
    pack.liveness = vec![LivenessRule {
        id: SmolStr::new("dummy"),
        trigger: RuleTrigger::FilePath(SmolStr::new("scripts/*.ts")),
        effect: RuleEffect::ToolingRoot,
        roles: Vec::new(),
    }];

    let graph = GraphBuilder::new(&source, default_languages(), default_manifest_readers())
        .with_cache(CacheConfig::Disabled)
        .with_rule_packs_v2(vec![pack])
        .build()
        .unwrap();

    let core_unit = graph.units.iter().find(|u| u.name == "@ws/core").unwrap();
    assert_eq!(core_unit.dep_policy, WorkspaceDepPolicy::StrictPerUnit);

    let ex_unit = graph.units.iter().find(|u| u.name == "@ws/basic").unwrap();
    assert_eq!(ex_unit.kind, UnitKind::Example);
    assert_eq!(ex_unit.dep_policy, WorkspaceDepPolicy::StrictPerUnit);

    let rel_id = graph
        .file_by_path(&ProjectPath::new("scripts/release.ts"))
        .unwrap()
        .id;
    assert!(graph.launched_files.contains(&rel_id));
}

#[test]
fn config_extractors_support_at_keys_prefix_rewrites_and_yaml_edge_cases() {
    let source = MemorySource::from_entries([
        (
            "package.json",
            br#"{"name":"edge","private":true}"#.as_slice(),
        ),
        (
            "tools.json",
            br#"{
                // JSONC comment
                "plugins": {
                    "eslint-plugin-import": true,
                    "prettier": { "enabled": true },
                },
                "entries": ["./boot.ts"],
            }"#
            .as_slice(),
        ),
        (
            "config.yaml",
            br#"
# leading comment
services:
  - name: api # inline comment
    runner: uvicorn
    tags: [fast, typed]
    notes: |
      line1
      line2
  - name: worker
    runner: celery
"#,
        ),
        ("src/boot.ts", b"export const boot = 1;\n".as_slice()),
    ]);

    let mut pack = make_pack(Some("js"));
    pack.configs = vec![
        ConfigRule {
            id: Some(SmolStr::new("json-at-keys")),
            files: vec![SmolStr::new("tools.json")],
            extractor: ConfigExtractorKind::JsonPath,
            paths: vec![SmolStr::new("plugins.@keys")],
            emit: ConfigEmitKind::ToolInvocation,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: None,
            normalize_import_separators: false,
        },
        ConfigRule {
            id: Some(SmolStr::new("json-prefix-rewrite")),
            files: vec![SmolStr::new("tools.json")],
            extractor: ConfigExtractorKind::JsonPath,
            paths: vec![SmolStr::new("entries[*]")],
            emit: ConfigEmitKind::LaunchedFile,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: Some(SmolStr::new("./")),
            add_prefix: Some(SmolStr::new("src/")),
            normalize_import_separators: false,
        },
        ConfigRule {
            id: Some(SmolStr::new("yaml-seq-map")),
            files: vec![SmolStr::new("config.yaml")],
            extractor: ConfigExtractorKind::YamlPath,
            paths: vec![
                SmolStr::new("services[*].runner"),
                SmolStr::new("services[0].tags[1]"),
            ],
            emit: ConfigEmitKind::ToolInvocation,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: None,
            normalize_import_separators: false,
        },
    ];

    let graph = GraphBuilder::new(&source, default_languages(), default_manifest_readers())
        .with_cache(CacheConfig::Disabled)
        .with_rule_packs_v2(vec![pack])
        .build()
        .unwrap();

    let unit = &graph.units[0];
    for expected in [
        "eslint-plugin-import",
        "prettier",
        "uvicorn",
        "celery",
        "typed",
    ] {
        assert!(
            unit.tool_invocations.iter().any(|t| t == expected),
            "expected `{expected}` in {:?}",
            unit.tool_invocations
        );
    }
    let boot_id = graph
        .file_by_path(&ProjectPath::new("src/boot.ts"))
        .unwrap()
        .id;
    assert!(graph.launched_files.contains(&boot_id));
}

#[test]
fn css_at_rule_handles_utf8_and_parens_inside_quoted_urls() {
    let source = MemorySource::from_entries([
        (
            "package.json",
            br#"{"name":"css-edge","private":true}"#.as_slice(),
        ),
        (
            "styles/utf8_and_parens.css",
            "@import café url(\"u.css\");\n@import url(\"a)b.css\") url(\"second.css\");\n"
                .as_bytes(),
        ),
    ]);

    let mut pack = make_pack(Some("js"));
    pack.configs = vec![ConfigRule {
        id: Some(SmolStr::new("css-imports")),
        files: vec![SmolStr::new("styles/*.css")],
        extractor: ConfigExtractorKind::CssAtRule,
        paths: vec![SmolStr::new("import")],
        emit: ConfigEmitKind::ToolInvocation,
        role: None,
        emit_value: None,
        scope: None,
        strip_prefix: None,
        add_prefix: None,
        normalize_import_separators: false,
    }];

    let graph = GraphBuilder::new(&source, default_languages(), default_manifest_readers())
        .with_cache(CacheConfig::Disabled)
        .with_rule_packs_v2(vec![pack])
        .build()
        .unwrap();

    let unit = &graph.units[0];
    for expected in ["u.css", "a)b.css", "second.css"] {
        assert!(
            unit.tool_invocations.iter().any(|t| t == expected),
            "expected `{expected}` in {:?}",
            unit.tool_invocations
        );
    }
    assert!(
        !unit.tool_invocations.iter().any(|t| t.contains(") url(")),
        "quoted paren corrupted subsequent URL extraction: {:?}",
        unit.tool_invocations
    );
}

#[test]
fn yaml_preserves_first_key_same_indent_seq_and_block_scalar_hashes() {
    let source = MemorySource::from_entries([
        (
            "package.json",
            br#"{"name":"yaml-edge","private":true}"#.as_slice(),
        ),
        (
            "complex.yaml",
            br#"list_of_maps:
  - first_seq:
    - nested_a
    - nested_b
  - name: item2
after: still_here
notes: |
  line1
  # hash inside block scalar
  line3
"#,
        ),
    ]);

    let mut pack = make_pack(Some("js"));
    pack.configs = vec![ConfigRule {
        id: Some(SmolStr::new("yaml-regression")),
        files: vec![SmolStr::new("complex.yaml")],
        extractor: ConfigExtractorKind::YamlPath,
        paths: vec![
            SmolStr::new("list_of_maps[0].first_seq[*]"),
            SmolStr::new("list_of_maps[1].name"),
            SmolStr::new("after"),
            SmolStr::new("notes"),
        ],
        emit: ConfigEmitKind::ToolInvocation,
        role: None,
        emit_value: None,
        scope: None,
        strip_prefix: None,
        add_prefix: None,
        normalize_import_separators: false,
    }];

    let graph = GraphBuilder::new(&source, default_languages(), default_manifest_readers())
        .with_cache(CacheConfig::Disabled)
        .with_rule_packs_v2(vec![pack])
        .build()
        .unwrap();

    let unit = &graph.units[0];
    for expected in [
        "nested_a",
        "nested_b",
        "item2",
        "still_here",
        "line1\n# hash inside block scalar\nline3",
    ] {
        assert!(
            unit.tool_invocations.iter().any(|t| t == expected),
            "expected `{expected:?}` in {:?}",
            unit.tool_invocations
        );
    }
}

#[test]
fn jsonc_strips_utf8_bom_and_source_scanner_handles_regex_and_lifetimes() {
    let source = MemorySource::from_entries([
        (
            "package.json",
            br#"{"name":"lex-edge","private":true}"#.as_slice(),
        ),
        (
            "bom.jsonc",
            "\u{FEFF}{\n  // leading BOM + JSONC\n  \"tools\": [\"bom-tool\",]\n}".as_bytes(),
        ),
        (
            "regex_case.js",
            br#"const re = /foo"bar/; const p = "pkg/after-regex";"#.as_slice(),
        ),
        (
            "lifetime_case.rs",
            br#"const S: &'static str = "x"; const P: &str = "pkg/after-odd-lifetime";"#.as_slice(),
        ),
    ]);

    let mut pack = make_pack(Some("js"));
    pack.configs = vec![
        ConfigRule {
            id: Some(SmolStr::new("jsonc-bom")),
            files: vec![SmolStr::new("bom.jsonc")],
            extractor: ConfigExtractorKind::JsonPath,
            paths: vec![SmolStr::new("tools[*]")],
            emit: ConfigEmitKind::ToolInvocation,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: None,
            normalize_import_separators: false,
        },
        ConfigRule {
            id: Some(SmolStr::new("source-regex-and-lifetime")),
            files: vec![
                SmolStr::new("regex_case.js"),
                SmolStr::new("lifetime_case.rs"),
            ],
            extractor: ConfigExtractorKind::SourceImportsAndStrings,
            paths: vec![SmolStr::new("pkg/*")],
            emit: ConfigEmitKind::ToolInvocation,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: None,
            normalize_import_separators: false,
        },
    ];

    let graph = GraphBuilder::new(&source, default_languages(), default_manifest_readers())
        .with_cache(CacheConfig::Disabled)
        .with_rule_packs_v2(vec![pack])
        .build()
        .unwrap();

    let unit = &graph.units[0];
    for expected in ["bom-tool", "pkg/after-regex", "pkg/after-odd-lifetime"] {
        assert!(
            unit.tool_invocations.iter().any(|t| t == expected),
            "expected `{expected}` in {:?}",
            unit.tool_invocations
        );
    }
}

#[test]
fn workspace_hooks_do_not_apply_dep_policy_when_config_files_do_not_match() {
    let source = MemorySource::from_entries([
        (
            "package.json",
            br#"{"name":"root","private":true}"#.as_slice(),
        ),
        (
            "packages/core/package.json",
            br#"{"name":"@ws/core","private":false}"#.as_slice(),
        ),
        (
            "packages/core/index.ts",
            b"export const core = 1;\n".as_slice(),
        ),
    ]);

    let mut pack_no_match = make_pack(Some("js"));
    pack_no_match.workspace = WorkspaceRules {
        config_files: vec![SmolStr::new("pnpm-workspace.yaml")],
        member_paths: vec![SmolStr::new("packages[*]")],
        dep_policy: Some(WorkspaceDepPolicy::StrictPerUnit),
        ignore_dirs: Vec::new(),
        entry_globs: Vec::new(),
        subpackage_kinds: Vec::new(),
    };

    let graph_no_match =
        GraphBuilder::new(&source, default_languages(), default_manifest_readers())
            .with_cache(CacheConfig::Disabled)
            .with_rule_packs_v2(vec![pack_no_match])
            .build()
            .unwrap();

    for unit in &graph_no_match.units {
        assert_eq!(
            unit.dep_policy,
            WorkspaceDepPolicy::InheritRootDevDeps,
            "unit `{}` must not receive StrictPerUnit when config_files matched nothing",
            unit.name
        );
    }

    // Contrasting case: when `member_paths` is empty, `dep_policy` applies to all units in the ecosystem.
    let mut pack_broad = make_pack(Some("js"));
    pack_broad.workspace = WorkspaceRules {
        config_files: Vec::new(),
        member_paths: Vec::new(),
        dep_policy: Some(WorkspaceDepPolicy::StrictPerUnit),
        ignore_dirs: Vec::new(),
        entry_globs: Vec::new(),
        subpackage_kinds: Vec::new(),
    };

    let graph_broad = GraphBuilder::new(&source, default_languages(), default_manifest_readers())
        .with_cache(CacheConfig::Disabled)
        .with_rule_packs_v2(vec![pack_broad])
        .build()
        .unwrap();

    for unit in &graph_broad.units {
        assert_eq!(unit.dep_policy, WorkspaceDepPolicy::StrictPerUnit);
    }
}

#[test]
fn yaml_supports_direct_sequence_and_explicit_indent_block_scalars() {
    let source = MemorySource::from_entries([
        (
            "package.json",
            br#"{"name":"yaml-block-edges","private":true}"#.as_slice(),
        ),
        (
            "direct_seq.yaml",
            b"cmds:\n  - |\n    echo hello\n    # comment\n    echo world\n  - second_cmd\nafter: still_here\n"
                .as_slice(),
        ),
        (
            "folded_and_chomp_seq.yaml",
            b"steps:\n  - >-\n    part1\n    part2\n  - >2\n    indented_fold\n  - |-2\n    chomp_ind\n  - |2-\n    ind_chomp\nafter_steps: steps_ok\n"
                .as_slice(),
        ),
        (
            "explicit_indent.yaml",
            b"doc: |2\n  line1\n  # inner\nafter_ind: ok\n".as_slice(),
        ),
        (
            "nested_indent.yaml",
            b"nested:\n  body: |2\n      four spaces extra\nafter_nested: ok\n".as_slice(),
        ),
    ]);

    let mut pack = make_pack(Some("js"));
    pack.configs = vec![
        ConfigRule {
            id: Some(SmolStr::new("yaml-direct-seq")),
            files: vec![SmolStr::new("direct_seq.yaml")],
            extractor: ConfigExtractorKind::YamlPath,
            paths: vec![
                SmolStr::new("cmds[0]"),
                SmolStr::new("cmds[1]"),
                SmolStr::new("after"),
            ],
            emit: ConfigEmitKind::ToolInvocation,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: None,
            normalize_import_separators: false,
        },
        ConfigRule {
            id: Some(SmolStr::new("yaml-seq-variants")),
            files: vec![SmolStr::new("folded_and_chomp_seq.yaml")],
            extractor: ConfigExtractorKind::YamlPath,
            paths: vec![
                SmolStr::new("steps[0]"),
                SmolStr::new("steps[1]"),
                SmolStr::new("steps[2]"),
                SmolStr::new("steps[3]"),
                SmolStr::new("after_steps"),
            ],
            emit: ConfigEmitKind::ToolInvocation,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: None,
            normalize_import_separators: false,
        },
        ConfigRule {
            id: Some(SmolStr::new("yaml-explicit-doc")),
            files: vec![SmolStr::new("explicit_indent.yaml")],
            extractor: ConfigExtractorKind::YamlPath,
            paths: vec![SmolStr::new("doc")],
            emit: ConfigEmitKind::ToolInvocation,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: None,
            normalize_import_separators: false,
        },
        ConfigRule {
            id: Some(SmolStr::new("yaml-explicit-after")),
            files: vec![SmolStr::new("explicit_indent.yaml")],
            extractor: ConfigExtractorKind::YamlPath,
            paths: vec![SmolStr::new("after_ind")],
            emit: ConfigEmitKind::ToolInvocation,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: Some(SmolStr::new("after_ind=")),
            normalize_import_separators: false,
        },
        ConfigRule {
            id: Some(SmolStr::new("yaml-nested-body")),
            files: vec![SmolStr::new("nested_indent.yaml")],
            extractor: ConfigExtractorKind::YamlPath,
            paths: vec![SmolStr::new("nested.body")],
            emit: ConfigEmitKind::ToolInvocation,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: Some(SmolStr::new("body=")),
            normalize_import_separators: false,
        },
        ConfigRule {
            id: Some(SmolStr::new("yaml-nested-after")),
            files: vec![SmolStr::new("nested_indent.yaml")],
            extractor: ConfigExtractorKind::YamlPath,
            paths: vec![SmolStr::new("after_nested")],
            emit: ConfigEmitKind::ToolInvocation,
            role: None,
            emit_value: None,
            scope: None,
            strip_prefix: None,
            add_prefix: Some(SmolStr::new("after_nested=")),
            normalize_import_separators: false,
        },
    ];

    let graph = GraphBuilder::new(&source, default_languages(), default_manifest_readers())
        .with_cache(CacheConfig::Disabled)
        .with_rule_packs_v2(vec![pack])
        .build()
        .unwrap();

    let unit = &graph.units[0];
    for expected in [
        "echo hello\n# comment\necho world",
        "second_cmd",
        "still_here",
        "part1 part2",
        "indented_fold",
        "chomp_ind",
        "ind_chomp",
        "steps_ok",
        "line1\n# inner",
        "after_ind=ok",
        "body=  four spaces extra",
        "after_nested=ok",
    ] {
        assert!(
            unit.tool_invocations.iter().any(|t| t == expected),
            "expected `{expected:?}` in {:?}",
            unit.tool_invocations
        );
    }
}
