use kndo_model::{
    DeclIdx, FileIR, Import, ImportBinding, ImportIdx, ImportResolution, ImportShape, ImportTiming,
    Marker, ProjectPath, Receiver, RefKind, Reference, Relation, RelationKind, Rule, RuleEffect,
    RuleTrigger, Span, SymbolKind, TypeExpr, TypeExprKind, Visibility,
};
use kndo_syntax::extract::{node_span, node_text};
use kndo_syntax::{
    CompiledQueries, EmbeddedFragment, Language, QuerySetSource, ResolveContext, SyntaxProfile,
};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use tree_sitter::Node;

const RUST_QUERIES: QuerySetSource = QuerySetSource {
    scopes: include_str!("scopes.scm"),
    symbols: include_str!("symbols.scm"),
    refs: include_str!("refs.scm"),
};

pub struct RustLanguage {
    queries: OnceLock<CompiledQueries>,
}

impl RustLanguage {
    pub fn new() -> Self {
        Self {
            queries: OnceLock::new(),
        }
    }
}

impl Default for RustLanguage {
    fn default() -> Self {
        Self::new()
    }
}

impl Language for RustLanguage {
    fn id(&self) -> &'static str {
        "rust"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["rs"]
    }

    fn grammar_for(&self, _path: &ProjectPath) -> tree_sitter::Language {
        tree_sitter_rust::LANGUAGE.into()
    }

    fn queries_for(&self, path: &ProjectPath) -> &CompiledQueries {
        self.queries.get_or_init(|| {
            CompiledQueries::compile(&self.grammar_for(path), RUST_QUERIES)
                .expect("built-in Rust .scm queries must match tree-sitter-rust grammar")
        })
    }

    fn query_source_hash(&self, _path: &ProjectPath) -> [u8; 32] {
        RUST_QUERIES.source_hash()
    }

    fn visibility_ladder(&self) -> &'static [Visibility] {
        &[Visibility::File, Visibility::Unit, Visibility::Exported]
    }

    fn syntax_profile(&self) -> SyntaxProfile {
        SyntaxProfile {
            ident_kinds: &["identifier", "type_identifier", "field_identifier"],
            unwrap_expr_kinds: &[
                "parenthesized_expression",
                "reference_expression",
                "try_expression",
                "await_expression",
            ],
            type_receiver_kinds: &["scoped_type_identifier", "generic_type"],
            pruned_ref_kinds: &[
                "attribute_item",
                "inner_attribute_item",
                "lifetime",
                "token_tree",
                "macro_rule",
            ],
            self_keywords: &["self", "Self"],
            super_keywords: &[],
            blank_idents: &["_"],
            non_ref_fields: &[],
            branch_kinds: &[
                "if_expression",
                "for_expression",
                "while_expression",
                "loop_expression",
                "match_arm",
            ],
            branch_operators: &["&&", "||"],
        }
    }

    fn is_test_file(&self, path: &ProjectPath) -> bool {
        let s = path.as_str();
        s.starts_with("tests/")
            || s.contains("/tests/")
            || s == "tests.rs"
            || s.ends_with("/tests.rs")
            || s.ends_with("_test.rs")
            || s.ends_with("_tests.rs")
            || s.starts_with("benches/")
            || s.contains("/benches/")
    }

    fn path_member_kinds(&self) -> &'static [&'static str] {
        &[
            "scoped_identifier",
            "scoped_type_identifier",
            "struct_expression",
            "struct_pattern",
        ]
    }

    fn unwrap_container_expr_kinds(&self) -> &'static [&'static str] {
        &["try_expression"]
    }

    fn implicit_dependency_roots(&self) -> bool {
        true
    }

    fn extractor_version(&self) -> u32 {
        8
    }

    fn propose_symbol_fix(
        &self,
        req: &kndo_syntax::SymbolFixRequest<'_>,
    ) -> Option<kndo_model::Fix> {
        use crate::fix_helpers::*;
        match req.finding.check {
            kndo_model::Check::Unused => propose_delete_symbol(
                req,
                DeleteStyle {
                    attached_line_prefixes: &["///", "//", "#["],
                    block_comments: true,
                    leading_wrapper_keywords: &[],
                },
            ),
            kndo_model::Check::InternalOnly => {
                let (repl, desc) = match req.target_visibility {
                    Some(Visibility::File) => ("", "private"),
                    _ => ("pub(crate)", "`pub(crate)`"),
                };
                propose_replace_header_keyword(
                    req,
                    &["pub(crate)", "pub(super)", "pub"],
                    repl,
                    format!("narrow visibility of `{}` to {desc}", req.symbol.name),
                    kndo_model::FixSafety::Safe,
                )
            }
            kndo_model::Check::PrivateTypeLeak => {
                propose_promote_visibility(req, &["pub(crate)", "pub(super)"], "pub ")
            }
            _ => None,
        }
    }

    fn embedded_fragments(&self, root: Node<'_>, source: &[u8]) -> Vec<EmbeddedFragment> {
        let mut out = Vec::new();
        collect_macro_fragments(root, source, &mut out);
        out
    }

    fn transparent_member_wrappers(&self) -> &'static [&'static str] {
        &[
            "unwrap",
            "expect",
            "unwrap_or",
            "unwrap_or_else",
            "unwrap_or_default",
            "clone",
            "as_ref",
            "as_deref",
            "as_mut",
            "borrow",
            "borrow_mut",
            "lock",
            "try_lock",
            "get_mut",
            "into_inner",
            "deref",
            "deref_mut",
            "iter",
            "into_iter",
            "iter_mut",
            "ok",
            "copied",
            "cloned",
            "first",
            "last",
            "next",
        ]
    }

    fn is_builtin_type(&self, name: &str) -> bool {
        crate::builtins::rust().has_type(name)
    }

    fn is_builtin_value(&self, name: &str) -> bool {
        crate::builtins::rust().has_value(name)
    }

    fn is_stdlib(&self, specifier: &str) -> bool {
        crate::builtins::rust().has_stdlib(specifier)
    }

    fn namespace_for(&self, path: &ProjectPath, _source: &[u8], _root: Node<'_>) -> Vec<SmolStr> {
        vec![SmolStr::new(path.as_str())]
    }

    fn symbol_visibility(
        &self,
        _path: &ProjectPath,
        decl_node: Node<'_>,
        _name: &str,
        source: &[u8],
    ) -> Visibility {
        // Trait methods, associated types, and enum variants inherit their parent's reach.
        if matches!(
            decl_node.kind(),
            "enum_variant" | "function_signature_item" | "associated_type"
        ) {
            return Visibility::Exported;
        }
        // Declarative macros (`macro_rules!`) are visible across their crate via `#[macro_use]`
        // or `pub(crate) use`, even without a `pub` keyword (`#[macro_export]` upgrades to Exported).
        if decl_node.kind() == "macro_definition" {
            return Visibility::Unit;
        }
        // Check `visibility_modifier` child (`pub`, `pub(crate)`, `pub(super)`, `pub(in ...)`).
        let mut cursor = decl_node.walk();
        for child in decl_node.children(&mut cursor) {
            if child.kind() == "visibility_modifier" {
                let txt = node_text(child, source).trim();
                return if txt == "pub" {
                    Visibility::Exported
                } else if txt.contains("crate") {
                    Visibility::Unit
                } else {
                    Visibility::Namespace
                };
            }
        }
        // Methods inside a trait definition (default methods) or trait impl (`impl Trait for Type`)
        // have no `pub` keyword in Rust — they inherit the trait's visibility.
        if let Some(parent) = decl_node.parent()
            && parent.kind() == "declaration_list"
            && let Some(gp) = parent.parent()
            && (gp.kind() == "trait_item"
                || (gp.kind() == "impl_item" && gp.child_by_field_name("trait").is_some()))
        {
            return Visibility::Exported;
        }
        Visibility::File
    }

    fn parse_type_expr(&self, node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
        parse_rust_type(node, source)
    }

    fn expr_type_hint(&self, node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
        match node.kind() {
            "struct_expression" => node
                .child_by_field_name("name")
                .and_then(|n| parse_rust_type(n, source)),
            "string_literal" | "raw_string_literal" => Some(TypeExpr::named("str")),
            "integer_literal" => Some(TypeExpr::named("i32")),
            "float_literal" => Some(TypeExpr::named("f64")),
            "boolean_literal" => Some(TypeExpr::named("bool")),
            "array_expression" => Some(TypeExpr {
                name: SmolStr::new_static("Vec"),
                qualifier: None,
                args: Vec::new(),
                kind: TypeExprKind::Array,
            }),
            "reference_expression" => node
                .child_by_field_name("value")
                .and_then(|v| self.expr_type_hint(v, source)),
            _ => None,
        }
    }

    fn extract_imports(&self, root: Node<'_>, source: &[u8]) -> Vec<Import> {
        let mut out = Vec::new();
        collect_rust_imports(root, source, &mut out);
        out
    }

    fn resolve_import(
        &self,
        specifier: &str,
        from_file: &ProjectPath,
        ctx: &ResolveContext<'_>,
    ) -> ImportResolution {
        // 0a. Embedded asset include: `include_str!("copy.js")` / `include_bytes!(...)`
        if let Some(rel) = specifier.strip_prefix("include:") {
            let cand = normalize_join(&ProjectPath::new(from_file.dir()), rel);
            if let Some(fid) = ctx.file_id(&cand) {
                let mut v = SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
            if ctx.file_exists(&cand) {
                return ImportResolution::Asset;
            }
            return ImportResolution::Stdlib;
        }

        // 0b. Explicit `#[path = "..."] mod foo;` mount (optionally followed by `::sub::item` from `use foo::item;`)
        if let Some(raw_rel) = specifier.strip_prefix("modpath:") {
            let rel = raw_rel.split("::").next().unwrap_or(raw_rel);
            let base = current_mod_dir_with_ctx(from_file, ctx);
            let cand = normalize_join(&base, rel);
            if let Some(fid) = ctx.file_id(&cand) {
                let mut v = SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
            // Fallback relative to file's physical directory (common for `#[path = "..."]` in sibling files).
            let alt = normalize_join(&ProjectPath::new(from_file.dir()), rel);
            if let Some(fid) = ctx.file_id(&alt) {
                let mut v = SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
            return ImportResolution::Unresolved;
        }

        // 0c. Same-file `use super::...` from an inline `mod` block.
        if let Some(rest) = specifier.strip_prefix("self_file:") {
            let rest_segs: Vec<&str> = rest.split("::").filter(|s| !s.is_empty()).collect();
            if !rest_segs.is_empty() {
                let cur_dir = current_mod_dir_with_ctx(from_file, ctx);
                if let Some(fid) = resolve_mod_path(&cur_dir, &rest_segs, ctx) {
                    let mut v = SmallVec::new();
                    v.push(fid);
                    return ImportResolution::Files(v);
                }
            }
            if let Some(fid) = ctx.file_id(from_file) {
                let mut v = SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
            return ImportResolution::Unresolved;
        }

        // 1. External module mount: `mod foo;` -> specifier `"mod:foo"` (or `"mod:tests/foo"` inside inline `mod tests`)
        if let Some(mod_rel) = specifier.strip_prefix("mod:") {
            let candidates = mod_mount_candidates(from_file, mod_rel, ctx);
            for cand in candidates {
                if let Some(fid) = ctx.file_id(&cand) {
                    let mut v = SmallVec::new();
                    v.push(fid);
                    return ImportResolution::Files(v);
                }
            }
            return ImportResolution::Unresolved;
        }

        let segments: Vec<&str> = specifier.split("::").filter(|s| !s.is_empty()).collect();
        let Some(&head) = segments.first() else {
            return ImportResolution::Unresolved;
        };

        // 2. Stdlib crates
        if matches!(head, "std" | "core" | "alloc" | "proc_macro" | "test") {
            return ImportResolution::Stdlib;
        }

        // 3. `crate::...` -> resolve inside enclosing Cargo target's source root
        if head == "crate" {
            let src_root = find_crate_src_root(from_file, ctx);
            // Implicit `#[macro_use] mod macros;` crate-wide macro visibility
            if segments.get(1) == Some(&"__macro_use__") {
                for cand in ["macros.rs", "macros/mod.rs"] {
                    if let Some(fid) = ctx.file_id(&src_root.join(cand)) {
                        let mut v = SmallVec::new();
                        v.push(fid);
                        return ImportResolution::Files(v);
                    }
                }
                return ImportResolution::Unresolved;
            }
            if let Some(fid) = resolve_mod_path(&src_root, &segments[1..], ctx) {
                let mut v = SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
            // Fall back to crate root (`lib.rs`, `main.rs`, `tests.rs`, `mod.rs`) for root re-exports!
            for root_file in ["lib.rs", "main.rs", "tests.rs", "mod.rs"] {
                if let Some(fid) = ctx.file_id(&src_root.join(root_file)) {
                    let mut v = SmallVec::new();
                    v.push(fid);
                    return ImportResolution::Files(v);
                }
            }
            return ImportResolution::Unresolved;
        }

        // 4. `self::...` / `super::...` -> relative to current file's module dir
        if head == "self" || head == "super" {
            let mut dir = current_mod_dir_with_ctx(from_file, ctx);
            let mut idx = 0;
            while idx < segments.len() {
                match segments[idx] {
                    "self" => idx += 1,
                    "super" => {
                        dir = ProjectPath::new(dir.dir());
                        idx += 1;
                    }
                    _ => break,
                }
            }
            if let Some(fid) = resolve_mod_path(&dir, &segments[idx..], ctx) {
                let mut v = SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
            // Could be a sibling symbol in parent `mod.rs` / `lib.rs` / `main.rs`!
            for root_file in ["mod.rs", "lib.rs", "main.rs"] {
                if let Some(fid) = ctx.file_id(&dir.join(root_file)) {
                    let mut v = SmallVec::new();
                    v.push(fid);
                    return ImportResolution::Files(v);
                }
            }
            if !dir.as_str().is_empty()
                && let Some(fid) = ctx.file_id(&ProjectPath::new(format!("{}.rs", dir.as_str())))
            {
                let mut v = SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
            // Fallback for files mounted via `#[path = "sub/file.rs"]` from a sibling file in `dir.dir()`
            // (e.g. `tests/pack_scope_cmd.rs` mounting `tests/pack_scope/outside.rs` which does `use super::*;`).
            if !dir.as_str().is_empty() {
                let dir_stem = dir.file_name();
                let parent_dir = dir.dir();
                let mut parent_hits: SmallVec<[kndo_model::FileId; 1]> = SmallVec::new();
                for fid in ctx.files_in_dir(parent_dir) {
                    parent_hits.push(fid);
                }
                if !dir_stem.is_empty() && !parent_hits.is_empty() {
                    return ImportResolution::Files(parent_hits);
                }
            }
            return ImportResolution::Unresolved;
        }

        // 4b. Local sibling submodule in current module dir (e.g. `pub use finding::*;` in `lib.rs`!)
        let cur_dir = current_mod_dir_with_ctx(from_file, ctx);
        if let Some(fid) = resolve_mod_path(&cur_dir, &segments, ctx) {
            let mut v = SmallVec::new();
            v.push(fid);
            return ImportResolution::Files(v);
        }

        // 5. Workspace Cargo crate (e.g. `kndo_model::ir` or renamed `[lib] name = "surco"`)
        for unit in ctx.units {
            if unit.ecosystem != "cargo" {
                continue;
            }
            let crate_ident = unit.module_path.as_deref().unwrap_or(unit.name.as_str());
            let pkg_ident = unit.name.replace('-', "_");
            if head == crate_ident || head == unit.name.as_str() || head == pkg_ident {
                for src_root in &unit.source_roots {
                    if let Some(fid) = resolve_mod_path(src_root, &segments[1..], ctx) {
                        let mut v = SmallVec::new();
                        v.push(fid);
                        return ImportResolution::Files(v);
                    }
                }
                let src_root = unit.root_dir.join("src");
                if let Some(fid) = resolve_mod_path(&src_root, &segments[1..], ctx) {
                    let mut v = SmallVec::new();
                    v.push(fid);
                    return ImportResolution::Files(v);
                }
                for entry in &unit.entries {
                    if let Some(fid) = ctx.file_id(entry) {
                        let mut v = SmallVec::new();
                        v.push(fid);
                        return ImportResolution::Files(v);
                    }
                }
            }
        }

        // 5b. PascalCase `use EnumType::{A, B};` is NEVER a Cargo crate name (crate names are
        //     lowercase/snake_case). Resolve against the current file so same-file enum variants link.
        if head.bytes().next().is_some_and(|b| b.is_ascii_uppercase()) {
            if let Some(fid) = ctx.file_id(from_file) {
                let mut v = SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
            return ImportResolution::Stdlib;
        }

        // 6. External crate from crates.io
        ImportResolution::ExternalPackage(SmolStr::new(head))
    }

    fn built_in_rules(&self) -> Vec<Rule> {
        vec![
            Rule {
                id: SmolStr::new_static("rust:main"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("rust:main")),
                effect: RuleEffect::ProductionRoot,
            },
            Rule {
                id: SmolStr::new_static("rust:test-attr"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("*test*")),
                effect: RuleEffect::TestRoot,
            },
            Rule {
                id: SmolStr::new_static("rust:bench-attr"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("*bench*")),
                effect: RuleEffect::TestRoot,
            },
            Rule {
                id: SmolStr::new_static("rust:allow-dead-code"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("allow(dead_code)")),
                effect: RuleEffect::Exempt,
            },
            Rule {
                id: SmolStr::new_static("rust:serde-callback"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("rust:serde-callback")),
                effect: RuleEffect::Exempt,
            },
            Rule {
                id: SmolStr::new_static("rust:example-main"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("rust:example-main")),
                effect: RuleEffect::ToolingRoot,
            },
            Rule {
                id: SmolStr::new_static("rust:global-allocator"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("global_allocator")),
                effect: RuleEffect::ProductionRoot,
            },
        ]
    }

    fn post_extract(&self, path: &ProjectPath, source: &[u8], root: Node<'_>, ir: &mut FileIR) {
        // 1. Attach preceding `#[...]` attribute_item markers to symbols (e.g. `#[test]`,
        //    `#[allow(dead_code)]`, `#[cfg(test)]`).
        let mut attrs_by_item_start: HashMap<u32, Vec<Marker>> = HashMap::new();
        collect_preceding_attributes(root, source, &mut attrs_by_item_start);

        let mut test_mod_spans = Vec::new();
        let is_example =
            path.as_str().starts_with("examples/") || path.as_str().contains("/examples/");
        for sym in &mut ir.symbols {
            if let Some(mks) = attrs_by_item_start.remove(&sym.span.start) {
                let is_cfg_test = mks.iter().any(|m| m.name.contains("cfg(test)"));
                if is_cfg_test && sym.kind == SymbolKind::Module {
                    test_mod_spans.push(sym.span);
                }
                if mks.iter().any(|m| m.name == "macro_export") {
                    sym.visibility = Visibility::Exported;
                }
                sym.markers.extend(mks);
            }
            // Mark `fn main()` inside `main.rs`, `build.rs`, `src/bin/*.rs`, or `examples/*.rs`.
            if sym.name == "main" && sym.kind == SymbolKind::Function && sym.owner.is_none() {
                if is_example {
                    sym.markers.push(Marker {
                        name: SmolStr::new_static("rust:example-main"),
                        args: None,
                        span: sym.name_span,
                    });
                } else if path.file_name() == "main.rs"
                    || path.file_name() == "build.rs"
                    || path.as_str().contains("/bin/")
                {
                    sym.markers.push(Marker {
                        name: SmolStr::new_static("rust:main"),
                        args: None,
                        span: sym.name_span,
                    });
                }
            }
        }
        // Any symbol inside `#[cfg(test)] mod tests { ... }` gets test marker.
        if !test_mod_spans.is_empty() {
            for sym in &mut ir.symbols {
                if test_mod_spans
                    .iter()
                    .any(|sp| sp.encloses(sym.span) && *sp != sym.span)
                {
                    sym.markers.push(Marker {
                        name: SmolStr::new_static("cfg(test)"),
                        args: None,
                        span: sym.name_span,
                    });
                }
            }
        }

        // Mark functions/modules referenced by string name in `#[serde(... = "fn_name")]`
        // and emit cross-file references for qualified paths like `super::is_false`.
        let serde_callbacks = collect_serde_callback_paths(source);
        if !serde_callbacks.is_empty() {
            let mut imp_bindings: HashMap<SmolStr, ImportIdx> = HashMap::new();
            for (i, imp) in ir.imports.iter().enumerate() {
                if let ImportShape::Bindings(bs) = &imp.shape {
                    for b in bs {
                        imp_bindings
                            .entry(b.local.clone())
                            .or_insert(ImportIdx(i as u32));
                    }
                }
            }
            let mut serde_ns_imports: HashMap<String, ImportIdx> = HashMap::new();
            for cb_path in &serde_callbacks {
                let leaf = cb_path.rsplit("::").next().unwrap_or(cb_path.as_str());
                let mut matched_local = false;
                for sym in &mut ir.symbols {
                    if sym.name.as_str() == leaf {
                        sym.markers.push(Marker {
                            name: SmolStr::new_static("rust:serde-callback"),
                            args: None,
                            span: sym.name_span,
                        });
                        matched_local = true;
                    }
                }
                if matched_local {
                    continue;
                }
                if let Some((mod_part, fn_name)) = cb_path.rsplit_once("::") {
                    let imp_idx =
                        *serde_ns_imports
                            .entry(mod_part.to_string())
                            .or_insert_with(|| {
                                let idx = ImportIdx(ir.imports.len() as u32);
                                ir.imports.push(Import {
                                    specifier: SmolStr::new(mod_part),
                                    shape: ImportShape::Namespace {
                                        local: SmolStr::new(format!("__serde:{mod_part}")),
                                    },
                                    timing: ImportTiming::Lazy,
                                    span: Span::new(0, 0),
                                });
                                idx
                            });
                    ir.references.push(Reference {
                        name: SmolStr::new(fn_name),
                        kind: RefKind::Member,
                        enclosing: None,
                        receiver: Receiver::Namespace(imp_idx),
                        arity: None,
                        local_target: None,
                        via_import: None,
                        span: Span::new(0, 0),
                    });
                } else if let Some(&imp_idx) = imp_bindings.get(leaf) {
                    ir.references.push(Reference {
                        name: SmolStr::new(leaf),
                        kind: RefKind::Bare,
                        enclosing: None,
                        receiver: Receiver::None,
                        arity: None,
                        local_target: None,
                        via_import: Some(imp_idx),
                        span: Span::new(0, 0),
                    });
                }
            }
        }

        // In Rust, private items in a module that mounts child submodules (`mod foo;`) are
        // visible to all descendant submodules via `use super::*` or `use crate::...`.
        let mounts_children = ir
            .imports
            .iter()
            .any(|imp| matches!(imp.shape, ImportShape::Mount | ImportShape::TestMount));
        if mounts_children {
            for sym in &mut ir.symbols {
                if sym.visibility == Visibility::File {
                    sym.visibility = Visibility::Namespace;
                }
            }
        }

        // 2. Wire `impl Trait for Type` relations to same-file `Type` declarations so trait
        //    methods are recognized as witnesses automatically, and cap trait / trait-impl method
        //    visibility by enclosing trait visibility, owner type visibility, and any private
        //    type arguments in the impl header (e.g. `impl From<PrivateWire> for PublicType`).
        let mut type_by_name: HashMap<SmolStr, DeclIdx> = HashMap::new();
        let mut type_vis: HashMap<SmolStr, Visibility> = HashMap::new();
        for (i, sym) in ir.symbols.iter().enumerate() {
            if sym.kind.is_type_like() {
                type_by_name
                    .entry(sym.name.clone())
                    .or_insert(DeclIdx(i as u32));
                type_vis.entry(sym.name.clone()).or_insert(sym.visibility);
            }
        }
        let owner_vis_snapshot: Vec<Visibility> = ir.symbols.iter().map(|s| s.visibility).collect();
        for sym in &mut ir.symbols {
            if sym.kind == SymbolKind::Method && sym.visibility == Visibility::Exported {
                if let Some(owner_decl) = sym.owner {
                    let ov = owner_vis_snapshot[owner_decl.index()];
                    if ov < Visibility::Exported {
                        sym.visibility = ov;
                    }
                }
                if let Some(ot) = &sym.owner_type
                    && let Some(&ov) = type_vis.get(ot.name.as_str())
                    && ov < sym.visibility
                {
                    sym.visibility = ov;
                }
            }
        }
        cap_trait_impl_header_visibility(root, source, &type_vis, ir);
        collect_trait_impl_relations(root, source, &type_by_name, &mut ir.relations);

        // 3. Rewrite multi-segment module-qualified paths (`crate::code::compared`,
        //    `other_crate::mod::item`, `use crate::action; action::of_command`) to synthetic
        //    `Receiver::Namespace` imports so cross-module calls resolve without a `use`.
        rewrite_qualified_module_paths(root, source, ir);

        // 4. Extract inline format captures (`format!("{CONST_NAME}")`) and `$crate::...`
        //    paths inside `macro_rules!` templates as real references.
        collect_format_string_captures(root, source, ir);
        collect_macro_dollar_crate_refs(root, source, ir);
    }
}

fn parse_rust_type(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    match node.kind() {
        "primitive_type" => Some(TypeExpr::builtin(node_text(node, source))),
        "type_identifier" | "identifier" => {
            let txt = node_text(node, source);
            if txt == "Self" {
                Some(TypeExpr::self_type())
            } else {
                Some(TypeExpr::named(txt))
            }
        }
        "scoped_type_identifier" | "scoped_identifier" => {
            let name = node.child_by_field_name("name")?;
            let path = node.child_by_field_name("path")?;
            Some(TypeExpr::qualified(
                node_text(path, source),
                node_text(name, source),
            ))
        }
        "generic_type" => {
            let mut base = node
                .child_by_field_name("type")
                .and_then(|t| parse_rust_type(t, source))?;
            if let Some(args) = node.child_by_field_name("type_arguments") {
                let mut c = args.walk();
                for arg in args.named_children(&mut c) {
                    if let Some(t) = parse_rust_type(arg, source) {
                        base.args.push(t);
                    }
                }
            }
            // Smart pointers & interior-mutability wrappers transparently unwrap to `T`;
            // keep `Result`/`Option`/`Vec` intact so `.unwrap()`, `.iter()`, `.map()` resolve to External!
            if matches!(
                base.name.as_str(),
                "Box"
                    | "Arc"
                    | "Rc"
                    | "Cow"
                    | "Mutex"
                    | "RwLock"
                    | "RefCell"
                    | "Cell"
                    | "OnceLock"
                    | "OnceCell"
                    | "LazyLock"
                    | "Pin"
            ) && let Some(inner) = base.args.first().cloned()
            {
                return Some(inner);
            }
            Some(base)
        }
        "reference_type" | "pointer_type" => {
            let mut inner = node
                .child_by_field_name("type")
                .and_then(|t| parse_rust_type(t, source))?;
            if inner.kind != TypeExprKind::Array {
                inner.kind = TypeExprKind::Pointer;
            }
            Some(inner)
        }
        "array_type" => {
            let mut inner = node
                .child_by_field_name("element")
                .and_then(|t| parse_rust_type(t, source))?;
            inner.kind = TypeExprKind::Array;
            Some(inner)
        }
        "tuple_type" => {
            let mut c = node.walk();
            for ch in node.named_children(&mut c) {
                if let Some(t) = parse_rust_type(ch, source) {
                    return Some(t);
                }
            }
            None
        }
        "function_type" => Some(TypeExpr {
            name: SmolStr::new_static("Fn"),
            qualifier: None,
            args: Vec::new(),
            kind: TypeExprKind::Function,
        }),
        "trait_bounds" => {
            let mut c = node.walk();
            for ch in node.named_children(&mut c) {
                if ch.kind() == "lifetime" {
                    continue;
                }
                if let Some(t) = parse_rust_type(ch, source) {
                    return Some(t);
                }
            }
            None
        }
        "higher_ranked_trait_bound" => node
            .child_by_field_name("type")
            .and_then(|t| parse_rust_type(t, source)),
        "dynamic_type" | "abstract_type" => node
            .child_by_field_name("trait")
            .or_else(|| node.named_child(0))
            .and_then(|t| parse_rust_type(t, source)),
        _ => None,
    }
}

fn collect_rust_imports(root: Node<'_>, source: &[u8], out: &mut Vec<Import>) {
    let mut inline_mods: Vec<String> = Vec::new();
    let mut imported_paths: HashMap<String, String> = HashMap::new();
    let mut has_macro_call = false;
    collect_rust_imports_in_node(
        root,
        source,
        &mut inline_mods,
        false,
        &mut imported_paths,
        &mut has_macro_call,
        out,
    );
    if has_macro_call {
        out.push(Import {
            specifier: SmolStr::new_static("crate::__macro_use__"),
            shape: ImportShape::Glob,
            timing: ImportTiming::Load,
            span: Span::new(0, 0),
        });
    }
}

fn collect_rust_imports_in_node(
    container: Node<'_>,
    source: &[u8],
    inline_mods: &mut Vec<String>,
    in_cfg_test: bool,
    imported_paths: &mut HashMap<String, String>,
    has_macro_call: &mut bool,
    out: &mut Vec<Import>,
) {
    let mut c = container.walk();
    let children: Vec<Node<'_>> = container.named_children(&mut c).collect();

    // Pre-scan sibling `mod` and `macro_rules!` declarations in this scope so:
    // - `use sibling::item;` inside `mod tests { mod sibling; ... }` resolves locally;
    // - `pub(crate) use my_macro;` resolves to the same-file macro rather than an external crate.
    let mut sibling_mods: HashSet<String> = HashSet::new();
    let mut local_macros: HashSet<String> = HashSet::new();
    for ch in &children {
        if ch.kind() == "mod_item"
            && let Some(name) = ch.child_by_field_name("name")
        {
            sibling_mods.insert(node_text(name, source).to_string());
        } else if ch.kind() == "macro_definition"
            && let Some(name) = ch.child_by_field_name("name")
        {
            local_macros.insert(node_text(name, source).to_string());
        }
    }

    let mut pending_cfg_test = false;
    let mut pending_path_attr: Option<String> = None;

    for ch in children {
        match ch.kind() {
            "attribute_item" => {
                let raw = node_text(ch, source);
                if raw.contains("cfg(test)") {
                    pending_cfg_test = true;
                }
                if let Some(p) = extract_path_attr(raw) {
                    pending_path_attr = Some(p);
                }
                continue;
            }
            "line_comment" | "block_comment" => continue,
            _ => {}
        }

        let item_cfg_test = in_cfg_test || pending_cfg_test;
        let item_path_attr = pending_path_attr.take();
        pending_cfg_test = false;

        match ch.kind() {
            "macro_definition" => continue,
            "macro_invocation" => {
                *has_macro_call = true;
                if let Some(inc) = extract_include_macro(ch, source) {
                    out.push(inc);
                }
                continue;
            }
            "mod_item" => {
                let Some(name_node) = ch.child_by_field_name("name") else {
                    continue;
                };
                let mod_name = node_text(name_node, source);
                if let Some(body) = ch.child_by_field_name("body") {
                    // Inline `mod foo { ... }`: push onto inline module stack and recurse.
                    inline_mods.push(mod_name.to_string());
                    let mut nested_imports = imported_paths.clone();
                    collect_rust_imports_in_node(
                        body,
                        source,
                        inline_mods,
                        item_cfg_test,
                        &mut nested_imports,
                        has_macro_call,
                        out,
                    );
                    inline_mods.pop();
                } else {
                    // External module file mount: `mod foo;` (optionally with `#[path = "..."]`).
                    let spec = if let Some(path_rel) = item_path_attr {
                        let rel = if inline_mods.is_empty() {
                            path_rel
                        } else {
                            format!("{}/{path_rel}", inline_mods.join("/"))
                        };
                        let modpath_spec = format!("modpath:{rel}");
                        imported_paths.insert(mod_name.to_string(), modpath_spec.clone());
                        SmolStr::new(modpath_spec)
                    } else {
                        let rel = if inline_mods.is_empty() {
                            mod_name.to_string()
                        } else {
                            format!("{}/{mod_name}", inline_mods.join("/"))
                        };
                        SmolStr::new(format!("mod:{rel}"))
                    };
                    let span = node_span(ch);
                    out.push(Import {
                        specifier: spec.clone(),
                        shape: if item_cfg_test {
                            ImportShape::TestMount
                        } else {
                            ImportShape::Mount
                        },
                        timing: ImportTiming::Load,
                        span,
                    });
                    out.push(Import {
                        specifier: spec,
                        shape: ImportShape::Namespace {
                            local: SmolStr::new(mod_name),
                        },
                        timing: ImportTiming::Load,
                        span,
                    });
                }
            }
            "use_declaration" => {
                let is_pub = {
                    let mut wc = ch.walk();
                    ch.children(&mut wc)
                        .any(|k| k.kind() == "visibility_modifier")
                };
                if let Some(arg) = ch.child_by_field_name("argument") {
                    let mut expanded: Vec<(String, Option<String>, bool, bool, kndo_model::Span)> =
                        Vec::new();
                    expand_use_tree(arg, source, "", &mut expanded);

                    let decl_span = node_span(ch);
                    // Group bindings by module path prefix so `use crate::foo::{A, B}` creates
                    // one clean `Import` with `Bindings([A, B])`!
                    let mut grouped: Vec<(String, Vec<ImportBinding>, bool)> = Vec::new();
                    for (raw_full_path, alias, is_glob, is_self_mod, sp) in expanded {
                        let full_path = rewrite_use_path_for_context(
                            &raw_full_path,
                            inline_mods,
                            &sibling_mods,
                            &local_macros,
                            imported_paths,
                        );
                        if is_self_mod {
                            let last = full_path
                                .rsplit("::")
                                .next()
                                .unwrap_or(full_path.as_str())
                                .to_string();
                            let local = alias.unwrap_or(last);
                            imported_paths.insert(local.clone(), full_path.clone());
                            out.push(Import {
                                specifier: SmolStr::new(full_path),
                                shape: ImportShape::Namespace {
                                    local: SmolStr::new(local),
                                },
                                timing: ImportTiming::Load,
                                span: decl_span,
                            });
                            continue;
                        }
                        if is_glob {
                            grouped.push((full_path, Vec::new(), true));
                            continue;
                        }
                        let (mod_path, item) = match full_path.rsplit_once("::") {
                            Some((m, it)) => (m.to_string(), it.to_string()),
                            None => (full_path.clone(), full_path.clone()),
                        };
                        let local = alias.unwrap_or_else(|| item.clone());
                        if !full_path.starts_with("self_file:") {
                            imported_paths.insert(local.clone(), full_path);
                        }
                        if let Some(entry) =
                            grouped.iter_mut().find(|(m, _, g)| !*g && *m == mod_path)
                        {
                            entry.1.push(ImportBinding {
                                imported: SmolStr::new(item),
                                local: SmolStr::new(local),
                                span: sp,
                            });
                        } else {
                            grouped.push((
                                mod_path,
                                vec![ImportBinding {
                                    imported: SmolStr::new(item),
                                    local: SmolStr::new(local),
                                    span: sp,
                                }],
                                false,
                            ));
                        }
                    }

                    for (spec, bindings, is_glob) in grouped {
                        let shape = if is_glob {
                            if is_pub {
                                ImportShape::ReexportAll
                            } else {
                                ImportShape::Glob
                            }
                        } else if is_pub {
                            ImportShape::Reexport(bindings)
                        } else {
                            ImportShape::Bindings(bindings)
                        };
                        out.push(Import {
                            specifier: SmolStr::new(spec),
                            shape,
                            timing: ImportTiming::Load,
                            span: decl_span,
                        });
                    }
                }
            }
            _ => {
                // Recurse into functions, blocks, impls, etc. for local `use` statements and
                // `include_str!` / `include_bytes!` macro invocations.
                collect_rust_imports_in_node(
                    ch,
                    source,
                    inline_mods,
                    item_cfg_test,
                    imported_paths,
                    has_macro_call,
                    out,
                );
            }
        }
    }
}

fn rewrite_use_path_for_context(
    raw: &str,
    inline_mods: &[String],
    sibling_mods: &HashSet<String>,
    local_macros: &HashSet<String>,
    imported_paths: &HashMap<String, String>,
) -> String {
    let segs: Vec<&str> = raw.split("::").filter(|s| !s.is_empty()).collect();
    let Some(&head) = segs.first() else {
        return raw.to_string();
    };

    // 0. Same-file `macro_rules!` re-export (`pub(crate) use string_id;`).
    if segs.len() == 1 && local_macros.contains(head) {
        return format!("self_file:{head}");
    }

    // 1. Adjust `super::...` against enclosing inline `mod ... { ... }` depth.
    if head == "super" && !inline_mods.is_empty() {
        let sup_cnt = segs.iter().take_while(|&&s| s == "super").count();
        let rest = &segs[sup_cnt..];
        if sup_cnt <= inline_mods.len() {
            let prefix_len = inline_mods.len() - sup_cnt;
            let mut combined: Vec<&str> = inline_mods[..prefix_len]
                .iter()
                .map(String::as_str)
                .collect();
            combined.extend_from_slice(rest);
            if combined.is_empty() {
                return "self_file:".to_string();
            }
            return format!("self_file:{}", combined.join("::"));
        }
        let remaining_supers = sup_cnt - inline_mods.len();
        let mut out = vec!["super"; remaining_supers];
        out.extend_from_slice(rest);
        return out.join("::");
    }

    // 2. Re-use of an already-imported type/enum/module or `#[path = "..."] mod name;`
    //    (e.g. `#[path = "forge_github/stub.rs"] mod stub; use stub::*;` or `use crate::foo::Mark; use Mark::{A, B};`).
    if !matches!(head, "crate" | "self" | "super" | "std" | "core" | "alloc")
        && let Some(expanded_head) = imported_paths.get(head)
    {
        if segs.len() == 1 {
            return expanded_head.clone();
        }
        return format!("{expanded_head}::{}", segs[1..].join("::"));
    }

    // 3. Sibling submodule declared inside an inline `mod` (e.g. `mod tests { mod findings; use findings::X; }`).
    if !inline_mods.is_empty() && sibling_mods.contains(head) {
        return format!("self::{}::{}", inline_mods.join("::"), segs.join("::"));
    }

    raw.to_string()
}

fn extract_path_attr(raw_attr: &str) -> Option<String> {
    let inner = raw_attr
        .trim()
        .trim_start_matches("#[")
        .trim_end_matches(']')
        .trim();
    let rest = inner.strip_prefix("path")?.trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    let val = rest[..end].trim();
    (!val.is_empty()).then(|| val.to_string())
}

fn extract_include_macro(node: Node<'_>, source: &[u8]) -> Option<Import> {
    let mac = node.child_by_field_name("macro")?;
    let mac_name = node_text(mac, source).trim();
    let base = mac_name.rsplit("::").next().unwrap_or(mac_name);
    if !matches!(base, "include_str" | "include_bytes") {
        return None;
    }
    let mut c = node.walk();
    let tt = node
        .named_children(&mut c)
        .find(|ch| ch.kind() == "token_tree")?;
    let mut tc = tt.walk();
    let str_node = tt
        .named_children(&mut tc)
        .find(|ch| matches!(ch.kind(), "string_literal" | "raw_string_literal"))?;
    let raw = node_text(str_node, source);
    let inner = strip_rust_string_delims(raw)?;
    if inner.is_empty() {
        return None;
    }
    Some(Import {
        specifier: SmolStr::new(format!("include:{inner}")),
        shape: ImportShape::Include,
        timing: ImportTiming::Load,
        span: node_span(node),
    })
}

fn strip_rust_string_delims(raw: &str) -> Option<&str> {
    if let Some(s) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return Some(s);
    }
    if let Some(rest) = raw.strip_prefix('r') {
        let hashes = rest.bytes().take_while(|&b| b == b'#').count();
        let after = &rest[hashes..];
        let body = after.strip_prefix('"')?;
        let suffix_len = 1 + hashes;
        if body.len() >= suffix_len && body.as_bytes()[body.len() - suffix_len] == b'"' {
            return Some(&body[..body.len() - suffix_len]);
        }
    }
    None
}

fn expand_use_tree(
    node: Node<'_>,
    source: &[u8],
    prefix: &str,
    out: &mut Vec<(String, Option<String>, bool, bool, kndo_model::Span)>,
) {
    match node.kind() {
        "scoped_identifier" | "identifier" | "self" | "super" | "crate" => {
            let txt = node_text(node, source);
            let full = join_path(prefix, txt);
            if txt == "self" {
                // `use foo::bar::{self, Baz}` binds `bar` as a module namespace!
                if !prefix.is_empty() {
                    out.push((prefix.to_string(), None, false, true, node_span(node)));
                }
            } else {
                out.push((full, None, false, false, node_span(node)));
            }
        }
        "use_as_clause" => {
            let Some(path) = node.child_by_field_name("path") else {
                return;
            };
            let alias = node
                .child_by_field_name("alias")
                .map(|a| node_text(a, source).to_string());
            let txt = node_text(path, source);
            if txt == "self" {
                if !prefix.is_empty() {
                    out.push((prefix.to_string(), alias, false, true, node_span(node)));
                }
            } else {
                let full = join_path(prefix, txt);
                out.push((full, alias, false, false, node_span(node)));
            }
        }
        "use_wildcard" => {
            let base = node
                .named_child(0)
                .map(|p| join_path(prefix, node_text(p, source)))
                .unwrap_or_else(|| prefix.to_string());
            out.push((base, None, true, false, node_span(node)));
        }
        "scoped_use_list" => {
            let new_prefix = node
                .child_by_field_name("path")
                .map(|p| join_path(prefix, node_text(p, source)))
                .unwrap_or_else(|| prefix.to_string());
            if let Some(list) = node.child_by_field_name("list") {
                expand_use_tree(list, source, &new_prefix, out);
            }
        }
        "use_list" => {
            let mut c = node.walk();
            for ch in node.named_children(&mut c) {
                expand_use_tree(ch, source, prefix, out);
            }
        }
        _ => {}
    }
}

fn join_path(prefix: &str, seg: &str) -> String {
    if prefix.is_empty() {
        seg.to_string()
    } else if seg.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}::{seg}")
    }
}

fn is_crate_root_file(from_file: &ProjectPath, ctx: &ResolveContext<'_>) -> bool {
    let fname = from_file.file_name();
    if matches!(fname, "lib.rs" | "main.rs" | "mod.rs") {
        return true;
    }
    let dir = from_file.dir();
    for u in ctx.units {
        if u.ecosystem != "cargo" {
            continue;
        }
        if u.entries.iter().any(|e| e == from_file) {
            return true;
        }
        for target_dir in ["tests", "benches", "examples", "src/bin"] {
            if u.root_dir.join(target_dir).as_str() == dir {
                return true;
            }
        }
    }
    // Fallback when no Cargo.toml unit was parsed (e.g. standalone test snippets).
    matches!(dir, "tests" | "benches" | "examples" | "src/bin")
}

fn current_mod_dir_with_ctx(from_file: &ProjectPath, ctx: &ResolveContext<'_>) -> ProjectPath {
    if is_crate_root_file(from_file, ctx) {
        ProjectPath::new(from_file.dir())
    } else {
        let fname = from_file.file_name();
        let stem = fname.strip_suffix(".rs").unwrap_or(fname);
        ProjectPath::new(from_file.dir()).join(stem)
    }
}

fn mod_mount_candidates(
    from_file: &ProjectPath,
    mod_rel: &str,
    ctx: &ResolveContext<'_>,
) -> Vec<ProjectPath> {
    let base_dir = current_mod_dir_with_ctx(from_file, ctx);
    vec![
        normalize_join(&base_dir, &format!("{mod_rel}.rs")),
        normalize_join(&base_dir, &format!("{mod_rel}/mod.rs")),
    ]
}

fn normalize_join(base: &ProjectPath, rel: &str) -> ProjectPath {
    let mut parts: Vec<&str> = base.as_str().split('/').filter(|s| !s.is_empty()).collect();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    ProjectPath::new(parts.join("/"))
}

fn find_crate_src_root(from_file: &ProjectPath, ctx: &ResolveContext<'_>) -> ProjectPath {
    let p = from_file.as_str();
    let mut best_unit: Option<&kndo_model::UnitSpec> = None;
    for u in ctx.units {
        if u.ecosystem != "cargo" {
            continue;
        }
        let r = u.root_dir.as_str();
        let inside = r.is_empty()
            || p == r
            || (p.starts_with(r) && p.as_bytes().get(r.len()) == Some(&b'/'));
        if inside && best_unit.is_none_or(|b| r.len() >= b.root_dir.as_str().len()) {
            best_unit = Some(u);
        }
    }
    if let Some(unit) = best_unit {
        // Match the most specific Cargo target source root (`[[bin]]`, `[lib]`, `[[test]]`,
        // `[[bench]]`, `[[example]]`) containing `from_file` (e.g. `crates/core/` or `tests/`).
        let mut best_sr: Option<&ProjectPath> = None;
        for sr in &unit.source_roots {
            let s = sr.as_str();
            let inside = s.is_empty()
                || p == s
                || (p.starts_with(s) && p.as_bytes().get(s.len()) == Some(&b'/'));
            if inside && best_sr.is_none_or(|b| s.len() >= b.as_str().len()) {
                best_sr = Some(sr);
            }
        }
        if let Some(sr) = best_sr {
            return sr.clone();
        }
        return unit.root_dir.join("src");
    }
    ProjectPath::new("src")
}

/// Collect `token_tree` interiors of `macro_invocation` nodes so `kndo-syntax` can re-parse
/// normal Rust expressions/closures/blocks inside macros (`assert!`, `assert_eq!`, `println!`,
/// `rgtest!`, etc.) while cleanly skipping `macro_rules!` templates and custom DSLs.
fn collect_macro_fragments(root: Node<'_>, source: &[u8], out: &mut Vec<EmbeddedFragment>) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "macro_definition" | "macro_rule" => continue,
            "macro_invocation" => {
                let mut c = node.walk();
                for ch in node.named_children(&mut c) {
                    if ch.kind() == "token_tree" {
                        if let Some(frag) = macro_token_tree_fragment(ch, source) {
                            out.push(frag);
                        }
                        break;
                    }
                }
                continue;
            }
            _ => {}
        }
        let mut c = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut c).collect();
        for ch in children.into_iter().rev() {
            stack.push(ch);
        }
    }
}

fn macro_token_tree_fragment(tt: Node<'_>, source: &[u8]) -> Option<EmbeddedFragment> {
    let start = tt.start_byte();
    let end = tt.end_byte();
    if end <= start + 2 || end > source.len() {
        return None;
    }
    let open = source[start];
    let inner_start = start + 1;
    let inner_end = end - 1;
    let inner = source.get(inner_start..inner_end)?;
    if inner.iter().all(|b| b.is_ascii_whitespace()) {
        return None;
    }

    match open {
        b'(' => {
            // Test-harness closure macros like `rgtest!(test_name, |dir: Dir, cmd: Cmd| { ... })`:
            // skip the leading synthetic test identifier and parse the closure directly!
            if let Some(closure_start) = leading_ident_then_closure_start(tt, source)
                && closure_start < inner_end
            {
                return Some(EmbeddedFragment {
                    inner_span: Span::new(closure_start as u32, inner_end as u32),
                    prefix: "fn __kndo__() { ",
                    suffix: "; }",
                });
            }
            Some(EmbeddedFragment {
                inner_span: Span::new(inner_start as u32, inner_end as u32),
                prefix: "fn __kndo__() { (",
                suffix: "); }",
            })
        }
        b'[' => Some(EmbeddedFragment {
            inner_span: Span::new(inner_start as u32, inner_end as u32),
            prefix: "fn __kndo__() { [",
            suffix: "]; }",
        }),
        b'{' => Some(EmbeddedFragment {
            inner_span: Span::new(inner_start as u32, inner_end as u32),
            prefix: "fn __kndo__() { {",
            suffix: "}; }",
        }),
        _ => None,
    }
}

/// Detect `(ident, [move] |...| ...)` inside a macro `token_tree` and return the byte offset
/// where the closure begins, so synthetic test names aren't emitted as unresolved identifiers.
fn leading_ident_then_closure_start(tt: Node<'_>, source: &[u8]) -> Option<usize> {
    let mut c = tt.walk();
    let mut kids = tt.children(&mut c);
    // Skip opening `(`
    let first_tok = kids.next()?;
    if node_text(first_tok, source) != "(" {
        return None;
    }
    let ident = kids.next()?;
    if ident.kind() != "identifier" {
        return None;
    }
    let comma = kids.next()?;
    if node_text(comma, source) != "," {
        return None;
    }
    let next = kids.next()?;
    let next_txt = node_text(next, source);
    if next_txt == "|" || next_txt == "||" {
        return Some(next.start_byte());
    }
    if next_txt == "move" {
        let after_move = kids.next()?;
        let am_txt = node_text(after_move, source);
        if am_txt == "|" || am_txt == "||" {
            return Some(next.start_byte());
        }
    }
    None
}

/// Extract function/module paths referenced via string literals in `#[serde(...)]` attributes
/// such as `skip_serializing_if = "super::is_false"`, `default = "default_fn"`, `serialize_with = "..."`.
fn collect_serde_callback_paths(source: &[u8]) -> Vec<SmolStr> {
    let Ok(text) = std::str::from_utf8(source) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for key in [
        "skip_serializing_if",
        "deserialize_with",
        "serialize_with",
        "default",
        "with",
    ] {
        let mut search = text;
        while let Some(pos) = search.find(key) {
            let after = &search[pos + key.len()..];
            search = after;
            let trimmed = after.trim_start();
            let Some(after_eq) = trimmed.strip_prefix('=') else {
                continue;
            };
            let after_eq = after_eq.trim_start();
            let Some(after_quote) = after_eq.strip_prefix('"') else {
                continue;
            };
            let Some(end_quote) = after_quote.find('"') else {
                continue;
            };
            let val = after_quote[..end_quote].trim();
            if !val.is_empty()
                && val
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':')
            {
                out.push(SmolStr::new(val));
            }
        }
    }
    out
}

