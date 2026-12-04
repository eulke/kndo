use kndo::analyze::CheckOptions;
use kndo::{
    CallMatcher, Check, DiskSource, FileRole, FixOptions, Kndo, MemorySource, PackMeta,
    PatternRule, RulePackV2, Severity, Workspace,
};
use smol_str::SmolStr;

fn file_role_of(ws: &Workspace, path: &str) -> Option<FileRole> {
    ws.graph()
        .files
        .iter()
        .find(|f| f.path.as_str() == path)
        .map(|f| f.ir.role)
}

#[test]
fn m4_ts_dts_jsx_in_js_autofix_and_cache_byte_identity() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("types")).unwrap();

    std::fs::write(
        root.join("package.json"),
        r#"{
  "name": "m4-ts-jsx",
  "version": "1.0.0",
  "main": "src/index.ts",
  "dependencies": {
    "react": "^19.0.0"
  }
}"#,
    )
    .unwrap();

    std::fs::write(
        root.join("types/global.d.ts"),
        br#"declare namespace AmbientNs {
  interface Config {
    mode: string;
  }
  function init(): void;
}

declare namespace OuterNs {
  namespace NestedNs {
    interface NestedConfig {
      enabled: boolean;
    }
  }
}

declare module "fastify" {
  interface FastifyRequest {
    tenantId?: string;
  }
}

namespace PrivateNs {
  interface Hidden {}
}
"#,
    )
    .unwrap();

    // `.js` file using JSX syntax + one genuinely dead helper to exercise `count_syntax_errors`
    // fallback grammar during autofix planning.
    std::fs::write(
        root.join("src/App.js"),
        br#"function deadJsxHelper() {
  return <span>dead</span>;
}

export function App({ title }) {
  return <div className="hero"><h1>{title}</h1></div>;
}
"#,
    )
    .unwrap();

    std::fs::write(
        root.join("src/index.ts"),
        br#"import { App } from './App';
export { App };
export function useAmbient(c: AmbientNs.Config, n: OuterNs.NestedNs.NestedConfig) {
  AmbientNs.init();
  return c.mode && n.enabled;
}
"#,
    )
    .unwrap();

    // Cold run (--no-cache)
    let ws_cold = Kndo::builder()
        .source(DiskSource::new(root).unwrap())
        .no_cache()
        .build()
        .unwrap();
    let cold_report = ws_cold.check(CheckOptions::default());
    let cold_json = serde_json::to_string_pretty(&cold_report).unwrap();

    // Warm cache run (populates then reads `.kndo/cache/ir-v1.bin`)
    let _ws_populate = Kndo::open(root).unwrap();
    let ws_warm = Kndo::open(root).unwrap();
    let warm_report = ws_warm.check(CheckOptions::default());
    let warm_json = serde_json::to_string_pretty(&warm_report).unwrap();

    assert_eq!(
        cold_json, warm_json,
        "warm disk cache JSON must be byte-identical to --no-cache for JSX-in-.js and .d.ts"
    );

    let unused: Vec<String> = cold_report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        !unused.iter().any(|s| s.contains("FastifyRequest")
            || s.contains("tenantId")
            || s.contains("NestedConfig")),
        "declare module augmentation and nested declare namespace must not trigger unused: {unused:?}"
    );
    let private_leaks: Vec<String> = cold_report
        .findings
        .iter()
        .filter(|f| f.check == Check::PrivateTypeLeak)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        private_leaks.is_empty(),
        "nested declare namespace must be Exported and not trigger private_type_leak: {private_leaks:?}"
    );
    assert!(
        unused.iter().any(|s| s == "src/App.js#deadJsxHelper"),
        "expected deadJsxHelper unused: {unused:?}"
    );
    assert!(
        !unused.iter().any(|s| s == "src/App.js#App"),
        "App must stay live: {unused:?}"
    );

    // Autofix dry-run must succeed cleanly on JSX-in-.js via `fallback_grammar_for` in `count_syntax_errors`.
    let fix_report = ws_cold.apply_fixes(&FixOptions::default(), true).unwrap();
    assert!(
        fix_report
            .applied
            .iter()
            .any(|f| f.title.contains("deadJsxHelper")),
        "expected safe autofix for deadJsxHelper in JSX-in-.js: {:?}",
        fix_report.applied
    );
    assert!(
        fix_report.skipped.is_empty(),
        "JSX-in-.js autofix must pass syntax guard with TSX fallback: {:?}",
        fix_report.skipped
    );
}

