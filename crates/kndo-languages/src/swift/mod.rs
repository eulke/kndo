use kndo_model::{
    CallbackHintSource, CallbackParamHint, DeclIdx, FileIR, FileRole, Import, ImportResolution,
    ImportShape, ImportTiming, LanguageSemantics, LivenessRule, Marker, ProjectPath, RuleEffect,
    RuleTrigger, Span, SymbolKind, TypeExpr, TypeExprKind, Visibility, VisibilityModel,
};
use kndo_syntax::extract::{node_span, node_text};
use kndo_syntax::{
    CompiledQueries, Language, LocalBindingSummary, QuerySetSource, ResolveContext, SyntaxProfile,
};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use tree_sitter::Node;

const SWIFT_QUERIES: QuerySetSource = QuerySetSource {
    scopes: include_str!("scopes.scm"),
    symbols: include_str!("symbols.scm"),
    refs: include_str!("refs.scm"),
};

pub struct SwiftLanguage;

impl SwiftLanguage {
    pub fn new() -> Self {
        Self
    }
}

impl Default for SwiftLanguage {
    fn default() -> Self {
        Self::new()
    }
}

impl Language for SwiftLanguage {
    fn id(&self) -> &'static str {
        "swift"
    }

    fn name(&self) -> &'static str {
        "Swift"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["swift"]
    }

    fn comment(&self) -> Option<kndo_syntax::Comment> {
        Some(kndo_syntax::Comment {
            opens: "//",
            closes: None,
        })
    }

    fn grammar_for(&self, _path: &ProjectPath) -> tree_sitter::Language {
        tree_sitter_swift::LANGUAGE.into()
    }

    fn queries_for(&self, path: &ProjectPath) -> &CompiledQueries {
        static QUERIES: OnceLock<CompiledQueries> = OnceLock::new();
        QUERIES.get_or_init(|| {
            CompiledQueries::compile(&self.grammar_for(path), SWIFT_QUERIES)
                .expect("built-in Swift .scm queries must match tree-sitter-swift grammar")
        })
    }

    fn query_source_hash(&self, _path: &ProjectPath) -> [u8; 32] {
        SWIFT_QUERIES.source_hash()
    }

    fn syntax_profile(&self) -> SyntaxProfile {
        SyntaxProfile {
            ident_kinds: &["simple_identifier", "type_identifier"],
            unwrap_expr_kinds: &[
                "tuple_expression",
                "as_expression",
                "try_expression",
                "await_expression",
            ],
            type_receiver_kinds: &["user_type"],
            pruned_ref_kinds: &[
                "comment",
                "multiline_comment",
                "line_str_text",
                "multi_line_str_text",
                "import_declaration",
                "value_argument_label",
            ],
            self_keywords: &["self", "Self"],
            super_keywords: &["super"],
            blank_idents: &["_"],
            non_ref_fields: &[
                ("value_argument", "name"),
                ("tuple_expression", "name"),
                ("parameter", "external_name"),
            ],
            branch_kinds: &[
                "if_statement",
                "guard_statement",
                "for_statement",
                "while_statement",
                "repeat_while_statement",
                "switch_entry",
                "catch_block",
                "ternary_expression",
            ],
            branch_operators: &["&&", "||", "??"],
            path_member_kinds: &[],
            unwrap_container_expr_kinds: &[],
        }
    }

    fn semantics(&self) -> LanguageSemantics {
        LanguageSemantics {
            ecosystem: Some("swift"),
            visibility_model: VisibilityModel::ExplicitExport,
            visibility_ladder: &[
                Visibility::Owner,
                Visibility::File,
                Visibility::Unit,
                Visibility::Exported,
            ],
            co_compiles_namespace: true,
            implicit_external_qualifiers: true,
            cross_import_extensions: true,
            strict_signature_visibility: true,
            ..LanguageSemantics::default()
        }
    }

    fn ignored_dirs(&self) -> &'static [&'static str] {
        &[".build", ".swiftpm", "DerivedData"]
    }

    fn transparent_member_wrappers(&self) -> &'static [&'static str] {
        &[
            "first",
            "last",
            "get",
            "filter",
            "sorted",
            "reversed",
            "dropFirst",
            "dropLast",
        ]
    }

    fn extractor_version(&self) -> u32 {
        4
    }

    fn needs_syntax_recovery(&self, source: &[u8]) -> bool {
        source.windows(6).any(|w| w == b"unsafe")
    }

    fn recover_parse_source(&self, source: &[u8]) -> Option<Vec<u8>> {
        recover_swift_unsafe_expr(source)
    }

    fn collect_callback_hints(
        &self,
        root: Node<'_>,
        source: &[u8],
        bindings: &[LocalBindingSummary],
    ) -> Vec<CallbackParamHint> {
        collect_swift_callback_hints(root, source, bindings)
    }

    fn normalize_ident<'a>(&self, raw: &'a str) -> &'a str {
        raw.strip_prefix('`')
            .and_then(|s| s.strip_suffix('`'))
            .unwrap_or(raw)
    }

    fn is_non_ref_node(&self, node: Node<'_>, source: &[u8]) -> bool {
        if let Some(parent) = node.parent()
            && parent.kind() == "navigation_suffix"
            && matches!(node_text(node, source), "Type" | "Protocol")
        {
            return true;
        }
        is_swift_non_ref_attribute_node(node, source)
    }

    fn unwrap_expr<'t>(&self, node: Node<'t>) -> Option<Node<'t>> {
        match node.kind() {
            "prefix_expression" => {
                let op = node.child_by_field_name("operation")?;
                // Leading-dot `.case` is an implicit member expression, not a wrapper.
                if op.kind() == "." {
                    return None;
                }
                node.child_by_field_name("target")
            }
            "postfix_expression" => node
                .child_by_field_name("target")
                .or_else(|| node.named_child(0)),
            _ => None,
        }
    }

    fn implicit_scope_bindings(
        &self,
        scope_node: Node<'_>,
        source: &[u8],
    ) -> Vec<(SmolStr, Span, Option<TypeExpr>)> {
        collect_swift_implicit_bindings(scope_node, source)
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
                    attached_line_prefixes: &["///", "//", "@"],
                    block_comments: true,
                    leading_wrapper_keywords: &[],
                },
            ),
            kndo_model::Check::InternalOnly => {
                let (repl, label) = match req.target_visibility {
                    Some(Visibility::File) => ("private", "`private`"),
                    _ => ("", "`internal`"),
                };
                propose_replace_header_keyword(
                    req,
                    &["open", "public"],
                    repl,
                    format!("narrow visibility of `{}` to {label}", req.symbol.name),
                    kndo_model::FixSafety::Safe,
                )
            }
            kndo_model::Check::PrivateTypeLeak => {
                propose_promote_visibility(req, &["private", "fileprivate", "internal"], "public ")
            }
            _ => None,
        }
    }

    fn file_role(&self, path: &ProjectPath, _source: &[u8]) -> FileRole {
        let name = path.file_name();
        let s = path.as_str();
        if s.contains(".docc/") || s.ends_with(".docc") {
            return FileRole::Docs;
        }
        if s.starts_with("Benchmarks/") || s.contains("/Benchmarks/") {
            return FileRole::Bench;
        }
        if s.starts_with("Examples/") || s.contains("/Examples/") {
            return FileRole::Example;
        }
        if name.ends_with("Tests.swift")
            || name.ends_with("Test.swift")
            || s.starts_with("Tests/")
            || s.contains("/Tests/")
        {
            FileRole::Test
        } else {
            FileRole::Production
        }
    }

    fn is_builtin_type(&self, name: &str) -> bool {
        crate::builtins::swift().has_type(name)
    }

    fn is_builtin_value(&self, name: &str) -> bool {
        crate::builtins::swift().has_value(name)
    }

    fn is_stdlib(&self, specifier: &str) -> bool {
        crate::builtins::swift().has_stdlib(specifier)
    }

    fn namespace_for(&self, path: &ProjectPath, _source: &[u8], _root: Node<'_>) -> Vec<SmolStr> {
        let s = path.as_str();
        // Package.swift and Package@swift-*.swift are their own manifest scopes.
        if is_swift_package_manifest(path.file_name()) {
            return vec![SmolStr::new_static("__manifest__"), SmolStr::new(s)];
        }
        // Standard SPM layout: `Sources/<Target>/...` or `Tests/<Target>/...`
        let segs: Vec<&str> = s.split('/').collect();
        for (i, &seg) in segs.iter().enumerate() {
            if seg == "Sources" && i + 1 < segs.len() && !segs[i + 1].ends_with(".swift") {
                return vec![SmolStr::new(segs[i + 1])];
            }
            if seg == "Tests" {
                if i + 1 < segs.len() && !segs[i + 1].ends_with(".swift") {
                    return vec![SmolStr::new(segs[i + 1])];
                }
                return vec![SmolStr::new_static("Tests")];
            }
            if seg == "Source" {
                return vec![SmolStr::new_static("Source")];
            }
        }
        // Fallback: share namespace across top-level directory
        let top = segs.first().copied().unwrap_or("root");
        vec![SmolStr::new(top)]
    }

    fn symbol_visibility(
        &self,
        _path: &ProjectPath,
        decl_node: Node<'_>,
        _name: &str,
        source: &[u8],
    ) -> Visibility {
        let mut c = decl_node.walk();
        for ch in decl_node.named_children(&mut c) {
            if ch.kind() == "modifiers" {
                let text = node_text(ch, source);
                for tok in text.split_whitespace() {
                    match tok {
                        "public" | "open" => return Visibility::Exported,
                        "internal" | "package" => return Visibility::Unit,
                        "fileprivate" => return Visibility::File,
                        "private" => {
                            return if is_inside_type_body(decl_node) {
                                Visibility::Owner
                            } else {
                                Visibility::File
                            };
                        }
                        _ => {}
                    }
                }
            }
        }
        // In Swift, members inside `public extension Foo` inherit `public` unless narrowed!
        if let Some(ext_vis) = enclosing_extension_visibility(decl_node, source) {
            return ext_vis;
        }
        // Swift default access level is `internal` (module-wide = `Visibility::Unit`).
        Visibility::Unit
    }

    fn parse_type_expr(&self, node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
        parse_swift_type(node, source)
    }

    fn expr_type_hint(&self, node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
        match node.kind() {
            "line_string_literal" | "multi_line_string_literal" => {
                Some(TypeExpr::builtin("String"))
            }
            "integer_literal" | "hex_literal" | "oct_literal" | "bin_literal" => {
                Some(TypeExpr::builtin("Int"))
            }
            "real_literal" => Some(TypeExpr::builtin("Double")),
            "boolean_literal" => Some(TypeExpr::builtin("Bool")),
            "array_literal" => Some(TypeExpr {
                name: SmolStr::new_static("Array"),
                qualifier: None,
                args: Vec::new(),
                kind: TypeExprKind::Array,
            }),
            "dictionary_literal" => Some(TypeExpr {
                name: SmolStr::new_static("Dictionary"),
                qualifier: None,
                args: Vec::new(),
                kind: TypeExprKind::Map,
            }),
            // Swift constructors are `TypeName(...)` call expressions (uppercase callee).
            "call_expression" => {
                let callee = node.named_child(0)?;
                match callee.kind() {
                    "simple_identifier" => {
                        let name = node_text(callee, source);
                        if name.as_bytes().first().is_some_and(u8::is_ascii_uppercase) {
                            Some(TypeExpr::named(name))
                        } else {
                            None
                        }
                    }
                    "constructor_expression" => callee
                        .named_child(0)
                        .and_then(|t| parse_swift_type(t, source)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn extract_imports(&self, root: Node<'_>, source: &[u8]) -> Vec<Import> {
        let mut out = Vec::new();
        collect_swift_imports(root, source, &mut out);
        out
    }

    fn resolve_import(
        &self,
        specifier: &str,
        _from_file: &ProjectPath,
        ctx: &ResolveContext<'_>,
    ) -> ImportResolution {
        let mod_name = specifier.split('.').next().unwrap_or(specifier).trim();
        if mod_name.is_empty() {
            return ImportResolution::Unresolved;
        }
        if self.is_stdlib(mod_name) {
            return ImportResolution::Stdlib;
        }

        // Match any declared Swift target in `Package.swift` by module name!
        for unit in ctx.units {
            if unit.ecosystem == "swift" && unit.name == mod_name {
                let files = ctx.files_under_dir(unit.root_dir.as_str());
                if !files.is_empty() {
                    let mut hits: SmallVec<[kndo_model::FileId; 1]> = SmallVec::new();
                    hits.extend(files);
                    return ImportResolution::Files(hits);
                }
            }
        }

        // Fallback probe `Sources/<mod_name>`
        let std_dir = format!("Sources/{mod_name}");
        if ctx.dir_exists(&std_dir) {
            let files = ctx.files_under_dir(&std_dir);
            if !files.is_empty() {
                let mut hits: SmallVec<[kndo_model::FileId; 1]> = SmallVec::new();
                hits.extend(files);
                return ImportResolution::Files(hits);
            }
        }

        ImportResolution::ExternalPackage(SmolStr::new(mod_name))
    }

    fn built_in_rules(&self) -> Vec<LivenessRule> {
        vec![
            LivenessRule {
                id: SmolStr::new_static("swift:main"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("main")),
                effect: RuleEffect::ProductionRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("swift:main_entry"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("swift:main_entry")),
                effect: RuleEffect::ProductionRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("swift:objc"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("objc")),
                effect: RuleEffect::ProductionRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("swift:override"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("swift:override")),
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("swift:init"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("swift:init")),
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("swift:manifest"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("swift:manifest")),
                effect: RuleEffect::Exempt,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("swift:result-builder-member"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("swift:result-builder-member")),
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("swift:property-wrapper-member"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("swift:property-wrapper-member")),
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
        ]
    }

    fn post_extract(&self, path: &ProjectPath, source: &[u8], _root: Node<'_>, ir: &mut FileIR) {
        let src_str = std::str::from_utf8(source).unwrap_or("");
        let is_manifest = is_swift_package_manifest(path.file_name());

        // Normalize decorator/attribute marker names first so `@main` checks below match cleanly.
        for sym in &mut ir.symbols {
            for m in &mut sym.markers {
                if m.name.starts_with("swift:") {
                    continue;
                }
                let cleaned = m.name.trim_start_matches('@');
                let head = cleaned.split('(').next().unwrap_or(cleaned).trim();
                m.name = SmolStr::new(head);
            }
        }

        // Track types annotated with `@main`, `@resultBuilder`, and `@propertyWrapper`.
        let mut main_owners: Vec<bool> = vec![false; ir.symbols.len()];
        let mut rb_owner_decls: HashSet<DeclIdx> = HashSet::new();
        let mut rb_owner_names: HashSet<SmolStr> = HashSet::new();
        let mut pw_owner_decls: HashSet<DeclIdx> = HashSet::new();
        let mut pw_owner_names: HashSet<SmolStr> = HashSet::new();
        for (i, s) in ir.symbols.iter().enumerate() {
            if s.markers.iter().any(|m| m.name == "main") {
                main_owners[i] = true;
            }
            if s.kind.is_type_like() {
                if s.markers
                    .iter()
                    .any(|m| matches!(m.name.as_str(), "resultBuilder" | "_functionBuilder"))
                {
                    rb_owner_decls.insert(DeclIdx(i as u32));
                    rb_owner_names.insert(s.name.clone());
                }
                if s.markers.iter().any(|m| m.name == "propertyWrapper") {
                    pw_owner_decls.insert(DeclIdx(i as u32));
                    pw_owner_names.insert(s.name.clone());
                }
            }
        }

        for sym in &mut ir.symbols {
            if is_manifest {
                sym.markers.push(Marker {
                    name: SmolStr::new_static("swift:manifest"),
                    args: None,
                    span: sym.name_span,
                });
            }
            if sym.name == "main" && sym.owner.is_some_and(|o| main_owners[o.index()]) {
                sym.markers.push(Marker {
                    name: SmolStr::new_static("swift:main_entry"),
                    args: None,
                    span: sym.name_span,
                });
            }
            let is_rb_member = sym.owner.is_some_and(|o| rb_owner_decls.contains(&o))
                || sym
                    .owner_type
                    .as_ref()
                    .is_some_and(|ot| rb_owner_names.contains(&ot.name));
            if is_rb_member
                && matches!(
                    sym.name.as_str(),
                    "buildBlock"
                        | "buildEither"
                        | "buildOptional"
                        | "buildArray"
                        | "buildExpression"
                        | "buildPartialBlock"
                        | "buildFinalResult"
                        | "buildLimitedAvailability"
                )
            {
                sym.markers.push(Marker {
                    name: SmolStr::new_static("swift:result-builder-member"),
                    args: None,
                    span: sym.name_span,
                });
            }
            let is_pw_member = sym.owner.is_some_and(|o| pw_owner_decls.contains(&o))
                || sym
                    .owner_type
                    .as_ref()
                    .is_some_and(|ot| pw_owner_names.contains(&ot.name));
            if is_pw_member && matches!(sym.name.as_str(), "wrappedValue" | "projectedValue") {
                sym.markers.push(Marker {
                    name: SmolStr::new_static("swift:property-wrapper-member"),
                    args: None,
                    span: sym.name_span,
                });
            }
            if sym.kind == SymbolKind::Constructor {
                sym.markers.push(Marker {
                    name: SmolStr::new_static("swift:init"),
                    args: None,
                    span: sym.name_span,
                });
            }
            let slice = src_str
                .get(sym.span.start as usize..sym.span.end as usize)
                .unwrap_or("");
            let header = slice.split('{').next().unwrap_or(slice);
            if header.split_whitespace().any(|w| w == "override") {
                sym.markers.push(Marker {
                    name: SmolStr::new_static("swift:override"),
                    args: None,
                    span: sym.name_span,
                });
            }
            if sym.kind == SymbolKind::Variable && header.split_whitespace().any(|w| w == "let") {
                sym.kind = SymbolKind::Constant;
            }
            if (sym.owner.is_some() || sym.owner_type.is_some())
                && header
                    .split_whitespace()
                    .any(|w| w == "static" || w == "class")
            {
                sym.is_static = true;
            }
        }
    }
}

fn is_swift_package_manifest(file_name: &str) -> bool {
    file_name == "Package.swift"
        || (file_name.starts_with("Package@swift-") && file_name.ends_with(".swift"))
}

fn is_swift_non_ref_attribute_node(node: Node<'_>, source: &[u8]) -> bool {
    let mut cur = node.parent();
    while let Some(p) = cur {
        if p.kind() == "attribute" {
            let mut c = p.walk();
            let head_type = p.named_children(&mut c).find(|ch| ch.kind() == "user_type");
            let Some(head_node) = head_type else {
                return false;
            };
            let head_name = node_text(head_node, source).trim();
            let head_span = node_span(head_node);
            let node_sp = node_span(node);
            let is_builtin_compiler_attr = head_name.starts_with('_')
                || head_name
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_lowercase);
            if head_span.encloses(node_sp) {
                return is_builtin_compiler_attr;
            }
            // Arguments inside compiler metadata attributes (`@available(macOS 12, deprecated, ...)`,
            // `@_spi(Private)`, `@convention(c)`, `@attached(member)`, `@objc(sel:)`) are non-code.
            return is_builtin_compiler_attr;
        }
        cur = p.parent();
    }
    false
}

fn collect_swift_implicit_bindings(
    scope_node: Node<'_>,
    source: &[u8],
) -> Vec<(SmolStr, Span, Option<TypeExpr>)> {
    let mut out = Vec::new();
    let sc_span = node_span(scope_node);
    let syn_span = Span::new(sc_span.start, sc_span.start);
    match scope_node.kind() {
        "lambda_literal" => {
            // Only bind `$0..$N` when the closure has no explicit parameter list.
            let has_explicit_params = scope_node
                .child_by_field_name("type")
                .is_some_and(|lt| has_descendant_kind(lt, "lambda_parameter"));
            if has_explicit_params {
                return out;
            }
            let mut seen: Vec<SmolStr> = Vec::new();
            collect_shorthand_closure_params(scope_node, source, &mut seen);
            for name in seen {
                out.push((name, syn_span, None));
            }
        }
        "computed_setter" | "willset_clause" => {
            let mut c = scope_node.walk();
            let has_explicit = scope_node
                .named_children(&mut c)
                .any(|ch| ch.kind() == "simple_identifier");
            if !has_explicit {
                out.push((SmolStr::new_static("newValue"), syn_span, None));
            }
        }
        "didset_clause" => {
            let mut c = scope_node.walk();
            let has_explicit = scope_node
                .named_children(&mut c)
                .any(|ch| ch.kind() == "simple_identifier");
            if !has_explicit {
                out.push((SmolStr::new_static("oldValue"), syn_span, None));
            }
        }
        _ => {}
    }
    out
}

fn has_descendant_kind(root: Node<'_>, target_kind: &str) -> bool {
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n.kind() == target_kind {
            return true;
        }
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            stack.push(ch);
        }
    }
    false
}

fn collect_shorthand_closure_params(root: Node<'_>, source: &[u8], out: &mut Vec<SmolStr>) {
    let mut stack = Vec::new();
    let mut c = root.walk();
    for ch in root.named_children(&mut c) {
        if ch.kind() != "lambda_literal" {
            stack.push(ch);
        }
    }
    while let Some(n) = stack.pop() {
        if n.kind() == "simple_identifier" {
            let txt = node_text(n, source);
            if let Some(rest) = txt.strip_prefix('$')
                && !rest.is_empty()
                && rest.bytes().all(|b| b.is_ascii_digit())
                && !out.iter().any(|x| x == txt)
            {
                out.push(SmolStr::new(txt));
            }
            continue;
        }
        let mut cc = n.walk();
        for ch in n.named_children(&mut cc) {
            if ch.kind() != "lambda_literal" {
                stack.push(ch);
            }
        }
    }
}

fn is_inside_type_body(node: Node<'_>) -> bool {
    let mut cur = node.parent();
    while let Some(p) = cur {
        if matches!(p.kind(), "class_body" | "enum_class_body" | "protocol_body") {
            return true;
        }
        cur = p.parent();
    }
    false
}

fn enclosing_extension_visibility(node: Node<'_>, source: &[u8]) -> Option<Visibility> {
    let body = node.parent()?;
    if body.kind() != "class_body" {
        return None;
    }
    let ext = body.parent()?;
    if ext.kind() != "class_declaration" {
        return None;
    }
    let kind_tok = ext.child_by_field_name("declaration_kind")?;
    if node_text(kind_tok, source) != "extension" {
        return None;
    }
    let mut c = ext.walk();
    for ch in ext.named_children(&mut c) {
        if ch.kind() == "modifiers" {
            for tok in node_text(ch, source).split_whitespace() {
                match tok {
                    "public" | "open" => return Some(Visibility::Exported),
                    "fileprivate" => return Some(Visibility::File),
                    "private" => return Some(Visibility::File),
                    _ => {}
                }
            }
        }
    }
    None
}

fn parse_swift_type(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    match node.kind() {
        "type_modifiers" | "parameter_modifiers" => None,
        "type_identifier" | "simple_identifier" => {
            let name = node_text(node, source);
            if name == "Self" {
                Some(TypeExpr::self_type())
            } else if !name.is_empty() {
                Some(TypeExpr::named(name))
            } else {
                None
            }
        }
        "user_type" => {
            let mut c = node.walk();
            let mut idents: Vec<&str> = Vec::new();
            let mut args: Vec<TypeExpr> = Vec::new();
            for ch in node.named_children(&mut c) {
                match ch.kind() {
                    "type_identifier" => {
                        let t = node_text(ch, source);
                        if !t.is_empty() {
                            idents.push(t);
                        }
                    }
                    "type_arguments" => {
                        let mut ac = ch.walk();
                        for a in ch.named_children(&mut ac) {
                            if let Some(ty) = parse_swift_type(a, source) {
                                args.push(ty);
                            }
                        }
                    }
                    _ => {}
                }
            }
            let &last = idents.last()?;
            if last == "Self" {
                return Some(TypeExpr::self_type());
            }
            if last == "Optional"
                && let Some(inner) = args.first().cloned()
            {
                return Some(inner);
            }
            let mut ty = if idents.len() >= 2 {
                TypeExpr::qualified(idents[..idents.len() - 1].join("."), last)
            } else {
                TypeExpr::named(last)
            };
            ty.args = args;
            Some(ty)
        }
        "optional_type" => node
            .child_by_field_name("wrapped")
            .or_else(|| node.named_child(0))
            .and_then(|inner| parse_swift_type(inner, source)),
        "existential_type" | "opaque_type" | "protocol_composition_type" => node
            .named_child(0)
            .and_then(|inner| parse_swift_type(inner, source)),
        "tuple_type" => {
            if node.named_child_count() == 1
                && let Some(inner) = node
                    .named_child(0)
                    .and_then(|item| parse_swift_type(item, source))
            {
                return Some(inner);
            }
            Some(TypeExpr {
                name: SmolStr::new_static("Tuple"),
                qualifier: None,
                args: Vec::new(),
                kind: TypeExprKind::Tuple,
            })
        }
        "tuple_type_item" => node
            .child_by_field_name("element")
            .or_else(|| node.child_by_field_name("type"))
            .or_else(|| node.named_child(0))
            .and_then(|inner| parse_swift_type(inner, source)),
        "array_type" => {
            let elem = node
                .child_by_field_name("element")
                .or_else(|| node.child_by_field_name("name"))
                .or_else(|| node.named_child(0))
                .and_then(|e| parse_swift_type(e, source));
            Some(TypeExpr {
                name: SmolStr::new_static("Array"),
                qualifier: None,
                args: elem.into_iter().collect(),
                kind: TypeExprKind::Array,
            })
        }
        "dictionary_type" => {
            let mut args = Vec::new();
            if let Some(k) = node
                .child_by_field_name("key")
                .or_else(|| node.named_child(0))
                .and_then(|n| parse_swift_type(n, source))
            {
                args.push(k);
            }
            if let Some(v) = node
                .child_by_field_name("value")
                .or_else(|| node.named_child(1))
                .and_then(|n| parse_swift_type(n, source))
            {
                args.push(v);
            }
            Some(TypeExpr {
                name: SmolStr::new_static("Dictionary"),
                qualifier: None,
                args,
                kind: TypeExprKind::Map,
            })
        }
        "function_type" => parse_swift_function_type(node, source),
        _ => {
            let mut c = node.walk();
            for ch in node.named_children(&mut c) {
                if let Some(ty) = parse_swift_type(ch, source) {
                    return Some(ty);
                }
            }
            None
        }
    }
}

fn collect_swift_imports(node: Node<'_>, source: &[u8], out: &mut Vec<Import>) {
    if node.kind() == "import_declaration" {
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            if ch.kind() == "identifier" {
                let spec = node_text(ch, source).trim();
                if !spec.is_empty() {
                    out.push(Import {
                        specifier: SmolStr::new(spec),
                        // Swift `import Foo` brings all accessible symbols of module `Foo` into scope.
                        shape: ImportShape::Glob,
                        timing: ImportTiming::Load,
                        span: node_span(node),
                    });
                }
            }
        }
        return;
    }
    let mut c = node.walk();
    for ch in node.named_children(&mut c) {
        if !matches!(
            ch.kind(),
            "function_body" | "class_body" | "enum_class_body"
        ) {
            collect_swift_imports(ch, source, out);
        }
    }
}

fn parse_swift_function_type(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    let mut params: Vec<TypeExpr> = Vec::new();
    let mut ret: Option<TypeExpr> = None;
    let mut saw_arrow = false;
    let mut c = node.walk();
    for ch in node.children(&mut c) {
        if ch.kind() == "->" {
            saw_arrow = true;
            continue;
        }
        if !ch.is_named() {
            continue;
        }
        if matches!(
            ch.kind(),
            "type_modifiers" | "parameter_modifiers" | "async_keyword" | "throws_keyword"
        ) {
            continue;
        }
        if !saw_arrow {
            if ch.kind() == "tuple_type" {
                let mut tc = ch.walk();
                for item in ch.named_children(&mut tc) {
                    if let Some(ty) = parse_swift_type(item, source) {
                        params.push(ty);
                    }
                }
            } else if let Some(ty) = parse_swift_type(ch, source) {
                params.push(ty);
            }
        } else if ret.is_none() {
            ret = parse_swift_type(ch, source);
        }
    }
    let mut args = params;
    if !args.is_empty()
        && let Some(r) = ret
    {
        args.push(r);
    }
    Some(TypeExpr {
        name: SmolStr::new_static("Function"),
        qualifier: None,
        args,
        kind: TypeExprKind::Function,
    })
}

fn collect_swift_callback_hints(
    root: Node<'_>,
    _source: &[u8],
    bindings: &[LocalBindingSummary],
) -> Vec<CallbackParamHint> {
    let mut untyped_by_span: HashMap<Span, u32> = HashMap::new();
    for b in bindings {
        if !b.has_declared_type {
            untyped_by_span.insert(b.name_span, b.local_id);
        }
    }
    if untyped_by_span.is_empty() {
        return Vec::new();
    }

    let mut hints = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "call_expression" {
            let call_span = node_span(node);
            let mut c = node.walk();
            if let Some(suffix) = node
                .named_children(&mut c)
                .find(|ch| ch.kind() == "call_suffix")
            {
                let mut arg_index: u16 = 0;
                let mut sc = suffix.walk();
                for sch in suffix.named_children(&mut sc) {
                    match sch.kind() {
                        "value_arguments" => {
                            let mut vc = sch.walk();
                            for arg in sch.named_children(&mut vc) {
                                if arg.kind() == "value_argument" {
                                    if let Some(ll) = find_direct_lambda_in_arg(arg) {
                                        emit_lambda_param_hints(
                                            ll,
                                            call_span,
                                            arg_index,
                                            &untyped_by_span,
                                            &mut hints,
                                        );
                                    }
                                    arg_index = arg_index.saturating_add(1);
                                }
                            }
                        }
                        "lambda_literal" => {
                            emit_lambda_param_hints(
                                sch,
                                call_span,
                                arg_index,
                                &untyped_by_span,
                                &mut hints,
                            );
                            arg_index = arg_index.saturating_add(1);
                        }
                        _ => {}
                    }
                }
            }
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            stack.push(ch);
        }
    }
    hints
}

