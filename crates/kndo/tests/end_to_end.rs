#![cfg(test)]

use kndo::analyze::{self, CheckOptions};
use kndo::{Check, Kndo, Subject};

#[test]
fn go_cross_file_type_resolution_and_dead_code() {
    let ws = Kndo::from_memory([
        (
            "go.mod",
            b"module github.com/acme/demo\n\nrequire (\n\tgithub.com/unused/pkg v1.0.0\n)\n"
                .as_slice(),
        ),
        (
            "cmd/main.go",
            br#"package main

import (
    "fmt"
    "github.com/acme/demo/user"
)

func deadHelper() {}

func main() {
    deadHelper := 42
    fmt.Println(deadHelper)
    u := user.New("ana")
    fmt.Println(u.Greet())
}
"#
            .as_slice(),
        ),
        (
            "user/user.go",
            br#"package user

type User struct {
    Name string
}

func New(name string) *User {
    return &User{Name: name}
}
"#
            .as_slice(),
        ),
        (
            "user/methods.go",
            br#"package user

func (u *User) Greet() string {
    return u.Name
}

func (u *User) unusedSecret() string {
    return "never called"
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    // 1. Cross-file resolution: `u.Greet()` in cmd/main.go resolves to `user/methods.go#User.Greet`!
    let callers = ws
        .used_by("user/methods.go#User.Greet")
        .expect("User.Greet symbol");
    assert_eq!(
        callers.len(),
        1,
        "expected exactly 1 caller for User.Greet, got {callers:?}"
    );
    assert_eq!(callers[0].from, "cmd/main.go#main");

    // 2. Impact analysis over real symbol edges: changing `User.Name` affects `User.Greet` and `main`!
    let impact = ws
        .impact("user/user.go#User.Name")
        .expect("User.Name impact");
    assert!(
        impact
            .affected_symbols
            .iter()
            .any(|s| s == "user/methods.go#User.Greet"),
        "expected User.Greet in impact, got {:?}",
        impact.affected_symbols
    );
    assert!(
        impact
            .affected_symbols
            .iter()
            .any(|s| s == "cmd/main.go#main"),
        "expected cmd/main.go#main in transitive impact, got {:?}",
        impact.affected_symbols
    );

    // 3. Dead-code precision:
    //    - `deadHelper` MUST be reported `unused` despite `deadHelper := 42` in `main()`!
    //    - `unusedSecret` MUST be reported `unused`!
    //    - `User.Greet` MUST NOT be reported `unused`!
    //    - `github.com/unused/pkg` MUST be reported `unused-dependency`!
    let report = ws.check(CheckOptions::default());
    let unused_syms: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        unused_syms.iter().any(|s| s == "cmd/main.go#deadHelper"),
        "deadHelper shadowed by local MUST be unused; got {unused_syms:?}"
    );
    assert!(
        unused_syms
            .iter()
            .any(|s| s == "user/methods.go#User.unusedSecret"),
        "unusedSecret MUST be unused; got {unused_syms:?}"
    );
    assert!(
        !unused_syms.iter().any(|s| s.contains("Greet")),
        "Greet is live and must not be unused; got {unused_syms:?}"
    );

    let unused_deps: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::UnusedDependency)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        unused_deps
            .iter()
            .any(|s| s.contains("github.com/unused/pkg")),
        "expected unused-dependency for github.com/unused/pkg; got {unused_deps:?}"
    );
}

#[test]
fn ts_barrels_aliases_cycles_internal_only_and_standalone_analysis_api() {
    let ws = Kndo::from_memory([
        (
            "package.json",
            br#"{
  "name": "acme-app",
  "private": true,
  "main": "src/index.ts",
  "dependencies": {
    "zod": "^3.0.0",
    "lodash": "^4.17.21"
  }
}"#
            .as_slice(),
        ),
        (
            "tsconfig.json",
            br#"{
  "compilerOptions": {
    "baseUrl": ".",
    "paths": {
      "@/*": ["src/*"]
    }
  }
}"#
            .as_slice(),
        ),
        (
            "src/index.ts",
            br#"import { z } from 'zod';
import { Client } from '@/api';
import { a } from './cycleA';

export function start() {
    const c = new Client();
    c.send();
    z.string();
    a();
}
"#
            .as_slice(),
        ),
        (
            "src/api/index.ts",
            b"export * from './client';\n".as_slice(),
        ),
        (
            "src/api/client.ts",
            br#"export class Client {
    send(): void {
        localOnlyHelper();
    }
    deadMethod(): void {}
}

export function localOnlyHelper(): void {}
"#
            .as_slice(),
        ),
        (
            "src/cycleA.ts",
            b"import { b } from './cycleB';\nexport function a() { b(); }\n".as_slice(),
        ),
        (
            "src/cycleB.ts",
            b"import { a } from './cycleA';\nexport function b() { if (false) a(); }\n".as_slice(),
        ),
        (
            "src/orphan.ts",
            b"export function nobodyCallsMe() {}\n".as_slice(),
        ),
    ])
    .unwrap();

    // 1. Barrel + tsconfig `@/api` alias resolution!
    let send_callers = ws
        .used_by("src/api/client.ts#Client.send")
        .expect("Client.send");
    assert_eq!(send_callers.len(), 1);
    assert_eq!(send_callers[0].from, "src/index.ts#start");

    // 2. Full check report:
    let report = ws.check(CheckOptions::default());

    // Orphan file detected:
    assert!(report.findings.iter().any(|f| {
        f.check == Check::Unused
            && matches!(&f.subject, Subject::File { path } if path.as_str() == "src/orphan.ts")
    }));

    // Dead method detected (and live `send` NOT flagged):
    assert!(
        report.findings.iter().any(|f| f.check == Check::Unused
            && f.subject.render() == "src/api/client.ts#Client.deadMethod")
    );
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.check == Check::Unused
                && f.subject.render() == "src/api/client.ts#Client.send")
    );

    // `localOnlyHelper` is exported in a private package and only used in `client.ts` -> `internal-only`!
    assert!(report.findings.iter().any(|f| {
        f.check == Check::InternalOnly && f.subject.render() == "src/api/client.ts#localOnlyHelper"
    }));

    // Runtime import cycle between cycleA.ts and cycleB.ts detected:
    assert!(report.findings.iter().any(|f| f.check == Check::Cyclic));

    // Unused dependency `lodash` detected, used `zod` NOT flagged:
    assert!(
        report.findings.iter().any(|f| {
            f.check == Check::UnusedDependency && f.subject.render().contains("lodash")
        })
    );
    assert!(
        !report
            .findings
            .iter()
            .any(|f| { f.check == Check::UnusedDependency && f.subject.render().contains("zod") })
    );

    // 3. Embedded client calling standalone pure analysis functions directly on `&CodeGraph`!
    let graph = ws.graph();
    let cycles_only = analyze::cyclic(graph);
    assert_eq!(cycles_only.len(), 1);

    let selective = ws.check(CheckOptions::only([Check::Cyclic, Check::UnusedDependency]));
    assert!(
        selective
            .findings
            .iter()
            .all(|f| matches!(f.check, Check::Cyclic | Check::UnusedDependency))
    );
}

#[test]
fn inline_suppression_and_config_work_through_file_source() {
    let ws = Kndo::from_memory([
        (
            "kndo.toml",
            b"[overrides]\ndisable_checks = [\"internal-only\"]\n".as_slice(),
        ),
        (
            "package.json",
            br#"{"name":"cfg-test","private":true,"main":"src/index.ts"}"#.as_slice(),
        ),
        (
            "src/index.ts",
            br#"export function main() { helper(); }
export function helper() {}
// kndo-ignore: unused
function suppressedDead() {}
function realDead() {}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let report = ws.check(CheckOptions::default());
    assert_eq!(report.suppressed, 1);
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.check == Check::InternalOnly)
    );
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.subject.render().contains("suppressedDead"))
    );
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.subject.render().contains("realDead"))
    );
}

