use kndo_model::{
    DeclIdx, FileIR, Import, ImportBinding, ImportResolution, ImportShape, ImportTiming,
    LanguageSemantics, ProjectPath, Receiver, Relation, RelationKind, SymbolKind, TypeExpr,
    TypeExprKind, Visibility, VisibilityModel,
};
use kndo_syntax::extract::{node_span, node_text};
use kndo_syntax::{CompiledQueries, Language, QuerySetSource, ResolveContext, SyntaxProfile};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::collections::BTreeMap;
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

    fn extensions(&self) -> &'static [&'static str] {
        &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"]
    }

    fn grammar_for(&self, path: &ProjectPath) -> tree_sitter::Language {
        if Self::is_tsx(path) {
            tree_sitter_typescript::LANGUAGE_TSX.into()
        } else {
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
        }
    }

    fn queries_for(&self, path: &ProjectPath) -> &CompiledQueries {
        static TS_QUERIES_CACHE: OnceLock<CompiledQueries> = OnceLock::new();
        static TSX_QUERIES_CACHE: OnceLock<CompiledQueries> = OnceLock::new();
        if Self::is_tsx(path) {
            TSX_QUERIES_CACHE.get_or_init(|| {
                CompiledQueries::compile(&self.grammar_for(path), TS_QUERIES).expect(
                    "built-in TSX .scm queries must match tree-sitter-typescript TSX grammar",
                )
            })
        } else {
            TS_QUERIES_CACHE.get_or_init(|| {
                CompiledQueries::compile(&self.grammar_for(path), TS_QUERIES)
                    .expect("built-in TS .scm queries must match tree-sitter-typescript TS grammar")
            })
        }
    }

    fn query_source_hash(&self, _path: &ProjectPath) -> [u8; 32] {
        TS_QUERIES.source_hash()
    }

    fn semantics(&self) -> LanguageSemantics {
        LanguageSemantics {
            ecosystem: Some("npm"),
            visibility_model: VisibilityModel::ExplicitExport,
            visibility_ladder: &[Visibility::Owner, Visibility::File, Visibility::Exported],
            has_load_time_cycles: true,
            contract_type_members_are_surface: true,
            namespace_is_value: true,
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
        }
    }

    fn is_test_file(&self, path: &ProjectPath) -> bool {
        let s = path.as_str();
        for seg in ["__tests__/", "test/", "tests/"] {
            if s.starts_with(seg) || s.contains(&format!("/{seg}")) {
                return true;
            }
        }
        s.contains(".test.") || s.contains(".spec.")
    }

    fn path_member_kinds(&self) -> &'static [&'static str] {
        &["nested_type_identifier", "nested_identifier"]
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
        15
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
            return decl_node.parent().is_some_and(|p| p.kind() != "class_body");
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
        // Top-level or namespace-exported declaration wrapped in `export_statement` / `ambient_declaration`?
        let mut cur = decl_node.parent();
        for _ in 0..3 {
            if let Some(p) = cur {
                match p.kind() {
                    "export_statement" | "ambient_declaration" => return Visibility::Exported,
                    "lexical_declaration" | "variable_declaration" => cur = p.parent(),
                    _ => break,
                }
            } else {
                break;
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
                    if let Some(imp) = parse_dynamic_import_or_require(node, source) {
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
        // 1. Relative import (`./foo`, `../bar`)
        if specifier.starts_with('.') {
            // Strip Vite/bundler query suffixes like `?raw`, `?url`, `?worker`.
            let clean_spec = specifier.split('?').next().unwrap_or(specifier);
            let base_dir = ProjectPath::new(from_file.dir());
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
            if unit.ecosystem != "npm" {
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
        if !ir.is_generated && is_generated_or_minified_js(path, source) {
            ir.is_generated = true;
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

        // Mark `export default function Foo` / `export default class Foo` with `exported_as = "default"`.
        let mut cursor2 = root.walk();
        for child in root.named_children(&mut cursor2) {
            if child.kind() != "export_statement" {
                continue;
            }
            let txt = node_text(child, source);
            if txt.starts_with("export default ") {
                let sp = node_span(child);
                for sym in &mut ir.symbols {
                    if sym.owner.is_none() && sp.encloses(sym.name_span) {
                        sym.visibility = Visibility::Exported;
                        sym.exported_as = Some(SmolStr::new_static("default"));
                    }
                }
            }
        }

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
            let mut c = node.walk();
            for child in node.named_children(&mut c) {
                if let Some(t) = parse_ts_type(child, source) {
                    return Some(t);
                }
            }
            None
        }
        "type_query" => node
            .named_child(0)
            .and_then(|n| parse_ts_expr_type_name(n, source)),
        "object_type" => None,
        "function_type" => Some(TypeExpr {
            name: SmolStr::new_static("Function"),
            qualifier: None,
            args: Vec::new(),
            kind: TypeExprKind::Function,
        }),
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

fn parse_dynamic_import_or_require(node: Node<'_>, source: &[u8]) -> Option<Import> {
    let func = node.child_by_field_name("function")?;
    let func_text = node_text(func, source);
    if !matches!(func_text, "import" | "require") {
        return None;
    }
    let args = node.child_by_field_name("arguments")?;
    let first_arg = args.named_child(0)?;
    if first_arg.kind() != "string" {
        return None;
    }
    let spec = unquote(node_text(first_arg, source));
    if spec.is_empty() {
        return None;
    }
    if func_text == "require"
        && let Some(parent) = node.parent()
    {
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
    if p.ends_with(".min.js")
        || p.ends_with(".min.mjs")
        || p.ends_with(".min.cjs")
        || p.contains(".docset/")
    {
        return true;
    }
    let Ok(text) = std::str::from_utf8(source) else {
        return false;
    };
    let in_docs_js = p.starts_with("docs/js/") || p.contains("/docs/js/");
    for line in text.lines().take(15) {
        if line.contains("// Jazzy -") || line.contains("github.com/realm/jazzy") {
            return true;
        }
        if in_docs_js
            && (line.contains("typeahead.js")
                || line.contains("jQuery")
                || line.contains("lunrjs.com"))
        {
            return true;
        }
    }
    if matches!(path.extension(), Some("js" | "mjs" | "cjs")) {
        let mut line_count = 0usize;
        let mut max_line = 0usize;
        for line in text.lines() {
            line_count += 1;
            if line.len() > max_line {
                max_line = line.len();
            }
            if line_count > 50 {
                break;
            }
        }
        if line_count <= 50 && max_line > 4000 {
            return true;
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
    for sym in &mut ir.symbols {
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

    // 5. In test files, `this` inside anonymous test-runner hooks (`describe`, `it`, `test`,
    //    `before`, `beforeEach`, `after`, `afterEach`) is the runner's external `Context`.
    if ir.is_test_file
        && ir
            .references
            .iter()
            .any(|r| matches!(r.receiver, Receiver::SelfType(None)))
    {
        let mut hook_spans: Vec<kndo_model::Span> = Vec::new();
        let mut hstack = vec![root];
        while let Some(node) = hstack.pop() {
            if node.kind() == "call_expression"
                && let Some(func) = node.child_by_field_name("function")
                && matches!(
                    node_text(func, source).trim(),
                    "describe"
                        | "context"
                        | "suite"
                        | "it"
                        | "specify"
                        | "test"
                        | "before"
                        | "beforeEach"
                        | "after"
                        | "afterEach"
                )
            {
                hook_spans.push(node_span(node));
            }
            let mut wc = node.walk();
            for ch in node.named_children(&mut wc) {
                hstack.push(ch);
            }
        }
        if !hook_spans.is_empty() {
            for r in &mut ir.references {
                if matches!(r.receiver, Receiver::SelfType(None))
                    && hook_spans.iter().any(|sp| sp.encloses(r.span))
                {
                    r.receiver = Receiver::Type(TypeExpr::builtin("object"));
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