fn resolve_mod_path(
    base: &ProjectPath,
    segments: &[&str],
    ctx: &ResolveContext<'_>,
) -> Option<kndo_model::FileId> {
    if segments.is_empty() {
        for f in ["lib.rs", "mod.rs", "main.rs"] {
            if let Some(id) = ctx.file_id(&base.join(f)) {
                return Some(id);
            }
        }
        return None;
    }
    // Walk longest matching module prefix (because the last segment may be an item inside the module!).
    for len in (1..=segments.len()).rev() {
        let sub = segments[..len].join("/");
        let direct = base.join(&format!("{sub}.rs"));
        if let Some(id) = ctx.file_id(&direct) {
            return Some(id);
        }
        let mod_rs = base.join(&format!("{sub}/mod.rs"));
        if let Some(id) = ctx.file_id(&mod_rs) {
            return Some(id);
        }
    }
    None
}

fn collect_preceding_attributes(
    root: Node<'_>,
    source: &[u8],
    out: &mut HashMap<u32, Vec<Marker>>,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let mut c = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut c).collect();
        let mut pending_attrs: Vec<Marker> = Vec::new();
        for ch in &children {
            if ch.kind() == "attribute_item" {
                let raw = node_text(*ch, source);
                let cleaned = raw
                    .trim()
                    .trim_start_matches("#[")
                    .trim_end_matches(']')
                    .trim();
                pending_attrs.push(Marker {
                    name: SmolStr::new(cleaned),
                    args: None,
                    span: node_span(*ch),
                });
            } else if ch.kind() == "line_comment" || ch.kind() == "block_comment" {
                continue;
            } else {
                if !pending_attrs.is_empty() {
                    out.entry(ch.start_byte() as u32)
                        .or_default()
                        .append(&mut pending_attrs);
                }
                if matches!(
                    ch.kind(),
                    "mod_item" | "impl_item" | "trait_item" | "declaration_list"
                ) {
                    stack.push(*ch);
                }
            }
        }
    }
}

