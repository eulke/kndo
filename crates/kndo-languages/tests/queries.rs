use kndo_languages::{
    css::CssLanguage, go::GoLanguage, html::HtmlLanguage, java::JavaLanguage,
    kotlin::KotlinLanguage, manifests, python::PythonLanguage, rust::RustLanguage,
    swift::SwiftLanguage, ts::TypeScriptLanguage,
};
use kndo_model::{ImportShape, ProjectPath, Receiver, SymbolKind, TypeExprKind, Visibility};
use kndo_syntax::{Language, ManifestReader, extract_file};

#[test]
fn go_queries_compile_and_extract_scopes_and_receivers() {
    let lang = GoLanguage::new();
    let src = br#"
package app

import "fmt"

type User struct {
    Name string
}

func NewUser(name string) *User {
    return &User{Name: name}
}

func (u *User) Greet() string {
    return u.Name
}

func helper() {}

func Run() {
    helper := 42
    fmt.Println(helper)
    u := NewUser("ana")
    _ = u.Greet()
}
"#;
    let ir = extract_file(&lang, &ProjectPath::new("app/main.go"), src).unwrap();

    // `helper := 42; fmt.Println(helper)` MUST discard local `helper` and NOT emit a ref to `func helper`!
    assert!(
        ir.locals_discarded >= 2,
        "expected locals discarded, got {}",
        ir.locals_discarded
    );
    let helper_refs: Vec<_> = ir
        .references
        .iter()
        .filter(|r| r.name == "helper")
        .collect();
    assert!(
        helper_refs.is_empty(),
        "local variable shadowed helper() must not emit ref: {helper_refs:?}"
    );

    // `u.Greet()` must carry a structured ValueOf receiver pointing to `NewUser`!
    let greet_ref = ir
        .references
        .iter()
        .find(|r| r.name == "Greet")
        .expect("Greet ref");
    assert!(
        matches!(greet_ref.receiver, Receiver::ValueOf(_)),
        "expected ValueOf receiver for u.Greet(), got {:?}",
        greet_ref.receiver
    );

    // `fmt.Println(...)` must carry Receiver::Namespace(0)!
    let println_ref = ir
        .references
        .iter()
        .find(|r| r.name == "Println")
        .expect("Println ref");
    assert!(
        matches!(println_ref.receiver, Receiver::Namespace(_)),
        "expected Namespace receiver for fmt.Println, got {:?}",
        println_ref.receiver
    );

    // Method `Greet` must be declared with owner_type `User`!
    let greet_sym = ir
        .symbols
        .iter()
        .find(|s| s.name == "Greet")
        .expect("Greet symbol");
    assert_eq!(greet_sym.kind, SymbolKind::Method);
    assert_eq!(
        greet_sym.owner_type.as_ref().map(|t| t.name.as_str()),
        Some("User")
    );
}

#[test]
fn ts_and_tsx_queries_compile_and_extract_scopes_and_receivers() {
    let lang = TypeScriptLanguage::new();
    let src = br#"
import { Client } from './client';

export class Service {
    private client: Client;
    constructor(c: Client) {
        this.client = c;
    }
    run(): void {
        const secret = 123;
        console.log(secret);
        this.client.send();
        const fresh = new Client();
        fresh.close();
    }
}

function secret() {}
"#;
    let ir = extract_file(&lang, &ProjectPath::new("src/service.ts"), src).unwrap();

    // Local `secret` must not emit a reference to `function secret()`!
    let secret_refs: Vec<_> = ir
        .references
        .iter()
        .filter(|r| r.name == "secret")
        .collect();
    assert!(
        secret_refs.is_empty(),
        "local `secret` must not reference dead function: {secret_refs:?}"
    );

    // `fresh.close()` must carry Receiver::Type(Client) from `new Client()`!
    let close_ref = ir
        .references
        .iter()
        .find(|r| r.name == "close")
        .expect("close ref");
    assert!(
        matches!(&close_ref.receiver, Receiver::Type(t) if t.name == "Client"),
        "expected Type(Client) receiver for fresh.close(), got {:?}",
        close_ref.receiver
    );

    // `this.client.send()` must chain via ValueOf!
    let send_ref = ir
        .references
        .iter()
        .find(|r| r.name == "send")
        .expect("send ref");
    assert!(
        matches!(send_ref.receiver, Receiver::ValueOf(_)),
        "expected ValueOf receiver for this.client.send(), got {:?}",
        send_ref.receiver
    );

    // Verify TSX grammar compiles and parses JSX cleanly too.
    let tsx = br#"export function App() { return <div>hello</div>; }"#;
    let tsx_ir = extract_file(&lang, &ProjectPath::new("src/App.tsx"), tsx).unwrap();
    assert!(tsx_ir.symbols.iter().any(|s| s.name == "App"));
}

#[test]
fn manifests_parse_go_and_npm() {
    let go = manifests::go::GoManifestReader;
    let go_mod =
        b"module github.com/acme/demo\n\nrequire (\n\tgithub.com/gin-gonic/gin v1.10.0\n)\n";
    let md = go.parse(&ProjectPath::new("go.mod"), go_mod);
    assert_eq!(md.units.len(), 1);
    assert_eq!(
        md.units[0].module_path.as_deref(),
        Some("github.com/acme/demo")
    );
    assert_eq!(md.units[0].dependencies.len(), 1);

    let npm = manifests::npm::NpmManifestReader;
    let pkg = br#"{"name":"@acme/web","private":true,"main":"src/index.ts","dependencies":{"react":"^18.0.0"}}"#;
    let md = npm.parse(&ProjectPath::new("package.json"), pkg);
    assert_eq!(md.units.len(), 1);
    assert!(!md.units[0].surface.is_published());
    assert_eq!(md.units[0].dependencies.len(), 1);

    let tsconfig = br#"// comment
    { "compilerOptions": { "baseUrl": ".", "paths": { "@/*": ["src/*"], } } }"#;
    let md2 = npm.parse(&ProjectPath::new("tsconfig.json"), tsconfig);
    assert_eq!(md2.path_aliases.len(), 1);
    assert_eq!(md2.path_aliases[0].prefix.as_str(), "@/*");

    let cargo = manifests::cargo::CargoManifestReader;
    let cargo_toml = br#"
[package]
name = "demo-cli"
publish = false

[dependencies]
serde-json = "1"
local-lib = { path = "../local-lib" }
"#;
    let md3 = cargo.parse(&ProjectPath::new("Cargo.toml"), cargo_toml);
    assert_eq!(md3.units.len(), 1);
    assert!(!md3.units[0].surface.is_published());
    assert_eq!(md3.units[0].dependencies.len(), 2);
}

#[test]
fn rust_queries_compile_and_extract_scopes_methods_and_receivers() {
    let lang = RustLanguage::new();
    let src = br#"
mod client;
use crate::client::Client;

pub struct Runner {
    client: Client,
}

impl Runner {
    pub fn run(&self) {
        let helper = 99;
        println!("{}", helper);
        self.client.send();
        let fresh = Client::new();
        fresh.close();
    }
}

fn helper() {}
"#;
    let ir = extract_file(&lang, &ProjectPath::new("src/lib.rs"), src).unwrap();

    // Local `helper` must be discarded and NOT reference dead `fn helper()`.
    let helper_refs: Vec<_> = ir
        .references
        .iter()
        .filter(|r| r.name == "helper")
        .collect();
    assert!(
        helper_refs.is_empty(),
        "local `helper` shadowed dead fn: {helper_refs:?}"
    );

    // `Runner::run` must be a Method with owner_type `Runner`.
    let run_sym = ir
        .symbols
        .iter()
        .find(|s| s.name == "run")
        .expect("run symbol");
    assert_eq!(run_sym.kind, SymbolKind::Method);
    assert_eq!(
        run_sym.owner_type.as_ref().map(|t| t.name.as_str()),
        Some("Runner")
    );

    // `fresh.close()` must chain via ValueOf to `Client::new()`.
    let close_ref = ir
        .references
        .iter()
        .find(|r| r.name == "close")
        .expect("close ref");
    assert!(
        matches!(close_ref.receiver, Receiver::ValueOf(_)),
        "expected ValueOf receiver for fresh.close(), got {:?}",
        close_ref.receiver
    );

    // `mod client;` must produce a Mount import.
    assert!(ir.imports.iter().any(|i| i.specifier == "mod:client"));
}

