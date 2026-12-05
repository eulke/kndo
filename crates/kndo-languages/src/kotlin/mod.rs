use crate::manifests::jvm::resolve_jvm_import;
use kndo_model::{
    FileIR, FileRole, Import, ImportBinding, ImportResolution, ImportShape, ImportTiming,
    LanguageSemantics, LivenessRule, Marker, ProjectPath, RuleEffect, RuleTrigger, SymbolKind,
    TypeExpr, TypeExprKind, Visibility, VisibilityModel,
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

pub struct KotlinLanguage;

impl KotlinLanguage {
    pub fn new() -> Self {
        Self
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

    fn name(&self) -> &'static str {
        "Kotlin"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["kt", "kts"]
    }

    fn comment(&self) -> Option<kndo_syntax::Comment> {
        Some(kndo_syntax::Comment {
            opens: "//",
            closes: None,
        })
    }

    fn grammar_for(&self, _path: &ProjectPath) -> tree_sitter::Language {
        tree_sitter_kotlin_ng::LANGUAGE.into()
    }

    fn queries_for(&self, path: &ProjectPath) -> &CompiledQueries {
        static QUERIES: OnceLock<CompiledQueries> = OnceLock::new();
        QUERIES.get_or_init(|| {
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
            path_member_kinds: &[],
            unwrap_container_expr_kinds: &[],
        }
    }

    fn semantics(&self) -> LanguageSemantics {
        LanguageSemantics {
            ecosystem: Some("jvm"),
            visibility_model: VisibilityModel::ExplicitExport,
            visibility_ladder: &[
                Visibility::Owner,
                Visibility::File,
                Visibility::Unit,
                Visibility::Exported,
            ],
            co_compiles_namespace: true,
            cross_import_extensions: true,
            strict_signature_visibility: true,
            ..LanguageSemantics::default()
        }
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
        crate::builtins::kotlin().has_universal_member(name)
    }

    fn is_non_ref_node(&self, node: Node<'_>, source: &[u8]) -> bool {
        let txt = node_text(node, source);
        // `Foo::class` parses `class` as a member token on `Foo`, not a real symbol reference.
        if txt == "class" {
            return true;
        }
        // `Foo::class.java` parses `.java` as a navigation suffix on `Foo::class`.
        if txt == "java"
            && node.parent().is_some_and(|p| {
                p.kind() == "navigation_expression"
                    && node_text(p, source)
                        .split_whitespace()
                        .collect::<String>()
                        .ends_with("::class.java")
            })
        {
            return true;
        }
        // `Arb.Companion` inside `user_type` references the implicit companion of `Arb`.
        if txt == "Companion"
            && node.parent().is_some_and(|p| {
                p.kind() == "user_type"
                    && p.named_child(0)
                        .is_some_and(|first| first.id() != node.id())
            })
        {
            return true;
        }
        false
    }

    fn extractor_version(&self) -> u32 {
        4
    }

    fn needs_syntax_recovery(&self, source: &[u8]) -> bool {
        source.windows(11).any(|w| w == b"constructor")
    }

    fn recover_parse_source(&self, source: &[u8]) -> Option<Vec<u8>> {
        recover_kotlin_constructor_newlines(source)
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

    fn file_role(&self, path: &ProjectPath, _source: &[u8]) -> FileRole {
        let s = path.as_str();
        let fname = path.file_name();
        if fname.ends_with(".gradle.kts")
            || s.starts_with("buildSrc/")
            || s.contains("/buildSrc/")
            || s.starts_with("build-logic/")
            || s.contains("/build-logic/")
        {
            return FileRole::Tooling;
        }
        if s.starts_with("testData/")
            || s.contains("/testData/")
            || s.starts_with("testdata/")
            || s.contains("/testdata/")
        {
            return FileRole::Fixture;
        }
        if s.starts_with("src/jmh/")
            || s.contains("/src/jmh/")
            || s.starts_with("benchmarks/")
            || s.contains("/benchmarks/")
        {
            return FileRole::Bench;
        }
        if (s.starts_with("docs/")
            || s.contains("/docs/")
            || s.starts_with("documentation-website/")
            || s.contains("/documentation-website/")
            || s.starts_with("website/")
            || s.contains("/website/")
            || s.starts_with("src/site/")
            || s.contains("/src/site/"))
            && !s.contains("/src/main/")
            && !s.contains("/src/test/")
        {
            return FileRole::Docs;
        }
        if s.starts_with("examples/")
            || s.contains("/examples/")
            || s.starts_with("samples/")
            || s.contains("/samples/")
        {
            return FileRole::Example;
        }
        let is_kmp_test_dir = s
            .split('/')
            .any(|seg| seg.len() > 4 && seg.ends_with("Test"));
        if is_kmp_test_dir
            || s.contains("/src/test/")
            || s.starts_with("src/test/")
            || fname.ends_with("Test.kt")
            || fname.ends_with("Tests.kt")
        {
            FileRole::Test
        } else {
            FileRole::Production
        }
    }

    fn is_builtin_type(&self, name: &str) -> bool {
        crate::builtins::kotlin().has_type(name)
    }

    fn is_builtin_value(&self, name: &str) -> bool {
        crate::builtins::kotlin().has_value(name)
    }

    fn is_stdlib(&self, specifier: &str) -> bool {
        crate::builtins::kotlin().has_stdlib(specifier)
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
        let mut vis = own_kotlin_visibility(decl_node, source);
        let mut cur = decl_node.parent();
        while let Some(anc) = cur {
            if matches!(
                anc.kind(),
                "class_declaration" | "object_declaration" | "companion_object"
            ) {
                let anc_vis = own_kotlin_visibility(anc, source);
                vis = vis.min(anc_vis);
            }
            cur = anc.parent();
        }
        vis
    }

    fn parse_type_expr(&self, node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
        parse_kotlin_type(node, source)
    }

    fn expr_type_hint(&self, node: Node<'_>, _source: &[u8]) -> Option<TypeExpr> {
        match node.kind() {
            "string_literal" | "multiline_string_literal" => Some(TypeExpr::builtin("String")),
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
        resolve_jvm_import(specifier, from_file, ctx, |s| self.is_stdlib(s))
    }

    fn built_in_rules(&self) -> Vec<LivenessRule> {
        vec![
            LivenessRule {
                id: SmolStr::new_static("kotlin:main"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("kotlin:main")),
                effect: RuleEffect::ProductionRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("kotlin:override"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("kotlin:override")),
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("kotlin:actual"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("kotlin:actual")),
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("kotlin:actual-root"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("kotlin:actual-root")),
                effect: RuleEffect::ProductionRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("kotlin:actual-test"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("kotlin:actual-test")),
                effect: RuleEffect::TestRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("kotlin:suppress"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("*Suppress*")),
                effect: RuleEffect::Exempt,
                roles: Vec::new(),
            },
        ]
    }

    fn post_extract(&self, path: &ProjectPath, source: &[u8], root: Node<'_>, ir: &mut FileIR) {
        let src_str = std::str::from_utf8(source).unwrap_or("");
        let is_test = self.file_role(path, source).is_test();
        // Collect receiver types for Kotlin extension functions (`fun Receiver.foo()`)
        // and extension properties (`val Receiver.bar`) keyed by declaration start byte.
        let mut ext_receivers: std::collections::HashMap<u32, TypeExpr> =
            std::collections::HashMap::new();
        collect_kotlin_extension_receivers(root, source, &mut ext_receivers);

        let mut actual_starts: std::collections::HashSet<u32> = std::collections::HashSet::new();
        collect_kotlin_actual_decls(root, source, &mut actual_starts);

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
            // KMP `actual` declarations implement an `expect` contract.
            if actual_starts.contains(&sym.span.start) {
                let marker_name = if sym.owner.is_some() || sym.owner_type.is_some() {
                    SmolStr::new_static("kotlin:actual")
                } else if is_test {
                    SmolStr::new_static("kotlin:actual-test")
                } else {
                    SmolStr::new_static("kotlin:actual-root")
                };
                sym.markers.push(Marker {
                    name: marker_name,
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
        }
        // Infer expression-body return types (`fun foo(...) = Bar(...)`, `= apply { ... }`, `= also { ... }`)
        // when no explicit return type annotation is present.
        infer_kotlin_expr_body_returns(self, root, source, ir);

        // Normalize `@Test` / `@Suppress("UNUSED")` marker names by stripping leading `@`.
        for sym in &mut ir.symbols {
            for mk in &mut sym.markers {
                if let Some(stripped) = mk.name.strip_prefix('@') {
                    mk.name = SmolStr::new(stripped);
                }
            }
        }
    }
}

fn infer_kotlin_expr_body_returns(
    lang: &KotlinLanguage,
    root: Node<'_>,
    source: &[u8],
    ir: &mut FileIR,
) {
    let mut expr_by_fn_start: std::collections::HashMap<u32, Node<'_>> =
        std::collections::HashMap::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "function_declaration" {
            let mut c = node.walk();
            for ch in node.named_children(&mut c) {
                if ch.kind() == "function_body" {
                    // Expression bodies start with `=` (as opposed to `{ ... }` block bodies).
                    let body_txt = node_text(ch, source).trim_start();
                    if body_txt.starts_with('=')
                        && let Some(expr) = ch.named_child(0)
                    {
                        expr_by_fn_start.insert(node.start_byte() as u32, expr);
                    }
                    break;
                }
            }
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
            ) {
                stack.push(ch);
            }
        }
    }
    if expr_by_fn_start.is_empty() {
        return;
    }
    let fn_names: std::collections::HashSet<SmolStr> = ir
        .symbols
        .iter()
        .filter(|s| s.kind == SymbolKind::Function && s.owner.is_none())
        .map(|s| s.name.clone())
        .collect();
    for sym in &mut ir.symbols {
        if !matches!(sym.kind, SymbolKind::Function | SymbolKind::Method)
            || sym.return_type.is_some()
        {
            continue;
        }
        let Some(&raw_expr) = expr_by_fn_start.get(&sym.span.start) else {
            continue;
        };
        let mut expr = raw_expr;
        while expr.kind() == "parenthesized_expression" {
            let Some(inner) = expr.named_child(0) else {
                break;
            };
            expr = inner;
        }
        if expr.kind() == "call_expression"
            && let Some(callee) = expr.named_child(0)
        {
            let callee_txt = node_text(callee, source).trim();
            if matches!(callee_txt, "apply" | "also")
                && (sym.owner.is_some() || sym.owner_type.is_some())
            {
                sym.return_type = Some(sym.owner_type.clone().unwrap_or_else(TypeExpr::self_type));
                continue;
            }
            if let Some(ty) = parse_kotlin_constructor_callee(callee, source)
                && !fn_names.contains(&ty.name)
            {
                sym.return_type = Some(ty);
                continue;
            }
        }
        if let Some(hint) = lang.expr_type_hint(expr, source) {
            sym.return_type = Some(hint);
        }
    }
}

fn parse_kotlin_constructor_callee(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    match node.kind() {
        "identifier" => {
            let name = node_text(node, source).trim();
            name.chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
                .then(|| TypeExpr::named(name))
        }
        "navigation_expression" => {
            let txt = node_text(node, source).trim();
            let (qual, name) = txt.rsplit_once('.')?;
            name.chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
                .then(|| TypeExpr::qualified(qual.trim(), name.trim()))
        }
        _ => None,
    }
}

fn parse_kotlin_type(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    match node.kind() {
        "type" | "nullable_type" | "parenthesized_type" => node
            .named_child(0)
            .and_then(|c| parse_kotlin_type(c, source)),
        "user_type" => {
            let mut idents: Vec<&str> = Vec::new();
            let mut args = Vec::new();
            let mut c = node.walk();
            for ch in node.named_children(&mut c) {
                match ch.kind() {
                    "identifier" => idents.push(node_text(ch, source)),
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
            let name = idents.pop()?;
            let mut ty = if idents.is_empty() {
                TypeExpr::named(name)
            } else {
                TypeExpr::qualified(idents.join("."), name)
            };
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
                            && let Some(mut ty) = parse_kotlin_type(ch, source)
                        {
                            if ty.name == "Companion"
                                && let Some(qual) = ty.qualifier.take()
                            {
                                ty = match qual.rsplit_once('.') {
                                    Some((q, n)) => TypeExpr::qualified(q, n),
                                    None => TypeExpr::named(qual),
                                };
                            }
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
                            && let Some(mut ty) = parse_kotlin_type(ch, source)
                        {
                            if ty.name == "Companion"
                                && let Some(qual) = ty.qualifier.take()
                            {
                                ty = match qual.rsplit_once('.') {
                                    Some((q, n)) => TypeExpr::qualified(q, n),
                                    None => TypeExpr::named(qual),
                                };
                            }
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

fn has_enclosing_type(decl_node: Node<'_>) -> bool {
    let mut cur = decl_node.parent();
    while let Some(anc) = cur {
        if matches!(
            anc.kind(),
            "class_declaration" | "object_declaration" | "companion_object"
        ) {
            return true;
        }
        cur = anc.parent();
    }
    false
}

fn own_kotlin_visibility(decl_node: Node<'_>, source: &[u8]) -> Visibility {
    let mut cursor = decl_node.walk();
    for child in decl_node.children(&mut cursor) {
        if child.kind() == "modifiers" {
            let txt = node_text(child, source);
            for w in txt.split_whitespace() {
                match w {
                    "private" => {
                        return if has_enclosing_type(decl_node) {
                            Visibility::Owner
                        } else {
                            Visibility::File
                        };
                    }
                    "protected" => return Visibility::Owner,
                    "internal" => return Visibility::Unit,
                    "public" => return Visibility::Exported,
                    _ => {}
                }
            }
        }
    }
    Visibility::Exported
}

fn collect_kotlin_actual_decls(
    root: Node<'_>,
    source: &[u8],
    out: &mut std::collections::HashSet<u32>,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let mut c = node.walk();
        for ch in node.children(&mut c) {
            if ch.kind() == "modifiers"
                && node_text(ch, source)
                    .split_whitespace()
                    .any(|w| w == "actual")
            {
                out.insert(node.start_byte() as u32);
                break;
            }
        }
        let mut nc = node.walk();
        for ch in node.named_children(&mut nc) {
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

fn is_kt_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn recover_kotlin_constructor_newlines(source: &[u8]) -> Option<Vec<u8>> {
    let mut out: Option<Vec<u8>> = None;
    let n = source.len();
    let mut i = 0usize;
    let mut block_comment_depth = 0usize;
    let mut in_line_comment = false;
    let mut in_triple_str = false;
    let mut in_str = false;
    let mut in_char = false;

    while i < n {
        let b = source[i];
        if in_line_comment {
            if b == b'\n' {
                in_line_comment = false;
            }
            i += 1;
            continue;
        }
        if block_comment_depth > 0 {
            if i + 1 < n && b == b'/' && source[i + 1] == b'*' {
                block_comment_depth += 1;
                i += 2;
            } else if i + 1 < n && b == b'*' && source[i + 1] == b'/' {
                block_comment_depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_triple_str {
            if source[i..].starts_with(b"\"\"\"") {
                in_triple_str = false;
                i += 3;
            } else {
                i += 1;
            }
            continue;
        }
        if in_str {
            if b == b'\\' && i + 1 < n {
                i += 2;
            } else if b == b'"' {
                in_str = false;
                i += 1;
            } else {
                i += 1;
            }
            continue;
        }
        if in_char {
            if b == b'\\' && i + 1 < n {
                i += 2;
            } else if b == b'\'' {
                in_char = false;
                i += 1;
            } else {
                i += 1;
            }
            continue;
        }

        if i + 1 < n && b == b'/' && source[i + 1] == b'/' {
            in_line_comment = true;
            i += 2;
            continue;
        }
        if i + 1 < n && b == b'/' && source[i + 1] == b'*' {
            block_comment_depth = 1;
            i += 2;
            continue;
        }
        if source[i..].starts_with(b"\"\"\"") {
            in_triple_str = true;
            i += 3;
            continue;
        }
        if b == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        if b == b'\'' {
            in_char = true;
            i += 1;
            continue;
        }

        if b == b'\n' {
            let line_end = if i > 0 && source[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            if preceded_by_class_header(source, line_end)
                && followed_by_vis_constructor(source, i + 1)
            {
                let buf = out.get_or_insert_with(|| source.to_vec());
                buf[i] = b' ';
                if line_end < i {
                    buf[line_end] = b' ';
                }
            }
        }
        i += 1;
    }

    out
}

fn preceded_by_class_header(source: &[u8], mut pos: usize) -> bool {
    while pos > 0 && matches!(source[pos - 1], b' ' | b'\t') {
        pos -= 1;
    }
    if pos == 0 {
        return false;
    }
    // Optional generic type parameter list `<...>`
    if source[pos - 1] == b'>' {
        let mut depth = 1usize;
        pos -= 1;
        while pos > 0 && depth > 0 {
            pos -= 1;
            match source[pos] {
                b'>' => depth += 1,
                b'<' => depth -= 1,
                _ => {}
            }
        }
        if depth != 0 {
            return false;
        }
        while pos > 0 && matches!(source[pos - 1], b' ' | b'\t') {
            pos -= 1;
        }
    }
    // Class identifier (possibly backtick-escaped)
    if pos == 0 {
        return false;
    }
    if source[pos - 1] == b'`' {
        pos -= 1;
        while pos > 0 && source[pos - 1] != b'`' && source[pos - 1] != b'\n' {
            pos -= 1;
        }
        if pos == 0 || source[pos - 1] != b'`' {
            return false;
        }
        pos -= 1;
    } else {
        let end = pos;
        while pos > 0 && is_kt_ident_byte(source[pos - 1]) {
            pos -= 1;
        }
        if pos == end {
            return false;
        }
    }
    let mut saw_ws = false;
    while pos > 0 && matches!(source[pos - 1], b' ' | b'\t') {
        saw_ws = true;
        pos -= 1;
    }
    if !saw_ws || pos < 5 || &source[pos - 5..pos] != b"class" {
        return false;
    }
    let kw_start = pos - 5;
    kw_start == 0 || !is_kt_ident_byte(source[kw_start - 1])
}

fn followed_by_vis_constructor(source: &[u8], mut pos: usize) -> bool {
    let n = source.len();
    loop {
        while pos < n && matches!(source[pos], b' ' | b'\t') {
            pos += 1;
        }
        let start = pos;
        while pos < n && is_kt_ident_byte(source[pos]) {
            pos += 1;
        }
        if pos == start {
            return false;
        }
        let word = &source[start..pos];
        if word == b"constructor" {
            let mut after = pos;
            while after < n && matches!(source[after], b' ' | b'\t' | b'\r' | b'\n') {
                after += 1;
            }
            return after < n && source[after] == b'(';
        }
        if matches!(
            word,
            b"private" | b"internal" | b"protected" | b"public" | b"expect" | b"actual"
        ) {
            if pos >= n || !matches!(source[pos], b' ' | b'\t') {
                return false;
            }
            continue;
        }
        return false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kndo_model::RelationKind;
    use kndo_syntax::extract_file;

    fn extract_kt(path: &str, src: &str) -> FileIR {
        let lang = KotlinLanguage::new();
        extract_file(&lang, &ProjectPath::new(path), src.as_bytes()).expect("extract kotlin")
    }

    #[test]
    fn visibility_caps_nested_members_preserving_override_witness() {
        let ir = extract_kt(
            "src/main/kotlin/demo/Serializers.kt",
            r#"package demo

internal object IntArraySerializer {
    override fun serialize() {}
    fun helper() {}
}

private class TopPriv {
    fun exposedMember() {}
}

class PublicClass {
    private fun secret() {}
    fun openFn() {}
}
"#,
        );
        let sym = |name: &str| {
            ir.symbols
                .iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("missing symbol {name}"))
        };
        assert_eq!(sym("IntArraySerializer").visibility, Visibility::Unit);
        assert_eq!(sym("serialize").visibility, Visibility::Unit);
        assert!(
            sym("serialize")
                .markers
                .iter()
                .any(|m| m.name == "kotlin:override")
        );
        assert_eq!(sym("helper").visibility, Visibility::Unit);
        assert_eq!(sym("TopPriv").visibility, Visibility::File);
        assert_eq!(sym("exposedMember").visibility, Visibility::File);
        assert_eq!(sym("secret").visibility, Visibility::Owner);
        assert_eq!(sym("openFn").visibility, Visibility::Exported);
    }

    #[test]
    fn sealed_class_newline_before_private_constructor_and_enum_entry() {
        let src = r#"package com.squareup.moshi

public sealed class JsonReader {
    public class Options
    private constructor(
        internal val strings: Array<String>
    ) {
        public companion object {
            public fun of(vararg strings: String): Options = Options(arrayOf())
        }
    }

    public enum class Token {
        BEGIN_ARRAY,
        END_ARRAY
    }

    val raw = """
        multiline
    """
}
"#;
        let ir = extract_kt("moshi/JsonReader.kt", src);
        assert!(
            ir.unread.is_empty(),
            "expected 0 parse errors, got {:?}",
            ir.unread
        );
        for expected in [
            "JsonReader",
            "Options",
            "of",
            "Token",
            "BEGIN_ARRAY",
            "END_ARRAY",
        ] {
            assert!(
                ir.symbols.iter().any(|s| s.name == expected),
                "missing symbol {expected}"
            );
        }
        let raw_sym = ir.symbols.iter().find(|s| s.name == "raw").unwrap();
        assert_eq!(raw_sym.declared_type, Some(TypeExpr::builtin("String")));
    }

    #[test]
    fn secondary_constructor_after_member_is_not_corrupted() {
        let src = r#"package demo
class Foo {
    val x = 1
    constructor(y: Int) : this()
    fun ok() {}
}
"#;
        let lang = KotlinLanguage::new();
        assert!(lang.recover_parse_source(src.as_bytes()).is_none());
        let ir = extract_kt("src/main/kotlin/Foo.kt", src);
        assert!(ir.unread.is_empty(), "got unread: {:?}", ir.unread);
        assert!(ir.symbols.iter().any(|s| s.name == "ok"));
    }

    #[test]
    fn constructor_invocation_superclass_extracts_extends_relation() {
        let ir = extract_kt(
            "src/test/kotlin/demo/MySpec.kt",
            r#"package demo
class MySpec : FunSpec({
    test("works") {}
})
"#,
        );
        assert!(
            ir.relations.iter().any(|r| {
                r.kind == RelationKind::Extends
                    && ir.symbols[r.from.index()].name == "MySpec"
                    && r.target.name == "FunSpec"
            }),
            "expected MySpec extends FunSpec, got {:?}",
            ir.relations
        );
    }

    #[test]
    fn kmp_actual_markers_and_file_roles() {
        let lang = KotlinLanguage::new();
        assert_eq!(
            lang.file_role(&ProjectPath::new("build.gradle.kts"), b""),
            FileRole::Tooling
        );
        assert_eq!(
            lang.file_role(&ProjectPath::new("buildSrc/src/main/kotlin/Deps.kt"), b""),
            FileRole::Tooling
        );
        assert_eq!(
            lang.file_role(&ProjectPath::new("build-logic/conventions/Lib.kt"), b""),
            FileRole::Tooling
        );
        assert_eq!(
            lang.file_role(&ProjectPath::new("src/commonTest/kotlin/Foo.kt"), b""),
            FileRole::Test
        );
        assert_eq!(
            lang.file_role(&ProjectPath::new("src/jvmTest/kotlin/Bar.kt"), b""),
            FileRole::Test
        );
        assert_eq!(
            lang.file_role(&ProjectPath::new("testData/sample.kt"), b""),
            FileRole::Fixture
        );
        assert_eq!(
            lang.file_role(&ProjectPath::new("src/jmh/kotlin/Bench.kt"), b""),
            FileRole::Bench
        );
        assert_eq!(
            lang.file_role(&ProjectPath::new("examples/Main.kt"), b""),
            FileRole::Example
        );

        let prod_ir = extract_kt(
            "src/jvmMain/kotlin/demo/Actual.kt",
            r#"package demo
actual fun platformName(): String = "jvm"
actual class Platform {
    actual fun info(): String = "jvm"
}
"#,
        );
        let has_mk = |ir: &FileIR, name: &str, mk: &str| {
            ir.symbols
                .iter()
                .find(|s| s.name == name)
                .unwrap()
                .markers
                .iter()
                .any(|m| m.name == mk)
        };
        assert!(has_mk(&prod_ir, "platformName", "kotlin:actual-root"));
        assert!(has_mk(&prod_ir, "Platform", "kotlin:actual-root"));
        assert!(has_mk(&prod_ir, "info", "kotlin:actual"));

        let test_ir = extract_kt(
            "src/jvmTest/kotlin/demo/ActualTest.kt",
            "package demo\nactual fun testHelper() {}\n",
        );
        assert!(has_mk(&test_ir, "testHelper", "kotlin:actual-test"));
    }

    #[test]
    fn contracts_resolve_via_builtin_catalog_and_primary_ctor_private_val_is_owner() {
        let lang = KotlinLanguage::new();
        assert_eq!(lang.extractor_version(), 4);
        for ty in ["ContractBuilder", "InvocationKind"] {
            assert!(
                lang.is_builtin_type(ty),
                "expected `{ty}` in BuiltinCatalog types"
            );
        }
        for val in ["contract", "callsInPlace", "returnsNotNull"] {
            assert!(
                lang.is_builtin_value(val),
                "expected `{val}` in BuiltinCatalog values"
            );
        }

        let ir = extract_kt(
            "src/main/kotlin/demo/PubClass.kt",
            r#"package demo

private class PrivType

class PubClass(
    private val secret: PrivType,
    internal val internalProp: Int,
    val pubProp: Int,
)

enum class E(private val x: Int) {
    ONE(1);
    private fun hiddenFn() {}
}
"#,
        );
        let sym = |name: &str| {
            ir.symbols
                .iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("missing symbol {name}"))
        };
        assert_eq!(sym("PrivType").visibility, Visibility::File);
        assert_eq!(sym("secret").visibility, Visibility::Owner);
        assert_eq!(sym("internalProp").visibility, Visibility::Unit);
        assert_eq!(sym("pubProp").visibility, Visibility::Exported);
        assert_eq!(sym("x").visibility, Visibility::Owner);
        assert_eq!(sym("hiddenFn").visibility, Visibility::Owner);
    }
}
