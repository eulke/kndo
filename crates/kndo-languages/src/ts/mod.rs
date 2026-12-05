use kndo_model::{
    CallbackHintSource, CallbackParamHint, DeclIdx, FileIR, FileRole, Import, ImportBinding,
    ImportResolution, ImportShape, ImportTiming, LanguageSemantics, LivenessRule, Marker, Param,
    ProjectPath, Receiver, Relation, RelationKind, RuleEffect, RuleTrigger, Span, SymbolKind,
    TypeExpr, TypeExprKind, Visibility, VisibilityModel,
};
use kndo_syntax::extract::{node_span, node_text};
use kndo_syntax::{
    CompiledQueries, Language, LocalBindingSummary, QuerySetSource, ResolveContext, SyntaxProfile,
};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;
use tree_sitter::Node;

const TS_QUERIES: QuerySetSource = QuerySetSource {
    scopes: include_str!("scopes.scm"),
    symbols: include_str!("symbols.scm"),
    refs: include_str!("refs.scm"),
};

pub struct TypeScriptLanguage;

impl TypeScriptLanguage {
    pub fn new() -> Self {
        Self
    }

    fn is_tsx(path: &ProjectPath) -> bool {
        matches!(path.extension(), Some("tsx" | "jsx"))
    }
}

impl Default for TypeScriptLanguage {
    fn default() -> Self {
        Self::new()
    }
}

