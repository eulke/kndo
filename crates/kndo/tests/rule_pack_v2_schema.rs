//! Integration tests for M1 `RulePackV2` TOML deserialization, `FindingId::derive`,
//! `FileRole`, `ApiSurface`, and `Check` Block B variants.

use kndo_model::{
    ApiSurface, CallMatcher, Check, ConfigEmitKind, ConfigExtractorKind, DetectKeyword, DetectSpec,
    FileRole, Finding, FindingId, MetricMeasure, MetricTarget, PackExtend, ProjectPath, RuleEffect,
    RulePackV2, RuleTrigger, Severity, Subject, SymbolKind, UnitKind, Visibility,
    WorkspaceDepPolicy,
};
use smol_str::SmolStr;

#[test]
fn rule_pack_v2_deserializes_all_blocks_and_detect_forms() {
    let toml_src = r#"
[pack]
id = "acme-nextjs"
name = "Acme Next.js"
description = "Full-stack Next.js conventions and architecture rules"
ecosystem = "js"
extends = ["react", { pack = "eslint-base", only = ["no-console"], disable = ["old-rule"] }]
only = ["boundaries", "metrics"]
disable = ["legacy-check"]

[pack.detect]
any_dependencies = ["next"]
all_dependencies = ["react", "react-dom"]
any_files = ["next.config.*"]
any_imports = ["next/*"]
any_markers = ["use client"]
any_ecosystems = ["js"]

[workspace]
config_files = ["pnpm-workspace.yaml"]
member_paths = ["packages.*"]
dep_policy = "inherit-root-dev-deps"
ignore_dirs = [".next", "out"]
entry_globs = ["app/**/page.tsx"]

[[workspace.subpackage_kinds]]
pattern = "examples/*"
kind = "example"

[runtime]
builtin_types = ["JSX"]
builtin_values = ["fetch"]
stdlib_modules = ["node:fs"]
stdlib_prefixes = ["node:"]
universal_members = ["toString"]
ignore_dirs = [".turbo"]

[[files]]
id = "app-fixtures"
pattern = "**/fixtures/**"
role = "fixture"
effect = "tooling-root"

[[configs]]
id = "next-config"
files = ["next.config.*"]
extractor = "source-imports-and-strings"
paths = ["./*"]
emit = "launched-file"
strip_prefix = "./"
add_prefix = "src/"

[[configs]]
id = "css-plugin"
files = ["src/**/*.css"]
extractor = "css_at_rule"
paths = ["plugin"]
emit = "tool-invocation"

[[configs]]
id = "role-config"
files = ["tools.json"]
extractor = "json"
paths = ["scripts[*]"]
emit = "file-role"
role = "tooling"

[[implied_deps]]
id = "prisma-client"
when_dep = "prisma"
when_file = "prisma/schema.prisma"
implies = ["@prisma/client"]
satisfies_unused = true
satisfies_undeclared = true

[[liveness]]
id = "route-handlers"
effect = "production-root"
roles = ["production"]
[liveness.trigger.name]
pattern = "GET"
roles = ["production"]

[[boundaries]]
id = "no-ui-to-db"
description = "UI layer must not import DB layer"
severity = "error"
from = ["src/ui/**"]
forbid_imports_to = ["src/db/**"]
allow_only_imports_to = ["src/shared/**"]
forbid_packages = ["pg"]
public_entries_only = true
roles = ["production"]

[[metrics]]
id = "max-fan-out"
description = "Keep imports focused"
severity = "warning"
target = "file"
measure = "fan-out"
max = 15
scope = ["src/**"]
roles = ["production"]

[[patterns]]
id = "no-deprecated-calls"
description = "Disallow deprecated calls and oversized names"
severity = "warning"
scope = ["src/**"]
roles = ["production"]
forbid_calls = ["legacyInit", { marker = "deprecated" }]
forbid_extensions = ["jsx"]
max_name_len = 64

[patterns.match_symbol]
kind = "function"
name = "handle*"
marker = "Route"
visibility = "exported"
inherits_from = "BaseHandler"

[patterns.require]
visibility = "exported"
max_params = 4
marker = "Validated"
return_type = "Result"

[overrides]
disable_checks = ["duplicate"]
disable_rules = ["max-fan-out"]
exempt_paths = ["src/legacy/**"]
exempt_symbols = ["*Compat"]

[overrides.severity]
no-deprecated-calls = "error"
"#;

    let pack: RulePackV2 = toml::from_str(toml_src).expect("RulePackV2 must parse");
    assert_eq!(pack.pack.id, "acme-nextjs");
    assert_eq!(pack.pack.ecosystem.as_deref(), Some("js"));
    assert_eq!(pack.pack.only, vec!["boundaries", "metrics"]);
    assert_eq!(pack.pack.disable, vec!["legacy-check"]);
    assert_eq!(pack.pack.extends.len(), 2);
    assert!(matches!(pack.pack.extends[0], PackExtend::Id(ref s) if s == "react"));
    assert!(matches!(
        pack.pack.extends[1],
        PackExtend::Filtered { ref target, ref only, ref disable }
            if target == "eslint-base" && only == &["no-console"] && disable == &["old-rule"]
    ));

    match pack.pack.detect.as_ref().expect("detect") {
        DetectSpec::Predicates(p) => {
            assert_eq!(p.any_dependencies, vec!["next"]);
            assert_eq!(p.all_dependencies, vec!["react", "react-dom"]);
            assert_eq!(p.any_files, vec!["next.config.*"]);
            assert_eq!(p.any_imports, vec!["next/*"]);
            assert_eq!(p.any_markers, vec!["use client"]);
            assert_eq!(p.any_ecosystems, vec!["js"]);
        }
        other => panic!("expected DetectSpec::Predicates, got {other:?}"),
    }

    assert_eq!(
        pack.workspace.dep_policy,
        Some(WorkspaceDepPolicy::InheritRootDevDeps)
    );
    assert_eq!(pack.workspace.subpackage_kinds[0].kind, UnitKind::Example);
    assert_eq!(pack.runtime.stdlib_prefixes, vec!["node:"]);
    assert_eq!(pack.runtime.ignore_dirs, vec![".turbo"]);
    assert_eq!(pack.files[0].role, Some(FileRole::Fixture));
    assert_eq!(pack.files[0].effect, Some(RuleEffect::ToolingRoot));

    assert_eq!(pack.configs.len(), 3);
    assert_eq!(
        pack.configs[0].extractor,
        ConfigExtractorKind::SourceImportsAndStrings
    );
    assert_eq!(pack.configs[0].emit, ConfigEmitKind::LaunchedFile);
    assert_eq!(pack.configs[1].extractor, ConfigExtractorKind::CssAtRule);
    assert_eq!(pack.configs[2].extractor, ConfigExtractorKind::JsonPath);
    assert_eq!(pack.configs[2].emit, ConfigEmitKind::FileRole);
    assert_eq!(pack.configs[2].role, Some(FileRole::Tooling));

    assert_eq!(pack.implied_deps[0].implies, vec!["@prisma/client"]);
    assert!(pack.implied_deps[0].satisfies_undeclared);

    assert_eq!(pack.liveness[0].roles, vec![FileRole::Production]);
    assert!(matches!(
        pack.liveness[0].trigger,
        RuleTrigger::Name { ref pattern, ref roles } if pattern == "GET" && roles == &[FileRole::Production]
    ));

    assert_eq!(pack.boundaries[0].severity, Severity::Error);
    assert!(pack.boundaries[0].public_entries_only);
    assert_eq!(pack.metrics[0].target, MetricTarget::File);
    assert_eq!(pack.metrics[0].measure, MetricMeasure::FanOut);
    assert_eq!(pack.metrics[0].max, 15);

    assert_eq!(pack.patterns[0].forbid_calls.len(), 2);
    assert!(matches!(
        pack.patterns[0].forbid_calls[0],
        CallMatcher::Name(ref n) if n == "legacyInit"
    ));
    assert!(matches!(
        pack.patterns[0].forbid_calls[1],
        CallMatcher::Marked { ref marker } if marker == "deprecated"
    ));
    let ms = pack.patterns[0].match_symbol.as_ref().unwrap();
    assert_eq!(ms.kind, Some(SymbolKind::Function));
    assert_eq!(ms.visibility, Some(Visibility::Exported));
    let req = pack.patterns[0].require.as_ref().unwrap();
    assert_eq!(req.max_params, Some(4));

    assert_eq!(pack.overrides.disable_checks, vec![Check::Duplicate]);
    assert_eq!(
        pack.overrides
            .severity
            .get(&SmolStr::new("no-deprecated-calls")),
        Some(&Severity::Error)
    );
}