#[test]
fn m4_ts_callbacks_cjs_destructured_deprecated_umd_and_dist_fallback() {
    let mut umd_bundle = String::from(
        ";(function (global, factory) { typeof exports === 'object' && typeof module !== 'undefined' ? module.exports = factory() : typeof define === 'function' && define.amd ? define(factory) : global.moment = factory(); }(this, (function () {\n",
    );
    for i in 0..320 {
        umd_bundle.push_str(&format!("  var _m{i} = {i};\n"));
    }
    umd_bundle.push_str("  return {};\n})));\n");

    let mut deprecated_pack = RulePackV2 {
        pack: PackMeta {
            id: SmolStr::new("m4-deprecated-check"),
            ecosystem: Some(SmolStr::new("js")),
            ..PackMeta::default()
        },
        ..RulePackV2::default()
    };
    deprecated_pack.patterns.push(PatternRule {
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

    let ws = Kndo::builder()
        .source(MemorySource::from_entries([
            (
                "package.json",
                br#"{
  "name": "m4-web-precision",
  "version": "1.0.0",
  "bin": {
    "mycli": "bin/cli.js"
  },
  "main": "src/index.ts",
  "dependencies": {
    "react": "^19.0.0"
  }
}"#
                .as_slice(),
            ),
            ("bundles/moment.js", umd_bundle.as_bytes()),
            (
                "bin/cli.js",
                br#"#!/usr/bin/env node
const cli = require("../lib/cli");
(async function main() {
  process.exitCode = await cli.execute(process.argv);
})();
"#
                .as_slice(),
            ),
            (
                "lib/cli.js",
                br#"const cli = {
  async execute(argv) {
    return argv.length;
  },
  async deadMethod() {
    return 0;
  }
};
module.exports = cli;
"#
                .as_slice(),
            ),
            (
                "packages/core/src/helper.ts",
                br#"export function distResolved() {
  return 42;
}
"#
                .as_slice(),
            ),
            (
                "src/types.ts",
                br#"export interface BaseIssue {
  expected: string;
  input: string;
}
export type ErrorMessage<TIssue extends BaseIssue> = ((issue: TIssue) => string) | string;
export interface Language {
  schema?: ErrorMessage<BaseIssue>;
  specific?: {
    base64?: ErrorMessage<BaseIssue>;
  };
}
export interface User {
  email: string;
}
export interface SecretRet {
  secretField: string;
}
export interface OtherRet {
  secretField: string;
}
export function invokeZero(cb: () => SecretRet): void {
  void cb;
}
export function register(cb: (u: User) => void): void {
  void cb;
}
"#
                .as_slice(),
            ),
            (
                "src/i18n.ts",
                br#"import type { Language } from './types';
export const ar: Language = {
  schema: (issue) => issue.expected,
  specific: {
    base64: (issue) => issue.input,
  },
};
"#
                .as_slice(),
            ),
            (
                "src/exports_src.ts",
                br#"export function makeExports() {
  return { loadable: () => 1 };
}
export function makeAuth() {
  return { handlers: { GET: () => "ok", POST: () => "ok" } };
}
"#
                .as_slice(),
            ),
            (
                "src/loadable_entry.ts",
                br#"import { makeExports } from './exports_src';
const { loadable } = makeExports();
export default loadable;
"#
                .as_slice(),
            ),
            (
                "src/auth_entry.ts",
                br#"import { makeAuth } from './exports_src';
export const { handlers: { GET, POST } } = makeAuth();
"#
                .as_slice(),
            ),
            (
                "src/deprecated_api.ts",
                br#"/**
 * @deprecated Use newApi instead
 */
export function oldApi(): number {
  return 1;
}
"#
                .as_slice(),
            ),
            (
                "src/index.ts",
                br#"import * as React from 'react';
import loadable from './loadable_entry';
import { GET, POST } from './auth_entry';
import { ar } from './i18n';
import { invokeZero, register } from './types';
export type { Language } from './types';
import { oldApi } from './deprecated_api';
import { distResolved } from '../packages/core/dist/helper.js';

export interface PanelProps {
  label: string;
}

export const Panel = React.forwardRef<HTMLDivElement, PanelProps>((props, _ref) => {
  return <div>{props.label}</div>;
});

export function main() {
  register((user) => user.email);
  invokeZero(((_a: unknown, b: any) => b.secretField) as any);
  void ar;
  void loadable();
  void GET();
  void POST();
  void oldApi();
  void distResolved();
  return <Panel label="hi" />;
}
"#
                .as_slice(),
            ),
            (
                "website/worker/docs.ts",
                br#"export function deadWorkerRoute() { return 1; }
"#
                .as_slice(),
            ),
            (
                "docs/guide/snippet.ts",
                br#"export function docSnippet() { return 1; }
"#
                .as_slice(),
            ),
        ]))
        .with_rule_pack_v2(deprecated_pack)
        .build()
        .unwrap();

    // UMD bundle is Generated; CLI IIFE is Production; worker/docs.ts is Production while docs/guide/snippet.ts is Docs.
    assert_eq!(
        file_role_of(&ws, "bundles/moment.js"),
        Some(FileRole::Generated)
    );
    assert_eq!(file_role_of(&ws, "bin/cli.js"), Some(FileRole::Production));
    assert_eq!(
        file_role_of(&ws, "website/worker/docs.ts"),
        Some(FileRole::Production)
    );
    assert_eq!(
        file_role_of(&ws, "docs/guide/snippet.ts"),
        Some(FileRole::Docs)
    );

    let rep = ws.check(CheckOptions::default());
    let unused: Vec<String> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();

    for expected_live in [
        "lib/cli.js#cli.execute",
        "src/types.ts#BaseIssue.expected",
        "src/types.ts#BaseIssue.input",
        "src/types.ts#User.email",
        "src/types.ts#Language.schema",
        "src/types.ts#Language.specific",
        "packages/core/src/helper.ts#distResolved",
        "src/loadable_entry.ts#loadable",
        "src/auth_entry.ts#GET",
        "src/auth_entry.ts#POST",
        "src/index.ts#PanelProps",
    ] {
        assert!(
            !unused.iter().any(|s| s == expected_live),
            "`{expected_live}` must stay live; unused={unused:?}"
        );
    }
    assert!(
        unused
            .iter()
            .any(|s| s == "src/types.ts#SecretRet.secretField"),
        "0-arg () => SecretRet callback must not bind 2nd param to SecretRet: {unused:?}"
    );
    assert!(
        unused.iter().any(|s| s == "lib/cli.js#cli.deadMethod"),
        "unreferenced CJS object method must be flagged unused: {unused:?}"
    );
    assert!(
        unused
            .iter()
            .any(|s| s == "website/worker/docs.ts" || s == "website/worker/docs.ts#deadWorkerRoute"),
        "website/worker/docs.ts is Production and must be flagged unused: {unused:?}"
    );
    assert!(
        !unused.iter().any(|s| s.contains("docSnippet")),
        "docs/guide/snippet.ts is Docs role and must not trigger unused: {unused:?}"
    );
    assert!(
        rep.findings.iter().any(|f| {
            f.check == Check::Pattern
                && f.rule_id.as_deref() == Some("no-deprecated-calls")
                && f.subject.render().contains("src/index.ts")
        }),
        "calling JSDoc @deprecated symbol must trigger Block B Pattern finding: {:?}",
        rep.findings
    );
}

