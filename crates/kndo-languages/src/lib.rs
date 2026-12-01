//! Built-in language definitions (`.scm` queries + semantic hooks) and ecosystem
//! manifest readers, gated by Cargo features (`lang-go`, `lang-ts`, ...).

pub mod builtins;
pub mod fix_helpers;
pub mod manifests;
pub mod rule_packs;

#[cfg(feature = "lang-css")]
pub mod css;
#[cfg(feature = "lang-go")]
pub mod go;
#[cfg(feature = "lang-html")]
pub mod html;
#[cfg(feature = "lang-java")]
pub mod java;
#[cfg(feature = "lang-kotlin")]
pub mod kotlin;
#[cfg(feature = "lang-python")]
pub mod python;
#[cfg(feature = "lang-rust")]
pub mod rust;
#[cfg(feature = "lang-swift")]
pub mod swift;
#[cfg(feature = "lang-ts")]
pub mod ts;

use kndo_syntax::{Language, ManifestReader};

/// All enabled built-in languages in deterministic order.
#[allow(clippy::vec_init_then_push)]
pub fn default_languages() -> Vec<Box<dyn Language>> {
    let mut langs: Vec<Box<dyn Language>> = Vec::new();
    #[cfg(feature = "lang-css")]
    langs.push(Box::new(css::CssLanguage::new()));
    #[cfg(feature = "lang-go")]
    langs.push(Box::new(go::GoLanguage::new()));
    #[cfg(feature = "lang-html")]
    langs.push(Box::new(html::HtmlLanguage::new()));
    #[cfg(feature = "lang-java")]
    langs.push(Box::new(java::JavaLanguage::new()));
    #[cfg(feature = "lang-kotlin")]
    langs.push(Box::new(kotlin::KotlinLanguage::new()));
    #[cfg(feature = "lang-python")]
    langs.push(Box::new(python::PythonLanguage::new()));
    #[cfg(feature = "lang-rust")]
    langs.push(Box::new(rust::RustLanguage::new()));
    #[cfg(feature = "lang-swift")]
    langs.push(Box::new(swift::SwiftLanguage::new()));
    #[cfg(feature = "lang-ts")]
    langs.push(Box::new(ts::TypeScriptLanguage::new()));
    langs
}

/// All enabled built-in ecosystem manifest readers in deterministic order.
#[allow(clippy::vec_init_then_push, unused_mut)]
pub fn default_manifest_readers() -> Vec<Box<dyn ManifestReader>> {
    let mut readers: Vec<Box<dyn ManifestReader>> = Vec::new();
    #[cfg(feature = "lang-go")]
    readers.push(Box::new(manifests::go::GoManifestReader));
    #[cfg(feature = "ecosystem-jvm")]
    readers.push(Box::new(manifests::jvm::JvmManifestReader));
    #[cfg(feature = "lang-rust")]
    readers.push(Box::new(manifests::cargo::CargoManifestReader));
    #[cfg(feature = "lang-ts")]
    readers.push(Box::new(manifests::npm::NpmManifestReader));
    #[cfg(feature = "lang-python")]
    readers.push(Box::new(manifests::python::PythonManifestReader));
    #[cfg(feature = "lang-swift")]
    readers.push(Box::new(manifests::swift::SwiftManifestReader));
    readers
}