#[test]
fn rule_pack_v2_supports_detect_keywords_and_zero_ceremony_defaults() {
    let from_ext: RulePackV2 = toml::from_str(
        r#"
[pack]
id = "child"
extends = ["parent"]
detect = "from-extends"
"#,
    )
    .unwrap();
    assert_eq!(
        from_ext.pack.detect,
        Some(DetectSpec::Keyword(DetectKeyword::FromExtends))
    );

    let always: RulePackV2 = toml::from_str(
        r#"
[pack]
detect = "always"
"#,
    )
    .unwrap();
    assert_eq!(
        always.pack.detect,
        Some(DetectSpec::Keyword(DetectKeyword::Always))
    );

    let minimal: RulePackV2 = toml::from_str(
        r#"
[[metrics]]
id = "repo-files"
target = "repo"
measure = "file-count"
max = 500
"#,
    )
    .unwrap();
    assert_eq!(minimal.metrics[0].target, MetricTarget::Repo);
    assert_eq!(minimal.metrics[0].measure, MetricMeasure::FileCount);
}

#[test]
fn finding_id_derive_disambiguates_rule_ids_and_preserves_builtin_ids() {
    let subject = Subject::File {
        path: ProjectPath::new("src/main.rs"),
    };
    let builtin_a = FindingId::derive(Check::Unused, None, &subject);
    let builtin_b = Finding::new(
        Check::Unused,
        Severity::Warning,
        kndo_model::Confidence::Certain,
        subject.clone(),
        None,
        "msg",
    );
    assert_eq!(builtin_a, builtin_b.id);
    assert!(builtin_b.rule_id.is_none());
    assert!(builtin_b.pack.is_none());

    let rule_1 = Finding::for_rule(
        Check::Metric,
        "max-fan-out",
        Some(SmolStr::new("pack-a")),
        Severity::Warning,
        kndo_model::Confidence::Certain,
        Subject::Dir {
            path: ProjectPath::new("src/ui"),
        },
        None,
        "too many imports",
    );
    let rule_2 = Finding::for_rule(
        Check::Metric,
        "max-file-count",
        Some(SmolStr::new("pack-a")),
        Severity::Warning,
        kndo_model::Confidence::Certain,
        Subject::Dir {
            path: ProjectPath::new("src/ui"),
        },
        None,
        "too many files",
    );
    assert_ne!(rule_1.id, rule_2.id);
    assert_eq!(rule_1.rule_id.as_deref(), Some("max-fan-out"));
    assert_eq!(rule_1.pack.as_deref(), Some("pack-a"));

    assert_eq!(
        Subject::Unit {
            unit: SmolStr::new("core")
        }
        .render(),
        "core"
    );
    assert_eq!(Subject::Repo.render(), "repo");
    assert!(!ApiSurface::Private.is_published());
    assert!(ApiSurface::EntriesOnly.is_published());
    assert!(ApiSurface::AllExports.is_published());
    assert!(FileRole::Test.is_test());
    assert!(FileRole::Generated.is_generated());
    assert!(FileRole::Production.is_production());
}

