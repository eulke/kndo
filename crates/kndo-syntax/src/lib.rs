//! Generic Tree-sitter extraction engine driven by `.scm` queries.
//!
//! Zero hardcoded language logic: languages supply compiled `.scm` queries plus
//! small semantic hooks (`Language`), and ecosystems supply `ManifestReader`s.

pub mod extract;
pub mod query;
pub mod unread;

pub use extract::extract_file;
pub use query::{CompiledQueries, QuerySetSource};

use kndo_model::{
    FileId, FileIR, Import, ImportResolution, ManifestData, PathAlias, ProjectPath, Rule, TypeExpr,
    UnitSpec, Visibility,
};
use smol_str::SmolStr;
use thiserror::Error;
use tree_sitter::Node;

#[derive(Debug, Error)]
pub enum SyntaxError {
    #[error("failed to set tree-sitter language: {0}")]
    Language(#[from] tree_sitter::LanguageError),
    #[error("invalid tree-sitter query in {file}: {source}")]
    Query {
        file: &'static str,
        #[source]
        source: tree_sitter::QueryError,
    },
    #[error("tree-sitter returned no syntax tree for {path}")]
    ParseFailed { path: ProjectPath },
}

/// Read-only view of discovered project files and manifest metadata passed to
/// `Language::resolve_import`.
pub struct ResolveContext<'a> {
    file_lookup: &'a dyn Fn(&ProjectPath) -> Option<FileId>,
    file_exists_fn: &'a dyn Fn(&ProjectPath) -> bool,
    dir_files: &'a dyn Fn(&str) -> Vec<FileId>,
    pub units: &'a [UnitSpec],
    pub path_aliases: &'a [PathAlias],
}

impl<'a> ResolveContext<'a> {
    pub fn new(
        file_lookup: &'a dyn Fn(&ProjectPath) -> Option<FileId>,
        file_exists_fn: &'a dyn Fn(&ProjectPath) -> bool,
        dir_files: &'a dyn Fn(&str) -> Vec<FileId>,
        units: &'a [UnitSpec],
        path_aliases: &'a [PathAlias],
    ) -> Self {
        Self {
            file_lookup,
            file_exists_fn,
            dir_files,
            units,
            path_aliases,
        }
    }

    pub fn file_id(&self, path: &ProjectPath) -> Option<FileId> {
        (self.file_lookup)(path)
    }

    /// True if `path` exists anywhere in the discovered project (including `.json`, `.css`, assets).
    pub fn file_exists(&self, path: &ProjectPath) -> bool {
        (self.file_exists_fn)(path)
    }

    pub fn files_in_dir(&self, dir: &str) -> Vec<FileId> {
        (self.dir_files)(dir)
    }
}

/// Language definition: declarative `.scm` queries + minimal semantic hooks.
pub trait Language: Send + Sync {
    /// Stable lowercase identifier (e.g. `"go"`, `"typescript"`).
    fn id(&self) -> &'static str;

    /// File extensions claimed by this language (without leading dot).
    fn extensions(&self) -> &'static [&'static str];

    /// Tree-sitter grammar to parse `path` (e.g. TSX vs TS).
    fn grammar_for(&self, path: &ProjectPath) -> tree_sitter::Language;

    /// Compiled & grammar-validated `.scm` queries for `path`.
    fn queries_for(&self, path: &ProjectPath) -> &CompiledQueries;

    /// Visibility steps expressible by this language, narrowest -> widest.
    fn visibility_ladder(&self) -> &'static [Visibility];

    /// Whether files sharing the same `namespace` see each other without explicit imports
    /// (true for Go packages; false for JS/TS/Rust/Python modules).
    fn co_compiles_namespace(&self) -> bool {
        false
    }

    /// Whether interfaces are satisfied structurally by method-set superset rather than
    /// explicit `implements` clauses (true for Go).
    fn structural_interfaces(&self) -> bool {
        false
    }

    /// AST node kinds whose subtrees never contain value/type references
    /// (e.g. Rust `attribute_item`, `inner_attribute_item`, `lifetime`).
    fn pruned_ref_kinds(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether a file path is a test file by language convention (e.g. `*_test.go`, `*.test.ts`).
    fn is_test_file(&self, path: &ProjectPath) -> bool;

    /// Whether a bare/type name is a language builtin / primitive (e.g. `string`, `int`, `Promise`).
    fn is_builtin_type(&self, name: &str) -> bool;

    /// Whether a bare value/function name is a language builtin / global (e.g. `len`, `console`, `Error`).
    fn is_builtin_value(&self, name: &str) -> bool;

    /// Whether an import specifier belongs to the language's standard library.
    fn is_stdlib(&self, specifier: &str) -> bool;

    /// Compute the file's namespace segments (e.g. Go package dir + clause; TS = file path).
    fn namespace_for(&self, path: &ProjectPath, source: &[u8], root: Node<'_>) -> Vec<SmolStr>;

    /// Determine visibility of a declaration node captured by `symbols.scm`.
    fn symbol_visibility(
        &self,
        path: &ProjectPath,
        decl_node: Node<'_>,
        name: &str,
        source: &[u8],
    ) -> Visibility;

    /// Parse a grammar-specific type AST node into a structured `TypeExpr`.
    fn parse_type_expr(&self, node: Node<'_>, source: &[u8]) -> Option<TypeExpr>;

    /// Infer an immediate syntactic type from an expression node when unambiguous
    /// (e.g. `new Foo()`, `&Foo{}`, string/number/array literals).
    fn expr_type_hint(&self, _node: Node<'_>, _source: &[u8]) -> Option<TypeExpr> {
        None
    }

    /// Extract imports from the syntax tree.
    fn extract_imports(&self, root: Node<'_>, source: &[u8]) -> Vec<Import>;

    /// Resolve an import specifier written in `from_file` against the project.
    fn resolve_import(
        &self,
        specifier: &str,
        from_file: &ProjectPath,
        ctx: &ResolveContext<'_>,
    ) -> ImportResolution;

    /// Built-in language rules (e.g. `main()`, `init()`, `Test*`).
    fn built_in_rules(&self) -> Vec<Rule> {
        Vec::new()
    }

    /// Optional post-extraction hook for language-specific metadata (e.g. `//go:build`,
    /// TS `export { a as b }` aliases, method receiver links).
    fn post_extract(&self, _path: &ProjectPath, _source: &[u8], _root: Node<'_>, _ir: &mut FileIR) {
    }
}

/// Ecosystem manifest reader (e.g. `go`, `npm`, `cargo`, `jvm`, `python`, `swift`).
///
/// Decoupled from `Language` because one ecosystem often governs multiple languages
/// (e.g. `jvm` governs Java + Kotlin; `npm` governs JS + TS + HTML + CSS).
pub trait ManifestReader: Send + Sync {
    /// Stable ecosystem identifier (e.g. `"go"`, `"npm"`, `"cargo"`, `"jvm"`).
    fn ecosystem(&self) -> &'static str;

    /// Whether this reader claims the given project-relative path.
    fn claims(&self, path: &ProjectPath) -> bool;

    /// Parse a single manifest file into uniform `ManifestData`.
    fn parse(&self, path: &ProjectPath, content: &[u8]) -> ManifestData;
}
