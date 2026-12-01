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

const JAVA_QUERIES: QuerySetSource = QuerySetSource {
    scopes: include_str!("scopes.scm"),
    symbols: include_str!("symbols.scm"),
    refs: include_str!("refs.scm"),
};

pub struct JavaLanguage {
    queries: OnceLock<CompiledQueries>,
}

impl JavaLanguage {
    pub fn new() -> Self {
        Self {
            queries: OnceLock::new(),
        }
    }
}

impl Default for JavaLanguage {
    fn default() -> Self {
        Self::new()
    }
}

impl Language for JavaLanguage {
    fn id(&self) -> &'static str {
        "java"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["java"]
    }

    fn grammar_for(&self, _path: &ProjectPath) -> tree_sitter::Language {
        tree_sitter_java::LANGUAGE.into()
    }

    fn queries_for(&self, path: &ProjectPath) -> &CompiledQueries {
        self.queries.get_or_init(|| {
            CompiledQueries::compile(&self.grammar_for(path), JAVA_QUERIES)
                .expect("built-in Java .scm queries must match tree-sitter-java grammar")
        })
    }

    fn query_source_hash(&self, _path: &ProjectPath) -> [u8; 32] {
        JAVA_QUERIES.source_hash()
    }

    fn syntax_profile(&self) -> SyntaxProfile {
        SyntaxProfile {
            ident_kinds: &["identifier", "type_identifier"],
            unwrap_expr_kinds: &["parenthesized_expression", "cast_expression"],
            type_receiver_kinds: &["scoped_type_identifier", "generic_type"],
            pruned_ref_kinds: &["package_declaration", "marker_annotation", "annotation"],
            self_keywords: &["this"],
            super_keywords: &["super"],
            blank_idents: &["_"],
            non_ref_fields: &[],
            branch_kinds: &[
                "if_statement",
                "for_statement",
                "enhanced_for_statement",
                "while_statement",
                "do_statement",
                "switch_label",
                "catch_clause",
                "ternary_expression",
            ],
            branch_operators: &["&&", "||"],
        }
    }

    fn visibility_ladder(&self) -> &'static [Visibility] {
        &[
            Visibility::Owner,
            Visibility::Namespace,
            Visibility::Exported,
        ]
    }

    fn co_compiles_namespace(&self) -> bool {
        true
    }

    fn transparent_member_wrappers(&self) -> &'static [&'static str] {
        &[
            "orElse",
            "orElseThrow",
            "orElseGet",
            "get",
            "iterator",
            "stream",
        ]
    }

    fn is_universal_member(&self, name: &str) -> bool {
        matches!(
            name,
            "toString" | "equals" | "hashCode" | "getClass" | "notify" | "notifyAll" | "wait"
        )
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
            kndo_model::Check::InternalOnly => propose_replace_header_keyword(
                req,
                &["public"],
                "",
                format!(
                    "narrow `{}` from `public` to package-private",
                    req.symbol.name
                ),
                kndo_model::FixSafety::Safe,
            ),
            kndo_model::Check::PrivateTypeLeak => {
                propose_promote_visibility(req, &["private", "protected"], "public ")
            }
            _ => None,
        }
    }

    fn is_test_file(&self, path: &ProjectPath) -> bool {
        let s = path.as_str();
        s.contains("/src/test/")
            || s.starts_with("src/test/")
            || path.file_name().ends_with("Test.java")
            || path.file_name().ends_with("Tests.java")
    }

    fn is_builtin_type(&self, name: &str) -> bool {
        matches!(
            name,
            "boolean"
                | "byte"
                | "char"
                | "double"
                | "float"
                | "int"
                | "long"
                | "short"
                | "void"
                | "var"
                | "Object"
                | "String"
                | "Boolean"
                | "Byte"
                | "Character"
                | "Double"
                | "Float"
                | "Integer"
                | "Long"
                | "Short"
                | "Number"
                | "Class"
                | "Enum"
                | "Void"
                | "Comparable"
                | "Iterable"
                | "AutoCloseable"
                | "Runnable"
                | "Thread"
                | "Throwable"
                | "Exception"
                | "RuntimeException"
                | "Error"
                | "AssertionError"
                | "OutOfMemoryError"
                | "StackOverflowError"
                | "IllegalArgumentException"
                | "IllegalStateException"
                | "NullPointerException"
                | "UnsupportedOperationException"
                | "IndexOutOfBoundsException"
                | "ArithmeticException"
                | "ClassCastException"
                | "NumberFormatException"
                | "SecurityException"
                | "Cloneable"
                | "Process"
                | "Runtime"
                | "ClassLoader"
                | "ThreadLocal"
                | "InheritableThreadLocal"
                | "StrictMath"
                | "StackTraceElement"
                | "CharSequence"
                | "StringBuilder"
                | "StringBuffer"
                | "System"
                | "Math"
                | "Override"
                | "Deprecated"
                | "SuppressWarnings"
                | "FunctionalInterface"
                | "SafeVarargs"
        )
    }

    fn is_builtin_value(&self, name: &str) -> bool {
        matches!(
            name,
            "true"
                | "false"
                | "null"
                | "System"
                | "Math"
                | "String"
                | "Object"
                | "Integer"
                | "Long"
                | "Double"
                | "Boolean"
                | "Class"
                | "Thread"
                | "Runtime"
                | "Objects"
        )
    }

    fn is_stdlib(&self, specifier: &str) -> bool {
        is_jvm_stdlib(specifier)
    }

    fn namespace_for(&self, _path: &ProjectPath, source: &[u8], root: Node<'_>) -> Vec<SmolStr> {
        let mut cursor = root.walk();
        for child in root.named_children(&mut cursor) {
            if child.kind() == "package_declaration" {
                let mut pc = child.walk();
                for sub in child.named_children(&mut pc) {
                    if matches!(sub.kind(), "scoped_identifier" | "identifier") {
                        return node_text(sub, source)
                            .split('.')
                            .filter(|s| !s.is_empty())
                            .map(SmolStr::new)
                            .collect();
                    }
                }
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
        if decl_node.kind() == "enum_constant" {
            return Visibility::Exported;
        }
        let mut cursor = decl_node.walk();
        for child in decl_node.children(&mut cursor) {
            if child.kind() == "modifiers" {
                let txt = node_text(child, source);
                if txt.split_whitespace().any(|w| w == "public") {
                    return Visibility::Exported;
                }
                if txt.split_whitespace().any(|w| w == "protected") {
                    return Visibility::Namespace;
                }
                if txt.split_whitespace().any(|w| w == "private") {
                    return Visibility::Owner;
                }
            }
        }
        // Interface members in Java are implicitly public.
        if let Some(p) = decl_node.parent()
            && p.kind() == "interface_body"
        {
            return Visibility::Exported;
        }
        Visibility::Namespace
    }

    fn parse_type_expr(&self, node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
        parse_java_type(node, source)
    }

    fn expr_type_hint(&self, node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
        match node.kind() {
            "object_creation_expression" => node
                .child_by_field_name("type")
                .and_then(|t| parse_java_type(t, source)),
            "cast_expression" => node
                .child_by_field_name("type")
                .and_then(|t| parse_java_type(t, source)),
            "string_literal" | "text_block" => Some(TypeExpr::builtin("String")),
            "decimal_integer_literal" | "hex_integer_literal" => Some(TypeExpr::builtin("int")),
            "decimal_floating_point_literal" => Some(TypeExpr::builtin("double")),
            "true" | "false" => Some(TypeExpr::builtin("boolean")),
            _ => None,
        }
    }

    fn extract_imports(&self, root: Node<'_>, source: &[u8]) -> Vec<Import> {
        let mut out = Vec::new();
        let mut cursor = root.walk();
        for child in root.named_children(&mut cursor) {
            if child.kind() != "import_declaration" {
                continue;
            }
            let raw = node_text(child, source).trim();
            let rest = raw
                .strip_prefix("import")
                .unwrap_or(raw)
                .trim()
                .trim_start_matches("static")
                .trim()
                .trim_end_matches(';')
                .trim();
            if rest.is_empty() {
                continue;
            }
            let shape = if rest.ends_with(".*") {
                ImportShape::Glob
            } else {
                let simple = rest.rsplit('.').next().unwrap_or(rest);
                ImportShape::Bindings(vec![ImportBinding {
                    imported: SmolStr::new(simple),
                    local: SmolStr::new(simple),
                    span: node_span(child),
                }])
            };
            out.push(Import {
                specifier: SmolStr::new(rest),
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
                id: SmolStr::new_static("java:main"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("java:main")),
                effect: RuleEffect::ProductionRoot,
            },
            Rule {
                id: SmolStr::new_static("java:override"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("Override")),
                effect: RuleEffect::Witness,
            },
            Rule {
                id: SmolStr::new_static("java:junit-test"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("*Test*")),
                effect: RuleEffect::TestRoot,
            },
            Rule {
                id: SmolStr::new_static("java:junit-lifecycle"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("Before*")),
                effect: RuleEffect::TestRoot,
            },
            Rule {
                id: SmolStr::new_static("java:junit-after"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("After*")),
                effect: RuleEffect::TestRoot,
            },
            Rule {
                id: SmolStr::new_static("java:suppress-unused"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("SuppressWarnings")),
                effect: RuleEffect::Exempt,
            },
            Rule {
                id: SmolStr::new_static("java:serial-version-uid"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("serialVersionUID"),
                    test_files_only: false,
                },
                effect: RuleEffect::Exempt,
            },
        ]
    }

    fn post_extract(&self, _path: &ProjectPath, _source: &[u8], _root: Node<'_>, ir: &mut FileIR) {
        // Mark `public static void main(String[] args)` as `java:main`.
        for sym in &mut ir.symbols {
            if sym.kind == SymbolKind::Method
                && sym.name == "main"
                && sym.visibility == Visibility::Exported
                && sym.params.len() == 1
            {
                sym.markers.push(Marker {
                    name: SmolStr::new_static("java:main"),
                    args: None,
                    span: sym.name_span,
                });
            }
        }
    }
}

fn parse_java_type(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    match node.kind() {
        "integral_type" | "floating_point_type" | "boolean_type" | "void_type" => {
            Some(TypeExpr::builtin(node_text(node, source)))
        }
        "type_identifier" | "identifier" => {
            let txt = node_text(node, source);
            if txt == "var" {
                None
            } else {
                Some(TypeExpr::named(txt))
            }
        }
        "scoped_type_identifier" => {
            // Preserve `Outer.Inner` (e.g. `ImmutableList.Builder`, `Map.Entry`) when the
            // penultimate segment starts with uppercase; flatten package prefixes (`java.util.List`).
            let txt = node_text(node, source);
            let mut parts = txt.rsplit('.');
            let name = parts.next().unwrap_or(txt);
            if let Some(prev) = parts.next()
                && prev.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
            {
                Some(TypeExpr::qualified(prev, name))
            } else {
                Some(TypeExpr::named(name))
            }
        }
        "generic_type" => {
            let mut base = node
                .named_child(0)
                .and_then(|n| parse_java_type(n, source))?;
            if let Some(args) = node.named_child(1)
                && args.kind() == "type_arguments"
            {
                let mut c = args.walk();
                for arg in args.named_children(&mut c) {
                    if let Some(t) = parse_java_type(arg, source) {
                        base.args.push(t);
                    }
                }
            }
            Some(base)
        }
        "array_type" => {
            let mut inner = node
                .child_by_field_name("element")
                .and_then(|e| parse_java_type(e, source))?;
            inner.kind = TypeExprKind::Array;
            Some(inner)
        }
        _ => None,
    }
}
