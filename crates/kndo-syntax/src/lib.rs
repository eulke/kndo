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
    FileId, FileIR, Import, ImportResolution, ManifestData, PathAlias, ProjectPath, Rule, Span,
    TypeExpr, UnitSpec, Visibility,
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
    file_lookup: &'a (dyn Fn(&ProjectPath) -> Option<FileId> + Sync),
    file_exists_fn: &'a (dyn Fn(&ProjectPath) -> bool + Sync),
    dir_files: &'a (dyn Fn(&str) -> Vec<FileId> + Sync),
    tree_files: &'a (dyn Fn(&str) -> Vec<FileId> + Sync),
    dir_exists_fn: &'a (dyn Fn(&str) -> bool + Sync),
    pub units: &'a [UnitSpec],
    pub path_aliases: &'a [PathAlias],
}

impl<'a> ResolveContext<'a> {
    pub fn new(
        file_lookup: &'a (dyn Fn(&ProjectPath) -> Option<FileId> + Sync),
        file_exists_fn: &'a (dyn Fn(&ProjectPath) -> bool + Sync),
        dir_files: &'a (dyn Fn(&str) -> Vec<FileId> + Sync),
        tree_files: &'a (dyn Fn(&str) -> Vec<FileId> + Sync),
        dir_exists_fn: &'a (dyn Fn(&str) -> bool + Sync),
        units: &'a [UnitSpec],
        path_aliases: &'a [PathAlias],
    ) -> Self {
        Self {
            file_lookup,
            file_exists_fn,
            dir_files,
            tree_files,
            dir_exists_fn,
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

    /// All discovered source files located directly or recursively under `dir`.
    pub fn files_under_dir(&self, dir: &str) -> Vec<FileId> {
        (self.tree_files)(dir)
    }

    /// True if any discovered source file resides inside `dir` (recursively).
    pub fn dir_exists(&self, dir: &str) -> bool {
        (self.dir_exists_fn)(dir)
    }
}

/// Declarative grammar & syntax facts supplied by each language so `kndo-syntax`
/// never hardcodes any grammar node kind or keyword.
#[derive(Debug, Clone, Copy)]
pub struct SyntaxProfile {
    /// AST node kinds representing a single simple identifier leaf.
    pub ident_kinds: &'static [&'static str],
    /// Transparent wrapper expression kinds unwrapped when inspecting a receiver
    /// (e.g. parenthesized expressions or type casts).
    pub unwrap_expr_kinds: &'static [&'static str],
    /// AST node kinds that, when appearing as a member receiver, should be parsed
    /// via `Language::parse_type_expr` directly.
    pub type_receiver_kinds: &'static [&'static str],
    /// AST node kinds whose subtrees never contain value/type references.
    pub pruned_ref_kinds: &'static [&'static str],
    /// Keywords referring to the enclosing owner instance (e.g. `this`, `self`).
    pub self_keywords: &'static [&'static str],
    /// Keywords referring to the enclosing owner's supertype (e.g. `super`).
    pub super_keywords: &'static [&'static str],
    /// Blank / discard identifier names that never bind or reference a symbol.
    pub blank_idents: &'static [&'static str],
    /// `(parent_node_kind, field_name)` pairs whose child identifier is a syntactic label
    /// (e.g. named call argument key) rather than a symbol reference.
    pub non_ref_fields: &'static [(&'static str, &'static str)],
    /// AST node kinds that introduce a control-flow branch (for cyclomatic complexity).
    pub branch_kinds: &'static [&'static str],
    /// Leaf operator tokens that short-circuit control flow (e.g. `&&`, `||`, `??`, `and`, `or`).
    pub branch_operators: &'static [&'static str],
}

impl SyntaxProfile {
    /// Deterministic BLAKE3 digest of all profile tables for incremental cache keying.
    pub fn fingerprint(&self) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        for list in [
            self.ident_kinds,
            self.unwrap_expr_kinds,
            self.type_receiver_kinds,
            self.pruned_ref_kinds,
            self.self_keywords,
            self.super_keywords,
            self.blank_idents,
            self.branch_kinds,
            self.branch_operators,
        ] {
            h.update(&(list.len() as u64).to_le_bytes());
            for item in list {
                h.update(&(item.len() as u64).to_le_bytes());
                h.update(item.as_bytes());
            }
        }
        h.update(&(self.non_ref_fields.len() as u64).to_le_bytes());
        for &(p, f) in self.non_ref_fields {
            h.update(&(p.len() as u64).to_le_bytes());
            h.update(p.as_bytes());
            h.update(&(f.len() as u64).to_le_bytes());
            h.update(f.as_bytes());
        }
        *h.finalize().as_bytes()
    }
}

impl Default for SyntaxProfile {
    fn default() -> Self {
        Self {
            ident_kinds: &["identifier"],
            unwrap_expr_kinds: &[],
            type_receiver_kinds: &[],
            pruned_ref_kinds: &[],
            self_keywords: &[],
            super_keywords: &[],
            blank_idents: &["_"],
            non_ref_fields: &[],
            branch_kinds: &[],
            branch_operators: &[],
        }
    }
}

/// An unparsed code region inside a syntax tree (e.g. an opaque token tree or embedded
/// expression) that a language wants re-parsed with its own grammar inside the enclosing
/// file's symbol, import, and lexical scope context.
#[derive(Debug, Clone, Copy)]
pub struct EmbeddedFragment {
    /// Byte range inside the host file's source to re-parse verbatim.
    pub inner_span: Span,
    /// Synthetic wrapper prefix prepended before `source[inner_span]` so the grammar parses it
    /// as valid statements or expressions.
    pub prefix: &'static str,
    /// Synthetic wrapper suffix appended after `source[inner_span]`.
    pub suffix: &'static str,
}

