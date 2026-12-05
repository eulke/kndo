#![cfg(test)]

use kndo::analyze::CheckOptions;
use kndo::{Check, FileRole, Kndo};

#[test]
fn go_visibility_capping_embeds_assertions_elided_literals_and_grpc() {
    let ws = Kndo::from_memory([
        (
            "go.mod",
            b"module example.com/app\n\nrequire google.golang.org/grpc v1.60.0\n".as_slice(),
        ),
        (
            "pkg/types.go",
            br#"package pkg

type Runner interface {
	Run()
}

type PingReader interface {
	Ping()
	Read(p []byte) (int, error)
}

type Inner struct{}

func (i *Inner) Ping() {}

type Outer struct {
	*Inner
}

func (o *Outer) Read(p []byte) (int, error) { return 0, nil }

type callbacks struct {
	Secret int
}

func (c *callbacks) Run() {}
func (c callbacks) ValueMethod() {}
func (c (*callbacks)) ParenMethod() {}

type Param struct {
	Key   string
	Value int
}

type StreamImpl struct{}

func (s *StreamImpl) SendMsg(m any) error { return nil }
func (s *StreamImpl) RecvMsg(m any) error { return nil }

func UseAll(r Runner, pr PingReader) ([]Param, map[string]Param, *StreamImpl) {
	cb := &callbacks{Secret: 1}
	cb.ValueMethod()
	cb.ParenMethod()
	r.Run()
	_ = pr
	var _ Runner = (*callbacks)(nil)
	var _ PingReader = &Outer{}
	return []Param{{Key: "k"}}, map[string]Param{"a": {Value: 42}}, &StreamImpl{}
}
"#
            .as_slice(),
        ),
        (
            "cmd/main.go",
            br#"package main

import (
	"example.com/app/pkg"
	"google.golang.org/grpc"
)

func main() {
	var _ grpc.ClientStream
	var _ = pkg.UseAll(&pkg.Outer{}, &pkg.Outer{})
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let report = ws.check(CheckOptions::default());

    let leaks: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::PrivateTypeLeak)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        leaks.is_empty(),
        "expected no private-type-leak on capped Go receiver/members, got {leaks:?}"
    );

    let unused: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    for live in [
        "Inner.Ping",
        "Outer.Read",
        "callbacks.Run",
        "Param.Key",
        "Param.Value",
        "StreamImpl.SendMsg",
        "StreamImpl.RecvMsg",
    ] {
        assert!(
            !unused.iter().any(|u| u.contains(live)),
            "expected `{live}` to be live, got unused={unused:?}"
        );
    }
}

#[test]
fn kotlin_visibility_moshi_recovery_kotest_actual_gradle_and_arrow() {
    let ws = Kndo::from_memory([
        (
            "settings.gradle.kts",
            b"rootProject.name = \"demo\"\n".as_slice(),
        ),
        (
            "build.gradle.kts",
            br#"import org.jetbrains.kotlin.gradle.tasks.KotlinCompile
dependencies {
    implementation("io.kotest:kotest-runner-junit5:5.8.0")
    implementation("io.arrow-kt:arrow-core:1.2.1")
}
"#
            .as_slice(),
        ),
        (
            "src/main/kotlin/demo/Serializers.kt",
            br#"package demo

internal class InternalPayload(val id: Int)

internal object IntSerializer {
    override fun serialize(p: InternalPayload): String = """
        id=${p.id}
    """
}

public sealed class JsonReader {
    public class Options
    private constructor(
        internal val strings: Array<String>
    ) {
        public companion object {
            public fun of(vararg strings: String): Options = Options(arrayOf())
        }
    }

    public enum class Token {
        BEGIN_ARRAY,
        END_ARRAY
    }
}

actual fun platformTag(): String = "jvm"

actual class PlatformBox {
    actual fun label(): String = "box"
}

@optics
data class UserOptic(val name: String)

fun entry(): String {
    val tok = JsonReader.Token.BEGIN_ARRAY
    val opts = JsonReader.Options.of("a")
    val ser = IntSerializer
    val box = PlatformBox()
    val u = UserOptic("ada")
    return "${tok}-${opts.strings.size}-${ser}-${box}-${u.name}"
}
"#
            .as_slice(),
        ),
        (
            "src/main/kotlin/demo/Main.kt",
            br#"package demo
fun main() {
    println(entry())
}
"#
            .as_slice(),
        ),
        (
            "src/commonTest/kotlin/demo/MyFunSpec.kt",
            br#"package demo

class MyFunSpec : FunSpec({
    test("works") {}
})

actual fun testPlatformHelper() {}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let gradle_file = ws
        .graph()
        .files
        .iter()
        .find(|f| f.path.as_str() == "build.gradle.kts")
        .expect("build.gradle.kts");
    assert_eq!(gradle_file.ir.role, FileRole::Tooling);

    let reader_file = ws
        .graph()
        .files
        .iter()
        .find(|f| {
            f.path.as_str().ends_with("JsonReader.kt")
                || f.path.as_str().ends_with("Serializers.kt")
        })
        .expect("Serializers.kt");
    assert!(
        reader_file.ir.unread.is_empty(),
        "expected 0 unread spans after Kotlin constructor recovery, got {:?}",
        reader_file.ir.unread
    );

    let report = ws.check(CheckOptions::default());

    let undeclared: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::UndeclaredDependency)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        !undeclared
            .iter()
            .any(|u| u.contains("jetbrains") || u.contains("gradle")),
        "build.gradle.kts tooling file must not emit gradle undeclared-dependency, got {undeclared:?}"
    );

    let leaks: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::PrivateTypeLeak)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        leaks.is_empty(),
        "internal object override should not leak InternalPayload, got {leaks:?}"
    );

    let unused: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    for live in [
        "JsonReader",
        "Options",
        "Token",
        "BEGIN_ARRAY",
        "platformTag",
        "PlatformBox.label",
        "MyFunSpec",
        "testPlatformHelper",
        "IntSerializer.serialize",
    ] {
        assert!(
            !unused.iter().any(|u| u.contains(live)),
            "expected `{live}` to be live, got unused={unused:?}"
        );
    }
}

#[test]
fn rust_shadowing_macros_pub_mod_chains_pyo3_and_local_impl() {
    let ws = Kndo::from_memory([
        (
            "Cargo.toml",
            br#"[workspace]
members = ["core_crate", "app_crate"]
"#
            .as_slice(),
        ),
        (
            "core_crate/Cargo.toml",
            br#"[package]
name = "core_crate"
version = "0.1.0"
edition = "2024"
publish = false
"#
            .as_slice(),
        ),
        (
            "core_crate/src/lib.rs",
            br#"
pub mod layout;
pub mod internal_only_mod;
"#
            .as_slice(),
        ),
        (
            "core_crate/src/layout.rs",
            br#"
pub struct Rect {
    pub w: u32,
}
"#
            .as_slice(),
        ),
        (
            "core_crate/src/internal_only_mod.rs",
            br#"
pub fn dead_in_unpublished_crate() {}
"#
            .as_slice(),
        ),
        (
            "app_crate/Cargo.toml",
            br#"[package]
name = "app_crate"
version = "0.1.0"
edition = "2024"

[dependencies]
core_crate = { path = "../core_crate" }
pyo3 = "0.21"
"#
            .as_slice(),
        ),
        (
            "app_crate/src/lib.rs",
            br#"
pub use core_crate::layout;

macro_rules! crate_root {
    () => {
        pub mod macro_mod;
    };
}
crate_root!();

cfg_fs! {
    pub mod fs;
}

#[cfg_attr(feature = "alt", path = "alt_impl.rs")]
pub mod imp;

mod inline_mod {
    pub fn inline_helper() -> i32 { 7 }
}
use inline_mod::*;

fn f(x: i32) -> i32 { x + 1 }

pub trait LocalTrait {
    fn hit(&self) -> i32;
}

pub struct PyFoo;

#[pymethods]
impl PyFoo {
    pub fn py_method(&self) -> i32 {
        let f = if true { f(10) } else { 0 };
        let _r = crate::layout::Rect { w: 1 };
        struct LocalStruct;
        impl LocalTrait for LocalStruct {
            fn hit(&self) -> i32 { 1 }
        }
        let ls = LocalStruct;
        f + inline_helper() + ls.hit() + crate::fs::fs_fn() + crate::macro_mod::mac_fn() + crate::imp::alt_fn()
    }
}
"#
            .as_slice(),
        ),
        (
            "app_crate/src/macro_mod.rs",
            b"pub fn mac_fn() -> i32 { 1 }\n".as_slice(),
        ),
        (
            "app_crate/src/fs.rs",
            b"pub fn fs_fn() -> i32 { 2 }\n".as_slice(),
        ),
        (
            "app_crate/src/alt_impl.rs",
            b"pub fn alt_fn() -> i32 { 3 }\n".as_slice(),
        ),
    ])
    .unwrap();

    let report = ws.check(CheckOptions::default());

    let unresolved: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::UnresolvedImport)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        unresolved.is_empty(),
        "expected 0 unresolved imports (inline_mod, macro mods, cfg_attr path), got {unresolved:?}"
    );

    let unused: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    for live in [
        "app_crate/src/lib.rs#f",
        "app_crate/src/lib.rs#PyFoo.py_method",
        "app_crate/src/fs.rs#fs_fn",
        "app_crate/src/macro_mod.rs#mac_fn",
        "app_crate/src/alt_impl.rs#alt_fn",
        "core_crate/src/layout.rs#Rect",
        "LocalStruct.hit",
    ] {
        assert!(
            !unused.iter().any(|u| u.contains(live)),
            "expected `{live}` to be live, got unused={unused:?}"
        );
    }
    // M1 Advisory #2: `publish = false` core_crate submodule exports must NOT be over-seeded as roots.
    assert!(
        unused
            .iter()
            .any(|u| u.contains("dead_in_unpublished_crate")),
        "expected dead_in_unpublished_crate in publish=false crate to remain unused, got {unused:?}"
    );
}

