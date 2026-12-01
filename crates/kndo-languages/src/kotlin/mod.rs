use crate::manifests::jvm::{is_jvm_stdlib, resolve_jvm_import};
use kndo_model::{
    FileIR, Import, ImportBinding, ImportResolution, ImportShape, ImportTiming, Marker,
    ProjectPath, Rule, RuleEffect, RuleTrigger, SymbolKind, TypeExpr, TypeExprKind, Visibility,
};
use kndo_syntax::extract::{node_span, node_text};
use kndo_syntax::{CompiledQueries, Language, QuerySetSource, ResolveContext, SyntaxProfile};
use smol_str::SmolStr;
use std::sync::OnceLock;
use tree_sitter::Node;

const KOTLIN_QUERIES: QuerySetSource = QuerySetSource {
    scopes: include_str!("scopes.scm"),
    symbols: include_str!("symbols.scm"),
    refs: include_str!("refs.scm"),
};

pub struct KotlinLanguage {
    queries: OnceLock<CompiledQueries>,
}

impl KotlinLanguage {
    pub fn new() -> Self {
        Self {
            queries: OnceLock::new(),
        }
    }
}

impl Default for KotlinLanguage {
    fn default() -> Self {
        Self::new()
    }
}

impl Language for KotlinLanguage {
    fn id(&self) -> &'static str {
        "kotlin"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["kt", "kts"]
    }

    fn grammar_for(&self, _path: &ProjectPath) -> tree_sitter::Language {
        tree_sitter_kotlin_ng::LANGUAGE.into()
    }

    fn queries_for(&self, path: &ProjectPath) -> &CompiledQueries {
        self.queries.get_or_init(|| {
            CompiledQueries::compile(&self.grammar_for(path), KOTLIN_QUERIES)
                .expect("built-in Kotlin .scm queries must match tree-sitter-kotlin-ng grammar")
        })
    }

    fn query_source_hash(&self, _path: &ProjectPath) -> [u8; 32] {
        KOTLIN_QUERIES.source_hash()
    }

    fn syntax_profile(&self) -> SyntaxProfile {
        SyntaxProfile {
            ident_kinds: &["identifier"],
            unwrap_expr_kinds: &["parenthesized_expression"],
            type_receiver_kinds: &["user_type"],
            pruned_ref_kinds: &["package_header", "annotation"],
            self_keywords: &["this"],
            super_keywords: &["super"],
            blank_idents: &["_"],
            non_ref_fields: &[],
            branch_kinds: &[
                "if_expression",
                "for_statement",
                "while_statement",
                "do_while_statement",
                "when_entry",
                "catch_block",
            ],
            branch_operators: &["&&", "||", "?:"],
        }
    }

    fn visibility_ladder(&self) -> &'static [Visibility] {
        &[
            Visibility::Owner,
            Visibility::File,
            Visibility::Unit,
            Visibility::Exported,
        ]
    }

    fn co_compiles_namespace(&self) -> bool {
        true
    }

    fn transparent_member_wrappers(&self) -> &'static [&'static str] {
        &[
            "first",
            "last",
            "single",
            "iterator",
            "asSequence",
            "apply",
            "also",
            "let",
            "run",
            "takeIf",
            "takeUnless",
            "filter",
            "filterNotNull",
            "sorted",
            "reversed",
            "distinct",
        ]
    }

    fn is_universal_member(&self, name: &str) -> bool {
        matches!(name, "toString" | "equals" | "hashCode" | "javaClass")
    }

    fn is_non_ref_node(&self, node: Node<'_>, source: &[u8]) -> bool {
        // `Foo::class` parses `class` as a member token on `Foo`, not a real symbol reference.
        node_text(node, source) == "class"
    }

    fn extractor_version(&self) -> u32 {
        1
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
                    attached_line_prefixes: &["//", "@"],
                    block_comments: true,
                    leading_wrapper_keywords: &[],
                },
            ),
            kndo_model::Check::InternalOnly => {
                let target_kw = match req.target_visibility {
                    Some(Visibility::File) => "private",
                    _ => "internal",
                };
                let title = format!(
                    "narrow visibility of `{}` to `{target_kw}`",
                    req.symbol.name
                );
                propose_replace_header_keyword(
                    req,
                    &["public"],
                    target_kw,
                    title.clone(),
                    kndo_model::FixSafety::Safe,
                )
                .or_else(|| {
                    propose_insert_visibility_prefix(
                        req,
                        &format!("{target_kw} "),
                        title,
                        kndo_model::FixSafety::Safe,
                    )
                })
            }
            kndo_model::Check::PrivateTypeLeak => propose_replace_header_keyword(
                req,
                &["private", "internal"],
                "",
                format!(
                    "promote leaked private type `{}` to public",
                    req.symbol.name
                ),
                kndo_model::FixSafety::Unsafe,
            ),
            _ => None,
        }
    }

    fn is_test_file(&self, path: &ProjectPath) -> bool {
        let s = path.as_str();
        s.contains("/src/test/")
            || s.starts_with("src/test/")
            || path.file_name().ends_with("Test.kt")
            || path.file_name().ends_with("Tests.kt")
    }

    fn is_builtin_type(&self, name: &str) -> bool {
        matches!(
            name,
            "Any"
                | "Unit"
                | "Nothing"
                | "Boolean"
                | "Byte"
                | "Short"
                | "Int"
                | "Long"
                | "Float"
                | "Double"
                | "Char"
                | "String"
                | "CharSequence"
                | "Number"
                | "Array"
                | "List"
                | "MutableList"
                | "Set"
                | "MutableSet"
                | "Map"
                | "MutableMap"
                | "Collection"
                | "MutableCollection"
                | "Iterable"
                | "Sequence"
                | "Pair"
                | "Triple"
                | "Result"
                | "Comparable"
                | "Throwable"
                | "Exception"
                | "RuntimeException"
                | "Error"
                | "IllegalArgumentException"
                | "IllegalStateException"
                | "Regex"
        )
    }

    fn is_builtin_value(&self, name: &str) -> bool {
        matches!(
            name,
            "true"
                | "false"
                | "null"
                | "it"
                | "println"
                | "print"
                | "require"
                | "check"
                | "error"
                | "TODO"
                | "listOf"
                | "mutableListOf"
                | "emptyList"
                | "setOf"
                | "mutableSetOf"
                | "emptySet"
                | "mapOf"
                | "mutableMapOf"
                | "emptyMap"
                | "arrayOf"
                | "pairOf"
                | "to"
                | "also"
                | "apply"
                | "let"
                | "run"
                | "with"
                | "takeIf"
                | "takeUnless"
                | "repeat"
                | "lazy"
        )
    }

    fn is_stdlib(&self, specifier: &str) -> bool {
        is_jvm_stdlib(specifier)
    }

    fn namespace_for(&self, _path: &ProjectPath, source: &[u8], root: Node<'_>) -> Vec<SmolStr> {
        let mut cursor = root.walk();
        for child in root.named_children(&mut cursor) {
            if child.kind() == "package_header" {
                let raw = node_text(child, source)
                    .trim()
                    .trim_start_matches("package")
                    .trim()
                    .trim_end_matches(';');
                return raw
                    .split('.')
                    .filter(|s| !s.is_empty())
                    .map(SmolStr::new)
                    .collect();
            }
        }
        Vec::new()
    }

    fn symbol_visibility(
        &self,
        _path: &ProjectPath,
        decl_node: Node<'_>,
        _name: &str,
        source: &[u8],
    ) -> Visibility {
        let mut cursor = decl_node.walk();
        for child in decl_node.children(&mut cursor) {
            if child.kind() == "modifiers" {
                let txt = node_text(child, source);
                if txt.split_whitespace().any(|w| w == "private") {
                    return Visibility::Owner;
                }
                if txt.split_whitespace().any(|w| w == "protected") {
                    return Visibility::Owner;
                }
                if txt.split_whitespace().any(|w| w == "internal") {
                    return Visibility::Unit;
                }
            }
        }
        // Kotlin defaults to `public` (`Visibility::Exported`).
        Visibility::Exported
    }

    fn parse_type_expr(&self, node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
        parse_kotlin_type(node, source)
    }

    fn expr_type_hint(&self, node: Node<'_>, _source: &[u8]) -> Option<TypeExpr> {
        match node.kind() {
            "string_literal" => Some(TypeExpr::builtin("String")),
            "integer_literal" | "long_literal" => Some(TypeExpr::builtin("Int")),
            "real_literal" => Some(TypeExpr::builtin("Double")),
            "boolean_literal" => Some(TypeExpr::builtin("Boolean")),
            _ => None,
        }
    }

    fn extract_imports(&self, root: Node<'_>, source: &[u8]) -> Vec<Import> {
        let mut out = Vec::new();
        let mut cursor = root.walk();
        for child in root.named_children(&mut cursor) {
            if child.kind() != "import" {
                continue;
            }
            let raw = node_text(child, source).trim();
            let rest = raw
                .strip_prefix("import")
                .unwrap_or(raw)
                .trim()
                .trim_end_matches(';')
                .trim();
            if rest.is_empty() {
                continue;
            }
            let (path_part, alias) = match rest.split_once(" as ") {
                Some((p, a)) => (p.trim(), Some(a.trim())),
                None => (rest, None),
            };
            let shape = if path_part.ends_with(".*") {
                ImportShape::Glob
            } else {
                let imported = path_part.rsplit('.').next().unwrap_or(path_part);
                let local = alias.unwrap_or(imported);
                ImportShape::Bindings(vec![ImportBinding {
                    imported: SmolStr::new(imported),
                    local: SmolStr::new(local),
                    span: node_span(child),
                }])
            };
            out.push(Import {
                specifier: SmolStr::new(path_part),
                shape,
                timing: ImportTiming::Load,
                span: node_span(child),
            });
        }
        out
    }

    fn resolve_import(
        &self,
        specifier: &str,
        from_file: &ProjectPath,
        ctx: &ResolveContext<'_>,
    ) -> ImportResolution {
        resolve_jvm_import(specifier, from_file, ctx)
    }

    fn built_in_rules(&self) -> Vec<Rule> {
        vec![
            Rule {
                id: SmolStr::new_static("kotlin:main"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("kotlin:main")),
                effect: RuleEffect::ProductionRoot,
            },
            Rule {
                id: SmolStr::new_static("kotlin:override"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("kotlin:override")),
                effect: RuleEffect::Witness,
            },
            Rule {
                id: SmolStr::new_static("kotlin:test-attr"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("*Test*")),
                effect: RuleEffect::TestRoot,
            },
            Rule {
                id: SmolStr::new_static("kotlin:suppress"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("*Suppress*")),
                effect: RuleEffect::Exempt,
            },
        ]
    }

    fn post_extract(&self, _path: &ProjectPath, source: &[u8], root: Node<'_>, ir: &mut FileIR) {
        let src_str = std::str::from_utf8(source).unwrap_or("");
        // Collect receiver types for Kotlin extension functions (`fun Receiver.foo()`)
        // and extension properties (`val Receiver.bar`) keyed by declaration start byte.
        let mut ext_receivers: std::collections::HashMap<u32, TypeExpr> =
            std::collections::HashMap::new();
        collect_kotlin_extension_receivers(root, source, &mut ext_receivers);

        for sym in &mut ir.symbols {
            if sym.owner_type.is_none()
                && let Some(recv_ty) = ext_receivers.get(&sym.span.start)
            {
                sym.owner_type = Some(recv_ty.clone());
                if sym.kind == SymbolKind::Function {
                    sym.kind = SymbolKind::Method;
                }
            }
            let slice = src_str
                .get(sym.span.start as usize..sym.span.end as usize)
                .unwrap_or("");
            // Distinguish `interface Foo` from `class Foo` cleanly.
            if sym.kind == SymbolKind::Type
                && slice.split_whitespace().take(4).any(|w| w == "interface")
            {
                sym.kind = SymbolKind::Interface;
            }
            // Methods inside a class/interface become `SymbolKind::Method`.
            if sym.kind == SymbolKind::Function && sym.owner.is_some() {
                sym.kind = SymbolKind::Method;
            }
            // `override fun` / `override val` is an explicit Kotlin witness.
            if slice.split_whitespace().take(4).any(|w| w == "override") {
                sym.markers.push(Marker {
                    name: SmolStr::new_static("kotlin:override"),
                    args: None,
                    span: sym.name_span,
                });
            }
            // Top-level `fun main(...)` is a production entry root.
            if sym.kind == SymbolKind::Function && sym.owner.is_none() && sym.name == "main" {
                sym.markers.push(Marker {
                    name: SmolStr::new_static("kotlin:main"),
                    args: None,
                    span: sym.name_span,
                });
            }
            // Normalize `@Test` / `@Suppress("UNUSED")` marker names by stripping leading `@`.
            for mk in &mut sym.markers {
                if let Some(stripped) = mk.name.strip_prefix('@') {
                    mk.name = SmolStr::new(stripped);
                }
            }
        }
    }
}

