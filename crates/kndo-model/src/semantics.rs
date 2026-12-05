use crate::ir::Visibility;
use serde::{Deserialize, Serialize};

/// How declarations inside a file become visible outside that file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum VisibilityModel {
    /// Declarations require an explicit export/public modifier to leave their file/unit.
    #[default]
    ExplicitExport,
    /// Top-level declarations are public by convention unless marked private (e.g. `_name`).
    ConventionOnly,
    /// Flat global namespace where exports have no file-local narrowing.
    FlatGlobal,
}

impl VisibilityModel {
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::ExplicitExport => 0,
            Self::ConventionOnly => 1,
            Self::FlatGlobal => 2,
        }
    }
}

/// Declarative per-language semantic profile consumed by `kndo-syntax`, `kndo-graph`,
/// and `kndo-analyze` with zero hardcoded language names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LanguageSemantics {
    /// Packaging ecosystem family governing units for this language
    /// (`"js"`, `"python"`, `"jvm"`, `"rust"`, `"go"`, `"swift"`, or `None` for ecosystem-agnostic formats).
    pub ecosystem: Option<&'static str>,
    /// How declarations become visible outside their defining file.
    pub visibility_model: VisibilityModel,
    /// Visibility steps expressible by this language, narrowest -> widest.
    pub visibility_ladder: &'static [Visibility],
    /// Whether load-time imports between files can form runtime initialization cycles.
    pub has_load_time_cycles: bool,
    /// Whether files sharing the same `namespace` see each other without explicit imports.
    pub co_compiles_namespace: bool,
    /// Whether interfaces are satisfied structurally by method-set superset rather than
    /// explicit inheritance clauses.
    pub structural_interfaces: bool,
    /// Whether an external import can introduce a qualifier whose spelling differs from
    /// its import path.
    pub implicit_external_qualifiers: bool,
    /// Whether dependencies declared in the enclosing unit's manifest can be referenced
    /// directly by qualifier name without an explicit import statement.
    pub implicit_dependency_roots: bool,
    /// Whether exported contract type (`interface` / `type` alias) members reachable from
    /// published APIs form part of the published surface.
    pub contract_type_members_are_surface: bool,
    /// Whether a namespace/module import can also be referenced as a bare value or type qualifier.
    pub namespace_is_value: bool,
    /// Whether out-of-body `owner_type` extensions can attach across imports and onto
    /// external/builtin types.
    pub cross_import_extensions: bool,
    /// Directory initializer filenames (e.g. package marker files) that are implicitly
    /// executed whenever a file in that directory (or a nested package) is reached.
    pub package_init_files: &'static [&'static str],
    /// Whether exported callables require nominal parameter/return types to also
    /// be exported (enforced by static signature-visibility checks; false for
    /// opaque-return or dynamically/structurally typed languages).
    pub strict_signature_visibility: bool,
}

impl Default for LanguageSemantics {
    fn default() -> Self {
        Self {
            ecosystem: None,
            visibility_model: VisibilityModel::ExplicitExport,
            visibility_ladder: &[Visibility::Exported],
            has_load_time_cycles: false,
            co_compiles_namespace: false,
            structural_interfaces: false,
            implicit_external_qualifiers: false,
            implicit_dependency_roots: false,
            contract_type_members_are_surface: false,
            namespace_is_value: false,
            cross_import_extensions: false,
            package_init_files: &[],
            strict_signature_visibility: false,
        }
    }
}

impl LanguageSemantics {
    /// Feed every semantic field deterministically into a BLAKE3 hasher for cache keying.
    pub fn hash_into(&self, h: &mut blake3::Hasher) {
        match self.ecosystem {
            Some(eco) => {
                h.update(&[1]);
                h.update(&(eco.len() as u64).to_le_bytes());
                h.update(eco.as_bytes());
            }
            None => {
                h.update(&[0]);
            }
        }
        h.update(&[self.visibility_model.as_u8()]);
        h.update(&(self.visibility_ladder.len() as u64).to_le_bytes());
        for vis in self.visibility_ladder {
            let s = vis.as_str();
            h.update(&(s.len() as u64).to_le_bytes());
            h.update(s.as_bytes());
        }
        h.update(&[
            u8::from(self.has_load_time_cycles),
            u8::from(self.co_compiles_namespace),
            u8::from(self.structural_interfaces),
            u8::from(self.implicit_external_qualifiers),
            u8::from(self.implicit_dependency_roots),
            u8::from(self.contract_type_members_are_surface),
            u8::from(self.namespace_is_value),
            u8::from(self.cross_import_extensions),
            u8::from(self.strict_signature_visibility),
        ]);
        h.update(&(self.package_init_files.len() as u64).to_le_bytes());
        for init_file in self.package_init_files {
            h.update(&(init_file.len() as u64).to_le_bytes());
            h.update(init_file.as_bytes());
        }
    }
}