impl Language for TypeScriptLanguage {
    fn id(&self) -> &'static str {
        "typescript"
    }

    fn name(&self) -> &'static str {
        "TypeScript"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"]
    }

    fn comment(&self) -> Option<kndo_syntax::Comment> {
        Some(kndo_syntax::Comment {
            opens: "//",
            closes: None,
        })
    }

    fn grammar_for(&self, path: &ProjectPath) -> tree_sitter::Language {
        if Self::is_tsx(path) {
            tree_sitter_typescript::LANGUAGE_TSX.into()
        } else {
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
        }
    }

    fn queries_for(&self, path: &ProjectPath) -> &CompiledQueries {
        self.queries_for_grammar(path, &self.grammar_for(path))
    }

    fn fallback_grammar_for(
        &self,
        path: &ProjectPath,
        _source: &[u8],
        root: Node<'_>,
    ) -> Option<tree_sitter::Language> {
        if matches!(path.extension(), Some("js" | "mjs")) && root.has_error() {
            Some(tree_sitter_typescript::LANGUAGE_TSX.into())
        } else {
            None
        }
    }

    fn queries_for_grammar(
        &self,
        _path: &ProjectPath,
        grammar: &tree_sitter::Language,
    ) -> &CompiledQueries {
        static TS_QUERIES_CACHE: OnceLock<CompiledQueries> = OnceLock::new();
        static TSX_QUERIES_CACHE: OnceLock<CompiledQueries> = OnceLock::new();
        let tsx_grammar: tree_sitter::Language = tree_sitter_typescript::LANGUAGE_TSX.into();
        if *grammar == tsx_grammar {
            TSX_QUERIES_CACHE.get_or_init(|| {
                CompiledQueries::compile(&tsx_grammar, TS_QUERIES).expect(
                    "built-in TSX .scm queries must match tree-sitter-typescript TSX grammar",
                )
            })
        } else {
            let ts_grammar: tree_sitter::Language =
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into();
            TS_QUERIES_CACHE.get_or_init(|| {
                CompiledQueries::compile(&ts_grammar, TS_QUERIES)
                    .expect("built-in TS .scm queries must match tree-sitter-typescript TS grammar")
            })
        }
    }

    fn query_source_hash(&self, _path: &ProjectPath) -> [u8; 32] {
        TS_QUERIES.source_hash()
    }

    fn semantics(&self) -> LanguageSemantics {
        LanguageSemantics {
            ecosystem: Some("js"),
            visibility_model: VisibilityModel::ExplicitExport,
            visibility_ladder: &[Visibility::Owner, Visibility::File, Visibility::Exported],
            has_load_time_cycles: true,
            contract_type_members_are_surface: true,
            namespace_is_value: true,
            strict_signature_visibility: true,
            ..LanguageSemantics::default()
        }
    }

    fn syntax_profile(&self) -> SyntaxProfile {
        SyntaxProfile {
            ident_kinds: &[
                "identifier",
                "type_identifier",
                "property_identifier",
                "shorthand_property_identifier",
            ],
            unwrap_expr_kinds: &[
                "parenthesized_expression",
                "non_null_expression",
                "await_expression",
            ],
            type_receiver_kinds: &["type_identifier", "nested_type_identifier", "generic_type"],
            pruned_ref_kinds: &["jsx_closing_element"],
            self_keywords: &["this"],
            super_keywords: &["super"],
            blank_idents: &[],
            non_ref_fields: &[],
            branch_kinds: &[
                "if_statement",
                "for_statement",
                "for_in_statement",
                "while_statement",
                "do_statement",
                "switch_case",
                "catch_clause",
                "ternary_expression",
            ],
            branch_operators: &["&&", "||", "??"],
            path_member_kinds: &["nested_type_identifier", "nested_identifier"],
            unwrap_container_expr_kinds: &[],
        }
    }

    fn file_role(&self, path: &ProjectPath, source: &[u8]) -> FileRole {
        if is_generated_or_minified_js(path, source) {
            return FileRole::Generated;
        }
        let s = path.as_str();
        let has_seg = |seg: &str| s.starts_with(seg) || s.contains(&format!("/{seg}"));
        for seg in [
            "__fixtures__/",
            "__testfixtures__/",
            "fixtures/",
            "test/data/",
            "testdata/",
            "testData/",
        ] {
            if has_seg(seg) {
                return FileRole::Fixture;
            }
        }
        for seg in ["__tests__/", "test/", "tests/", "integration/"] {
            if has_seg(seg) {
                return FileRole::Test;
            }
        }
        if s.contains(".test.")
            || s.contains(".spec.")
            || s.contains(".test-d.")
            || s.contains(".spec-d.")
        {
            return FileRole::Test;
        }
        for seg in ["bench/", "benchmarks/"] {
            if has_seg(seg) {
                return FileRole::Bench;
            }
        }
        for seg in ["examples/", "example/", "playground/", "templates/"] {
            if has_seg(seg) {
                return FileRole::Example;
            }
        }
        if s.split('/').any(|seg| seg.starts_with("template-")) {
            return FileRole::Example;
        }
        for seg in ["codemod/", "codemods/"] {
            if has_seg(seg) {
                return FileRole::Tooling;
            }
        }
        if has_seg("docs/") && !s.starts_with("src/") && !s.contains("/src/") {
            return FileRole::Docs;
        }
        FileRole::Production
    }

    fn recover_parse_source(&self, source: &[u8]) -> Option<Vec<u8>> {
        recover_ts_syntax(source)
    }

    fn needs_syntax_recovery(&self, source: &[u8]) -> bool {
        source.windows(6).any(|w| w == b"using ")
    }

    fn index_target_expr<'a>(&self, node: Node<'a>) -> Option<Node<'a>> {
        (node.kind() == "subscript_expression")
            .then(|| node.child_by_field_name("object"))
            .flatten()
    }

    fn extractor_version(&self) -> u32 {
        21
    }

    fn binding_type_hint(
        &self,
        role: FileRole,
        bind_node: Node<'_>,
        name: &str,
        _source: &[u8],
    ) -> Option<TypeExpr> {
        if role.is_test() && name == "assert" && is_ts_call_arg_callback_param(bind_node) {
            return Some(TypeExpr::builtin("object"));
        }
        None
    }

    fn built_in_rules(&self) -> Vec<LivenessRule> {
        vec![
            LivenessRule {
                id: SmolStr::new_static("ts:ambient-augmentation"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("ts:ambient-augmentation")),
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("ts:ambient-root"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("ts:ambient-root")),
                effect: RuleEffect::ProductionRoot,
                roles: Vec::new(),
            },
        ]
    }

    fn collect_callback_hints(
        &self,
        root: Node<'_>,
        source: &[u8],
        bindings: &[LocalBindingSummary],
    ) -> Vec<CallbackParamHint> {
        collect_ts_callback_hints(root, source, bindings)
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
                    leading_wrapper_keywords: &["export"],
                },
            ),
            kndo_model::Check::InternalOnly => {
                // Only strip plain `export ` (never `export default` which alters import shape).
                let src = std::str::from_utf8(req.source).ok()?;
                let decl_start = req.symbol.span.start as usize;
                let line_start = src[..decl_start].rfind('\n').map_or(0, |i| i + 1);
                let header = &src
                    [line_start..req.symbol.name_span.start.max(req.symbol.span.start) as usize];
                if find_whole_token(header, "default").is_some() {
                    return None;
                }
                propose_replace_header_keyword(
                    req,
                    &["export"],
                    "",
                    format!("remove unnecessary `export` from `{}`", req.symbol.name),
                    kndo_model::FixSafety::Safe,
                )
            }
            kndo_model::Check::PrivateTypeLeak => propose_promote_visibility(req, &[], "export "),
            _ => None,
        }
    }

    fn propose_import_type_fix(
        &self,
        req: &kndo_syntax::ImportFixRequest<'_>,
    ) -> Option<kndo_model::Fix> {
        let src = std::str::from_utf8(req.source).ok()?;
        let start = req.import.span.start as usize;
        let end = req.import.span.end as usize;
        if start >= end
            || end > src.len()
            || !src.is_char_boundary(start)
            || !src.is_char_boundary(end)
        {
            return None;
        }
        let stmt = &src[start..end];
        let rest = stmt.strip_prefix("import ")?.trim_start();
        if rest.starts_with("type ")
            || rest.starts_with("type{")
            || rest.starts_with('\'')
            || rest.starts_with('"')
        {
            return None;
        }
        // `import type Default, { Named }` is invalid TypeScript syntax — skip mixed default+named.
        if !rest.starts_with('{') && !rest.starts_with('*') && rest.contains('{') {
            return None;
        }
        let insert_at = (start + "import ".len()) as u32;
        Some(kndo_model::Fix {
            finding_id: req.finding.id.clone(),
            check: req.finding.check,
            title: format!(
                "convert `{}` import to `import type` to break load-time cycle",
                req.import.specifier
            ),
            safety: kndo_model::FixSafety::Safe,
            ops: vec![kndo_model::FileOp::Edit(kndo_model::TextEdit {
                path: req.path.clone(),
                span: kndo_model::Span::new(insert_at, insert_at),
                replacement: "type ".to_string(),
            })],
        })
    }

    fn transparent_member_wrappers(&self) -> &'static [&'static str] {
        &[
            "then",
            "catch",
            "finally",
            "slice",
            "trim",
            "trimStart",
            "trimEnd",
            "replace",
            "replaceAll",
            "toLowerCase",
            "toUpperCase",
            "filter",
            "concat",
            "reverse",
            "sort",
        ]
    }

    fn is_universal_member(&self, name: &str) -> bool {
        crate::builtins::ts().has_universal_member(name)
    }

    fn is_non_ref_node(&self, node: Node<'_>, source: &[u8]) -> bool {
        // Lowercase JSX tags (`<div>`, `<a>`, `<svg>`) are intrinsic DOM/SVG elements,
        // never JS/TS symbol references; uppercase tags (`<MyComponent>`) are kept!
        if let Some(parent) = node.parent()
            && matches!(
                parent.kind(),
                "jsx_opening_element" | "jsx_self_closing_element"
            )
            && parent
                .child_by_field_name("name")
                .is_some_and(|n| n.id() == node.id())
        {
            return node_text(node, source)
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_lowercase);
        }
        // Ignore CommonJS export LHS targets (`exports.foo = ...`, `module.exports.foo = ...`,
        // `module.exports = ...`), CJS object-literal export bindings (`module.exports = { greet }`),
        // and top-level object-member definition LHS (`req.get = ...`, `Cls.prototype.bar = ...`)
        // so export/member definitions never emit spurious self-reads.
        if is_cjs_export_lhs_node(node, source)
            || is_cjs_export_rhs_obj_ident(node, source)
            || is_top_obj_member_lhs_node(node, source)
            || is_this_field_def_lhs_node(node, source)
        {
            return true;
        }
        false
    }

    fn is_non_symbol_node(&self, decl_node: Node<'_>, source: &[u8]) -> bool {
        if decl_node.kind() == "variable_declarator" {
            return decl_node
                .child_by_field_name("value")
                .is_some_and(|v| is_require_expr(v, source));
        }
        if decl_node.kind() == "assignment_expression" {
            let Some(left) = decl_node.child_by_field_name("left") else {
                return true;
            };
            if cjs_export_member_name(left, source).is_some() {
                if let Some(right) = decl_node.child_by_field_name("right")
                    && (is_require_expr(right, source)
                        || matches!(right.kind(), "identifier" | "member_expression"))
                {
                    return true;
                }
                return false;
            }
            if let Some(obj_name) = obj_member_assign_owner(left, source) {
                return !program_has_top_symbol_decl(decl_node, source, &obj_name);
            }
            if is_this_member_assign(left) {
                return !should_extract_this_field(decl_node, left, source);
            }
            return true;
        }
        if decl_node.kind() == "method_definition" {
            let Some(parent) = decl_node.parent() else {
                return true;
            };
            if parent.kind() == "class_body" {
                return false;
            }
            if parent.kind() == "object" {
                // Only extract methods on named CJS exported objects (`const cli = { m() {} }; module.exports = cli;`)
                // which have an enclosing Constant owner; anonymous `module.exports = { create() {} }` /
                // `export default { create() {} }` object literals stay unextracted so nested helpers inherit file reachability.
                return !is_cjs_exported_obj_var_decl(parent, source);
            }
            return true;
        }
        if !matches!(decl_node.kind(), "property_signature" | "method_signature") {
            return false;
        }
        let Some(parent) = decl_node.parent() else {
            return false;
        };
        if parent.kind() == "interface_body" {
            return false;
        }
        if parent.kind() != "object_type" {
            return true;
        }
        let mut cur = parent.parent();
        while let Some(n) = cur {
            match n.kind() {
                "type_alias_declaration" => return false,
                "parenthesized_type" | "readonly_type" | "intersection_type" | "union_type" => {
                    cur = n.parent()
                }
                _ => return true,
            }
        }
        true
    }

    fn is_builtin_type(&self, name: &str) -> bool {
        crate::builtins::ts().has_type(name)
    }

    fn is_builtin_value(&self, name: &str) -> bool {
        crate::builtins::ts().has_value(name)
    }

    fn is_stdlib(&self, specifier: &str) -> bool {
        crate::builtins::ts().has_stdlib(specifier)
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
        // Check class member accessibility modifiers (`private`, `protected`, `public`).
        let mut cursor = decl_node.walk();
        for child in decl_node.children(&mut cursor) {
            if child.kind() == "accessibility_modifier" {
                match node_text(child, source) {
                    "private" => return Visibility::Owner,
                    "protected" => return Visibility::Owner,
                    "public" => return Visibility::Exported,
                    _ => {}
                }
            }
        }
        // Class / interface / enum members default to public (capped by their owner type in engine).
        if matches!(
            decl_node.kind(),
            "method_definition"
                | "method_signature"
                | "abstract_method_signature"
                | "public_field_definition"
                | "property_signature"
                | "enum_assignment"
                | "assignment_expression"
        ) || (decl_node.kind() == "property_identifier"
            && decl_node.parent().is_some_and(|p| p.kind() == "enum_body"))
        {
            return Visibility::Exported;
        }
        // Top-level or namespace-exported / ambient declaration?
        let mut cur = decl_node.parent();
        let mut saw_export = false;
        for _ in 0..64 {
            let Some(p) = cur else {
                break;
            };
            match p.kind() {
                "ambient_declaration" => return Visibility::Exported,
                "export_statement" => {
                    saw_export = true;
                    cur = p.parent();
                }
                "lexical_declaration" | "variable_declaration" => cur = p.parent(),
                "expression_statement" => {
                    if p.named_child(0)
                        .is_some_and(|ch| matches!(ch.kind(), "internal_module" | "module"))
                    {
                        cur = p.parent();
                    } else {
                        break;
                    }
                }
                "statement_block" => {
                    if p.parent().is_some_and(|gp| {
                        matches!(
                            gp.kind(),
                            "internal_module" | "module" | "ambient_declaration"
                        )
                    }) {
                        cur = p.parent();
                    } else {
                        break;
                    }
                }
                "internal_module" | "module" => {
                    saw_export = false;
                    cur = p.parent();
                }
                "program" => {
                    return if saw_export {
                        Visibility::Exported
                    } else {
                        Visibility::File
                    };
                }
                _ => break,
            }
        }
        Visibility::File
    }

    fn parse_type_expr(&self, node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
        parse_ts_type(node, source)
    }

    fn expr_type_hint(&self, mut node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
        while node.kind() == "parenthesized_expression" {
            node = node.named_child(0)?;
        }
        match node.kind() {
            "new_expression" => node
                .child_by_field_name("constructor")
                .and_then(|c| parse_ts_expr_type_name(c, source)),
            "as_expression" | "satisfies_expression" => node
                .named_child(1)
                .and_then(|t| {
                    parse_ts_type(t, source).or_else(|| {
                        (t.kind() == "object_type").then(|| TypeExpr::builtin("object"))
                    })
                })
                .or_else(|| {
                    node.named_child(0)
                        .and_then(|inner| self.expr_type_hint(inner, source))
                }),
            "string" | "template_string" => Some(TypeExpr::named("string")),
            "number" => Some(TypeExpr::named("number")),
            "true" | "false" => Some(TypeExpr::named("boolean")),
            "regex" => Some(TypeExpr::named("RegExp")),
            "meta_property" => Some(TypeExpr::named("ImportMeta")),
            "array" => Some(TypeExpr {
                name: SmolStr::new_static("Array"),
                qualifier: None,
                args: Vec::new(),
                kind: TypeExprKind::Array,
            }),
            "arrow_function" | "function_expression" | "generator_function" => Some(TypeExpr {
                name: SmolStr::new_static("Function"),
                qualifier: None,
                args: Vec::new(),
                kind: TypeExprKind::Function,
            }),
            "call_expression" => {
                // Dynamic `import('pkg')` for stdlib or external npm packages yields an external namespace object.
                let func = node.child_by_field_name("function")?;
                if func.kind() == "import"
                    && let Some(args) = node.child_by_field_name("arguments")
                    && let Some(arg0) = args.named_child(0)
                    && arg0.kind() == "string"
                {
                    let spec = unquote(node_text(arg0, source));
                    if !spec.is_empty()
                        && !spec.starts_with('.')
                        && !spec.starts_with('/')
                        && !spec.starts_with('#')
                    {
                        return Some(TypeExpr::builtin("object"));
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn extract_imports(&self, root: Node<'_>, source: &[u8]) -> Vec<Import> {
        let mut require_aliases: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        collect_require_aliases(root, source, &mut require_aliases);
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            match node.kind() {
                "import_statement" => {
                    if let Some(imp) = parse_import_statement(node, source) {
                        out.push(imp);
                    }
                    continue;
                }
                "export_statement" => {
                    if let Some(imp) = parse_reexport_statement(node, source) {
                        out.push(imp);
                        continue;
                    }
                }
                "call_expression" => {
                    if let Some(imp) =
                        parse_dynamic_import_or_require(node, source, &require_aliases)
                    {
                        out.push(imp);
                    }
                }
                _ => {}
            }
            let mut c = node.walk();
            let children: Vec<Node<'_>> = node.named_children(&mut c).collect();
            for ch in children.into_iter().rev() {
                stack.push(ch);
            }
        }
        out
    }

    fn resolve_import(
        &self,
        specifier: &str,
        from_file: &ProjectPath,
        ctx: &ResolveContext<'_>,
    ) -> ImportResolution {
        // 1. Relative import (`./foo`, `../bar`, or dynamic dir prefix `./locale/`)
        if specifier.starts_with('.') {
            // Strip Vite/bundler query suffixes like `?raw`, `?url`, `?worker`.
            let clean_spec = specifier.split('?').next().unwrap_or(specifier);
            let base_dir = ProjectPath::new(from_file.dir());
            if clean_spec.ends_with('/') {
                let cand_dir = base_dir.join(clean_spec.trim_end_matches('/'));
                let mut dir_hits = ctx.files_under_dir(cand_dir.as_str());
                if dir_hits.is_empty() {
                    let mut stripped = clean_spec.trim_end_matches('/');
                    while let Some(rest) = stripped
                        .strip_prefix("../")
                        .or_else(|| stripped.strip_prefix("./"))
                    {
                        stripped = rest;
                    }
                    if !stripped.is_empty() {
                        dir_hits = ctx.files_under_dir(&format!("src/{stripped}"));
                        if dir_hits.is_empty() {
                            dir_hits = ctx.files_under_dir(stripped);
                        }
                    }
                }
                if !dir_hits.is_empty() {
                    return ImportResolution::Files(SmallVec::from_vec(dir_hits));
                }
            }
            let candidate = base_dir.join(clean_spec);
            if let Some(fid) = probe_ts_file(&candidate, ctx) {
                let mut v = SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
            if ctx.file_exists(&candidate) {
                return ImportResolution::Asset;
            }
            // Check `.json` extensionless import (`import pkg from './foo'` -> `./foo.json`).
            let json_cand = ProjectPath::new(format!("{}.json", candidate.as_str()));
            if ctx.file_exists(&json_cand) {
                return ImportResolution::Asset;
            }
            return ImportResolution::Unresolved;
        }

        // 2. tsconfig.json / jsconfig.json / package.json#imports path aliases
        let clean_spec = specifier.split('?').next().unwrap_or(specifier);
        for alias in ctx.path_aliases {
            let matched = if let Some(prefix) = alias.prefix.strip_suffix('*') {
                clean_spec.strip_prefix(prefix)
            } else if clean_spec == alias.prefix.as_str() {
                Some("")
            } else {
                None
            };
            if let Some(rest) = matched {
                for target in &alias.targets {
                    let probe = if rest.is_empty() {
                        target.clone()
                    } else {
                        target.join(rest)
                    };
                    if let Some(fid) = probe_ts_file(&probe, ctx) {
                        let mut v = SmallVec::new();
                        v.push(fid);
                        return ImportResolution::Files(v);
                    }
                    if ctx.file_exists(&probe) {
                        return ImportResolution::Asset;
                    }
                }
            }
        }
        // Unresolved Node `#subpath` or bundler `virtual:` specifiers are not external npm deps.
        if clean_spec.starts_with('#') || clean_spec.starts_with("virtual:") {
            return ImportResolution::Stdlib;
        }

        // 3. Workspace package import (monorepo npm/pnpm package name)
        for unit in ctx.units {
            if unit.ecosystem != "js" {
                continue;
            }
            if specifier == unit.name.as_str() {
                for entry in &unit.entries {
                    if let Some(fid) = probe_ts_file(entry, ctx) {
                        let mut v = SmallVec::new();
                        v.push(fid);
                        return ImportResolution::Files(v);
                    }
                }
                // Fallback to `src/index` or `index` inside unit root.
                for fallback in ["src/index", "index"] {
                    if let Some(fid) = probe_ts_file(&unit.root_dir.join(fallback), ctx) {
                        let mut v = SmallVec::new();
                        v.push(fid);
                        return ImportResolution::Files(v);
                    }
                }
            } else if let Some(sub) = specifier
                .strip_prefix(unit.name.as_str())
                .and_then(|s| s.strip_prefix('/'))
            {
                if let Some(fid) = probe_ts_file(&unit.root_dir.join(sub), ctx) {
                    let mut v = SmallVec::new();
                    v.push(fid);
                    return ImportResolution::Files(v);
                }
                if let Some(fid) = probe_ts_file(&unit.root_dir.join(&format!("src/{sub}")), ctx) {
                    let mut v = SmallVec::new();
                    v.push(fid);
                    return ImportResolution::Files(v);
                }
            }
        }

        // 4. Node.js stdlib
        if self.is_stdlib(specifier) {
            return ImportResolution::Stdlib;
        }

        // 5. External npm package (normalize `@scope/pkg/sub` -> `@scope/pkg`, `pkg/sub` -> `pkg`)
        ImportResolution::ExternalPackage(SmolStr::new(npm_package_name(specifier)))
    }

    fn post_extract(&self, path: &ProjectPath, source: &[u8], root: Node<'_>, ir: &mut FileIR) {
        if !ir.role.is_generated() && is_generated_or_minified_js(path, source) {
            ir.role = FileRole::Generated;
        }
        // Handle `export { local }` and `export { local as alias }` clauses without `from`:
        // promote local top-level symbols to `Visibility::Exported` and record `exported_as` / `additional_exports`.
        let mut clause_exports: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut cursor = root.walk();
        for child in root.named_children(&mut cursor) {
            if child.kind() != "export_statement" || child.child_by_field_name("source").is_some() {
                continue;
            }
            let mut ec = child.walk();
            for sub in child.named_children(&mut ec) {
                if sub.kind() == "export_clause" {
                    let mut sc = sub.walk();
                    for spec in sub.named_children(&mut sc) {
                        if spec.kind() != "export_specifier" {
                            continue;
                        }
                        if let Some(name_node) = spec.child_by_field_name("name") {
                            let local = node_text(name_node, source).to_string();
                            let exported = spec
                                .child_by_field_name("alias")
                                .map(|a| node_text(a, source).to_string())
                                .unwrap_or_else(|| local.clone());
                            let list = clause_exports.entry(local).or_default();
                            if !list.contains(&exported) {
                                list.push(exported);
                            }
                        }
                    }
                }
            }
        }

        if !clause_exports.is_empty() {
            let mut local_sym_names: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for sym in &mut ir.symbols {
                if sym.owner.is_none() {
                    local_sym_names.insert(sym.name.to_string());
                    if let Some(exported_list) = clause_exports.get(sym.name.as_str()) {
                        let already_exported = sym.visibility == Visibility::Exported;
                        sym.visibility = Visibility::Exported;
                        let exports_own_name = already_exported
                            || exported_list.iter().any(|e| e == sym.name.as_str());
                        for exported in exported_list {
                            if exported == sym.name.as_str() {
                                continue;
                            }
                            if !exports_own_name && sym.exported_as.is_none() {
                                sym.exported_as = Some(SmolStr::new(exported));
                            } else {
                                let s = SmolStr::new(exported);
                                if !sym.additional_exports.contains(&s) {
                                    sym.additional_exports.push(s);
                                }
                            }
                        }
                    }
                }
            }
            // If an `export { local [as exported] }` clause re-exports an imported binding
            // (`import { Foo } from './foo'; export { Foo };` or `import * as z from './ext'; export { z, z as default }`),
            // emit synthetic `Reexport`s so barrel resolution and published-surface reachability see them.
            let mut synthesized_reexports = Vec::new();
            for (local, exported_list) in &clause_exports {
                if local_sym_names.contains(local.as_str()) {
                    continue;
                }
                for imp in &ir.imports {
                    match &imp.shape {
                        ImportShape::Bindings(bs) => {
                            if let Some(b) = bs.iter().find(|b| b.local == local.as_str()) {
                                for exported in exported_list {
                                    synthesized_reexports.push(Import {
                                        specifier: imp.specifier.clone(),
                                        shape: ImportShape::Reexport(vec![ImportBinding {
                                            imported: b.imported.clone(),
                                            local: SmolStr::new(exported),
                                            span: b.span,
                                        }]),
                                        timing: ImportTiming::TypeOnly,
                                        span: imp.span,
                                    });
                                }
                                break;
                            }
                        }
                        ImportShape::Namespace { local: ns_local }
                            if ns_local == local.as_str() =>
                        {
                            for exported in exported_list {
                                synthesized_reexports.push(Import {
                                    specifier: imp.specifier.clone(),
                                    shape: ImportShape::Reexport(vec![ImportBinding {
                                        imported: SmolStr::new_static("*"),
                                        local: SmolStr::new(exported),
                                        span: imp.span,
                                    }]),
                                    timing: imp.timing,
                                    span: imp.span,
                                });
                            }
                            break;
                        }
                        _ => {}
                    }
                }
            }
            ir.imports.extend(synthesized_reexports);
        }

        // Mark `export default function Foo` / `export default class Foo` and `export default ident;`
        // with `"default"` export visibility/alias.
        let mut cursor2 = root.walk();
        for child in root.named_children(&mut cursor2) {
            if child.kind() != "export_statement" {
                continue;
            }
            let has_default = {
                let mut wc = child.walk();
                child
                    .children(&mut wc)
                    .any(|n| !n.is_named() && node_text(n, source) == "default")
            };
            if !has_default {
                continue;
            }
            let sp = node_span(child);
            let mut matched_inline = false;
            for sym in &mut ir.symbols {
                if sym.owner.is_none() && sp.encloses(sym.name_span) {
                    sym.visibility = Visibility::Exported;
                    sym.exported_as = Some(SmolStr::new_static("default"));
                    matched_inline = true;
                }
            }
            if !matched_inline {
                let val_node = child
                    .child_by_field_name("value")
                    .or_else(|| child.named_child(0));
                if let Some(val) = val_node
                    && val.kind() == "identifier"
                {
                    let target_name = node_text(val, source).trim();
                    let mut matched_local = false;
                    for sym in &mut ir.symbols {
                        if sym.owner.is_none() && sym.name == target_name {
                            matched_local = true;
                            if sym.visibility == Visibility::Exported && sym.exported_as.is_none() {
                                let def = SmolStr::new_static("default");
                                if !sym.additional_exports.contains(&def) {
                                    sym.additional_exports.push(def);
                                }
                            } else {
                                sym.visibility = Visibility::Exported;
                                sym.exported_as = Some(SmolStr::new_static("default"));
                            }
                        }
                    }
                    if !matched_local {
                        let mut synthesized = None;
                        for imp in &ir.imports {
                            match &imp.shape {
                                ImportShape::Bindings(bs) => {
                                    if let Some(b) = bs.iter().find(|b| b.local == target_name) {
                                        synthesized = Some(Import {
                                            specifier: imp.specifier.clone(),
                                            shape: ImportShape::Reexport(vec![ImportBinding {
                                                imported: b.imported.clone(),
                                                local: SmolStr::new_static("default"),
                                                span: node_span(val),
                                            }]),
                                            timing: imp.timing,
                                            span: sp,
                                        });
                                        break;
                                    }
                                }
                                ImportShape::Namespace { local } if local == target_name => {
                                    synthesized = Some(Import {
                                        specifier: imp.specifier.clone(),
                                        shape: ImportShape::Reexport(vec![ImportBinding {
                                            imported: SmolStr::new_static("*"),
                                            local: SmolStr::new_static("default"),
                                            span: node_span(val),
                                        }]),
                                        timing: imp.timing,
                                        span: sp,
                                    });
                                    break;
                                }
                                _ => {}
                            }
                        }
                        if let Some(reexp) = synthesized {
                            ir.imports.push(reexp);
                        }
                    }
                }
            }
        }

        // Tag declarations inside string-named `declare module "..."` / `declare global`
        // and non-test `.d.ts` declaration files.
        tag_ambient_module_augmentations(path, source, root, ir);

        // Extract callable params & return types through higher-order function wrappers (`wrapper((...) => ...)`).
        extract_hof_callable_wrappers(source, root, ir);

        // Extract leading `/** ... @deprecated ... */` JSDoc markers onto symbols.
        extract_jsdoc_deprecated_markers(source, root, ir);

        // Handle CommonJS `module.exports = X`, `exports = module.exports = X`,
        // `var app = exports = module.exports = {}`, `exports.foo = X`, `module.exports.foo = X`.
        apply_cjs_exports(source, root, ir);

        // Resolve intra-file `exports.<sym>` references (`exports.normalizeType`) to local targets.
        let mut cjs_top_syms: BTreeMap<SmolStr, DeclIdx> = BTreeMap::new();
        for (i, sym) in ir.symbols.iter().enumerate() {
            if sym.owner.is_none() && sym.owner_type.is_none() {
                cjs_top_syms
                    .entry(sym.name.clone())
                    .or_insert(DeclIdx(i as u32));
                if let Some(alias) = &sym.exported_as {
                    cjs_top_syms
                        .entry(alias.clone())
                        .or_insert(DeclIdx(i as u32));
                }
            }
        }
        if !cjs_top_syms.is_empty() {
            for r in &mut ir.references {
                if let Receiver::Unbound(q) = &r.receiver
                    && q == "exports"
                    && let Some(&target) = cjs_top_syms.get(&r.name)
                {
                    r.receiver = Receiver::None;
                    r.local_target = Some(target);
                }
            }
        }

        // Reclassify JS/TS `constructor` methods as `SymbolKind::Constructor` and
        // top-level arrow function constants as `SymbolKind::Function`.
        // Also ensure `type_alias_declaration` symbols whose RHS did not parse into a named
        // `TypeExpr` (e.g. `type Obj = { ... }`, `type Empty = {}`, mapped/conditional types)
        // still carry `Some(TypeExpr::unknown())` so `is_contract_type` treats them as contracts
        // without falsely resolving inline object types as `Builtin("object")`.
        let needs_type_alias_mark = ir
            .symbols
            .iter()
            .any(|s| s.kind == SymbolKind::Type && s.declared_type.is_none());
        let type_alias_spans: std::collections::HashSet<kndo_model::Span> = if needs_type_alias_mark
        {
            let mut spans = std::collections::HashSet::new();
            let mut stack = vec![root];
            while let Some(node) = stack.pop() {
                if node.kind() == "type_alias_declaration" {
                    spans.insert(node_span(node));
                }
                let mut c = node.walk();
                for ch in node.named_children(&mut c) {
                    stack.push(ch);
                }
            }
            spans
        } else {
            std::collections::HashSet::new()
        };

        for sym in &mut ir.symbols {
            if sym.kind == SymbolKind::Method && sym.name == "constructor" {
                sym.kind = SymbolKind::Constructor;
            } else if sym.kind == SymbolKind::Constant
                && let Some(ty) = &sym.declared_type
                && ty.kind == TypeExprKind::Function
            {
                sym.kind = SymbolKind::Function;
            } else if sym.kind == SymbolKind::Type
                && sym.declared_type.is_none()
                && type_alias_spans.contains(&sym.span)
            {
                sym.declared_type = Some(TypeExpr::unknown());
            }
        }

        // Link top-level JS object/prototype member assignments (`req.get = ...`, `res.status = ...`,
        // `Router.prototype.use = ...`) to their owner object and emit `Object.create(...)` +
        // union/intersection type-alias heritage relations.
        apply_js_object_members_and_type_aliases(source, root, ir);

        // In JS/TS test files, non-class `function() { this.x = ... }` callbacks passed to
        // test-runner calls (`describe`, `it`, `beforeEach`, `QUnit.test`, etc.) bind `this` to
        // the runner's external context object.
        if ir.role.is_test()
            && ir
                .references
                .iter()
                .any(|r| matches!(r.receiver, Receiver::SelfType(None)))
        {
            apply_test_callback_this_context(root, ir);
        }

        enclose_decorator_refs(root, ir);
    }
}

fn parse_ts_type(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    match node.kind() {
        "predefined_type" => Some(TypeExpr::builtin(node_text(node, source))),
        "type_identifier" | "identifier" => Some(TypeExpr::named(node_text(node, source))),
        "nested_type_identifier" => {
            let module = node.child_by_field_name("module")?;
            let name = node.child_by_field_name("name")?;
            Some(TypeExpr::qualified(
                node_text(module, source),
                node_text(name, source),
            ))
        }
        "generic_type" => {
            let mut base = node
                .child_by_field_name("name")
                .and_then(|n| parse_ts_type(n, source))?;
            if let Some(args) = node.child_by_field_name("type_arguments") {
                let mut c = args.walk();
                for arg in args.named_children(&mut c) {
                    if let Some(t) = parse_ts_type(arg, source) {
                        base.args.push(t);
                    }
                }
            }
            // Unwrap `Promise<T>` at the TS language layer so `await fn().bar` resolves `T`.
            if base.name == "Promise"
                && let Some(inner) = base.args.first().cloned()
            {
                return Some(inner);
            }
            Some(base)
        }
        "array_type" => {
            let elem = node.named_child(0)?;
            let mut inner = parse_ts_type(elem, source)?;
            inner.kind = TypeExprKind::Array;
            Some(inner)
        }
        "union_type" => {
            // `User | null | undefined` -> pick the first non-nullish type!
            let mut c = node.walk();
            for child in node.named_children(&mut c) {
                if let Some(t) = parse_ts_type(child, source)
                    && !matches!(t.name.as_str(), "null" | "undefined" | "void")
                {
                    return Some(t);
                }
            }
            None
        }
        "parenthesized_type" | "readonly_type" => {
            node.named_child(0).and_then(|n| parse_ts_type(n, source))
        }
        "intersection_type" => {
            let mut members = Vec::new();
            let mut c = node.walk();
            for child in node.named_children(&mut c) {
                if let Some(t) = parse_ts_type(child, source) {
                    members.push(t);
                }
            }
            if members.len() == 1 {
                members.into_iter().next()
            } else if !members.is_empty() {
                Some(TypeExpr {
                    name: SmolStr::new_static(""),
                    qualifier: None,
                    args: members,
                    kind: TypeExprKind::Intersection,
                })
            } else {
                None
            }
        }
        "conditional_type" => {
            let is_trivial =
                |t: &TypeExpr| matches!(t.name.as_str(), "never" | "null" | "undefined" | "void");
            let cons = node
                .child_by_field_name("consequence")
                .and_then(|n| parse_ts_type(n, source));
            let alt = node
                .child_by_field_name("alternative")
                .and_then(|n| parse_ts_type(n, source));
            match (cons, alt) {
                (Some(c), Some(a)) => {
                    if is_trivial(&c) && !is_trivial(&a) {
                        Some(a)
                    } else {
                        Some(c)
                    }
                }
                (c, a) => c.or(a),
            }
        }
        "type_query" | "index_type_query" | "lookup_type" => node
            .named_child(0)
            .and_then(|n| parse_ts_type_or_expr(n, source)),
        "object_type" => parse_ts_mapped_object_type(node, source),
        "function_type" => parse_ts_function_type(node, source),
        _ => None,
    }
}

fn parse_ts_expr_type_name(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    match node.kind() {
        "identifier" | "type_identifier" => Some(TypeExpr::named(node_text(node, source))),
        "member_expression" => {
            let obj = node.child_by_field_name("object")?;
            let prop = node.child_by_field_name("property")?;
            Some(TypeExpr::qualified(
                node_text(obj, source),
                node_text(prop, source),
            ))
        }
        "nested_identifier" => {
            let obj = node.named_child(0)?;
            let prop = node.named_child(1)?;
            Some(TypeExpr::qualified(
                node_text(obj, source),
                node_text(prop, source),
            ))
        }
        _ => None,
    }
}

fn parse_import_statement(node: Node<'_>, source: &[u8]) -> Option<Import> {
    let src_node = node.child_by_field_name("source")?;
    let spec = unquote(node_text(src_node, source));
    if spec.is_empty() {
        return None;
    }
    let is_type_only = node_text(node, source)
        .trim_start()
        .starts_with("import type ");
    let timing = if is_type_only {
        ImportTiming::TypeOnly
    } else {
        ImportTiming::Load
    };

    let mut bindings = Vec::new();
    let mut ns_local: Option<SmolStr> = None;

    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() != "import_clause" {
            continue;
        }
        let mut ic = child.walk();
        for part in child.named_children(&mut ic) {
            match part.kind() {
                "identifier" => {
                    bindings.push(ImportBinding {
                        imported: SmolStr::new_static("default"),
                        local: SmolStr::new(node_text(part, source)),
                        span: node_span(part),
                    });
                }
                "namespace_import" => {
                    let mut nc = part.walk();
                    for n in part.named_children(&mut nc) {
                        if n.kind() == "identifier" {
                            ns_local = Some(SmolStr::new(node_text(n, source)));
                        }
                    }
                }
                "named_imports" => {
                    let mut nc = part.walk();
                    for spec_node in part.named_children(&mut nc) {
                        if spec_node.kind() != "import_specifier" {
                            continue;
                        }
                        if let Some(name_node) = spec_node.child_by_field_name("name") {
                            let imported = SmolStr::new(node_text(name_node, source));
                            let (local, span) =
                                if let Some(alias) = spec_node.child_by_field_name("alias") {
                                    (SmolStr::new(node_text(alias, source)), node_span(alias))
                                } else {
                                    (imported.clone(), node_span(name_node))
                                };
                            bindings.push(ImportBinding {
                                imported,
                                local,
                                span,
                            });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let shape = if let Some(local) = ns_local {
        ImportShape::Namespace { local }
    } else if !bindings.is_empty() {
        ImportShape::Bindings(bindings)
    } else {
        ImportShape::SideEffect
    };

    Some(Import {
        specifier: SmolStr::new(spec),
        shape,
        timing,
        span: node_span(node),
    })
}

fn parse_reexport_statement(node: Node<'_>, source: &[u8]) -> Option<Import> {
    let src_node = node.child_by_field_name("source")?;
    let spec = unquote(node_text(src_node, source));
    if spec.is_empty() {
        return None;
    }
    let is_type_only = node_text(node, source)
        .trim_start()
        .starts_with("export type ");
    let timing = if is_type_only {
        ImportTiming::TypeOnly
    } else {
        ImportTiming::Load
    };

    let mut bindings = Vec::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "export_clause" => {
                let mut sc = child.walk();
                for spec_node in child.named_children(&mut sc) {
                    if spec_node.kind() != "export_specifier" {
                        continue;
                    }
                    if let Some(name_node) = spec_node.child_by_field_name("name") {
                        let imported = SmolStr::new(node_text(name_node, source));
                        let (local, span) =
                            if let Some(alias) = spec_node.child_by_field_name("alias") {
                                (SmolStr::new(node_text(alias, source)), node_span(alias))
                            } else {
                                (imported.clone(), node_span(name_node))
                            };
                        bindings.push(ImportBinding {
                            imported,
                            local,
                            span,
                        });
                    }
                }
            }
            "namespace_export" => {
                // `export * as util from './util.js'` binds namespace re-export `util`.
                let mut nc = child.walk();
                for n in child.named_children(&mut nc) {
                    if matches!(n.kind(), "identifier" | "string") {
                        let alias = unquote(node_text(n, source));
                        if !alias.is_empty() {
                            bindings.push(ImportBinding {
                                imported: SmolStr::new_static("*"),
                                local: SmolStr::new(alias),
                                span: node_span(n),
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let shape = if bindings.is_empty() {
        ImportShape::ReexportAll
    } else {
        ImportShape::Reexport(bindings)
    };

    Some(Import {
        specifier: SmolStr::new(spec),
        shape,
        timing,
        span: node_span(node),
    })
}

fn collect_require_aliases(
    root: Node<'_>,
    source: &[u8],
    out: &mut std::collections::HashSet<String>,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "variable_declarator"
            && let (Some(name), Some(val)) = (
                node.child_by_field_name("name"),
                node.child_by_field_name("value"),
            )
            && name.kind() == "identifier"
            && val.kind() == "identifier"
            && node_text(val, source).trim() == "require"
        {
            out.insert(node_text(name, source).trim().to_string());
        } else if node.kind() == "assignment_expression"
            && let (Some(left), Some(right)) = (
                node.child_by_field_name("left"),
                node.child_by_field_name("right"),
            )
            && left.kind() == "identifier"
            && right.kind() == "identifier"
            && node_text(right, source).trim() == "require"
        {
            out.insert(node_text(left, source).trim().to_string());
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            stack.push(ch);
        }
    }
}

fn extract_dynamic_dir_prefix(node: Node<'_>, source: &[u8]) -> Option<String> {
    match node.kind() {
        "binary_expression" => {
            let op = node.child_by_field_name("operator")?;
            if node_text(op, source).trim() != "+" {
                return None;
            }
            let left = node.child_by_field_name("left")?;
            if left.kind() == "string" {
                let spec = unquote(node_text(left, source));
                if spec.starts_with('.') && spec.ends_with('/') {
                    return Some(spec.to_string());
                }
            } else if left.kind() == "binary_expression" {
                return extract_dynamic_dir_prefix(left, source);
            }
            None
        }
        "template_string" => {
            let mut c = node.walk();
            for ch in node.named_children(&mut c) {
                if ch.kind() == "string_fragment" {
                    let spec = node_text(ch, source);
                    if spec.starts_with('.') && spec.ends_with('/') {
                        return Some(spec.to_string());
                    }
                    break;
                }
            }
            None
        }
        _ => None,
    }
}

fn parse_dynamic_import_or_require(
    node: Node<'_>,
    source: &[u8],
    require_aliases: &std::collections::HashSet<String>,
) -> Option<Import> {
    let func = node.child_by_field_name("function")?;
    let func_text = node_text(func, source);
    let is_require = func_text == "require" || require_aliases.contains(func_text);
    if !is_require && func_text != "import" {
        return None;
    }
    let args = node.child_by_field_name("arguments")?;
    let first_arg = args.named_child(0)?;
    if first_arg.kind() != "string" {
        if let Some(dir_prefix) = extract_dynamic_dir_prefix(first_arg, source) {
            return Some(Import {
                specifier: SmolStr::new(dir_prefix),
                shape: ImportShape::SideEffect,
                timing: if func_text == "import" {
                    ImportTiming::Lazy
                } else {
                    ImportTiming::Load
                },
                span: node_span(node),
            });
        }
        return None;
    }
    let spec = unquote(node_text(first_arg, source));
    if spec.is_empty() {
        return None;
    }
    if is_require && let Some(parent) = node.parent() {
        // `const x = require('...')` / `const { a, b: c } = require('...')`
        if parent.kind() == "variable_declarator"
            && parent
                .child_by_field_name("value")
                .is_some_and(|v| v.id() == node.id())
            && let Some(name_node) = parent.child_by_field_name("name")
            && let Some(shape) = require_pattern_shape(name_node, source)
        {
            return Some(Import {
                specifier: SmolStr::new(spec),
                shape,
                timing: ImportTiming::Load,
                span: node_span(parent),
            });
        }
        // `const EventEmitter = require('node:events').EventEmitter`
        if parent.kind() == "member_expression"
            && parent
                .child_by_field_name("object")
                .is_some_and(|o| o.id() == node.id())
            && let Some(prop) = parent.child_by_field_name("property")
            && let Some(gp) = parent.parent()
        {
            let prop_name = node_text(prop, source);
            if gp.kind() == "variable_declarator"
                && gp
                    .child_by_field_name("value")
                    .is_some_and(|v| v.id() == parent.id())
                && let Some(name_node) = gp.child_by_field_name("name")
                && name_node.kind() == "identifier"
            {
                let local = node_text(name_node, source);
                return Some(Import {
                    specifier: SmolStr::new(spec),
                    shape: ImportShape::Bindings(vec![ImportBinding {
                        imported: SmolStr::new(prop_name),
                        local: SmolStr::new(local),
                        span: node_span(name_node),
                    }]),
                    timing: ImportTiming::Load,
                    span: node_span(gp),
                });
            }
            if gp.kind() == "assignment_expression"
                && gp
                    .child_by_field_name("right")
                    .is_some_and(|r| r.id() == parent.id())
                && let Some(left) = gp.child_by_field_name("left")
                && let Some(exported_name) = cjs_export_member_name(left, source)
            {
                return Some(Import {
                    specifier: SmolStr::new(spec),
                    shape: ImportShape::Reexport(vec![ImportBinding {
                        imported: SmolStr::new(prop_name),
                        local: SmolStr::new(exported_name.0),
                        span: exported_name.1,
                    }]),
                    timing: ImportTiming::Load,
                    span: node_span(gp),
                });
            }
        }
        // `module.exports = require('./lib/express')` or `exports.static = require('serve-static')`
        if parent.kind() == "assignment_expression"
            && parent
                .child_by_field_name("right")
                .is_some_and(|r| r.id() == node.id())
            && let Some(left) = parent.child_by_field_name("left")
        {
            if is_cjs_default_export_target(left, source) {
                return Some(Import {
                    specifier: SmolStr::new(spec),
                    shape: ImportShape::ReexportAll,
                    timing: ImportTiming::Load,
                    span: node_span(parent),
                });
            }
            if let Some((exported_name, sp)) = cjs_export_member_name(left, source) {
                return Some(Import {
                    specifier: SmolStr::new(spec),
                    shape: ImportShape::Reexport(vec![ImportBinding {
                        imported: SmolStr::new_static("*"),
                        local: SmolStr::new(exported_name),
                        span: sp,
                    }]),
                    timing: ImportTiming::Load,
                    span: node_span(parent),
                });
            }
        }
        // `module.exports = { sub: require('./sub') }`
        if parent.kind() == "pair"
            && parent
                .child_by_field_name("value")
                .is_some_and(|v| v.id() == node.id())
            && let Some(key) = parent.child_by_field_name("key")
            && let Some(obj) = parent.parent()
            && obj.kind() == "object"
            && is_cjs_default_export_rhs_obj(obj, source)
        {
            let exp_name = unquote(node_text(key, source)).trim();
            if !exp_name.is_empty() {
                return Some(Import {
                    specifier: SmolStr::new(spec),
                    shape: ImportShape::Reexport(vec![ImportBinding {
                        imported: SmolStr::new_static("*"),
                        local: SmolStr::new(exp_name),
                        span: node_span(key),
                    }]),
                    timing: ImportTiming::Load,
                    span: node_span(parent),
                });
            }
        }
    }
    Some(Import {
        specifier: SmolStr::new(spec),
        shape: ImportShape::SideEffect,
        timing: if func_text == "import" {
            ImportTiming::Lazy
        } else {
            ImportTiming::Load
        },
        span: node_span(node),
    })
}

fn require_pattern_shape(name_node: Node<'_>, source: &[u8]) -> Option<ImportShape> {
    match name_node.kind() {
        "identifier" => {
            let local = node_text(name_node, source);
            (!local.is_empty()).then(|| ImportShape::Namespace {
                local: SmolStr::new(local),
            })
        }
        "object_pattern" => {
            let mut bindings = Vec::new();
            let mut c = name_node.walk();
            for ch in name_node.named_children(&mut c) {
                match ch.kind() {
                    "shorthand_property_identifier_pattern" => {
                        let txt = node_text(ch, source);
                        if !txt.is_empty() {
                            bindings.push(ImportBinding {
                                imported: SmolStr::new(txt),
                                local: SmolStr::new(txt),
                                span: node_span(ch),
                            });
                        }
                    }
                    "object_assignment_pattern" => {
                        if let Some(left) = ch.child_by_field_name("left") {
                            let txt = node_text(left, source);
                            if !txt.is_empty() {
                                bindings.push(ImportBinding {
                                    imported: SmolStr::new(txt),
                                    local: SmolStr::new(txt),
                                    span: node_span(left),
                                });
                            }
                        }
                    }
                    "pair_pattern" => {
                        if let (Some(key), Some(val)) = (
                            ch.child_by_field_name("key"),
                            ch.child_by_field_name("value"),
                        ) {
                            let imported = unquote(node_text(key, source));
                            let local_node = if val.kind() == "assignment_pattern" {
                                val.child_by_field_name("left").unwrap_or(val)
                            } else {
                                val
                            };
                            if local_node.kind() == "identifier" {
                                let local = node_text(local_node, source);
                                if !imported.is_empty() && !local.is_empty() {
                                    bindings.push(ImportBinding {
                                        imported: SmolStr::new(imported),
                                        local: SmolStr::new(local),
                                        span: node_span(local_node),
                                    });
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            (!bindings.is_empty()).then_some(ImportShape::Bindings(bindings))
        }
        _ => None,
    }
}

fn probe_ts_file(base: &ProjectPath, ctx: &ResolveContext<'_>) -> Option<kndo_model::FileId> {
    if let Some(id) = probe_ts_file_exact(base, ctx) {
        return Some(id);
    }
    let s = base.as_str();
    for seg in ["dist", "build", "lib"] {
        let needle = format!("/{seg}/");
        if let Some(pos) = s.rfind(&needle) {
            let replaced = format!("{}/src/{}", &s[..pos], &s[pos + needle.len()..]);
            if let Some(id) = probe_ts_file_exact(&ProjectPath::new(replaced), ctx) {
                return Some(id);
            }
            let stripped = format!("{}/{}", &s[..pos], &s[pos + needle.len()..]);
            if let Some(id) = probe_ts_file_exact(&ProjectPath::new(stripped), ctx) {
                return Some(id);
            }
        }
        let prefix = format!("{seg}/");
        if let Some(rest) = s.strip_prefix(&prefix) {
            if let Some(id) = probe_ts_file_exact(&ProjectPath::new(format!("src/{rest}")), ctx) {
                return Some(id);
            }
            if let Some(id) = probe_ts_file_exact(&ProjectPath::new(rest), ctx) {
                return Some(id);
            }
        }
    }
    None
}

fn probe_ts_file_exact(base: &ProjectPath, ctx: &ResolveContext<'_>) -> Option<kndo_model::FileId> {
    if let Some(id) = ctx.file_id(base) {
        return Some(id);
    }
    let s = base.as_str();
    // ESM TypeScript imports often write `./foo.js` for `./foo.ts` / `./foo.tsx`.
    if let Some(stem) = s
        .strip_suffix(".js")
        .or_else(|| s.strip_suffix(".mjs"))
        .or_else(|| s.strip_suffix(".cjs"))
    {
        for ext in [
            "ts", "tsx", "mts", "cts", "js", "jsx", "d.ts", "d.mts", "d.cts",
        ] {
            let cand = ProjectPath::new(format!("{stem}.{ext}"));
            if let Some(id) = ctx.file_id(&cand) {
                return Some(id);
            }
        }
    }
    // Extensionless probe (`./foo` -> `./foo.ts`, `./foo/index.ts`, ...)
    const EXTS: &[&str] = &[
        "ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "d.ts", "d.mts", "d.cts",
    ];
    for ext in EXTS {
        let cand = ProjectPath::new(format!("{s}.{ext}"));
        if let Some(id) = ctx.file_id(&cand) {
            return Some(id);
        }
    }
    for ext in EXTS {
        let cand = ProjectPath::new(format!("{s}/index.{ext}"));
        if let Some(id) = ctx.file_id(&cand) {
            return Some(id);
        }
    }
    None
}

fn npm_package_name(specifier: &str) -> &str {
    if specifier.starts_with('@') {
        let mut iter = specifier.splitn(3, '/');
        if let (Some(scope), Some(pkg)) = (iter.next(), iter.next()) {
            let len = scope.len() + 1 + pkg.len();
            return &specifier[..len];
        }
    }
    specifier.split('/').next().unwrap_or(specifier)
}

fn unquote(raw: &str) -> &str {
    raw.trim_matches(|c| matches!(c, '\'' | '"' | '`'))
}

fn is_generated_or_minified_js(path: &ProjectPath, source: &[u8]) -> bool {
    let p = path.as_str();
    if p.ends_with(".min.js") || p.ends_with(".min.mjs") || p.ends_with(".min.cjs") {
        return true;
    }
    if source.is_empty() {
        return false;
    }
    let Ok(text) = std::str::from_utf8(source) else {
        return false;
    };
    if matches!(path.extension(), Some("js" | "mjs" | "cjs")) {
        let mut line_count = 0usize;
        let mut max_line = 0usize;
        let mut has_long_non_data_line = false;
        let mut has_esm_import_export = false;
        for line in text.lines() {
            line_count += 1;
            let len = line.len();
            if len > max_line {
                max_line = len;
            }
            if len > 4000 && !line.contains("data:") {
                has_long_non_data_line = true;
            }
            let trimmed = line.trim_start();
            if trimmed.starts_with("import ") || trimmed.starts_with("export ") {
                has_esm_import_export = true;
            }
        }
        if (line_count <= 50 && max_line > 4000)
            || has_long_non_data_line
            || (line_count >= 10 && text.len() / line_count > 500)
        {
            return true;
        }
        let prefix_end = text
            .char_indices()
            .take_while(|(idx, _)| *idx < 4096)
            .last()
            .map_or(0, |(idx, ch)| idx + ch.len_utf8());
        let prefix = &text[..prefix_end];
        if !has_esm_import_export && (source.len() > 5_000 || line_count > 100) {
            let has_cjs_stub = prefix.contains("exports: {}") || prefix.contains("exports:{}");
            let has_module_dispatch = prefix
                .contains(".call(module.exports, module, module.exports")
                || prefix.contains("(module, module.exports,")
                || prefix.contains("Cannot find module '")
                || prefix.contains("typeof require&&require");
            let is_minified_cjs_table =
                prefix.contains("typeof require&&require") && prefix.contains("!e[");
            if (has_cjs_stub && has_module_dispatch) || is_minified_cjs_table {
                return true;
            }
        }
        if !has_esm_import_export && (source.len() > 20_000 || line_count > 300) {
            let has_exports_typeof = prefix.contains("typeof exports ===")
                || prefix.contains("typeof exports==")
                || prefix.contains("typeof exports===")
                || prefix.contains("typeof exports ==");
            let has_module_typeof = prefix.contains("typeof module !==")
                || prefix.contains("typeof module!=")
                || prefix.contains("typeof module ===")
                || prefix.contains("typeof module==");
            let has_umd_target = prefix.contains("define.amd") || prefix.contains("global.");
            if has_exports_typeof && has_module_typeof && has_umd_target {
                return true;
            }
        }
    }
    false
}

fn is_require_call(node: Node<'_>, source: &[u8]) -> bool {
    if node.kind() != "call_expression" {
        return false;
    }
    let Some(func) = node.child_by_field_name("function") else {
        return false;
    };
    if node_text(func, source) != "require" {
        return false;
    }
    let Some(args) = node.child_by_field_name("arguments") else {
        return false;
    };
    args.named_child(0).is_some_and(|a| a.kind() == "string")
}

fn is_require_expr(node: Node<'_>, source: &[u8]) -> bool {
    if is_require_call(node, source) {
        return true;
    }
    node.kind() == "member_expression"
        && node
            .child_by_field_name("object")
            .is_some_and(|o| is_require_call(o, source))
}

fn is_cjs_default_export_target(node: Node<'_>, source: &[u8]) -> bool {
    let txt = node_text(node, source).trim();
    txt == "module.exports" || txt == "exports"
}

fn cjs_export_member_name(node: Node<'_>, source: &[u8]) -> Option<(String, kndo_model::Span)> {
    if node.kind() != "member_expression" {
        return None;
    }
    let obj = node.child_by_field_name("object")?;
    let prop = node.child_by_field_name("property")?;
    let obj_txt = node_text(obj, source).trim();
    if obj_txt == "exports" || obj_txt == "module.exports" {
        let name = node_text(prop, source).trim();
        if !name.is_empty() {
            return Some((name.to_string(), node_span(prop)));
        }
    }
    None
}

fn is_cjs_export_lhs_node(node: Node<'_>, source: &[u8]) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    if parent.kind() == "member_expression" {
        if let Some(gp) = parent.parent()
            && gp.kind() == "assignment_expression"
            && gp
                .child_by_field_name("left")
                .is_some_and(|l| l.id() == parent.id())
            && (is_cjs_default_export_target(parent, source)
                || cjs_export_member_name(parent, source).is_some())
        {
            return true;
        }
        // `module` inside `module.exports.foo = ...`
        if let Some(gp) = parent.parent()
            && gp.kind() == "member_expression"
            && let Some(ggp) = gp.parent()
            && ggp.kind() == "assignment_expression"
            && ggp
                .child_by_field_name("left")
                .is_some_and(|l| l.id() == gp.id())
            && cjs_export_member_name(gp, source).is_some()
        {
            return true;
        }
    } else if parent.kind() == "assignment_expression"
        && parent
            .child_by_field_name("left")
            .is_some_and(|l| l.id() == node.id())
        && is_cjs_default_export_target(node, source)
    {
        return true;
    }
    false
}

fn is_cjs_default_export_rhs_obj(obj: Node<'_>, source: &[u8]) -> bool {
    let Some(mut cur) = obj.parent() else {
        return false;
    };
    if cur.kind() != "assignment_expression"
        || !cur
            .child_by_field_name("right")
            .is_some_and(|r| r.id() == obj.id())
    {
        return false;
    }
    let mut assigns_default = false;
    loop {
        if let Some(left) = cur.child_by_field_name("left")
            && is_cjs_default_export_target(left, source)
        {
            assigns_default = true;
        }
        let Some(p) = cur.parent() else {
            return false;
        };
        if p.kind() == "assignment_expression"
            && p.child_by_field_name("right")
                .is_some_and(|r| r.id() == cur.id())
        {
            cur = p;
            continue;
        }
        let top_stmt = if p.kind() == "expression_statement" {
            p.parent()
        } else if p.kind() == "variable_declarator" {
            p.parent().and_then(|d| d.parent())
        } else {
            None
        };
        return assigns_default && top_stmt.is_some_and(|g| g.kind() == "program");
    }
}

fn is_cjs_export_rhs_obj_ident(node: Node<'_>, source: &[u8]) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    if node.kind() == "shorthand_property_identifier" && parent.kind() == "object" {
        return is_cjs_default_export_rhs_obj(parent, source);
    }
    if node.kind() == "identifier"
        && parent.kind() == "pair"
        && parent
            .child_by_field_name("value")
            .is_some_and(|v| v.id() == node.id())
        && let Some(obj) = parent.parent()
        && obj.kind() == "object"
    {
        return is_cjs_default_export_rhs_obj(obj, source);
    }
    false
}

fn collect_cjs_object_exports(
    obj: Node<'_>,
    source: &[u8],
    cjs_named_locals: &mut Vec<(String, String, kndo_model::Span)>,
    cjs_member_reexports: &mut Vec<(String, String, String, kndo_model::Span)>,
) {
    let mut oc = obj.walk();
    for prop in obj.named_children(&mut oc) {
        match prop.kind() {
            "shorthand_property_identifier" => {
                let name = node_text(prop, source).trim();
                if !name.is_empty() {
                    cjs_named_locals.push((name.to_string(), name.to_string(), node_span(prop)));
                }
            }
            "pair" => {
                let (Some(key), Some(val)) = (
                    prop.child_by_field_name("key"),
                    prop.child_by_field_name("value"),
                ) else {
                    continue;
                };
                let exp_name = unquote(node_text(key, source)).trim();
                if exp_name.is_empty() {
                    continue;
                }
                if val.kind() == "identifier" {
                    let local = node_text(val, source).trim();
                    if !local.is_empty() {
                        cjs_named_locals.push((
                            local.to_string(),
                            exp_name.to_string(),
                            node_span(prop),
                        ));
                    }
                } else if val.kind() == "member_expression"
                    && let (Some(inner_obj), Some(inner_prop)) = (
                        val.child_by_field_name("object"),
                        val.child_by_field_name("property"),
                    )
                    && inner_obj.kind() == "identifier"
                {
                    let obj_name = node_text(inner_obj, source).trim();
                    let prop_name = node_text(inner_prop, source).trim();
                    if !obj_name.is_empty() && !prop_name.is_empty() {
                        cjs_member_reexports.push((
                            obj_name.to_string(),
                            prop_name.to_string(),
                            exp_name.to_string(),
                            node_span(prop),
                        ));
                    }
                }
            }
            _ => {}
        }
    }
}

fn apply_cjs_exports(source: &[u8], root: Node<'_>, ir: &mut FileIR) {
    let mut cjs_default_locals: Vec<String> = Vec::new();
    let mut cjs_named_locals: Vec<(String, String, kndo_model::Span)> = Vec::new();
    let mut cjs_member_reexports: Vec<(String, String, String, kndo_model::Span)> = Vec::new();

    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        if child.kind() == "expression_statement"
            && let Some(mut assign) = child.named_child(0)
            && assign.kind() == "assignment_expression"
        {
            // Unwrap chained `exports = module.exports = rhs`
            let mut has_default_target = false;
            let mut named_target: Option<(String, kndo_model::Span)> = None;
            while let Some(left) = assign.child_by_field_name("left") {
                if is_cjs_default_export_target(left, source) {
                    has_default_target = true;
                } else if let Some(m) = cjs_export_member_name(left, source) {
                    named_target = Some(m);
                }
                let Some(right) = assign.child_by_field_name("right") else {
                    break;
                };
                if right.kind() == "assignment_expression" {
                    assign = right;
                    continue;
                }
                if right.kind() == "identifier" {
                    let rhs_name = node_text(right, source).trim().to_string();
                    if has_default_target {
                        cjs_default_locals.push(rhs_name);
                    } else if let Some((exp_name, sp)) = named_target {
                        cjs_named_locals.push((rhs_name, exp_name, sp));
                    }
                } else if has_default_target && right.kind() == "object" {
                    collect_cjs_object_exports(
                        right,
                        source,
                        &mut cjs_named_locals,
                        &mut cjs_member_reexports,
                    );
                } else if right.kind() == "member_expression"
                    && let Some((exp_name, sp)) = named_target
                    && let (Some(obj), Some(prop)) = (
                        right.child_by_field_name("object"),
                        right.child_by_field_name("property"),
                    )
                    && obj.kind() == "identifier"
                {
                    cjs_member_reexports.push((
                        node_text(obj, source).trim().to_string(),
                        node_text(prop, source).trim().to_string(),
                        exp_name,
                        sp,
                    ));
                }
                break;
            }
        } else if matches!(child.kind(), "lexical_declaration" | "variable_declaration") {
            let mut vc = child.walk();
            for decl in child.named_children(&mut vc) {
                if decl.kind() != "variable_declarator" {
                    continue;
                }
                let Some(name_node) = decl.child_by_field_name("name") else {
                    continue;
                };
                let Some(mut val) = decl.child_by_field_name("value") else {
                    continue;
                };
                let mut assigns_exports = false;
                while val.kind() == "assignment_expression" {
                    if let Some(left) = val.child_by_field_name("left")
                        && is_cjs_default_export_target(left, source)
                    {
                        assigns_exports = true;
                    }
                    let Some(right) = val.child_by_field_name("right") else {
                        break;
                    };
                    val = right;
                }
                if assigns_exports {
                    if name_node.kind() == "identifier" {
                        cjs_default_locals.push(node_text(name_node, source).trim().to_string());
                    }
                    if val.kind() == "object" {
                        collect_cjs_object_exports(
                            val,
                            source,
                            &mut cjs_named_locals,
                            &mut cjs_member_reexports,
                        );
                    }
                }
            }
        }
    }

    if cjs_default_locals.is_empty()
        && cjs_named_locals.is_empty()
        && cjs_member_reexports.is_empty()
    {
        return;
    }

    let mut local_sym_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut exported_obj_spans: Vec<(kndo_model::Span, DeclIdx)> = Vec::new();
    for (idx, sym) in ir.symbols.iter_mut().enumerate() {
        if sym.owner.is_none() {
            local_sym_names.insert(sym.name.to_string());
            let mut is_default = false;
            if cjs_default_locals.iter().any(|n| n == sym.name.as_str()) {
                sym.visibility = Visibility::Exported;
                sym.exported_as = Some(SmolStr::new_static("default"));
                is_default = true;
            }
            let matching_exports: Vec<&str> = cjs_named_locals
                .iter()
                .filter(|(local, _, _)| local == sym.name.as_str())
                .map(|(_, exp, _)| exp.as_str())
                .collect();
            if !matching_exports.is_empty() {
                let already_exported = sym.visibility == Visibility::Exported;
                sym.visibility = Visibility::Exported;
                let exports_own_name = (!is_default && already_exported)
                    || matching_exports.iter().any(|&e| e == sym.name.as_str());
                for exp_name in matching_exports {
                    if !is_default && exp_name == sym.name.as_str() {
                        continue;
                    }
                    if !exports_own_name && sym.exported_as.is_none() {
                        sym.exported_as = Some(SmolStr::new(exp_name));
                    } else {
                        let s = SmolStr::new(exp_name);
                        if !sym.additional_exports.contains(&s) {
                            sym.additional_exports.push(s);
                        }
                    }
                }
            }
            if sym.visibility == Visibility::Exported && sym.kind == SymbolKind::Constant {
                exported_obj_spans.push((sym.span, DeclIdx(idx as u32)));
            }
        }
    }
    if !exported_obj_spans.is_empty() {
        for sym in &mut ir.symbols {
            if sym.kind == SymbolKind::Method
                && sym.owner.is_none()
                && let Some((_, owner_decl)) = exported_obj_spans
                    .iter()
                    .filter(|(sp, _)| sp.encloses(sym.span) && *sp != sym.span)
                    .min_by_key(|(sp, _)| sp.end - sp.start)
            {
                sym.owner = Some(*owner_decl);
                sym.visibility = Visibility::Exported;
            }
        }
    }

    let mut synth = Vec::new();
    for rhs_name in &cjs_default_locals {
        if local_sym_names.contains(rhs_name.as_str()) {
            continue;
        }
        for imp in &ir.imports {
            match &imp.shape {
                ImportShape::Namespace { local } if local == rhs_name.as_str() => {
                    synth.push(Import {
                        specifier: imp.specifier.clone(),
                        shape: ImportShape::ReexportAll,
                        timing: ImportTiming::Load,
                        span: imp.span,
                    });
                    break;
                }
                ImportShape::Bindings(bs) => {
                    if let Some(b) = bs.iter().find(|b| b.local == rhs_name.as_str()) {
                        synth.push(Import {
                            specifier: imp.specifier.clone(),
                            shape: ImportShape::Reexport(vec![ImportBinding {
                                imported: b.imported.clone(),
                                local: SmolStr::new_static("default"),
                                span: b.span,
                            }]),
                            timing: ImportTiming::Load,
                            span: imp.span,
                        });
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    for (rhs_name, exp_name, sp) in &cjs_named_locals {
        if local_sym_names.contains(rhs_name.as_str()) {
            continue;
        }
        for imp in &ir.imports {
            match &imp.shape {
                ImportShape::Namespace { local } if local == rhs_name.as_str() => {
                    synth.push(Import {
                        specifier: imp.specifier.clone(),
                        shape: ImportShape::Reexport(vec![ImportBinding {
                            imported: SmolStr::new_static("*"),
                            local: SmolStr::new(exp_name),
                            span: *sp,
                        }]),
                        timing: ImportTiming::Load,
                        span: imp.span,
                    });
                    break;
                }
                ImportShape::Bindings(bs) => {
                    if let Some(b) = bs.iter().find(|b| b.local == rhs_name.as_str()) {
                        synth.push(Import {
                            specifier: imp.specifier.clone(),
                            shape: ImportShape::Reexport(vec![ImportBinding {
                                imported: b.imported.clone(),
                                local: SmolStr::new(exp_name),
                                span: *sp,
                            }]),
                            timing: ImportTiming::Load,
                            span: imp.span,
                        });
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    for (base, member, exp_name, sp) in &cjs_member_reexports {
        for imp in &ir.imports {
            if let ImportShape::Namespace { local } = &imp.shape
                && local == base.as_str()
            {
                synth.push(Import {
                    specifier: imp.specifier.clone(),
                    shape: ImportShape::Reexport(vec![ImportBinding {
                        imported: SmolStr::new(member),
                        local: SmolStr::new(exp_name),
                        span: *sp,
                    }]),
                    timing: ImportTiming::Load,
                    span: imp.span,
                });
                break;
            }
        }
    }
    ir.imports.extend(synth);
}

fn is_this_member_assign(left: Node<'_>) -> bool {
    left.kind() == "member_expression"
        && left
            .child_by_field_name("object")
            .is_some_and(|o| o.kind() == "this")
        && left
            .child_by_field_name("property")
            .is_some_and(|p| p.kind() == "property_identifier")
}

fn should_extract_this_field(assign: Node<'_>, left: Node<'_>, source: &[u8]) -> bool {
    let Some(prop) = left.child_by_field_name("property") else {
        return false;
    };
    let field_name = node_text(prop, source).trim();
    if field_name.is_empty() {
        return false;
    }
    // Only extract `this.x = ...` directly inside a class method (`class_body`) or a top-level
    // JS object/prototype method (`obj.m = function() { ... }`), and skip duplicates if already declared.
    let mut cur = assign.parent();
    while let Some(n) = cur {
        match n.kind() {
            "method_definition" => {
                let Some(body) = n.parent() else {
                    return false;
                };
                if body.kind() != "class_body" {
                    return false;
                }
                // Check if class_body already declares `field_name` as a field/method.
                let mut mc = body.walk();
                for m in body.named_children(&mut mc) {
                    if matches!(m.kind(), "public_field_definition" | "method_definition")
                        && m.child_by_field_name("name")
                            .is_some_and(|nm| node_text(nm, source).trim() == field_name)
                    {
                        return false;
                    }
                }
                // Deduplicate multiple `this.field = ...` in the same class by keeping only the first span.
                return is_first_this_field_in(body, field_name, assign, source);
            }
            "assignment_expression" => {
                let mut top = n;
                while let Some(p) = top.parent() {
                    if p.kind() == "assignment_expression" {
                        top = p;
                    } else {
                        break;
                    }
                }
                if top
                    .parent()
                    .is_some_and(|p| p.kind() == "expression_statement")
                    && top
                        .parent()
                        .and_then(|p| p.parent())
                        .is_some_and(|g| g.kind() == "program")
                    && let Some(lhs) = n.child_by_field_name("left")
                    && let Some(owner) = obj_member_assign_owner(lhs, source)
                    && program_has_top_symbol_decl(top, source, &owner)
                {
                    let mut root = top;
                    while let Some(p) = root.parent() {
                        root = p;
                    }
                    return is_first_this_field_in_obj(root, &owner, field_name, assign, source);
                }
                return false;
            }
            "function_declaration" | "arrow_function" | "program" => return false,
            _ => {}
        }
        cur = n.parent();
    }
    false
}

fn is_first_this_field_in(
    scope_node: Node<'_>,
    field_name: &str,
    target_assign: Node<'_>,
    source: &[u8],
) -> bool {
    let target_start = target_assign.start_byte();
    let mut stack = vec![scope_node];
    while let Some(n) = stack.pop() {
        if n.kind() == "assignment_expression"
            && let Some(l) = n.child_by_field_name("left")
            && is_this_member_assign(l)
            && l.child_by_field_name("property")
                .is_some_and(|p| node_text(p, source).trim() == field_name)
            && n.start_byte() < target_start
        {
            return false;
        }
        let mut wc = n.walk();
        for ch in n.named_children(&mut wc) {
            stack.push(ch);
        }
    }
    true
}

fn is_first_this_field_in_obj(
    program: Node<'_>,
    owner_name: &str,
    field_name: &str,
    target_assign: Node<'_>,
    source: &[u8],
) -> bool {
    let target_start = target_assign.start_byte();
    let mut c = program.walk();
    for ch in program.named_children(&mut c) {
        if ch.kind() == "expression_statement"
            && let Some(assign) = ch.named_child(0)
            && assign.kind() == "assignment_expression"
            && let Some(lhs) = assign.child_by_field_name("left")
            && obj_member_assign_owner(lhs, source).as_deref() == Some(owner_name)
        {
            if let Some(prop) = lhs.child_by_field_name("property")
                && node_text(prop, source).trim() == field_name
            {
                return false;
            }
            if !is_first_this_field_in_before(assign, field_name, target_start, source) {
                return false;
            }
        }
    }
    true
}

fn is_first_this_field_in_before(
    scope_node: Node<'_>,
    field_name: &str,
    target_start: usize,
    source: &[u8],
) -> bool {
    let mut stack = vec![scope_node];
    while let Some(n) = stack.pop() {
        if n.kind() == "assignment_expression"
            && let Some(l) = n.child_by_field_name("left")
            && is_this_member_assign(l)
            && l.child_by_field_name("property")
                .is_some_and(|p| node_text(p, source).trim() == field_name)
            && n.start_byte() < target_start
        {
            return false;
        }
        let mut wc = n.walk();
        for ch in n.named_children(&mut wc) {
            stack.push(ch);
        }
    }
    true
}

fn is_this_field_def_lhs_node(node: Node<'_>, source: &[u8]) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    if parent.kind() != "member_expression"
        || !parent
            .child_by_field_name("property")
            .is_some_and(|p| p.id() == node.id())
    {
        return false;
    }
    let Some(assign) = parent.parent() else {
        return false;
    };
    assign.kind() == "assignment_expression"
        && assign
            .child_by_field_name("left")
            .is_some_and(|l| l.id() == parent.id())
        && is_this_member_assign(parent)
        && should_extract_this_field(assign, parent, source)
}

fn obj_member_assign_owner(left: Node<'_>, source: &[u8]) -> Option<String> {
    if left.kind() != "member_expression" {
        return None;
    }
    let obj = left.child_by_field_name("object")?;
    if obj.kind() == "identifier" {
        let name = node_text(obj, source).trim();
        if name != "exports" && name != "module" && !name.is_empty() {
            return Some(name.to_string());
        }
    } else if obj.kind() == "member_expression"
        && let (Some(inner_obj), Some(inner_prop)) = (
            obj.child_by_field_name("object"),
            obj.child_by_field_name("property"),
        )
        && inner_obj.kind() == "identifier"
        && node_text(inner_prop, source).trim() == "prototype"
    {
        let name = node_text(inner_obj, source).trim();
        if name != "exports" && name != "module" && !name.is_empty() {
            return Some(name.to_string());
        }
    }
    None
}

fn program_has_top_symbol_decl(mut node: Node<'_>, source: &[u8], name: &str) -> bool {
    while let Some(p) = node.parent() {
        node = p;
    }
    if node.kind() != "program" {
        return false;
    }
    let mut c = node.walk();
    for ch in node.named_children(&mut c) {
        let decl = if ch.kind() == "export_statement" {
            match ch.child_by_field_name("declaration") {
                Some(d) => d,
                None => continue,
            }
        } else {
            ch
        };
        match decl.kind() {
            "function_declaration" | "generator_function_declaration" | "class_declaration" => {
                if decl
                    .child_by_field_name("name")
                    .is_some_and(|n| node_text(n, source).trim() == name)
                {
                    return true;
                }
            }
            "lexical_declaration" | "variable_declaration" => {
                let mut vc = decl.walk();
                for d in decl.named_children(&mut vc) {
                    if d.kind() == "variable_declarator"
                        && d.child_by_field_name("name")
                            .is_some_and(|n| node_text(n, source).trim() == name)
                        && !d
                            .child_by_field_name("value")
                            .is_some_and(|v| is_require_expr(v, source))
                    {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

fn is_top_obj_member_lhs_node(node: Node<'_>, source: &[u8]) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    if parent.kind() != "member_expression"
        || !parent
            .child_by_field_name("property")
            .is_some_and(|p| p.id() == node.id())
    {
        return false;
    }
    let Some(assign) = parent.parent() else {
        return false;
    };
    if assign.kind() != "assignment_expression"
        || !assign
            .child_by_field_name("left")
            .is_some_and(|l| l.id() == parent.id())
    {
        return false;
    }
    // Only consider top-level expression statements (including chained `a.x = a.y = fn`).
    let mut top = assign;
    while let Some(p) = top.parent() {
        if p.kind() == "assignment_expression" {
            top = p;
        } else if p.kind() == "expression_statement" {
            if p.parent().is_some_and(|g| g.kind() == "program")
                && let Some(owner) = obj_member_assign_owner(parent, source)
            {
                return program_has_top_symbol_decl(assign, source, &owner);
            }
            return false;
        } else {
            return false;
        }
    }
    false
}

fn is_function_valued_assign(mut assign: Node<'_>) -> bool {
    while assign.kind() == "assignment_expression" {
        let Some(r) = assign.child_by_field_name("right") else {
            return false;
        };
        if matches!(
            r.kind(),
            "arrow_function" | "function_expression" | "generator_function"
        ) {
            return true;
        }
        assign = r;
    }
    false
}

fn apply_js_object_members_and_type_aliases(source: &[u8], root: Node<'_>, ir: &mut FileIR) {
    // 1. Collect top-level object declarations (`DeclIdx`, `Visibility`) + `Object.create(...)` supertypes.
    let mut top_decls: BTreeMap<String, (DeclIdx, Visibility)> = BTreeMap::new();
    let mut sym_by_span: BTreeMap<kndo_model::Span, DeclIdx> = BTreeMap::new();
    for (i, sym) in ir.symbols.iter().enumerate() {
        sym_by_span.insert(sym.span, DeclIdx(i as u32));
        if sym.owner.is_none() && sym.owner_type.is_none() {
            top_decls
                .entry(sym.name.to_string())
                .or_insert((DeclIdx(i as u32), sym.visibility));
        }
    }

    let mut assign_links: BTreeMap<kndo_model::Span, (String, bool)> = BTreeMap::new();
    let mut this_field_spans: std::collections::HashSet<kndo_model::Span> =
        std::collections::HashSet::new();
    let mut tstack = vec![root];
    while let Some(node) = tstack.pop() {
        if node.kind() == "assignment_expression"
            && let Some(left) = node.child_by_field_name("left")
            && is_this_member_assign(left)
        {
            this_field_spans.insert(node_span(node));
        }
        let mut wc = node.walk();
        for ch in node.named_children(&mut wc) {
            tstack.push(ch);
        }
    }
    let mut c = root.walk();
    for ch in root.named_children(&mut c) {
        if ch.kind() == "expression_statement"
            && let Some(mut assign) = ch.named_child(0)
        {
            while assign.kind() == "assignment_expression" {
                if let Some(left) = assign.child_by_field_name("left")
                    && let Some(owner) = obj_member_assign_owner(left, source)
                    && top_decls.contains_key(&owner)
                {
                    assign_links.insert(
                        node_span(assign),
                        (owner, is_function_valued_assign(assign)),
                    );
                }
                match assign.child_by_field_name("right") {
                    Some(r) if r.kind() == "assignment_expression" => assign = r,
                    _ => break,
                }
            }
        }
        let decl_stmts = if ch.kind() == "export_statement" {
            ch.child_by_field_name("declaration")
        } else {
            Some(ch)
        };
        if let Some(d) = decl_stmts
            && matches!(d.kind(), "lexical_declaration" | "variable_declaration")
        {
            let mut vc = d.walk();
            for vd in d.named_children(&mut vc) {
                if vd.kind() == "variable_declarator"
                    && let Some(&from_idx) = sym_by_span.get(&node_span(vd))
                    && let Some(val) = vd.child_by_field_name("value")
                    && val.kind() == "call_expression"
                    && val
                        .child_by_field_name("function")
                        .is_some_and(|f| node_text(f, source).trim() == "Object.create")
                    && let Some(args) = val.child_by_field_name("arguments")
                    && let Some(arg0) = args.named_child(0)
                {
                    let mut proto_target = arg0;
                    if proto_target.kind() == "member_expression"
                        && proto_target
                            .child_by_field_name("property")
                            .is_some_and(|p| node_text(p, source).trim() == "prototype")
                        && let Some(obj) = proto_target.child_by_field_name("object")
                    {
                        proto_target = obj;
                    }
                    if let Some(target_ty) = parse_ts_expr_type_name(proto_target, source) {
                        ir.relations.push(Relation {
                            from: from_idx,
                            kind: RelationKind::Extends,
                            target: target_ty,
                            span: node_span(arg0),
                        });
                    }
                }
            }
        }
    }

    for sym in &mut ir.symbols {
        if let Some((owner_name, is_fn)) = assign_links.get(&sym.span)
            && let Some(&(owner_decl, owner_vis)) = top_decls.get(owner_name)
        {
            sym.owner = Some(owner_decl);
            sym.owner_type = None;
            sym.kind = if *is_fn {
                SymbolKind::Method
            } else {
                SymbolKind::Field
            };
            if owner_vis == Visibility::Exported {
                sym.visibility = Visibility::Exported;
            }
        }
    }

    // Lift `this.field = ...` symbols from enclosing method/constructor onto the type/object owner.
    if !this_field_spans.is_empty() {
        let owners_and_vis: Vec<(Option<DeclIdx>, Visibility)> =
            ir.symbols.iter().map(|s| (s.owner, s.visibility)).collect();
        for sym in &mut ir.symbols {
            if !this_field_spans.contains(&sym.span) {
                continue;
            }
            if let Some(enc_method) = sym.owner {
                let (true_owner, owner_vis) = owners_and_vis[enc_method.index()];
                if let Some(real_owner) = true_owner {
                    sym.owner = Some(real_owner);
                    let real_vis = owners_and_vis[real_owner.index()].1;
                    if real_vis == Visibility::Exported || owner_vis == Visibility::Exported {
                        sym.visibility = Visibility::Exported;
                    }
                }
            } else if let Some((_, (owner_name, _))) = assign_links
                .iter()
                .filter(|(sp, _)| sp.encloses(sym.span))
                .min_by_key(|(sp, _)| sp.end - sp.start)
                && let Some(&(owner_decl, owner_vis)) = top_decls.get(owner_name)
            {
                sym.owner = Some(owner_decl);
                if owner_vis == Visibility::Exported {
                    sym.visibility = Visibility::Exported;
                }
            }
        }
    }

    // 2. Emit `Extends` heritage edges for `type X = A | B` and `type X = A & B` branches
    //    so member lookup resolves properties/methods across union & intersection type aliases.
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "type_alias_declaration"
            && let Some(&from_idx) = sym_by_span.get(&node_span(node))
            && let Some(val) = node.child_by_field_name("value")
        {
            let mut branches = Vec::new();
            collect_ts_composite_branches(val, &mut branches);
            for b in branches {
                if let Some(ty) = parse_ts_type(b, source)
                    && !matches!(
                        ty.kind,
                        TypeExprKind::Builtin
                            | TypeExprKind::Unknown
                            | TypeExprKind::Function
                            | TypeExprKind::Array
                            | TypeExprKind::Map
                    )
                {
                    ir.relations.push(Relation {
                        from: from_idx,
                        kind: RelationKind::Extends,
                        target: ty,
                        span: node_span(b),
                    });
                }
            }
            continue;
        }
        let mut wc = node.walk();
        for ch in node.named_children(&mut wc) {
            stack.push(ch);
        }
    }
    // 3. Fluent `return this;` (and 2nd-pass `return this.<fluent>(...)`) inference for methods
    //    without explicit `return_type` (e.g. `res.status(200).send(...)`, `res.clearCookie('sid').end()`).
    let needs_fluent = ir
        .symbols
        .iter()
        .any(|s| s.kind == SymbolKind::Method && s.return_type.is_none());
    if needs_fluent {
        let mut sym_bodies: BTreeMap<kndo_model::Span, Node<'_>> = BTreeMap::new();
        let sym_span_set: std::collections::HashSet<kndo_model::Span> = ir
            .symbols
            .iter()
            .filter(|s| s.kind == SymbolKind::Method && s.return_type.is_none())
            .map(|s| s.span)
            .collect();
        let mut fstack = vec![root];
        while let Some(node) = fstack.pop() {
            let sp = node_span(node);
            if sym_span_set.contains(&sp)
                && let Some(fn_node) = find_method_body_node(node)
            {
                sym_bodies.insert(sp, fn_node);
            }
            let mut wc = node.walk();
            for ch in node.named_children(&mut wc) {
                fstack.push(ch);
            }
        }
        let mut fluent_names: std::collections::HashSet<SmolStr> = std::collections::HashSet::new();
        let mut fluent_spans: std::collections::HashSet<kndo_model::Span> =
            std::collections::HashSet::new();
        for sym in &ir.symbols {
            if sym.kind == SymbolKind::Method
                && sym.return_type.is_none()
                && let Some(&body) = sym_bodies.get(&sym.span)
                && method_returns_this(body, source, &fluent_names)
            {
                fluent_spans.insert(sym.span);
                fluent_names.insert(sym.name.clone());
            }
        }
        if !fluent_names.is_empty() {
            for sym in &ir.symbols {
                if sym.kind == SymbolKind::Method
                    && sym.return_type.is_none()
                    && !fluent_spans.contains(&sym.span)
                    && let Some(&body) = sym_bodies.get(&sym.span)
                    && method_returns_this(body, source, &fluent_names)
                {
                    fluent_spans.insert(sym.span);
                }
            }
        }
        for sym in &mut ir.symbols {
            if sym.kind == SymbolKind::Method
                && sym.return_type.is_none()
                && fluent_spans.contains(&sym.span)
            {
                sym.return_type = Some(TypeExpr::self_type());
            }
        }
    }

    // 4. Rebind `this` inside object-literal `method_definition` (`{ renderChunk() { this.env } }`):
    //    never point to an unrelated outer free `function` — resolve via enclosing typed context
    //    (`const x: Plugin = { ... }`, `return [...]` of `: PluginOption`) or clear to `SelfType(None)`.
    if ir.references.iter().any(|r| {
        matches!(r.receiver, Receiver::SelfType(Some(d)) if ir.symbols[d.index()].kind == SymbolKind::Function)
    }) {
        let mut obj_method_ctxs: Vec<(kndo_model::Span, Option<TypeExpr>)> = Vec::new();
        let mut ostack = vec![root];
        while let Some(node) = ostack.pop() {
            if node.kind() == "method_definition"
                && node.parent().is_some_and(|p| p.kind() == "object")
            {
                let ctx_ty = infer_object_literal_context_type(node, source);
                obj_method_ctxs.push((node_span(node), ctx_ty));
                continue;
            }
            let mut wc = node.walk();
            for ch in node.named_children(&mut wc) {
                ostack.push(ch);
            }
        }
        if !obj_method_ctxs.is_empty() {
            for r in &mut ir.references {
                if let Receiver::SelfType(Some(d)) = r.receiver
                    && ir.symbols[d.index()].kind == SymbolKind::Function
                    && let Some((_, ctx_ty)) = obj_method_ctxs
                        .iter()
                        .filter(|(sp, _)| sp.encloses(r.span))
                        .min_by_key(|(sp, _)| sp.end - sp.start)
                {
                    r.receiver = match ctx_ty {
                        Some(ty) => Receiver::Type(ty.clone()),
                        None => Receiver::SelfType(None),
                    };
                }
            }
        }
    }
}

fn infer_object_literal_context_type(method_node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    let mut cur = method_node.parent(); // `object`
    while let Some(n) = cur {
        match n.kind() {
            "variable_declarator" => {
                return n
                    .child_by_field_name("type")
                    .and_then(|t| parse_ts_type(t.named_child(0).unwrap_or(t), source));
            }
            "as_expression" | "satisfies_expression" => {
                if let Some(ty) = n.named_child(1).and_then(|t| parse_ts_type(t, source)) {
                    return Some(ty);
                }
            }
            "return_statement" => {
                // Walk up to the enclosing function/arrow/method and inspect its return type.
                let mut f = n.parent();
                while let Some(fn_node) = f {
                    if matches!(
                        fn_node.kind(),
                        "function_declaration"
                            | "function_expression"
                            | "arrow_function"
                            | "generator_function_declaration"
                            | "generator_function"
                            | "method_definition"
                    ) {
                        return fn_node
                            .child_by_field_name("return_type")
                            .and_then(|t| parse_ts_type(t.named_child(0).unwrap_or(t), source));
                    }
                    f = fn_node.parent();
                }
                return None;
            }
            "function_declaration"
            | "function_expression"
            | "arrow_function"
            | "method_definition"
            | "program" => return None,
            _ => {}
        }
        cur = n.parent();
    }
    None
}

fn find_method_body_node(mut node: Node<'_>) -> Option<Node<'_>> {
    if matches!(
        node.kind(),
        "method_definition" | "function_expression" | "arrow_function" | "generator_function"
    ) {
        return node.child_by_field_name("body");
    }
    while node.kind() == "assignment_expression" {
        let r = node.child_by_field_name("right")?;
        if matches!(
            r.kind(),
            "function_expression" | "arrow_function" | "generator_function"
        ) {
            return r.child_by_field_name("body");
        }
        node = r;
    }
    None
}

fn method_returns_this(
    body: Node<'_>,
    source: &[u8],
    fluent_names: &std::collections::HashSet<SmolStr>,
) -> bool {
    if body.kind() != "statement_block" {
        return false;
    }
    let mut saw_return_this = false;
    let mut stack = vec![body];
    while let Some(node) = stack.pop() {
        if node.id() != body.id()
            && matches!(
                node.kind(),
                "function_declaration"
                    | "function_expression"
                    | "arrow_function"
                    | "generator_function"
                    | "method_definition"
                    | "class_declaration"
            )
        {
            continue;
        }
        if node.kind() == "return_statement"
            && let Some(expr) = node.named_child(0)
        {
            let txt = node_text(expr, source).trim();
            if txt == "this" {
                saw_return_this = true;
            } else if expr.kind() == "call_expression"
                && let Some(callee) = expr.child_by_field_name("function")
                && callee.kind() == "member_expression"
                && callee
                    .child_by_field_name("object")
                    .is_some_and(|o| node_text(o, source).trim() == "this")
                && let Some(prop) = callee.child_by_field_name("property")
                && fluent_names.contains(node_text(prop, source).trim())
            {
                saw_return_this = true;
            } else {
                return false;
            }
        }
        let mut wc = node.walk();
        for ch in node.named_children(&mut wc) {
            stack.push(ch);
        }
    }
    saw_return_this
}

fn collect_ts_composite_branches<'t>(mut node: Node<'t>, out: &mut Vec<Node<'t>>) {
    while matches!(node.kind(), "parenthesized_type" | "readonly_type") {
        let Some(inner) = node.named_child(0) else {
            return;
        };
        node = inner;
    }
    if matches!(node.kind(), "union_type" | "intersection_type") {
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            collect_ts_composite_branches(ch, out);
        }
    } else {
        out.push(node);
    }
}

/// Byte-length-preserving source recovery for TS 5.x syntax forms rejected by
/// `tree-sitter-typescript` 0.23.2 (`#field?: Type`, `<const T>`, `using` / `await using`,
/// and ES2025 import attributes `with { ... }`). Every replacement overwrites in-place
/// with identical byte count so all AST spans remain exact on the original source.
fn recover_ts_syntax(source: &[u8]) -> Option<Vec<u8>> {
    let mut out = source.to_vec();
    let n = out.len();
    let mut changed = false;
    let mut i = 0usize;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum LexState {
        Code,
        LineComment,
        BlockComment,
        SingleQuote,
        DoubleQuote,
        Template,
    }
    let mut state = LexState::Code;
    let mut line_start = true;

    while i < n {
        let b = out[i];
        match state {
            LexState::LineComment => {
                if b == b'\n' {
                    state = LexState::Code;
                    line_start = true;
                }
                i += 1;
                continue;
            }
            LexState::BlockComment => {
                if b == b'*' && i + 1 < n && out[i + 1] == b'/' {
                    state = LexState::Code;
                    i += 2;
                } else {
                    if b == b'\n' {
                        line_start = true;
                    }
                    i += 1;
                }
                continue;
            }
            LexState::SingleQuote => {
                if b == b'\\' && i + 1 < n {
                    i += 2;
                } else {
                    if b == b'\'' {
                        state = LexState::Code;
                    }
                    i += 1;
                }
                continue;
            }
            LexState::DoubleQuote => {
                if b == b'\\' && i + 1 < n {
                    i += 2;
                } else {
                    if b == b'"' {
                        state = LexState::Code;
                    }
                    i += 1;
                }
                continue;
            }
            LexState::Template => {
                if b == b'\\' && i + 1 < n {
                    i += 2;
                } else {
                    if b == b'`' {
                        state = LexState::Code;
                    }
                    i += 1;
                }
                continue;
            }
            LexState::Code => {}
        }

        if b == b'/' && i + 1 < n && out[i + 1] == b'/' {
            state = LexState::LineComment;
            i += 2;
            continue;
        }
        if b == b'/' && i + 1 < n && out[i + 1] == b'*' {
            state = LexState::BlockComment;
            i += 2;
            continue;
        }
        if b == b'\'' {
            state = LexState::SingleQuote;
            line_start = false;
            i += 1;
            continue;
        }
        if b == b'"' {
            state = LexState::DoubleQuote;
            line_start = false;
            i += 1;
            continue;
        }
        if b == b'`' {
            state = LexState::Template;
            line_start = false;
            i += 1;
            continue;
        }

        // 1. Optional private class field: `#ident?: Type` -> `#ident : Type`
        if b == b'#'
            && i + 1 < n
            && (out[i + 1].is_ascii_alphabetic() || out[i + 1] == b'_' || out[i + 1] == b'$')
        {
            let mut p = i + 2;
            while p < n && (out[p].is_ascii_alphanumeric() || out[p] == b'_' || out[p] == b'$') {
                p += 1;
            }
            let mut q = p;
            while q < n && matches!(out[q], b' ' | b'\t') {
                q += 1;
            }
            if q + 1 < n && out[q] == b'?' && out[q + 1] == b':' {
                out[q] = b' ';
                changed = true;
            }
            line_start = false;
            i = p;
            continue;
        }

        // 2. Type parameter modifiers (`<const T>`, `<out T>`, `<in T>`, `<in out T>`) -> blank modifiers.
        if (b == b'<' || b == b',') && i + 4 < n && blank_ts_type_param_modifiers(&mut out, i + 1) {
            changed = true;
        }

        // 2b. `export type *` -> `export      *`
        if line_start
            && i + 12 < n
            && &out[i..i + 6] == b"export"
            && out[i + 6].is_ascii_whitespace()
        {
            let mut tp = i + 7;
            while tp < n && matches!(out[tp], b' ' | b'\t') {
                tp += 1;
            }
            if tp + 5 < n && &out[tp..tp + 4] == b"type" && out[tp + 4].is_ascii_whitespace() {
                let mut star = tp + 5;
                while star < n && matches!(out[star], b' ' | b'\t') {
                    star += 1;
                }
                if star < n && out[star] == b'*' {
                    out[tp..tp + 4].fill(b' ');
                    changed = true;
                }
            }
        }

        // 2c. ASI-separated generic call signatures in interfaces (`\n  <T>(...)` -> `\n ;<T>(...)`)
        if line_start
            && b == b'<'
            && i > 0
            && matches!(out[i - 1], b' ' | b'\t')
            && looks_like_generic_call_sig(&out[i..])
            && prev_sig_ended_asi(&out[..i])
        {
            out[i - 1] = b';';
            changed = true;
        }

        // 3. Explicit resource management at statement start: `await using x =` / `using x =`
        if line_start && !b.is_ascii_whitespace() {
            if i + 12 < n && &out[i..i + 5] == b"await" && out[i + 5].is_ascii_whitespace() {
                let mut u = i + 6;
                while u < n && matches!(out[u], b' ' | b'\t') {
                    u += 1;
                }
                if u + 6 < n
                    && &out[u..u + 5] == b"using"
                    && out[u + 5].is_ascii_whitespace()
                    && looks_like_using_binding(&out[u + 6..])
                {
                    out[i..i + 5].fill(b' ');
                    out[u..u + 5].copy_from_slice(b"const");
                    changed = true;
                }
            } else if i + 6 < n
                && &out[i..i + 5] == b"using"
                && out[i + 5].is_ascii_whitespace()
                && looks_like_using_binding(&out[i + 6..])
            {
                out[i..i + 5].copy_from_slice(b"const");
                changed = true;
            }
            line_start = false;
        } else if matches!(b, b'\n' | b';' | b'{' | b'}') {
            line_start = true;
        } else if !b.is_ascii_whitespace() {
            line_start = false;
        }

        // 4. ES2025 import attributes: `} from '...' with { ... }` -> blank out `with { ... }`
        if i + 5 < n && (b == b'\'' || b == b'"') && i > 0 && is_preceded_by_from_keyword(&out[..i])
        {
            let q = b;
            let mut end_q = i + 1;
            while end_q < n && out[end_q] != q && out[end_q] != b'\n' {
                if out[end_q] == b'\\' {
                    end_q += 1;
                }
                end_q += 1;
            }
            if end_q < n && out[end_q] == q {
                let mut w = end_q + 1;
                while w < n && matches!(out[w], b' ' | b'\t') {
                    w += 1;
                }
                if w + 4 < n
                    && &out[w..w + 4] == b"with"
                    && (out[w + 4].is_ascii_whitespace() || out[w + 4] == b'{')
                {
                    let mut br = w + 4;
                    while br < n && out[br].is_ascii_whitespace() {
                        br += 1;
                    }
                    if br < n && out[br] == b'{' {
                        let mut depth = 0i32;
                        let mut k = br;
                        while k < n {
                            if out[k] == b'{' {
                                depth += 1;
                            } else if out[k] == b'}' {
                                depth -= 1;
                                if depth == 0 {
                                    out[w..=k].fill(b' ');
                                    changed = true;
                                    break;
                                }
                            }
                            k += 1;
                        }
                    }
                }
            }
            state = if q == b'\'' {
                LexState::SingleQuote
            } else {
                LexState::DoubleQuote
            };
            i += 1;
            continue;
        }

        i += 1;
    }

    changed.then_some(out)
}

fn looks_like_using_binding(rest: &[u8]) -> bool {
    let mut p = 0;
    while p < rest.len() && matches!(rest[p], b' ' | b'\t') {
        p += 1;
    }
    if p >= rest.len() || !(rest[p].is_ascii_alphabetic() || rest[p] == b'_' || rest[p] == b'$') {
        return false;
    }
    p += 1;
    while p < rest.len() && (rest[p].is_ascii_alphanumeric() || rest[p] == b'_' || rest[p] == b'$')
    {
        p += 1;
    }
    while p < rest.len() && matches!(rest[p], b' ' | b'\t') {
        p += 1;
    }
    p < rest.len() && matches!(rest[p], b'=' | b':')
}

fn is_preceded_by_from_keyword(prefix: &[u8]) -> bool {
    let mut p = prefix.len();
    while p > 0 && prefix[p - 1].is_ascii_whitespace() {
        p -= 1;
    }
    p >= 4
        && &prefix[p - 4..p] == b"from"
        && (p == 4 || !prefix[p - 5].is_ascii_alphanumeric() && prefix[p - 5] != b'_')
}

fn blank_ts_type_param_modifiers(out: &mut [u8], start: usize) -> bool {
    let n = out.len();
    let mut p = start;
    while p < n && out[p].is_ascii_whitespace() {
        p += 1;
    }
    let mut spans: SmallVec<[(usize, usize); 2]> = SmallVec::new();
    for _ in 0..2 {
        let kw_len = if p + 6 <= n && &out[p..p + 5] == b"const" && out[p + 5].is_ascii_whitespace()
        {
            5
        } else if p + 4 <= n && &out[p..p + 3] == b"out" && out[p + 3].is_ascii_whitespace() {
            3
        } else if p + 3 <= n && &out[p..p + 2] == b"in" && out[p + 2].is_ascii_whitespace() {
            2
        } else {
            break;
        };
        spans.push((p, p + kw_len));
        p += kw_len + 1;
        while p < n && out[p].is_ascii_whitespace() {
            p += 1;
        }
    }
    if spans.is_empty()
        || p >= n
        || !(out[p].is_ascii_alphabetic() || out[p] == b'_' || out[p] == b'$')
    {
        return false;
    }
    let mut id_end = p + 1;
    while id_end < n
        && (out[id_end].is_ascii_alphanumeric() || out[id_end] == b'_' || out[id_end] == b'$')
    {
        id_end += 1;
    }
    let mut after = id_end;
    while after < n && out[after].is_ascii_whitespace() {
        after += 1;
    }
    let is_extends = after + 7 <= n
        && &out[after..after + 7] == b"extends"
        && (after + 7 == n || !(out[after + 7].is_ascii_alphanumeric() || out[after + 7] == b'_'));
    let safe = if is_extends || (after < n && matches!(out[after], b'>' | b'=')) {
        true
    } else if after < n && out[after] == b',' {
        let mut k = after + 1;
        let mut depth = 1i32;
        let mut found_gt = false;
        while k < n && k < after + 256 {
            match out[k] {
                b'<' => depth += 1,
                b'>' => {
                    if k == 0 || out[k - 1] != b'=' {
                        depth -= 1;
                        if depth <= 0 {
                            found_gt = true;
                            break;
                        }
                    }
                }
                b';' | b'{' | b'}' => break,
                _ => {}
            }
            k += 1;
        }
        found_gt
    } else {
        false
    };
    if safe {
        for (s, e) in spans {
            out[s..e].fill(b' ');
        }
        true
    } else {
        false
    }
}

fn looks_like_generic_call_sig(slice: &[u8]) -> bool {
    if slice.first() != Some(&b'<') {
        return false;
    }
    let mut depth = 1i32;
    let mut i = 1usize;
    let limit = slice.len().min(2048);
    while i < limit {
        match slice[i] {
            b'<' => depth += 1,
            b'>' => {
                if i == 0 || slice[i - 1] != b'=' {
                    depth -= 1;
                    if depth == 0 {
                        let mut j = i + 1;
                        while j < slice.len() && slice[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        return j < slice.len() && slice[j] == b'(';
                    }
                }
            }
            b';' => return false,
            _ => {}
        }
        i += 1;
    }
    false
}

fn prev_sig_ended_asi(prefix: &[u8]) -> bool {
    let mut p = prefix.len();
    // Walk backwards over whitespace and `/* ... */` / `// ...` comments to the previous token.
    loop {
        while p > 0 && prefix[p - 1].is_ascii_whitespace() {
            p -= 1;
        }
        if p >= 2 && &prefix[p - 2..p] == b"*/" {
            if let Some(open) = prefix[..p - 2].windows(2).rposition(|w| w == b"/*") {
                p = open;
                continue;
            }
            return false;
        }
        // Check if on a line with a `//` comment
        let line_start = prefix[..p]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |x| x + 1);
        if let Some(rel) = find_line_comment(&prefix[line_start..p]) {
            p = line_start + rel;
            continue;
        }
        break;
    }
    if p == 0 {
        return false;
    }
    let last = prefix[p - 1];
    if matches!(
        last,
        b'{' | b';' | b',' | b'(' | b'=' | b':' | b'&' | b'|' | b'?'
    ) {
        return false;
    }
    !(p >= 2 && &prefix[p - 2..p] == b"=>")
}

fn find_line_comment(line: &[u8]) -> Option<usize> {
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i + 1 < line.len() {
        let b = line[i];
        match quote {
            Some(q) => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == b'\'' || b == b'"' || b == b'`' {
                    quote = Some(b);
                } else if b == b'/' && line[i + 1] == b'/' {
                    return Some(i);
                }
            }
        }
        i += 1;
    }
    None
}

fn is_cjs_exported_obj_var_decl(obj: Node<'_>, source: &[u8]) -> bool {
    let Some(vd) = obj.parent() else {
        return false;
    };
    if vd.kind() != "variable_declarator"
        || !vd
            .child_by_field_name("value")
            .is_some_and(|v| v.id() == obj.id())
    {
        return false;
    }
    let Some(name_node) = vd.child_by_field_name("name") else {
        return false;
    };
    if name_node.kind() != "identifier" {
        return false;
    }
    let ident_name = node_text(name_node, source).trim();
    if ident_name.is_empty() {
        return false;
    }
    let Some(decl) = vd.parent() else {
        return false;
    };
    if !matches!(decl.kind(), "lexical_declaration" | "variable_declaration") {
        return false;
    }
    let Some(prog) = decl.parent() else {
        return false;
    };
    if prog.kind() != "program" {
        return false;
    }
    let mut c = prog.walk();
    for ch in prog.named_children(&mut c) {
        if ch.kind() == "expression_statement"
            && let Some(mut assign) = ch.named_child(0)
        {
            let mut is_cjs_lhs = false;
            while assign.kind() == "assignment_expression" {
                if let Some(left) = assign.child_by_field_name("left")
                    && (is_cjs_default_export_target(left, source)
                        || cjs_export_member_name(left, source).is_some())
                {
                    is_cjs_lhs = true;
                }
                let Some(right) = assign.child_by_field_name("right") else {
                    break;
                };
                if right.kind() == "assignment_expression" {
                    assign = right;
                    continue;
                }
                if is_cjs_lhs {
                    if right.kind() == "identifier" && node_text(right, source).trim() == ident_name
                    {
                        return true;
                    }
                    if right.kind() == "object" {
                        let mut oc = right.walk();
                        for prop in right.named_children(&mut oc) {
                            match prop.kind() {
                                "shorthand_property_identifier"
                                    if node_text(prop, source).trim() == ident_name =>
                                {
                                    return true;
                                }
                                "pair"
                                    if prop.child_by_field_name("value").is_some_and(|v| {
                                        v.kind() == "identifier"
                                            && node_text(v, source).trim() == ident_name
                                    }) =>
                                {
                                    return true;
                                }
                                _ => {}
                            }
                        }
                    }
                }
                break;
            }
        }
    }
    false
}

fn is_ts_call_arg_callback_param(bind_node: Node<'_>) -> bool {
    let mut cur = bind_node.parent();
    let mut params_node = None;
    while let Some(n) = cur {
        if n.kind() == "formal_parameters" {
            params_node = Some(n);
            break;
        }
        if !matches!(
            n.kind(),
            "required_parameter" | "optional_parameter" | "rest_pattern"
        ) {
            return false;
        }
        cur = n.parent();
    }
    let Some(params) = params_node else {
        return false;
    };
    let Some(cb) = params.parent() else {
        return false;
    };
    if !matches!(cb.kind(), "function_expression" | "arrow_function") {
        return false;
    }
    let mut outer = cb.parent();
    while let Some(n) = outer {
        if n.kind() == "parenthesized_expression" {
            outer = n.parent();
        } else {
            return n.kind() == "arguments"
                && n.parent().is_some_and(|p| p.kind() == "call_expression");
        }
    }
    false
}

fn apply_test_callback_this_context(root: Node<'_>, ir: &mut FileIR) {
    let mut callback_spans: Vec<Span> = Vec::new();
    let mut class_spans: Vec<Span> = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "class" | "class_declaration" => {
                class_spans.push(node_span(node));
            }
            "function_expression" => {
                let mut outer = node.parent();
                while let Some(n) = outer {
                    if n.kind() == "parenthesized_expression" {
                        outer = n.parent();
                    } else {
                        if n.kind() == "arguments"
                            && n.parent().is_some_and(|p| p.kind() == "call_expression")
                        {
                            callback_spans.push(node_span(node));
                        }
                        break;
                    }
                }
            }
            _ => {}
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            stack.push(ch);
        }
    }
    if callback_spans.is_empty() {
        return;
    }
    for r in &mut ir.references {
        if matches!(r.receiver, Receiver::SelfType(None))
            && let Some(cb_sp) = callback_spans
                .iter()
                .filter(|sp| sp.encloses(r.span))
                .min_by_key(|sp| sp.end - sp.start)
        {
            let inside_nested_class = class_spans
                .iter()
                .any(|cs| cs.encloses(r.span) && cb_sp.encloses(*cs));
            if !inside_nested_class {
                r.receiver = Receiver::Type(TypeExpr::builtin("object"));
            }
        }
    }
}

fn tag_ambient_module_augmentations(
    path: &ProjectPath,
    source: &[u8],
    root: Node<'_>,
    ir: &mut FileIR,
) {
    let mut aug_spans: Vec<Span> = Vec::new();
    let mut has_ambient_root = false;
    let mut has_module_syntax = false;
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.parent().is_some_and(|p| p.id() == root.id())
            && matches!(node.kind(), "import_statement" | "export_statement")
        {
            has_module_syntax = true;
        }
        if matches!(node.kind(), "module" | "internal_module")
            && node
                .child_by_field_name("name")
                .is_some_and(|n| n.kind() == "string")
        {
            has_ambient_root = true;
            aug_spans.push(node_span(node));
            continue;
        }
        if node.kind() == "ambient_declaration" {
            let txt = node_text(node, source).trim_start();
            let is_global = node
                .named_child(0)
                .is_some_and(|prop| node_text(prop, source) == "global")
                || txt.starts_with("declare global");
            if is_global {
                has_ambient_root = true;
                aug_spans.push(node_span(node));
                continue;
            }
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            stack.push(ch);
        }
    }
    let p_str = path.as_str();
    let is_non_test_dts = !ir.role.is_test()
        && (p_str.ends_with(".d.ts") || p_str.ends_with(".d.mts") || p_str.ends_with(".d.cts"));

    let push_marker = |sym: &mut kndo_model::Symbol, name: &'static str| {
        let mk = SmolStr::new_static(name);
        if !sym.markers.iter().any(|m| m.name == mk) {
            sym.markers.push(Marker {
                name: mk,
                args: None,
                span: sym.name_span,
            });
        }
    };

    for sym in &mut ir.symbols {
        let in_aug = aug_spans.iter().any(|sp| sp.encloses(sym.span));
        let in_dts_surface = is_non_test_dts
            && (sym.visibility == Visibility::Exported || !has_module_syntax || has_ambient_root);
        if in_aug || in_dts_surface {
            push_marker(sym, "ts:ambient-augmentation");
        }
        if is_non_test_dts && (has_ambient_root || !has_module_syntax) {
            push_marker(sym, "ts:ambient-root");
        }
    }
}

fn extract_hof_callable_wrappers(source: &[u8], root: Node<'_>, ir: &mut FileIR) {
    let mut wrapped_by_span: HashMap<Span, (Vec<Param>, Option<TypeExpr>)> = HashMap::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "variable_declarator"
            && let Some(val) = node.child_by_field_name("value")
            && let Some(info) = unwrap_hof_wrapper_expr(val, source)
        {
            wrapped_by_span.insert(node_span(node), info);
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            stack.push(ch);
        }
    }
    if wrapped_by_span.is_empty() {
        return;
    }
    for sym in &mut ir.symbols {
        if let Some((params, ret_ty)) = wrapped_by_span.remove(&sym.span) {
            if sym.params.is_empty() && !params.is_empty() {
                sym.params = params;
            }
            if sym.return_type.is_none() && ret_ty.is_some() {
                sym.return_type = ret_ty;
            }
            if sym.kind == SymbolKind::Constant {
                sym.kind = SymbolKind::Function;
            }
        }
    }
}

fn unwrap_hof_wrapper_expr(
    mut node: Node<'_>,
    source: &[u8],
) -> Option<(Vec<Param>, Option<TypeExpr>)> {
    let mut collected_type_args: Vec<TypeExpr> = Vec::new();
    let mut saw_wrapper = false;

    loop {
        while node.kind() == "parenthesized_expression" {
            node = node.named_child(0)?;
        }
        if node.kind() == "call_expression" {
            let func = node.child_by_field_name("function")?;
            if func.kind() == "member_expression"
                && let Some(prop) = func.child_by_field_name("property")
                && crate::builtins::ts().has_universal_member(node_text(prop, source).trim())
            {
                return None;
            }
            let args = node.child_by_field_name("arguments")?;
            let mut ac = args.walk();
            let mut arg_nodes = args.named_children(&mut ac);
            let mut arg0 = arg_nodes.next()?;
            if let Some(arg1) = arg_nodes.next()
                && (arg_nodes.next().is_some()
                    || !matches!(
                        arg1.kind(),
                        "arrow_function" | "function_expression" | "identifier"
                    ))
            {
                return None;
            }
            while arg0.kind() == "parenthesized_expression" {
                arg0 = arg0.named_child(0)?;
            }
            if !matches!(
                arg0.kind(),
                "arrow_function" | "function_expression" | "generator_function" | "call_expression"
            ) {
                return None;
            }
            if let Some(type_args) = node.child_by_field_name("type_arguments") {
                let mut tc = type_args.walk();
                let mut layer_types = Vec::new();
                for ta in type_args.named_children(&mut tc) {
                    if let Some(pt) = parse_ts_type(ta, source) {
                        layer_types.push(pt);
                    }
                }
                if !layer_types.is_empty() {
                    collected_type_args = layer_types;
                }
            }
            saw_wrapper = true;
            node = arg0;
            continue;
        }
        break;
    }

    if !saw_wrapper
        || !matches!(
            node.kind(),
            "arrow_function" | "function_expression" | "generator_function"
        )
    {
        return None;
    }

    let mut params = Vec::new();
    if let Some(fp) = node.child_by_field_name("parameters") {
        let mut c = fp.walk();
        for ch in fp.named_children(&mut c) {
            if matches!(ch.kind(), "required_parameter" | "optional_parameter") {
                let name = ch
                    .child_by_field_name("pattern")
                    .or_else(|| ch.child_by_field_name("name"))
                    .map(|n| node_text(n, source).trim())
                    .unwrap_or("");
                let ty = ch
                    .child_by_field_name("type")
                    .and_then(|t| parse_ts_type(t.named_child(0).unwrap_or(t), source));
                params.push(Param {
                    name: SmolStr::new(name),
                    ty,
                });
            }
        }
    } else if node.kind() == "arrow_function"
        && let Some(p) = node.child_by_field_name("parameter")
    {
        params.push(Param {
            name: SmolStr::new(node_text(p, source).trim()),
            ty: None,
        });
    }

    if collected_type_args.len() == 1 {
        if let Some(p0) = params.first_mut()
            && p0.ty.is_none()
        {
            p0.ty = Some(collected_type_args[0].clone());
        }
    } else if collected_type_args.len() >= 2 {
        let first_is_builtin = collected_type_args[0].qualifier.is_none()
            && crate::builtins::ts().has_type(&collected_type_args[0].name);
        let (p0_ty, p1_ty) = if first_is_builtin {
            (&collected_type_args[1], &collected_type_args[0])
        } else {
            (&collected_type_args[0], &collected_type_args[1])
        };
        if let Some(p0) = params.first_mut()
            && p0.ty.is_none()
        {
            p0.ty = Some(p0_ty.clone());
        }
        if let Some(p1) = params.get_mut(1)
            && p1.ty.is_none()
        {
            p1.ty = Some(p1_ty.clone());
        }
    }

    let ret_ty = node
        .child_by_field_name("return_type")
        .and_then(|rt| parse_ts_return_type_node(rt, source));

    if params.is_empty() && ret_ty.is_none() && collected_type_args.is_empty() {
        return None;
    }

    Some((params, ret_ty))
}

fn extract_jsdoc_deprecated_markers(source: &[u8], root: Node<'_>, ir: &mut FileIR) {
    if !source.windows(11).any(|w| w == b"@deprecated") {
        return;
    }
    let mut node_by_span: HashMap<Span, Node<'_>> = HashMap::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        node_by_span.entry(node_span(node)).or_insert(node);
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            stack.push(ch);
        }
    }

    for sym in &mut ir.symbols {
        let Some(&decl_node) = node_by_span.get(&sym.span) else {
            continue;
        };
        if has_leading_deprecated_jsdoc(decl_node, source) {
            let mk = SmolStr::new_static("deprecated");
            if !sym.markers.iter().any(|m| m.name == mk) {
                sym.markers.push(Marker {
                    name: mk,
                    args: None,
                    span: sym.name_span,
                });
            }
        }
    }
}

fn has_leading_deprecated_jsdoc(decl_node: Node<'_>, source: &[u8]) -> bool {
    let mut candidates = vec![decl_node];
    let mut cur = decl_node.parent();
    while let Some(p) = cur {
        if matches!(
            p.kind(),
            "lexical_declaration"
                | "variable_declaration"
                | "export_statement"
                | "ambient_declaration"
        ) {
            candidates.push(p);
            cur = p.parent();
        } else {
            break;
        }
    }
    for n in candidates {
        let mut prev = n.prev_named_sibling();
        while let Some(sib) = prev {
            match sib.kind() {
                "comment" => {
                    let txt = node_text(sib, source).trim();
                    if txt.starts_with("/**") && contains_deprecated_tag(txt) {
                        return true;
                    }
                    prev = sib.prev_named_sibling();
                }
                "decorator" => {
                    prev = sib.prev_named_sibling();
                }
                _ => break,
            }
        }
    }
    false
}

/// A decorator on a class member sits beside the member in the class body,
/// and one on an exported class in front of `export`, outside the decorated
/// declaration's span. What the decorator refers to is code of that
/// declaration and goes with it.
fn enclose_decorator_refs(root: Node<'_>, ir: &mut FileIR) {
    let decl_at: HashMap<(u32, u32), DeclIdx> = ir
        .symbols
        .iter()
        .enumerate()
        .map(|(i, s)| ((s.span.start, s.span.end), DeclIdx(i as u32)))
        .collect();
    let mut decorated: Vec<(Span, DeclIdx)> = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let mut pending: Vec<Span> = Vec::new();
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "decorator" => pending.push(node_span(child)),
                "comment" => {}
                _ => {
                    let at = (child.start_byte() as u32, child.end_byte() as u32);
                    if let Some(&decl) = decl_at.get(&at) {
                        decorated.extend(pending.iter().map(|&span| (span, decl)));
                    }
                    pending.clear();
                }
            }
            stack.push(child);
        }
    }
    for r in &mut ir.references {
        if let Some(&(_, decl)) = decorated.iter().find(|(span, _)| span.encloses(r.span)) {
            r.enclosing = Some(decl);
        }
    }
}

fn contains_deprecated_tag(jsdoc: &str) -> bool {
    let mut rest = jsdoc;
    while let Some(pos) = rest.find("@deprecated") {
        let after = &rest[pos + "@deprecated".len()..];
        let boundary_ok = after
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
        if boundary_ok {
            return true;
        }
        rest = after;
    }
    false
}

fn parse_ts_type_or_expr(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    parse_ts_type(node, source).or_else(|| parse_ts_expr_type_name(node, source))
}

fn parse_ts_mapped_object_type(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    let mut c = node.walk();
    for ch in node.named_children(&mut c) {
        if ch.kind() == "index_signature" {
            let mut ic = ch.walk();
            let has_mapped = ch
                .named_children(&mut ic)
                .any(|sub| sub.kind() == "mapped_type_clause");
            if has_mapped && let Some(ty_ann) = ch.child_by_field_name("type") {
                let inner = ty_ann.named_child(0).unwrap_or(ty_ann);
                if let Some(val_ty) = parse_ts_type(inner, source) {
                    return Some(val_ty);
                }
            }
        }
    }
    None
}

fn parse_ts_return_type_node(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    match node.kind() {
        "type_annotation" => node.named_child(0).and_then(|n| parse_ts_type(n, source)),
        "type_predicate_annotation" => node
            .named_child(0)
            .and_then(|p| p.child_by_field_name("type"))
            .and_then(|t| parse_ts_type(t, source)),
        "type_predicate" => node
            .child_by_field_name("type")
            .and_then(|t| parse_ts_type(t, source)),
        _ => parse_ts_type(node, source),
    }
}

fn parse_ts_function_type(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    let mut args = Vec::new();
    let mut param_count = 0usize;
    if let Some(fp) = node.child_by_field_name("parameters") {
        let mut c = fp.walk();
        for ch in fp.named_children(&mut c) {
            if matches!(ch.kind(), "required_parameter" | "optional_parameter") {
                param_count += 1;
                let p_ty = ch
                    .child_by_field_name("type")
                    .and_then(|t| parse_ts_type(t.named_child(0).unwrap_or(t), source))
                    .unwrap_or_else(TypeExpr::unknown);
                args.push(p_ty);
            }
        }
    }
    if let Some(rt) = node
        .child_by_field_name("return_type")
        .and_then(|n| parse_ts_return_type_node(n, source))
    {
        if param_count == 0 {
            // Preserve parameter index isolation: 0-arg functions place an empty Tuple at index 0
            // before the return type so `extract_callback_param_from_type` never reads return as P0.
            args.push(TypeExpr {
                name: SmolStr::new_static(""),
                qualifier: None,
                args: Vec::new(),
                kind: TypeExprKind::Tuple,
            });
        }
        args.push(rt);
    }
    Some(TypeExpr {
        name: SmolStr::new_static("Function"),
        qualifier: None,
        args,
        kind: TypeExprKind::Function,
    })
}

fn collect_ts_callback_hints(
    root: Node<'_>,
    source: &[u8],
    bindings: &[LocalBindingSummary],
) -> Vec<CallbackParamHint> {
    let mut by_span: HashMap<Span, &LocalBindingSummary> = HashMap::new();
    for b in bindings {
        if !b.has_declared_type {
            by_span.insert(b.name_span, b);
        }
    }
    if by_span.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "variable_declarator" => {
                if let (Some(ty_ann), Some(val)) = (
                    node.child_by_field_name("type"),
                    node.child_by_field_name("value"),
                ) && let Some(container_ty) =
                    parse_ts_type(ty_ann.named_child(0).unwrap_or(ty_ann), source)
                {
                    let mut member_path = Vec::new();
                    collect_ts_type_member_hints(
                        val,
                        &container_ty,
                        &mut member_path,
                        source,
                        &by_span,
                        &mut out,
                    );
                }
            }
            "as_expression" | "satisfies_expression" => {
                if let (Some(expr), Some(ty_node)) = (node.named_child(0), node.named_child(1))
                    && let Some(container_ty) = parse_ts_type(ty_node, source)
                {
                    let mut member_path = Vec::new();
                    collect_ts_type_member_hints(
                        expr,
                        &container_ty,
                        &mut member_path,
                        source,
                        &by_span,
                        &mut out,
                    );
                }
            }
            "return_statement" => {
                if let Some(expr) = node.named_child(0)
                    && let Some(ret_ty) = enclosing_ts_return_type(node, source)
                {
                    let mut member_path = Vec::new();
                    collect_ts_type_member_hints(
                        expr,
                        &ret_ty,
                        &mut member_path,
                        source,
                        &by_span,
                        &mut out,
                    );
                }
            }
            "call_expression" => {
                if let Some(args) = node.child_by_field_name("arguments") {
                    let ref_span = node_span(node);
                    let mut c = args.walk();
                    for (arg_idx, mut arg) in args.named_children(&mut c).enumerate() {
                        while arg.kind() == "parenthesized_expression" {
                            if let Some(inner) = arg.named_child(0) {
                                arg = inner;
                            } else {
                                break;
                            }
                        }
                        if matches!(arg.kind(), "arrow_function" | "function_expression") {
                            for (param_idx, param_span) in ts_callback_param_slots(arg) {
                                if let Some(b) = by_span.get(&param_span) {
                                    out.push(CallbackParamHint {
                                        local_id: b.local_id,
                                        source: CallbackHintSource::CallArg {
                                            ref_span,
                                            arg_index: arg_idx as u16,
                                        },
                                        param_index: param_idx,
                                    });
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
            stack.push(ch);
        }
    }

    out
}

fn collect_ts_type_member_hints(
    mut expr: Node<'_>,
    container_type: &TypeExpr,
    member_path: &mut Vec<SmolStr>,
    source: &[u8],
    by_span: &HashMap<Span, &LocalBindingSummary>,
    out: &mut Vec<CallbackParamHint>,
) {
    while expr.kind() == "parenthesized_expression" {
        let Some(inner) = expr.named_child(0) else {
            return;
        };
        expr = inner;
    }
    match expr.kind() {
        "arrow_function" | "function_expression" | "method_definition" => {
            for (param_idx, param_span) in ts_callback_param_slots(expr) {
                if let Some(b) = by_span.get(&param_span) {
                    out.push(CallbackParamHint {
                        local_id: b.local_id,
                        source: CallbackHintSource::TypeMember {
                            container_type: container_type.clone(),
                            member_path: member_path.clone(),
                        },
                        param_index: param_idx,
                    });
                }
            }
        }
        "object" => {
            let mut c = expr.walk();
            for prop in expr.named_children(&mut c) {
                match prop.kind() {
                    "pair" => {
                        if let (Some(key), Some(val)) = (
                            prop.child_by_field_name("key"),
                            prop.child_by_field_name("value"),
                        ) {
                            let key_name = unquote(node_text(key, source)).trim();
                            if !key_name.is_empty() {
                                member_path.push(SmolStr::new(key_name));
                                collect_ts_type_member_hints(
                                    val,
                                    container_type,
                                    member_path,
                                    source,
                                    by_span,
                                    out,
                                );
                                member_path.pop();
                            }
                        }
                    }
                    "method_definition" => {
                        if let Some(name_node) = prop.child_by_field_name("name") {
                            let key_name = unquote(node_text(name_node, source)).trim();
                            if !key_name.is_empty() {
                                member_path.push(SmolStr::new(key_name));
                                collect_ts_type_member_hints(
                                    prop,
                                    container_type,
                                    member_path,
                                    source,
                                    by_span,
                                    out,
                                );
                                member_path.pop();
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn ts_callback_param_slots(fn_node: Node<'_>) -> Vec<(u16, Span)> {
    let mut slots = Vec::new();
    if let Some(fp) = fn_node.child_by_field_name("parameters") {
        let mut c = fp.walk();
        for (idx, ch) in fp.named_children(&mut c).enumerate() {
            if matches!(ch.kind(), "required_parameter" | "optional_parameter")
                && let Some(pat) = ch
                    .child_by_field_name("pattern")
                    .or_else(|| ch.child_by_field_name("name"))
                && pat.kind() == "identifier"
            {
                slots.push((idx as u16, node_span(pat)));
            }
        }
    } else if fn_node.kind() == "arrow_function"
        && let Some(p) = fn_node.child_by_field_name("parameter")
        && p.kind() == "identifier"
    {
        slots.push((0, node_span(p)));
    }
    slots
}

fn enclosing_ts_return_type(ret_stmt: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    let mut cur = ret_stmt.parent();
    while let Some(n) = cur {
        if matches!(
            n.kind(),
            "function_declaration"
                | "function_expression"
                | "arrow_function"
                | "generator_function_declaration"
                | "generator_function"
                | "method_definition"
        ) {
            return n
                .child_by_field_name("return_type")
                .and_then(|rt| parse_ts_return_type_node(rt, source));
        }
        cur = n.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use kndo_syntax::extract_file;

    #[test]
    fn ts_dts_declare_namespace_module_and_private_namespace_visibility() {
        let lang = TypeScriptLanguage::new();
        let src = br#"
declare namespace Foo {
  interface Bar { x: string; }
  type Baz = Bar;
  function qux(): void;
  const VERSION: string;
}

declare module "fastify" {
  interface FastifyRequest {
    userId?: string;
  }
  const pluginFlag: boolean;
}

export namespace ExportedNs {
  interface Visible { ok: boolean; }
}

declare namespace OuterNs {
  namespace NestedNs {
    interface NestedItem { id: number; }
  }
}

namespace LocalPrivateNs {
  interface Hidden {}
  export interface InnerExported {}
  namespace InnerPrivate {
    interface HiddenInner {}
  }
}
"#;
        let ir = extract_file(&lang, &ProjectPath::new("types/global.d.ts"), src).unwrap();
        let vis_of = |name: &str| -> Visibility {
            ir.symbols
                .iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("missing symbol {name}"))
                .visibility
        };
        assert_eq!(vis_of("Bar"), Visibility::Exported);
        assert_eq!(vis_of("Baz"), Visibility::Exported);
        assert_eq!(vis_of("qux"), Visibility::Exported);
        assert_eq!(vis_of("VERSION"), Visibility::Exported);
        assert_eq!(vis_of("FastifyRequest"), Visibility::Exported);
        assert_eq!(vis_of("pluginFlag"), Visibility::Exported);
        assert_eq!(vis_of("Visible"), Visibility::Exported);
        assert_eq!(vis_of("NestedItem"), Visibility::Exported);
        assert_eq!(vis_of("Hidden"), Visibility::File);
        assert_eq!(vis_of("InnerExported"), Visibility::File);
        assert_eq!(vis_of("HiddenInner"), Visibility::File);

        let freq = ir
            .symbols
            .iter()
            .find(|s| s.name == "FastifyRequest")
            .unwrap();
        assert!(
            freq.markers
                .iter()
                .any(|m| m.name == "ts:ambient-augmentation")
        );
    }

    #[test]
    fn ts_jsx_in_js_fallback_and_count_syntax_errors() {
        let lang = TypeScriptLanguage::new();
        let src = br#"
export function App({ title }) {
  return <div className="hero"><h1>{title}</h1></div>;
}
"#;
        let path = ProjectPath::new("src/App.js");
        let ir = extract_file(&lang, &path, src).unwrap();
        assert!(
            ir.unread.is_empty(),
            "expected zero unread spans for JSX in .js: {:?}",
            ir.unread
        );
        assert_eq!(lang.count_syntax_errors(&path, src), Some(0));
    }

    #[test]
    fn ts_umd_bundle_vs_cli_iife_and_roles() {
        let lang = TypeScriptLanguage::new();
        let umd_header = ";(function (global, factory) { typeof exports === 'object' && typeof module !== 'undefined' ? module.exports = factory() : typeof define === 'function' && define.amd ? define(factory) : global.moment = factory(); }(this, (function () {\n";
        let mut umd_body = String::from(umd_header);
        for i in 0..320 {
            umd_body.push_str(&format!("  var item_{i} = {i};\n"));
        }
        umd_body.push_str("  return {};\n})));\n");
        assert_eq!(
            lang.file_role(&ProjectPath::new("moment.js"), umd_body.as_bytes()),
            FileRole::Generated
        );

        let mut cjs_bundle = String::from(
            "(function(modules) { function req(id) { var module = { i: id, l: false, exports: {} }; modules[id].call(module.exports, module, module.exports, req); return module.exports; }\n",
        );
        for i in 0..120 {
            cjs_bundle.push_str(&format!("  var m_{i} = {i};\n"));
        }
        cjs_bundle.push_str("})({});\n");
        assert_eq!(
            lang.file_role(&ProjectPath::new("dist/bundle.js"), cjs_bundle.as_bytes()),
            FileRole::Generated
        );

        let cli_iife = br#"#!/usr/bin/env node
const cli = require("../lib/cli");
(async function main() {
  process.exitCode = await cli.execute(process.argv);
})();
"#;
        assert_eq!(
            lang.file_role(&ProjectPath::new("bin/eslint.js"), cli_iife),
            FileRole::Production
        );

        assert_eq!(
            lang.file_role(&ProjectPath::new("src/index.test-d.ts"), b""),
            FileRole::Test
        );
        assert_eq!(
            lang.file_role(&ProjectPath::new("codemod/__testfixtures__/a.ts"), b""),
            FileRole::Fixture
        );
        assert_eq!(
            lang.file_role(&ProjectPath::new("examples/basic/app.ts"), b""),
            FileRole::Example
        );
        assert_eq!(
            lang.file_role(&ProjectPath::new("website/worker/docs.ts"), b""),
            FileRole::Production
        );
        assert_eq!(
            lang.file_role(&ProjectPath::new("docs/guide/demo.ts"), b""),
            FileRole::Docs
        );
    }

    #[test]
    fn ts_destructured_default_cjs_hof_wrapper_deprecated_and_types() {
        let lang = TypeScriptLanguage::new();
        let src = br#"
/**
 * @deprecated Use newFn instead
 */
export function oldFn() {}

export const { handlers: { GET, POST }, auth } = createAuth();
const { loadable } = makeExports();
export default loadable;

export const Comp = wrapRef<HTMLDivElement, Props>((props, ref): JSX.Element => {
  return <div />;
});
export const Single = wrapMemo<Props>((props): JSX.Element => {
  return <div />;
});
export const Arr = items.map((x) => x);

export type FnType<T> = (issue: T) => string;
export type Inter = Foo & Bar;
export type Cond<T> = T extends Foo ? Bar : never;
export type Mapped<T> = { [K in keyof T]: Wrapper };
export type Lookup = Obj["prop"];
export type Keys = keyof Obj;
"#;
        let ir = extract_file(&lang, &ProjectPath::new("src/mod.tsx"), src).unwrap();
        let old_fn = ir.symbols.iter().find(|s| s.name == "oldFn").unwrap();
        assert!(old_fn.markers.iter().any(|m| m.name == "deprecated"));

        for name in ["GET", "POST", "auth", "loadable"] {
            let sym = ir
                .symbols
                .iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("missing destructured symbol {name}"));
            assert_eq!(
                sym.visibility,
                Visibility::Exported,
                "symbol {name} visibility"
            );
        }
        let loadable = ir.symbols.iter().find(|s| s.name == "loadable").unwrap();
        assert_eq!(loadable.exported_as.as_deref(), Some("default"));

        let comp = ir.symbols.iter().find(|s| s.name == "Comp").unwrap();
        assert_eq!(comp.kind, SymbolKind::Function);
        assert_eq!(
            comp.params
                .first()
                .and_then(|p| p.ty.as_ref())
                .map(|t| t.name.as_str()),
            Some("Props")
        );
        let single = ir.symbols.iter().find(|s| s.name == "Single").unwrap();
        assert_eq!(single.kind, SymbolKind::Function);
        assert_eq!(
            single
                .params
                .first()
                .and_then(|p| p.ty.as_ref())
                .map(|t| t.name.as_str()),
            Some("Props")
        );
        let arr = ir.symbols.iter().find(|s| s.name == "Arr").unwrap();
        assert_eq!(arr.kind, SymbolKind::Constant);

        let fn_type = ir.symbols.iter().find(|s| s.name == "FnType").unwrap();
        assert_eq!(
            fn_type
                .declared_type
                .as_ref()
                .map(|t| (t.kind, t.args.len())),
            Some((TypeExprKind::Function, 2))
        );
        let inter = ir.symbols.iter().find(|s| s.name == "Inter").unwrap();
        assert_eq!(
            inter.declared_type.as_ref().map(|t| (t.kind, t.args.len())),
            Some((TypeExprKind::Intersection, 2))
        );
        let cond = ir.symbols.iter().find(|s| s.name == "Cond").unwrap();
        assert_eq!(
            cond.declared_type.as_ref().map(|t| t.name.as_str()),
            Some("Bar")
        );
        let mapped = ir.symbols.iter().find(|s| s.name == "Mapped").unwrap();
        assert_eq!(
            mapped.declared_type.as_ref().map(|t| t.name.as_str()),
            Some("Wrapper")
        );
        let lookup = ir.symbols.iter().find(|s| s.name == "Lookup").unwrap();
        assert_eq!(
            lookup.declared_type.as_ref().map(|t| t.name.as_str()),
            Some("Obj")
        );
        let keys = ir.symbols.iter().find(|s| s.name == "Keys").unwrap();
        assert_eq!(
            keys.declared_type.as_ref().map(|t| t.name.as_str()),
            Some("Obj")
        );
    }

    #[test]
    fn ts_anonymous_cjs_object_methods_unextracted_while_named_cjs_object_methods_owned() {
        let lang = TypeScriptLanguage::new();
        let anon_src = br#"
function sharedHelper() { return 1; }
module.exports = {
  meta: {},
  create(context) {
    function innerHelper() { return sharedHelper(); }
    return { fn: innerHelper };
  }
};
"#;
        let anon_ir = extract_file(&lang, &ProjectPath::new("lib/rules/r.js"), anon_src).unwrap();
        assert!(
            !anon_ir.symbols.iter().any(|s| s.name == "create"),
            "anonymous `module.exports = {{ create() {{}} }}` method must not be extracted as unowned Exported symbol: {:?}",
            anon_ir.symbols
        );
        assert!(
            anon_ir
                .references
                .iter()
                .any(|r| r.name == "innerHelper" && r.enclosing.is_none()),
            "references directly inside unextracted anonymous object method must remain file-level (`enclosing: None`): {:?}",
            anon_ir.references
        );

        let named_src = br#"
const cli = {
  async execute(argv) { return argv.length; }
};
module.exports = cli;
"#;
        let named_ir = extract_file(&lang, &ProjectPath::new("lib/cli.js"), named_src).unwrap();
        let cli_idx = named_ir
            .symbols
            .iter()
            .position(|s| s.name == "cli")
            .expect("named CJS object `cli`");
        let exec_sym = named_ir
            .symbols
            .iter()
            .find(|s| s.name == "execute")
            .expect("owned method `execute` on named CJS object `cli`");
        assert_eq!(exec_sym.owner, Some(DeclIdx(cli_idx as u32)));
        assert_eq!(exec_sym.visibility, Visibility::Exported);
    }
}