#[test]
fn java_and_kotlin_queries_compile_and_extract() {
    let java = JavaLanguage::new();
    let j_src = br#"
package com.acme;

import com.acme.Client;

public class Service {
    private Client client;
    public void run() {
        int helper = 7;
        System.out.println(helper);
        this.client.send();
        Client fresh = new Client();
        fresh.close();
    }
    private void helper() {}
}
"#;
    let jir = extract_file(
        &java,
        &ProjectPath::new("src/main/java/com/acme/Service.java"),
        j_src,
    )
    .unwrap();
    assert!(jir.references.iter().all(|r| r.name != "helper"));
    let close_ref = jir
        .references
        .iter()
        .find(|r| r.name == "close")
        .expect("close ref");
    assert!(matches!(&close_ref.receiver, Receiver::Type(t) if t.name == "Client"));

    let kt = KotlinLanguage::new();
    let k_src = br#"
package com.acme

class Repo(val name: String) {
    fun fetch(): String {
        val secret = 1
        println(secret)
        return this.name
    }
    private fun secret() {}
}
"#;
    let kir = extract_file(
        &kt,
        &ProjectPath::new("src/main/kotlin/com/acme/Repo.kt"),
        k_src,
    )
    .unwrap();
    assert!(kir.references.iter().all(|r| r.name != "secret"));
    assert!(
        kir.symbols
            .iter()
            .any(|s| s.name == "fetch" && s.kind == SymbolKind::Method)
    );

    let jvm = manifests::jvm::JvmManifestReader;
    let pom = br#"<project><groupId>com.acme</groupId><artifactId>app</artifactId>
<dependencies><dependency><groupId>org.slf4j</groupId><artifactId>slf4j-api</artifactId><version>2.0.0</version></dependency></dependencies></project>"#;
    let md = jvm.parse(&ProjectPath::new("pom.xml"), pom);
    assert_eq!(md.units.len(), 1);
    assert_eq!(md.units[0].dependencies.len(), 1);
}

#[test]
fn python_queries_compile_and_extract() {
    let py = PythonLanguage::new();
    let src = br#"
from .client import Client

class Service:
    def run(self, client: Client) -> None:
        helper = 42
        print(helper, timeout=10)
        client.send()

    def _dead_method(self) -> None:
        pass

def helper() -> None:
    pass
"#;
    let ir = extract_file(&py, &ProjectPath::new("src/app/service.py"), src).unwrap();
    // Local `helper` shadows module function `helper` and kwarg `timeout` is not a ref.
    assert!(ir.references.iter().all(|r| r.name != "helper"));
    assert!(ir.references.iter().all(|r| r.name != "timeout"));

    // `client.send()` must carry Receiver::Type(Client) from typed parameter!
    let send_ref = ir
        .references
        .iter()
        .find(|r| r.name == "send")
        .expect("send ref");
    assert!(
        matches!(&send_ref.receiver, Receiver::Type(t) if t.name == "Client"),
        "expected Receiver::Type(Client), got {:?}",
        send_ref.receiver
    );

    let reader = manifests::python::PythonManifestReader;
    let pyproject = br#"
[build-system]
requires = ["hatchling"]

[project]
name = "demo"
dependencies = ["werkzeug>=3.1", "pydantic-settings>=2.0"]
"#;
    let md = reader.parse(&ProjectPath::new("pyproject.toml"), pyproject);
    assert_eq!(md.units.len(), 1);
    assert_eq!(md.units[0].dependencies.len(), 2);
    assert!(md.units[0].dependencies[1].matches_import("pydantic_settings", Some('.')));
}

#[test]
fn python_fstring_shim_builtins_and_supplemental_manifest() {
    use kndo_model::ImportShape;
    use kndo_syntax::Language;

    let py = PythonLanguage::new();
    assert!(py.extractor_version() >= 4);
    assert!(py.is_stdlib("_typeshed"));
    assert!(py.is_universal_member("__dict__"));
    assert!(py.is_universal_member("__name__"));
    assert!(!py.syntax_profile().pruned_ref_kinds.contains(&"string"));
    assert!(
        py.syntax_profile()
            .pruned_ref_kinds
            .contains(&"string_content")
    );

    let fstr_src = br#"def greet(name: str) -> str:
    return f"hello {format_name(name)}"
"#;
    let ir = extract_file(&py, &ProjectPath::new("app.py"), fstr_src).unwrap();
    assert!(
        ir.references.iter().any(|r| r.name == "format_name"),
        "f-string interpolation ref must not be pruned: {:?}",
        ir.references
    );

    let shim_src = b"from starlette.testclient import TestClient as TestClient\n";
    let shim_ir = extract_file(&py, &ProjectPath::new("fastapi/testclient.py"), shim_src).unwrap();
    assert!(
        shim_ir
            .imports
            .iter()
            .any(|i| matches!(&i.shape, ImportShape::Reexport(bs) if bs.iter().any(|b| b.local == "TestClient"))),
        "non-__init__.py explicit `X as X` shim must synthesize Reexport: {:?}",
        shim_ir.imports
    );

    let reader = manifests::python::PythonManifestReader;
    assert!(!reader.claims(&ProjectPath::new("requirements.txt")));
    let pip_pack = kndo_languages::rule_packs::by_id("pip-requirements")
        .expect("pip-requirements built-in pack");
    assert!(pip_pack.configs.iter().any(|c| {
        c.extractor == kndo_model::ConfigExtractorKind::LineList
            && c.emit == kndo_model::ConfigEmitKind::Dependency
    }));

    let pyproj = br#"[project]
name = "demo"
version = "0.1.0"
dependencies = [
    "python-multipart",
    "pydantic-settings",
    "strawberry-graphql",
    "types-requests",
]
"#;
    let proj_md = reader.parse(&ProjectPath::new("pyproject.toml"), pyproj);
    assert_eq!(proj_md.units.len(), 1);
    assert_eq!(proj_md.units[0].role, kndo_model::ManifestRole::Primary);
    let deps = &proj_md.units[0].dependencies;
    for (pkg, expected_imp) in [
        ("python-multipart", "python_multipart"),
        ("pydantic-settings", "pydantic_settings"),
        ("strawberry-graphql", "strawberry_graphql"),
    ] {
        assert!(
            deps.iter()
                .any(|d| d.name == pkg && d.matches_import(expected_imp, Some('.'))),
            "expected `{pkg}` to match PEP 503 `{expected_imp}` in {deps:?}"
        );
    }
    assert!(
        deps.iter()
            .any(|d| d.name == "types-requests" && d.scope == kndo_model::DepScope::Ambient)
    );
    let pypi_pack =
        kndo_languages::rule_packs::by_id("pypi-aliases").expect("pypi-aliases built-in pack");
    assert!(
        pypi_pack
            .implied_deps
            .iter()
            .any(|r| r.implies.iter().any(|i| i == "PIL"))
    );
}

#[test]
fn swift_queries_compile_and_extract() {
    let swift = SwiftLanguage::new();
    let src = br#"
import Foundation

public struct Client {
    public let baseURL: String
    public func send(to path: String) -> String {
        let helper = 42
        print(helper)
        return self.baseURL
    }
    private func helper() {}
}

extension Client {
    public func ping() -> String {
        return self.send(to: "/ping")
    }
}
"#;
    let ir = extract_file(&swift, &ProjectPath::new("Sources/Net/Client.swift"), src).unwrap();
    // Local `helper` shadows private method `helper` and label `to:` is excluded from refs.
    assert!(ir.references.iter().all(|r| r.name != "helper"));
    assert!(ir.references.iter().all(|r| r.name != "to"));

    // Extension method `ping` has owner_type `Client`.
    let ping = ir
        .symbols
        .iter()
        .find(|s| s.name == "ping")
        .expect("ping symbol");
    assert_eq!(ping.kind, SymbolKind::Method);
    assert_eq!(
        ping.owner_type.as_ref().map(|t| t.name.as_str()),
        Some("Client")
    );

    let reader = manifests::swift::SwiftManifestReader;
    let pkg = br#"
// swift-tools-version: 5.9
import PackageDescription
let package = Package(
    name: "Net",
    products: [.library(name: "Net", targets: ["Net"])],
    dependencies: [.package(url: "https://github.com/apple/swift-log.git", from: "1.5.0")],
    targets: [
        .target(name: "Net"),
        .testTarget(name: "NetTests", dependencies: ["Net"])
    ]
)
"#;
    let md = reader.parse(&ProjectPath::new("Package.swift"), pkg);
    assert_eq!(md.units.len(), 2);
    assert_eq!(md.units[0].name.as_str(), "Net");
    assert_eq!(md.units[0].dependencies.len(), 1);
}