#[test]
fn rust_cross_file_mounts_impl_methods_and_dead_code() {
    let ws = Kndo::from_memory([
        (
            "Cargo.toml",
            br#"[package]
name = "demo-app"
publish = false

[dependencies]
unused_crate = "1.0"
"#
            .as_slice(),
        ),
        (
            "src/main.rs",
            br#"mod client;
use crate::client::Client;

fn dead_helper() {}

fn main() {
    let dead_helper = 42;
    let _ = dead_helper;
    let c = Client::new();
    c.send();
}
"#
            .as_slice(),
        ),
        (
            "src/client.rs",
            br#"pub struct Client {
    pub url: String,
}

impl Client {
    pub fn new() -> Client {
        Client { url: String::new() }
    }

    pub fn send(&self) {
        let _ = &self.url;
    }

    pub fn dead_method(&self) {}
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    // `c.send()` in src/main.rs resolves through `Client::new() -> Client` to `src/client.rs#Client.send`!
    let callers = ws
        .used_by("src/client.rs#Client.send")
        .expect("Client.send");
    assert_eq!(
        callers.len(),
        1,
        "expected 1 caller for Client.send, got {callers:?}"
    );
    assert_eq!(callers[0].from, "src/main.rs#main");

    let report = ws.check(CheckOptions::default());
    let unused: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();

    assert!(
        unused.iter().any(|s| s == "src/main.rs#dead_helper"),
        "dead_helper shadowed by local must be unused; got {unused:?}"
    );
    assert!(
        unused
            .iter()
            .any(|s| s == "src/client.rs#Client.dead_method"),
        "Client.dead_method must be unused; got {unused:?}"
    );
    assert!(
        !unused.iter().any(|s| s.contains("send")),
        "Client.send is live; got {unused:?}"
    );
    assert!(report.findings.iter().any(|f| {
        f.check == Check::UnusedDependency && f.subject.render().contains("unused_crate")
    }));
}

#[test]
fn usages_name_each_reference_by_file_symbol_line_and_test() {
    let ws = Kndo::from_memory([
        (
            "Cargo.toml",
            b"[package]\nname = \"demo\"\npublish = false\n".as_slice(),
        ),
        (
            "src/lib.rs",
            b"pub mod client;\n\npub fn connect() -> client::Client {\n    client::Client::new()\n}\n"
                .as_slice(),
        ),
        (
            "src/client.rs",
            b"pub struct Client;\n\nimpl Client {\n    pub fn new() -> Client {\n        Client\n    }\n}\n"
                .as_slice(),
        ),
        (
            "tests/client.rs",
            b"use demo::client::Client;\n\n#[test]\nfn builds() {\n    let _ = Client::new();\n}\n"
                .as_slice(),
        ),
    ])
    .unwrap();

    let to_new = ws
        .usages_of("src/client.rs#Client.new")
        .expect("Client.new");
    assert_eq!(to_new.node, "src/client.rs#Client.new");
    assert_eq!(to_new.file.as_str(), "src/client.rs");
    let mut told: Vec<(String, Option<String>, Option<u32>, bool)> = to_new
        .usages
        .iter()
        .map(|l| (l.file.to_string(), l.symbol.clone(), l.line, l.in_test))
        .collect();
    told.sort();
    assert_eq!(
        told,
        [
            ("src/lib.rs".into(), Some("connect".into()), Some(4), false),
            (
                "tests/client.rs".into(),
                Some("builds".into()),
                Some(5),
                true
            ),
        ]
    );

    // `used_by` and `uses` list the same usages as selectors.
    let used_by: Vec<String> = ws
        .used_by("src/client.rs#Client.new")
        .expect("Client.new")
        .into_iter()
        .map(|e| format!("{}:{}", e.from, e.line))
        .collect();
    let listed_usages: Vec<String> = to_new
        .usages
        .iter()
        .map(|l| format!("{}:{}", l.selector(), l.line.unwrap_or(1)))
        .collect();
    assert_eq!(used_by, listed_usages);

    let from_connect = ws.usages_in("src/lib.rs#connect").expect("connect");
    let symbols: Vec<_> = from_connect
        .usages
        .iter()
        .map(|l| (l.file.as_str(), l.symbol.as_deref()))
        .collect();
    assert!(
        symbols.contains(&("src/client.rs", Some("Client.new"))),
        "{symbols:?}"
    );

    // A file's usages are its imports, with no line.
    let importers = ws.usages_of("src/client.rs").expect("client.rs");
    assert!(!importers.usages.is_empty());
    assert!(
        importers
            .usages
            .iter()
            .all(|l| l.symbol.is_none() && l.line.is_none())
    );
}

#[test]
fn jvm_java_and_kotlin_cross_language_resolution_and_dead_code() {
    let ws = Kndo::from_memory([
        (
            "build.gradle.kts",
            b"dependencies {\n  implementation(\"org.unused:ghost:1.0.0\")\n}\n".as_slice(),
        ),
        (
            "src/main/java/com/acme/Client.java",
            br#"package com.acme;

public class Client {
    public String send() {
        return "ok";
    }
    private void deadPrivate() {}
}
"#
            .as_slice(),
        ),
        (
            "src/main/kotlin/com/acme/App.kt",
            br#"package com.acme

class App(private val client: Client) {
    fun run() {
        val deadPrivate = 1
        println(deadPrivate)
        client.send()
    }
    private fun deadKotlin() {}
}

fun main() {
    val app = App(Client())
    app.run()
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    // Kotlin `client.send()` resolves across languages straight to Java `Client.send`!
    let callers = ws
        .used_by("src/main/java/com/acme/Client.java#Client.send")
        .expect("Client.send");
    assert_eq!(
        callers.len(),
        1,
        "expected Kotlin caller of Java Client.send, got {callers:?}"
    );
    assert_eq!(callers[0].from, "src/main/kotlin/com/acme/App.kt#App.run");

    let report = ws.check(CheckOptions::default());
    let unused: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();

    assert!(
        unused
            .iter()
            .any(|s| s == "src/main/java/com/acme/Client.java#Client.deadPrivate"),
        "Java deadPrivate must be unused; got {unused:?}"
    );
    assert!(
        unused
            .iter()
            .any(|s| s == "src/main/kotlin/com/acme/App.kt#App.deadKotlin"),
        "Kotlin deadKotlin must be unused; got {unused:?}"
    );
    assert!(!unused.iter().any(|s| s.contains("send")));
    assert!(report.findings.iter().any(|f| {
        f.check == Check::UnusedDependency && f.subject.render().contains("org.unused:ghost")
    }));
}

#[test]
fn disk_cache_warm_matches_no_cache_and_recovers_from_corruption() {
    use kndo::{CacheConfig, DiskSource};

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{"name":"cache-demo","private":true,"main":"src/index.ts"}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("src/index.ts"),
        "import { live } from './util';\nexport function main() { live(); }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/util.ts"),
        "export function live() {}\nexport function dead() {}\n",
    )
    .unwrap();
    std::fs::write(root.join("src/extra.ts"), "export const ANSWER = 42;\n").unwrap();

    // 1. Cold run populates `.kndo/cache/ir-v1.bin`.
    let cold = Kndo::open(root).unwrap();
    assert_eq!(cold.graph().cache_stats.hits, 0);
    assert_eq!(cold.graph().cache_stats.misses, 3);
    let cold_json = serde_json::to_string(&cold.check(CheckOptions::default())).unwrap();
    assert!(root.join(".kndo/cache/ir-v1.bin").exists());

    // 2. Warm run gets 100% hits and produces byte-identical JSON to cold AND `--no-cache`.
    let warm = Kndo::open(root).unwrap();
    assert_eq!(warm.graph().cache_stats.hits, 3);
    assert_eq!(warm.graph().cache_stats.misses, 0);
    let warm_json = serde_json::to_string(&warm.check(CheckOptions::default())).unwrap();

    let no_cache = Kndo::builder()
        .source(DiskSource::new(root).unwrap())
        .no_cache()
        .build()
        .unwrap();
    assert_eq!(no_cache.graph().cache_stats.hits, 0);
    assert_eq!(no_cache.graph().cache_stats.misses, 3);
    let no_cache_json = serde_json::to_string(&no_cache.check(CheckOptions::default())).unwrap();

    assert_eq!(cold_json, warm_json);
    assert_eq!(warm_json, no_cache_json);

    // 3. Edit 1 file -> 2 hits, 1 miss, updated findings match `--no-cache` byte-for-byte.
    std::fs::write(
        root.join("src/index.ts"),
        "import { live, dead } from './util';\nexport function main() { live(); dead(); }\n",
    )
    .unwrap();

    let edited = Kndo::open(root).unwrap();
    assert_eq!(edited.graph().cache_stats.hits, 2);
    assert_eq!(edited.graph().cache_stats.misses, 1);
    let edited_report = edited.check(CheckOptions::default());
    assert!(
        !edited_report
            .findings
            .iter()
            .any(|f| f.subject.render() == "src/util.ts#dead"),
        "dead() should now be live after edit"
    );

    let edited_no_cache = Kndo::builder()
        .source(DiskSource::new(root).unwrap())
        .cache(CacheConfig::Disabled)
        .build()
        .unwrap();
    assert_eq!(
        serde_json::to_string(&edited_report).unwrap(),
        serde_json::to_string(&edited_no_cache.check(CheckOptions::default())).unwrap()
    );

    // 4. Corrupt cache file -> falls back cleanly, matches `--no-cache`, and self-heals on disk.
    std::fs::write(
        root.join(".kndo/cache/ir-v1.bin"),
        b"KNDOIR01corrupted-bytes",
    )
    .unwrap();
    let recovered = Kndo::open(root).unwrap();
    assert_eq!(recovered.graph().cache_stats.hits, 0);
    assert_eq!(recovered.graph().cache_stats.misses, 3);
    assert_eq!(
        serde_json::to_string(&recovered.check(CheckOptions::default())).unwrap(),
        serde_json::to_string(&edited_no_cache.check(CheckOptions::default())).unwrap()
    );

    let healed = Kndo::open(root).unwrap();
    assert_eq!(healed.graph().cache_stats.hits, 3);
    assert_eq!(healed.graph().cache_stats.misses, 0);
}

#[test]
fn memory_cache_reuses_unchanged_files_for_embedded_clients() {
    use kndo::{CacheConfig, MemoryIrCache, MemorySource};
    use std::sync::Arc;

    let mem_cache = Arc::new(MemoryIrCache::new());

    let src1 = MemorySource::new()
        .with_file(
            "package.json",
            r#"{"name":"mem","private":true,"main":"src/a.ts"}"#,
        )
        .with_file(
            "src/a.ts",
            "import { b } from './b'; export function main() { b(); }",
        )
        .with_file(
            "src/b.ts",
            "export function b() {} export function unusedB() {}",
        );

    let ws1 = Kndo::builder()
        .source(src1)
        .cache(CacheConfig::Custom(mem_cache.clone()))
        .build()
        .unwrap();
    assert_eq!(ws1.graph().cache_stats.hits, 0);
    assert_eq!(ws1.graph().cache_stats.misses, 2);

    // Change only `src/a.ts` -> `src/b.ts` must hit the in-memory cache!
    let src2 = MemorySource::new()
        .with_file(
            "package.json",
            r#"{"name":"mem","private":true,"main":"src/a.ts"}"#,
        )
        .with_file(
            "src/a.ts",
            "import { b, unusedB } from './b'; export function main() { b(); unusedB(); }",
        )
        .with_file(
            "src/b.ts",
            "export function b() {} export function unusedB() {}",
        );

    let ws2 = Kndo::builder()
        .source(src2)
        .cache(CacheConfig::Custom(mem_cache.clone()))
        .build()
        .unwrap();
    assert_eq!(ws2.graph().cache_stats.hits, 1);
    assert_eq!(ws2.graph().cache_stats.misses, 1);
    assert!(
        ws2.check(CheckOptions::default())
            .findings
            .iter()
            .all(|f| !f.subject.render().contains("unusedB"))
    );
}

#[test]
fn python_barrels_types_shadowing_and_dead_code() {
    let ws = Kndo::from_memory([
        (
            "pyproject.toml",
            br#"[project]
name = "myapp"
dependencies = ["requests>=2.31", "PyYAML>=6.0"]

[project.scripts]
myapp = "myapp.cli:main"
"#
            .as_slice(),
        ),
        (
            "src/myapp/__init__.py",
            b"from .client import Client\n__all__ = ['Client']\n".as_slice(),
        ),
        (
            "src/myapp/client.py",
            br#"import requests

class Client:
    def __init__(self) -> None:
        pass

    def send(self) -> None:
        requests.get("https://example.com")

    def _unused_private(self) -> None:
        pass
"#
            .as_slice(),
        ),
        (
            "src/myapp/cli.py",
            br#"from myapp import Client

def _dead_helper() -> None:
    pass

def main() -> None:
    _dead_helper = 1
    print(_dead_helper)
    c: Client = Client()
    c.send()
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    // `c.send()` in cli.py must resolve through `src/myapp/__init__.py` barrel straight to `client.py#Client.send`!
    let callers = ws
        .used_by("src/myapp/client.py#Client.send")
        .expect("Client.send");
    assert_eq!(
        callers.len(),
        1,
        "expected caller of Client.send, got {callers:?}"
    );
    assert_eq!(callers[0].from, "src/myapp/cli.py#main");

    let report = ws.check(CheckOptions::default());
    let unused: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();

    assert!(
        unused.iter().any(|s| s == "src/myapp/cli.py#_dead_helper"),
        "_dead_helper must be unused (local shadowed it); got {unused:?}"
    );
    assert!(
        unused
            .iter()
            .any(|s| s == "src/myapp/client.py#Client._unused_private"),
        "_unused_private must be unused; got {unused:?}"
    );
    assert!(!unused.iter().any(|s| s.contains("send")));
    assert!(!unused.iter().any(|s| s.contains("__init__")));

    // Unused dependency `PyYAML` flagged, used `requests` NOT flagged!
    assert!(
        report.findings.iter().any(|f| {
            f.check == Check::UnusedDependency && f.subject.render().contains("PyYAML")
        })
    );
    assert!(!report.findings.iter().any(|f| {
        f.check == Check::UnusedDependency && f.subject.render().contains("requests")
    }));
}

#[test]
fn swift_co_compilation_extensions_and_dead_code() {
    let ws = Kndo::from_memory([
        (
            "Package.swift",
            br#"// swift-tools-version: 5.9
import PackageDescription
let package = Package(
    name: "Demo",
    dependencies: [.package(url: "https://github.com/org/UnusedKit.git", from: "1.0.0")],
    targets: [
        .executableTarget(name: "App")
    ]
)
"#
            .as_slice(),
        ),
        (
            "Sources/App/Client.swift",
            br#"public struct Client {
    public init() {}
    public func send() {}
    private func deadPrivate() {}
}
"#
            .as_slice(),
        ),
        (
            "Sources/App/Client+Ping.swift",
            br#"extension Client {
    public func ping() {
        self.send()
    }
}
"#
            .as_slice(),
        ),
        (
            "Sources/App/Main.swift",
            br#"@main
struct AppMain {
    static func main() {
        let deadHelper = 1
        print(deadHelper)
        let client: Client = Client()
        client.ping()
    }
}

private func deadHelper() {}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    // `client.ping()` in Main.swift resolves across files to out-of-body extension `Client.ping`,
    // and `self.send()` inside the extension resolves to `Client.send` in `Client.swift`!
    let ping_callers = ws
        .used_by("Sources/App/Client+Ping.swift#Client.ping")
        .expect("Client.ping");
    assert_eq!(
        ping_callers.len(),
        1,
        "expected caller of Client.ping, got {ping_callers:?}"
    );
    assert_eq!(ping_callers[0].from, "Sources/App/Main.swift#AppMain.main");

    let send_callers = ws
        .used_by("Sources/App/Client.swift#Client.send")
        .expect("Client.send");
    assert_eq!(
        send_callers.len(),
        1,
        "expected caller of Client.send, got {send_callers:?}"
    );
    assert_eq!(
        send_callers[0].from,
        "Sources/App/Client+Ping.swift#Client.ping"
    );

    let report = ws.check(CheckOptions::default());
    let unused: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();

    assert!(
        unused
            .iter()
            .any(|s| s == "Sources/App/Client.swift#Client.deadPrivate"),
        "deadPrivate must be unused; got {unused:?}"
    );
    assert!(
        unused
            .iter()
            .any(|s| s == "Sources/App/Main.swift#deadHelper"),
        "deadHelper must be unused; got {unused:?}"
    );
    assert!(
        !unused
            .iter()
            .any(|s| s.contains("send") || s.contains("ping"))
    );
    assert!(report.findings.iter().any(|f| {
        f.check == Check::UnusedDependency && f.subject.render().contains("UnusedKit")
    }));
}

#[test]
fn html_css_and_ts_cross_language_graph_and_dead_styles() {
    let ws = Kndo::from_memory([
        (
            "index.html",
            br#"<!doctype html>
<html>
  <head><link rel="stylesheet" href="./styles/app.css"></head>
  <body>
    <button class="btn">Click</button>
    <script type="module" src="/src/main.ts"></script>
  </body>
</html>
"#
            .as_slice(),
        ),
        (
            "styles/tokens.css",
            br#":root {
  --brand: #0055ff;
  --dead-token: #999;
}
"#
            .as_slice(),
        ),
        (
            "styles/app.css",
            br#"@import "./tokens.css";
@keyframes fadeIn { from { opacity: 0; } to { opacity: 1; } }
@keyframes deadSpin { from { opacity: 0; } to { opacity: 1; } }

.btn {
  color: var(--brand);
  animation: fadeIn 200ms linear;
}
.unused-card {
  display: block;
}
"#
            .as_slice(),
        ),
        ("styles/orphan.css", b".orphan { color: red; }\n".as_slice()),
        (
            "src/main.ts",
            b"export function boot() { console.log('hi'); }\nboot();\n".as_slice(),
        ),
    ])
    .unwrap();

    // `index.html` links directly to `styles/app.css#btn`, and the `.btn` rule uses `styles/tokens.css#--brand`!
    let btn_users = ws.used_by("styles/app.css#btn").expect("btn symbol");
    assert_eq!(
        btn_users.len(),
        1,
        "expected index.html using .btn, got {btn_users:?}"
    );
    assert_eq!(btn_users[0].from, "index.html");

    let token_users = ws
        .used_by("styles/tokens.css#--brand")
        .expect("--brand token");
    assert_eq!(
        token_users.len(),
        1,
        "expected .btn using --brand, got {token_users:?}"
    );
    assert_eq!(token_users[0].from, "styles/app.css#btn");

    let report = ws.check(CheckOptions::default());
    let unused: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();

    assert!(
        unused.iter().any(|s| s == "styles/orphan.css"),
        "orphan.css must be unused; got {unused:?}"
    );
    assert!(
        unused.iter().any(|s| s == "styles/tokens.css#--dead-token"),
        "--dead-token must be unused; got {unused:?}"
    );
    assert!(
        unused.iter().any(|s| s == "styles/app.css#deadSpin"),
        "deadSpin keyframe must be unused; got {unused:?}"
    );
    assert!(
        unused.iter().any(|s| s == "styles/app.css#unused-card"),
        ".unused-card must be unused; got {unused:?}"
    );
    assert!(!unused.iter().any(|s| s.ends_with("#btn")
        || s.ends_with("#--brand")
        || s.ends_with("#fadeIn")
        || s == "src/main.ts"));

    // Each language by the name people write, most files first, and the
    // languages together count every reference the graph counts.
    let languages = ws.resolution_by_language();
    let named: Vec<(&str, u64)> = languages
        .iter()
        .map(|l| (l.language.as_str(), l.files))
        .collect();
    assert_eq!(named, [("CSS", 3), ("TypeScript", 1), ("HTML", 1)]);
    let mut total = kndo::ResolutionStats::default();
    for language in &languages {
        total.add(&language.resolution);
    }
    assert_eq!(total, ws.health().resolution);
}

#[test]
fn duplicate_check_detects_alpha_renamed_type2_clones() {
    let ws = Kndo::from_memory([
        (
            "package.json",
            br#"{"name":"dup-demo","private":true,"main":"src/index.ts"}"#.as_slice(),
        ),
        (
            "src/index.ts",
            br#"export function calcPriceA(items: number[], tax: number): number {
    let total = 0;
    for (let i = 0; i < items.length; i++) {
        if (items[i] > 0) {
            total += items[i] * (1 + tax);
        }
    }
    return total;
}

export function calcPriceB(values: number[], rate: number): number {
    let sum = 0;
    for (let j = 0; j < values.length; j++) {
        if (values[j] > 0) {
            sum += values[j] * (1 + rate);
        }
    }
    return sum;
}

export function differentLogic(items: number[]): number {
    let total = 1;
    for (let i = 0; i < items.length; i++) {
        if (items[i] > 10) {
            total *= items[i];
        }
    }
    return total;
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let liveness = analyze::compute_liveness(ws.graph(), ws.active_packs());
    let unused = analyze::compute_unused_code(ws.graph(), &liveness, ws.active_packs());
    let dups = analyze::duplicate(ws.graph(), &liveness, &unused);
    assert_eq!(
        dups.len(),
        1,
        "expected exactly 1 duplicate finding, got {dups:?}"
    );
    assert_eq!(dups[0].check, Check::Duplicate);
    assert_eq!(dups[0].subject.render(), "src/index.ts#calcPriceB");
}

#[test]
fn coverage_ingestion_and_untested_crap_checks_work_across_formats() {
    use kndo::ProjectPath;
    use kndo::analyze::CoverageMap;

    // 1. Verify all 4 coverage parsers (LCOV, GoCover, Cobertura XML, JaCoCo XML) via auto-detect.
    let lcov = "SF:/ci/build/src/app.ts\nDA:1,1\nDA:2,0\nend_of_record\n";
    let gocov = "mode: set\ngithub.com/acme/repo/pkg/calc.go:10.1,12.2 2 0\n";
    let cobertura = r#"<?xml version="1.0"?><coverage><packages><package><classes>
<class filename="src/app.py"><lines><line number="5" hits="0"/><line number="6" hits="3"/></lines></class>
</classes></package></packages></coverage>"#;
    let jacoco = r#"<?xml version="1.0"?><report name="demo"><package name="com/acme">
<sourcefile name="Svc.java"><line nr="12" mi="4" ci="0"/><line nr="13" mi="0" ci="5"/></sourcefile>
</package></report>"#;

    let mut merged = CoverageMap::new();
    for raw in [lcov, gocov, cobertura, jacoco] {
        merged.merge(CoverageMap::from_auto(raw));
    }
    assert_eq!(
        merged.span_coverage(&ProjectPath::new("src/app.ts"), 1, 2),
        (1, 2)
    );
    assert_eq!(
        merged.span_coverage(&ProjectPath::new("pkg/calc.go"), 10, 12),
        (0, 3)
    );
    assert_eq!(
        merged.span_coverage(&ProjectPath::new("src/app.py"), 5, 6),
        (1, 2)
    );
    assert_eq!(
        merged.span_coverage(&ProjectPath::new("src/main/java/com/acme/Svc.java"), 12, 13),
        (1, 2)
    );

    // 2. End-to-end Untested + CRAP check on a TS module with one complex uncovered function
    //    and one fully covered function.
    let ws = Kndo::from_memory([
        (
            "package.json",
            br#"{"name":"cov-demo","private":true,"main":"src/app.ts"}"#.as_slice(),
        ),
        (
            "src/app.ts",
            br#"export function riskyUncovered(a: number, b: number, c: number): number {
    if (a > 0 && b > 0) {
        if (c > 0 || a > 10) {
            for (let i = 0; i < a; i++) {
                if (i % 2 === 0) return i + b;
            }
        }
    }
    return a + b + c;
}

export function wellTested(a: number): number {
    if (a > 0) {
        return a * 2;
    }
    return 0;
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    // `riskyUncovered` (lines 1..=10): 0 hits; `wellTested` (lines 12..=17): covered!
    let lcov_report = "\
SF:src/app.ts
DA:2,0
DA:3,0
DA:4,0
DA:5,0
DA:9,0
DA:13,5
DA:14,5
DA:16,5
end_of_record
";
    let cov = CoverageMap::from_auto(lcov_report);
    let report = ws.check(CheckOptions::only([Check::Untested, Check::Crap]).with_coverage(cov));

    assert!(
        report.findings.iter().any(
            |f| f.check == Check::Untested && f.subject.render() == "src/app.ts#riskyUncovered"
        ),
        "riskyUncovered must be flagged Untested; got {:?}",
        report.findings
    );
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.check == Check::Crap && f.subject.render() == "src/app.ts#riskyUncovered"),
        "riskyUncovered must be flagged Crap (cyclomatic >= 6, cov=0%); got {:?}",
        report.findings
    );
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.subject.render() == "src/app.ts#wellTested"),
        "wellTested must not be flagged Untested or Crap"
    );
}

#[test]
fn framework_rule_packs_work_via_kndo_toml_extends_and_rust_api() {
    let ws = Kndo::from_memory([
        ("kndo.toml", b"[pack]\nextends = [\"fastapi\"]\n".as_slice()),
        ("pyproject.toml", b"[project]\nname = \"api\"\n".as_slice()),
        (
            "src/api/routes.py",
            br#"@app.get("/health")
def health_endpoint() -> str:
    return _helper()

def _helper() -> str:
    return "ok"

def _truly_dead() -> None:
    pass
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let report = ws.check(CheckOptions::only([Check::Unused]));
    let unused: Vec<_> = report.findings.iter().map(|f| f.subject.render()).collect();

    assert!(
        !unused
            .iter()
            .any(|s| s.contains("health_endpoint") || s.contains("_helper")),
        "FastAPI pack must keep @app.get handler and its callee alive; got {unused:?}"
    );
    assert!(
        unused.iter().any(|s| s == "src/api/routes.py#_truly_dead"),
        "_truly_dead must still be reported unused; got {unused:?}"
    );

    // Also verify programmatic lookup of built-in packs works cleanly.
    assert!(kndo::rule_packs::by_id("spring").is_some());
    assert!(kndo::rule_packs::by_id("swiftui").is_some());
}

#[test]
fn external_rule_packs_load_from_toml_and_json_files() {
    let toml_pack = br#"[pack]
id = "acme-jobs"

[[liveness]]
id = "acme:cron-job"
effect = "production-root"
[liveness.trigger]
marker = "*CronJob*"

[[liveness]]
id = "acme:handler-name"
effect = "production-root"
[liveness.trigger.name]
pattern = "handle_*"
roles = []
"#;

    let json_pack = r#"{
  "pack": { "id": "acme-json" },
  "liveness": [
    {
      "id": "acme:json-root",
      "trigger": { "marker": "*Webhook*" },
      "effect": "production-root"
    }
  ]
}"#;
    let parsed_json = kndo::parse_rule_pack(json_pack, "acme.json").unwrap();
    assert_eq!(parsed_json.pack.id, "acme-json");
    assert_eq!(parsed_json.liveness.len(), 1);

    let ws = Kndo::from_memory([
        (
            "kndo.toml",
            b"[pack]\nextends = [\"./packs/acme-jobs.toml\"]\n".as_slice(),
        ),
        ("packs/acme-jobs.toml", toml_pack.as_slice()),
        ("pyproject.toml", b"[project]\nname = \"jobs\"\n".as_slice()),
        (
            "src/jobs/worker.py",
            br#"@CronJob("0 * * * *")
def sync_billing() -> None:
    _run_sync()

def _run_sync() -> None:
    pass

def handle_event() -> None:
    pass

def _orphan() -> None:
    pass
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let report = ws.check(CheckOptions::only([Check::Unused]));
    let unused: Vec<_> = report.findings.iter().map(|f| f.subject.render()).collect();

    assert!(
        !unused.iter().any(|s| s.contains("sync_billing")
            || s.contains("_run_sync")
            || s.contains("handle_event")),
        "external TOML RulePack must keep decorated and name-matched roots alive; got {unused:?}"
    );
    assert!(
        unused.iter().any(|s| s == "src/jobs/worker.py#_orphan"),
        "_orphan must remain unused; got {unused:?}"
    );
}

#[test]
fn untyped_duck_typing_iterator_elements_wrappers_and_inherited_fields_resolve() {
    // 1. Untyped Python parameter resolved via multi-member duck-type intersection!
    let py_ws = Kndo::from_memory([
        ("pyproject.toml", b"[project]\nname = \"web\"\n".as_slice()),
        (
            "src/web/app.py",
            br#"class Router:
    def route(self, path: str) -> None:
        pass
    def register_blueprint(self, bp: str) -> None:
        pass

class OtherThing:
    def route(self, path: str) -> None:
        pass
"#
            .as_slice(),
        ),
        (
            "src/web/views.py",
            br#"def setup(app):
    app.route("/home")
    app.register_blueprint("admin")
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    // `app` has zero type annotations, `route` exists on both `Router` and `OtherThing`,
    // yet intersecting `{route, register_blueprint}` uniquely identifies `Router`!
    let route_callers = py_ws
        .used_by("src/web/app.py#Router.route")
        .expect("Router.route");
    assert_eq!(
        route_callers.len(),
        1,
        "expected duck-typed caller of Router.route, got {route_callers:?}"
    );
    assert_eq!(route_callers[0].from, "src/web/views.py#setup");

    let bp_callers = py_ws
        .used_by("src/web/app.py#Router.register_blueprint")
        .expect("Router.register_blueprint");
    assert_eq!(bp_callers.len(), 1);
    assert_eq!(bp_callers[0].from, "src/web/views.py#setup");

    // 2. Rust `for item in &holder.items` (ElementOf) and `.unwrap()` transparent wrapper!
    let rs_ws = Kndo::from_memory([
        (
            "Cargo.toml",
            b"[package]\nname = \"iterdemo\"\npublish = false\n".as_slice(),
        ),
        (
            "src/main.rs",
            br#"struct Item;
impl Item {
    fn render(&self) {}
}

struct Holder {
    items: Vec<Item>,
}

fn find_item() -> Option<Item> {
    Some(Item)
}

fn main() {
    let h = Holder { items: Vec::new() };
    for it in &h.items {
        it.render();
    }
    let one = find_item().unwrap();
    one.render();
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let render_callers = rs_ws
        .used_by("src/main.rs#Item.render")
        .expect("Item.render");
    assert_eq!(
        render_callers.len(),
        2,
        "expected both `for it in &h.items` and `find_item().unwrap()` to resolve to Item.render, got {render_callers:?}"
    );
}

#[test]
fn rust_custom_bin_root_macro_fragments_generic_bounds_and_direct_deps() {
    let ws = Kndo::from_memory([
        (
            "Cargo.toml",
            br#"[package]
name = "custom-rg"
publish = false

[[bin]]
name = "crg"
path = "crates/core/main.rs"

[dependencies]
log = "0.4"
"#
            .as_slice(),
        ),
        (
            "crates/core/macros.rs",
            br#"macro_rules! harness {
    ($name:ident, $body:expr) => { $body };
}
"#
            .as_slice(),
        ),
        (
            "crates/core/flags/mod.rs",
            br#"pub mod defs;

enum Category {
    Search,
}

pub trait Worker {
    type Output;
    fn run(&self) -> Self::Output;
}
"#
            .as_slice(),
        ),
        (
            "crates/core/flags/defs.rs",
            br#"use crate::flags::{Category, Worker};

pub fn helper_in_macro() -> i32 {
    let _ = Category::Search;
    42
}

pub fn execute<W: Worker>(w: W) -> W::Output {
    log::debug!("running worker");
    assert_eq!(helper_in_macro(), 42);
    w.run()
}

pub fn unused_dead_fn() {}
"#
            .as_slice(),
        ),
        (
            "crates/core/main.rs",
            br#"#[macro_use]
mod macros;
mod flags;

use crate::flags::defs::execute;

struct Runner;
impl flags::Worker for Runner {
    type Output = i32;
    fn run(&self) -> i32 { 1 }
}

harness!(smoke_test, |r: Runner| {
    let _ = execute(r);
});

fn main() {
    let _ = execute(Runner);
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    // 1. Function called ONLY inside `assert_eq!(...)` is traced cleanly via EmbeddedFragment!
    let helper_callers = ws
        .used_by("crates/core/flags/defs.rs#helper_in_macro")
        .expect("helper_in_macro");
    assert_eq!(helper_callers.len(), 1);
    assert_eq!(helper_callers[0].from, "crates/core/flags/defs.rs#execute");

    // 2. Generic bound `<W: Worker>` resolves `w.run()` and `W::Output` to the trait!
    let run_callers = ws
        .used_by("crates/core/flags/mod.rs#Worker.run")
        .expect("Worker.run");
    assert_eq!(run_callers.len(), 1);
    assert_eq!(run_callers[0].from, "crates/core/flags/defs.rs#execute");

    // 3. `harness!` resolves to `crates/core/macros.rs#harness` and its closure body traces `execute`!
    let harness_callers = ws
        .used_by("crates/core/macros.rs#harness")
        .expect("harness macro");
    assert_eq!(harness_callers.len(), 1);

    // 4. Private parent-module `enum Category` resolves from child `flags/defs.rs`, and
    //    `log::debug!` resolves via `implicit_dependency_roots` -> ZERO ambiguous refs!
    let ambig: Vec<String> = ws
        .graph()
        .files
        .iter()
        .flat_map(|f| {
            f.ref_resolutions
                .iter()
                .enumerate()
                .filter_map(move |(i, res)| {
                    if res.is_ambiguous() {
                        let r = &f.ir.references[i];
                        Some(format!(
                            "{}:{} {} ({:?})",
                            f.path,
                            f.line_of(r.span.start),
                            r.name,
                            r.receiver
                        ))
                    } else {
                        None
                    }
                })
        })
        .collect();
    assert!(
        ambig.is_empty(),
        "expected 0 ambiguous refs, got: {ambig:?}"
    );

    // 5. Real unused function is still flagged while macro-called helper is alive.
    let report = ws.check(CheckOptions::only([Check::Unused]));
    let names: Vec<String> = report.findings.iter().map(|f| f.subject.render()).collect();
    assert!(names.iter().any(|n| n.ends_with("#unused_dead_fn")));
    assert!(!names.iter().any(|n| n.ends_with("#helper_in_macro")));
}

#[test]
fn rust_workspace_renamed_lib_dev_only_crates_paths_macros_and_semantics() {
    let ws = Kndo::from_memory([
        (
            "Cargo.toml",
            br#"[workspace]
members = ["crates/design", "crates/app", "crates/testkit"]
"#
            .as_slice(),
        ),
        // Renamed `[lib] name = "surco"` inside package `acme-design`
        (
            "crates/design/Cargo.toml",
            br#"[package]
name = "acme-design"
version = "0.1.0"
edition = "2021"

[lib]
name = "surco"

[dependencies]
serde = "1"
"#
            .as_slice(),
        ),
        (
            "crates/design/src/lib.rs",
            br#"pub mod format;
pub mod styles;

#[derive(serde::Serialize)]
pub struct Stats {
    pub total: u32,
    pub cached: u32,
}

#[cfg(test)]
pub(crate) mod fixtures;
"#
            .as_slice(),
        ),
        (
            "crates/design/src/styles.rs",
            br#"pub const COPY_JS: &str = include_str!("copy.js");

pub struct Width;
impl Width {
    const FLOOR: usize = 8;
    pub fn clamp(n: usize) -> usize {
        n.max(Self::FLOOR)
    }
}
"#
            .as_slice(),
        ),
        (
            "crates/design/src/copy.js",
            b"console.log('copy');\n".as_slice(),
        ),
        (
            "crates/design/src/format.rs",
            br#"pub(crate) fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(serde::Serialize)]
pub struct Row {
    #[serde(skip_serializing_if = "super::format::is_false")]
    pub hidden: bool,
}
"#
            .as_slice(),
        ),
        (
            "crates/design/src/fixtures.rs",
            br#"pub fn fixture_helper() -> u32 {
    42
}
"#
            .as_slice(),
        ),
        // Dev-only workspace crate (unpublished, only in `[dev-dependencies]`)
        (
            "crates/testkit/Cargo.toml",
            br#"[package]
name = "acme-testkit"
version = "0.1.0"
edition = "2021"
publish = false
"#
            .as_slice(),
        ),
        (
            "crates/testkit/src/lib.rs",
            br#"pub fn run_bin() {}

#[macro_export]
macro_rules! invoke_bin {
    () => {
        $crate::run_bin()
    };
}
"#
            .as_slice(),
        ),
        // Main application crate exercising all Rust edge cases + genuine dead code
        (
            "crates/app/Cargo.toml",
            br#"[package]
name = "acme-app"
version = "0.1.0"
edition = "2021"
publish = false

[[bin]]
name = "acme"
path = "src/main.rs"

[dependencies]
acme-design = { path = "../design" }

[dev-dependencies]
acme-testkit = { path = "../testkit" }
"#
            .as_slice(),
        ),
        (
            "crates/app/src/main.rs",
            br#"mod action;
mod painter;
mod vendor;

use crate::action::{self, Payload};
use surco::styles::Width;
use surco::Stats;

enum Mark {
    Good,
    Bad,
}

const WIDTH: usize = 12;
const BANNER: &str = "ok";

pub struct ExposedRet;
pub fn make_exposed() -> ExposedRet {
    ExposedRet
}

pub fn truly_internal_only() -> u32 {
    7
}

fn truly_dead_fn() -> u32 {
    99
}

struct Wire(u32);
pub struct PublicModel(u32);

impl From<Wire> for PublicModel {
    fn from(w: Wire) -> Self {
        PublicModel(w.0)
    }
}

struct Read {
    text: String,
}
impl Read {
    fn spoken(&self) -> &str {
        &self.text
    }
    fn open() -> Option<Self> {
        Some(Read {
            text: String::new(),
        })
    }
}

fn tools(flag: bool) -> Option<u32> {
    flag.then_some(1)
}

#[cfg(unix)]
fn platform_sync() {}
#[cfg(not(unix))]
fn platform_sync() {}

fn main() {
    use Mark::{Bad, Good};
    let _ = (Good, Bad);
    let painter = painter::Painter;
    painter::paint(painter);
    let p = Payload { name: String::from("x"), count: 1 };
    let Payload { name, count } = p;
    let _ = format!("{BANNER} {name:<WIDTH$} {count}");
    if let Some(tools) = tools(true) {
        let _ = tools;
    }
    let _ = action::of_command();
    let _ = crate::vendor::check();
    let _ = Width::clamp(4);
    let _ = Stats { total: 1, cached: 0 };
    let _ = PublicModel::from(Wire(1));
    let _ = make_exposed();
    let _ = truly_internal_only();
    platform_sync();
    if let Some(r) = Read::open() {
        let _ = r.spoken();
    }
    let _ = (|| -> Option<&str> {
        let r = Read::open()?;
        Some(r.spoken())
    })();
}

#[cfg(test)]
mod tests {
    use super::platform_sync;
    #[test]
    fn smoke() {
        platform_sync();
    }
}
"#
            .as_slice(),
        ),
        (
            "crates/app/src/action.rs",
            br#"pub(crate) struct Payload {
    pub(crate) name: String,
    pub(crate) count: usize,
}

pub(crate) fn of_command() -> u32 {
    1
}
"#
            .as_slice(),
        ),
        (
            "crates/app/src/painter.rs",
            br#"pub(crate) struct Painter;

pub(crate) fn paint(_p: Painter) {}
"#
            .as_slice(),
        ),
        // Rust module named `vendor` must NOT be dropped by Go's `ignored_dirs`
        (
            "crates/app/src/vendor.rs",
            br#"pub(crate) fn check() -> bool {
    true
}

#[cfg(test)]
mod tests;
"#
            .as_slice(),
        ),
        (
            "crates/app/src/vendor/tests.rs",
            br#"use super::check;
#[test]
fn vendor_works() {
    assert!(check());
}
"#
            .as_slice(),
        ),
        // Integration test crate root mounting `mod common;` and `#[path = "..."] mod stub;`
        (
            "crates/app/tests/integration.rs",
            br#"mod common;
#[path = "helpers/stub.rs"]
mod stub;
use stub::make_stub;

#[test]
fn runs() {
    common::setup();
    let _ = make_stub();
    acme_testkit::invoke_bin!();
}
"#
            .as_slice(),
        ),
        (
            "crates/app/tests/common.rs",
            b"pub fn setup() {}\n".as_slice(),
        ),
        (
            "crates/app/tests/helpers/stub.rs",
            b"pub fn make_stub() -> u32 { 1 }\n".as_slice(),
        ),
        // Golden HTML fixture must not be flagged as an unused web page
        (
            "crates/design/goldens/card.html",
            b"<div>golden</div>\n".as_slice(),
        ),
    ])
    .unwrap();

    let report = ws.check(CheckOptions::default());

    let unresolved: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::UnresolvedImport)
        .collect();
    assert!(
        unresolved.is_empty(),
        "expected 0 unresolved imports, got {unresolved:?}"
    );

    let undeclared: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::UndeclaredDependency)
        .collect();
    assert!(
        undeclared.is_empty(),
        "expected 0 undeclared dependencies, got {undeclared:?}"
    );

    let leaks: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::PrivateTypeLeak)
        .collect();
    assert!(
        leaks.is_empty(),
        "impl From<PrivateWire> for PublicModel must not trigger private-type-leak: {leaks:?}"
    );

    let test_only: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::TestOnly)
        .collect();
    assert!(
        test_only.is_empty(),
        "expected 0 test-only findings (testkit, fixtures, tests.rs, action, painter all handled), got {test_only:?}"
    );

    let unused: Vec<String> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    assert_eq!(
        unused,
        vec!["crates/app/src/main.rs#truly_dead_fn".to_string()],
        "ONLY truly_dead_fn should be unused (all serde fields, format captures, destructuring, include_str, goldens, Self::FLOOR, Read::spoken, #[cfg] siblings, $crate::run_bin must be live)"
    );

    let internal_only: Vec<String> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::InternalOnly)
        .map(|f| f.subject.render())
        .collect();
    // `make_exposed` is internal-only itself, so narrowing it leaves the type it
    // returns unexposed: the two narrow together.
    let internal_only_finding = |name: &str| {
        report
            .findings
            .iter()
            .find(|f| f.check == Check::InternalOnly && f.subject.render() == name)
            .unwrap_or_else(|| panic!("{name} must be internal-only: {internal_only:?}"))
    };
    let make_exposed = internal_only_finding("crates/app/src/main.rs#make_exposed");
    assert_eq!(
        internal_only_finding("crates/app/src/main.rs#ExposedRet").depends_on,
        std::slice::from_ref(&make_exposed.id),
        "ExposedRet, returned by pub fn make_exposed, narrows only with it"
    );
    assert!(
        internal_only
            .iter()
            .any(|s| s == "crates/app/src/main.rs#truly_internal_only"),
        "truly_internal_only MUST be caught as internal-only: {internal_only:?}"
    );
}

#[test]
fn rust_tuple_struct_patterns_reexports_proc_macro_and_trait_dispatch() {
    let ws = Kndo::from_memory([
        (
            "Cargo.toml",
            br#"[package]
name = "demo"
version = "0.1.0"
edition = "2024"

[dependencies]
serde = "1"
"#
            .as_slice(),
        ),
        (
            "src/main.rs",
            br#"mod traits;
mod impls;
mod holder;
mod sub;
pub(crate) use sub::run_inner;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use traits::FormatAscii;

#[derive(thiserror::Error)]
enum AppError {
    #[error("{}", format_err_msg())]
    Io(#[from] std::io::Error),
}
fn format_err_msg() -> &'static str { "io" }

#[derive(serde::Deserialize)]
#[schemars(transform = strip_legacy)]
struct Payload {
    #[serde(default = "default_name")]
    name: String,
}

fn strip_legacy(_s: &mut ()) {}
fn default_name() -> String { String::new() }

struct Inner {
    rate_limit: Option<u64>,
}
impl Inner {
    fn fresh_sha(&mut self) -> u64 {
        self.rate_limit.unwrap_or(0)
    }
}

struct Handle(Arc<Mutex<Inner>>);
impl Handle {
    fn touch(&self) -> u64 {
        self.0.lock().unwrap().rate_limit = Some(1);
        let mut inner = self.0.lock().unwrap();
        inner.fresh_sha()
    }
}

struct Guarded {
    inner: Mutex<Inner>,
}
impl Guarded {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }
    fn read(&self) -> Option<u64> {
        let g = self.lock();
        g.rate_limit
    }
}

struct SortMode;
impl SortMode {
    fn supported(&self) -> bool { true }
}

trait Visitor {
    fn visit(&mut self) -> WalkState;
}
struct WalkState;
impl WalkState {
    fn is_continue(&self) -> bool { true }
}
struct Worker<'a> {
    visitor: Box<dyn Visitor + 'a>,
}
impl<'a> Worker<'a> {
    fn step(&mut self) -> bool {
        let state = self.visitor.visit();
        state.is_continue()
    }
}

enum Block {
    Table(Table),
    Fetching { rows: Rows },
}
struct Table;
impl Table {
    fn lines(&self) -> usize { 1 }
}
struct Rows;
impl Rows {
    fn copy_fetched(&mut self) {}
}

struct Counter {
    count: usize,
}
impl Counter {
    fn bump(&mut self) { self.count += 1; }
}

struct Runner {
    map: BTreeMap<String, Counter>,
}
impl Runner {
    fn go(self: &Arc<Self>, sort: Option<SortMode>, block: Block, mut worker: Worker<'_>) {
        let _ = AppError::Io;
        let _ = std::mem::size_of::<Payload>();
        if let Some(ref s) = sort {
            let _ = s.supported();
        }
        let _ = worker.step();
        match block {
            Block::Table(t) => { let _ = t.lines(); }
            Block::Fetching { mut rows } => rows.copy_fetched(),
        }
        let Self { mut map } = Runner { map: BTreeMap::new() };
        map.entry(String::new()).or_default().bump();
        let (me, _flag) = (Arc::clone(self), true);
        me.finish();
    }
    fn finish(&self) {}
}

fn truly_dead() -> usize { 42 }
fn only_for_tests() -> usize { 7 }

struct PartiallyUsed {
    live_field: usize,
    dead_field: usize,
}
impl PartiallyUsed {
    fn dead_method(&self) -> usize { self.live_field }
}

fn main() {
    let h = Handle(Arc::new(Mutex::new(Inner { rate_limit: None })));
    let _ = h.touch();
    let g = Guarded { inner: Mutex::new(Inner { rate_limit: None }) };
    let _ = g.read();
    let _ = holder::Thing.format_ascii();
    let _ = run_inner();
    let _ = format!("{}", crate::sub::leaf::in_macro_helper());
    let p = PartiallyUsed { live_field: 1, dead_field: 2 };
    let _ = p.live_field;
    let _ = Runner::go;
}

#[cfg(test)]
mod tests {
    use super::only_for_tests;
    #[test]
    fn uses_helper() {
        assert_eq!(only_for_tests(), 7);
    }
}
"#
            .as_slice(),
        ),
        (
            "src/traits.rs",
            br#"pub(crate) trait FormatAscii {
    fn format_ascii(&self) -> String;
}

fn ascii_helper(s: &str) -> String { s.to_string() }

impl FormatAscii for String {
    fn format_ascii(&self) -> String {
        ascii_helper(self)
    }
}
"#
            .as_slice(),
        ),
        (
            "src/holder.rs",
            br#"pub(crate) struct Thing;
"#
            .as_slice(),
        ),
        (
            "src/impls.rs",
            br#"use crate::holder::Thing;
use crate::traits::FormatAscii;

impl FormatAscii for Thing {
    fn format_ascii(&self) -> String {
        String::new().format_ascii()
    }
}
"#
            .as_slice(),
        ),
        (
            "src/sub/mod.rs",
            br#"pub(crate) mod leaf;
use super::holder;

pub(crate) fn run_inner() -> usize {
    leaf::call_up()
}
"#
            .as_slice(),
        ),
        (
            "src/sub/leaf.rs",
            br#"pub(super) fn call_up() -> usize {
    let _ = super::holder::Thing;
    1
}

pub(crate) fn in_macro_helper() -> usize {
    2
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let report = ws.check(CheckOptions::default());
    let mut unused: Vec<String> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    unused.sort();
    assert_eq!(
        unused,
        vec![
            "src/main.rs#PartiallyUsed.dead_method".to_string(),
            "src/main.rs#truly_dead".to_string(),
        ],
        "expected ONLY truly_dead and PartiallyUsed.dead_method to be unused; got {unused:?}"
    );
    let test_only: Vec<String> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::TestOnly)
        .map(|f| f.subject.render())
        .collect();
    assert_eq!(
        test_only,
        vec!["src/main.rs#only_for_tests".to_string()],
        "expected ONLY only_for_tests to be test-only; got {test_only:?}"
    );
}

#[test]
fn workspace_dev_dep_policy_and_strict_per_unit() {
    // 1. npm workspace (`InheritRootDevDeps`): root `devDependencies` / `@types/*` (`Ambient`)
    //    satisfy child imports and descendant usage satisfies root `devDependencies`.
    let npm_ws = Kndo::from_memory([
        (
            "package.json",
            br#"{
  "name": "mono-root",
  "private": true,
  "devDependencies": {
    "vitest": "^1.0.0",
    "@types/node": "^20.0.0"
  }
}"#
            .as_slice(),
        ),
        (
            "packages/lib/package.json",
            br#"{
  "name": "mono-lib",
  "main": "src/index.ts"
}"#
            .as_slice(),
        ),
        (
            "packages/lib/src/index.ts",
            b"export function add(a: number, b: number): number { return a + b; }\n".as_slice(),
        ),
        (
            "packages/lib/src/index.test.ts",
            br#"import { describe } from 'vitest';
import { add } from './index';
describe('add', () => { add(1, 2); });
"#
            .as_slice(),
        ),
    ])
    .unwrap();
    let npm_report = npm_ws.check(CheckOptions::default());
    let dep_findings: Vec<_> = npm_report
        .findings
        .iter()
        .filter(|f| {
            matches!(
                f.check,
                Check::UnusedDependency | Check::UndeclaredDependency
            )
        })
        .collect();
    assert!(
        dep_findings.is_empty(),
        "expected 0 dep findings with InheritRootDevDeps, got {dep_findings:?}"
    );

    // 2. Cargo workspace (`StrictPerUnit`): root `[dev-dependencies]` does NOT satisfy child crate.
    let cargo_ws = Kndo::from_memory([
        (
            "Cargo.toml",
            br#"[package]
name = "ws-root"
version = "0.1.0"
edition = "2021"

[dev-dependencies]
serde = "1"
"#
            .as_slice(),
        ),
        ("src/lib.rs", b"pub fn root_api() {}\n".as_slice()),
        (
            "crates/sub/Cargo.toml",
            br#"[package]
name = "ws-sub"
version = "0.1.0"
edition = "2021"
"#
            .as_slice(),
        ),
        (
            "crates/sub/src/lib.rs",
            b"use serde::Serialize;\npub fn sub_api<T: Serialize>(_v: T) {}\n".as_slice(),
        ),
    ])
    .unwrap();
    let cargo_report = cargo_ws.check(CheckOptions::default());
    assert!(
        cargo_report.findings.iter().any(|f| {
            f.check == Check::UnusedDependency && f.subject.render().contains("serde")
        }),
        "StrictPerUnit root dev-dep must still be flagged unused when root doesn't use it"
    );
    assert!(
        cargo_report.findings.iter().any(|f| {
            f.check == Check::UndeclaredDependency && f.subject.render().contains("serde")
        }),
        "StrictPerUnit child crate must still flag undeclared root dev-dep"
    );
}

#[test]
fn internal_only_respects_visibility_model_and_transitive_reexport_all() {
    let ws = Kndo::from_memory([
        (
            "package.json",
            br#"{
  "name": "pub-pkg",
  "version": "1.0.0",
  "main": "src/index.ts"
}"#
            .as_slice(),
        ),
        ("src/index.ts", b"export * from './barrel';\n".as_slice()),
        (
            "src/barrel.ts",
            b"export * from './deep';\nexport { namedReexp } from './named_barrel';\n".as_slice(),
        ),
        (
            "src/deep.ts",
            br#"export function deepHelper(): number { return 42; }
export function deepApi(): number { return deepHelper(); }
"#
            .as_slice(),
        ),
        (
            "src/named_barrel.ts",
            b"export * from './named_leaf';\n".as_slice(),
        ),
        (
            "src/named_leaf.ts",
            br#"export function namedReexp(): number { return 7; }
export function callerInLeaf(): number { return namedReexp(); }
"#
            .as_slice(),
        ),
        // Python (`ConventionOnly`) and CSS (`FlatGlobal`) must NEVER trigger `internal-only`.
        (
            "py/mod_a.py",
            br#"def helper():
    return 1

def entry():
    return helper()
"#
            .as_slice(),
        ),
        (
            "styles/theme.css",
            br#":root { --accent: #00f; }
.btn { color: var(--accent); }
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let report = ws.check(CheckOptions::default());
    let internal_findings: Vec<String> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::InternalOnly)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        internal_findings.is_empty(),
        "expected 0 internal-only findings across transitive ReexportAll, ConventionOnly, FlatGlobal; got {internal_findings:?}"
    );
}

#[test]
fn published_contract_type_members_are_surface_while_dead_class_methods_stay_unused() {
    let ws = Kndo::from_memory([
        (
            "package.json",
            br#"{
  "name": "pub-contracts",
  "version": "1.0.0",
  "main": "src/index.ts"
}"#
            .as_slice(),
        ),
        (
            "src/index.ts",
            br#"import type { ClientOptions, ClientResult } from './types';
import { Client } from './client';
export { Client };
export type { ClientOptions, ClientResult };
export function createClient(_opts: ClientOptions): ClientResult {
    new Client().liveMethod();
    return {} as ClientResult;
}
"#
            .as_slice(),
        ),
        (
            "src/types.ts",
            br#"export interface ClientOptions {
    timeoutMs: number;
    onRetry(): void;
}
export type ClientResult = {
    status: number;
};
"#
            .as_slice(),
        ),
        (
            "src/client.ts",
            br#"export class Client {
    liveMethod(): void {}
    private deadMethod(): void {}
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let report = ws.check(CheckOptions::default());
    let unused: Vec<String> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        !unused
            .iter()
            .any(|s| s.contains("ClientOptions") || s.contains("ClientResult")),
        "exported interface/type contract members must stay alive as published surface; got {unused:?}"
    );
    assert!(
        unused
            .iter()
            .any(|s| s == "src/client.ts#Client.deadMethod"),
        "dead class method must still be flagged unused; got {unused:?}"
    );
}

#[test]
fn resolve_export_external_and_namespace_is_value_and_cross_import_extensions() {
    // 1. External re-exports (`export { z } from 'zod'`, `export * from 'zod'`) + `namespace_is_value` in TS & Python.
    let ts_py_ws = Kndo::from_memory([
        (
            "package.json",
            br#"{
  "name": "reexp-ns-app",
  "private": true,
  "main": "src/index.ts",
  "dependencies": { "zod": "^3.0.0" }
}"#
            .as_slice(),
        ),
        (
            "src/barrel.ts",
            b"export { z } from 'zod';\nexport * from 'zod';\n".as_slice(),
        ),
        (
            "src/ns.ts",
            b"export function ping(): number { return 1; }\n".as_slice(),
        ),
        (
            "src/index.ts",
            br#"import { z, string } from './barrel';
import * as ns from './ns';
function takeNs(m: unknown) { return m; }
export function run() {
    z.string();
    string();
    return takeNs(ns);
}
"#
            .as_slice(),
        ),
        ("py_mod.py", b"def greet():\n    return 'hi'\n".as_slice()),
        (
            "py_main.py",
            br#"import py_mod
def use_mod(m):
    return m
def main():
    return use_mod(py_mod)
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let stats = &ts_py_ws.graph().stats;
    assert_eq!(
        stats.ambiguous, 0,
        "expected 0 ambiguous refs for external re-exports and namespace_is_value, got {stats:?}"
    );

    // 2. Swift cross-import & external-type extensions (`cross_import_extensions = true`),
    //    including multi-segment qualified `owner_type` (`Core.Outer.Inner`).
    let swift_ws = Kndo::from_memory([
        (
            "Package.swift",
            br#"// swift-tools-version:5.9
import PackageDescription
let package = Package(
    name: "ExtApp",
    targets: [
        .target(name: "Core"),
        .target(name: "App", dependencies: ["Core"]),
    ]
)
"#
            .as_slice(),
        ),
        (
            "Sources/Core/Client.swift",
            br#"public struct Client {
    public init() {}
}
public struct Outer {
    public struct Inner {
        public init() {}
    }
}
"#
            .as_slice(),
        ),
        (
            "Sources/App/Extensions.swift",
            br#"import Foundation
import Core

public extension Core.Client {
    func extPing() {}
}

public extension Core.Outer.Inner {
    func nestedExtPing() {}
}

public extension String {
    func indentingNewlines() -> String { self }
}

public extension NotificationCenter {
    func customPost() {}
}
"#
            .as_slice(),
        ),
        (
            "Sources/App/main.swift",
            br#"import Foundation
import Core

@main
struct Entry {
    static func main() {
        let c = Client()
        c.extPing()
        let inner = Outer.Inner()
        inner.nestedExtPing()
        let _ = "hello".indentingNewlines()
        NotificationCenter.default.customPost()
    }
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let swift_report = swift_ws.check(CheckOptions::default());
    let swift_unused: Vec<String> = swift_report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        swift_unused.is_empty(),
        "expected 0 unused findings for cross-import and external-type Swift extensions, got {swift_unused:?}"
    );
}

#[test]
fn empty_ts_namespace_value_and_python_dotted_package_value_liveness() {
    // 1. TS empty namespace module passed as value stays alive & safe from deletion,
    //    while an unused/dead-function namespace import still flags `unused_empty.ts`.
    let ts_ws = Kndo::from_memory([
        (
            "package.json",
            br#"{
  "name": "ns-val",
  "version": "1.0.0",
  "private": true,
  "main": "src/main.ts"
}"#
            .as_slice(),
        ),
        ("src/empty.ts", b"// empty module\n".as_slice()),
        (
            "src/unused_empty.ts",
            b"// unused empty module\n".as_slice(),
        ),
        (
            "src/main.ts",
            br#"import * as emptyNs from './empty';
import * as unusedNs from './unused_empty';
function accept(v: unknown): number { return v ? 1 : 0; }
function deadFn(): number { return accept(unusedNs); }
export function run(): number { return accept(emptyNs); }
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let ts_report = ts_ws.check(CheckOptions::default());
    let ts_unused: Vec<String> = ts_report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        !ts_unused.iter().any(|s| s == "src/empty.ts"),
        "live empty namespace module must NOT be flagged unused; got {ts_unused:?}"
    );
    assert!(
        ts_unused.iter().any(|s| s == "src/unused_empty.ts"),
        "unused empty namespace module (only referenced in deadFn) must be flagged unused; got {ts_unused:?}"
    );
    assert!(
        ts_unused.iter().any(|s| s == "src/main.ts#deadFn"),
        "deadFn must be flagged unused; got {ts_unused:?}"
    );
    let ts_plan = ts_ws.plan_fixes(&kndo::FixOptions::default()).unwrap();
    assert!(
        !ts_plan.iter().any(|fix| {
            fix.ops.iter().any(|op| {
                matches!(op, kndo::FileOp::DeleteFile { path } if path.as_str() == "src/empty.ts")
            })
        }),
        "kndo fix must NOT plan deleting live empty namespace module src/empty.ts; got {ts_plan:?}"
    );
    // Its import in `src/main.ts` sits outside `deadFn` and stays, so
    // deleting the file would break it.
    assert!(
        !ts_plan.iter().any(|fix| {
            fix.ops.iter().any(|op| {
                matches!(op, kndo::FileOp::DeleteFile { path } if path.as_str() == "src/unused_empty.ts")
            })
        }),
        "kndo fix must NOT plan deleting src/unused_empty.ts while src/main.ts imports it; got {ts_plan:?}"
    );

    // 2. Python dotted `import pkg.mod` passed as value + package `__init__.py` + dotted member chain.
    let py_ws = Kndo::from_memory([
        (
            "pyproject.toml",
            br#"[project]
name = "pymin"
version = "0.1.0"

[project.scripts]
cli = "pymin.main:run"
"#
            .as_slice(),
        ),
        ("pymin/__init__.py", b"".as_slice()),
        ("pymin/mod_a.py", b"def fn_a():\n    return 1\n".as_slice()),
        ("pymin/sub/__init__.py", b"".as_slice()),
        (
            "pymin/sub/mod_b.py",
            b"def fn_b():\n    return 2\n\ndef dead_b():\n    return 3\n".as_slice(),
        ),
        ("pymin/unused_sub/__init__.py", b"".as_slice()),
        (
            "pymin/unused_sub/mod_c.py",
            b"def fn_c():\n    return 4\n".as_slice(),
        ),
        (
            "pymin/main.py",
            br#"import pymin.mod_a
import pymin.sub.mod_b

def accept(x):
    return x

def run():
    return (accept(pymin.mod_a), pymin.sub.mod_b.fn_b())
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let py_report = py_ws.check(CheckOptions::default());
    let py_unused: Vec<String> = py_report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        !py_unused.iter().any(|s| {
            s == "pymin/__init__.py"
                || s == "pymin/mod_a.py"
                || s == "pymin/mod_a.py#fn_a"
                || s == "pymin/sub/__init__.py"
                || s == "pymin/sub/mod_b.py"
                || s == "pymin/sub/mod_b.py#fn_b"
        }),
        "live dotted Python modules and package __init__.py files must stay alive; got {py_unused:?}"
    );
    assert!(
        py_unused.iter().any(|s| s == "pymin/sub/mod_b.py#dead_b"),
        "unused function in dotted module accessed only via member call must stay unused; got {py_unused:?}"
    );
    assert!(
        py_unused
            .iter()
            .any(|s| s == "pymin/unused_sub/__init__.py")
            && py_unused.iter().any(|s| s == "pymin/unused_sub/mod_c.py"),
        "unreached subpackage __init__.py and module must still be flagged unused; got {py_unused:?}"
    );
}

#[test]
fn declaration_merged_barrel_entries_only_contracts_and_qualified_extensions() {
    // 1. Declaration-merged TS symbols (`interface Foo` + `const Foo`) across 2-hop named barrels.
    let barrel_ws = Kndo::from_memory([
        (
            "package.json",
            br#"{
  "name": "merged-barrel",
  "version": "1.0.0",
  "main": "src/index.ts"
}"#
            .as_slice(),
        ),
        (
            "src/index.ts",
            b"export { mergedExport as publicMerged } from './merged_barrel';\n".as_slice(),
        ),
        (
            "src/merged_barrel.ts",
            b"export { Foo as mergedExport } from './merged_leaf';\n".as_slice(),
        ),
        (
            "src/merged_leaf.ts",
            br#"export interface Foo { a: number; }
export const Foo = { a: 1 };
export function useFooLocally(x: Foo): number { return x.a + Foo.a; }
"#
            .as_slice(),
        ),
    ])
    .unwrap();
    let barrel_rep = barrel_ws.check(CheckOptions::default());
    let barrel_bad: Vec<_> = barrel_rep
        .findings
        .iter()
        .filter(|f| {
            matches!(f.check, Check::Unused | Check::InternalOnly)
                && f.subject.render().contains("Foo")
                && !f.subject.render().contains("useFooLocally")
        })
        .collect();
    assert!(
        barrel_bad.is_empty(),
        "both declarations of declaration-merged `Foo` must stay live & non-internal across multi-hop barrels; got {barrel_bad:?}"
    );

    // 2. `EntriesOnly` published surface: non-exported internal interface used only by privateHelper
    //    must flag `internalDeadProp` unused, while surface contract types stay alive.
    let contracts_ws = Kndo::from_memory([
        (
            "package.json",
            br#"{
  "name": "contracts-adv",
  "version": "1.0.0",
  "private": false,
  "main": "src/index.ts"
}"#
            .as_slice(),
        ),
        (
            "src/internal.ts",
            br#"export interface InternalIface {
    internalUsedProp: string;
    internalDeadProp: string;
}
"#
            .as_slice(),
        ),
        (
            "src/types.ts",
            br#"export interface BaseA { a: number; }
export interface BaseB { b: string; }
export interface NestedIface { nestedField: boolean; }
export interface PartialTarget { optField: number; }
export interface MappedSource { mappedKey: string; }
"#
            .as_slice(),
        ),
        (
            "src/index.ts",
            br#"import type { InternalIface } from './internal';
import type { BaseA, BaseB, NestedIface, PartialTarget, MappedSource } from './types';
export type ObjAlias = { nested: NestedIface };
export type Combo = BaseA & BaseB;
export type Patched = Partial<PartialTarget>;
export type MappedAlias = { [K in keyof MappedSource]: string };
function privateHelper(x: InternalIface): string { return x.internalUsedProp; }
export function api(obj: ObjAlias, c: Combo, p: Patched, m: MappedAlias): string {
    void obj; void c; void p; void m;
    return privateHelper({ internalUsedProp: 'ok', internalDeadProp: 'x' });
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();
    let contracts_rep = contracts_ws.check(CheckOptions::default());
    let contracts_unused: Vec<String> = contracts_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        contracts_unused
            .iter()
            .any(|s| s == "src/internal.ts#InternalIface.internalDeadProp"),
        "dead prop on internal non-surface interface must be flagged unused in EntriesOnly unit; got {contracts_unused:?}"
    );
    assert!(
        !contracts_unused.iter().any(|s| {
            s.contains("internalUsedProp")
                || s.contains("BaseA")
                || s.contains("BaseB")
                || s.contains("NestedIface")
                || s.contains("PartialTarget")
                || s.contains("MappedSource")
        }),
        "used prop and published surface contract members must stay live; got {contracts_unused:?}"
    );

    // 3. Qualified external extension isolation (`ModA.SubType` vs `ModB.SubType`).
    let swift_ws = Kndo::from_memory([
        (
            "Package.swift",
            br#"// swift-tools-version:5.9
import PackageDescription
let package = Package(
    name: "QualExt",
    dependencies: [
        .package(url: "https://example.com/ModA.git", from: "1.0.0"),
        .package(url: "https://example.com/ModB.git", from: "1.0.0"),
    ],
    targets: [
        .executableTarget(name: "App", dependencies: ["ModA", "ModB"]),
    ]
)
"#
            .as_slice(),
        ),
        (
            "Sources/App/Exts.swift",
            br#"import ModA

public extension ModA.SubType {
    func onlyModA() {}
    func usedModA() {}
    func usedModATyped() {}
}
"#
            .as_slice(),
        ),
        (
            "Sources/App/main.swift",
            br#"import ModA
import ModB

@main
struct Entry {
    static func main() {
        ModB.SubType.onlyModA()
        ModA.SubType.usedModA()
        let x: ModB.SubType = ModB.SubType()
        x.onlyModA()
        let y: ModA.SubType = ModA.SubType()
        y.usedModATyped()
    }
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();
    let swift_rep = swift_ws.check(CheckOptions::default());
    let swift_unused: Vec<String> = swift_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        swift_unused
            .iter()
            .any(|s| s == "Sources/App/Exts.swift#onlyModA"),
        "ModB.SubType.onlyModA() must NOT match extension on ModA.SubType; got {swift_unused:?}"
    );
    assert!(
        !swift_unused
            .iter()
            .any(|s| s.contains("usedModA") || s.contains("usedModATyped")),
        "ModA.SubType.usedModA() and typed ModA.SubType receiver MUST match extension on ModA.SubType; got {swift_unused:?}"
    );
}

#[test]
fn inline_object_type_params_ts_callables_destructured_and_reexported_ctor() {
    // 1. Inline `object_type` params on functions/constructors/arrows, nested interface inline
    //    `object_type`, plus `EmptyObj`, `ObjAlias`, and `UnionCheck` type aliases.
    let bug_a_ws = Kndo::from_memory([
        (
            "package.json",
            br#"{
  "name": "bug-a-contracts",
  "version": "1.0.0",
  "private": false,
  "main": "src/index.ts"
}"#
            .as_slice(),
        ),
        (
            "src/index.ts",
            b"export { greet, SmartRouter, jwk } from './impl';\nexport type { NestedIface, EmptyObj, ObjAlias, UnionCheck, RussianSizable } from './types';\n".as_slice(),
        ),
        (
            "src/types.ts",
            br#"export interface NestedIface { nestedProp: string; }
export type EmptyObj = {};
export type ObjAlias = { nested: NestedIface };
export type UnionCheck = { kind: 'a'; offset: boolean } | { kind: 'b'; other: number };
export interface RussianSizable {
    unit: { one: string; few: string; many: string };
}
export interface DeadContract { deadField: number; }
"#.as_slice(),
        ),
        (
            "src/impl.ts",
            br#"import type { EmptyObj, ObjAlias, UnionCheck, RussianSizable } from './types';

export function greet(opts: { nameUsed: string; unusedOpt?: string }): string {
    return opts.nameUsed;
}

export class SmartRouter {
    #routers: string[] = [];
    constructor(init: { routers: string[] }) {
        this.#routers = init.routers;
    }
    getRouters(): string[] { return this.#routers; }
}

export const jwk = (options: { allow_anon?: boolean }) => {
    return options.allow_anon ? 1 : 0;
};

export function useContracts(
    _e: EmptyObj,
    _o: ObjAlias,
    _u: UnionCheck,
    sizing: RussianSizable,
): string {
    return sizing.unit.one;
}
"#.as_slice(),
        ),
    ])
    .unwrap();

    let bug_a_rep = bug_a_ws.check(CheckOptions::default());
    let bug_a_unused: Vec<String> = bug_a_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    for bogus in [
        "nameUsed",
        "unusedOpt",
        "routers",
        "allow_anon",
        "one",
        "few",
        "many",
        "NestedIface",
        "UnionCheck.offset",
        "UnionCheck.other",
        "EmptyObj",
    ] {
        assert!(
            !bug_a_unused.iter().any(|s| s.contains(bogus)),
            "inline object_type / contract field `{bogus}` must not be flagged unused; got {bug_a_unused:?}"
        );
    }
    assert!(
        bug_a_unused
            .iter()
            .any(|s| s == "src/types.ts#DeadContract"),
        "genuinely dead non-surface contract must still be flagged unused; got {bug_a_unused:?}"
    );

    // 2. Bug B: TS arrow_function, function_expression, generator_function, and destructured
    //    `{ usedKey = "x" }: DestructOpts` params (both exported and non-exported).
    let bug_b_ws = Kndo::from_memory([
        (
            "package.json",
            br#"{
  "name": "bug-b-callables",
  "version": "1.0.0",
  "private": false,
  "main": "src/index.ts"
}"#
            .as_slice(),
        ),
        (
            "src/types.ts",
            br#"export interface ArrowOpts { arrowProp: string; }
export interface ArrowRet { arrowRetProp: number; }
export interface FnExprOpts { fnExprProp: boolean; }
export interface GenOpts { genProp: number; }
export interface DestructOpts { usedKey: string; contractKey: number; }
export interface InternalOpts { usedKey: string; deadKey: number; }
"#.as_slice(),
        ),
        (
            "src/index.ts",
            br#"import type { ArrowOpts, ArrowRet, FnExprOpts, GenOpts, DestructOpts, InternalOpts } from './types';

export const arrowApi = (opts: ArrowOpts): ArrowRet => {
    return opts ? { arrowRetProp: 1 } : { arrowRetProp: 2 };
};

export const fnExprApi = function(opts: FnExprOpts): number {
    return opts ? 1 : 0;
};

export const genExprApi = function* (opts: GenOpts): IterableIterator<number> {
    if (opts) { yield 1; }
};

export function destructApi({ usedKey = "x" }: DestructOpts = { usedKey: "x", contractKey: 1 }): string {
    return usedKey;
}

function internalHelper({ usedKey }: InternalOpts): string {
    return usedKey;
}

export function runInternal(): string {
    return internalHelper({ usedKey: "ok", deadKey: 0 });
}
"#.as_slice(),
        ),
    ])
    .unwrap();

    let bug_b_rep = bug_b_ws.check(CheckOptions::default());
    let bug_b_unused: Vec<String> = bug_b_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    for live in [
        "ArrowOpts",
        "ArrowRet",
        "FnExprOpts",
        "GenOpts",
        "DestructOpts",
        "InternalOpts.usedKey",
    ] {
        assert!(
            !bug_b_unused.iter().any(|s| s.contains(live)),
            "callable/destructured contract `{live}` must stay live; got {bug_b_unused:?}"
        );
    }
    assert!(
        bug_b_unused
            .iter()
            .any(|s| s == "src/types.ts#InternalOpts.deadKey"),
        "unused field on internal destructured param interface must be flagged unused; got {bug_b_unused:?}"
    );

    // 3. Bug C: Re-exported class `constructor(opts: CtorOpts)` keeps `CtorOpts` live while
    //    `MySvc.deadMethod` stays `unused`.
    let bug_c_ws = Kndo::from_memory([
        (
            "package.json",
            br#"{
  "name": "bug-c-reexp-ctor",
  "version": "1.0.0",
  "private": false,
  "main": "src/index.ts"
}"#
            .as_slice(),
        ),
        (
            "src/index.ts",
            b"export { MySvc } from './params';\n".as_slice(),
        ),
        (
            "src/params.ts",
            br#"export interface CtorOpts { ctorProp: string; }
export class MySvc {
    constructor(opts: CtorOpts) { void opts; }
    private deadMethod(): void {}
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let bug_c_rep = bug_c_ws.check(CheckOptions::default());
    let bug_c_unused: Vec<String> = bug_c_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        !bug_c_unused.iter().any(|s| s.contains("CtorOpts")),
        "CtorOpts on re-exported class constructor must stay live; got {bug_c_unused:?}"
    );
    assert!(
        bug_c_unused
            .iter()
            .any(|s| s == "src/params.ts#MySvc.deadMethod"),
        "uncalled deadMethod on re-exported class must stay unused; got {bug_c_unused:?}"
    );
}

#[test]
fn python_three_level_dotted_imports_disambiguation_and_css_non_npm_unit() {
    // 1. 3-level Python dotted imports (`pyadv` + `pyadv2`):
    //    - `import pymin.sub.unused_mod_d` before `import pymin.sub.mod_a` & `import pymin.sub.empty_b`
    //      must flag `unused_mod_d.py` as `unused` while keeping `mod_a.py`, `empty_b.py`, and `__init__.py` alive.
    //    - `import pkg.mod_a; import pkg.mod_b` where `mod_b` defines `def mod_a()` must resolve `pkg.mod_a`
    //      to `pkg/mod_a.py` and flag `pkg/mod_b.py` + `pkg/mod_b.py#mod_a` as `unused`.
    let py_ws = Kndo::from_memory([
        (
            "pyproject.toml",
            br#"[project]
name = "pyadv"
version = "0.1.0"

[project.scripts]
cli = "pymin.main:run"
"#
            .as_slice(),
        ),
        ("pymin/__init__.py", b"".as_slice()),
        ("pymin/sub/__init__.py", b"".as_slice()),
        (
            "pymin/sub/unused_mod_d.py",
            b"def dead_d():\n    return 0\n".as_slice(),
        ),
        (
            "pymin/sub/mod_a.py",
            b"def fn_a():\n    return 1\n".as_slice(),
        ),
        ("pymin/sub/empty_b.py", b"".as_slice()),
        ("pkg/__init__.py", b"".as_slice()),
        ("pkg/mod_a.py", b"def fn_a():\n    return 10\n".as_slice()),
        ("pkg/mod_b.py", b"def mod_a():\n    return 20\n".as_slice()),
        (
            "pymin/main.py",
            br#"import pymin.sub.unused_mod_d
import pymin.sub.mod_a
import pymin.sub.empty_b
import pkg.mod_a
import pkg.mod_b

def accept(x):
    return x

def run():
    return (pymin.sub.mod_a.fn_a(), accept(pymin.sub.empty_b), pkg.mod_a.fn_a())
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let py_rep = py_ws.check(CheckOptions::default());
    let py_unused: Vec<String> = py_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        py_unused.iter().any(|s| s == "pymin/sub/unused_mod_d.py"),
        "unused 3-level sibling module before live import must be flagged unused; got {py_unused:?}"
    );
    assert!(
        py_unused.iter().any(|s| s == "pkg/mod_b.py"),
        "pkg/mod_b.py (whose def mod_a shadowed pkg.mod_a) must be flagged whole-file unused; got {py_unused:?}"
    );
    for alive in [
        "pymin/__init__.py",
        "pymin/sub/__init__.py",
        "pymin/sub/mod_a.py",
        "pymin/sub/mod_a.py#fn_a",
        "pymin/sub/empty_b.py",
        "pkg/__init__.py",
        "pkg/mod_a.py",
        "pkg/mod_a.py#fn_a",
    ] {
        assert!(
            !py_unused.iter().any(|s| s == alive),
            "live module/symbol `{alive}` must NOT be flagged unused; got {py_unused:?}"
        );
    }

    // 2. Ecosystem-agnostic CSS in a published Python library (`[build-system]` -> AllExports)
    //    attaches to the Python unit and is not falsely flagged whole-file unused.
    let css_py_ws = Kndo::from_memory([
        (
            "pyproject.toml",
            br#"[build-system]
requires = ["hatchling"]
build-backend = "hatchling.build"

[project]
name = "pylib"
version = "0.1.0"
"#
            .as_slice(),
        ),
        (
            "pylib/__init__.py",
            b"def api():\n    return 1\n".as_slice(),
        ),
        (
            "docs/css/custom.css",
            b".hero { color: #123; }\n".as_slice(),
        ),
    ])
    .unwrap();

    let css_py_rep = css_py_ws.check(CheckOptions::default());
    let css_py_unused: Vec<String> = css_py_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        !css_py_unused.iter().any(|s| s == "docs/css/custom.css"),
        "CSS asset in published Python library unit must attach to unit and not become whole-file unused; got {css_py_unused:?}"
    );
}

#[test]
fn python_shims_fstrings_dunder_all_supplemental_reqs_and_aliases() {
    // 1. Non-`__init__.py` shim re-exports, f-strings, `__all__` Visibility::Unit,
    //    `requirements.txt` via `pip-requirements` (`LineList`), PyPI aliases via `pypi-aliases`/`strawberry` packs,
    //    PEP 503 normalization (`pydantic-settings` -> `pydantic_settings`),
    //    `_typeshed` stdlib, comprehension hoisting, `with ... as`, `super()`, `self.attr` in `if`,
    //    `import pkg.sub` root binding, and `from . import var` fallback.
    let ws = Kndo::from_memory([
        (
            "pyproject.toml",
            br#"[build-system]
requires = ["hatchling"]
build-backend = "hatchling.build"

[project]
name = "pyprec"
version = "0.1.0"
dependencies = [
    "pydantic-settings",
    "python-multipart",
    "PyGithub",
    "GitPython",
    "Pillow",
    "opentelemetry-api",
    "python-slugify",
    "strawberry-graphql",
    "pydantic-ai-slim",
    "extpkg",
]

[project.scripts]
pyprec = "pyprec.main:run"
"#
            .as_slice(),
        ),
        (
            "requirements.txt",
            br#"pytest==8.0.0
"#
            .as_slice(),
        ),
        (
            "pyprec/__init__.py",
            br#"from . import submod as submod
from .app_holder import app_inst as app_inst
"#
            .as_slice(),
        ),
        (
            "pyprec/submod/__init__.py",
            b"def sub_fn():\n    return 1\n".as_slice(),
        ),
        (
            "pyprec/app_holder.py",
            br#"class AppObj:
    def route(self, path: str) -> None:
        pass

app_inst = AppObj()
"#
            .as_slice(),
        ),
        (
            "pyprec/impl.py",
            br#"__all__ = ["PublicApi"]

def PublicApi() -> int:
    return 1

def sibling_helper() -> str:
    return "ok"

def dead_non_all() -> int:
    return 0

def used_in_fstring() -> str:
    return "world"

def dead_unused() -> int:
    return 99

def pure_target() -> int:
    return 7
"#
            .as_slice(),
        ),
        (
            "pyprec/shim.py",
            br#"from .impl import PublicApi as PublicApi
from .impl import dead_non_all as LocalOnlyAlias
from extpkg import ExtType as ExtType
"#
            .as_slice(),
        ),
        (
            "pyprec/pure_shim.py",
            b"from .impl import pure_target\n".as_slice(),
        ),
        (
            "pyprec/classes.py",
            br#"class BaseClient:
    def __init__(self, flag: bool) -> None:
        if flag:
            self.stream = "a"
        else:
            self.stream = "b"

    def close(self) -> None:
        pass

class Client(BaseClient):
    def __init__(self, flag: bool) -> None:
        super().__init__(flag)

    def __enter__(self) -> "Client":
        return self

    def __exit__(self, *args) -> None:
        self.close()

    def use_it(self, **kwargs) -> str:
        _ = kwargs.get("k")
        return self.stream + str(self.__dict__)
"#
            .as_slice(),
        ),
        (
            "pyprec/main.py",
            br#"import _typeshed
import pydantic_settings
import multipart
import github
import git
import PIL
import opentelemetry
import slugify
import strawberry
import pydantic_ai
import pyprec.submod
from .impl import sibling_helper, used_in_fstring
from .shim import PublicApi, ExtType
from .pure_shim import pure_target
from .classes import Client

def run(items: list[str]) -> str:
    _ = (_typeshed, pydantic_settings, multipart, github, git, PIL, opentelemetry, slugify, strawberry, pydantic_ai, ExtType)
    _ = pyprec.submod.sub_fn()
    _ = pyprec.app_inst.route("/")
    cleaned = [item.strip() for item in items]
    with Client(True) as c:
        s = c.use_it(a=1)
    msg = f"hello {used_in_fstring()} {cleaned} {s}"
    return f"{PublicApi()} {sibling_helper()} {pure_target()} {msg}"
"#
            .as_slice(),
        ),
        (
            "tests/test_pyprec.py",
            br#"import pytest
from pyprec.main import run

def test_run(monkeypatch: pytest.MonkeyPatch):
    monkeypatch.setenv("X", "1")
    assert run(["a"]) != ""
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let rep = ws.check(CheckOptions::default());
    let unused_syms: Vec<String> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    let test_only_syms: Vec<String> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::TestOnly)
        .map(|f| f.subject.render())
        .collect();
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
        unused_deps.is_empty(),
        "PEP 503 deps, PyPI aliases, and pytest from requirements.txt must produce zero unused-dependency findings; got {unused_deps:?}"
    );
    assert!(
        undeclared_deps.is_empty(),
        "_typeshed, PyPI aliases (via packs), and pytest in requirements.txt must produce zero undeclared-dependency findings; got {undeclared_deps:?}"
    );
    for live in [
        "pyprec/impl.py#PublicApi",
        "pyprec/impl.py#sibling_helper",
        "pyprec/impl.py#used_in_fstring",
        "pyprec/impl.py#pure_target",
        "pyprec/classes.py#BaseClient.stream",
        "pyprec/classes.py#BaseClient.close",
    ] {
        assert!(
            !unused_syms.iter().any(|s| s == live),
            "`{live}` must stay live; unused={unused_syms:?}"
        );
        assert!(
            !test_only_syms.iter().any(|s| s == live),
            "`{live}` must not be test-only; test_only={test_only_syms:?}"
        );
    }
    assert!(
        unused_syms
            .iter()
            .any(|s| s == "pyprec/impl.py#dead_non_all"),
        "non-__all__ unimported symbol must be flagged unused; got {unused_syms:?}"
    );
    assert!(
        unused_syms
            .iter()
            .any(|s| s == "pyprec/impl.py#dead_unused"),
        "unreferenced symbol must be flagged unused; got {unused_syms:?}"
    );

    let health = ws.health();
    assert_eq!(
        health.resolution.ambiguous, 0,
        "all Python refs in precision fixture should be decided; got {:?}",
        health.resolution
    );
}

#[test]
fn swift_r5_precision_resolution_and_manifest_scoping() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    std::fs::write(
        root.join("Package.swift"),
        r#"// swift-tools-version: 5.9
import PackageDescription
let package = Package(
    name: "DemoKit",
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
        .executableTarget(name: "App", dependencies: [.target(name: "Core")]),
        .testTarget(
            name: "CoreTests",
            dependencies: [
                .byName(name: "Core"),
                .product(name: "NIOCore", package: "swift-nio"),
            ]
        ),
    ]
)
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("Package@swift-6.2.swift"),
        r#"// swift-tools-version: 6.2
import PackageDescription
let package = Package(
    name: "DemoKit",
    dependencies: [
        .package(url: "https://github.com/apple/swift-log.git", from: "1.5.0"),
    ],
    targets: [
        .target(name: "Core", dependencies: [.product(name: "Logging", package: "swift-log")]),
    ]
)
"#,
    )
    .unwrap();

    std::fs::create_dir_all(root.join("Sources/Core")).unwrap();
    std::fs::create_dir_all(root.join("Sources/CoreMacros")).unwrap();
    std::fs::create_dir_all(root.join("Sources/App")).unwrap();
    std::fs::create_dir_all(root.join("Tests/CoreTests")).unwrap();
    std::fs::create_dir_all(root.join("docs/js")).unwrap();

    std::fs::write(
        root.join("Sources/Core/Core.swift"),
        r#"import Foundation
import Logging
import C
import zlib

public enum RequestMode {
    case initial
    case normal
}

public protocol Box<Element> {
    associatedtype Item
}

public typealias PairBox<Left, Right> = (Left, Right)

public struct Engine: Box {
    public typealias Item = String
    public let mode: RequestMode

    public init<Config>(for mode: RequestMode = .initial, config: Config) {
        self.mode = mode
        _ = config
        _ = Engine.Type
    }

    public subscript(key idx: Int = 0) -> Int {
        return idx
    }

    public func run(items: [String], onMode: (RequestMode) -> Void) -> [String] {
        let tag = "live"
        onMode(.normal)
        let _ = Logger(label: "demo")
        return items.map { "\($0)-\(tag)" }
    }
}

struct DeadConfig {
    let unusedFlag: Bool
}
"#,
    )
    .unwrap();

    std::fs::write(
        root.join("Sources/CoreMacros/CoreMacros.swift"),
        r#"public struct MacroPluginHelper {
    public init() {}
}
"#,
    )
    .unwrap();

    std::fs::write(
        root.join("Sources/App/main.swift"),
        r#"import Core

let engine = Engine(for: .initial, config: 42)
let _ = engine[key: 0]
let _ = engine.run(items: ["a"]) { _ in }
let _: PairBox<Int, Int> = (1, 2)
"#,
    )
    .unwrap();

    std::fs::write(
        root.join("Tests/CoreTests/CoreTests.swift"),
        r#"import Core
import NIOCore

@MainActor
public func verifyEngine() {
    let _ = Engine(config: "ok")
}
"#,
    )
    .unwrap();

    // Jazzy-generated docs (without <meta name="generator">) + Jazzy/minified JS assets
    std::fs::write(
        root.join("docs/index.html"),
        r#"<!DOCTYPE html>
<html>
<head>
  <link rel="stylesheet" type="text/css" href="css/jazzy.css" />
  <script src="js/jazzy.js" defer></script>
</head>
<body>
  <section id="footer"><p>Generated by <a href="https://github.com/realm/jazzy">jazzy</a></p></section>
</body>
</html>
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("docs/js/jazzy.js"),
        "// Jazzy - https://github.com/realm/jazzy\nwindow.jazzy = { docset: false };\n",
    )
    .unwrap();
    std::fs::write(
        root.join("docs/js/jquery.min.js"),
        "/*! jQuery */\n!function(e){return e}(window);\n",
    )
    .unwrap();

    let ws = Kndo::open(root).unwrap();
    let rep = ws.check(CheckOptions::default());

    let unused_syms: Vec<String> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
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
        unused_deps.is_empty(),
        "per-target `.product` deps must have zero false unused-dependency findings; got {unused_deps:?}"
    );
    assert!(
        undeclared_deps.is_empty(),
        "Swift C/zlib stdlib and declared `.product` deps must have zero undeclared-dependency findings; got {undeclared_deps:?}"
    );
    assert!(
        unused_syms
            .iter()
            .any(|s| s.ends_with("Core.swift#DeadConfig")),
        "unreferenced `DeadConfig` must be flagged unused; got {unused_syms:?}"
    );
    for live in [
        "Sources/Core/Core.swift#Engine",
        "Sources/Core/Core.swift#RequestMode.initial",
        "Sources/Core/Core.swift#RequestMode.normal",
    ] {
        assert!(
            !unused_syms.iter().any(|s| s == live),
            "`{live}` must stay live; unused={unused_syms:?}"
        );
    }
    assert!(
        !unused_syms
            .iter()
            .any(|s| s.contains("Package") || s.contains("docs/")),
        "Package manifests and Jazzy docs must never produce unused findings; got {unused_syms:?}"
    );

    let health = ws.health();
    let ambig: Vec<_> = ws
        .graph()
        .files
        .iter()
        .flat_map(|f| {
            f.ref_resolutions
                .iter()
                .enumerate()
                .filter(|(_, r)| r.is_ambiguous())
                .map(move |(i, r)| {
                    format!(
                        "{}:{} `{}` ({:?} -> {:?})",
                        f.path,
                        f.line_of(f.ir.references[i].span.start),
                        f.ir.references[i].name,
                        f.ir.references[i].receiver,
                        r
                    )
                })
        })
        .collect();
    assert_eq!(
        health.resolution.ambiguous, 0,
        "all Swift refs in R5 precision fixture should be decided; got {:?}; ambig={ambig:?}",
        health.resolution
    );
}

#[test]
fn ts_js_html_css_r6_precision_cjs_manifests_and_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    // `.gitignore` inside `packages/zod/` ignores `**/package.json` (like upstream Zod),
    // yet `DiskSource` must still discover `packages/zod/package.json` while ignoring `node_modules/`.
    std::fs::create_dir_all(root.join("packages/zod/src/v4")).unwrap();
    std::fs::create_dir_all(root.join("packages/app/src")).unwrap();
    std::fs::create_dir_all(root.join("node_modules/ignored-pkg")).unwrap();
    std::fs::create_dir_all(root.join("cjs")).unwrap();
    std::fs::create_dir_all(root.join("web")).unwrap();

    std::fs::write(
        root.join("package.json"),
        r#"{"name":"mono","private":true,"workspaces":["packages/*"]}"#,
    )
    .unwrap();
    std::fs::write(root.join("packages/zod/.gitignore"), "**/package.json\n").unwrap();
    std::fs::write(
        root.join("packages/zod/package.json"),
        r#"{
  "name": "zod",
  "exports": {
    ".": { "@zod/source": "./src/index.ts", "import": "./dist/index.js" },
    "./v4": { "@zod/source": "./src/v4/index.ts", "import": "./dist/v4/index.js" }
  }
}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("node_modules/ignored-pkg/package.json"),
        r#"{"name":"ignored-pkg","main":"index.js"}"#,
    )
    .unwrap();

    std::fs::write(
        root.join("packages/zod/src/index.ts"),
        "export * from \"./v4/index.js\";\n",
    )
    .unwrap();
    std::fs::write(
        root.join("packages/zod/src/v4/helpers.ts"),
        "export interface Opts { label: string; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("packages/zod/src/v4/internal.ts"),
        "export function liveInternal(): number { return 1; }\nexport const deadInternalHelper = 42;\n",
    )
    .unwrap();
    std::fs::write(
        root.join("packages/zod/src/v4/index.ts"),
        r#"import { liveInternal } from "./internal.js";
export * as helpers from "./helpers.js";

export enum Mode {
  Fast,
  Strict = 2,
}

export interface Issue {
  message: string;
}

export type ParseOutcome<T> =
  | { ok: true; value: T }
  | { ok: false; err: Issue };

export namespace util {
  export function check(s: string): boolean {
    return s.length > 0;
  }
}

export interface Box {
  id: string;
}
export interface BoxCtor {
  init(b: Box): void;
}
export const Box: BoxCtor = {
  init(_b: Box) {},
};

export function parseItem(): ParseOutcome<string> {
  return { ok: false, err: { message: "bad" } };
}

export class HonoLike {
  #defaultAppOptions?: Mode;
  getMode(): Mode {
    return this.#defaultAppOptions ?? (liveInternal() > 0 ? Mode.Fast : Mode.Strict);
  }
}
"#,
    )
    .unwrap();

    std::fs::write(
        root.join("packages/app/package.json"),
        r#"{"name":"@mono/app","main":"src/main.ts","dependencies":{"zod":"workspace:*"}}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("packages/app/src/main.ts"),
        r#"import * as z4 from "zod/v4";

function makeSchema(z: typeof z4, opts: z4.helpers.Opts): boolean {
  return z.util.check(opts.label);
}

export function runApp(box: z4.Box): boolean {
  const mode = z4.Mode.Strict;
  const app = new z4.HonoLike();
  const _m = app.getMode();
  const out = z4.parseItem();
  const _err = out.err;
  const issues: z4.Issue[] = [];
  const _msg = issues[0].message;
  const _dyn = (box as any).extraProp;
  z4.Box.init(box);
  const ok = makeSchema(z4, { label: "ok" });
  return ok && mode === _m && Boolean(_err) && Boolean(_msg) && Boolean(_dyn);
}
"#,
    )
    .unwrap();

    std::fs::write(
        root.join("cjs/req.js"),
        r#"var http = require("node:http");
var req = Object.create(http.IncomingMessage.prototype);
module.exports = req;
req.get = function get(name) {
  this.cachedName = name;
  return this.headers[this.cachedName];
};
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("cjs/index.js"),
        r#"var req = require("./req");
exports.readHeader = function readHeader(name) {
  return req.get(name);
};
"#,
    )
    .unwrap();

    std::fs::write(
        root.join("web/tokens.css"),
        ":root {\n  --accent: #0055ff;\n  --dead-css-var: #999;\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("web/app.css"),
        ".btn {\n  color: var(--accent);\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("web/index.html"),
        r#"<!doctype html>
<html>
  <head><link rel="stylesheet" href="/web/app.css"></head>
  <body>
    <button class="btn" onclick="boot()">Go</button>
    <script type="module" src="/packages/app/src/main.ts"></script>
  </body>
</html>
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("web/fragment.html"),
        r#"<script type="module" src="/cjs/index.js"></script><span class="no-css-here"></span>"#,
    )
    .unwrap();

    let ws = Kndo::open(root).unwrap();
    let rep = ws.check(CheckOptions::default());

    let unresolved: Vec<String> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::UnresolvedImport)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        unresolved.is_empty(),
        "`.gitignore`-shielded `packages/zod/package.json`, `zod/v4`, CJS `./req`, and root-relative HTML `/...` links must all resolve; got {unresolved:?}"
    );

    let unused: Vec<String> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        unused.iter().any(|s| s.ends_with("#deadInternalHelper")),
        "unreferenced `deadInternalHelper` must stay flagged unused; got {unused:?}"
    );
    assert!(
        unused
            .iter()
            .any(|s| s.ends_with("web/tokens.css#--dead-css-var")),
        "unreferenced `--dead-css-var` must stay flagged unused; got {unused:?}"
    );
    assert!(
        !unused
            .iter()
            .any(|s| s.ends_with("web/tokens.css#--accent")),
        "cross-file same-unit `--accent` must stay live; got {unused:?}"
    );

    let health = ws.health();
    let ambig: Vec<_> = ws
        .graph()
        .files
        .iter()
        .flat_map(|f| {
            f.ref_resolutions
                .iter()
                .enumerate()
                .filter(|(_, r)| r.is_ambiguous())
                .map(move |(i, r)| {
                    format!(
                        "{}:{} `{}` ({:?} -> {:?})",
                        f.path,
                        f.line_of(f.ir.references[i].span.start),
                        f.ir.references[i].name,
                        f.ir.references[i].receiver,
                        r
                    )
                })
        })
        .collect();
    assert_eq!(
        health.resolution.ambiguous, 0,
        "all R6 fixture refs must be decided; got {:?}; ambig={ambig:?}",
        health.resolution
    );
    assert_eq!(
        health.resolution.unread_spans, 0,
        "R6 fixture must have zero unread_spans"
    );
}

#[test]
fn cjs_object_exports_default_member_calls_html_tag_css_and_nested_barrels() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("public/css")).unwrap();
    std::fs::create_dir_all(root.join("app")).unwrap();

    std::fs::write(
        root.join("package.json"),
        r#"{"name":"cjs-html-barrel-demo","private":true,"main":"src/index.js"}"#,
    )
    .unwrap();

    // 1. CommonJS `module.exports = { greet, deadExport }` + `module.exports = Child`
    std::fs::write(
        root.join("src/ns.js"),
        r#"function greet() {
  return "hi";
}
function deadExport() {
  return "bye";
}
module.exports = { greet, deadExport };
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("src/base.js"),
        r#"function Base() {}
Base.prototype.baseMethod = function baseMethod() {
  return 1;
};
module.exports = Base;
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("src/proto.js"),
        r#"var Base = require("./base");
var Child = Object.create(Base.prototype);
Child.childMethod = function childMethod() {
  return 2;
};
module.exports = Child;
exports.deadCjs = function deadCjs() {};
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("src/index.js"),
        r#"const ns = require("./ns");
const Child = require("./proto");
exports.run = function run() {
  return ns.greet() + String(Child.childMethod() + Child.baseMethod());
};
"#,
    )
    .unwrap();

    // 2. HTML `<link rel="stylesheet" href="/css/reset.css">` -> tag-only CSS vs orphan tag-only CSS
    std::fs::write(
        root.join("public/css/reset.css"),
        "body {\n  margin: 0;\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("public/css/orphan.css"),
        "body {\n  padding: 0;\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("index.html"),
        r#"<!doctype html>
<html>
  <head>
    <link rel="stylesheet" href="/css/reset.css">
  </head>
  <body>
    <script type="module" src="/app/entry.ts"></script>
  </body>
</html>
"#,
    )
    .unwrap();

    // 3. Nested `export * as` barrel in `internal_only`
    std::fs::write(
        root.join("app/leaf.ts"),
        r#"export function leafFn(): number {
  return 10;
}
export function callLeaf(): number {
  return leafFn();
}
"#,
    )
    .unwrap();
    std::fs::write(
        root.join("app/deep_leaf.ts"),
        r#"export function deepFn(): number {
  return 20;
}
export function callDeep(): number {
  return deepFn();
}
"#,
    )
    .unwrap();
    std::fs::write(root.join("app/barrel.ts"), "export * from \"./leaf\";\n").unwrap();
    std::fs::write(
        root.join("app/util_barrel.ts"),
        "export * as deep from \"./deep_leaf\";\n",
    )
    .unwrap();
    std::fs::write(
        root.join("app/mid.ts"),
        "import * as ns from \"./barrel\";\nexport { ns };\nexport * as util from \"./util_barrel\";\n",
    )
    .unwrap();
    std::fs::write(
        root.join("app/entry.ts"),
        r#"import * as mid from "./mid";
function startApp(): number {
  return mid.ns.callLeaf() + mid.util.deep.callDeep();
}
startApp();
"#,
    )
    .unwrap();

    let ws = Kndo::open(root).unwrap();
    let rep = ws.check(CheckOptions::default());

    let unused: Vec<String> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    let internal_only: Vec<String> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::InternalOnly)
        .map(|f| f.subject.render())
        .collect();

    assert!(
        !unused
            .iter()
            .any(|s| s == "src/ns.js" || s == "src/ns.js#greet"),
        "`src/ns.js` and `src/ns.js#greet` must stay live via `module.exports = {{ greet }}`; unused={unused:?}"
    );
    assert!(
        unused.iter().any(|s| s == "src/ns.js#deadExport"),
        "unused CJS object export `deadExport` must still be flagged unused; unused={unused:?}"
    );
    assert!(
        unused.iter().any(|s| s == "src/proto.js#deadCjs"),
        "unused CJS `exports.deadCjs` must still be flagged unused; unused={unused:?}"
    );
    assert!(
        !unused.iter().any(|s| s == "src/base.js"
            || s == "src/base.js#Base"
            || s == "src/base.js#Base.baseMethod"),
        "`src/base.js` and `Base.baseMethod` inherited via `Object.create(Base.prototype)` must stay live; unused={unused:?}"
    );
    assert!(
        !unused.iter().any(|s| s == "src/proto.js"
            || s == "src/proto.js#Child"
            || s == "src/proto.js#Child.childMethod"),
        "`src/proto.js#Child` and `childMethod` must stay live; unused={unused:?}"
    );
    assert!(
        !internal_only.iter().any(|s| s == "src/proto.js#Child"),
        "`src/proto.js#Child` must NOT be falsely flagged internal-only; internal_only={internal_only:?}"
    );

    assert!(
        !unused.iter().any(|s| s == "public/css/reset.css"),
        "tag-only CSS linked from `index.html` must stay live; unused={unused:?}"
    );
    assert!(
        unused.iter().any(|s| s == "public/css/orphan.css"),
        "unlinked orphan tag-only CSS must still be flagged unused; unused={unused:?}"
    );

    assert!(
        !internal_only
            .iter()
            .any(|s| s == "app/leaf.ts#leafFn" || s == "app/deep_leaf.ts#deepFn"),
        "symbols re-exported through nested `export * as` barrels must NOT be flagged internal-only; internal_only={internal_only:?}"
    );

    let health = ws.health();
    assert_eq!(
        health.resolution.ambiguous, 0,
        "all refs in CJS/HTML/barrel fixture must be decided; got {:?}",
        health.resolution
    );
}

#[test]
fn cyclic_named_and_namespace_barrel_reexports_do_not_overflow_stack() {
    let ws = Kndo::from_memory([
        (
            "package.json",
            br#"{"name":"cyclic-barrel-demo","private":true,"main":"src/index.ts"}"#.as_slice(),
        ),
        (
            "src/index.ts",
            br#"import * as a from "./a";
import * as c from "./c_a";
import * as m from "./m_a";
export function run(): unknown {
  return [a, c, m];
}
"#
            .as_slice(),
        ),
        // Direct 2-file cycle: `export { foo } from "./b"` <-> `export * as foo from "./a"`
        ("src/a.ts", b"export { foo } from \"./b\";\n".as_slice()),
        ("src/b.ts", b"export * as foo from \"./a\";\n".as_slice()),
        // Multi-hop cycle (exact shape): `export { foo } from "./c_b"` -> `export * as bar from "./c_c"` -> `export * from "./c_a"`
        ("src/c_a.ts", b"export { foo } from \"./c_b\";\n".as_slice()),
        ("src/c_b.ts", b"export * as bar from \"./c_c\";\n".as_slice()),
        ("src/c_c.ts", b"export * from \"./c_a\";\n".as_slice()),
        // Multi-hop cycle with a symbol used inside its own file & re-exported via `export *`
        (
            "src/m_a.ts",
            b"export { foo } from \"./m_b\";\nexport const leafVal = 1;\nexport const doubled = leafVal * 2;\n".as_slice(),
        ),
        (
            "src/m_b.ts",
            b"export * as bar from \"./m_c\";\nexport * from \"./m_c\";\n".as_slice(),
        ),
        ("src/m_c.ts", b"export * from \"./m_a\";\n".as_slice()),
    ])
    .unwrap();

    let rep = ws.check(CheckOptions::default());
    let internal_only: Vec<String> = rep
        .findings
        .iter()
        .filter(|f| f.check == Check::InternalOnly)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        !internal_only.iter().any(|s| s == "src/m_a.ts#leafVal"),
        "leafVal reached via cyclic wildcard barrel must not be flagged internal-only; got {internal_only:?}"
    );

    // Entrypoint itself is the 2-file cycle (`liveness::collect_reexported_symbols` + `internal_only`):
    let entry_ws = Kndo::from_memory([
        (
            "package.json",
            br#"{"name":"cycle-entry","main":"a.ts"}"#.as_slice(),
        ),
        ("a.ts", b"export { foo } from \"./b\";\n".as_slice()),
        ("b.ts", b"export * as foo from \"./a\";\n".as_slice()),
    ])
    .unwrap();
    let _ = entry_ws.check(CheckOptions::default());

    // Entrypoint itself is a 3-file multi-hop cycle:
    let multihop_entry_ws = Kndo::from_memory([
        (
            "package.json",
            br#"{"name":"cycle-multihop-entry","main":"a.ts"}"#.as_slice(),
        ),
        ("a.ts", b"export { foo } from \"./b\";\n".as_slice()),
        ("b.ts", b"export * as bar from \"./c\";\n".as_slice()),
        ("c.ts", b"export * from \"./a\";\n".as_slice()),
    ])
    .unwrap();
    let _ = multihop_entry_ws.check(CheckOptions::default());
}

#[test]
fn rust_self_calls_assoc_types_dsl_macro_let_shadow_and_unwrap_or_else_inference() {
    let ws = Kndo::from_memory([
        (
            "Cargo.toml",
            br#"[package]
name = "repro-rust"
version = "0.1.0"
edition = "2021"
"#
            .as_slice(),
        ),
        (
            "src/lib.rs",
            br#"pub fn lib_entry() -> usize { 1 }
"#
            .as_slice(),
        ),
        (
            "src/cli.rs",
            br#"pub struct Cli {
    pub color: bool,
}

impl Cli {
    pub(crate) fn mode(&self) -> u8 {
        if self.color { 1 } else { 0 }
    }
}
"#
            .as_slice(),
        ),
        (
            "src/events/mod.rs",
            br#"pub mod registry;
pub mod samples;
"#
            .as_slice(),
        ),
        (
            "src/events/samples.rs",
            br#"pub(crate) fn run_created() -> &'static str {
    "run_created"
}
"#
            .as_slice(),
        ),
        (
            "src/events/registry.rs",
            br#"use super::samples;

macro_rules! event_kinds {
    ($($tt:tt)*) => {};
}

pub fn register_all() {
    event_kinds! {
        sample samples::run_created;
    }
}
"#
            .as_slice(),
        ),
        (
            "src/iter_repro.rs",
            br#"pub trait Folder<Item> {
    fn consume(self, item: Item) -> Self;
    fn complete(self) -> String;
}

pub trait Consumer<Item> {
    type Folder;
    fn into_folder(self) -> Self::Folder;
}

pub trait IntoParallelIterator {
    type Iter;
    fn into_par_iter(self) -> Self::Iter;
}

pub struct Heap<T>(T);
pub struct IntoIter<T> {
    inner: T,
}
impl<T> IntoParallelIterator for Heap<T> {
    type Iter = IntoIter<T>;
    fn into_par_iter(self) -> Self::Iter {
        IntoIter { inner: self.0 }
    }
}

pub struct Iter<T> {
    inner: T,
}
impl<T: Clone> Clone for Iter<T> {
    fn clone(&self) -> Self {
        Iter {
            inner: self.inner.clone(),
        }
    }
}

pub fn make_iter<T>(v: T) -> Iter<T> {
    Iter { inner: v }
}

pub struct ListStringFolder(String);
impl Folder<char> for ListStringFolder {
    fn consume(mut self, item: char) -> Self {
        self.0.push(item);
        self
    }
    fn complete(self) -> String {
        self.0
    }
}

pub struct ListStringConsumer;
impl Consumer<char> for ListStringConsumer {
    type Folder = ListStringFolder;
    fn into_folder(self) -> Self::Folder {
        ListStringFolder(String::new())
    }
}

pub fn use_consumer(c: ListStringConsumer) -> String {
    let f = c.into_folder();
    let f = f.consume('a');
    f.complete()
}
"#
            .as_slice(),
        ),
        (
            "src/main.rs",
            br#"mod cli;
mod events;
mod iter_repro;

fn helper(x: usize) -> usize {
    x + 1
}

mod inline {
    fn inner_helper(x: usize) -> usize {
        x + 2
    }
    pub fn call_inner(x: usize) -> usize {
        self::inner_helper(x)
    }
}

fn turned(x: usize) -> bool {
    x > 0
}

fn count_turned(xs: &[usize]) -> usize {
    let turned = xs.iter().filter(|&&x| turned(x));
    let turned = turned.count();
    turned
}

fn main() {
    let cli = cli::Cli::from_arg_matches().unwrap_or_else(|_| panic!("fail"));
    let _ = cli.color;
    let _ = cli.mode();
    events::registry::register_all();
    let h = iter_repro::Heap(1u32);
    let _ = iter_repro::IntoParallelIterator::into_par_iter(h);
    let it = iter_repro::make_iter(1u32);
    let _ = it.clone();
    let _ = iter_repro::use_consumer(iter_repro::ListStringConsumer);
    let _ = self::helper(1);
    let _ = inline::call_inner(2);
    let _ = count_turned(&[1, 2]);
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let rep = ws.check(CheckOptions::only([Check::Unused]));
    let unused: Vec<String> = rep.findings.iter().map(|f| f.subject.render()).collect();
    for expected_live in [
        "src/main.rs#helper",
        "src/main.rs#inner_helper",
        "src/main.rs#turned",
        "src/cli.rs#Cli.mode",
        "src/events/samples.rs#run_created",
        "src/iter_repro.rs#Iter.inner",
        "src/iter_repro.rs#IntoIter.inner",
        "src/iter_repro.rs#ListStringFolder.complete",
    ] {
        assert!(
            !unused.iter().any(|u| u.ends_with(expected_live)),
            "expected `{expected_live}` to be live (not unused); unused={unused:?}"
        );
    }
}

#[test]
fn java_same_name_field_and_method_disambiguate_calls_vs_field_reads() {
    let ws = Kndo::from_memory([
        (
            "pom.xml",
            br#"<project><modelVersion>4.0.0</modelVersion><groupId>ex</groupId><artifactId>demo</artifactId><version>1.0</version></project>"#.as_slice(),
        ),
        (
            "src/main/java/ex/Adapter.java",
            br#"package ex;

public class Adapter {
    private String delegate = "val";

    String delegate() {
        return this.delegate;
    }

    public String callBare() {
        return delegate();
    }

    public String callThis() {
        return this.delegate();
    }

    public String callOther(Adapter other) {
        return other.delegate();
    }

    public String readBareField() {
        return delegate;
    }
}
"#
            .as_slice(),
        ),
        (
            "src/main/java/ex/Main.java",
            br#"package ex;

public class Main {
    public static void main(String[] args) {
        Adapter a = new Adapter();
        String s = a.callBare() + a.callThis() + a.callOther(a) + a.readBareField();
        System.out.println(s);
    }
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let rep = ws.check(CheckOptions::only([Check::Unused]));
    assert!(
        rep.findings.is_empty(),
        "both Adapter.delegate field and Adapter.delegate() method should be live; got {:?}",
        rep.findings
    );

    // Verify `Adapter.delegate()` (method) has incoming edges from `callBare`, `callThis`, `callOther`.
    let g = ws.graph();
    let adapter_fid = g
        .files
        .iter()
        .position(|f| f.path.as_str().ends_with("Adapter.java"))
        .unwrap();
    let method_idx = g.files[adapter_fid]
        .ir
        .symbols
        .iter()
        .position(|s| s.name == "delegate" && s.kind == kndo_model::SymbolKind::Method)
        .unwrap();
    let field_idx = g.files[adapter_fid]
        .ir
        .symbols
        .iter()
        .position(|s| s.name == "delegate" && s.kind == kndo_model::SymbolKind::Field)
        .unwrap();
    let method_sym = kndo_model::SymbolId::new(
        kndo_model::FileId(adapter_fid as u32),
        kndo_model::DeclIdx(method_idx as u32),
    );
    let field_sym = kndo_model::SymbolId::new(
        kndo_model::FileId(adapter_fid as u32),
        kndo_model::DeclIdx(field_idx as u32),
    );
    let method_used_by = g
        .used_by(&g.format_symbol(method_sym))
        .expect("method used_by");
    assert!(
        method_used_by.len() >= 3,
        "expected >=3 call edges on Adapter.delegate() (bare, this, other), got {method_used_by:?}"
    );
    let field_used_by = g
        .used_by(&g.format_symbol(field_sym))
        .expect("field used_by");
    assert!(
        field_used_by.len() >= 2,
        "expected >=2 field-read edges on Adapter.delegate, got {field_used_by:?}"
    );
}

/// The finding `check` reports on `subject`, as `Subject::render` writes it.
fn finding_on<'a>(report: &'a kndo::Report, check: Check, subject: &str) -> &'a kndo::Finding {
    report
        .findings
        .iter()
        .find(|f| f.check == check && f.subject.render() == subject)
        .unwrap_or_else(|| panic!("no {check:?} finding on {subject}: {:#?}", report.findings))
}

/// The ids of the findings on `subjects`, sorted as `resolved_by` keeps them.
fn ids_of(report: &kndo::Report, subjects: &[(Check, &str)]) -> Vec<kndo::FindingId> {
    let mut ids: Vec<kndo::FindingId> = subjects
        .iter()
        .map(|&(check, subject)| finding_on(report, check, subject).id.clone())
        .collect();
    ids.sort();
    ids
}

#[test]
fn a_leak_through_code_other_findings_report_stays_with_what_resolves_it() {
    let ws = Kndo::from_memory([
        (
            "package.json",
            r#"{"name":"fixture","version":"1.0.0","main":"src/index.ts"}"#,
        ),
        (
            "src/index.ts",
            "import { run } from './run';\nimport { kept } from './old';\n\
             export function main(): number {\n  return run() + kept();\n}\n",
        ),
        (
            "src/old.ts",
            "import { make } from './run';\nimport { gone } from './missing';\n\
             export function kept(): number {\n  return 0;\n}\n\
             function legacy(): number {\n  return make().n + gone();\n}\n",
        ),
        (
            "src/run.ts",
            "interface Shape { n: number }\n\
             export function make(): Shape {\n  return { n: 0 };\n}\n\
             export function run(): number {\n  return make().n;\n}\n\
             export function oldMake(): Shape {\n  return { n: 1 };\n}\n",
        ),
    ])
    .unwrap();

    let report = ws.check(CheckOptions::default());

    // `make` is internal-only only because `legacy`, which a probable finding
    // reports unused, uses it: the leak holds until that narrowing is written.
    let leak = finding_on(&report, Check::PrivateTypeLeak, "src/run.ts#make");
    assert_eq!(
        leak.message,
        "exported function `make` exposes non-exported type(s): Shape"
    );
    assert_eq!(leak.confidence, kndo::Confidence::Certain);
    assert!(leak.depends_on.is_empty());
    assert_eq!(
        leak.resolved_by,
        ids_of(&report, &[(Check::InternalOnly, "src/run.ts#make")])
    );
    let unused_leak = finding_on(&report, Check::PrivateTypeLeak, "src/run.ts#oldMake");
    assert_eq!(
        unused_leak.resolved_by,
        ids_of(&report, &[(Check::Unused, "src/run.ts#oldMake")])
    );
}

#[test]
fn a_skew_unused_declarations_hold_stays_with_what_resolves_it() {
    let manifest = |name: &str, deps: &str| {
        format!(
            "{{\"name\":\"{name}\",\"private\":true,\"main\":\"src/index.ts\",\"dependencies\":{{{deps}}}}}"
        )
    };
    let ws = Kndo::from_memory([
        (
            "package.json".to_string(),
            r#"{"name":"fixture","private":true,"workspaces":["packages/*"]}"#.to_string(),
        ),
        (
            "packages/a/package.json".to_string(),
            manifest("a", r#""left-pad":"1.0.0","chalk":"5.0.0""#),
        ),
        (
            "packages/a/src/index.ts".to_string(),
            "import leftPad from 'left-pad';\nimport chalk from 'chalk';\n\
             export function main(): string { return leftPad('a', 3) + chalk.red('b'); }\n"
                .to_string(),
        ),
        (
            "packages/b/package.json".to_string(),
            manifest("b", r#""left-pad":"1.3.0","chalk":"4.0.0""#),
        ),
        (
            "packages/b/src/index.ts".to_string(),
            "export function main(): number { return 1; }\n".to_string(),
        ),
        (
            "packages/c/package.json".to_string(),
            manifest("c", r#""left-pad":"2.0.0","chalk":"4.0.0""#),
        ),
        (
            "packages/c/src/index.ts".to_string(),
            "import chalk from 'chalk';\nexport function main(): string { return chalk.red('c'); }\n"
                .to_string(),
        ),
    ])
    .unwrap();

    let report = ws.check(CheckOptions::default());

    // Every version but the one `a` imports goes with an unused declaration.
    let skew = finding_on(&report, Check::VersionSkew, "workspace -> left-pad");
    assert_eq!(
        skew.message,
        "package `left-pad` has multiple versions across workspace: \
         1.0.0 (a) vs 1.3.0 (b) vs 2.0.0 (c)"
    );
    assert_eq!(
        skew.resolved_by,
        ids_of(
            &report,
            &[
                (Check::UnusedDependency, "b -> left-pad"),
                (Check::UnusedDependency, "c -> left-pad"),
            ]
        )
    );
    // `c` imports chalk 4.0.0, so removing `b`'s declaration ends nothing.
    let skew = finding_on(&report, Check::VersionSkew, "workspace -> chalk");
    assert!(skew.resolved_by.is_empty(), "{skew:?}");
}

#[test]
fn a_duplicate_unused_code_holds_stays_with_what_resolves_it() {
    let body = |name: &str, export: &str| {
        format!(
            "{export}function {name}(n: number): number {{\n  if (n > 1) {{\n    return n * 2;\n  }}\n  \
             if (n < -1) {{\n    return n * 3;\n  }}\n  return n;\n}}\n"
        )
    };
    let index = format!(
        "{}{}{}export function main(): number {{\n  return third(2);\n}}\n",
        body("first", ""),
        body("second", ""),
        body("third", "")
    );
    let ws = Kndo::from_memory([
        (
            "package.json",
            r#"{"name":"fixture","private":true,"main":"src/index.ts"}"#,
        ),
        ("src/index.ts", index.as_str()),
    ])
    .unwrap();

    let report = ws.check(CheckOptions::default());

    // `second` goes with its own removal; `third` stays a duplicate until
    // both bodies before it go.
    let second = finding_on(&report, Check::Duplicate, "src/index.ts#second");
    assert_eq!(
        second.message,
        "function `second` duplicates `first` at src/index.ts:1 (3 structurally identical bodies, 9 lines)"
    );
    assert_eq!(
        second.resolved_by,
        ids_of(&report, &[(Check::Unused, "src/index.ts#second")])
    );
    let third = finding_on(&report, Check::Duplicate, "src/index.ts#third");
    assert_eq!(
        third.resolved_by,
        ids_of(
            &report,
            &[
                (Check::Unused, "src/index.ts#first"),
                (Check::Unused, "src/index.ts#second"),
            ]
        )
    );
}

#[test]
fn an_undeclared_package_unused_code_imports_stays_with_what_resolves_it() {
    let ws = Kndo::from_memory([
        (
            "package.json",
            r#"{"name":"fixture","private":true,"main":"src/index.ts"}"#,
        ),
        (
            "src/index.ts",
            "import { pad } from 'left-pad-x';\n\
             export function main(): string {\n  return pad('a');\n}\n\
             function oneYaml(): string {\n  const y = require('yaml-x');\n  return y.name;\n}\n\
             function otherYaml(): string {\n  const y = require('yaml-x');\n  return y.name;\n}\n",
        ),
        (
            "src/old.ts",
            "import { pad } from 'left-pad-x';\nimport chalk from 'chalk-x';\n\
             export function padded(): string {\n  return pad('b') + chalk.red('c');\n}\n",
        ),
    ])
    .unwrap();

    let report = ws.check(CheckOptions::default());

    let used = finding_on(
        &report,
        Check::UndeclaredDependency,
        "fixture -> left-pad-x",
    );
    assert!(used.resolved_by.is_empty(), "{used:?}");
    let in_unused_file = finding_on(&report, Check::UndeclaredDependency, "fixture -> chalk-x");
    assert_eq!(
        in_unused_file.message,
        "package `chalk-x` is imported in unit `fixture` but not declared in its manifest"
    );
    assert_eq!(
        in_unused_file.resolved_by,
        ids_of(&report, &[(Check::Unused, "src/old.ts")])
    );
    let in_two_functions = finding_on(&report, Check::UndeclaredDependency, "fixture -> yaml-x");
    assert_eq!(
        in_two_functions.resolved_by,
        ids_of(
            &report,
            &[
                (Check::Unused, "src/index.ts#oneYaml"),
                (Check::Unused, "src/index.ts#otherYaml"),
            ]
        )
    );
}

#[test]
fn an_export_the_user_keeps_still_exposes_the_types_in_its_signature() {
    let run = |keep: &str| {
        format!(
            "export interface Shape {{\n  n: number;\n}}\n{keep}\
             export function makeShape(): Shape {{\n  return {{ n: 0 }};\n}}\n\
             export function run(): number {{\n  return makeShape().n;\n}}\n"
        )
    };
    let suppressed = run("// kndo-ignore: internal-only -- consumed by a plugin\n");
    let exempt = run("");
    for (run, config) in [
        (suppressed.as_str(), ""),
        (
            exempt.as_str(),
            "[overrides]\nexempt_symbols = [\"*#makeShape\"]\n",
        ),
    ] {
        let ws = Kndo::from_memory([
            (
                "package.json",
                r#"{"name":"fixture","private":true,"main":"src/index.ts"}"#,
            ),
            (
                "src/index.ts",
                "import { run } from './run';\nexport function main(): number {\n  return run();\n}\n",
            ),
            ("src/run.ts", run),
            ("kndo.toml", config),
        ])
        .unwrap();

        let report = ws.check(CheckOptions::default());

        let internal_only: Vec<String> = report
            .findings
            .iter()
            .filter(|f| f.check == Check::InternalOnly)
            .map(|f| f.message.clone())
            .collect();
        assert!(internal_only.is_empty(), "{config}: {internal_only:?}");
    }
}

#[test]
fn a_kept_function_keeps_the_function_it_is_nested_in_and_what_it_calls() {
    let ts = |keep: &str| {
        format!(
            "export function main() {{ return 3; }}\nfunction outer() {{\n{keep}  \
             function retainedInner() {{ return downstream(); }}\n  return 18;\n}}\n\
             function downstream() {{ return 23; }}\n"
        )
    };
    let suppressed = ts("  // kndo-ignore: unused -- registered with external host\n");
    let exempt = ts("");
    let package = r#"{"name":"fixture","private":true,"main":"index.ts"}"#;
    let pyproject = "[project]\nname = \"edge\"\nversion = \"0.1.0\"\n\n\
                     [project.scripts]\nedge = \"app.main:main\"\n";
    let python = "def main():\n    return 42\n\ndef _outer():\n    \
                  # kndo-ignore: unused -- documentation hook\n    def _keep():\n        \
                  return _target() + 3\n    return 6\n\ndef _target():\n    return 12\n";
    let projects: [Vec<(&str, &str)>; 3] = [
        vec![("package.json", package), ("index.ts", &suppressed)],
        vec![
            ("package.json", package),
            ("index.ts", &exempt),
            (
                "kndo.toml",
                "[overrides]\nexempt_symbols = [\"*#retainedInner\"]\n",
            ),
        ],
        vec![
            ("pyproject.toml", pyproject),
            ("app/__init__.py", ""),
            ("app/main.py", python),
        ],
    ];
    for files in projects {
        let ws = Kndo::from_memory(files.clone()).unwrap();

        let report = ws.check(CheckOptions::default());

        let unused: Vec<String> = report
            .findings
            .iter()
            .filter(|f| f.check == Check::Unused)
            .map(|f| f.message.clone())
            .collect();
        assert!(unused.is_empty(), "{:?}: {unused:?}", files.last());
    }
}

#[test]
fn a_file_the_user_keeps_uses_what_it_imports() {
    let ws = Kndo::from_memory([
        (
            "package.json",
            r#"{"name":"fixture","private":true,"main":"src/index.ts"}"#,
        ),
        (
            "src/index.ts",
            "import { run } from './run';\nexport function main(): number {\n  return run();\n}\n",
        ),
        (
            "src/run.ts",
            "export function run(): number {\n  return 0;\n}\n\
             export function neededByPlugin(): number {\n  return 7;\n}\n",
        ),
        (
            "src/plugin.ts",
            "// kndo-ignore: unused -- loaded by a plugin host\n\
             import { neededByPlugin } from './run';\n\
             export function plugin(): number {\n  return neededByPlugin();\n}\n",
        ),
    ])
    .unwrap();

    let report = ws.check(CheckOptions::default());

    let unused: Vec<String> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.message.clone())
        .collect();
    assert!(unused.is_empty(), "{unused:?}");
    assert_eq!(report.suppressed, 1);
}

#[test]
fn without_an_entry_a_type_whose_only_method_is_unused_is_unused() {
    let ws = Kndo::from_memory([("legacy.ts", "class Obsolete {\n  m() {}\n}\n")]).unwrap();

    let report = ws.check(CheckOptions::default());

    let mut unused: Vec<String> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    unused.sort();
    assert_eq!(unused, ["legacy.ts#Obsolete", "legacy.ts#Obsolete.m"]);
}

#[test]
fn a_file_only_unused_code_imports_is_unused_in_the_first_report() {
    let package = r#"{"name":"fixture","private":true,"main":"src/index.ts"}"#;
    let pyproject = "[project]\nname = \"edge\"\nversion = \"0.1.0\"\n\n\
                     [project.scripts]\nedge = \"app.main:main\"\n";
    // A required file, a dynamically imported one, and a package whose
    // `__init__` re-exports, which the flood keeps alive whatever is bound.
    let cases: [(Vec<(&str, &str)>, &str, &str); 3] = [
        (
            vec![
                ("package.json", package),
                (
                    "src/index.ts",
                    "export function run(): number {\n  return 0;\n}\n\n\
                     function dead(): void {\n  require('./plugin');\n}\n",
                ),
                ("src/plugin.ts", "console.log('plugin');\n"),
            ],
            "src/plugin.ts",
            "src/index.ts#dead",
        ),
        (
            vec![
                ("package.json", package),
                (
                    "src/index.ts",
                    "export function main() { return 5; }\n\
                     function dead() { return import('./a').then(a => a.feature()); }\n",
                ),
                ("src/a.ts", "export function feature() { return 23; }\n"),
            ],
            "src/a.ts",
            "src/index.ts#dead",
        ),
        (
            vec![
                ("pyproject.toml", pyproject),
                ("app/__init__.py", ""),
                (
                    "app/main.py",
                    "def main():\n    return 42\n\ndef _dead():\n    \
                     from app.plugins import hook\n    return hook()\n",
                ),
                ("app/plugins/__init__.py", "from .core import hook\n"),
                ("app/plugins/core.py", "def hook():\n    return 1\n"),
            ],
            "app/plugins/__init__.py",
            "app/main.py#_dead",
        ),
    ];
    for (files, file, holder) in cases {
        let ws = Kndo::from_memory(files).unwrap();

        let report = ws.check(CheckOptions::default());

        let holder = finding_on(&report, Check::Unused, holder);
        let file = finding_on(&report, Check::Unused, file);
        assert_eq!(file.depends_on, std::slice::from_ref(&holder.id));
    }
}

#[test]
fn a_decorator_or_a_rule_goes_with_the_code_it_belongs_to() {
    let package = r#"{"name":"fixture","private":true,"main":"index.ts"}"#;
    let pyproject = "[project]\nname = \"edge\"\nversion = \"0.1.0\"\n\n\
                     [project.scripts]\nedge = \"app.main:main\"\n";
    let cases: [(Vec<(&str, &str)>, &[(&str, &str)]); 3] = [
        (
            vec![
                ("package.json", package),
                (
                    "index.ts",
                    "export function main() { return new Old().live(); }\n\
                     class Old {\n  @methodMark\n  work() { return 1; }\n  live() { return 2; }\n}\n\
                     function methodMark(_v: unknown, _c: ClassMethodDecoratorContext) {}\n",
                ),
            ],
            &[("index.ts#methodMark", "index.ts#Old.work")],
        ),
        (
            vec![
                ("pyproject.toml", pyproject),
                ("app/__init__.py", ""),
                (
                    "app/main.py",
                    "def main():\n    return 42\n\ndef _decorate(fn):\n    return fn\n\n\
                     @_decorate\ndef _dead():\n    return 3\n",
                ),
            ],
            &[("app/main.py#_decorate", "app/main.py#_dead")],
        ),
        (
            vec![
                (
                    "index.html",
                    "<!doctype html><html lang=\"en\"><head>\
                     <link rel=\"stylesheet\" href=\"main.css\"></head>\
                     <body><div class=\"alive\">ok</div></body></html>\n",
                ),
                (
                    "main.css",
                    ":root {\n  --active: 7px;\n  --stale: 20px;\n}\n\
                     .alive { width: var(--active); }\n\
                     .ghost { width: var(--stale); animation: fade 1s; }\n\
                     @keyframes fade { from { opacity: 0; } to { opacity: 1; } }\n",
                ),
            ],
            &[
                ("main.css#--stale", "main.css#ghost"),
                ("main.css#fade", "main.css#ghost"),
            ],
        ),
    ];
    for (files, held) in cases {
        let ws = Kndo::from_memory(files).unwrap();

        let report = ws.check(CheckOptions::default());

        for &(subject, holder) in held {
            let holder = finding_on(&report, Check::Unused, holder);
            let finding = finding_on(&report, Check::Unused, subject);
            assert_eq!(
                finding.depends_on,
                std::slice::from_ref(&holder.id),
                "{subject}"
            );
        }
    }
}