fn parse_kotlin_type(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    match node.kind() {
        "type" | "nullable_type" | "parenthesized_type" => node
            .named_child(0)
            .and_then(|c| parse_kotlin_type(c, source)),
        "user_type" => {
            let mut ident: Option<&str> = None;
            let mut args = Vec::new();
            let mut c = node.walk();
            for ch in node.named_children(&mut c) {
                match ch.kind() {
                    "identifier" => ident = Some(node_text(ch, source)),
                    "type_arguments" => {
                        let mut ac = ch.walk();
                        for arg in ch.named_children(&mut ac) {
                            if let Some(t) = parse_kotlin_type(arg, source) {
                                args.push(t);
                            }
                        }
                    }
                    _ => {}
                }
            }
            let name = ident?;
            let mut ty = TypeExpr::named(name);
            ty.args = args;
            Some(ty)
        }
        "type_projection" => node
            .named_child(0)
            .and_then(|c| parse_kotlin_type(c, source)),
        "function_type" => Some(TypeExpr {
            name: SmolStr::new_static("Function"),
            qualifier: None,
            args: Vec::new(),
            kind: TypeExprKind::Function,
        }),
        "identifier" => Some(TypeExpr::named(node_text(node, source))),
        _ => None,
    }
}

/// Detect Kotlin extension declarations (`fun Receiver.name(...)` and `val Receiver.name`)
/// where a type node appears before the declaration's own identifier/variable.
fn collect_kotlin_extension_receivers(
    root: Node<'_>,
    source: &[u8],
    out: &mut std::collections::HashMap<u32, TypeExpr>,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "function_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name_start = name_node.start_byte();
                    let mut c = node.walk();
                    for ch in node.named_children(&mut c) {
                        if ch.start_byte() >= name_start {
                            break;
                        }
                        if matches!(ch.kind(), "type" | "user_type" | "nullable_type")
                            && let Some(ty) = parse_kotlin_type(ch, source)
                        {
                            out.insert(node.start_byte() as u32, ty);
                            break;
                        }
                    }
                }
            }
            "property_declaration" => {
                let mut var_start = None;
                let mut c = node.walk();
                for ch in node.named_children(&mut c) {
                    if ch.kind() == "variable_declaration" {
                        var_start = Some(ch.start_byte());
                        break;
                    }
                }
                if let Some(vs) = var_start {
                    let mut c2 = node.walk();
                    for ch in node.named_children(&mut c2) {
                        if ch.start_byte() >= vs {
                            break;
                        }
                        if matches!(ch.kind(), "type" | "user_type" | "nullable_type")
                            && let Some(ty) = parse_kotlin_type(ch, source)
                        {
                            out.insert(node.start_byte() as u32, ty);
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            if matches!(
                ch.kind(),
                "class_declaration"
                    | "object_declaration"
                    | "class_body"
                    | "companion_object"
                    | "function_declaration"
                    | "property_declaration"
            ) {
                stack.push(ch);
            }
        }
    }
}