#[test]
fn css_and_html_queries_extract_tokens_classes_and_links() {
    let css = CssLanguage::new();
    let css_src = br#"
@import "./tokens.css";
:root { --local-gap: 8px; }
@keyframes fadeIn { from { opacity: 0; } to { opacity: 1; } }
.btn {
    color: var(--brand);
    gap: var(--local-gap);
    animation: fadeIn 0.2s ease-in;
}
"#;
    let cir = extract_file(&css, &ProjectPath::new("src/styles.css"), css_src).unwrap();
    assert!(cir.imports.iter().any(|i| i.specifier == "./tokens.css"));
    assert!(cir.symbols.iter().any(|s| s.name == "--local-gap"));
    assert!(cir.symbols.iter().any(|s| s.name == "fadeIn"));
    assert!(cir.symbols.iter().any(|s| s.name == "btn"));
    assert!(cir.references.iter().any(|r| r.name == "--brand"));
    assert!(cir.references.iter().any(|r| r.name == "fadeIn"));

    let html = HtmlLanguage::new();
    let html_src = br#"<!doctype html>
<html>
<head><link rel="stylesheet" href="./styles.css"></head>
<body>
  <button class="btn primary">Go</button>
  <script type="module" src="/src/main.ts"></script>
</body>
</html>
"#;
    let hir = extract_file(&html, &ProjectPath::new("index.html"), html_src).unwrap();
    assert!(hir.imports.iter().any(|i| i.specifier == "./styles.css"));
    assert!(hir.imports.iter().any(|i| i.specifier == "/src/main.ts"));
    assert!(hir.references.iter().any(|r| r.name == "btn"));
    assert!(hir.references.iter().any(|r| r.name == "primary"));
}

#[test]
fn unified_builtin_catalogs_load_and_cover_all_languages() {
    use kndo_languages::builtins;

    // Every language loads through the exact same declarative `BuiltinCatalog` format.
    for (expected_lang, cat) in [
        ("css", builtins::css()),
        ("go", builtins::go()),
        ("html", builtins::html()),
        ("java", builtins::java()),
        ("kotlin", builtins::kotlin()),
        ("python", builtins::python()),
        ("rust", builtins::rust()),
        ("swift", builtins::swift()),
        ("ts", builtins::ts()),
    ] {
        let meta = cat.meta();
        assert_eq!(meta.language, expected_lang);
        assert!(!meta.source.is_empty(), "{expected_lang} missing source");
        assert!(
            !meta.toolchain_version.is_empty(),
            "{expected_lang} missing toolchain_version"
        );
    }

    assert!(builtins::python().has_type("ValueError"));
    assert!(builtins::python().has_value("len"));
    assert!(builtins::python().has_stdlib("asyncio.tasks"));
    assert!(builtins::python().has_stdlib("tomllib"));

    assert!(builtins::ts().has_type("Promise"));
    assert!(builtins::ts().has_value("console"));
    assert!(!builtins::ts().has_stdlib("node:fs"));
    assert!(!builtins::ts().has_stdlib("fs/promises"));
    assert!(!builtins::ts().has_value("Buffer"));
    assert!(builtins::ts().has_universal_member("toString"));

    let node_pack = kndo_languages::rule_packs::by_id("node").expect("node runtime pack");
    assert!(
        node_pack
            .runtime
            .stdlib_prefixes
            .iter()
            .any(|p| p == "node:")
    );
    assert!(node_pack.runtime.stdlib_modules.iter().any(|m| m == "fs"));
    assert!(
        node_pack
            .runtime
            .builtin_values
            .iter()
            .any(|v| v == "Buffer")
    );

    assert!(builtins::rust().has_type("Vec"));
    assert!(builtins::rust().has_type("Future"));
    assert!(builtins::rust().has_value("println"));
    assert!(builtins::rust().has_stdlib("std::collections::HashMap"));

    assert!(builtins::go().has_type("error"));
    assert!(builtins::go().has_value("make"));
    assert!(builtins::go().has_stdlib("net/http"));
    assert!(!builtins::go().has_stdlib("github.com/gin-gonic/gin"));

    assert!(builtins::java().has_type("String"));
    assert!(builtins::java().has_stdlib("java.util.List"));
    assert!(builtins::java().has_universal_member("hashCode"));

    assert!(builtins::kotlin().has_type("Any"));
    assert!(builtins::kotlin().has_stdlib("kotlin.collections"));
    assert!(builtins::kotlin().has_universal_member("equals"));

    assert!(builtins::swift().has_type("String"));
    assert!(builtins::swift().has_value("print"));
    assert!(builtins::swift().has_stdlib("Foundation"));

    assert!(builtins::css().has_value("inherit"));
    assert!(builtins::css().has_value("ease-in-out"));
    assert!(builtins::css().has_stdlib("https://example.com/a.css"));

    assert!(builtins::html().has_stdlib("https://example.com"));
    assert!(builtins::html().has_stdlib("mailto:test@example.com"));
}

#[test]
fn html_embedded_script_and_style_extract_imports_and_refs() {
    let html = HtmlLanguage::new();
    let html_src = br#"<!doctype html>
<html>
<head>
  <style>
    @import "./theme.css";
    .card { color: var(--card-fg); }
  </style>
  <style>
    .badge { gap: var(--badge-gap); }
  </style>
</head>
<body>
  <div class="card badge"></div>
  <script type="module">import { init } from "./app.ts"; init();</script>
  <script type="module">import { track } from "./metrics.js"; track();</script>
</body>
</html>
"#;
    let ir = extract_file(&html, &ProjectPath::new("index.html"), html_src).unwrap();
    assert!(ir.imports.iter().any(|i| i.specifier == "./theme.css"));
    assert!(ir.imports.iter().any(|i| i.specifier == "./app.ts"));
    assert!(ir.imports.iter().any(|i| i.specifier == "./metrics.js"));
    assert!(ir.references.iter().any(|r| r.name == "--card-fg"));
    assert!(ir.references.iter().any(|r| r.name == "--badge-gap"));
    assert!(ir.references.iter().any(|r| r.name == "card"));
    assert!(ir.references.iter().any(|r| r.name == "badge"));
}

#[test]
fn compiled_queries_are_shared_across_language_instances() {
    use kndo_syntax::Language;

    let ts_path = ProjectPath::new("src/index.ts");
    let tsx_path = ProjectPath::new("src/App.tsx");
    assert!(std::ptr::eq(
        TypeScriptLanguage::new().queries_for(&ts_path),
        TypeScriptLanguage::new().queries_for(&ts_path),
    ));
    assert!(std::ptr::eq(
        TypeScriptLanguage::new().queries_for(&tsx_path),
        TypeScriptLanguage::new().queries_for(&tsx_path),
    ));

    let css_path = ProjectPath::new("src/app.css");
    assert!(std::ptr::eq(
        CssLanguage::new().queries_for(&css_path),
        CssLanguage::new().queries_for(&css_path),
    ));

    let go_path = ProjectPath::new("main.go");
    assert!(std::ptr::eq(
        GoLanguage::new().queries_for(&go_path),
        GoLanguage::new().queries_for(&go_path),
    ));

    let py_path = ProjectPath::new("app.py");
    assert!(std::ptr::eq(
        PythonLanguage::new().queries_for(&py_path),
        PythonLanguage::new().queries_for(&py_path),
    ));

    let rs_path = ProjectPath::new("src/lib.rs");
    assert!(std::ptr::eq(
        RustLanguage::new().queries_for(&rs_path),
        RustLanguage::new().queries_for(&rs_path),
    ));

    let java_path = ProjectPath::new("Main.java");
    assert!(std::ptr::eq(
        JavaLanguage::new().queries_for(&java_path),
        JavaLanguage::new().queries_for(&java_path),
    ));

    let kt_path = ProjectPath::new("Main.kt");
    assert!(std::ptr::eq(
        KotlinLanguage::new().queries_for(&kt_path),
        KotlinLanguage::new().queries_for(&kt_path),
    ));

    let swift_path = ProjectPath::new("Sources/App.swift");
    assert!(std::ptr::eq(
        SwiftLanguage::new().queries_for(&swift_path),
        SwiftLanguage::new().queries_for(&swift_path),
    ));
}

