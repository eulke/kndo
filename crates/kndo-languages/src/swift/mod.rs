use kndo_model::{
    FileIR, Import, ImportResolution, ImportShape, ImportTiming, LanguageSemantics, Marker,
    ProjectPath, Rule, RuleEffect, RuleTrigger, Span, SymbolKind, TypeExpr, TypeExprKind,
    Visibility, VisibilityModel,
};
use kndo_syntax::extract::{node_span, node_text};
use kndo_syntax::{CompiledQueries, Language, QuerySetSource, ResolveContext, SyntaxProfile};
use smallvec::SmallVec;
use smol_str::SmolStr;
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

    fn extensions(&self) -> &'static [&'static str] {
        &["swift"]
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
            ..LanguageSemantics::default()
        }
    }

    fn ignored_dirs(&self) -> &'static [&'static str] {
        &[".build", ".swiftpm", "DerivedData", "Pods", "Carthage"]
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
        2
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

    fn is_test_file(&self, path: &ProjectPath) -> bool {
        let name = path.file_name();
        let s = path.as_str();
        name.ends_with("Tests.swift")
            || name.ends_with("Test.swift")
            || s.starts_with("Tests/")
            || s.contains("/Tests/")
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

    fn built_in_rules(&self) -> Vec<Rule> {
        vec![
            Rule {
                id: SmolStr::new_static("swift:main"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("main")),
                effect: RuleEffect::ProductionRoot,
            },
            Rule {
                id: SmolStr::new_static("swift:main_entry"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("swift:main_entry")),
                effect: RuleEffect::ProductionRoot,
            },
            Rule {
                id: SmolStr::new_static("swift:uiapp_main"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("UIApplicationMain")),
                effect: RuleEffect::ProductionRoot,
            },
            Rule {
                id: SmolStr::new_static("swift:nsapp_main"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("NSApplicationMain")),
                effect: RuleEffect::ProductionRoot,
            },
            Rule {
                id: SmolStr::new_static("swift:objc"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("objc")),
                effect: RuleEffect::ProductionRoot,
            },
            Rule {
                id: SmolStr::new_static("swift:ibaction"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("IBAction")),
                effect: RuleEffect::ProductionRoot,
            },
            Rule {
                id: SmolStr::new_static("swift:iboutlet"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("IBOutlet")),
                effect: RuleEffect::ProductionRoot,
            },
            Rule {
                id: SmolStr::new_static("swift:override"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("swift:override")),
                effect: RuleEffect::Witness,
            },
            Rule {
                id: SmolStr::new_static("swift:init"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("swift:init")),
                effect: RuleEffect::Witness,
            },
            Rule {
                id: SmolStr::new_static("swift:xctest"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("test*"),
                    test_files_only: true,
                },
                effect: RuleEffect::TestRoot,
            },
            Rule {
                id: SmolStr::new_static("swift:testing_attr"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("Test")),
                effect: RuleEffect::TestRoot,
            },
            Rule {
                id: SmolStr::new_static("swift:manifest"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("swift:manifest")),
                effect: RuleEffect::Exempt,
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

        // Track types annotated with `@main` so their `static func main()` entry is rooted too.
        let main_owners: Vec<bool> = ir
            .symbols
            .iter()
            .map(|s| s.markers.iter().any(|m| m.name == "main"))
            .collect();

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
                    .is_some_and(u8::is_ascii_lowercase)
                || matches!(
                    head_name,
                    "IBAction"
                        | "IBOutlet"
                        | "IBDesignable"
                        | "IBInspectable"
                        | "GKInspectable"
                        | "NSCopying"
                        | "NSManaged"
                        | "UIApplicationMain"
                        | "NSApplicationMain"
                );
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
        "function_type" => Some(TypeExpr {
            name: SmolStr::new_static("Function"),
            qualifier: None,
            args: Vec::new(),
            kind: TypeExprKind::Function,
        }),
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