#[test]
fn m4_css_tailwind_v4_html_dokka_go_template_and_thymeleaf() {
    let min_css = format!(".a{{color:red;{} }}\n", "/*x*/".repeat(250));
    let ws = Kndo::from_memory([
        (
            "package.json",
            br#"{
  "name": "m4-css-html",
  "version": "1.0.0",
  "main": "src/index.html",
  "dependencies": {
    "tailwindcss": "^4.0.0",
    "tailwindcss-animate": "^1.0.7"
  }
}"#
            .as_slice(),
        ),
        ("assets/animate.min.css", min_css.as_bytes()),
        (
            "src/globals.css",
            br#"@import "tailwindcss";
@plugin "tailwindcss-animate";
@source "../src";
@custom-variant dark (&:is(.dark *));
@utility tab-4 {
  tab-size: 4;
}
@theme inline {
  --color-brand: #123456;
}
.bg-pixel { background: url(1x1.jpg); }
.missing-root { background: url('/img/missing.png'); }
"#,
        ),
        (
            "src/index.html",
            br#"<!doctype html>
<html>
<head>
  <link rel="stylesheet" href="./globals.css"/>
</head>
<body class="bg-pixel"></body>
</html>"#,
        ),
        (
            "javadoc/api.html",
            br#"<!doctype html>
<html><head><meta name="generator" content="Javadoc/17"></head><body>doc</body></html>"#,
        ),
        (
            "docs/api/scripts/sourceset_dependencies.js",
            b"var deps = [];\n".as_slice(),
        ),
        (
            "docs/api/pkg/index.html",
            b"<html><body>Dokka page</body></html>".as_slice(),
        ),
        (
            "testdata/caddy_home.html",
            br#"<!doctype html><html><head><link rel="stylesheet" href="/missing/fixture.css"/></head><body>fixture</body></html>"#.as_slice(),
        ),
    ])
    .unwrap();

    assert_eq!(
        file_role_of(&ws, "assets/animate.min.css"),
        Some(FileRole::Generated)
    );
    assert_eq!(
        file_role_of(&ws, "javadoc/api.html"),
        Some(FileRole::Generated)
    );
    assert_eq!(
        file_role_of(&ws, "docs/api/pkg/index.html"),
        Some(FileRole::Generated)
    );
    assert_eq!(
        file_role_of(&ws, "testdata/caddy_home.html"),
        Some(FileRole::Fixture)
    );

    let rep = ws.check(CheckOptions::default());
    let html_unresolved: Vec<String> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::UnresolvedImport)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        !html_unresolved
            .iter()
            .any(|s| s.contains("testdata/caddy_home.html")),
        "Fixture HTML in testdata/ must not emit unresolved-import: {html_unresolved:?}"
    );
    let undeclared: Vec<String> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::UndeclaredDependency)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        !undeclared
            .iter()
            .any(|s| s.is_empty() || s.contains("\"\"")),
        "root-relative CSS url('/img/missing.png') must never emit ExternalPackage(\"\"): {undeclared:?}"
    );
    let unused_deps: Vec<String> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::UnusedDependency)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        !unused_deps
            .iter()
            .any(|d| d.contains("tailwindcss-animate")),
        "tailwindcss-animate via @plugin must be credited: {unused_deps:?}"
    );
    let unused: Vec<String> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        !unused.iter().any(|s| s.contains("--color-brand")),
        "Tailwind @theme custom property must stay live: {unused:?}"
    );

    // Go + html/template workspace
    let go_ws = Kndo::from_memory([
        ("go.mod", b"module example.com/tpl\n\ngo 1.22\n".as_slice()),
        (
            "server/browse.go",
            br#"package server

type Browse struct{}

func (b Browse) RenderItem(name string) string {
	return name
}

func (b Browse) unusedGoMethod() string {
	return "dead"
}

func NewBrowse() Browse {
	return Browse{}
}
"#
            .as_slice(),
        ),
        (
            "main.go",
            br#"package main

import "example.com/tpl/server"

func main() {
	_ = server.NewBrowse()
}
"#
            .as_slice(),
        ),
        (
            "server/index.html",
            br#"<html><body>
{{- if .IsDir}}
  <span>{{ .RenderItem "hi" }}</span>
{{- end}}
</body></html>"#,
        ),
    ])
    .unwrap();
    let go_rep = go_ws.check(CheckOptions::default());
    let go_unused: Vec<String> = go_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    let render_callers = go_ws
        .used_by("server/browse.go#Browse.RenderItem")
        .expect("Browse.RenderItem symbol");
    assert!(
        render_callers
            .iter()
            .any(|e| e.from.starts_with("server/index.html")),
        "expected server/index.html to resolve to Browse.RenderItem, got {render_callers:?}"
    );
    assert!(
        go_unused.iter().any(|s| s.contains("unusedGoMethod")),
        "Unused Go method must still be flagged: {go_unused:?}"
    );

    // Thymeleaf Spring Boot workspace
    let th_ws = Kndo::from_memory([
        (
            "src/main/resources/static/resources/css/app.css",
            b".hero-card { color: navy; }\n".as_slice(),
        ),
        (
            "src/main/resources/templates/fragments/layout.html",
            br#"<html><body><div th:fragment="layout">Header</div></body></html>"#,
        ),
        (
            "src/main/resources/templates/index.html",
            br#"<html th:replace="~{fragments/layout :: layout}">
<head>
  <link rel="stylesheet" th:href="@{/webjars/bootstrap/bootstrap.min.css}"/>
  <link rel="stylesheet" th:href="@{/resources/css/app.css}"/>
</head>
<body>
  <div class="hero-card">Welcome</div>
</body>
</html>"#,
        ),
    ])
    .unwrap();
    let th_rep = th_ws.check(CheckOptions::default());
    let th_unused: Vec<String> = th_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        !th_unused.iter().any(|s| s.contains("fragments/layout.html")
            || s.contains("app.css")
            || s.contains("hero-card")),
        "Thymeleaf layout template and static CSS must stay live: {th_unused:?}"
    );
    let unresolved: Vec<String> = th_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::UnresolvedImport)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        !unresolved.iter().any(|s| s.contains("webjars")),
        "/webjars/ must not produce unresolved-import: {unresolved:?}"
    );
    let idx_file = th_ws
        .graph()
        .files
        .iter()
        .find(|f| f.path.as_str() == "src/main/resources/templates/index.html")
        .unwrap();
    let webjars_res = idx_file
        .ir
        .imports
        .iter()
        .zip(&idx_file.import_resolutions)
        .find(|(imp, _)| imp.specifier.contains("webjars"))
        .map(|(_, res)| res);
    assert_eq!(
        webjars_res,
        Some(&kndo::ImportResolution::Stdlib),
        "webjars import must resolve to Stdlib via webjars.toml"
    );
}