#[test]
fn swift_r5_queries_manifests_and_generated_assets() {
    use kndo_model::{DepScope, UnitKind};

    let swift = SwiftLanguage::new();
    for std_mod in ["Android", "Bionic", "C", "CRT", "WASILibc", "zlib"] {
        assert!(
            kndo_syntax::Language::is_stdlib(&swift, std_mod),
            "Swift stdlib catalog must include `{std_mod}`"
        );
    }

    // Parameter forms (defaults, optional types, external+internal names, init, subscript),
    // `$0` closure shorthand, generic `type_parameter` on protocol/init/typealias, `.Type`,
    // string interpolations `"\(x)"`, non-compiler attributes, and leading-dot `.initial`.
    let src = br#"
@MainActor
@available(macOS 14, *)
public protocol Box<Element> {
    associatedtype Item
}

public typealias PairBox<Left, Right> = (Left, Right)

public enum Mode {
    case initial
    case normal
}

private let globalTag = "done"

public struct Service {
    public init<Config>(for name: String? = nil, config: Config) {
        let _ = config
        let _ = Self.self
        let _ = Mode.self
        let _ = Service.Type
        _ = name
    }

    public subscript(key idx: Int = 0) -> Int {
        return idx
    }

    @Test
    public func run(items: [String], mode: Mode = .initial, handler: @escaping (String) -> Void) {
        let mapped = items.map { "\($0)-\(globalTag)" }
        _ = mapped
        _ = mode
        handler("ok")
    }
}
"#;
    let ir = extract_file(&swift, &ProjectPath::new("Sources/Core/Service.swift"), src).unwrap();

    // Parameters (`name`, `config`, `idx`, `items`, `mode`, `handler`) & type parameters
    // (`Element`, `Left`, `Right`, `Config`) and `$0` must be bound locally (never leaked as `None`).
    for bound in [
        "name", "config", "idx", "items", "mode", "handler", "Element", "Left", "Right", "Config",
    ] {
        assert!(
            ir.references.iter().all(|r| r.name != bound),
            "local/type parameter `{bound}` must not leak as a bare reference; refs={:?}",
            ir.references
        );
    }
    assert!(
        ir.references
            .iter()
            .all(|r| r.name != "$0" && r.name != "Type"),
        "`$0` and `.Type` must not leak as references; refs={:?}",
        ir.references
    );

    // String interpolation `"\(globalTag)"` and non-builtin attributes (`@MainActor`, `@Test`) preserved.
    assert!(
        ir.references
            .iter()
            .any(|r| r.name == "globalTag" && matches!(r.receiver, Receiver::None)),
        "string interpolation `globalTag` must be captured"
    );
    assert!(
        ir.references.iter().any(|r| r.name == "MainActor"),
        "`@MainActor` attribute must be preserved"
    );
    assert!(
        ir.references.iter().any(|r| r.name == "Test"),
        "`@Test` attribute must be preserved"
    );
    assert!(
        ir.references
            .iter()
            .all(|r| r.name != "available" && r.name != "escaping"),
        "compiler attributes `@available` / `@escaping` must be filtered"
    );

    // Leading-dot `.initial` emits `Receiver::Implicit`.
    assert!(
        ir.references
            .iter()
            .any(|r| r.name == "initial" && matches!(r.receiver, Receiver::Implicit)),
        "leading-dot `.initial` must emit `Receiver::Implicit`; refs={:?}",
        ir.references
    );

    // `Package@swift-6.2.swift` recognized as manifest (`__manifest__` namespace + `swift:manifest` marker).
    let versioned_pkg = br#"
// swift-tools-version:6.2
import PackageDescription
let package = Package(
    name: "Pkg",
    dependencies: [
        .package(url: "https://github.com/apple/swift-log.git", from: "1.5.0"),
        .package(url: "https://github.com/apple/swift-nio.git", from: "2.60.0"),
    ],
    targets: [
        .target(
            name: "Core",
            dependencies: [.product(name: "Logging", package: "swift-log")]
        ),
        .macro(name: "CoreMacros"),
        .plugin(name: "GenPlugin", capability: .buildTool()),
        .executableTarget(name: "CoreBenchmarks", dependencies: [.target(name: "Core")]),
        .testTarget(
            name: "CoreTests",
            dependencies: [
                .byName(name: "Core"),
                .product(name: "NIOCore", package: "swift-nio"),
            ]
        ),
    ]
)
"#;
    let pkg_ir = extract_file(
        &swift,
        &ProjectPath::new("Package@swift-6.2.swift"),
        versioned_pkg,
    )
    .unwrap();
    assert_eq!(
        pkg_ir.namespace.first().map(|s| s.as_str()),
        Some("__manifest__")
    );
    assert!(
        pkg_ir
            .symbols
            .iter()
            .any(|s| s.markers.iter().any(|m| m.name == "swift:manifest"))
    );

    // Per-target manifest parsing (`Package.swift`): `swift-log` only on Core, `swift-nio` only on
    // CoreTests (Dev), `.macro` / `.plugin` parsed, `CoreBenchmarks` classified as `Bench`.
    // Meanwhile `Package@swift-6.2.swift` is claimed as a launched manifest without duplicating units.
    let reader = manifests::swift::SwiftManifestReader;
    assert!(reader.claims(&ProjectPath::new("Package@swift-6.2.swift")));
    let versioned_md = reader.parse(&ProjectPath::new("Package@swift-6.2.swift"), versioned_pkg);
    assert_eq!(
        versioned_md.launched_files,
        vec![ProjectPath::new("Package@swift-6.2.swift")]
    );
    assert!(versioned_md.units.is_empty());

    let md = reader.parse(&ProjectPath::new("Package.swift"), versioned_pkg);
    let core = md
        .units
        .iter()
        .find(|u| u.name == "Core")
        .expect("Core unit");
    let macros = md
        .units
        .iter()
        .find(|u| u.name == "CoreMacros")
        .expect("CoreMacros unit");
    let plugin = md
        .units
        .iter()
        .find(|u| u.name == "GenPlugin")
        .expect("GenPlugin unit");
    let bench = md
        .units
        .iter()
        .find(|u| u.name == "CoreBenchmarks")
        .expect("CoreBenchmarks unit");
    let tests = md
        .units
        .iter()
        .find(|u| u.name == "CoreTests")
        .expect("CoreTests unit");

    assert_eq!(core.kind, UnitKind::Library);
    assert_eq!(macros.kind, UnitKind::Library);
    assert_eq!(plugin.kind, UnitKind::Tooling);
    assert_eq!(bench.kind, UnitKind::Bench);
    assert_eq!(tests.kind, UnitKind::Test);

    let core_log = core
        .dependencies
        .iter()
        .find(|d| d.name == "swift-log")
        .expect("Core swift-log dep");
    assert!(
        core_log.import_names.iter().any(|n| n == "Logging"),
        "expected `Logging` in import_names, got {:?}",
        core_log.import_names
    );
    assert!(
        !core.dependencies.iter().any(|d| d.name == "swift-nio"),
        "unrelated package `swift-nio` must NOT be cloned onto `Core`"
    );
    let test_nio = tests
        .dependencies
        .iter()
        .find(|d| d.name == "swift-nio")
        .expect("CoreTests swift-nio dep");
    assert_eq!(test_nio.scope, DepScope::Dev);
    assert!(
        test_nio.import_names.iter().any(|n| n == "NIOCore"),
        "expected `NIOCore` in import_names, got {:?}",
        test_nio.import_names
    );

    // Pure HTML/TS extractors stay free of Jazzy doc-generator rules (moved to `docs/jazzy.toml`),
    // while structural minification (`*.min.js`) remains pure in `ts/mod.rs`.
    let html = HtmlLanguage::new();
    let jazzy_no_meta = br#"<!DOCTYPE html><html><head><link rel="stylesheet" type="text/css" href="css/jazzy.css" /><script src="js/jazzy.js" defer></script></head><body><section id="footer"><p>Generated by <a href="https://github.com/realm/jazzy">jazzy</a></p></section><div class="section-name"></div></body></html>"#;
    let ir_no_meta =
        extract_file(&html, &ProjectPath::new("docs/Classes.html"), jazzy_no_meta).unwrap();
    assert!(!ir_no_meta.role.is_generated());

    let ts = TypeScriptLanguage::new();
    let min_js = b"/*! jQuery */\n!function(e){return e}(window);\n";
    let min_js_ir = extract_file(&ts, &ProjectPath::new("docs/js/jquery.min.js"), min_js).unwrap();
    assert!(min_js_ir.role.is_generated());

    let jazzy_pack = kndo_languages::rule_packs::by_id("jazzy").expect("jazzy docs pack");
    assert!(jazzy_pack.files.iter().any(|f| f.pattern == "**/jazzy.js"));
    assert!(
        jazzy_pack
            .files
            .iter()
            .any(|f| f.pattern == "**/*.docset/**")
    );
}