fn find_direct_lambda_in_arg<'t>(arg: Node<'t>) -> Option<Node<'t>> {
    if let Some(val) = arg.child_by_field_name("value")
        && val.kind() == "lambda_literal"
    {
        return Some(val);
    }
    let mut c = arg.walk();
    arg.named_children(&mut c)
        .find(|ch| ch.kind() == "lambda_literal")
}

fn emit_lambda_param_hints(
    lambda: Node<'_>,
    call_span: Span,
    arg_index: u16,
    untyped_by_span: &HashMap<Span, u32>,
    out: &mut Vec<CallbackParamHint>,
) {
    let mut params: Vec<Node<'_>> = Vec::new();
    let mut stack: Vec<Node<'_>> = Vec::new();
    let mut c = lambda.walk();
    let kids: Vec<Node<'_>> = lambda.named_children(&mut c).collect();
    for ch in kids.into_iter().rev() {
        if !matches!(ch.kind(), "lambda_literal" | "statements") {
            stack.push(ch);
        }
    }
    while let Some(n) = stack.pop() {
        if n.kind() == "lambda_parameter" {
            params.push(n);
            continue;
        }
        if matches!(n.kind(), "lambda_literal" | "statements") {
            continue;
        }
        let mut nc = n.walk();
        let nkids: Vec<Node<'_>> = n.named_children(&mut nc).collect();
        for ch in nkids.into_iter().rev() {
            stack.push(ch);
        }
    }
    for (pidx, lp) in params.into_iter().enumerate() {
        let name_node = lp.child_by_field_name("name").or_else(|| {
            let mut lc = lp.walk();
            lp.named_children(&mut lc)
                .find(|ch| ch.kind() == "simple_identifier")
        });
        if let Some(nn) = name_node
            && let Some(&local_id) = untyped_by_span.get(&node_span(nn))
        {
            out.push(CallbackParamHint {
                local_id,
                source: CallbackHintSource::CallArg {
                    ref_span: call_span,
                    arg_index,
                },
                param_index: pidx as u16,
            });
        }
    }
}