/// Language definition: declarative `.scm` queries + minimal semantic hooks.
pub trait Language: Send + Sync {
    /// Stable lowercase identifier.
    fn id(&self) -> &'static str;

    /// File extensions claimed by this language (without leading dot).
    fn extensions(&self) -> &'static [&'static str];

    /// Tree-sitter grammar to parse `path` (not called if `extract_custom` returns `Some`).
    fn grammar_for(&self, _path: &ProjectPath) -> tree_sitter::Language {
        unimplemented!("Language::grammar_for must be implemented unless extract_custom is provided")
    }

    /// Compiled & grammar-validated `.scm` queries for `path` (not called if `extract_custom` returns `Some`).
    fn queries_for(&self, _path: &ProjectPath) -> &CompiledQueries {
        unimplemented!("Language::queries_for must be implemented unless extract_custom is provided")
    }

    /// Optional custom extractor for markup/non-Tree-sitter formats.
    /// Returning `Some(...)` bypasses the default Tree-sitter `.scm` pipeline.
    fn extract_custom(
        &self,
        _path: &ProjectPath,
        _source: &[u8],
    ) -> Option<Result<FileIR, SyntaxError>> {
        None
    }

    /// Declarative grammar node kinds and keywords for generic extraction.
    fn syntax_profile(&self) -> SyntaxProfile;

    /// Visibility steps expressible by this language, narrowest -> widest.
    fn visibility_ladder(&self) -> &'static [Visibility];

    /// Directory names belonging to this language's build/cache artifacts that
    /// discovery should skip by default.
    fn ignored_dirs(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether load-time imports between files can form runtime initialization cycles
    /// (e.g. ESM/CJS modules or Python imports). Compiled languages with unordered module
    /// trees or class-level imports return `false`.
    fn has_load_time_cycles(&self) -> bool {
        false
    }

    /// Whether files sharing the same `namespace` see each other without explicit imports.
    fn co_compiles_namespace(&self) -> bool {
        false
    }

    /// Whether interfaces are satisfied structurally by method-set superset rather than
    /// explicit inheritance clauses.
    fn structural_interfaces(&self) -> bool {
        false
    }

    /// Whether an external import can introduce a qualifier whose spelling differs from
    /// its import path (so an unbound qualifier in a file with external imports may be external).
    fn implicit_external_qualifiers(&self) -> bool {
        false
    }

    /// Whether dependencies declared in the enclosing unit's manifest can be referenced
    /// directly by qualifier name without an explicit import statement.
    fn implicit_dependency_roots(&self) -> bool {
        false
    }

    /// Member/method names that transparently return either their receiver type or its first
    /// generic element type (`args[0]`), e.g. wrapper unwrapping or iterator adapters.
    fn transparent_member_wrappers(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether a member/method name exists universally on every value/object in this language
    /// (e.g. root base-object methods like `toString`, `equals`, `hashCode`), resolving to
    /// external when a project type does not explicitly override it.
    fn is_universal_member(&self, _name: &str) -> bool {
        false
    }

    /// Optional syntax-level filter returning `true` when a captured identifier node is a
    /// syntactic keyword or intrinsic tag rather than a symbol reference.
    fn is_non_ref_node(&self, _node: Node<'_>, _source: &[u8]) -> bool {
        false
    }

    /// Return unparsed syntactic regions (such as opaque token trees) to re-parse with
    /// the language's own grammar and merge into the file's references.
    fn embedded_fragments(&self, _root: Node<'_>, _source: &[u8]) -> Vec<EmbeddedFragment> {
        Vec::new()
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

    /// Optional version bump when a language changes its imperative extraction hooks
    /// (`extract_imports`, `post_extract`, `parse_type_expr`, etc.) without changing `.scm` files.
    fn extractor_version(&self) -> u32 {
        0
    }

    /// Optional fast digest of the raw `.scm` sources so cache hits skip compiling Tree-sitter
    /// queries altogether. Defaults to `self.queries_for(path).source_hash`.
    fn query_source_hash(&self, path: &ProjectPath) -> [u8; 32] {
        self.queries_for(path).source_hash
    }

    /// Deterministic digest identifying this language's extraction behavior for `path`.
    /// Any edit to `.scm` queries, `SyntaxProfile`, or `extractor_version` automatically
    /// invalidates cached `FileIR` entries.
    fn extraction_fingerprint(&self, path: &ProjectPath) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        let id = self.id();
        h.update(&(id.len() as u64).to_le_bytes());
        h.update(id.as_bytes());
        h.update(&self.extractor_version().to_le_bytes());
        h.update(&self.query_source_hash(path));
        h.update(&self.syntax_profile().fingerprint());
        h.update(&[
            u8::from(self.co_compiles_namespace()),
            u8::from(self.structural_interfaces()),
            u8::from(self.implicit_external_qualifiers()),
            u8::from(self.is_test_file(path)),
        ]);
        *h.finalize().as_bytes()
    }
}

/// Ecosystem manifest reader, decoupled from `Language` because one ecosystem
/// can govern multiple languages.
pub trait ManifestReader: Send + Sync {
    /// Stable ecosystem identifier.
    fn ecosystem(&self) -> &'static str;

    /// Directory names belonging to this ecosystem's dependency/build outputs
    /// that discovery should skip by default.
    fn ignored_dirs(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether this reader claims the given project-relative path.
    fn claims(&self, path: &ProjectPath) -> bool;

    /// Parse a single manifest file into uniform `ManifestData`.
    fn parse(&self, path: &ProjectPath, content: &[u8]) -> ManifestData;
}