#[test]
fn ts_css_html_r6_queries_cjs_recovery_and_npm_exports() {
    let ts = TypeScriptLanguage::new();

    // 1. Enum members (`enum-variant` + Exported), `nested_type_identifier`, `export * as util`,
    //    `namespace` (`internal_module`), `infer_type`, `mapped_type_clause`, `as_expression`,
    //    `type_query`, `subscript_expression`, and TS 5.x syntax recovery.
    let ts_src = br#"
import * as ns from "./ns.js";
export * as util from "./util.js";
import data from "./data.json" with { type: "json" };
export type * from "./types.js";

export enum Status {
  Active,
  Inactive = 1,
}

export namespace helpers {
  export function check(x: string): boolean {
    return x.length > 0;
  }
}

export type Unwrap<T> = T extends Promise<infer U> ? U : never;
export type Mapped<T> = { [K in keyof T]: T[K] };

export class HonoApp {
  #defaultAppOptions?: ns.Opts;
  method<const T>(x: T, cb: (z: typeof ns) => void): T {
    const arr: ns.Opts[] = [];
    const _a = arr[0].label;
    const _c = getOpts()[0].label;
    const _b = (x as any).anything;
    using disp = makeDisp();
    await using env = openEnv();
    return x;
  }
}
"#;
    let ir = extract_file(&ts, &ProjectPath::new("src/app.ts"), ts_src).unwrap();
    assert!(
        ir.unread.is_empty(),
        "TS 5.x syntax recovery should eliminate ERROR/unread spans; got {:?}",
        ir.unread
    );
    assert!(
        ir.symbols.iter().any(|s| s.name == "Active"
            && s.kind == SymbolKind::EnumVariant
            && s.visibility == Visibility::Exported),
        "enum member `Active` must be extracted as exported EnumVariant; syms={:?}",
        ir.symbols
    );
    assert!(
        ir.symbols.iter().any(|s| s.name == "Inactive"
            && s.kind == SymbolKind::EnumVariant
            && s.visibility == Visibility::Exported),
        "enum assignment `Inactive` must be extracted as exported EnumVariant"
    );
    assert!(
        ir.symbols
            .iter()
            .any(|s| s.name == "helpers" && s.kind == SymbolKind::Type),
        "namespace `helpers` must be extracted"
    );
    assert!(
        ir.symbols
            .iter()
            .any(|s| s.name == "check" && s.owner.is_some()),
        "namespace member `check` must attach to `helpers`"
    );
    assert!(
        ir.imports.iter().any(|imp| {
            imp.specifier == "./util.js"
                && matches!(&imp.shape, ImportShape::Reexport(bs) if bs.iter().any(|b| b.imported == "*" && b.local == "util"))
        }),
        "`export * as util` must map to Reexport(`*` -> `util`); imports={:?}",
        ir.imports
    );
    assert!(
        ir.references
            .iter()
            .any(|r| r.name == "Opts" && matches!(r.receiver, Receiver::Namespace(_))),
        "nested_type_identifier `ns.Opts` must resolve via namespace; refs={:?}",
        ir.references
    );
    assert!(
        ir.references
            .iter()
            .all(|r| r.name != "U" && r.name != "K" && r.name != "disp" && r.name != "env"),
        "`infer U`, mapped `[K in ...]`, and `using`/`await using` binders must not leak as bare refs; refs={:?}",
        ir.references
    );
    assert!(
        ir.references.iter().any(|r| r.name == "anything" && matches!(&r.receiver, Receiver::Type(t) if t.name == "any" && t.kind == TypeExprKind::Builtin)),
        "`(x as any).anything` must preserve `as any` receiver type instead of unwrapping `x`; refs={:?}",
        ir.references
    );
    assert!(
        ir.references.iter().any(|r| {
            r.name == "label"
                && matches!(
                    &r.receiver,
                    Receiver::Type(t)
                        if t.qualifier.as_deref() == Some("ns")
                            && t.name == "Opts"
                            && t.kind == TypeExprKind::Named
                )
        }),
        "`arr[0].label` on `ns.Opts[]` must unwrap to qualified Named `ns.Opts`; refs={:?}",
        ir.references
    );
    assert!(
        ir.references
            .iter()
            .any(|r| r.name == "label" && matches!(r.receiver, Receiver::ElementOf(_))),
        "`getOpts()[0].label` must emit `ElementOf` receiver; refs={:?}",
        ir.references
    );

    // 2. CommonJS `require()`, `module.exports`, `exports.foo`, `Object.create`, object methods, `this.field`, and `test/`/`tests/`.
    let cjs_src = br#"
const http = require('node:http');
const { a, b: renamed } = require('./helper');
var req = Object.create(http.IncomingMessage.prototype);
module.exports = req;
req.get = req.header = function header(name) {
  this.cached = true;
  return this.headers[name];
};
exports.extra = function extra() { return a + renamed; };
"#;
    let cjs_ir = extract_file(&ts, &ProjectPath::new("lib/req.js"), cjs_src).unwrap();
    assert!(
        !cjs_ir
            .symbols
            .iter()
            .any(|s| matches!(s.name.as_str(), "http" | "a" | "b" | "renamed")),
        "`require()` bindings must not emit local Symbol declarations; syms={:?}",
        cjs_ir.symbols
    );
    assert!(
        cjs_ir.imports.iter().any(|i| i.specifier == "node:http"
            && matches!(&i.shape, ImportShape::Namespace { local } if local == "http")),
        "CJS `require('node:http')` must extract as Namespace import"
    );
    assert!(
        cjs_ir.imports.iter().any(|i| i.specifier == "./helper"
            && matches!(&i.shape, ImportShape::Bindings(bs) if bs.len() == 2)),
        "destructured `require('./helper')` must extract as Bindings import"
    );
    assert!(
        cjs_ir.symbols.iter().any(|s| s.name == "req"
            && s.visibility == Visibility::Exported
            && s.exported_as.as_deref() == Some("default")),
        "`module.exports = req` must mark `req` exported as default"
    );
    assert!(
        cjs_ir
            .symbols
            .iter()
            .any(|s| s.name == "header" && s.kind == SymbolKind::Method && s.owner.is_some()),
        "`req.header = ...` must attach as Method owned by `req`; syms={:?}",
        cjs_ir.symbols
    );
    assert!(
        cjs_ir
            .symbols
            .iter()
            .any(|s| s.name == "cached" && s.kind == SymbolKind::Field && s.owner.is_some()),
        "`this.cached = true` inside `req.header` must lift as Field owned by `req`; syms={:?}",
        cjs_ir.symbols
    );
    assert!(
        !cjs_ir.relations.is_empty(),
        "`Object.create(http.IncomingMessage.prototype)` must emit Extends relation"
    );

    let cjs_obj_src = br#"
const sub = require('./sub');
function greet() { return 'hi'; }
function deadLocal() { return 'bye'; }
module.exports = {
  greet,
  aliased: greet,
  subProp: sub.prop,
};
"#;
    let cjs_obj_ir = extract_file(&ts, &ProjectPath::new("lib/ns.js"), cjs_obj_src).unwrap();
    let greet_sym = cjs_obj_ir
        .symbols
        .iter()
        .find(|s| s.name == "greet")
        .expect("greet symbol");
    assert_eq!(greet_sym.visibility, Visibility::Exported);
    assert!(
        greet_sym.additional_exports.iter().any(|a| a == "aliased"),
        "expected `aliased: greet` in additional_exports; got {:?}",
        greet_sym
    );
    assert!(
        cjs_obj_ir.imports.iter().any(|i| i.specifier == "./sub"
            && matches!(&i.shape, ImportShape::Reexport(bs) if bs.iter().any(|b| b.imported == "prop" && b.local == "subProp"))),
        "expected `subProp: sub.prop` to synthesize Reexport; imports={:?}",
        cjs_obj_ir.imports
    );
    assert!(
        !cjs_obj_ir.references.iter().any(|r| r.name == "greet"),
        "`module.exports = {{ greet, aliased: greet }}` must not emit spurious self-reads for `greet`; refs={:?}",
        cjs_obj_ir.references
    );

    assert!(
        ts.file_role(&ProjectPath::new("test/router.js"), b"")
            .is_test()
    );
    assert!(
        ts.file_role(&ProjectPath::new("pkg/tests/app.ts"), b"")
            .is_test()
    );
    let css = CssLanguage::new();
    assert!(
        css.file_role(&ProjectPath::new("test/styles.css"), b"")
            .is_test()
    );
    assert!(
        css.file_role(&ProjectPath::new("pkg/tests/theme.css"), b"")
            .is_test()
    );
    assert!(
        css.file_role(&ProjectPath::new("__tests__/a.css"), b"")
            .is_test()
    );
    assert!(
        css.file_role(&ProjectPath::new("fixtures/b.css"), b"")
            .is_test()
    );

    // 3. `npm.rs` custom `exports` conditions (`@zod/source`, `"."` priority over `"./client"`).
    let npm = manifests::npm::NpmManifestReader;
    let pkg_json = br#"{
  "name": "zod",
  "exports": {
    "./v4": { "@zod/source": "./src/v4/index.ts", "import": "./v4/index.js" },
    ".": { "@zod/source": "./src/index.ts", "import": "./index.js" }
  }
}"#;
    let md = npm.parse(&ProjectPath::new("packages/zod/package.json"), pkg_json);
    assert_eq!(md.units.len(), 1);
    assert!(
        md.units[0]
            .entries
            .iter()
            .any(|p| p == &ProjectPath::new("packages/zod/src/index.ts")),
        "`.` `@zod/source` entrypoint must be discovered; got {:?}",
        md.units[0].entries
    );
    assert!(
        md.units[0]
            .entries
            .iter()
            .any(|p| p == &ProjectPath::new("packages/zod/src/v4/index.ts")),
        "`./v4` `@zod/source` entrypoint must be discovered; got {:?}",
        md.units[0].entries
    );
    assert!(
        md.path_aliases.iter().any(|a| a.prefix == "zod/v4"
            && a.targets
                .iter()
                .any(|t| t == &ProjectPath::new("packages/zod/src/v4/index.ts"))),
        "`./v4` export must emit PathAlias; got {:?}",
        md.path_aliases
    );
}