fn collect_trait_impl_relations(
    root: Node<'_>,
    source: &[u8],
    type_by_name: &HashMap<SmolStr, DeclIdx>,
    relations: &mut Vec<Relation>,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "impl_item"
            && let (Some(trait_node), Some(ty_node)) = (
                node.child_by_field_name("trait"),
                node.child_by_field_name("type"),
            )
            && let (Some(target_ty), Some(for_ty)) = (
                parse_rust_type(trait_node, source),
                parse_rust_type(ty_node, source),
            )
            && let Some(&from_decl) = type_by_name.get(&for_ty.name)
        {
            relations.push(Relation {
                from: from_decl,
                kind: RelationKind::Implements,
                target: target_ty,
                span: node_span(trait_node),
            });
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            if matches!(ch.kind(), "impl_item" | "mod_item" | "declaration_list") {
                stack.push(ch);
            }
        }
    }
}

/// Cap visibility of methods inside `impl Trait<Args...> for SelfType` by the narrowest
/// visibility of ALL same-file types appearing in the `trait` or `type` header (so e.g.
/// `impl From<PrivateWire> for PublicType` is not falsely flagged as a public `private-type-leak`).
fn cap_trait_impl_header_visibility(
    root: Node<'_>,
    source: &[u8],
    type_vis: &HashMap<SmolStr, Visibility>,
    ir: &mut FileIR,
) {
    let mut caps: Vec<(Span, Visibility)> = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "impl_item"
            && let Some(trait_node) = node.child_by_field_name("trait")
            && let Some(body) = node.child_by_field_name("body")
        {
            let mut min_vis = Visibility::Exported;
            let mut check_ty_node = |n: Node<'_>| {
                let mut ts = vec![n];
                while let Some(cur) = ts.pop() {
                    if cur.kind() == "type_identifier" {
                        let name = node_text(cur, source);
                        if let Some(&v) = type_vis.get(name)
                            && v < min_vis
                        {
                            min_vis = v;
                        }
                    }
                    let mut tc = cur.walk();
                    for ch in cur.named_children(&mut tc) {
                        ts.push(ch);
                    }
                }
            };
            check_ty_node(trait_node);
            if let Some(ty_node) = node.child_by_field_name("type") {
                check_ty_node(ty_node);
            }
            if min_vis < Visibility::Exported {
                caps.push((node_span(body), min_vis));
            }
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            if matches!(ch.kind(), "impl_item" | "mod_item" | "declaration_list") {
                stack.push(ch);
            }
        }
    }
    if caps.is_empty() {
        return;
    }
    for sym in &mut ir.symbols {
        if sym.kind == SymbolKind::Method {
            for &(body_span, vis) in &caps {
                if body_span.encloses(sym.span) && vis < sym.visibility {
                    sym.visibility = vis;
                }
            }
        }
    }
}

