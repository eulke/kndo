//! Unified declarative catalog for language built-in types, built-in values,
//! standard library modules, and universal root-object members.
//!
//! Every language loads its catalog from `crates/kndo-languages/data/builtins/<lang>.toml`
//! (generated and kept up to date by `scripts/sync-builtins.py` and the monthly
//! `.github/workflows/sync-builtins.yml` workflow). Files are embedded at compile time via
//! `include_str!` and indexed into O(1) lookup sets on first use — zero runtime IO,
//! zero external toolchain calls during analysis, and 100% deterministic across machines.

use serde::Deserialize;
use std::collections::HashSet;
use std::sync::OnceLock;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCatalog {
    meta: CatalogMeta,
    #[serde(default)]
    stdlib_rules: RawStdlibRules,
    #[serde(default)]
    symbols: RawSymbols,
}

/// Provenance metadata recorded in each `data/builtins/<lang>.toml` catalog.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogMeta {
    pub language: String,
    pub source: String,
    pub toolchain_version: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStdlibRules {
    #[serde(default)]
    head_separator: String,
    #[serde(default)]
    no_dot_head: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSymbols {
    #[serde(default)]
    types: Vec<String>,
    #[serde(default)]
    values: Vec<String>,
    #[serde(default)]
    stdlib: Vec<String>,
    #[serde(default)]
    stdlib_prefixes: Vec<String>,
    #[serde(default)]
    universal_members: Vec<String>,
}

/// Immutable, O(1)-indexed built-in & stdlib catalog for one language.
pub struct BuiltinCatalog {
    meta: CatalogMeta,
    types: HashSet<String>,
    values: HashSet<String>,
    stdlib: HashSet<String>,
    stdlib_prefixes: Vec<String>,
    universal_members: HashSet<String>,
    head_separator: Option<String>,
    no_dot_head: bool,
}

impl BuiltinCatalog {
    /// Parse an embedded TOML catalog into O(1) lookup tables.
    pub fn from_toml(toml_src: &str) -> Self {
        let raw: RawCatalog = toml::from_str(toml_src)
            .expect("embedded crates/kndo-languages/data/builtins/*.toml must be valid TOML");
        Self {
            meta: raw.meta,
            types: raw.symbols.types.into_iter().collect(),
            values: raw.symbols.values.into_iter().collect(),
            stdlib: raw.symbols.stdlib.into_iter().collect(),
            stdlib_prefixes: raw.symbols.stdlib_prefixes,
            universal_members: raw.symbols.universal_members.into_iter().collect(),
            head_separator: (!raw.stdlib_rules.head_separator.is_empty())
                .then_some(raw.stdlib_rules.head_separator),
            no_dot_head: raw.stdlib_rules.no_dot_head,
        }
    }

    #[inline]
    pub fn meta(&self) -> &CatalogMeta {
        &self.meta
    }

    #[inline]
    pub fn has_type(&self, name: &str) -> bool {
        self.types.contains(name)
    }

    #[inline]
    pub fn has_value(&self, name: &str) -> bool {
        self.values.contains(name)
    }

    #[inline]
    pub fn has_universal_member(&self, name: &str) -> bool {
        self.universal_members.contains(name)
    }

    #[inline]
    pub fn has_stdlib(&self, specifier: &str) -> bool {
        if self
            .stdlib_prefixes
            .iter()
            .any(|p| specifier.starts_with(p.as_str()))
        {
            return true;
        }
        if self.stdlib.contains(specifier) {
            return true;
        }
        if let Some(ref sep) = self.head_separator {
            let head = specifier.split(sep.as_str()).next().unwrap_or("");
            if self.no_dot_head
                && !head.is_empty()
                && !head.contains('.')
                && !specifier.starts_with('.')
            {
                return true;
            }
            if !head.is_empty() && self.stdlib.contains(head) {
                return true;
            }
        }
        false
    }
}

/// Helper macro declaring a cached `OnceLock<BuiltinCatalog>` loader for one language.
macro_rules! define_catalog {
    ($fn_name:ident, $feature:literal, $path:literal) => {
        #[cfg(feature = $feature)]
        pub fn $fn_name() -> &'static BuiltinCatalog {
            static CAT: OnceLock<BuiltinCatalog> = OnceLock::new();
            CAT.get_or_init(|| BuiltinCatalog::from_toml(include_str!($path)))
        }
    };
}

define_catalog!(css, "lang-css", "../data/builtins/css.toml");
define_catalog!(go, "lang-go", "../data/builtins/go.toml");
define_catalog!(html, "lang-html", "../data/builtins/html.toml");
define_catalog!(java, "lang-java", "../data/builtins/java.toml");
define_catalog!(kotlin, "lang-kotlin", "../data/builtins/kotlin.toml");
define_catalog!(python, "lang-python", "../data/builtins/python.toml");
define_catalog!(rust, "lang-rust", "../data/builtins/rust.toml");
define_catalog!(swift, "lang-swift", "../data/builtins/swift.toml");
define_catalog!(ts, "lang-ts", "../data/builtins/ts.toml");