#[test]
fn m4_remediation_rust_ref_idx_inner_inline_mod_kotlin_ctor_and_kmp_gradle() {
    // 1. Rust: macro placeholders BEFORE chained calls + inner-block `use inline_mod::*;`
    let rust_ws = Kndo::from_memory([
        (
            "Cargo.toml",
            br#"[package]
name = "remed_rs"
version = "0.1.0"
edition = "2024"
"#
            .as_slice(),
        ),
        (
            "src/lib.rs",
            br#"
macro_rules! mac {
    ($x:ident) => {};
}

mod inline_mod {
    pub fn inline_fn() -> i32 { 42 }
}

pub struct Builder;
impl Builder {
    pub fn step(&self) -> Self { Builder }
    pub fn finish(&self) -> i32 { 1 }
}
pub fn make_builder() -> Builder { Builder }

pub struct Item;
impl Item {
    pub fn ping(&self) -> i32 { 2 }
}
pub fn make_items() -> Vec<Item> { Vec::new() }

pub fn entry() -> i32 {
    mac!(X);
    println!("trace {}", Y);
    use inline_mod::*;
    let b = make_builder();
    let total = b.step().finish() + inline_fn();
    for item in make_items() {
        let _ = item.ping();
    }
    total
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();
    let rust_rep = rust_ws.check(CheckOptions::default());
    let rs_unresolved: Vec<_> = rust_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::UnresolvedImport)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        rs_unresolved.is_empty(),
        "inner-fn `use inline_mod::*;` must resolve cleanly: {rs_unresolved:?}"
    );
    let rs_unused: Vec<_> = rust_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    for live in [
        "inline_fn",
        "Builder.step",
        "Builder.finish",
        "make_builder",
        "Item.ping",
        "make_items",
    ] {
        assert!(
            !rs_unused.iter().any(|u| u.contains(live)),
            "expected `{live}` to be live after RefIdx remapping, got unused={rs_unused:?}"
        );
    }

    // 2. Kotlin + KMP Gradle: primary-ctor `private val`, contracts builtins, and KMP configs
    let kt_ws = Kndo::from_memory([
        (
            "settings.gradle.kts",
            b"rootProject.name = \"kmp\"\n".as_slice(),
        ),
        (
            "build.gradle.kts",
            br#"kotlin {
  sourceSets {
    jvmTest {
      dependencies {
        implementation("org.junit.jupiter:junit-jupiter-api:5.10.0")
      }
    }
  }
}
dependencies {
  commonMainImplementation("io.kotest:kotest-runner-junit5:5.8.0")
}
"#
            .as_slice(),
        ),
        (
            "src/commonMain/kotlin/demo/KmpPub.kt",
            br#"package demo

import kotlin.contracts.ExperimentalContracts
import kotlin.contracts.InvocationKind
import kotlin.contracts.contract

private class SecretBox(val v: Int)

class PubClass(
    private val secret: SecretBox,
    internal val internalProp: Int,
    val pubProp: Int,
) {
    fun sum(): Int = secret.v + internalProp + pubProp
}

enum class Color(private val code: Int) {
    RED(1);
    fun codeVal(): Int = code
}

@OptIn(ExperimentalContracts::class)
inline fun runOnce(block: () -> Unit): PubClass {
    contract {
        callsInPlace(block, InvocationKind.EXACTLY_ONCE)
        returnsNotNull()
    }
    block()
    return PubClass(SecretBox(1), 2, 3)
}

fun main() {
    val p = runOnce {}
    println(p.sum() + Color.RED.codeVal())
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let kt_rep = kt_ws.check(CheckOptions::default());
    let leaks: Vec<_> = kt_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::PrivateTypeLeak)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        leaks.is_empty(),
        "primary-ctor `private val secret: SecretBox` must not trigger private-type-leak: {leaks:?}"
    );
    let kt_unresolved: Vec<_> = kt_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::UnresolvedImport)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        kt_unresolved.is_empty(),
        "kotlin.contracts imports must resolve as stdlib: {kt_unresolved:?}"
    );
    let kt_undeclared: Vec<_> = kt_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::UndeclaredDependency)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        kt_undeclared.is_empty(),
        "unexpected undeclared-dependency in Kotlin KMP test: {kt_undeclared:?}"
    );
}