#[test]
fn builtin_packs_and_kndo_toml_v2_schema_validate_cleanly() {
    // 1. All embedded built-in packs parse, have unique IDs, and resolve extends cleanly.
    let builtins = kndo::rule_packs::all_builtin_packs();
    assert!(
        builtins.len() >= 85,
        "built-in pack registry must contain at least 85 packs, got {}",
        builtins.len()
    );
    let mut ids = std::collections::HashSet::new();
    for entry in builtins {
        assert!(
            !entry.id.is_empty(),
            "pack `{}` has empty id",
            entry.rel_path
        );
        assert!(
            ids.insert(entry.id.to_ascii_lowercase()),
            "duplicate built-in pack id `{}`",
            entry.id
        );
        let inspected = kndo::rule_packs::inspect_pack(entry.id.as_str(), &[], &|_| None)
            .unwrap_or_else(|e| panic!("failed to inspect built-in pack `{}`: {e}", entry.id));
        assert!(
            inspected.extends_chain.iter().any(|id| id == &entry.id),
            "inspected chain for `{}` missing self: {:?}",
            entry.id,
            inspected.extends_chain
        );
    }

    // 2. `emit_value` and `line-list` / `line_list` deserialize cleanly.
    let cfg_pack: RulePackV2 = toml::from_str(
        r#"
[[configs]]
id = "eslint-pkg-json"
files = ["package.json"]
extractor = "json"
paths = ["eslintConfig"]
emit = "tool-invocation"
emit_value = "eslint"

[[configs]]
id = "req-deps"
files = ["requirements*.txt"]
extractor = "line-list"
emit = "dependency"
scope = "optional"
normalize_import_separators = true

[[configs]]
id = "req-files"
files = ["file-list.txt"]
extractor = "line_list"
emit = "launched-file"
"#,
    )
    .unwrap();
    assert_eq!(cfg_pack.configs[0].emit_value.as_deref(), Some("eslint"));
    assert_eq!(cfg_pack.configs[1].extractor, ConfigExtractorKind::LineList);
    assert_eq!(
        cfg_pack.configs[1].scope,
        Some(kndo_model::DepScope::Optional)
    );
    assert!(cfg_pack.configs[1].normalize_import_separators);
    assert_eq!(cfg_pack.configs[2].extractor, ConfigExtractorKind::LineList);
    assert!(!cfg_pack.configs[2].normalize_import_separators);

    // 3. `kndo.toml` v2 parser accepts all v2 keys and rejects all legacy v1 & unknown keys.
    let v2_cfg = kndo::parse_project_config(
        r#"
auto_packs = false
disable_packs = ["vite"]
crap_threshold = 25.0

[pack]
extends = ["react"]

[overrides]
disable_checks = ["duplicate"]
"#,
    )
    .unwrap();
    assert!(!v2_cfg.auto_packs);
    assert_eq!(v2_cfg.disable_packs, vec!["vite"]);
    assert_eq!(v2_cfg.crap_threshold, Some(25.0));
    assert_eq!(v2_cfg.root.pack.extends.len(), 1);

    for legacy in [
        "presets = [\"react\"]\n",
        "auto_presets = false\n",
        "pack_files = [\"./p.toml\"]\n",
        "[[rules]]\nid = \"a\"\neffect = \"production-root\"\n[rules.trigger]\nmarker = \"M\"\n",
        "[checks]\ndisabled = [\"unused\"]\n",
        "unknown_top_level_key = true\n",
    ] {
        let err = kndo::parse_project_config(legacy).unwrap_err();
        assert!(
            err.contains("legacy") || err.contains("unknown"),
            "expected legacy/unknown rejection for `{legacy}`, got: {err}"
        );
    }

    // 4. `DetectPredicates` rejects unknown fields (e.g. `files` typo instead of `any_files`).
    let bad_detect = r#"
[pack]
id = "bad-detect"
detect = { files = ["package.json"] }
"#;
    let err = toml::from_str::<RulePackV2>(bad_detect).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("files") || msg.contains("untagged") || msg.contains("unknown"),
        "expected unknown field rejection on DetectPredicates, got: {msg}"
    );
}
