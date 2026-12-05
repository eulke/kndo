//! Generic Tree-sitter extraction engine driven by `.scm` queries.
//!
//! Zero hardcoded language logic: languages supply compiled `.scm` queries plus
//! small semantic hooks (`Language`), and ecosystems supply `ManifestReader`s.

pub mod extract;
pub mod query;
pub mod unread;

pub use extract::extract_file;
pub use query::{CompiledQueries, QuerySetSource};
pub use tree_sitter;

use kndo_model::{
    CallbackParamHint, FileIR, FileId, FileRole, Finding, Fix, Import, ImportResolution,
    LanguageSemantics, LivenessRule, ManifestData, PathAlias, ProjectPath, Span, Symbol, TextEdit,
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

type ExtTreeFilesFn<'a> = &'a (dyn Fn(&str, &str) -> Vec<FileId> + Sync);

/// Read-only view of discovered project files and manifest metadata passed to
/// `Language::resolve_import`.
pub struct ResolveContext<'a> {
    file_lookup: &'a (dyn Fn(&ProjectPath) -> Option<FileId> + Sync),
    file_exists_fn: &'a (dyn Fn(&ProjectPath) -> bool + Sync),
    dir_files: &'a (dyn Fn(&str) -> Vec<FileId> + Sync),
    tree_files: &'a (dyn Fn(&str) -> Vec<FileId> + Sync),
    ext_tree_files: Option<ExtTreeFilesFn<'a>>,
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
            ext_tree_files: None,
            dir_exists_fn,
            units,
            path_aliases,
        }
    }

    pub fn with_files_with_ext(mut self, ext_tree_files: ExtTreeFilesFn<'a>) -> Self {
        self.ext_tree_files = Some(ext_tree_files);
        self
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

    /// All discovered source files with extension `ext` located directly or recursively under `dir`.
    pub fn files_under_dir_with_ext(&self, dir: &str, ext: &str) -> Vec<FileId> {
        if let Some(f) = self.ext_tree_files {
            f(dir, ext)
        } else {
            Vec::new()
        }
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
    /// AST node kinds representing namespace/type path member accesses whose qualifier lives in
    /// the module/type namespace rather than the local-variable value namespace.
    pub path_member_kinds: &'static [&'static str],
    /// AST node kinds representing container-unwrapping postfix/prefix expressions
    /// (e.g. error/option propagation operators that unwrap a container type to its inner type).
    pub unwrap_container_expr_kinds: &'static [&'static str],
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
            self.path_member_kinds,
            self.unwrap_container_expr_kinds,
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
            path_member_kinds: &[],
            unwrap_container_expr_kinds: &[],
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

/// Context supplied to `Language::propose_symbol_fix` when planning a deterministic autofix
/// for a symbol-level finding (`unused`, `internal-only`, or `private-type-leak`).
pub struct SymbolFixRequest<'a> {
    pub finding: &'a Finding,
    pub path: &'a ProjectPath,
    pub source: &'a [u8],
    pub symbol: &'a Symbol,
    /// Target visibility when narrowing (`internal-only`) or promoting (`private-type-leak`).
    pub target_visibility: Option<Visibility>,
    /// All resolved reference spans targeting this symbol across the project.
    pub incoming_ref_spans: &'a [(ProjectPath, Span)],
    /// All symbol names declared in the same file (for collision-free renames).
    pub file_symbol_names: &'a [SmolStr],
}

/// Context supplied to `Language::propose_import_type_fix` when a load-time cycle edge
/// is used exclusively in type positions and can be rewritten as a type-only import.
pub struct ImportFixRequest<'a> {
    pub finding: &'a Finding,
    pub path: &'a ProjectPath,
    pub source: &'a [u8],
    pub import: &'a Import,
}

/// Summary of a local variable/parameter binding passed to `Language::collect_callback_hints`.
#[derive(Debug, Clone)]
pub struct LocalBindingSummary {
    pub local_id: u32,
    pub name: SmolStr,
    pub name_span: Span,
    pub has_declared_type: bool,
}

/// How a language writes a comment on a line of its own: `opens` before the
/// text, and `closes` after it where the comment needs closing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Comment {
    pub opens: &'static str,
    pub closes: Option<&'static str>,
}