fn is_swift_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn recover_swift_unsafe_expr(source: &[u8]) -> Option<Vec<u8>> {
    #[derive(Clone, Copy)]
    enum LexMode {
        Code { paren_depth: usize },
        Str { hashes: usize, triple: bool },
    }

    let mut out: Option<Vec<u8>> = None;
    let n = source.len();
    let mut i = 0usize;
    let mut stack: Vec<LexMode> = vec![LexMode::Code { paren_depth: 0 }];
    let mut block_comment_depth = 0usize;
    let mut in_line_comment = false;
    let mut in_backtick = false;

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
        if in_backtick {
            if b == b'`' || b == b'\n' {
                in_backtick = false;
            }
            i += 1;
            continue;
        }

        match stack.last().copied() {
            Some(LexMode::Str { hashes, triple }) => {
                if b == b'\\' {
                    let mut h = 0usize;
                    while h < hashes && i + 1 + h < n && source[i + 1 + h] == b'#' {
                        h += 1;
                    }
                    if h == hashes && i + 1 + h < n && source[i + 1 + h] == b'(' {
                        stack.push(LexMode::Code { paren_depth: 1 });
                        i += 2 + hashes;
                        continue;
                    }
                    if hashes == 0 && i + 1 < n {
                        i += 2;
                        continue;
                    }
                }
                if triple {
                    if source[i..].starts_with(b"\"\"\"")
                        && source[i + 3..].iter().take(hashes).all(|&x| x == b'#')
                        && source[i + 3..].len() >= hashes
                    {
                        stack.pop();
                        i += 3 + hashes;
                        continue;
                    }
                } else if b == b'"'
                    && source[i + 1..].len() >= hashes
                    && source[i + 1..i + 1 + hashes].iter().all(|&x| x == b'#')
                {
                    stack.pop();
                    i += 1 + hashes;
                    continue;
                }
                i += 1;
                continue;
            }
            Some(LexMode::Code { paren_depth }) => {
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
                if b == b'`' {
                    in_backtick = true;
                    i += 1;
                    continue;
                }
                // Raw or standard string opening (`#*"..."#*` or `#*"""..."""#*`)
                if b == b'#' || b == b'"' {
                    let mut hashes = 0usize;
                    while i + hashes < n && source[i + hashes] == b'#' {
                        hashes += 1;
                    }
                    if i + hashes < n && source[i + hashes] == b'"' {
                        let triple = source[i + hashes..].starts_with(b"\"\"\"");
                        stack.push(LexMode::Str { hashes, triple });
                        i += hashes + if triple { 3 } else { 1 };
                        continue;
                    }
                }
                if b == b'(' {
                    if let Some(LexMode::Code { paren_depth: d }) = stack.last_mut() {
                        *d += 1;
                    }
                    i += 1;
                    continue;
                }
                if b == b')' {
                    if paren_depth > 1 {
                        if let Some(LexMode::Code { paren_depth: d }) = stack.last_mut() {
                            *d -= 1;
                        }
                    } else if stack.len() > 1 {
                        stack.pop();
                    }
                    i += 1;
                    continue;
                }
                if source[i..].starts_with(b"unsafe")
                    && (i == 0 || !is_swift_ident_byte(source[i - 1]))
                    && (i + 6 == n || !is_swift_ident_byte(source[i + 6]))
                    && is_standalone_swift_unsafe_expr(source, i)
                {
                    let buf = out.get_or_insert_with(|| source.to_vec());
                    buf[i..i + 6].copy_from_slice(b"      ");
                    i += 6;
                    continue;
                }
            }
            None => {}
        }
        i += 1;
    }

    out
}