#[test]
fn m4_python_submod_init_fallback_optional_unpack_isinstance_and_strawberry() {
    let ws = Kndo::from_memory([
        (
            "pyproject.toml",
            br#"[project]
name = "m4py"
version = "0.1.0"
dependencies = ["strawberry-graphql", "declared-opt"]

[project.scripts]
m4py = "m4py.cli:main"
"#
            .as_slice(),
        ),
        (
            "m4py/__init__.py",
            br#"from . import submod2

def init_helper() -> str:
    return "from_init"

def dead_in_init() -> int:
    return 0
"#
            .as_slice(),
        ),
        (
            "m4py/submod.py",
            br#"def sub_fn() -> int:
    return 7
"#
            .as_slice(),
        ),
        (
            "m4py/submod2.py",
            br#"def sub2_fn() -> int:
    return 99
"#
            .as_slice(),
        ),
        (
            "m4py/models.py",
            br#"from dataclasses import dataclass
from typing import TypedDict, Unpack
import importlib.abc
import strawberry

@dataclass
class AppConfig:
    host: str
    port: int

@strawberry.schema_directive(locations=[])
class Cost:
    minimum_version: str

class Opts(TypedDict):
    timeout: int

def configure(**kwargs: Unpack[Opts]) -> None:
    _ = kwargs

class Animal:
    pass

class Dog(Animal):
    def bark(self) -> str:
        return "woof"

class Cat(Animal):
    def meow(self) -> str:
        return "meow"

def handle_animal(pet: Animal) -> str:
    if isinstance(pet, Dog):
        return pet.bark()
    if not isinstance(pet, Cat):
        return ""
    return pet.meow()

class CustomLoader(importlib.abc.Loader):
    def create_module(self, spec):
        return None
    def exec_module(self, module):
        pass
    def _repr_mimebundle_(self):
        return {}
"#,
        ),
        (
            "m4py/cli.py",
            br#"try:
    import declared_opt
except ImportError:
    declared_opt = None

try:
    import undeclared_opt
except ImportError:
    undeclared_opt = None

from m4py import submod
from m4py import submod2
from m4py import init_helper as ih
from m4py.models import AppConfig, CustomLoader, Dog, configure, handle_animal

def main() -> None:
    _ = (declared_opt, undeclared_opt)
    _ = submod.sub_fn()
    _ = submod2.sub2_fn()
    _ = ih()
    cfg = AppConfig(host="localhost", port=8080)
    configure(timeout=cfg.port)
    _ = handle_animal(Dog())
    _ = CustomLoader()
"#,
        ),
    ])
    .unwrap();

    let rep = ws.check(CheckOptions::default());
    let unused_deps: Vec<String> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::UnusedDependency)
        .map(|f| f.subject.render())
        .collect();
    let undeclared_deps: Vec<String> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::UndeclaredDependency)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        !unused_deps.iter().any(|d| d.contains("declared-opt")),
        "declared optional import inside try/except ImportError must keep dep used: {unused_deps:?}"
    );
    assert!(
        !undeclared_deps.iter().any(|d| d.contains("undeclared_opt")),
        "undeclared optional import inside try/except ImportError must not trigger undeclared-dependency: {undeclared_deps:?}"
    );

    let unused: Vec<String> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    for live in [
        "m4py/submod.py#sub_fn",
        "m4py/submod2.py#sub2_fn",
        "m4py/__init__.py#init_helper",
        "m4py/models.py#AppConfig.host",
        "m4py/models.py#Cost.minimum_version",
        "m4py/models.py#Opts",
        "m4py/models.py#Dog.bark",
        "m4py/models.py#Cat.meow",
        "m4py/models.py#CustomLoader.create_module",
        "m4py/models.py#CustomLoader.exec_module",
        "m4py/models.py#CustomLoader._repr_mimebundle_",
    ] {
        assert!(
            !unused.iter().any(|s| s == live),
            "`{live}` must stay live; unused={unused:?}"
        );
    }
    assert!(
        unused.iter().any(|s| s == "m4py/__init__.py#dead_in_init"),
        "unimported symbol in __init__.py must remain unused: {unused:?}"
    );
}