/// Language definition: declarative `.scm` queries + minimal semantic hooks.
pub trait Language: Send + Sync {
    /// Stable lowercase identifier.
    fn id(&self) -> &'static str;

    /// The language's name as people write it, for a page to show.
    fn name(&self) -> &'static str;

    /// File extensions claimed by this language (without leading dot).
    fn extensions(&self) -> &'static [&'static str];

    /// How this language writes a comment on a line of its own, for an edit
    /// that adds one. `None` when kndo writes no comments in it.
    fn comment(&self) -> Option<Comment> {
        None
    }

    /// Tree-sitter grammar to parse `path` (not called if `extract_custom` returns `Some`).
    fn grammar_for(&self, _path: &ProjectPath) -> tree_sitter::Language {
        unimplemented!(
            "Language::grammar_for must be implemented unless extract_custom is provided"
        )
    }

    /// Compiled & grammar-validated `.scm` queries for `path` (not called if `extract_custom` returns `Some`).
    fn queries_for(&self, _path: &ProjectPath) -> &CompiledQueries {
        unimplemented!(
            "Language::queries_for must be implemented unless extract_custom is provided"
        )
    }

    /// Optional fallback Tree-sitter grammar when the primary grammar produced parse errors.
    fn fallback_grammar_for(
        &self,
        _path: &ProjectPath,
        _source: &[u8],
        _root: Node<'_>,
    ) -> Option<tree_sitter::Language> {
        None
    }

    /// Compiled & grammar-validated `.scm` queries matching the grammar returned by
    /// `grammar_for` or `fallback_grammar_for`.
    fn queries_for_grammar(
        &self,
        path: &ProjectPath,
        _grammar: &tree_sitter::Language,
    ) -> &CompiledQueries {
        self.queries_for(path)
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

    /// Declarative language semantic profile (ecosystem, visibility model, cycle/namespace/extension rules).
    fn semantics(&self) -> LanguageSemantics;

    /// Directory names belonging to this language's build/cache artifacts that
    /// discovery should skip by default.
    fn ignored_dirs(&self) -> &'static [&'static str] {
        &[]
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

    /// Optional syntax-level filter returning `true` when a captured declaration node is a
    /// syntactic sub-form (e.g. an anonymous inline object-type property) rather than a
    /// project-level symbol declaration.
    fn is_non_symbol_node(&self, _decl_node: Node<'_>, _source: &[u8]) -> bool {
        false
    }

    /// Normalize a raw identifier token (e.g. stripping language-specific keyword-escaping
    /// delimiters such as backticks) so declaration and reference names match uniformly.
    fn normalize_ident<'a>(&self, raw: &'a str) -> &'a str {
        raw
    }

    /// Return implicit lexical bindings introduced by a `@scope` node (e.g. positional closure
    /// shorthand parameters or implicit property-accessor variables), as `(name, span, type)`.
    fn implicit_scope_bindings(
        &self,
        _scope_node: Node<'_>,
        _source: &[u8],
    ) -> Vec<(SmolStr, Span, Option<TypeExpr>)> {
        Vec::new()
    }

    /// Whether a local binding can be captured from an inner scope inside its own
    /// initializer/RHS expression (true for JS/TS self-referencing object methods/closures;
    /// false for Rust `let f = if c { f(x) }` shadowing).
    fn allows_self_rhs_capture(&self) -> bool {
        true
    }

    /// Optional hook to emit contextual parameter type hints for untyped callback/closure
    /// parameters (e.g. annotated object literals or trailing/argument closures).
    fn collect_callback_hints(
        &self,
        _root: Node<'_>,
        _source: &[u8],
        _bindings: &[LocalBindingSummary],
    ) -> Vec<CallbackParamHint> {
        Vec::new()
    }

    /// Optional syntax-level unwrapping of wrapper expression nodes (e.g. unary `!expr` or
    /// postfix unwrap expressions) when extracting receiver chains.
    fn unwrap_expr<'t>(&self, _node: Node<'t>) -> Option<Node<'t>> {
        None
    }

    /// Return unparsed syntactic regions (such as opaque token trees) to re-parse with
    /// the language's own grammar and merge into the file's references.
    fn embedded_fragments(&self, _root: Node<'_>, _source: &[u8]) -> Vec<EmbeddedFragment> {
        Vec::new()
    }

    /// Semantic role of `path` (e.g. production, test, fixture, example, docs, tooling, bench, generated).
    fn file_role(&self, path: &ProjectPath, source: &[u8]) -> FileRole;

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

    /// Infer a syntactic type for a local binding node when no explicit type annotation is present
    /// (e.g. variadic/keyword-arg splats or test-framework injected fixtures).
    fn binding_type_hint(
        &self,
        _role: FileRole,
        _bind_node: Node<'_>,
        _name: &str,
        _source: &[u8],
    ) -> Option<TypeExpr> {
        None
    }

    /// Unwrap an indexing/subscript expression node to its underlying container target expression
    /// so member accesses on indexed elements (e.g. `map[k].append(...)`) unwrap the element type.
    fn index_target_expr<'a>(&self, _node: Node<'a>) -> Option<Node<'a>> {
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

    /// Built-in language liveness rules (e.g. `main()`, `init()`, `Test*`).
    fn built_in_rules(&self) -> Vec<LivenessRule> {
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

    /// Optional byte-preserving source normalization for newer syntax forms not yet supported
    /// by the bundled Tree-sitter grammar, invoked when initial parsing produced `ERROR` nodes
    /// (or when `needs_syntax_recovery` returns `true` for ASI-mis-parsed forms). Any returned
    /// buffer MUST have identical byte length to `source` so every extracted `Span` maps 1:1 to
    /// original source bytes.
    fn recover_parse_source(&self, _source: &[u8]) -> Option<Vec<u8>> {
        None
    }

    /// Optional fast pre-check allowing `recover_parse_source` to run even when the grammar
    /// parsed modern syntax via ASI without emitting `ERROR` nodes (e.g. `await using x = ...`).
    fn needs_syntax_recovery(&self, _source: &[u8]) -> bool {
        false
    }

    /// Optional fast digest of the raw `.scm` sources so cache hits skip compiling Tree-sitter
    /// queries altogether. Defaults to `self.queries_for(path).source_hash`.
    fn query_source_hash(&self, path: &ProjectPath) -> [u8; 32] {
        self.queries_for(path).source_hash
    }

    /// Optional deterministic autofix proposal for a symbol-level finding (`unused`,
    /// `internal-only`, or `private-type-leak`).
    fn propose_symbol_fix(&self, _req: &SymbolFixRequest<'_>) -> Option<Fix> {
        None
    }

    /// Optional deterministic autofix converting a load-time import on a cycle edge into
    /// a type-only import when every reference across that edge is in a type position.
    fn propose_import_type_fix(&self, _req: &ImportFixRequest<'_>) -> Option<Fix> {
        None
    }

    /// Whether the grammar reads the bytes in `span` of `source` as one
    /// comment: a node the grammar marks as extra, so the text sits outside
    /// any string or code. When the fallback grammar parses `source` with
    /// fewer errors, as `count_syntax_errors` prefers it, that grammar
    /// decides. `None` for custom non-Tree-sitter extractors.
    fn reads_comment(&self, path: &ProjectPath, source: &[u8], span: Span) -> Option<bool> {
        if self.extract_custom(path, b"").is_some() {
            return None;
        }
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&self.grammar_for(path)).ok()?;
        let tree = parser.parse(source, None)?;
        if tree.root_node().has_error()
            && let Some(fb_grammar) = self.fallback_grammar_for(path, source, tree.root_node())
        {
            let mut fb_parser = tree_sitter::Parser::new();
            if fb_parser.set_language(&fb_grammar).is_ok()
                && let Some(fb_tree) = fb_parser.parse(source, None)
                && count_tree_errors(fb_tree.root_node()) < count_tree_errors(tree.root_node())
            {
                return Some(is_comment(fb_tree.root_node(), span));
            }
        }
        Some(is_comment(tree.root_node(), span))
    }

    /// Count Tree-sitter parse errors (`ERROR` / missing nodes) in `source`, used as a
    /// post-edit syntax guard so autofixes never write syntactically broken files.
    /// Returns `None` for custom non-Tree-sitter extractors.
    fn count_syntax_errors(&self, path: &ProjectPath, source: &[u8]) -> Option<usize> {
        if self.extract_custom(path, b"").is_some() {
            return None;
        }
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&self.grammar_for(path)).ok()?;
        let tree = parser.parse(source, None)?;
        let mut errors = count_tree_errors(tree.root_node());
        if tree.root_node().has_error()
            && let Some(fb_grammar) = self.fallback_grammar_for(path, source, tree.root_node())
        {
            let mut fb_parser = tree_sitter::Parser::new();
            if fb_parser.set_language(&fb_grammar).is_ok()
                && let Some(fb_tree) = fb_parser.parse(source, None)
            {
                errors = errors.min(count_tree_errors(fb_tree.root_node()));
            }
        }
        Some(errors)
    }

    /// Deterministic digest identifying this language's extraction behavior for `path`.
    /// Any edit to `.scm` queries, `SyntaxProfile`, `LanguageSemantics`, or `extractor_version`
    /// automatically invalidates cached `FileIR` entries.
    fn extraction_fingerprint(&self, path: &ProjectPath) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        let id = self.id();
        h.update(&(id.len() as u64).to_le_bytes());
        h.update(id.as_bytes());
        h.update(&self.extractor_version().to_le_bytes());
        h.update(&self.query_source_hash(path));
        h.update(&self.syntax_profile().fingerprint());
        self.semantics().hash_into(&mut h);
        h.update(&[
            self.file_role(path, &[]).as_u8(),
            u8::from(self.allows_self_rhs_capture()),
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

    /// Exact manifest filenames claimed by this reader (used to discover manifests
    /// shielded by `.gitignore` rules outside build/dependency directories).
    fn manifest_filenames(&self) -> &'static [&'static str] {
        &[]
    }

    /// Whether this reader claims the given project-relative path.
    fn claims(&self, path: &ProjectPath) -> bool;

    /// Parse a single manifest file into uniform `ManifestData`.
    fn parse(&self, path: &ProjectPath, content: &[u8]) -> ManifestData;

    /// Parse all claimed (and optionally related) manifest files across the workspace.
    ///
    /// Defaults to calling `claims` + `parse` on each file in `all_paths` and merging
    /// the resulting `ManifestData`. Ecosystem readers can override this to perform
    /// cross-file correlation (e.g. version catalogs, parent POMs, workspace members).
    fn parse_workspace(
        &self,
        all_paths: &[ProjectPath],
        read_file: &dyn Fn(&ProjectPath) -> Option<Vec<u8>>,
    ) -> ManifestData {
        let mut merged = ManifestData::default();
        for path in all_paths {
            if self.claims(path)
                && let Some(bytes) = read_file(path)
            {
                let md = self.parse(path, &bytes);
                merged.units.extend(md.units);
                merged.path_aliases.extend(md.path_aliases);
                merged.launched_files.extend(md.launched_files);
                merged.tool_invocations.extend(md.tool_invocations);
                merged.workspace_members.extend(md.workspace_members);
                merged.incomplete.extend(md.incomplete);
            }
        }
        merged
    }

    /// Optional deterministic text edit removing `dep_name` from a claimed manifest file
    /// while preserving formatting and comments.
    fn propose_remove_dep(
        &self,
        _path: &ProjectPath,
        _content: &[u8],
        _dep_name: &str,
    ) -> Option<TextEdit> {
        None
    }

    /// Validate post-edit syntax of a claimed manifest file (for example JSON or TOML parsing).
    /// Returns `None` if no structural syntax check applies to `path`.
    fn validate_manifest(
        &self,
        _path: &ProjectPath,
        _content: &[u8],
    ) -> Option<Result<&'static str, String>> {
        None
    }
}

/// Whether the bytes in `span` sit in a node the grammar marks as extra and
/// parsed without error.
fn is_comment(root: Node<'_>, span: Span) -> bool {
    let mut node = root.descendant_for_byte_range(span.start as usize, span.end as usize);
    while let Some(n) = node {
        if n.is_extra() {
            return !n.has_error();
        }
        node = n.parent();
    }
    false
}

fn count_tree_errors(root: Node<'_>) -> usize {
    if !root.has_error() {
        return 0;
    }
    let mut count = 0;
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.is_error() || node.is_missing() {
            count += 1;
            continue;
        }
        if !node.has_error() {
            continue;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.has_error() || child.is_error() || child.is_missing() {
                stack.push(child);
            }
        }
    }
    count
}