/// Rewrite multi-segment module-qualified paths (`crate::code::compared`, `dep::mod::fn`,
/// `super::sub::item`) and imported-module paths (`use crate::action; action::of_command`)
/// to synthetic zero-span `Receiver::Namespace` imports so cross-module calls resolve cleanly.
fn rewrite_qualified_module_paths(root: Node<'_>, source: &[u8], ir: &mut FileIR) {
    // Map reference spans -> indices in `ir.references`.
    let mut ref_by_span: HashMap<Span, Vec<usize>> = HashMap::new();
    for (idx, r) in ir.references.iter().enumerate() {
        ref_by_span.entry(r.span).or_default().push(idx);
    }

    // Map local names imported via `Bindings` (`use crate::action;` -> `"action" => "crate::action"`).
    let mut binding_full_path: HashMap<SmolStr, String> = HashMap::new();
    let mut namespace_locals: HashSet<SmolStr> = HashSet::new();
    for imp in &ir.imports {
        match &imp.shape {
            ImportShape::Namespace { local } => {
                namespace_locals.insert(local.clone());
            }
            ImportShape::Bindings(bs) => {
                for b in bs {
                    if !imp.specifier.starts_with("self_file:") {
                        let full = if imp.specifier.is_empty() {
                            b.imported.to_string()
                        } else {
                            format!("{}::{}", imp.specifier, b.imported)
                        };
                        binding_full_path.entry(b.local.clone()).or_insert(full);
                    }
                }
            }
            _ => {}
        }
    }

    let mut synthetic_imports: HashMap<String, ImportIdx> = HashMap::new();
    let mut get_or_insert_ns = |spec: String, ir: &mut FileIR| -> ImportIdx {
        if let Some(&idx) = synthetic_imports.get(&spec) {
            return idx;
        }
        let idx = ImportIdx(ir.imports.len() as u32);
        ir.imports.push(Import {
            specifier: SmolStr::new(spec.as_str()),
            shape: ImportShape::Namespace {
                local: SmolStr::new(format!("__path:{spec}")),
            },
            timing: ImportTiming::Lazy,
            span: Span::new(0, 0),
        });
        synthetic_imports.insert(spec, idx);
        idx
    };

    let mut inline_mods: Vec<String> = Vec::new();
    rewrite_paths_walk(
        root,
        source,
        &mut inline_mods,
        &ref_by_span,
        &binding_full_path,
        &namespace_locals,
        &mut get_or_insert_ns,
        ir,
    );
}

