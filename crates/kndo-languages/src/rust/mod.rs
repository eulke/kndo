use kndo_model::{
    DeclIdx, FileIR, FileRole, Import, ImportBinding, ImportIdx, ImportResolution, ImportShape,
    ImportTiming, LanguageSemantics, LivenessRule, Marker, Param, ProjectPath, Receiver, RefIdx,
    RefKind, Reference, Relation, RelationKind, RuleEffect, RuleTrigger, Span, SymbolKind,
    TypeExpr, TypeExprKind, Visibility, VisibilityModel,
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

pub struct RustLanguage;

impl RustLanguage {
    pub fn new() -> Self {
        Self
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

    fn name(&self) -> &'static str {
        "Rust"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["rs"]
    }

    fn comment(&self) -> Option<kndo_syntax::Comment> {
        Some(kndo_syntax::Comment {
            opens: "//",
            closes: None,
        })
    }

    fn grammar_for(&self, _path: &ProjectPath) -> tree_sitter::Language {
        tree_sitter_rust::LANGUAGE.into()
    }

    fn queries_for(&self, path: &ProjectPath) -> &CompiledQueries {
        static QUERIES: OnceLock<CompiledQueries> = OnceLock::new();
        QUERIES.get_or_init(|| {
            CompiledQueries::compile(&self.grammar_for(path), RUST_QUERIES)
                .expect("built-in Rust .scm queries must match tree-sitter-rust grammar")
        })
    }

    fn query_source_hash(&self, _path: &ProjectPath) -> [u8; 32] {
        RUST_QUERIES.source_hash()
    }

    fn semantics(&self) -> LanguageSemantics {
        LanguageSemantics {
            ecosystem: Some("rust"),
            visibility_model: VisibilityModel::ExplicitExport,
            visibility_ladder: &[Visibility::File, Visibility::Unit, Visibility::Exported],
            implicit_dependency_roots: true,
            cross_import_extensions: true,
            strict_signature_visibility: true,
            ..LanguageSemantics::default()
        }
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
            path_member_kinds: &[
                "scoped_identifier",
                "scoped_type_identifier",
                "struct_expression",
                "struct_pattern",
            ],
            unwrap_container_expr_kinds: &["try_expression"],
        }
    }

    fn file_role(&self, path: &ProjectPath, _source: &[u8]) -> FileRole {
        let s = path.as_str();
        if s.starts_with("tests/")
            || s.contains("/tests/")
            || s == "tests.rs"
            || s.ends_with("/tests.rs")
            || s.ends_with("_test.rs")
            || s.ends_with("_tests.rs")
            || s.starts_with("benches/")
            || s.contains("/benches/")
        {
            FileRole::Test
        } else {
            FileRole::Production
        }
    }

    fn extractor_version(&self) -> u32 {
        15
    }

    fn allows_self_rhs_capture(&self) -> bool {
        false
    }

    fn is_non_symbol_node(&self, decl_node: Node<'_>, _source: &[u8]) -> bool {
        decl_node.kind() == "type_item"
            && decl_node.parent().is_some_and(|p| {
                p.kind() == "declaration_list"
                    && p.parent().is_some_and(|gp| gp.kind() == "impl_item")
            })
    }

    fn is_non_ref_node(&self, node: Node<'_>, _source: &[u8]) -> bool {
        node.parent().is_some_and(|ti| {
            ti.kind() == "type_item"
                && ti.child_by_field_name("name") == Some(node)
                && ti.parent().is_some_and(|p| {
                    p.kind() == "declaration_list"
                        && p.parent().is_some_and(|gp| gp.kind() == "impl_item")
                })
        })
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
            "take",
            "entry",
            "or_default",
            "or_insert",
            "or_insert_with",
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
            "call_expression" => {
                // `Arc::clone(self)` / `Rc::clone(self)` preserves `Self` type!
                let callee = node.child_by_field_name("function")?;
                let callee_txt = node_text(callee, source).trim();
                if matches!(
                    callee_txt,
                    "Arc::clone" | "Rc::clone" | "std::sync::Arc::clone" | "std::rc::Rc::clone"
                ) && let Some(args) = node.child_by_field_name("arguments")
                    && args.named_child_count() == 1
                    && let Some(arg) = args.named_child(0)
                    && node_text(arg, source).trim() == "self"
                {
                    return Some(TypeExpr::self_type());
                }
                None
            }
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

        // 4. `self` / `self::...` / `super::...` -> relative to current file's module dir
        if head == "self" && segments.len() == 1 {
            if let Some(fid) = ctx.file_id(from_file) {
                let mut v = SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
            return ImportResolution::Unresolved;
        }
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
            if head == "self"
                && segments.len() == 2
                && let Some(fid) = ctx.file_id(from_file)
            {
                let mut v = SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
            // If a parent module imported a sibling/ancestor module (`use super::code_words;`)
            // and a child accesses `super::code_words::items::fn`, walk up enclosing directories
            // within the same crate's source root to resolve the multi-segment module path.
            if segments.len() > idx + 1 {
                let src_root = find_crate_src_root(from_file, ctx);
                let src_str = src_root.as_str();
                let mut anc = ProjectPath::new(dir.dir());
                while !anc.as_str().is_empty()
                    && (anc.as_str() == src_str || anc.as_str().starts_with(src_str))
                {
                    if let Some(fid) = resolve_mod_path(&anc, &segments[idx..], ctx) {
                        let mut v = SmallVec::new();
                        v.push(fid);
                        return ImportResolution::Files(v);
                    }
                    if anc.as_str() == src_str {
                        break;
                    }
                    anc = ProjectPath::new(anc.dir());
                }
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
            if unit.ecosystem != "rust" {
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

    fn built_in_rules(&self) -> Vec<LivenessRule> {
        vec![
            LivenessRule {
                id: SmolStr::new_static("rust:main"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("rust:main")),
                effect: RuleEffect::ProductionRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("rust:test-attr"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("*test*")),
                effect: RuleEffect::TestRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("rust:bench-attr"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("*bench*")),
                effect: RuleEffect::TestRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("rust:allow-dead-code"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("allow(dead_code)")),
                effect: RuleEffect::Exempt,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("rust:example-main"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("rust:example-main")),
                effect: RuleEffect::ToolingRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("rust:global-allocator"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("global_allocator")),
                effect: RuleEffect::ProductionRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("rust:from-variant"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("rust:from-variant")),
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
        ]
    }

    fn post_extract(&self, path: &ProjectPath, source: &[u8], root: Node<'_>, ir: &mut FileIR) {
        // 1. Attach preceding `#[...]` attribute_item markers to symbols (e.g. `#[test]`,
        //    `#[allow(dead_code)]`, `#[cfg(test)]`) and propagate `impl_item` attributes
        //    (`#[pymethods]`, `#[cfg(test)]`, `#[allow(dead_code)]`) to enclosed items.
        let mut attrs_by_item_start: HashMap<u32, Vec<Marker>> = HashMap::new();
        let mut impl_attrs: Vec<(Span, Vec<Marker>)> = Vec::new();
        collect_preceding_attributes(root, source, &mut attrs_by_item_start, &mut impl_attrs);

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
            if matches!(sym.kind, SymbolKind::Method | SymbolKind::Constant) {
                for (impl_body_span, mks) in &impl_attrs {
                    if impl_body_span.encloses(sym.span) {
                        for mk in mks {
                            if !sym.markers.iter().any(|existing| {
                                existing.name == mk.name && existing.span == mk.span
                            }) {
                                sym.markers.push(mk.clone());
                            }
                        }
                    }
                }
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

        // Extract positional tuple-struct fields, enum-variant payloads/fields, and `#[from]` markers.
        enrich_tuple_and_variant_fields(root, source, ir);

        // Emit references for callback functions/paths named inside proc-macro attributes
        // (e.g. `#[serde(default = "fn_name")]`, `#[schemars(transform = fn_name)]`,
        // `#[clap(value_parser = parse_fn)]`).
        collect_attribute_callback_refs(root, source, ir);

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
        let mut types_by_name: HashMap<SmolStr, Vec<(DeclIdx, Span)>> = HashMap::new();
        let mut type_vis: HashMap<SmolStr, Visibility> = HashMap::new();
        for (i, sym) in ir.symbols.iter().enumerate() {
            if sym.kind.is_type_like() {
                types_by_name
                    .entry(sym.name.clone())
                    .or_default()
                    .push((DeclIdx(i as u32), sym.span));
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
        collect_trait_impl_relations(root, source, &types_by_name, ir);

        // 3. Rewrite multi-segment module-qualified paths (`crate::code::compared`,
        //    `other_crate::mod::item`, `use crate::action; action::of_command`) and qualified
        //    type expressions (`super::BirthBaseline`, `crate::run_tools::RunToolsHost`) to
        //    synthetic `Namespace` imports so cross-module calls and types resolve cleanly.
        rewrite_qualified_module_paths(root, source, ir);

        // 4. Extract inline format captures (`format!("{CONST_NAME}")`) and `$crate::...`
        //    paths inside `macro_rules!` templates as real references.
        collect_format_string_captures(root, source, ir);
        collect_macro_dollar_crate_refs(root, source, ir);

        // 5. Prune macro metavariables and unresolved single-token placeholders inside
        //    `macro_invocation` token trees (e.g. `axum` macro placeholders).
        prune_macro_placeholder_refs(root, source, ir);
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
            // Smart pointers, interior-mutability wrappers, and lock/borrow guards transparently
            // unwrap to `T`; keep `Result`/`Option`/`Vec` intact so `.unwrap()`, `.iter()`, `.map()`
            // resolve to External!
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
                    | "MutexGuard"
                    | "RwLockReadGuard"
                    | "RwLockWriteGuard"
                    | "OwnedMutexGuard"
                    | "MappedMutexGuard"
                    | "Ref"
                    | "RefMut"
            ) && let Some(inner) = base.args.first().cloned()
            {
                return Some(inner);
            }
            if matches!(
                base.name.as_str(),
                "HashMap" | "BTreeMap" | "IndexMap" | "FxHashMap"
            ) {
                base.kind = TypeExprKind::Map;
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
        "trait_bounds" | "bounded_type" => {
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
    let zero_arg_macros = collect_zero_arg_macro_defs(root, source);
    let empty_set = HashSet::new();
    collect_rust_imports_in_node(
        root,
        source,
        &mut inline_mods,
        false,
        &mut imported_paths,
        &zero_arg_macros,
        0,
        &mut has_macro_call,
        &empty_set,
        &empty_set,
        &empty_set,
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

fn collect_zero_arg_macro_defs(root: Node<'_>, source: &[u8]) -> HashMap<String, Vec<Span>> {
    let mut out: HashMap<String, Vec<Span>> = HashMap::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "macro_definition" {
            if let Some(name_node) = node.child_by_field_name("name") {
                let name = node_text(name_node, source).to_string();
                let mut bodies = Vec::new();
                let mut c = node.walk();
                for ch in node.named_children(&mut c) {
                    if ch.kind() == "macro_rule"
                        && let (Some(left), Some(right)) = (
                            ch.child_by_field_name("left"),
                            ch.child_by_field_name("right"),
                        )
                    {
                        let left_txt = node_text(left, source).trim();
                        if matches!(left_txt, "()" | "{}" | "[]") {
                            let s = right.start_byte();
                            let e = right.end_byte();
                            if e > s + 2 {
                                bodies.push(Span::new((s + 1) as u32, (e - 1) as u32));
                            }
                        }
                    }
                }
                if !bodies.is_empty() {
                    out.entry(name).or_default().extend(bodies);
                }
            }
            continue;
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            if matches!(
                ch.kind(),
                "macro_definition" | "mod_item" | "declaration_list"
            ) {
                stack.push(ch);
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn collect_rust_imports_in_node(
    container: Node<'_>,
    source: &[u8],
    inline_mods: &mut Vec<String>,
    in_cfg_test: bool,
    imported_paths: &mut HashMap<String, String>,
    zero_arg_macros: &HashMap<String, Vec<Span>>,
    macro_depth: u8,
    has_macro_call: &mut bool,
    inherited_inline_siblings: &HashSet<String>,
    inherited_external_siblings: &HashSet<String>,
    inherited_local_macros: &HashSet<String>,
    out: &mut Vec<Import>,
) {
    let mut c = container.walk();
    let children: Vec<Node<'_>> = container.named_children(&mut c).collect();

    // Pre-scan sibling `mod` and `macro_rules!` declarations in this scope (inheriting enclosing
    // module-level siblings for inner functions/blocks) so:
    // - `use sibling::item;` inside `mod tests { mod sibling; ... }` resolves locally;
    // - `use inline_mod::*;` (at module or inner block/fn level) rewrites to `self_file:inline_mod`;
    // - `pub(crate) use my_macro;` resolves to the same-file macro rather than an external crate.
    let mut inline_sibling_mods: HashSet<String> = inherited_inline_siblings.clone();
    let mut external_sibling_mods: HashSet<String> = inherited_external_siblings.clone();
    let mut local_macros: HashSet<String> = inherited_local_macros.clone();
    for ch in &children {
        if ch.kind() == "mod_item"
            && let Some(name) = ch.child_by_field_name("name")
        {
            let mod_name = node_text(name, source).to_string();
            if ch.child_by_field_name("body").is_some() {
                external_sibling_mods.remove(&mod_name);
                inline_sibling_mods.insert(mod_name);
            } else {
                inline_sibling_mods.remove(&mod_name);
                external_sibling_mods.insert(mod_name);
            }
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
                if macro_depth < 4 {
                    let mut mc = ch.walk();
                    if let Some(tt) = ch
                        .named_children(&mut mc)
                        .find(|n| n.kind() == "token_tree")
                    {
                        let tt_start = tt.start_byte();
                        let tt_end = tt.end_byte();
                        let tt_bytes = source.get(tt_start..tt_end).unwrap_or(&[]);
                        if tt_bytes.starts_with(b"{") && tt_end > tt_start + 2 {
                            let inner_start = tt_start + 1;
                            let inner = &source[inner_start..tt_end - 1];
                            if inner.windows(3).any(|w| w == b"mod" || w == b"use")
                                && let Some(sub_tree) = parse_rust_snippet(inner)
                            {
                                let before = out.len();
                                collect_rust_imports_in_node(
                                    sub_tree.root_node(),
                                    inner,
                                    inline_mods,
                                    item_cfg_test,
                                    imported_paths,
                                    zero_arg_macros,
                                    macro_depth + 1,
                                    has_macro_call,
                                    &inline_sibling_mods,
                                    &external_sibling_mods,
                                    &local_macros,
                                    out,
                                );
                                let offset = inner_start as u32;
                                for imp in &mut out[before..] {
                                    imp.span.start += offset;
                                    imp.span.end += offset;
                                }
                            }
                        } else if tt_bytes.len() >= 2
                            && tt_bytes[1..tt_bytes.len() - 1]
                                .iter()
                                .all(|b| b.is_ascii_whitespace())
                            && let Some(mac_node) = ch.child_by_field_name("macro")
                        {
                            let mac_name = node_text(mac_node, source).trim();
                            let base_name = mac_name.rsplit("::").next().unwrap_or(mac_name);
                            if let Some(bodies) = zero_arg_macros.get(base_name) {
                                let tt_span = node_span(tt);
                                for &body_span in bodies {
                                    if let Some(body_bytes) =
                                        source.get(body_span.start as usize..body_span.end as usize)
                                        && body_bytes.windows(3).any(|w| w == b"mod" || w == b"use")
                                        && let Some(sub_tree) = parse_rust_snippet(body_bytes)
                                    {
                                        let before = out.len();
                                        collect_rust_imports_in_node(
                                            sub_tree.root_node(),
                                            body_bytes,
                                            inline_mods,
                                            item_cfg_test,
                                            imported_paths,
                                            zero_arg_macros,
                                            macro_depth + 1,
                                            has_macro_call,
                                            &inline_sibling_mods,
                                            &external_sibling_mods,
                                            &local_macros,
                                            out,
                                        );
                                        for imp in &mut out[before..] {
                                            imp.span = tt_span;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                continue;
            }
            "mod_item" => {
                let Some(name_node) = ch.child_by_field_name("name") else {
                    continue;
                };
                let mod_name = node_text(name_node, source);
                if let Some(body) = ch.child_by_field_name("body") {
                    // Inline `mod foo { ... }`: push onto inline module stack and recurse
                    // with a fresh module-level sibling namespace (retaining outer macros).
                    inline_mods.push(mod_name.to_string());
                    let mut nested_imports = imported_paths.clone();
                    let empty_mods = HashSet::new();
                    collect_rust_imports_in_node(
                        body,
                        source,
                        inline_mods,
                        item_cfg_test,
                        &mut nested_imports,
                        zero_arg_macros,
                        macro_depth,
                        has_macro_call,
                        &empty_mods,
                        &empty_mods,
                        &local_macros,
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
                            &inline_sibling_mods,
                            &external_sibling_mods,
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
                // `include_str!` / `include_bytes!` macro invocations, preserving enclosing
                // sibling mods/macros while isolating local `imported_paths` bindings.
                let mut nested_imports = imported_paths.clone();
                collect_rust_imports_in_node(
                    ch,
                    source,
                    inline_mods,
                    item_cfg_test,
                    &mut nested_imports,
                    zero_arg_macros,
                    macro_depth,
                    has_macro_call,
                    &inline_sibling_mods,
                    &external_sibling_mods,
                    &local_macros,
                    out,
                );
            }
        }
    }
}

fn parse_rust_snippet(snippet: &[u8]) -> Option<tree_sitter::Tree> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .ok()?;
    parser.parse(snippet, None)
}

fn rewrite_use_path_for_context(
    raw: &str,
    inline_mods: &[String],
    inline_sibling_mods: &HashSet<String>,
    external_sibling_mods: &HashSet<String>,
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

    // 3. Inline `mod foo { ... }` declared in this scope (`use foo::*;`, `use self::foo::*;`).
    if inline_sibling_mods.contains(head) {
        if inline_mods.is_empty() {
            return format!("self_file:{}", segs.join("::"));
        }
        return format!("self_file:{}::{}", inline_mods.join("::"), segs.join("::"));
    }
    if head == "self"
        && let Some(&next) = segs.get(1)
        && inline_sibling_mods.contains(next)
    {
        if inline_mods.is_empty() {
            return format!("self_file:{}", segs[1..].join("::"));
        }
        return format!(
            "self_file:{}::{}",
            inline_mods.join("::"),
            segs[1..].join("::")
        );
    }

    // 4. External sibling submodule declared inside an inline `mod`
    //    (e.g. `mod tests { mod findings; use findings::X; }`).
    if !inline_mods.is_empty() && external_sibling_mods.contains(head) {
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
    if let Some(val) = parse_path_kv(inner) {
        return Some(val);
    }
    if let Some(after_cfg) = inner.strip_prefix("cfg_attr") {
        let trimmed = after_cfg.trim_start();
        if let Some(args) = trimmed.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
            let bytes = args.as_bytes();
            let mut depth = 0usize;
            let mut in_str = false;
            let mut i = 0usize;
            while i < bytes.len() {
                let b = bytes[i];
                if in_str {
                    if b == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                        continue;
                    }
                    if b == b'"' {
                        in_str = false;
                    }
                    i += 1;
                    continue;
                }
                match b {
                    b'"' => in_str = true,
                    b'(' => depth += 1,
                    b')' => depth = depth.saturating_sub(1),
                    b',' if depth == 0 => {
                        let rest = args[i + 1..].trim_start();
                        if let Some(val) = parse_path_kv(rest) {
                            return Some(val);
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
        }
    }
    None
}

fn parse_path_kv(s: &str) -> Option<String> {
    let rest = s.strip_prefix("path")?.trim_start();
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
        if u.ecosystem != "rust" {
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
        if u.ecosystem != "rust" {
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
            "attribute" => {
                // `thiserror`'s `#[error("fmt", expr1, expr2)]` evaluates real Rust format
                // argument expressions after the first comma — parse them as embedded fragments!
                let mut c = node.walk();
                let mut is_error_attr = false;
                let mut tt_node = None;
                for ch in node.named_children(&mut c) {
                    if matches!(ch.kind(), "identifier" | "scoped_identifier") {
                        let name = node_text(ch, source);
                        if name == "error" || name.ends_with("::error") {
                            is_error_attr = true;
                        }
                    } else if ch.kind() == "token_tree" {
                        tt_node = Some(ch);
                    }
                }
                if is_error_attr
                    && let Some(tt) = tt_node
                    && node_text(tt, source).contains(',')
                    && let Some(frag) = macro_token_tree_fragment(tt, source)
                {
                    out.push(frag);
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

/// Populate positional fields on tuple structs (`struct Foo(Bar)` -> `params["0"] = Bar`),
/// payload/named fields on enum variants (`Block::Table(Table)`, `Setting::Fetching { rows: Rows }`),
/// and `rust:from-variant` markers on `#[from]` error variants (e.g. `thiserror`).
fn enrich_tuple_and_variant_fields(root: Node<'_>, source: &[u8], ir: &mut FileIR) {
    let mut sym_by_span: HashMap<Span, usize> = HashMap::new();
    for (i, sym) in ir.symbols.iter().enumerate() {
        if matches!(sym.kind, SymbolKind::Type | SymbolKind::EnumVariant) {
            sym_by_span.insert(sym.span, i);
        }
    }
    if sym_by_span.is_empty() {
        return;
    }

    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "struct_item" => {
                if let Some(body) = node.child_by_field_name("body")
                    && body.kind() == "ordered_field_declaration_list"
                    && let Some(&sym_idx) = sym_by_span.get(&node_span(node))
                {
                    let mut c = body.walk();
                    for (pos, ty_node) in body.children_by_field_name("type", &mut c).enumerate() {
                        ir.symbols[sym_idx].params.push(Param {
                            name: SmolStr::new(pos.to_string()),
                            ty: parse_rust_type(ty_node, source),
                        });
                    }
                }
            }
            "enum_variant" => {
                if let Some(&sym_idx) = sym_by_span.get(&node_span(node)) {
                    let mut has_from_attr = ir.symbols[sym_idx]
                        .markers
                        .iter()
                        .any(|m| m.name == "from" || m.name.starts_with("from("));
                    if let Some(body) = node.child_by_field_name("body") {
                        match body.kind() {
                            "ordered_field_declaration_list" => {
                                let mut tc = body.walk();
                                let mut field_types: Vec<Option<TypeExpr>> = Vec::new();
                                for ch in body.named_children(&mut tc) {
                                    if ch.kind() == "attribute_item" {
                                        let txt = node_text(ch, source).trim();
                                        if txt == "#[from]" || txt.starts_with("#[from(") {
                                            has_from_attr = true;
                                        }
                                    }
                                }
                                let mut fc = body.walk();
                                for (pos, ty_node) in
                                    body.children_by_field_name("type", &mut fc).enumerate()
                                {
                                    let parsed = parse_rust_type(ty_node, source);
                                    field_types.push(parsed.clone());
                                    ir.symbols[sym_idx].params.push(Param {
                                        name: SmolStr::new(pos.to_string()),
                                        ty: parsed,
                                    });
                                }
                                if field_types.len() == 1
                                    && ir.symbols[sym_idx].declared_type.is_none()
                                {
                                    ir.symbols[sym_idx].declared_type =
                                        field_types.into_iter().next().flatten();
                                }
                            }
                            "field_declaration_list" => {
                                let mut fc = body.walk();
                                for ch in body.named_children(&mut fc) {
                                    if ch.kind() == "attribute_item" {
                                        let txt = node_text(ch, source).trim();
                                        if txt == "#[from]" || txt.starts_with("#[from(") {
                                            has_from_attr = true;
                                        }
                                    } else if ch.kind() == "field_declaration" {
                                        let mut ac = ch.walk();
                                        for fch in ch.named_children(&mut ac) {
                                            if fch.kind() == "attribute_item" {
                                                let txt = node_text(fch, source).trim();
                                                if txt == "#[from]" || txt.starts_with("#[from(") {
                                                    has_from_attr = true;
                                                }
                                            }
                                        }
                                        if let (Some(nm), Some(ty)) = (
                                            ch.child_by_field_name("name"),
                                            ch.child_by_field_name("type"),
                                        ) {
                                            ir.symbols[sym_idx].params.push(Param {
                                                name: SmolStr::new(node_text(nm, source)),
                                                ty: parse_rust_type(ty, source),
                                            });
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    if has_from_attr {
                        let sp = ir.symbols[sym_idx].name_span;
                        ir.symbols[sym_idx].markers.push(Marker {
                            name: SmolStr::new_static("rust:from-variant"),
                            args: None,
                            span: sp,
                        });
                    }
                }
            }
            _ => {}
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            if !matches!(
                ch.kind(),
                "function_item" | "macro_definition" | "macro_rule"
            ) {
                stack.push(ch);
            }
        }
    }
}

/// Extract function/module paths referenced inside proc-macro attributes such as
/// `#[serde(skip_serializing_if = "super::is_false")]`, `#[serde(default = "default_fn")]`,
/// `#[schemars(transform = without_legacy_reason)]`, or `#[clap(value_parser = parse_port)]`,
/// emitting real references anchored to the attributed symbol.
fn collect_attribute_callback_refs(root: Node<'_>, source: &[u8], ir: &mut FileIR) {
    let mut top_syms: HashMap<SmolStr, DeclIdx> = HashMap::new();
    let mut sym_by_start: HashMap<u32, DeclIdx> = HashMap::new();
    for (i, sym) in ir.symbols.iter().enumerate() {
        let decl = DeclIdx(i as u32);
        sym_by_start.entry(sym.span.start).or_insert(decl);
        if sym.owner.is_none() && sym.owner_type.is_none() {
            top_syms.entry(sym.name.clone()).or_insert(decl);
        }
    }
    let mut imp_bindings: HashMap<SmolStr, ImportIdx> = HashMap::new();
    for (i, imp) in ir.imports.iter().enumerate() {
        if let ImportShape::Bindings(bs) | ImportShape::Reexport(bs) = &imp.shape {
            for b in bs {
                imp_bindings
                    .entry(b.local.clone())
                    .or_insert(ImportIdx(i as u32));
            }
        }
    }

    let mut pairs: Vec<(Option<DeclIdx>, SmolStr)> = Vec::new();
    collect_attr_callbacks_walk(root, source, &sym_by_start, None, &mut pairs);
    if pairs.is_empty() {
        return;
    }

    let mut attr_ns_imports: HashMap<String, ImportIdx> = HashMap::new();
    for (enclosing, cb_path) in pairs {
        if let Some((mod_part, fn_name)) = cb_path.rsplit_once("::") {
            let imp_idx = *attr_ns_imports
                .entry(mod_part.to_string())
                .or_insert_with(|| {
                    let idx = ImportIdx(ir.imports.len() as u32);
                    ir.imports.push(Import {
                        specifier: SmolStr::new(mod_part),
                        shape: ImportShape::Namespace {
                            local: SmolStr::new(format!("__attr:{mod_part}")),
                        },
                        timing: ImportTiming::Lazy,
                        span: Span::new(0, 0),
                    });
                    idx
                });
            ir.references.push(Reference {
                name: SmolStr::new(fn_name),
                kind: RefKind::Member,
                enclosing,
                receiver: Receiver::Namespace(imp_idx),
                arity: None,
                local_target: None,
                via_import: None,
                span: Span::new(0, 0),
            });
        } else if let Some(&local_decl) = top_syms.get(cb_path.as_str()) {
            ir.references.push(Reference {
                name: cb_path,
                kind: RefKind::Bare,
                enclosing,
                receiver: Receiver::None,
                arity: None,
                local_target: Some(local_decl),
                via_import: None,
                span: Span::new(0, 0),
            });
        } else if let Some(&imp_idx) = imp_bindings.get(cb_path.as_str()) {
            ir.references.push(Reference {
                name: cb_path,
                kind: RefKind::Bare,
                enclosing,
                receiver: Receiver::None,
                arity: None,
                local_target: None,
                via_import: Some(imp_idx),
                span: Span::new(0, 0),
            });
        }
    }
}

fn collect_attr_callbacks_walk(
    container: Node<'_>,
    source: &[u8],
    sym_by_start: &HashMap<u32, DeclIdx>,
    enclosing_sym: Option<DeclIdx>,
    out: &mut Vec<(Option<DeclIdx>, SmolStr)>,
) {
    let mut c = container.walk();
    let children: Vec<Node<'_>> = container.named_children(&mut c).collect();
    let mut pending_attrs: Vec<Node<'_>> = Vec::new();
    for ch in children {
        match ch.kind() {
            "attribute_item" => {
                pending_attrs.push(ch);
                continue;
            }
            "line_comment" | "block_comment" => continue,
            _ => {}
        }
        let item_decl = sym_by_start
            .get(&(ch.start_byte() as u32))
            .copied()
            .or(enclosing_sym);
        for attr_node in pending_attrs.drain(..) {
            extract_callbacks_from_attribute(attr_node, source, item_decl, out);
        }
        if !matches!(ch.kind(), "macro_definition" | "macro_rule" | "token_tree") {
            collect_attr_callbacks_walk(ch, source, sym_by_start, item_decl, out);
        }
    }
    for attr_node in pending_attrs {
        extract_callbacks_from_attribute(attr_node, source, enclosing_sym, out);
    }
}

fn extract_callbacks_from_attribute(
    attr_item: Node<'_>,
    source: &[u8],
    enclosing: Option<DeclIdx>,
    out: &mut Vec<(Option<DeclIdx>, SmolStr)>,
) {
    let mut c = attr_item.walk();
    let Some(attr) = attr_item
        .named_children(&mut c)
        .find(|n| n.kind() == "attribute")
    else {
        return;
    };
    let mut ac = attr.walk();
    let mut attr_name: Option<&str> = None;
    let mut args_tt: Option<Node<'_>> = None;
    for ch in attr.named_children(&mut ac) {
        if attr_name.is_none() && matches!(ch.kind(), "identifier" | "scoped_identifier") {
            attr_name = Some(node_text(ch, source));
        } else if ch.kind() == "token_tree" {
            args_tt = Some(ch);
        }
    }
    let Some(name) = attr_name else {
        return;
    };
    let leaf_attr = name.rsplit("::").next().unwrap_or(name);
    if matches!(
        leaf_attr,
        "doc"
            | "cfg"
            | "cfg_attr"
            | "allow"
            | "deny"
            | "warn"
            | "expect"
            | "derive"
            | "path"
            | "error"
            | "repr"
            | "must_use"
            | "deprecated"
            | "inline"
            | "cold"
            | "track_caller"
            | "no_mangle"
            | "export_name"
            | "link_name"
            | "link_section"
            | "target_feature"
            | "feature"
            | "test"
            | "bench"
            | "ignore"
            | "should_panic"
            | "automatically_derived"
            | "diagnostic"
    ) {
        return;
    }
    let Some(tt) = args_tt else {
        return;
    };
    scan_attr_token_tree(tt, source, enclosing, out);
}

fn scan_attr_token_tree(
    tt: Node<'_>,
    source: &[u8],
    enclosing: Option<DeclIdx>,
    out: &mut Vec<(Option<DeclIdx>, SmolStr)>,
) {
    let mut c = tt.walk();
    let kids: Vec<Node<'_>> = tt.children(&mut c).collect();
    let mut i = 0;
    while i < kids.len() {
        let cur = kids[i];
        if cur.kind() == "token_tree" {
            scan_attr_token_tree(cur, source, enclosing, out);
            i += 1;
            continue;
        }
        let key = node_text(cur, source);
        let is_key_token = !key.is_empty()
            && key
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if is_key_token && i + 2 < kids.len() && node_text(kids[i + 1], source) == "=" {
            let skip_key = matches!(
                key,
                "rename"
                    | "rename_all"
                    | "rename_all_fields"
                    | "tag"
                    | "content"
                    | "alias"
                    | "name"
                    | "about"
                    | "long_about"
                    | "help"
                    | "long_help"
                    | "long"
                    | "short"
                    | "env"
                    | "default_value"
                    | "default_value_t"
                    | "value_name"
                    | "format"
                    | "title"
                    | "description"
                    | "example"
                    | "version"
                    | "author"
                    | "id"
                    | "kind"
                    | "key"
                    | "msg"
                    | "message"
                    | "code"
                    | "url"
                    | "crate"
                    | "bound"
                    | "expecting"
                    | "variant_identifier"
                    | "field_identifier"
            );
            let val_node = kids[i + 2];
            if !skip_key {
                if matches!(val_node.kind(), "string_literal" | "raw_string_literal") {
                    if let Some(val) = strip_rust_string_delims(node_text(val_node, source)) {
                        let trimmed = val.trim();
                        if is_valid_rust_callback_path(trimmed) {
                            out.push((enclosing, SmolStr::new(trimmed)));
                        }
                    }
                    i += 3;
                    continue;
                } else if matches!(val_node.kind(), "identifier" | "crate" | "super" | "self") {
                    let mut path = node_text(val_node, source).to_string();
                    let mut j = i + 3;
                    while j + 1 < kids.len() && node_text(kids[j], source) == "::" {
                        let seg = kids[j + 1];
                        if matches!(seg.kind(), "identifier" | "crate" | "super" | "self") {
                            path.push_str("::");
                            path.push_str(node_text(seg, source));
                            j += 2;
                        } else {
                            break;
                        }
                    }
                    if !matches!(path.as_str(), "true" | "false")
                        && is_valid_rust_callback_path(&path)
                    {
                        out.push((enclosing, SmolStr::new(path)));
                    }
                    i = j;
                    continue;
                }
            }
        }
        i += 1;
    }
}

fn is_valid_rust_callback_path(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':')
        && !s.ends_with(':')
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
    impl_attrs: &mut Vec<(Span, Vec<Marker>)>,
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
                let head = cleaned.split(['(', '=']).next().unwrap_or(cleaned).trim();
                if cleaned != "deprecated"
                    && (head == "deprecated" || head.ends_with("::deprecated"))
                {
                    pending_attrs.push(Marker {
                        name: SmolStr::new_static("deprecated"),
                        args: None,
                        span: node_span(*ch),
                    });
                }
            } else if ch.kind() == "line_comment" || ch.kind() == "block_comment" {
                continue;
            } else {
                if !pending_attrs.is_empty() {
                    if ch.kind() == "impl_item"
                        && let Some(body) = ch.child_by_field_name("body")
                    {
                        impl_attrs.push((node_span(body), pending_attrs.clone()));
                    }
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
    types_by_name: &HashMap<SmolStr, Vec<(DeclIdx, Span)>>,
    ir: &mut FileIR,
) {
    let mut stack: Vec<(Node<'_>, Vec<Span>)> = vec![(root, vec![node_span(root)])];
    while let Some((node, scope_spans)) = stack.pop() {
        if node.kind() == "impl_item"
            && let (Some(trait_node), Some(ty_node)) = (
                node.child_by_field_name("trait"),
                node.child_by_field_name("type"),
            )
            && let (Some(target_ty), Some(for_ty)) = (
                parse_rust_type(trait_node, source),
                parse_rust_type(ty_node, source),
            )
        {
            let matched_decl = types_by_name.get(&for_ty.name).and_then(|cands| {
                // Prefer a candidate inside the innermost enclosing scope shared with `impl_item`.
                for sc in scope_spans.iter().rev() {
                    if let Some(&(decl, _)) = cands.iter().find(|&&(_, sp)| sc.encloses(sp)) {
                        return Some(decl);
                    }
                }
                cands.first().map(|&(d, _)| d)
            });
            if let Some(from_decl) = matched_decl {
                ir.relations.push(Relation {
                    from: from_decl,
                    kind: RelationKind::Implements,
                    target: target_ty,
                    span: node_span(trait_node),
                });
            } else if let Some(body) = node.child_by_field_name("body") {
                // Cross-file `impl Trait for OtherFileType` or `impl Trait for BuiltinType`:
                // attach the relation to each method declared in this impl block so the graph
                // lifts it onto the resolved owner type (if project-defined) or keeps it on the
                // method itself (if implementing for a builtin/external type like `String`).
                let body_span = node_span(body);
                for (i, sym) in ir.symbols.iter().enumerate() {
                    if sym.kind == SymbolKind::Method && body_span.encloses(sym.span) {
                        ir.relations.push(Relation {
                            from: DeclIdx(i as u32),
                            kind: RelationKind::Implements,
                            target: target_ty.clone(),
                            span: node_span(trait_node),
                        });
                    }
                }
            }
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            if matches!(
                ch.kind(),
                "impl_item"
                    | "mod_item"
                    | "declaration_list"
                    | "function_item"
                    | "block"
                    | "trait_item"
            ) {
                let mut next_scopes = scope_spans.clone();
                if matches!(ch.kind(), "block" | "mod_item" | "declaration_list") {
                    next_scopes.push(node_span(ch));
                }
                stack.push((ch, next_scopes));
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
            if matches!(
                ch.kind(),
                "impl_item"
                    | "mod_item"
                    | "declaration_list"
                    | "function_item"
                    | "block"
                    | "trait_item"
            ) {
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
    let mut binding_import_idx: HashMap<SmolStr, ImportIdx> = HashMap::new();
    let mut namespace_locals: HashSet<SmolStr> = HashSet::new();
    for (imp_i, imp) in ir.imports.iter().enumerate() {
        let is_file_scope_imp = !ir.symbols.iter().any(|s| {
            matches!(
                s.kind,
                SymbolKind::Module | SymbolKind::Function | SymbolKind::Method
            ) && s.span.encloses(imp.span)
        });
        match &imp.shape {
            ImportShape::Namespace { local } => {
                namespace_locals.insert(local.clone());
            }
            ImportShape::Bindings(bs) | ImportShape::Reexport(bs) => {
                for b in bs {
                    if is_file_scope_imp {
                        binding_import_idx
                            .entry(b.local.clone())
                            .or_insert(ImportIdx(imp_i as u32));
                    }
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
        &binding_import_idx,
        &namespace_locals,
        &mut get_or_insert_ns,
        ir,
    );

    // Also rewrite qualified module paths inside re-parsed macro invocations (e.g.
    // `err_message!("{}", crate::messages::stderr_error(err))`), where the outer AST only sees
    // an unparsed `token_tree`, by inspecting the `path::` text immediately preceding `r.span`.
    let mod_spans: Vec<(Span, SmolStr)> = ir
        .symbols
        .iter()
        .filter(|s| s.kind == SymbolKind::Module)
        .map(|s| (s.span, s.name.clone()))
        .collect();
    for ri in 0..ir.references.len() {
        let sp = ir.references[ri].span;
        if sp.start < 3 || sp.start as usize > source.len() {
            continue;
        }
        let Some(path_raw) = preceding_rust_module_path(source, sp.start as usize) else {
            continue;
        };
        let enc_mods: Vec<String> = mod_spans
            .iter()
            .filter(|(ms, _)| ms.encloses(sp) && *ms != sp)
            .map(|(_, nm)| nm.to_string())
            .collect();
        if path_raw == "self" && matches!(ir.references[ri].receiver, Receiver::SelfType(_)) {
            rewrite_self_module_ref(
                ri,
                sp,
                enc_mods.is_empty(),
                &binding_import_idx,
                &mut get_or_insert_ns,
                ir,
            );
            continue;
        }
        let rewritable = match &ir.references[ri].receiver {
            Receiver::ValueOf(_) | Receiver::Unknown | Receiver::Unbound(_) => true,
            Receiver::Type(ty) if ty.qualifier.is_none() => true,
            Receiver::Namespace(old_idx) => !matches!(
                ir.imports[old_idx.index()].shape,
                ImportShape::Namespace { .. }
            ),
            _ => false,
        };
        if !rewritable {
            continue;
        }
        if let Some(spec) =
            classify_module_path_spec(path_raw, &enc_mods, &binding_full_path, &namespace_locals)
        {
            let imp_idx = get_or_insert_ns(spec, ir);
            ir.references[ri].receiver = Receiver::Namespace(imp_idx);
        }
    }

    // Also register synthetic zero-span `ImportShape::Namespace { local: qual }` entries for
    // module-qualified `TypeExpr`s (`super::BirthBaseline`, `crate::run_tools::RunToolsHost`,
    // `super::rail::SessionRails`, `impl crate::task_cycle::KeepsOutput`) so `resolve_type_expr`
    // resolves them through the exact same namespace table.
    let mut type_quals: Vec<SmolStr> = Vec::new();
    for sym in &ir.symbols {
        if let Some(ty) = &sym.declared_type {
            collect_type_expr_qualifiers(ty, &mut type_quals);
        }
        if let Some(ty) = &sym.return_type {
            collect_type_expr_qualifiers(ty, &mut type_quals);
        }
        if let Some(ty) = &sym.owner_type {
            collect_type_expr_qualifiers(ty, &mut type_quals);
        }
        for p in &sym.params {
            if let Some(ty) = &p.ty {
                collect_type_expr_qualifiers(ty, &mut type_quals);
            }
        }
    }
    for rel in &ir.relations {
        collect_type_expr_qualifiers(&rel.target, &mut type_quals);
    }
    for r in &ir.references {
        if let Receiver::Type(ty) = &r.receiver {
            collect_type_expr_qualifiers(ty, &mut type_quals);
        }
    }
    let mut added_type_ns: HashSet<SmolStr> = namespace_locals;
    for qual in type_quals {
        if added_type_ns.contains(&qual) {
            continue;
        }
        if let Some(spec) =
            classify_module_path_spec(qual.as_str(), &[], &binding_full_path, &added_type_ns)
        {
            added_type_ns.insert(qual.clone());
            ir.imports.push(Import {
                specifier: SmolStr::new(spec),
                shape: ImportShape::Namespace { local: qual },
                timing: ImportTiming::Lazy,
                span: Span::new(0, 0),
            });
        }
    }
}

fn collect_type_expr_qualifiers(ty: &TypeExpr, out: &mut Vec<SmolStr>) {
    if let Some(q) = &ty.qualifier {
        out.push(q.clone());
    }
    for arg in &ty.args {
        collect_type_expr_qualifiers(arg, out);
    }
}

/// Inspect bytes immediately preceding `name_start` for a `path::` Rust module qualifier
/// (used for references extracted from re-parsed macro `token_tree`s).
fn preceding_rust_module_path(source: &[u8], name_start: usize) -> Option<&str> {
    let mut end = name_start;
    while end > 0 && source[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    if end < 2 || &source[end - 2..end] != b"::" {
        return None;
    }
    end -= 2;
    while end > 0 && source[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let path_end = end;
    let mut start = path_end;
    while start > 0 {
        let b = source[start - 1];
        if b.is_ascii_alphanumeric() || b == b'_' || b == b':' {
            start -= 1;
        } else {
            break;
        }
    }
    if start >= path_end {
        return None;
    }
    std::str::from_utf8(&source[start..path_end]).ok()
}

fn rewrite_self_module_ref(
    ri: usize,
    name_span: Span,
    at_file_root: bool,
    binding_import_idx: &HashMap<SmolStr, ImportIdx>,
    get_or_insert_ns: &mut dyn FnMut(String, &mut FileIR) -> ImportIdx,
    ir: &mut FileIR,
) {
    let r_name = ir.references[ri].name.clone();
    let r_kind = ir.references[ri].kind;
    let pick_matching = |candidates: Vec<(DeclIdx, SymbolKind)>| -> Option<DeclIdx> {
        let preferred = match r_kind {
            RefKind::Call => candidates.iter().find(|(_, k)| k.is_callable()),
            RefKind::Type => candidates.iter().find(|(_, k)| k.is_type_like()),
            _ => None,
        };
        preferred.or_else(|| candidates.first()).map(|&(d, _)| d)
    };
    if at_file_root {
        let top_hits: Vec<(DeclIdx, SymbolKind)> = ir
            .symbols
            .iter()
            .enumerate()
            .filter(|(_, s)| s.owner.is_none() && s.owner_type.is_none() && s.name == r_name)
            .map(|(i, s)| (DeclIdx(i as u32), s.kind))
            .collect();
        if let Some(decl_idx) = pick_matching(top_hits) {
            ir.references[ri].receiver = Receiver::None;
            ir.references[ri].local_target = Some(decl_idx);
        } else if let Some(&imp_idx) = binding_import_idx.get(&r_name) {
            ir.references[ri].receiver = Receiver::None;
            ir.references[ri].via_import = Some(imp_idx);
        } else {
            let imp_idx = get_or_insert_ns("self".to_string(), ir);
            ir.references[ri].receiver = Receiver::Namespace(imp_idx);
        }
    } else if let Some(mod_decl) = ir
        .symbols
        .iter()
        .enumerate()
        .filter(|(_, s)| s.kind == SymbolKind::Module && s.span.encloses(name_span))
        .min_by_key(|(_, s)| s.span.end - s.span.start)
        .map(|(i, _)| DeclIdx(i as u32))
    {
        let mod_hits: Vec<(DeclIdx, SymbolKind)> = ir
            .symbols
            .iter()
            .enumerate()
            .filter(|(_, s)| s.owner == Some(mod_decl) && s.name == r_name)
            .map(|(i, s)| (DeclIdx(i as u32), s.kind))
            .collect();
        if let Some(member_decl) = pick_matching(mod_hits) {
            ir.references[ri].receiver = Receiver::None;
            ir.references[ri].local_target = Some(member_decl);
        } else {
            ir.references[ri].receiver = Receiver::SelfType(Some(mod_decl));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn rewrite_paths_walk(
    node: Node<'_>,
    source: &[u8],
    inline_mods: &mut Vec<String>,
    ref_by_span: &HashMap<Span, Vec<usize>>,
    binding_full_path: &HashMap<SmolStr, String>,
    binding_import_idx: &HashMap<SmolStr, ImportIdx>,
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
                    binding_import_idx,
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
                if let Some(ref_indices) = ref_by_span.get(&name_span) {
                    if path_raw == "self" {
                        for &ri in ref_indices {
                            if matches!(ir.references[ri].receiver, Receiver::SelfType(_)) {
                                rewrite_self_module_ref(
                                    ri,
                                    name_span,
                                    inline_mods.is_empty(),
                                    binding_import_idx,
                                    get_or_insert_ns,
                                    ir,
                                );
                            }
                        }
                    } else if let Some(spec) = classify_module_path_spec(
                        path_raw,
                        inline_mods,
                        binding_full_path,
                        namespace_locals,
                    ) {
                        let is_rewritable = |recv: &Receiver, imports: &[Import]| match recv {
                            Receiver::ValueOf(_) | Receiver::Unknown | Receiver::Unbound(_) => true,
                            Receiver::Type(ty) if ty.qualifier.is_none() => true,
                            Receiver::Namespace(old_idx) => !matches!(
                                imports[old_idx.index()].shape,
                                ImportShape::Namespace { .. }
                            ),
                            _ => false,
                        };
                        let needs_rewrite = ref_indices
                            .iter()
                            .any(|&ri| is_rewritable(&ir.references[ri].receiver, &ir.imports));
                        if needs_rewrite {
                            let imp_idx = get_or_insert_ns(spec, ir);
                            for &ri in ref_indices {
                                if is_rewritable(&ir.references[ri].receiver, &ir.imports) {
                                    ir.references[ri].receiver = Receiver::Namespace(imp_idx);
                                }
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
            binding_import_idx,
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
        if let ImportShape::Bindings(bs) | ImportShape::Reexport(bs) = &imp.shape {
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

fn prune_macro_placeholder_refs(root: Node<'_>, source: &[u8], ir: &mut FileIR) {
    let mut macro_tt_spans: Vec<Span> = Vec::new();
    let mut same_file_macros: HashSet<SmolStr> = HashSet::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "macro_definition" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    same_file_macros.insert(SmolStr::new(node_text(name_node, source)));
                }
                continue;
            }
            "macro_rule" => continue,
            "macro_invocation" => {
                let mut c = node.walk();
                for ch in node.named_children(&mut c) {
                    if ch.kind() == "token_tree" {
                        macro_tt_spans.push(node_span(ch));
                        break;
                    }
                }
                continue;
            }
            _ => {}
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            stack.push(ch);
        }
    }
    if macro_tt_spans.is_empty() {
        return;
    }

    let has_external_glob = ir.imports.iter().any(|imp| {
        matches!(imp.shape, ImportShape::Glob)
            && imp.specifier != "crate::__macro_use__"
            && !imp.specifier.starts_with("self_file:")
    });

    // Protect any RefIdx referenced by `Symbol::init_ref`, `Receiver::ValueOf`, or
    // `Receiver::ElementOf`, and remap surviving RefIdx indices after compaction so
    // `ir.symbols[*].init_ref` and `ir.references[*].receiver` never go out of bounds.
    let n = ir.references.len();
    let mut protected = vec![false; n];
    for sym in &ir.symbols {
        if let Some(idx) = sym.init_ref
            && let Some(slot) = protected.get_mut(idx.index())
        {
            *slot = true;
        }
    }
    for r in &ir.references {
        if let Receiver::ValueOf(idx) | Receiver::ElementOf(idx) = r.receiver
            && let Some(slot) = protected.get_mut(idx.index())
        {
            *slot = true;
        }
    }

    let mut keep = vec![true; n];
    let mut any_pruned = false;
    for (i, r) in ir.references.iter().enumerate() {
        if protected[i]
            || r.kind != RefKind::Bare
            || !matches!(r.receiver, Receiver::None)
            || r.local_target.is_some()
            || r.via_import.is_some()
            || !macro_tt_spans.iter().any(|tt| tt.encloses(r.span))
        {
            continue;
        }
        let is_dollar_metavar =
            r.span.start > 0 && source.get(r.span.start as usize - 1) == Some(&b'$');
        let is_single_upper_placeholder =
            r.name.len() == 1 && r.name.as_bytes()[0].is_ascii_uppercase();
        let is_local_macro = same_file_macros.contains(&r.name);
        if is_dollar_metavar || is_single_upper_placeholder || is_local_macro || !has_external_glob
        {
            keep[i] = false;
            any_pruned = true;
        }
    }
    if !any_pruned {
        return;
    }

    let mut remap: Vec<Option<RefIdx>> = vec![None; n];
    let mut next_idx = 0u32;
    for (i, &k) in keep.iter().enumerate() {
        if k {
            remap[i] = Some(RefIdx(next_idx));
            next_idx += 1;
        }
    }

    let mut idx = 0usize;
    ir.references.retain(|_| {
        let k = keep[idx];
        idx += 1;
        k
    });

    for sym in &mut ir.symbols {
        if let Some(old) = sym.init_ref {
            sym.init_ref = remap.get(old.index()).copied().flatten();
        }
    }
    for r in &mut ir.references {
        if let Receiver::ValueOf(old) | Receiver::ElementOf(old) = &mut r.receiver
            && let Some(new_idx) = remap.get(old.index()).copied().flatten()
        {
            *old = new_idx;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kndo_syntax::extract_file;

    fn extract_rs(path: &str, src: &str) -> FileIR {
        let lang = RustLanguage::new();
        extract_file(&lang, &ProjectPath::new(path), src.as_bytes()).expect("extract rust")
    }

    #[test]
    fn allows_self_rhs_capture_prevents_let_shadowing_bug() {
        let ir = extract_rs(
            "src/lib.rs",
            r#"
fn f(x: i32) -> i32 { x + 1 }

pub fn run(x: i32) -> i32 {
    let f = if x > 0 { f(x) } else { 0 };
    f
}
"#,
        );
        let f_sym_idx = ir
            .symbols
            .iter()
            .position(|s| s.name == "f" && s.kind == SymbolKind::Function)
            .expect("fn f");
        let f_call_ref = ir
            .references
            .iter()
            .find(|r| r.name == "f" && r.kind == RefKind::Call)
            .expect("call to outer fn f inside let f RHS");
        assert_eq!(f_call_ref.local_target, Some(DeclIdx(f_sym_idx as u32)));
    }

    #[test]
    fn impl_item_attributes_propagate_to_methods_and_serde_rule_removed() {
        let lang = RustLanguage::new();
        assert!(
            lang.built_in_rules()
                .iter()
                .all(|r| r.id != "rust:serde-callback")
        );

        let ir = extract_rs(
            "src/lib.rs",
            r#"
pub struct PyFoo;

#[pymethods]
impl PyFoo {
    const VERSION: u32 = 1;
    fn hello(&self) {}
}
"#,
        );
        let hello = ir.symbols.iter().find(|s| s.name == "hello").unwrap();
        let ver = ir.symbols.iter().find(|s| s.name == "VERSION").unwrap();
        assert!(hello.markers.iter().any(|m| m.name == "pymethods"));
        assert!(ver.markers.iter().any(|m| m.name == "pymethods"));
    }

    #[test]
    fn macro_token_tree_and_cfg_attr_path_and_inline_mod_wildcard() {
        let ir = extract_rs(
            "src/lib.rs",
            r#"
macro_rules! crate_root {
    () => {
        pub mod macro_sub;
    };
}
crate_root!();

cfg_fs! {
    pub mod fs;
}

#[cfg_attr(feature = "alt", path = "alt_impl.rs")]
pub mod imp;

mod inline_mod {
    pub fn helper() {}
}
use inline_mod::*;
"#,
        );
        assert!(ir.imports.iter().any(|i| i.specifier == "mod:macro_sub"));
        assert!(ir.imports.iter().any(|i| i.specifier == "mod:fs"));
        assert!(
            ir.imports
                .iter()
                .any(|i| i.specifier == "modpath:alt_impl.rs")
        );
        assert!(
            ir.imports
                .iter()
                .any(|i| i.specifier == "self_file:inline_mod" && i.shape == ImportShape::Glob),
            "expected self_file:inline_mod glob, got {:?}",
            ir.imports
        );
        assert!(
            !ir.imports.iter().any(|i| i.specifier == "inline_mod"),
            "inline_mod must not remain bare external specifier"
        );
    }

    #[test]
    fn prunes_macro_metavars_and_resolves_local_impl_trait() {
        let ir = extract_rs(
            "src/lib.rs",
            r#"
macro_rules! my_mac {
    ($x:ident) => {};
}

trait SomeTrait {
    fn hit(&self);
}

pub fn wrapper() {
    struct Local;
    impl SomeTrait for Local {
        fn hit(&self) {}
    }
    impl_stuff!(T, $x, my_mac);
}
"#,
        );
        assert!(
            ir.references
                .iter()
                .all(|r| !matches!(r.name.as_str(), "T" | "x" | "my_mac")
                    || r.local_target.is_some()),
            "macro placeholders should be pruned, got {:?}",
            ir.references
        );
        assert!(
            ir.relations.iter().any(|r| {
                r.kind == RelationKind::Implements
                    && ir.symbols[r.from.index()].name == "Local"
                    && r.target.name == "SomeTrait"
            }),
            "expected Implements relation for function-local struct Local, got {:?}",
            ir.relations
        );
    }

    #[test]
    fn prune_macro_placeholders_remaps_ref_indices_and_inner_block_sees_inline_mods() {
        let lang = RustLanguage::new();
        assert_eq!(lang.extractor_version(), 15);

        let ir = extract_rs(
            "src/lib.rs",
            r#"
macro_rules! my_mac {
    ($x:ident) => {};
}

mod inline_mod {
    pub fn helper() {}
}

mod outer {
    mod inner {
        pub fn inner_helper() {}
    }
    pub fn use_inner() {
        use inner::*;
        inner_helper();
    }
}

pub fn run(items: Vec<Foo>) {
    impl_stuff!(T, $x, my_mac);
    println!("before {}", T);
    use inline_mod::*;
    helper();
    let v = make_val();
    v.step().finish();
    for item in make_items() {
        item.ping();
    }
}
"#,
        );

        // 1. Every RefIdx in symbols[*].init_ref and references[*].receiver must stay in bounds
        //    and point to the exact expected Reference name after pruning `T`, `$x`, `my_mac`.
        for sym in &ir.symbols {
            if let Some(idx) = sym.init_ref {
                assert!(
                    idx.index() < ir.references.len(),
                    "init_ref {:?} out of bounds (len={})",
                    idx,
                    ir.references.len()
                );
            }
        }
        for r in &ir.references {
            if let Receiver::ValueOf(idx) | Receiver::ElementOf(idx) = &r.receiver {
                assert!(
                    idx.index() < ir.references.len(),
                    "receiver RefIdx {:?} on `{}` out of bounds (len={})",
                    idx,
                    r.name,
                    ir.references.len()
                );
            }
        }
        let step_ref = ir
            .references
            .iter()
            .find(|r| r.name == "step")
            .expect("step ref");
        match &step_ref.receiver {
            Receiver::ValueOf(idx) => {
                assert_eq!(ir.references[idx.index()].name, "make_val");
            }
            other => panic!("expected ValueOf(make_val), got {other:?}"),
        }
        let finish_ref = ir
            .references
            .iter()
            .find(|r| r.name == "finish")
            .expect("finish ref");
        match &finish_ref.receiver {
            Receiver::ValueOf(idx) => {
                assert_eq!(ir.references[idx.index()].name, "step");
            }
            other => panic!("expected ValueOf(step), got {other:?}"),
        }
        let ping_ref = ir
            .references
            .iter()
            .find(|r| r.name == "ping")
            .expect("ping ref");
        match &ping_ref.receiver {
            Receiver::ValueOf(idx) | Receiver::ElementOf(idx) => {
                let target_name = ir.references[idx.index()].name.as_str();
                assert!(
                    matches!(target_name, "make_items" | "item"),
                    "expected make_items/item, got {target_name}"
                );
            }
            other => panic!("expected ValueOf/ElementOf, got {other:?}"),
        }

        // 2. Inner-block `use inline_mod::*;` and `use inner::*;` must rewrite to `self_file:...`.
        assert!(
            ir.imports
                .iter()
                .any(|i| i.specifier == "self_file:inline_mod" && i.shape == ImportShape::Glob),
            "expected self_file:inline_mod from fn block, got {:?}",
            ir.imports
        );
        assert!(
            ir.imports
                .iter()
                .any(|i| i.specifier == "self_file:outer::inner" && i.shape == ImportShape::Glob),
            "expected self_file:outer::inner from fn inside mod outer, got {:?}",
            ir.imports
        );
        assert!(
            !ir.imports
                .iter()
                .any(|i| i.specifier == "inline_mod" || i.specifier == "inner"),
            "inner-block inline mods must not remain bare external specifiers: {:?}",
            ir.imports
        );
    }

    #[test]
    fn self_module_calls_associated_types_and_macro_binding_paths() {
        // 1. `self::helper`, `self::imported_fn`, and inline `mod` `self::mod_helper`:
        let ir = extract_rs(
            "src/main.rs",
            r#"
mod sub {
    pub fn imported_fn() {}
}
use sub::imported_fn;

fn helper(x: usize) -> usize { x + 1 }

mod inner {
    fn mod_helper() -> usize { 1 }
    pub fn mod_entry() -> usize { self::mod_helper() }
}

pub fn run(x: usize) -> usize {
    imported_fn();
    let _ = self::imported_fn();
    let _ = self::unknown_glob();
    self::helper(x)
}
"#,
        );
        let helper_idx = ir
            .symbols
            .iter()
            .position(|s| s.name == "helper" && s.owner.is_none())
            .expect("top-level helper");
        let helper_ref = ir
            .references
            .iter()
            .find(|r| r.name == "helper" && r.kind == RefKind::Call)
            .expect("self::helper call ref");
        assert!(
            matches!(helper_ref.receiver, Receiver::None)
                && helper_ref.local_target == Some(DeclIdx(helper_idx as u32)),
            "expected self::helper to resolve directly to local_target, got {helper_ref:?}"
        );

        let imp_self_ref = ir
            .references
            .iter()
            .filter(|r| r.name == "imported_fn" && r.kind == RefKind::Call)
            .nth(1)
            .expect("second imported_fn call via self::");
        assert!(
            matches!(imp_self_ref.receiver, Receiver::None) && imp_self_ref.via_import.is_some(),
            "expected self::imported_fn to resolve via_import, got {imp_self_ref:?}"
        );

        let unk_ref = ir
            .references
            .iter()
            .find(|r| r.name == "unknown_glob")
            .expect("self::unknown_glob ref");
        match &unk_ref.receiver {
            Receiver::Namespace(idx) => {
                assert_eq!(ir.imports[idx.index()].specifier, "self");
            }
            other => panic!("expected Receiver::Namespace(\"self\"), got {other:?}"),
        }

        let mod_helper_idx = ir
            .symbols
            .iter()
            .position(|s| s.name == "mod_helper")
            .expect("mod_helper symbol");
        let mod_helper_ref = ir
            .references
            .iter()
            .find(|r| r.name == "mod_helper" && r.kind == RefKind::Call)
            .expect("self::mod_helper ref");
        assert!(
            matches!(mod_helper_ref.receiver, Receiver::None)
                && mod_helper_ref.local_target == Some(DeclIdx(mod_helper_idx as u32)),
            "expected inline mod self::mod_helper to resolve to local_target, got {mod_helper_ref:?}"
        );

        // 2. `resolve_import("self")` from `src/main.rs` with sibling `src/lib.rs` must return `src/main.rs`:
        let lang = RustLanguage::new();
        let main_path = ProjectPath::new("src/main.rs");
        let lib_path = ProjectPath::new("src/lib.rs");
        let main_id = kndo_model::FileId(1);
        let lib_id = kndo_model::FileId(0);
        let lookup = |p: &ProjectPath| {
            if p == &lib_path {
                Some(lib_id)
            } else if p == &main_path {
                Some(main_id)
            } else {
                None
            }
        };
        let exists = |p: &ProjectPath| p == &lib_path || p == &main_path;
        let dir_files = |_: &str| vec![lib_id, main_id];
        let dir_exists = |d: &str| d == "src";
        let ctx = ResolveContext::new(
            &lookup,
            &exists,
            &dir_files,
            &dir_files,
            &dir_exists,
            &[],
            &[],
        );
        assert_eq!(
            lang.resolve_import("self", &main_path, &ctx),
            ImportResolution::Files(smallvec::smallvec![main_id])
        );
        assert_eq!(
            lang.resolve_import("self::local_fn", &main_path, &ctx),
            ImportResolution::Files(smallvec::smallvec![main_id])
        );

        // 3. `impl Trait for Type { type Iter = IntoIter<T>; }` does not emit `Iter` as symbol/ref,
        //    while preserving `IntoIter` as a type ref and `trait Foo { type Assoc; }` as a symbol:
        let assoc_ir = extract_rs(
            "src/lib.rs",
            r#"
pub trait Foo {
    type Assoc;
}
pub struct IntoIter<T>(T);
pub struct Iter<T>(T);
impl<T> IntoIterator for Vec<T> {
    type Iter = IntoIter<T>;
}
"#,
        );
        assert!(
            assoc_ir
                .symbols
                .iter()
                .any(|s| s.name == "Assoc" && s.kind == SymbolKind::Type),
            "trait associated_type must remain a symbol"
        );
        let iter_syms: Vec<_> = assoc_ir
            .symbols
            .iter()
            .filter(|s| s.name == "Iter")
            .collect();
        assert_eq!(
            iter_syms.len(),
            1,
            "impl_item type Iter must not emit a duplicate symbol: {iter_syms:?}"
        );
        assert!(
            !assoc_ir
                .references
                .iter()
                .any(|r| r.name == "Iter" && r.kind == RefKind::Type),
            "impl_item LHS `type Iter` must not emit a type ref"
        );
        assert!(
            assoc_ir
                .references
                .iter()
                .any(|r| r.name == "IntoIter" && r.kind == RefKind::Type),
            "impl_item RHS `= IntoIter<T>` must preserve type ref"
        );

        // 4. DSL macro `use super::samples; event_kinds! { samples::fn_name }` rewrites `Receiver::Type`
        //    to `Receiver::Namespace("super::samples")`:
        let dsl_ir = extract_rs(
            "src/events/registry.rs",
            r#"
use super::samples;
event_kinds! {
    sample samples::run_created;
}
"#,
        );
        let sample_ref = dsl_ir
            .references
            .iter()
            .find(|r| r.name == "run_created")
            .expect("samples::run_created ref inside DSL macro");
        match &sample_ref.receiver {
            Receiver::Namespace(idx) => {
                assert_eq!(dsl_ir.imports[idx.index()].specifier, "super::samples");
            }
            other => panic!("expected Receiver::Namespace(\"super::samples\"), got {other:?}"),
        }

        // 5. Zero-arg `macro_rules!` expansion importing modules preserves a reference to the
        //    macro symbol itself (span covers only `token_tree`, not the macro name).
        let mac_ir = extract_rs(
            "src/lib.rs",
            r#"
macro_rules! crate_root {
    () => {
        mod inner;
    };
}
crate_root!();
"#,
        );
        let mac_sym = mac_ir
            .symbols
            .iter()
            .position(|s| s.name == "crate_root")
            .expect("macro_rules! crate_root symbol");
        assert!(
            mac_ir
                .references
                .iter()
                .any(|r| r.name == "crate_root" && r.local_target == Some(DeclIdx(mac_sym as u32))),
            "zero-arg macro_invocation `crate_root!()` must retain ref to `macro_rules! crate_root`: {:?}",
            mac_ir.references
        );
    }
}
