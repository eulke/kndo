use kndo::analyze::{self, CheckOptions};
use kndo::{Check, Kndo, Subject};

#[test]
fn go_cross_file_type_resolution_and_dead_code() {
    let ws = Kndo::from_memory([
        (
            "go.mod",
            b"module github.com/acme/demo\n\nrequire (\n\tgithub.com/unused/pkg v1.0.0\n)\n".as_slice(),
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
    let callers = ws.used_by("user/methods.go#User.Greet").expect("User.Greet symbol");
    assert_eq!(callers.len(), 1, "expected exactly 1 caller for User.Greet, got {callers:?}");
    assert_eq!(callers[0].from, "cmd/main.go#main");

    // 2. Impact analysis over real symbol edges: changing `User.Name` affects `User.Greet` and `main`!
    let impact = ws.impact("user/user.go#User.Name").expect("User.Name impact");
    assert!(
        impact.affected_symbols.iter().any(|s| s == "user/methods.go#User.Greet"),
        "expected User.Greet in impact, got {:?}",
        impact.affected_symbols
    );
    assert!(
        impact.affected_symbols.iter().any(|s| s == "cmd/main.go#main"),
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
        unused_syms.iter().any(|s| s == "user/methods.go#User.unusedSecret"),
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
        unused_deps.iter().any(|s| s.contains("github.com/unused/pkg")),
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
    let send_callers = ws.used_by("src/api/client.ts#Client.send").expect("Client.send");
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
    assert!(report
        .findings
        .iter()
        .any(|f| f.check == Check::Unused && f.subject.render() == "src/api/client.ts#Client.deadMethod"));
    assert!(!report
        .findings
        .iter()
        .any(|f| f.check == Check::Unused && f.subject.render() == "src/api/client.ts#Client.send"));

    // `localOnlyHelper` is exported in a private package and only used in `client.ts` -> `internal-only`!
    assert!(report.findings.iter().any(|f| {
        f.check == Check::InternalOnly && f.subject.render() == "src/api/client.ts#localOnlyHelper"
    }));

    // Runtime import cycle between cycleA.ts and cycleB.ts detected:
    assert!(report.findings.iter().any(|f| f.check == Check::Cyclic));

    // Unused dependency `lodash` detected, used `zod` NOT flagged:
    assert!(report.findings.iter().any(|f| {
        f.check == Check::UnusedDependency && f.subject.render().contains("lodash")
    }));
    assert!(!report.findings.iter().any(|f| {
        f.check == Check::UnusedDependency && f.subject.render().contains("zod")
    }));

    // 3. Embedded client calling standalone pure analysis functions directly on `&CodeGraph`!
    let graph = ws.graph();
    let cycles_only = analyze::cyclic(graph);
    assert_eq!(cycles_only.len(), 1);

    let selective = ws.check(CheckOptions::only([Check::Cyclic, Check::UnusedDependency]));
    assert!(selective
        .findings
        .iter()
        .all(|f| matches!(f.check, Check::Cyclic | Check::UnusedDependency)));
}

#[test]
fn inline_suppression_and_config_work_through_file_source() {
    let ws = Kndo::from_memory([
        ("kndo.toml", b"[checks]\ndisabled = [\"internal-only\"]\n".as_slice()),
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
    assert!(!report.findings.iter().any(|f| f.check == Check::InternalOnly));
    assert!(!report
        .findings
        .iter()
        .any(|f| f.subject.render().contains("suppressedDead")));
    assert!(report
        .findings
        .iter()
        .any(|f| f.subject.render().contains("realDead")));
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
    let callers = ws.used_by("src/client.rs#Client.send").expect("Client.send");
    assert_eq!(callers.len(), 1, "expected 1 caller for Client.send, got {callers:?}");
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
        unused.iter().any(|s| s == "src/client.rs#Client.dead_method"),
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
    assert_eq!(callers.len(), 1, "expected Kotlin caller of Java Client.send, got {callers:?}");
    assert_eq!(callers[0].from, "src/main/kotlin/com/acme/App.kt#App.run");

    let report = ws.check(CheckOptions::default());
    let unused: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();

    assert!(
        unused.iter().any(|s| s == "src/main/java/com/acme/Client.java#Client.deadPrivate"),
        "Java deadPrivate must be unused; got {unused:?}"
    );
    assert!(
        unused.iter().any(|s| s == "src/main/kotlin/com/acme/App.kt#App.deadKotlin"),
        "Kotlin deadKotlin must be unused; got {unused:?}"
    );
    assert!(!unused.iter().any(|s| s.contains("send")));
    assert!(report.findings.iter().any(|f| {
        f.check == Check::UnusedDependency && f.subject.render().contains("org.unused:ghost")
    }));
}
