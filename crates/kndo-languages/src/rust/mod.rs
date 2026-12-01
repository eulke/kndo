use kndo_model::{
    DeclIdx, FileIR, Import, ImportBinding, ImportResolution, ImportShape, ImportTiming, Marker,
    ProjectPath, Relation, RelationKind, Rule, RuleEffect, RuleTrigger, Span, SymbolKind, TypeExpr,
    TypeExprKind, Visibility,
};
use kndo_syntax::extract::{node_span, node_text};
use kndo_syntax::{
    CompiledQueries, EmbeddedFragment, Language, QuerySetSource, ResolveContext, SyntaxProfile,
};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::collections::HashMap;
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
            self_keywords: &["self"],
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
            || s.starts_with("benches/")
            || s.contains("/benches/")
    }

    fn implicit_dependency_roots(&self) -> bool {
        true
    }

    fn extractor_version(&self) -> u32 {
        4
    }

    fn propose_symbol_fix(&self, req: &kndo_syntax::SymbolFixRequest<'_>) -> Option<kndo_model::Fix> {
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
        matches!(
            name,
            "bool"
                | "char"
                | "str"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "isize"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "usize"
                | "f32"
                | "f64"
                | "Self"
                | "Option"
                | "Result"
                | "Vec"
                | "String"
                | "Box"
                | "Rc"
                | "Arc"
                | "Cow"
                | "Pin"
                | "PhantomData"
                | "HashMap"
                | "HashSet"
                | "BTreeMap"
                | "BTreeSet"
                | "VecDeque"
                | "Path"
                | "PathBuf"
                | "OsStr"
                | "OsString"
                | "Copy"
                | "Clone"
                | "Debug"
                | "Default"
                | "Display"
                | "Drop"
                | "Eq"
                | "PartialEq"
                | "Ord"
                | "PartialOrd"
                | "Hash"
                | "Send"
                | "Sync"
                | "Sized"
                | "Unpin"
                | "From"
                | "Into"
                | "TryFrom"
                | "TryInto"
                | "AsRef"
                | "AsMut"
                | "Deref"
                | "DerefMut"
                | "Iterator"
                | "IntoIterator"
                | "Extend"
                | "FromIterator"
                | "Fn"
                | "FnMut"
                | "FnOnce"
                | "Future"
                | "Error"
                | "Read"
                | "Write"
                | "BufRead"
                | "Seek"
        )
    }

    fn is_builtin_value(&self, name: &str) -> bool {
        matches!(
            name,
            "true"
                | "false"
                | "Some"
                | "None"
                | "Ok"
                | "Err"
                | "drop"
                | "std"
                | "core"
                | "alloc"
                | "crate"
                | "self"
                | "super"
                | "Self"
                | "println"
                | "eprintln"
                | "print"
                | "eprint"
                | "format"
                | "write"
                | "writeln"
                | "vec"
                | "panic"
                | "assert"
                | "assert_eq"
                | "assert_ne"
                | "debug_assert"
                | "debug_assert_eq"
                | "matches"
                | "todo"
                | "unimplemented"
                | "unreachable"
                | "cfg"
                | "env"
                | "option_env"
                | "include_str"
                | "include_bytes"
                | "concat"
                | "stringify"
                | "file"
                | "line"
                | "column"
                | "module_path"
        )
    }

    fn is_stdlib(&self, specifier: &str) -> bool {
        let head = specifier.split("::").next().unwrap_or("");
        matches!(head, "std" | "core" | "alloc" | "proc_macro" | "test")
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
        // 1. External module mount: `mod foo;` -> specifier `"mod:foo"`
        if let Some(mod_name) = specifier.strip_prefix("mod:") {
            let candidates = mod_mount_candidates(from_file, mod_name);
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
            let mut dir = current_mod_dir(from_file);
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
            return ImportResolution::Unresolved;
        }

        // 4b. Local sibling submodule in current module dir (e.g. `pub use finding::*;` in `lib.rs`!)
        let cur_dir = current_mod_dir(from_file);
        if let Some(fid) = resolve_mod_path(&cur_dir, &segments, ctx) {
            let mut v = SmallVec::new();
            v.push(fid);
            return ImportResolution::Files(v);
        }

        // 5. Workspace Cargo crate (e.g. `kndo_model::ir` -> `crates/kndo-model/src/ir.rs` or `lib.rs`)
        for unit in ctx.units {
            if unit.ecosystem != "cargo" {
                continue;
            }
            let crate_ident = unit
                .module_path
                .as_deref()
                .unwrap_or(unit.name.as_str());
            if head == crate_ident || head == unit.name.as_str() {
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
        ]
    }

    fn post_extract(&self, path: &ProjectPath, source: &[u8], root: Node<'_>, ir: &mut FileIR) {
        // 1. Attach preceding `#[...]` attribute_item markers to symbols (e.g. `#[test]`,
        //    `#[allow(dead_code)]`, `#[cfg(test)]`).
        let mut attrs_by_item_start: HashMap<u32, Vec<Marker>> = HashMap::new();
        collect_preceding_attributes(root, source, &mut attrs_by_item_start);

        let mut test_mod_spans = Vec::new();
        let is_example = path.as_str().starts_with("examples/")
            || path.as_str().contains("/examples/");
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
            if sym.name == "main"
                && sym.kind == SymbolKind::Function
                && sym.owner.is_none()
            {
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
                if test_mod_spans.iter().any(|sp| sp.encloses(sym.span) && *sp != sym.span) {
                    sym.markers.push(Marker {
                        name: SmolStr::new_static("cfg(test)"),
                        args: None,
                        span: sym.name_span,
                    });
                }
            }
        }

        // Mark functions/modules referenced by string name in `#[serde(... = "fn_name")]`.
        let serde_callbacks = collect_serde_callback_names(source);
        if !serde_callbacks.is_empty() {
            for sym in &mut ir.symbols {
                if serde_callbacks.iter().any(|cb| cb == sym.name.as_str()) {
                    sym.markers.push(Marker {
                        name: SmolStr::new_static("rust:serde-callback"),
                        args: None,
                        span: sym.name_span,
                    });
                }
            }
        }

        // In Rust, private items in a module that mounts child submodules (`mod foo;`) are
        // visible to all descendant submodules via `use super::*` or `use crate::...`.
        let mounts_children = ir
            .imports
            .iter()
            .any(|imp| matches!(imp.shape, ImportShape::Mount));
        if mounts_children {
            for sym in &mut ir.symbols {
                if sym.visibility == Visibility::File {
                    sym.visibility = Visibility::Namespace;
                }
            }
        }

        // 2. Wire `impl Trait for Type` relations to same-file `Type` declarations so trait
        //    methods are recognized as witnesses automatically, and cap trait-impl method
        //    visibility at its same-file owner type's visibility (prevents false private-type-leak).
        let mut type_by_name: HashMap<SmolStr, DeclIdx> = HashMap::new();
        let mut type_vis: HashMap<SmolStr, Visibility> = HashMap::new();
        for (i, sym) in ir.symbols.iter().enumerate() {
            if sym.kind.is_type_like() {
                type_by_name.entry(sym.name.clone()).or_insert(DeclIdx(i as u32));
                type_vis.entry(sym.name.clone()).or_insert(sym.visibility);
            }
        }
        for sym in &mut ir.symbols {
            if sym.kind == SymbolKind::Method
                && sym.visibility == Visibility::Exported
                && let Some(ot) = &sym.owner_type
                && let Some(&ov) = type_vis.get(ot.name.as_str())
                && ov < Visibility::Exported
            {
                sym.visibility = ov;
            }
        }
        collect_trait_impl_relations(root, source, &type_by_name, &mut ir.relations);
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
            // Smart pointers (`Box<T>`, `Arc<T>`, `Rc<T>`, `Cow<T>`) transparently Deref to `T`;
            // keep `Result`/`Option`/`Vec` intact so `.unwrap()`, `.iter()`, `.map()` resolve to External!
            if matches!(base.name.as_str(), "Box" | "Arc" | "Rc" | "Cow")
                && let Some(inner) = base.args.first().cloned()
            {
                return Some(inner);
            }
            Some(base)
        }
        "reference_type" | "pointer_type" => {
            let mut inner = node
                .child_by_field_name("type")
                .and_then(|t| parse_rust_type(t, source))?;
            inner.kind = TypeExprKind::Pointer;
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
    let mut stack = vec![root];
    let mut has_macro_call = false;
    while let Some(node) = stack.pop() {
        match node.kind() {
            "macro_invocation" => {
                has_macro_call = true;
                continue;
            }
            "macro_definition" => {
                continue;
            }
            "mod_item" => {
                // External module file mount: `mod foo;` (has NO `body:` declaration_list).
                if node.child_by_field_name("body").is_none()
                    && let Some(name) = node.child_by_field_name("name")
                {
                    let mod_name = node_text(name, source);
                    let spec = SmolStr::new(format!("mod:{mod_name}"));
                    let span = node_span(node);
                    out.push(Import {
                        specifier: spec.clone(),
                        shape: ImportShape::Mount,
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
                    continue;
                }
            }
            "use_declaration" => {
                let is_pub = {
                    let mut c = node.walk();
                    node.children(&mut c)
                        .any(|ch| ch.kind() == "visibility_modifier")
                };
                if let Some(arg) = node.child_by_field_name("argument") {
                    let mut expanded: Vec<(String, Option<String>, bool, kndo_model::Span)> =
                        Vec::new();
                    expand_use_tree(arg, source, "", &mut expanded);

                    // Group bindings by module path prefix so `use crate::foo::{A, B}` creates
                    // one clean `Import` with `Bindings([A, B])`!
                    let mut grouped: Vec<(String, Vec<ImportBinding>, bool)> = Vec::new();
                    for (full_path, alias, is_glob, sp) in expanded {
                        if is_glob {
                            grouped.push((full_path, Vec::new(), true));
                            continue;
                        }
                        let (mod_path, item) = match full_path.rsplit_once("::") {
                            Some((m, it)) => (m.to_string(), it.to_string()),
                            None => (full_path.clone(), full_path.clone()),
                        };
                        let local = alias.unwrap_or_else(|| item.clone());
                        if let Some(entry) = grouped
                            .iter_mut()
                            .find(|(m, _, g)| !*g && *m == mod_path)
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

                    let decl_span = node_span(node);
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
    if has_macro_call {
        out.push(Import {
            specifier: SmolStr::new_static("crate::__macro_use__"),
            shape: ImportShape::Glob,
            timing: ImportTiming::Load,
            span: Span::new(0, 0),
        });
    }
}

fn expand_use_tree(
    node: Node<'_>,
    source: &[u8],
    prefix: &str,
    out: &mut Vec<(String, Option<String>, bool, kndo_model::Span)>,
) {
    match node.kind() {
        "scoped_identifier" | "identifier" | "self" | "super" | "crate" => {
            let txt = node_text(node, source);
            let full = join_path(prefix, txt);
            if txt == "self" {
                // `use foo::bar::{self, Baz}` binds `bar`!
                if !prefix.is_empty() {
                    out.push((prefix.to_string(), None, false, node_span(node)));
                }
            } else {
                out.push((full, None, false, node_span(node)));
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
            let full = if txt == "self" {
                prefix.to_string()
            } else {
                join_path(prefix, txt)
            };
            out.push((full, alias, false, node_span(node)));
        }
        "use_wildcard" => {
            let base = node
                .named_child(0)
                .map(|p| join_path(prefix, node_text(p, source)))
                .unwrap_or_else(|| prefix.to_string());
            out.push((base, None, true, node_span(node)));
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

fn mod_mount_candidates(from_file: &ProjectPath, mod_name: &str) -> Vec<ProjectPath> {
    let fname = from_file.file_name();
    let base_dir = if matches!(fname, "lib.rs" | "main.rs" | "mod.rs") {
        ProjectPath::new(from_file.dir())
    } else {
        let stem = fname.strip_suffix(".rs").unwrap_or(fname);
        ProjectPath::new(from_file.dir()).join(stem)
    };
    vec![
        base_dir.join(&format!("{mod_name}.rs")),
        base_dir.join(&format!("{mod_name}/mod.rs")),
    ]
}

fn current_mod_dir(from_file: &ProjectPath) -> ProjectPath {
    let fname = from_file.file_name();
    if matches!(fname, "lib.rs" | "main.rs" | "mod.rs") {
        ProjectPath::new(from_file.dir())
    } else {
        let stem = fname.strip_suffix(".rs").unwrap_or(fname);
        ProjectPath::new(from_file.dir()).join(stem)
    }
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

/// Extract function/module names referenced via string literals in `#[serde(...)]` attributes
/// such as `skip_serializing_if = "is_zero"`, `default = "default_fn"`, `serialize_with = "..."`.
fn collect_serde_callback_names(source: &[u8]) -> Vec<SmolStr> {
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
            let val = &after_quote[..end_quote];
            let name = val.rsplit("::").next().unwrap_or(val).trim();
            if !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                out.push(SmolStr::new(name));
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
                if matches!(ch.kind(), "mod_item" | "impl_item" | "trait_item" | "declaration_list") {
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