#[test]
fn pure_manifest_upgrades_workspace_and_single_file_coverage() {
    use kndo_model::{DepScope, ManifestRole, UnitKind};
    use kndo_syntax::ManifestReader;
    use std::collections::HashMap;

    // Helper to build an in-memory workspace `read_file` closure.
    fn make_ws(entries: &[(&str, &[u8])]) -> (Vec<ProjectPath>, HashMap<ProjectPath, Vec<u8>>) {
        let mut paths = Vec::new();
        let mut map = HashMap::new();
        for (p, bytes) in entries {
            let pp = ProjectPath::new(*p);
            paths.push(pp.clone());
            map.insert(pp, bytes.to_vec());
        }
        (paths, map)
    }

    // 1. JVM: Maven `<dependencyManagement>` & `<build><plugins>` stripped, `<parent>` + `<properties>` `${...}`,
    //    pure coordinate mapping, Gradle `libs.versions.toml` + `projects.*` + `buildFileName` + KMP,
    //    and dual `pom.xml` + `build.gradle.kts` `ManifestRole::Supplemental`.
    let jvm_reader = manifests::jvm::JvmManifestReader;
    let (jvm_paths, jvm_map) = make_ws(&[
        (
            "pom.xml",
            br#"<project>
  <groupId>com.example</groupId>
  <artifactId>parent-bom</artifactId>
  <version>2.0.0</version>
  <packaging>pom</packaging>
  <properties>
    <jackson.version>2.17.0</jackson.version>
  </properties>
  <dependencyManagement>
    <dependencies>
      <dependency>
        <groupId>org.apache.commons</groupId>
        <artifactId>commons-lang3</artifactId>
        <version>3.14.0</version>
      </dependency>
      <dependency>
        <groupId>managed.only</groupId>
        <artifactId>managed-bom</artifactId>
        <version>9.9.9</version>
      </dependency>
    </dependencies>
  </dependencyManagement>
</project>"#,
        ),
        (
            "app/pom.xml",
            br#"<project>
  <parent>
    <groupId>com.example</groupId>
    <artifactId>parent-bom</artifactId>
    <version>2.0.0</version>
  </parent>
  <artifactId>app</artifactId>
  <build>
    <plugins>
      <plugin>
        <groupId>org.apache.maven.plugins</groupId>
        <artifactId>maven-compiler-plugin</artifactId>
        <dependencies>
          <dependency>
            <groupId>plugin.only</groupId>
            <artifactId>compiler-ext</artifactId>
            <version>1.0.0</version>
          </dependency>
        </dependencies>
      </plugin>
    </plugins>
  </build>
  <dependencies>
    <dependency>
      <groupId>com.fasterxml.jackson.core</groupId>
      <artifactId>jackson-databind</artifactId>
      <version>${jackson.version}</version>
    </dependency>
    <dependency>
      <groupId>org.apache.commons</groupId>
      <artifactId>commons-lang3</artifactId>
    </dependency>
  </dependencies>
</project>"#,
        ),
        // Co-located Gradle alongside `app/pom.xml` -> demoted to Supplemental.
        (
            "app/build.gradle.kts",
            b"dependencies {\n  implementation(\"io.ktor:ktor-core:2.3.0\")\n}\n",
        ),
        // Gradle version catalog + custom `buildFileName = "${name}.gradle.kts"` + KMP source sets.
        (
            "gradle/libs.versions.toml",
            br#"[versions]
kotlinx = "1.6.3"
[libraries]
kotlinx-serialization-core = { module = "org.jetbrains.kotlinx:kotlinx-serialization-core", version.ref = "kotlinx" }
[bundles]
ser = ["kotlinx-serialization-core"]
"#,
        ),
        (
            "settings.gradle.kts",
            b"rootProject.buildFileName = \"${name}.gradle.kts\"\ninclude(\":kmp-mod\")\n",
        ),
        (
            "kmp-mod/kmp-mod.gradle.kts",
            br#"kotlin {
  val apiVersion = "1.9"
  sourceSets {
    commonMain.dependencies {
      implementation(libs.bundles.ser)
      implementation(projects.sharedCore)
    }
    jvmTest {
      dependencies {
        implementation("org.junit.jupiter:junit-jupiter-api:5.10.0")
      }
    }
  }
}
dependencies {
  commonMainImplementation("io.ktor:ktor-client-core:2.3.0")
  jvmMainApi(libs.kotlinx.serialization.core)
  commonTestImplementation("org.jetbrains.kotlin:kotlin-test:1.9.22")
  kspJvm("com.example:gen:1.0.0")
  kspTest("com.example:test-gen:1.0.0")
}
"#,
        ),
        (
            "kmp-mod/src/commonMain/kotlin/demo/Kmp.kt",
            b"package demo\n",
        ),
    ]);
    let jvm_md = jvm_reader.parse_workspace(&jvm_paths, &|p| jvm_map.get(p).cloned());
    let app_pom = jvm_md
        .units
        .iter()
        .find(|u| u.root_dir == ProjectPath::new("app") && u.role == ManifestRole::Primary)
        .expect("app pom unit");
    assert!(
        !app_pom
            .dependencies
            .iter()
            .any(|d| d.name.contains("managed-bom") || d.name.contains("compiler-ext")),
        "dependencyManagement & build.plugins must be stripped before <dependencies>: {:?}",
        app_pom.dependencies
    );
    let jackson = app_pom
        .dependencies
        .iter()
        .find(|d| d.name == "com.fasterxml.jackson.core:jackson-databind")
        .expect("jackson dep");
    assert_eq!(jackson.version.as_deref(), Some("2.17.0"));
    assert!(jackson.matches_import("com.fasterxml.jackson.databind", Some('.')));
    let commons = app_pom
        .dependencies
        .iter()
        .find(|d| d.name == "org.apache.commons:commons-lang3")
        .expect("commons-lang3 from parent managed deps");
    assert_eq!(commons.version.as_deref(), Some("3.14.0"));
    assert!(commons.matches_import("org.apache.commons.lang3", Some('.')));

    let app_gradle = jvm_md
        .units
        .iter()
        .find(|u| u.root_dir == ProjectPath::new("app") && u.role == ManifestRole::Supplemental)
        .expect("co-located Gradle unit demoted to Supplemental");
    assert_eq!(app_gradle.role, ManifestRole::Supplemental);

    let kmp_unit = jvm_md
        .units
        .iter()
        .find(|u| u.root_dir == ProjectPath::new("kmp-mod"))
        .expect("custom buildFileName kmp-mod unit");
    assert!(kmp_unit.dependencies.iter().any(|d| {
        d.name == "org.jetbrains.kotlinx:kotlinx-serialization-core"
            && d.version.as_deref() == Some("1.6.3")
            && d.scope == DepScope::Runtime
    }));
    assert!(
        kmp_unit
            .dependencies
            .iter()
            .any(|d| d.name == "shared-core" && d.is_workspace_local)
    );
    assert!(
        kmp_unit.dependencies.iter().any(|d| {
            d.name == "org.junit.jupiter:junit-jupiter-api" && d.scope == DepScope::Dev
        })
    );
    assert!(
        kmp_unit
            .dependencies
            .iter()
            .any(|d| { d.name == "io.ktor:ktor-client-core" && d.scope == DepScope::Runtime }),
        "expected commonMainImplementation dep, got {:?}",
        kmp_unit.dependencies
    );
    assert!(
        kmp_unit
            .dependencies
            .iter()
            .any(|d| { d.name == "org.jetbrains.kotlin:kotlin-test" && d.scope == DepScope::Dev }),
        "expected commonTestImplementation dep as Dev, got {:?}",
        kmp_unit.dependencies
    );
    assert!(
        kmp_unit
            .dependencies
            .iter()
            .any(|d| d.name == "com.example:gen" && d.scope == DepScope::Build)
    );
    assert!(
        kmp_unit
            .dependencies
            .iter()
            .any(|d| d.name == "com.example:test-gen" && d.scope == DepScope::Build)
    );
    assert!(
        !kmp_unit
            .dependencies
            .iter()
            .any(|d| d.name.contains("1.9") || d.name.contains("apiVersion")),
        "apiVersion = \"1.9\" must not be treated as dependency: {:?}",
        kmp_unit.dependencies
    );
    assert!(
        app_pom
            .source_roots
            .contains(&ProjectPath::new("app/src/main/resources")),
        "expected app/src/main/resources in Maven unit source_roots, got {:?}",
        app_pom.source_roots
    );
    assert!(
        kmp_unit
            .source_roots
            .contains(&ProjectPath::new("kmp-mod/src/main/resources")),
        "expected kmp-mod/src/main/resources in Gradle unit source_roots, got {:?}",
        kmp_unit.source_roots
    );

    // 2. Swift: `let` vars/arrays, `Context.environment` stripping, `@_exported import` forwarding, `Source/`.
    let swift_reader = manifests::swift::SwiftManifestReader;
    assert!(!swift_reader.ignored_dirs().contains(&"Pods"));
    let (sw_paths, sw_map) = make_ws(&[
        (
            "Package.swift",
            br#"// swift-tools-version: 5.9
import PackageDescription
let collections = Target.Dependency.product(name: "DequeModule", package: "swift-collections")
let sharedDeps: [Target.Dependency] = [collections]
let package = Package(
    name: "Demo",
    products: [.library(name: "Vapor", targets: ["Vapor"])],
    dependencies: [
        .package(url: "https://github.com/apple/swift-collections.git", from: "1.1.0"),
        .package(url: "https://github.com/vapor/routing-kit.git", from: "4.0.0"),
    ],
    targets: [
        .target(name: "Vapor", dependencies: [
            .product(name: "RoutingKit", package: "routing-kit"),
            collections,
        ]),
        .target(name: "Core", dependencies: sharedDeps),
        .testTarget(name: "VaporTests", dependencies: [.target(name: "Vapor")]),
    ]
)
if Context.environment["ENABLE_BENCH"] != nil {
    package.dependencies.append(.package(url: "https://github.com/ordo-one/package-benchmark", from: "1.0.0"))
}
"#,
        ),
        (
            "Sources/Vapor/Exports.swift",
            b"@_exported import RoutingKit\npublic func start() {}\n",
        ),
        ("Source/Core/Core.swift", b"public struct Core {}\n"),
        (
            "Tests/VaporTests/Tests.swift",
            b"import Vapor\nimport RoutingKit\n",
        ),
    ]);
    let sw_md = swift_reader.parse_workspace(&sw_paths, &|p| sw_map.get(p).cloned());
    let vapor = sw_md.units.iter().find(|u| u.name == "Vapor").unwrap();
    assert!(
        !vapor
            .dependencies
            .iter()
            .any(|d| d.name == "package-benchmark"),
        "Context.environment conditional package must not be attached unconditionally: {:?}",
        vapor.dependencies
    );
    assert!(vapor.dependencies.iter().any(|d| {
        d.name == "swift-collections" && d.import_names.iter().any(|n| n == "DequeModule")
    }));
    let core = sw_md.units.iter().find(|u| u.name == "Core").unwrap();
    assert_eq!(core.root_dir, ProjectPath::new("Source/Core"));
    assert!(core.dependencies.iter().any(|d| {
        d.name == "swift-collections" && d.import_names.iter().any(|n| n == "DequeModule")
    }));
    let vapor_tests = sw_md.units.iter().find(|u| u.name == "VaporTests").unwrap();
    assert!(
        vapor_tests
            .dependencies
            .iter()
            .any(|d| d.name == "RoutingKit" && d.scope == DepScope::Optional),
        "`@_exported import RoutingKit` must forward to friend target VaporTests: {:?}",
        vapor_tests.dependencies
    );

    // 3. npm: wildcard `exports`, flavor-aware `dist/cjs/*.cjs.js` -> `src/`, subpackage `UnitKind`, `peerDependencies`.
    let npm_reader = manifests::npm::NpmManifestReader;
    assert!(!npm_reader.claims(&ProjectPath::new("pnpm-workspace.yaml")));
    assert!(!npm_reader.ignored_dirs().contains(&".next"));
    let (npm_paths, npm_map) = make_ws(&[
        (
            "package.json",
            br#"{
  "name": "my-lib",
  "main": "./dist/cjs/loadable.cjs.js",
  "exports": {
    "./adapter/*": "./dist/adapter/*.js"
  },
  "dependencies": { "zod": "^3.0.0" },
  "peerDependencies": { "react": "^18.0.0", "zod": "^3.0.0" }
}"#,
        ),
        ("src/loadable.ts", b"export const load = () => 1;\n"),
        ("src/adapter/aws/index.ts", b"export const aws = () => 1;\n"),
        (
            "examples/demo/package.json",
            br#"{"name": "demo-app", "private": true}"#,
        ),
        (
            "benchmarks/perf/package.json",
            br#"{"name": "perf-bench", "private": true}"#,
        ),
    ]);
    let npm_md = npm_reader.parse_workspace(&npm_paths, &|p| npm_map.get(p).cloned());
    let my_lib = npm_md.units.iter().find(|u| u.name == "my-lib").unwrap();
    assert!(
        my_lib
            .entries
            .contains(&ProjectPath::new("src/loadable.ts")),
        "dist/cjs/loadable.cjs.js must map to src/loadable.ts: {:?}",
        my_lib.entries
    );
    assert!(
        my_lib
            .entries
            .contains(&ProjectPath::new("src/adapter/aws/index.ts")),
        "wildcard `./adapter/*` must expand to src/adapter/aws/index.ts: {:?}",
        my_lib.entries
    );
    assert!(
        my_lib
            .dependencies
            .iter()
            .any(|d| d.name == "react" && d.scope == DepScope::Optional)
    );
    assert_eq!(
        my_lib
            .dependencies
            .iter()
            .filter(|d| d.name == "zod")
            .map(|d| d.scope)
            .collect::<Vec<_>>(),
        vec![DepScope::Runtime]
    );
    assert_eq!(
        npm_md
            .units
            .iter()
            .find(|u| u.name == "demo-app")
            .unwrap()
            .kind,
        UnitKind::Example
    );
    assert_eq!(
        npm_md
            .units
            .iter()
            .find(|u| u.name == "perf-bench")
            .unwrap()
            .kind,
        UnitKind::Bench
    );

    // 4. Go: `/vN` suffix stripping and `go.work` + `replace` `is_workspace_local = true`.
    let go_reader = manifests::go::GoManifestReader;
    let (go_paths, go_map) = make_ws(&[
        ("go.work", b"go 1.22\nuse (\n  ./svc\n  ./lib\n)\n"),
        (
            "svc/go.mod",
            b"module go.etcd.io/etcd/v3\nrequire (\n  example.com/lib v0.1.0\n  example.com/ext v1.0.0\n)\n",
        ),
        ("lib/go.mod", b"module example.com/lib\n"),
    ]);
    let go_md = go_reader.parse_workspace(&go_paths, &|p| go_map.get(p).cloned());
    let etcd = go_md
        .units
        .iter()
        .find(|u| u.name == "etcd")
        .expect("/v3 stripped");
    assert_eq!(etcd.module_path.as_deref(), Some("go.etcd.io/etcd/v3"));
    assert!(
        etcd.dependencies
            .iter()
            .any(|d| d.name == "example.com/lib" && d.is_workspace_local)
    );
    assert!(
        etcd.dependencies
            .iter()
            .any(|d| d.name == "example.com/ext" && !d.is_workspace_local)
    );

    // 5. Python: intra-file `[dependency-groups]` vs `[project.optional-dependencies]` dedup,
    //    `**/__main__.py` entrypoints, and `types-*` / `*-stubs` -> `DepScope::Ambient`.
    let py_reader = manifests::python::PythonManifestReader;
    let (py_paths, py_map) = make_ws(&[
        (
            "pyproject.toml",
            br#"[project]
name = "svc"
dependencies = ["fastapi>=0.100.0", "types-requests>=2.31", "sqlalchemy-stubs>=0.4"]

[project.optional-dependencies]
dev = ["pytest>=8.0", "FastAPI>=0.110.0"]

[dependency-groups]
test = ["pytest>=8.2", "httpx>=0.27"]
"#,
        ),
        ("svc/__main__.py", b"print('hi')\n"),
        ("tests/__main__.py", b"print('skip')\n"),
    ]);
    let py_md = py_reader.parse_workspace(&py_paths, &|p| py_map.get(p).cloned());
    let svc = &py_md.units[0];
    assert_eq!(
        svc.dependencies
            .iter()
            .filter(|d| d.name.eq_ignore_ascii_case("fastapi"))
            .count(),
        1,
        "FastAPI must be deduplicated across sections: {:?}",
        svc.dependencies
    );
    assert_eq!(
        svc.dependencies
            .iter()
            .filter(|d| d.name.eq_ignore_ascii_case("pytest"))
            .count(),
        1,
        "pytest must be deduplicated across optional-dependencies and dependency-groups"
    );
    assert!(
        svc.dependencies
            .iter()
            .any(|d| d.name == "types-requests" && d.scope == DepScope::Ambient)
    );
    assert!(
        svc.dependencies
            .iter()
            .any(|d| d.name == "sqlalchemy-stubs" && d.scope == DepScope::Ambient)
    );
    assert!(svc.entries.contains(&ProjectPath::new("svc/__main__.py")));
    assert!(!svc.entries.contains(&ProjectPath::new("tests/__main__.py")));
}