fn is_standalone_swift_unsafe_expr(source: &[u8], start: usize) -> bool {
    // Reject `.unsafe`. (`nonisolated(unsafe)` / `unowned(unsafe)` are rejected below because `)` follows.)
    let mut prev = start;
    while prev > 0 && source[prev - 1].is_ascii_whitespace() {
        prev -= 1;
    }
    if prev > 0 && source[prev - 1] == b'.' {
        return false;
    }

    let after = start + 6;
    if after >= source.len() || !source[after].is_ascii_whitespace() {
        return false;
    }
    let mut next = after;
    while next < source.len() && source[next].is_ascii_whitespace() {
        next += 1;
    }
    if next >= source.len() {
        return false;
    }
    let nb = source[next];
    if matches!(nb, b':' | b'=' | b',' | b')' | b']' | b'}' | b';') {
        return false;
    }
    if nb.is_ascii_alphabetic() || nb == b'_' {
        let mut end = next;
        while end < source.len() && is_swift_ident_byte(source[end]) {
            end += 1;
        }
        let word = &source[next..end];
        if matches!(
            word,
            b"var"
                | b"let"
                | b"func"
                | b"class"
                | b"struct"
                | b"enum"
                | b"actor"
                | b"protocol"
                | b"extension"
                | b"import"
                | b"typealias"
                | b"init"
                | b"deinit"
                | b"subscript"
                | b"operator"
                | b"precedencegroup"
                | b"case"
        ) {
            return false;
        }
        return true;
    }
    matches!(nb, b'.' | b'(' | b'[' | b'{' | b'&' | b'"' | b'#' | b'`') || nb.is_ascii_digit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kndo_model::Receiver;
    use kndo_syntax::extract_file;

    fn extract_swift(path: &str, src: &str) -> FileIR {
        let lang = SwiftLanguage::new();
        extract_file(&lang, &ProjectPath::new(path), src.as_bytes()).expect("extract swift")
    }

    #[test]
    fn swift_62_unsafe_expr_recovers_with_zero_unread_preserving_nonisolated() {
        let src = r#"
nonisolated(unsafe) var globalCached = 0
func test(ptr: UnsafePointer<Int>) -> Int {
    let x = unsafe ptr.advanced(by: 1)
    let `unsafe` = 42
    let s = "unsafe value \(unsafe ptr.pointee)"
    return globalCached + x.pointee + `unsafe` + s.count
}
"#;
        let ir = extract_swift("Sources/App/Unsafe.swift", src);
        assert!(
            ir.unread.is_empty(),
            "expected 0 unread spans, got {:?}",
            ir.unread
        );
        assert!(
            ir.references.iter().any(|r| r.name == "advanced"),
            "expected ptr.advanced call ref to survive unsafe recovery"
        );
    }

    #[test]
    fn swift_trailing_closure_hints_and_function_type_params() {
        let src = r#"
struct Request {
    func header() {}
}
struct Response {}
struct Router {
    func get(_ path: String, use handler: (Request) -> Response) {}
    func onEmpty(_ cb: () -> Void) {}
}

func register(router: Router) {
    router.get("/users") { req in
        req.header()
        return Response()
    }
    router.onEmpty {
    }
}
"#;
        let ir = extract_swift("Sources/App/Routes.swift", src);
        let get_sym = ir.symbols.iter().find(|s| s.name == "get").unwrap();
        let handler_ty = get_sym.params[1].ty.as_ref().expect("handler type");
        assert_eq!(handler_ty.kind, TypeExprKind::Function);
        assert_eq!(handler_ty.args.len(), 2);
        assert_eq!(handler_ty.args[0].name, "Request");
        assert_eq!(handler_ty.args[1].name, "Response");

        let on_empty_sym = ir.symbols.iter().find(|s| s.name == "onEmpty").unwrap();
        let cb_ty = on_empty_sym.params[0].ty.as_ref().expect("cb type");
        assert_eq!(cb_ty.kind, TypeExprKind::Function);
        assert!(
            cb_ty.args.is_empty(),
            "0-arg function type must not expose return type as arg 0"
        );

        assert!(
            ir.callback_hints.iter().any(|h| {
                matches!(h.source, CallbackHintSource::CallArg { arg_index: 1, .. })
                    && h.param_index == 0
            }),
            "expected CallArg hint for trailing closure `req` at arg_index 1, got {:?}",
            ir.callback_hints
        );
    }

    #[test]
    fn swift_uninvoked_method_ref_and_result_builder_and_property_wrapper() {
        let src = r#"
@resultBuilder
struct MyBuilder {
    static func buildBlock(_ parts: Int...) -> Int { 0 }
    static func buildOptional(_ part: Int?) -> Int { 0 }
}

@propertyWrapper
struct Boxed<Value> {
    var wrappedValue: Value
    var projectedValue: Boxed<Value> { self }
}

extension HTTPFields {
    func helper(items: [String]) {
        _ = items.flatMap(Expires.parse)
    }
}
"#;
        let ir = extract_swift("Sources/App/Builders.swift", src);
        let has_mk = |name: &str, mk: &str| {
            ir.symbols
                .iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("missing {name}"))
                .markers
                .iter()
                .any(|m| m.name == mk)
        };
        assert!(has_mk("buildBlock", "swift:result-builder-member"));
        assert!(has_mk("buildOptional", "swift:result-builder-member"));
        assert!(has_mk("wrappedValue", "swift:property-wrapper-member"));
        assert!(has_mk("projectedValue", "swift:property-wrapper-member"));
        assert!(
            ir.references.iter().any(|r| {
                r.name == "parse"
                    && matches!(&r.receiver, Receiver::Unbound(recv) if recv == "Expires")
            }),
            "expected Expires.parse as Unbound(\"Expires\"), got {:?}",
            ir.references
        );
    }

    #[test]
    fn swift_file_roles_preserve_sources_development_as_production() {
        let lang = SwiftLanguage::new();
        assert_eq!(
            lang.file_role(&ProjectPath::new("Sources/Development/App.swift"), b""),
            FileRole::Production
        );
        assert_eq!(
            lang.file_role(&ProjectPath::new("Sources/App/App.docc/Guide.swift"), b""),
            FileRole::Docs
        );
        assert_eq!(
            lang.file_role(&ProjectPath::new("Benchmarks/MyBench/Bench.swift"), b""),
            FileRole::Bench
        );
        assert_eq!(
            lang.file_role(&ProjectPath::new("Examples/Demo/Main.swift"), b""),
            FileRole::Example
        );
        assert_eq!(
            lang.file_role(&ProjectPath::new("Tests/AppTests/MyTests.swift"), b""),
            FileRole::Test
        );
    }
}