#[allow(clippy::too_many_arguments)]
fn rewrite_paths_walk(
    node: Node<'_>,
    source: &[u8],
    inline_mods: &mut Vec<String>,
    ref_by_span: &HashMap<Span, Vec<usize>>,
    binding_full_path: &HashMap<SmolStr, String>,
    namespace_locals: &HashSet<SmolStr>,
    get_or_insert_ns: &mut dyn FnMut(String, &mut FileIR) -> ImportIdx,
    ir: &mut FileIR,
) {
    match node.kind() {
        "use_declaration"
        | "attribute_item"
        | "inner_attribute_item"
        | "macro_definition"
        | "macro_rule" => return,
        "mod_item" => {
            if let (Some(name_node), Some(body)) = (
                node.child_by_field_name("name"),
                node.child_by_field_name("body"),
            ) {
                inline_mods.push(node_text(name_node, source).to_string());
                rewrite_paths_walk(
                    body,
                    source,
                    inline_mods,
                    ref_by_span,
                    binding_full_path,
                    namespace_locals,
                    get_or_insert_ns,
                    ir,
                );
                inline_mods.pop();
            }
            return;
        }
        "scoped_identifier" | "scoped_type_identifier" => {
            if let (Some(path_node), Some(name_node)) = (
                node.child_by_field_name("path"),
                node.child_by_field_name("name"),
            ) {
                let path_raw = node_text(path_node, source).trim();
                let name_span = node_span(name_node);
                if let Some(ref_indices) = ref_by_span.get(&name_span)
                    && let Some(spec) = classify_module_path_spec(
                        path_raw,
                        inline_mods,
                        binding_full_path,
                        namespace_locals,
                    )
                {
                    let needs_rewrite = ref_indices.iter().any(|&ri| {
                        matches!(
                            ir.references[ri].receiver,
                            Receiver::ValueOf(_) | Receiver::Unknown | Receiver::Unbound(_)
                        )
                    });
                    if needs_rewrite {
                        let imp_idx = get_or_insert_ns(spec, ir);
                        for &ri in ref_indices {
                            if matches!(
                                ir.references[ri].receiver,
                                Receiver::ValueOf(_) | Receiver::Unknown | Receiver::Unbound(_)
                            ) {
                                ir.references[ri].receiver = Receiver::Namespace(imp_idx);
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }

    let mut c = node.walk();
    for ch in node.named_children(&mut c) {
        rewrite_paths_walk(
            ch,
            source,
            inline_mods,
            ref_by_span,
            binding_full_path,
            namespace_locals,
            get_or_insert_ns,
            ir,
        );
    }
}

fn classify_module_path_spec(
    path_raw: &str,
    inline_mods: &[String],
    binding_full_path: &HashMap<SmolStr, String>,
    namespace_locals: &HashSet<SmolStr>,
) -> Option<String> {
    let cleaned = path_raw.trim().trim_start_matches("::");
    if cleaned.is_empty() || cleaned.contains('<') || cleaned.contains('(') || cleaned.contains(' ')
    {
        return None;
    }
    let segs: Vec<&str> = cleaned.split("::").filter(|s| !s.is_empty()).collect();
    let &head = segs.first()?;
    let &last = segs.last()?;
    // Only treat paths ending in a lowercase/module segment as module paths so `Type::method`
    // and `crate::foo::Type::new` keep type-receiver resolution on `Type`.
    if !last
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
    {
        return None;
    }
    if segs.len() == 1 {
        if matches!(head, "crate" | "self" | "super") {
            return Some(adjust_inline_super_path(cleaned, inline_mods));
        }
        if !namespace_locals.contains(head)
            && let Some(full) = binding_full_path.get(head)
        {
            return Some(full.clone());
        }
        return None;
    }
    // Multi-segment path (`crate::code`, `super::foo`, `yunta_testkit::said`, `std::io`).
    if head == "super" {
        return Some(adjust_inline_super_path(cleaned, inline_mods));
    }
    if !matches!(head, "crate" | "self" | "std" | "core" | "alloc")
        && let Some(expanded) = binding_full_path.get(head)
    {
        return Some(format!("{expanded}::{}", segs[1..].join("::")));
    }
    Some(cleaned.to_string())
}

fn adjust_inline_super_path(path: &str, inline_mods: &[String]) -> String {
    if inline_mods.is_empty() {
        return path.to_string();
    }
    let segs: Vec<&str> = path.split("::").filter(|s| !s.is_empty()).collect();
    let sup_cnt = segs.iter().take_while(|&&s| s == "super").count();
    if sup_cnt == 0 {
        return path.to_string();
    }
    let rest = &segs[sup_cnt..];
    if sup_cnt <= inline_mods.len() {
        let prefix_len = inline_mods.len() - sup_cnt;
        let mut combined: Vec<&str> = inline_mods[..prefix_len]
            .iter()
            .map(String::as_str)
            .collect();
        combined.extend_from_slice(rest);
        if combined.is_empty() {
            "self_file:".to_string()
        } else {
            format!("self_file:{}", combined.join("::"))
        }
    } else {
        let mut out = vec!["super"; sup_cnt - inline_mods.len()];
        out.extend_from_slice(rest);
        out.join("::")
    }
}

/// Extract inline Rust 2021 format string captures (`format!("{CONST_NAME}")`, `write!(..., "{X:?}")`)
/// inside macro invocations when the captured identifier matches a known same-file symbol or import.
fn collect_format_string_captures(root: Node<'_>, source: &[u8], ir: &mut FileIR) {
    let mut top_syms: HashMap<SmolStr, DeclIdx> = HashMap::new();
    for (i, sym) in ir.symbols.iter().enumerate() {
        if sym.owner.is_none() && sym.owner_type.is_none() {
            top_syms
                .entry(sym.name.clone())
                .or_insert(DeclIdx(i as u32));
        }
    }
    let mut imp_bindings: HashMap<SmolStr, ImportIdx> = HashMap::new();
    for (i, imp) in ir.imports.iter().enumerate() {
        if let ImportShape::Bindings(bs) = &imp.shape {
            for b in bs {
                imp_bindings
                    .entry(b.local.clone())
                    .or_insert(ImportIdx(i as u32));
            }
        }
    }
    if top_syms.is_empty() && imp_bindings.is_empty() {
        return;
    }

    let mut stack = vec![root];
    let mut macro_nodes = Vec::new();
    while let Some(node) = stack.pop() {
        match node.kind() {
            "macro_definition" | "macro_rule" => continue,
            "macro_invocation" => {
                macro_nodes.push(node);
                continue;
            }
            _ => {}
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            stack.push(ch);
        }
    }
    let mut emitted_spans: HashSet<Span> = ir.references.iter().map(|r| r.span).collect();
    for mac in macro_nodes {
        let mut mstack = vec![mac];
        while let Some(n) = mstack.pop() {
            if matches!(n.kind(), "string_literal" | "raw_string_literal") {
                let raw = node_text(n, source);
                if let Some(body) = strip_rust_string_delims(raw) {
                    let base_offset = n.start_byte() + (raw.len() - body.len()) / 2;
                    scan_format_braces(
                        body,
                        base_offset,
                        &top_syms,
                        &imp_bindings,
                        &mut emitted_spans,
                        ir,
                    );
                }
                continue;
            }
            let mut c = n.walk();
            for ch in n.named_children(&mut c) {
                mstack.push(ch);
            }
        }
    }
}

fn scan_format_braces(
    body: &str,
    base_offset: usize,
    top_syms: &HashMap<SmolStr, DeclIdx>,
    imp_bindings: &HashMap<SmolStr, ImportIdx>,
    emitted_spans: &mut HashSet<Span>,
    ir: &mut FileIR,
) {
    let bytes = body.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if bytes.get(i + 1) == Some(&b'{') {
                i += 2;
                continue;
            }
            // Find the matching closing `}` of this placeholder `{...}`.
            let inner_start = i + 1;
            let mut close = inner_start;
            while close < bytes.len() && bytes[close] != b'}' {
                close += 1;
            }
            if close >= bytes.len() {
                break;
            }
            // Scan the placeholder for:
            // 1. Leading capture `{IDENT}` or `{IDENT:...}`
            // 2. Format width/precision captures `{...:<IDENT$}` or `{...:.IDENT$}`
            let mut cur = inner_start;
            while cur < close {
                if bytes[cur].is_ascii_alphabetic() || bytes[cur] == b'_' {
                    let start = cur;
                    cur += 1;
                    while cur < close && (bytes[cur].is_ascii_alphanumeric() || bytes[cur] == b'_')
                    {
                        cur += 1;
                    }
                    let is_leading =
                        start == inner_start && (cur == close || bytes.get(cur) == Some(&b':'));
                    let is_dollar_param = bytes.get(cur) == Some(&b'$');
                    if (is_leading || is_dollar_param)
                        && let Ok(ident) = std::str::from_utf8(&bytes[start..cur])
                    {
                        let local_target = top_syms.get(ident).copied();
                        let via_import = if local_target.is_none() {
                            imp_bindings.get(ident).copied()
                        } else {
                            None
                        };
                        if local_target.is_some() || via_import.is_some() {
                            let sp =
                                Span::new((base_offset + start) as u32, (base_offset + cur) as u32);
                            if emitted_spans.insert(sp) {
                                let enclosing = find_enclosing_sym(&ir.symbols, sp);
                                ir.references.push(Reference {
                                    name: SmolStr::new(ident),
                                    kind: RefKind::Bare,
                                    enclosing,
                                    receiver: Receiver::None,
                                    arity: None,
                                    local_target,
                                    via_import,
                                    span: sp,
                                });
                            }
                        }
                    }
                } else {
                    cur += 1;
                }
            }
            i = close + 1;
            continue;
        } else if bytes[i] == b'}' && bytes.get(i + 1) == Some(&b'}') {
            i += 2;
            continue;
        }
        i += 1;
    }
}

/// Extract explicit `$crate::...` references inside `macro_rules!` templates so crate-internal
/// helper functions called only through declarative macros (e.g. `$crate::run_yunta`) are linked
/// to the defining macro symbol in `CodeGraph`.
fn collect_macro_dollar_crate_refs(root: Node<'_>, source: &[u8], ir: &mut FileIR) {
    let mut macro_defs = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "macro_definition" {
            macro_defs.push(node);
            continue;
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            stack.push(ch);
        }
    }
    if macro_defs.is_empty() {
        return;
    }

    let mut synthetic_imports: HashMap<String, ImportIdx> = HashMap::new();
    for mdef in macro_defs {
        let mspan = node_span(mdef);
        let enclosing = ir
            .symbols
            .iter()
            .position(|s| s.span == mspan)
            .map(|i| DeclIdx(i as u32));
        let Ok(text) = std::str::from_utf8(&source[mspan.start as usize..mspan.end as usize])
        else {
            continue;
        };
        let bytes = text.as_bytes();
        let mut pos = 0usize;
        while pos < bytes.len() {
            let prefix_len = if bytes[pos..].starts_with(b"$crate::") {
                8
            } else if bytes[pos..].starts_with(b"crate::")
                && (pos == 0
                    || !(bytes[pos - 1].is_ascii_alphanumeric()
                        || bytes[pos - 1] == b'_'
                        || bytes[pos - 1] == b'$'))
            {
                7
            } else {
                0
            };
            if prefix_len > 0 {
                let mut cur = pos + prefix_len;
                let mut segs: Vec<(&str, usize, usize)> = Vec::new();
                loop {
                    let s_start = cur;
                    if cur >= bytes.len()
                        || !(bytes[cur].is_ascii_alphabetic() || bytes[cur] == b'_')
                    {
                        break;
                    }
                    cur += 1;
                    while cur < bytes.len()
                        && (bytes[cur].is_ascii_alphanumeric() || bytes[cur] == b'_')
                    {
                        cur += 1;
                    }
                    if let Ok(seg) = std::str::from_utf8(&bytes[s_start..cur]) {
                        segs.push((seg, s_start, cur));
                    }
                    if bytes.get(cur..cur + 2) == Some(b"::") {
                        cur += 2;
                    } else {
                        break;
                    }
                }
                if let Some(&(item_name, s_start, s_end)) = segs.last() {
                    let mod_spec = if segs.len() == 1 {
                        "crate".to_string()
                    } else {
                        let prefix: Vec<&str> =
                            segs[..segs.len() - 1].iter().map(|&(s, _, _)| s).collect();
                        format!("crate::{}", prefix.join("::"))
                    };
                    let imp_idx = *synthetic_imports
                        .entry(mod_spec.clone())
                        .or_insert_with(|| {
                            let idx = ImportIdx(ir.imports.len() as u32);
                            ir.imports.push(Import {
                                specifier: SmolStr::new(mod_spec.as_str()),
                                shape: ImportShape::Namespace {
                                    local: SmolStr::new(format!("__macro_crate:{mod_spec}")),
                                },
                                timing: ImportTiming::Lazy,
                                span: Span::new(0, 0),
                            });
                            idx
                        });
                    ir.references.push(Reference {
                        name: SmolStr::new(item_name),
                        kind: RefKind::Member,
                        enclosing,
                        receiver: Receiver::Namespace(imp_idx),
                        arity: None,
                        local_target: None,
                        via_import: None,
                        span: Span::new(mspan.start + s_start as u32, mspan.start + s_end as u32),
                    });
                }
                pos = cur;
            } else {
                pos += 1;
            }
        }
    }
}

fn find_enclosing_sym(symbols: &[kndo_model::Symbol], span: Span) -> Option<DeclIdx> {
    let mut best: Option<(usize, u32)> = None;
    for (i, s) in symbols.iter().enumerate() {
        if s.span.encloses(span) {
            let len = s.span.end.saturating_sub(s.span.start);
            if best.is_none_or(|(_, bl)| len <= bl) {
                best = Some((i, len));
            }
        }
    }
    best.map(|(i, _)| DeclIdx(i as u32))
}