#[test]
fn m4_cjs_anonymous_module_exports_lazy_loader_avoids_test_only_regression() {
    let ws = Kndo::from_memory([
        (
            "package.json",
            br#"{
  "name": "cjs-lazy-rules",
  "version": "1.0.0",
  "main": "index.js"
}"#
            .as_slice(),
        ),
        (
            "rule.js",
            br#"function sharedHelper() {
  return 1;
}

module.exports = {
  meta: {},
  create(context) {
    function helper() {
      return sharedHelper();
    }
    return { fn: helper, ctx: context };
  }
};
"#
            .as_slice(),
        ),
        (
            "index.js",
            br#"const map = { r: () => require("./rule") };
module.exports = map;
"#
            .as_slice(),
        ),
        (
            "tests/rule.test.js",
            br#"const rule = require("../rule");
function run(r) {
  return r;
}
run(rule);
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let rep = ws.check(CheckOptions::default());
    assert!(
        rep.findings.is_empty(),
        "anonymous `module.exports = {{ create() {{}} }}` loaded via SideEffect lazy-loader in prod and passed bare in tests must emit zero findings: {:?}",
        rep.findings
    );
}

#[test]
fn m6_js_html_css_packs_reexports_and_python_requirements_getattr() {
    // 1. JS/TS + HTML + CSS M6 fixes:
    //    - `js/` entry mapping + `export default importedFn` Reexport + dynamic `require('./locales/' + n)` Glob
    //    - `mocha`/`chai`/`sinon`/`qunit`/`browser-dom` packs + non-class test `this` + QUnit `assert`
    //    - HTML unbuilt `dist/app-min.css` fallback + `Include`-only `FlatGlobal` CSS liveness
    let js_ws = Kndo::from_memory([
        (
            "package.json",
            br#"{
  "name": "m6-web-lib",
  "version": "1.0.0",
  "main": "dist/index.js",
  "types": "dist/index.d.ts",
  "scripts": {
    "test": "mocha test/ && qunit"
  },
  "devDependencies": {
    "mocha": "^10.0.0",
    "chai": "^4.3.0",
    "sinon": "^17.0.0",
    "qunit": "^2.20.0"
  }
}"#
            .as_slice(),
        ),
        (
            "js/helper.js",
            b"export function greet() { return 'hi'; }\n".as_slice(),
        ),
        (
            "js/locales/en.js",
            b"export default { ok: true };\n".as_slice(),
        ),
        (
            "js/locale-loader.js",
            b"export function loadLocale(name) { return require('./locales/' + name); }\n"
                .as_slice(),
        ),
        (
            "js/index.js",
            br#"import { greet } from "./helper";
export { loadLocale } from "./locale-loader";
export default greet;
"#
            .as_slice(),
        ),
        (
            "js/index.d.ts",
            b"export interface PublicOpts { autoplay: boolean; }\n".as_slice(),
        ),
        ("styles/app.css", b".banner { color: teal; }\n".as_slice()),
        (
            "index.html",
            br#"<html>
<head><link rel="stylesheet" href="dist/app-min.css"></head>
<body><div class="banner">Hi</div></body>
</html>"#
                .as_slice(),
        ),
        (
            "test/suite.spec.js",
            br#"import { expect } from "chai";
import greet from "../js/index";
describe("suite", function () {
  this.timeout(2000);
  it("works", function () {
    const clock = sinon.useFakeTimers();
    const el = document.querySelector(".banner");
    expect(greet()).to.equal("hi");
    clock.restore();
    return el;
  });
});
QUnit.test("qunit", function (assert) {
  assert.ok(true);
});
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let js_rep = js_ws.check(CheckOptions::default());
    let js_issues: Vec<_> = js_rep
        .findings
        .iter()
        .filter(|f| {
            matches!(
                f.check,
                Check::Unused | Check::UnresolvedImport | Check::UnusedDependency
            )
        })
        .collect();
    assert!(
        js_issues.is_empty(),
        "JS/HTML/CSS M6 fixes must resolve js/ entry, dynamic Glob, export default Reexport, mocha/chai/sinon/qunit/DOM, and unbuilt CSS fallback cleanly: {js_issues:?}"
    );

    // 2. Python M6 fixes:
    //    - `requirements/dev.txt` gets `DepScope::Optional` (no `unused-dependency` spike)
    //    - single-underscore `_attr` class attributes get `Visibility::Unit` (accessible across files)
    //    - `getattr(self, f"visit_{kind}")` dynamic dispatch keeps `visit_literal` alive
    let py_ws = Kndo::from_memory([
        (
            "pyproject.toml",
            br#"[project]
name = "m6py"
version = "0.1.0"
dependencies = []
[project.scripts]
m6py = "m6py.visitor:run"
"#
            .as_slice(),
        ),
        (
            "requirements/dev.txt",
            b"pytest>=8.0\nmypy>=1.8\n".as_slice(),
        ),
        (
            "m6py/visitor.py",
            br#"class NodeVisitor:
    _internal_flag = True

    def dispatch(self, kind: str) -> str:
        fn = getattr(self, f"visit_{kind}")
        return fn()

    def visit_literal(self) -> str:
        return "lit"

def run() -> str:
    return NodeVisitor().dispatch("literal")
"#
            .as_slice(),
        ),
        (
            "m6py/consumer.py",
            br#"from .visitor import NodeVisitor

def check_flag() -> bool:
    return NodeVisitor._internal_flag
"#
            .as_slice(),
        ),
    ])
    .unwrap();
    let py_rep = py_ws.check(CheckOptions::default());
    let py_unused_deps: Vec<_> = py_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::UnusedDependency)
        .collect();
    assert!(
        py_unused_deps.is_empty(),
        "requirements/dev.txt with scope = optional must not emit unused-dependency: {py_unused_deps:?}"
    );
    let py_unused_visit: Vec<_> = py_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused && f.subject.render().contains("visit_literal"))
        .collect();
    assert!(
        py_unused_visit.is_empty(),
        "getattr(..., f\"visit_{{...}}\") must keep `visit_literal` alive: {py_unused_visit:?}"
    );
}