#[test]
fn swift_unsafe_external_extensions_trailing_closures_and_builders() {
    let ws = Kndo::from_memory([
        (
            "Package.swift",
            br#"// swift-tools-version: 5.9
import PackageDescription
let package = Package(
    name: "Demo",
    dependencies: [
        .package(url: "https://github.com/vapor/vapor.git", from: "4.0.0"),
    ],
    targets: [
        .executableTarget(name: "App", dependencies: [.product(name: "Vapor", package: "vapor")]),
    ]
)
"#
            .as_slice(),
        ),
        (
            "Sources/App/Models.swift",
            br#"import Vapor

public struct Req {
    public func readHeader() -> String { "ok" }
}

public struct Router {
    public func get(_ path: String, use handler: (Req) -> String) {}
}

@resultBuilder
public struct HtmlBuilder {
    public static func buildBlock(_ parts: String...) -> String { parts.joined() }
}

@propertyWrapper
public struct Clamped {
    public var wrappedValue: Int
    public var projectedValue: Int { wrappedValue }
}

nonisolated(unsafe) var globalCached = 0

extension HTTPFields {
    struct Expires {
        static func parse(_ s: String) -> Int? { Int(s) }
    }

    func otherMethod() -> Int { 1 }

    func helper(items: [String]) -> [Int] {
        let _ = otherMethod()
        return items.compactMap(Expires.parse)
    }
}

public func configure(router: Router, ptr: UnsafePointer<Int>, fields: HTTPFields) -> Int {
    let _ = unsafe ptr.advanced(by: 1)
    router.get("/hello") { req in
        return req.readHeader()
    }
    let _ = HtmlBuilder.self
    let _ = Clamped(wrappedValue: 5)
    return globalCached + fields.helper(items: ["1"]).count
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();

    let models = ws
        .graph()
        .files
        .iter()
        .find(|f| f.path.as_str() == "Sources/App/Models.swift")
        .unwrap();
    assert!(
        models.ir.unread.is_empty(),
        "expected 0 unread spans with Swift 6.2 unsafe recovery, got {:?}",
        models.ir.unread
    );

    let report = ws.check(CheckOptions::default());
    let unused: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    for live in [
        "Req.readHeader",
        "HtmlBuilder.buildBlock",
        "Clamped.wrappedValue",
        "Clamped.projectedValue",
        "HTTPFields.otherMethod",
        "Expires.parse",
    ] {
        assert!(
            !unused.iter().any(|u| u.contains(live)),
            "expected `{live}` to be live, got unused={unused:?}"
        );
    }
}

#[test]
fn m6_go_local_type_elided_literal_rust_mod_owner_type_and_jvm_gradle_kotlin_precision() {
    // 1. Go: function-scoped local `type` + inline `[]struct { ... }{ { ... } }` elided literal
    //    keys + `type_identifier` receiver resolution.
    let go_ws = Kndo::from_memory([
        ("go.mod", b"module example.com/m6go\n\ngo 1.22\n".as_slice()),
        (
            "binder_test.go",
            br#"package m6go

import "testing"

func TestLocalType(t *testing.T) {
	type Opts struct {
		Flag bool
		dead int
	}
	o := Opts{Flag: true}
	_ = o.Flag
	cases := []struct {
		opts Opts
	}{
		{opts: Opts{Flag: true}},
	}
	_ = cases
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();
    let go_rep = go_ws.check(CheckOptions::default());
    let go_unused: Vec<_> = go_rep
        .findings
        .iter()
        .filter(|f| f.check == Check::Unused)
        .map(|f| f.subject.render())
        .collect();
    assert!(
        !go_unused.iter().any(|s| s.contains("Flag")),
        "local struct field `Flag` populated in Opts{{Flag: true}} must stay live: {go_unused:?}"
    );
    let flag_resolved = go_ws
        .graph()
        .files
        .iter()
        .flat_map(|f| f.ir.references.iter().zip(&f.ref_resolutions))
        .any(|(r, res)| {
            r.name == "Flag"
                && matches!(res, kndo::Resolution::Project(targets) if !targets.is_empty())
        });
    assert!(
        flag_resolved,
        "local function-scoped `type Opts struct` field `Flag` must resolve via Resolution::Project"
    );
    let amb_refs: Vec<_> = go_ws
        .graph()
        .files
        .iter()
        .flat_map(|f| f.ir.references.iter().zip(&f.ref_resolutions))
        .filter(|(_, res)| matches!(res, kndo::Resolution::Ambiguous { .. }))
        .map(|(r, _)| r.name.as_str())
        .collect();
    assert!(
        amb_refs.is_empty(),
        "inline []struct{{...}} must not emit ambiguous references: {amb_refs:?}"
    );

    // 2. Rust: `impl Owner { ... }` inside `mod inner { ... }` resolves `owner_type` ahead of
    //    enclosing `SymbolKind::Module`, and `macro_rules! crate_root!()` keeps macro alive.
    let rs_ws = Kndo::from_memory([
        (
            "Cargo.toml",
            b"[package]\nname = \"m6rs\"\nversion = \"0.1.0\"\nedition = \"2021\"\n".as_slice(),
        ),
        (
            "src/lib.rs",
            br#"macro_rules! crate_root {
    () => {
        pub use crate::inner::Owner;
    };
}

crate_root!();

pub mod inner {
    pub struct Owner {
        pub count: usize,
    }
    impl Owner {
        pub fn build() -> Self {
            Self { count: 1 }
        }
        pub fn read_count(&self) -> usize {
            self.helper()
        }
        fn helper(&self) -> usize {
            self.count
        }
    }
}

pub fn entry() -> usize {
    inner::Owner::build().read_count()
}
"#
            .as_slice(),
        ),
    ])
    .unwrap();
    let rs_rep = rs_ws.check(CheckOptions::default());
    assert!(
        !rs_rep
            .findings
            .iter()
            .any(|f| matches!(f.check, Check::Unused | Check::UnresolvedImport)),
        "Rust macro_rules crate_root and mod-enclosed impl methods must stay clean: {:?}",
        rs_rep.findings
    );

    // 3. JVM / Gradle / Kotlin precision:
    //    - `allprojects` deps propagate as Ambient/Dev, `runtimeOnly`/`ksp`/`kotlin-stdlib*` scoped
    //    - `samples/` -> Example (non-prod) while `detekt-sample-extensions` remains Production
    //    - package-vs-directory mismatch resolves across co-compiled unit files (`exceptions/Mismatch.kt`)
    //    - `io.rest-assured`, `org.jetbrains.kotlinx:kotlinx-coroutines-core`, `junit:junit` import names
    //    - `::class.java`, `Arb.Companion`, expression-body `= Builder(...)` return type inference
    let jvm_ws = Kndo::from_memory([
        (
            "settings.gradle.kts",
            br#"rootProject.name = "m6jvm"
include("core-lib", "detekt-sample-extensions", "samples", "docs")
"#
            .as_slice(),
        ),
        (
            "gradle/libs.versions.toml",
            br#"[libraries]
junit-jupiter = "org.junit.jupiter:junit-jupiter-api:5.10.0"
"#
            .as_slice(),
        ),
        (
            "build.gradle.kts",
            br#"plugins {
    kotlin("jvm") version "1.9.22"
}
allprojects {
    dependencies {
        implementation("org.jetbrains.kotlin:kotlin-stdlib-jdk8:1.9.22")
        runtimeOnly("ch.qos.logback:logback-classic:1.4.14")
    }
}
"#
            .as_slice(),
        ),
        (
            "core-lib/build.gradle.kts",
            br#"dependencies {
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-core:1.8.0")
    implementation("io.rest-assured:rest-assured:5.4.0")
    testImplementation("junit:junit:4.13.2")
    testImplementation(libs.junit.jupiter)
}
"#
            .as_slice(),
        ),
        (
            "core-lib/src/main/kotlin/org/acme/exceptions/Mismatch.kt",
            br#"package org.acme.core

class DomainError(msg: String) : RuntimeException(msg)
"#
            .as_slice(),
        ),
        (
            "core-lib/src/main/kotlin/org/acme/app/Service.kt",
            br#"package org.acme.app

import kotlinx.coroutines.runBlocking
import io.restassured.RestAssured
import org.acme.core.DomainError

class Box {
    fun ping(): Int = 42
}

fun makeBox() = Box()

class Runner {
    fun run(): Int {
        val cls = Runner::class.java
        val _c = cls.simpleName
        val _r = RestAssured::class.java
        if (false) {
            throw DomainError("boom")
        }
        return runBlocking { makeBox().ping() }
    }
}
"#
            .as_slice(),
        ),
        (
            "core-lib/src/test/kotlin/org/acme/app/ServiceTest.kt",
            br#"package org.acme.app

import org.junit.Assert
import org.junit.jupiter.api.Assertions

class ServiceTest {
    fun verify() {
        Assert.assertNotNull(Assertions.assertEquals(42, Runner().run()))
    }
}
"#
            .as_slice(),
        ),
        (
            "detekt-sample-extensions/build.gradle.kts",
            b"dependencies {}\n".as_slice(),
        ),
        (
            "detekt-sample-extensions/src/main/kotlin/Rule.kt",
            b"class SampleRule { fun check(): Int = 1 }\n".as_slice(),
        ),
        (
            "samples/build.gradle.kts",
            br#"dependencies {
    implementation("com.example:unused-sample-dep:1.0.0")
}
"#
            .as_slice(),
        ),
        (
            "samples/src/main/kotlin/Demo.kt",
            b"fun demo() {}\n".as_slice(),
        ),
        (
            "docs/index.html",
            b"<html><body>Docs</body></html>".as_slice(),
        ),
    ])
    .unwrap();

    let detekt_unit = jvm_ws
        .graph()
        .units
        .iter()
        .find(|u| u.name.as_str() == "detekt-sample-extensions")
        .expect("detekt-sample-extensions unit");
    assert_eq!(
        detekt_unit.kind,
        kndo::UnitKind::Library,
        "detekt-sample-extensions must not be misclassified as Example"
    );
    let samples_unit = jvm_ws
        .graph()
        .units
        .iter()
        .find(|u| u.name.as_str() == "samples")
        .expect("samples unit");
    assert_eq!(samples_unit.kind, kndo::UnitKind::Example);

    let jvm_rep = jvm_ws.check(CheckOptions::default());
    let jvm_noise: Vec<_> = jvm_rep
        .findings
        .iter()
        .filter(|f| matches!(f.check, Check::UnresolvedImport | Check::UnusedDependency))
        .collect();
    assert!(
        jvm_noise.is_empty(),
        "JVM/Kotlin M6 fixes must prevent package-vs-dir unresolved imports, hyphenated group noise, and runtimeOnly/sample unused-dep noise: {jvm_noise:?}"
    );
}