/// The name of the symbol enclosing each reference named `name` in `ir`.
fn enclosing_of(ir: &kndo_model::FileIR, name: &str) -> Vec<Option<String>> {
    ir.references
        .iter()
        .filter(|r| r.name == name)
        .map(|r| {
            r.enclosing
                .and_then(|d| ir.symbols.get(d.index()))
                .map(|s| s.name.to_string())
        })
        .collect()
}

#[test]
fn a_decorator_or_annotation_is_code_of_what_it_decorates() {
    let ts = extract_file(
        &TypeScriptLanguage::new(),
        &ProjectPath::new("index.ts"),
        b"@mark\nclass Old {\n  @methodMark\n  work() { return 1; }\n  @fieldMark\n  size = 2;\n}\n",
    )
    .unwrap();
    assert_eq!(enclosing_of(&ts, "mark"), [Some("Old".into())]);
    assert_eq!(enclosing_of(&ts, "methodMark"), [Some("work".into())]);
    assert_eq!(enclosing_of(&ts, "fieldMark"), [Some("size".into())]);

    let py = extract_file(
        &PythonLanguage::new(),
        &ProjectPath::new("app/main.py"),
        b"@register\ndef dead():\n    return 1\n\nclass Old:\n    @method_mark\n    def work(self):\n        return 1\n",
    )
    .unwrap();
    assert_eq!(enclosing_of(&py, "register"), [Some("dead".into())]);
    assert_eq!(enclosing_of(&py, "method_mark"), [Some("work".into())]);

    let rust = extract_file(
        &RustLanguage::new(),
        &ProjectPath::new("src/main.rs"),
        b"#[derive(Default)]\nstruct Config {\n    #[serde(default = \"default_port\")]\n    port: u16,\n}\nfn default_port() -> u16 {\n    80\n}\n",
    )
    .unwrap();
    assert_eq!(enclosing_of(&rust, "default_port"), [Some("port".into())]);

    // Java and Kotlin annotations make no references; a Swift attribute sits
    // inside the declaration it decorates.
    let swift = extract_file(
        &SwiftLanguage::new(),
        &ProjectPath::new("Sources/App/main.swift"),
        b"struct Worker {\n    @Clamped var legacy: Int\n}\n",
    )
    .unwrap();
    assert_eq!(enclosing_of(&swift, "Clamped"), [Some("legacy".into())]);
}

#[test]
fn a_reference_in_a_rule_one_class_selects_is_code_of_that_class() {
    let css = extract_file(
        &CssLanguage::new(),
        &ProjectPath::new("main.css"),
        b":root {\n  --stale: 20px;\n}\n.ghost { width: var(--stale); animation: fade 1s; }\n\
          .a, .b { color: var(--shared); }\n\
          @keyframes fade { from { opacity: 0; } to { opacity: 1; } }\n",
    )
    .unwrap();
    assert_eq!(enclosing_of(&css, "--stale"), [Some("ghost".into())]);
    assert_eq!(enclosing_of(&css, "fade"), [Some("ghost".into())]);
    assert_eq!(enclosing_of(&css, "--shared"), [None]);
}
