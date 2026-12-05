use kndo_model::{
    DeclIdx, FileIR, FileRole, Import, ImportResolution, ImportShape, ImportTiming,
    LanguageSemantics, LivenessRule, Marker, ProjectPath, Relation, RelationKind, RuleEffect,
    RuleTrigger, Span, SymbolKind, TypeExpr, TypeExprKind, Visibility, VisibilityModel,
};
use kndo_syntax::extract::{node_span, node_text};
use kndo_syntax::{CompiledQueries, Language, QuerySetSource, ResolveContext, SyntaxProfile};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use tree_sitter::Node;

const GO_QUERIES: QuerySetSource = QuerySetSource {
    scopes: include_str!("scopes.scm"),
    symbols: include_str!("symbols.scm"),
    refs: include_str!("refs.scm"),
};

pub struct GoLanguage;

impl GoLanguage {
    pub fn new() -> Self {
        Self
    }
}

impl Default for GoLanguage {
    fn default() -> Self {
        Self::new()
    }
}

impl Language for GoLanguage {
    fn id(&self) -> &'static str {
        "go"
    }

    fn name(&self) -> &'static str {
        "Go"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["go"]
    }

    fn comment(&self) -> Option<kndo_syntax::Comment> {
        Some(kndo_syntax::Comment {
            opens: "//",
            closes: None,
        })
    }

    fn grammar_for(&self, _path: &ProjectPath) -> tree_sitter::Language {
        tree_sitter_go::LANGUAGE.into()
    }

    fn queries_for(&self, path: &ProjectPath) -> &CompiledQueries {
        static QUERIES: OnceLock<CompiledQueries> = OnceLock::new();
        QUERIES.get_or_init(|| {
            CompiledQueries::compile(&self.grammar_for(path), GO_QUERIES)
                .expect("built-in Go .scm queries must match tree-sitter-go grammar")
        })
    }

    fn query_source_hash(&self, _path: &ProjectPath) -> [u8; 32] {
        GO_QUERIES.source_hash()
    }

    fn semantics(&self) -> LanguageSemantics {
        LanguageSemantics {
            ecosystem: Some("go"),
            visibility_model: VisibilityModel::ExplicitExport,
            visibility_ladder: &[Visibility::Namespace, Visibility::Exported],
            co_compiles_namespace: true,
            structural_interfaces: true,
            implicit_external_qualifiers: true,
            strict_signature_visibility: false,
            ..LanguageSemantics::default()
        }
    }

    fn syntax_profile(&self) -> SyntaxProfile {
        SyntaxProfile {
            ident_kinds: &[
                "identifier",
                "type_identifier",
                "package_identifier",
                "field_identifier",
            ],
            unwrap_expr_kinds: &["parenthesized_expression"],
            type_receiver_kinds: &[
                "type_identifier",
                "qualified_type",
                "generic_type",
                "pointer_type",
                "parenthesized_type",
            ],
            pruned_ref_kinds: &[],
            self_keywords: &[],
            super_keywords: &[],
            blank_idents: &["_"],
            non_ref_fields: &[],
            branch_kinds: &[
                "if_statement",
                "for_statement",
                "expression_case",
                "type_case",
                "communication_case",
            ],
            branch_operators: &["&&", "||"],
            path_member_kinds: &[],
            unwrap_container_expr_kinds: &[],
        }
    }

    fn file_role(&self, path: &ProjectPath, _source: &[u8]) -> FileRole {
        if path.as_str().ends_with("_test.go") {
            FileRole::Test
        } else {
            FileRole::Production
        }
    }

    fn is_builtin_type(&self, name: &str) -> bool {
        crate::builtins::go().has_type(name)
    }

    fn is_builtin_value(&self, name: &str) -> bool {
        crate::builtins::go().has_value(name)
    }

    fn is_stdlib(&self, specifier: &str) -> bool {
        crate::builtins::go().has_stdlib(specifier)
    }

    fn namespace_for(&self, path: &ProjectPath, source: &[u8], root: Node<'_>) -> Vec<SmolStr> {
        let Some(pkg) = package_clause_name(root, source) else {
            return Vec::new();
        };
        let mut segs: Vec<SmolStr> = path
            .dir()
            .split('/')
            .filter(|s| !s.is_empty())
            .map(SmolStr::new)
            .collect();
        segs.push(SmolStr::new(pkg));
        segs
    }

    fn extractor_version(&self) -> u32 {
        2
    }

    fn symbol_visibility(
        &self,
        _path: &ProjectPath,
        decl_node: Node<'_>,
        name: &str,
        source: &[u8],
    ) -> Visibility {
        if !name.chars().next().is_some_and(|c| c.is_uppercase()) {
            return Visibility::Namespace;
        }
        match decl_node.kind() {
            "method_declaration" => {
                if let Some(recv) = decl_node.child_by_field_name("receiver")
                    && let Some(param) = first_parameter_decl(recv)
                    && let Some(ty_node) = param.child_by_field_name("type")
                    && !go_base_type_is_exported(ty_node, source)
                {
                    return Visibility::Namespace;
                }
            }
            "field_declaration" | "method_elem" => {
                if let Some(ts_name) = enclosing_type_spec_name(decl_node, source)
                    && !ts_name.chars().next().is_some_and(|c| c.is_uppercase())
                {
                    return Visibility::Namespace;
                }
            }
            _ => {}
        }
        Visibility::Exported
    }

    fn parse_type_expr(&self, node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
        parse_go_type(node, source)
    }

    fn expr_type_hint(&self, node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
        match node.kind() {
            "composite_literal" => node
                .child_by_field_name("type")
                .and_then(|t| parse_go_type(t, source)),
            "unary_expression" => {
                // `&Foo{}` -> `Foo`
                node.child_by_field_name("operand")
                    .and_then(|op| self.expr_type_hint(op, source))
            }
            "interpreted_string_literal" | "raw_string_literal" => Some(TypeExpr::named("string")),
            "int_literal" => Some(TypeExpr::named("int")),
            "float_literal" => Some(TypeExpr::named("float64")),
            "true" | "false" => Some(TypeExpr::named("bool")),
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
            collect_import_specs(child, source, &mut out);
        }
        out
    }

    fn resolve_import(
        &self,
        specifier: &str,
        _from_file: &ProjectPath,
        ctx: &ResolveContext<'_>,
    ) -> ImportResolution {
        // 1. Check project Go modules (`module_path` prefix).
        for unit in ctx.units {
            if unit.ecosystem != "go" {
                continue;
            }
            if let Some(mod_path) = &unit.module_path {
                if specifier == mod_path.as_str() {
                    let files: SmallVec<[_; 1]> = ctx
                        .files_in_dir(unit.root_dir.as_str())
                        .into_iter()
                        .collect();
                    if !files.is_empty() {
                        return ImportResolution::Files(files);
                    }
                } else if let Some(rest) = specifier
                    .strip_prefix(mod_path.as_str())
                    .and_then(|r| r.strip_prefix('/'))
                {
                    let target_dir = unit.root_dir.join(rest);
                    let files: SmallVec<[_; 1]> =
                        ctx.files_in_dir(target_dir.as_str()).into_iter().collect();
                    if !files.is_empty() {
                        return ImportResolution::Files(files);
                    }
                }
            }
        }

        // 2. Check `go.mod` replace path aliases pointing to local directories.
        for alias in ctx.path_aliases {
            if specifier == alias.prefix.as_str()
                || specifier
                    .strip_prefix(alias.prefix.as_str())
                    .is_some_and(|r| r.starts_with('/'))
            {
                let suffix = specifier
                    .strip_prefix(alias.prefix.as_str())
                    .unwrap_or("")
                    .trim_start_matches('/');
                for target in &alias.targets {
                    let dir = if suffix.is_empty() {
                        target.clone()
                    } else {
                        target.join(suffix)
                    };
                    let files: SmallVec<[_; 1]> =
                        ctx.files_in_dir(dir.as_str()).into_iter().collect();
                    if !files.is_empty() {
                        return ImportResolution::Files(files);
                    }
                }
            }
        }

        if self.is_stdlib(specifier) {
            ImportResolution::Stdlib
        } else {
            ImportResolution::ExternalPackage(SmolStr::new(specifier))
        }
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
                    attached_line_prefixes: &["//"],
                    block_comments: true,
                    leading_wrapper_keywords: &[],
                },
            ),
            kndo_model::Check::InternalOnly => {
                // Go exports by leading uppercase letter: unexporting requires renaming the
                // declaration and every resolved package-local reference site (`Unsafe`).
                let name = req.symbol.name.as_str();
                let mut chars = name.chars();
                let first = chars.next()?;
                if !first.is_ascii_uppercase() {
                    return None;
                }
                let lower_name = format!("{}{}", first.to_ascii_lowercase(), chars.as_str());
                if matches!(
                    lower_name.as_str(),
                    "break"
                        | "case"
                        | "chan"
                        | "const"
                        | "continue"
                        | "default"
                        | "defer"
                        | "else"
                        | "fallthrough"
                        | "for"
                        | "func"
                        | "go"
                        | "goto"
                        | "if"
                        | "import"
                        | "interface"
                        | "map"
                        | "package"
                        | "range"
                        | "return"
                        | "select"
                        | "struct"
                        | "switch"
                        | "type"
                        | "var"
                ) {
                    return None;
                }
                if req
                    .file_symbol_names
                    .iter()
                    .any(|s| s.as_str() == lower_name)
                {
                    return None;
                }
                let mut ops = vec![kndo_model::FileOp::Edit(kndo_model::TextEdit {
                    path: req.path.clone(),
                    span: req.symbol.name_span,
                    replacement: lower_name.clone(),
                })];
                for (ref_path, ref_span) in req.incoming_ref_spans {
                    ops.push(kndo_model::FileOp::Edit(kndo_model::TextEdit {
                        path: ref_path.clone(),
                        span: *ref_span,
                        replacement: lower_name.clone(),
                    }));
                }
                Some(kndo_model::Fix {
                    finding_id: req.finding.id.clone(),
                    check: req.finding.check,
                    title: format!("unexport `{name}` -> `{lower_name}` across package"),
                    safety: kndo_model::FixSafety::Unsafe,
                    ops,
                })
            }
            _ => None,
        }
    }

    fn built_in_rules(&self) -> Vec<LivenessRule> {
        vec![
            LivenessRule {
                id: SmolStr::new_static("go:main"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("go:main")),
                effect: RuleEffect::ProductionRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("go:init"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("init"),
                    roles: Vec::new(),
                },
                effect: RuleEffect::ProductionRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("go:test-funcs"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("Test*"),
                    roles: vec![FileRole::Test],
                },
                effect: RuleEffect::TestRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("go:bench-funcs"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("Benchmark*"),
                    roles: vec![FileRole::Test],
                },
                effect: RuleEffect::TestRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("go:fuzz-funcs"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("Fuzz*"),
                    roles: vec![FileRole::Test],
                },
                effect: RuleEffect::TestRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("go:example-funcs"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("Example*"),
                    roles: vec![FileRole::Test],
                },
                effect: RuleEffect::TestRoot,
                roles: Vec::new(),
            },
            // Standard Go stdlib interfaces dispatched structurally (encoding/json, fmt, io, http, sql, sort).
            LivenessRule {
                id: SmolStr::new_static("go:stdlib-marshal-json"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("MarshalJSON"),
                    roles: Vec::new(),
                },
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("go:stdlib-unmarshal-json"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("UnmarshalJSON"),
                    roles: Vec::new(),
                },
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("go:stdlib-marshal-text"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("MarshalText"),
                    roles: Vec::new(),
                },
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("go:stdlib-unmarshal-text"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("UnmarshalText"),
                    roles: Vec::new(),
                },
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("go:stdlib-marshal-binary"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("MarshalBinary"),
                    roles: Vec::new(),
                },
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("go:stdlib-unmarshal-binary"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("UnmarshalBinary"),
                    roles: Vec::new(),
                },
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("go:stdlib-serve-http"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("ServeHTTP"),
                    roles: Vec::new(),
                },
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("go:stdlib-stringer"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("String"),
                    roles: Vec::new(),
                },
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("go:stdlib-error"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("Error"),
                    roles: Vec::new(),
                },
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("go:stdlib-witness"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("go:stdlib-witness")),
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
        ]
    }

    fn post_extract(&self, _path: &ProjectPath, source: &[u8], root: Node<'_>, ir: &mut FileIR) {
        // Parse `//go:build ...` tags so build-variant declarations can be identified cleanly.
        if let Ok(text) = std::str::from_utf8(source) {
            for line in text.lines().take(20) {
                let trimmed = line.trim();
                if let Some(tag) = trimmed.strip_prefix("//go:build ") {
                    ir.build_tags.push(SmolStr::new(tag.trim()));
                } else if let Some(tag) = trimmed.strip_prefix("// +build ") {
                    ir.build_tags.push(SmolStr::new(tag.trim()));
                }
            }
        }
        // Mark `func main()` inside `package main` with a marker so liveness roots it cleanly.
        if package_clause_name(root, source) == Some("main") {
            for sym in &mut ir.symbols {
                if sym.owner.is_none()
                    && sym.owner_type.is_none()
                    && sym.name == "main"
                    && sym.kind == SymbolKind::Function
                {
                    sym.markers.push(Marker {
                        name: SmolStr::new_static("go:main"),
                        args: None,
                        span: sym.name_span,
                    });
                }
            }
        }
        // Emit `RelationKind::Implements` for compile-time interface assertions:
        // `var _ I = (*T)(nil)`, `var _ I = T{}`, `var _ I = &T{}`.
        collect_go_interface_assertions(root, source, ir);
        // Mark scoped Go stdlib interface witness methods (`sort.Interface`, `io.Reader/Writer/Closer`,
        // `http.RoundTripper/ResponseWriter/Hijacker`, `net.Conn`).
        mark_go_stdlib_witnesses(root, source, ir);
    }
}

fn package_clause_name<'a>(root: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    let mut cursor = root.walk();
    for child in root.named_children(&mut cursor) {
        if child.kind() == "package_clause" {
            let mut pc = child.walk();
            for c in child.named_children(&mut pc) {
                if c.kind() == "package_identifier" {
                    return Some(node_text(c, source));
                }
            }
        }
    }
    None
}

fn parse_go_type(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    match node.kind() {
        "type_identifier" => Some(TypeExpr::named(node_text(node, source))),
        "qualified_type" => {
            let pkg = node.child_by_field_name("package")?;
            let name = node.child_by_field_name("name")?;
            Some(TypeExpr::qualified(
                node_text(pkg, source),
                node_text(name, source),
            ))
        }
        "pointer_type" => {
            let mut inner = node.named_child(0).and_then(|n| parse_go_type(n, source))?;
            inner.kind = TypeExprKind::Pointer;
            Some(inner)
        }
        "parenthesized_type" => node.named_child(0).and_then(|n| parse_go_type(n, source)),
        "slice_type" | "array_type" => {
            let elem = node.child_by_field_name("element")?;
            let mut inner = parse_go_type(elem, source)?;
            inner.kind = TypeExprKind::Array;
            Some(inner)
        }
        "generic_type" => {
            let mut base = node
                .child_by_field_name("type")
                .and_then(|t| parse_go_type(t, source))?;
            if let Some(args_node) = node.child_by_field_name("type_arguments") {
                let mut c = args_node.walk();
                for arg in args_node.named_children(&mut c) {
                    if let Some(t) = parse_go_type(arg, source) {
                        base.args.push(t);
                    }
                }
            }
            Some(base)
        }
        "parameter_list" => {
            // Multiple return values `(T, error)`: pick the first non-error named return type!
            let mut c = node.walk();
            for child in node.named_children(&mut c) {
                let ty_node = if child.kind() == "parameter_declaration" {
                    child.child_by_field_name("type")
                } else {
                    Some(child)
                };
                if let Some(tn) = ty_node
                    && let Some(ty) = parse_go_type(tn, source)
                    && ty.name != "error"
                {
                    return Some(ty);
                }
            }
            None
        }
        "map_type" => Some(TypeExpr {
            name: SmolStr::new_static("map"),
            qualifier: None,
            args: Vec::new(),
            kind: TypeExprKind::Map,
        }),
        "function_type" => Some(TypeExpr {
            name: SmolStr::new_static("func"),
            qualifier: None,
            args: Vec::new(),
            kind: TypeExprKind::Function,
        }),
        _ => None,
    }
}

fn collect_import_specs(node: Node<'_>, source: &[u8], out: &mut Vec<Import>) {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.kind() == "import_spec" {
            let Some(path_node) = cur.child_by_field_name("path") else {
                continue;
            };
            let raw = node_text(path_node, source);
            let spec = raw.trim_matches(|c| c == '"' || c == '`');
            if spec.is_empty() {
                continue;
            }
            let alias = cur
                .child_by_field_name("name")
                .map(|n| node_text(n, source));
            let shape = match alias {
                Some("_") => ImportShape::SideEffect,
                Some(".") => ImportShape::Glob,
                Some(local) => ImportShape::Namespace {
                    local: SmolStr::new(local),
                },
                None => {
                    let default_local = default_go_import_local(spec);
                    ImportShape::Namespace {
                        local: SmolStr::new(default_local),
                    }
                }
            };
            out.push(Import {
                specifier: SmolStr::new(spec),
                shape,
                timing: ImportTiming::Load,
                span: node_span(cur),
            });
            continue;
        }
        let mut c = cur.walk();
        let children: Vec<Node<'_>> = cur.named_children(&mut c).collect();
        for ch in children.into_iter().rev() {
            stack.push(ch);
        }
    }
}

/// Go's default import qualifier: last path segment, stripping trailing `/v2`, `/v3`, ...
fn default_go_import_local(spec: &str) -> &str {
    let mut parts = spec.rsplit('/');
    let last = parts.next().unwrap_or(spec);
    if is_major_version_seg(last)
        && let Some(prev) = parts.next()
    {
        return prev;
    }
    last
}

fn is_major_version_seg(seg: &str) -> bool {
    seg.strip_prefix('v')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn first_parameter_decl<'t>(recv: Node<'t>) -> Option<Node<'t>> {
    let mut c = recv.walk();
    recv.named_children(&mut c)
        .find(|n| n.kind() == "parameter_declaration")
}

fn go_base_type_is_exported(node: Node<'_>, source: &[u8]) -> bool {
    let mut cur = node;
    loop {
        match cur.kind() {
            "pointer_type" | "parenthesized_type" => {
                let Some(next) = cur.named_child(0) else {
                    return true;
                };
                cur = next;
            }
            "generic_type" => {
                let Some(next) = cur.child_by_field_name("type") else {
                    return true;
                };
                cur = next;
            }
            "type_identifier" => {
                return node_text(cur, source)
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_uppercase());
            }
            "qualified_type" => {
                return cur.child_by_field_name("name").is_some_and(|n| {
                    node_text(n, source)
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_uppercase())
                });
            }
            _ => return true,
        }
    }
}

fn enclosing_type_spec_name<'a>(node: Node<'_>, source: &'a [u8]) -> Option<&'a str> {
    let mut cur = node.parent();
    while let Some(p) = cur {
        match p.kind() {
            "type_spec" => {
                return p.child_by_field_name("name").map(|n| node_text(n, source));
            }
            "source_file"
            | "function_declaration"
            | "method_declaration"
            | "func_literal"
            | "var_declaration" => return None,
            _ => cur = p.parent(),
        }
    }
    None
}

fn collect_go_interface_assertions(root: Node<'_>, source: &[u8], ir: &mut FileIR) {
    let mut type_by_name: HashMap<SmolStr, DeclIdx> = HashMap::new();
    for (i, sym) in ir.symbols.iter().enumerate() {
        if sym.owner.is_none() && sym.owner_type.is_none() && sym.kind.is_type_like() {
            type_by_name
                .entry(sym.name.clone())
                .or_insert(DeclIdx(i as u32));
        }
    }
    if type_by_name.is_empty() {
        return;
    }

    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "var_spec" => {
                let is_blank = node
                    .child_by_field_name("name")
                    .is_some_and(|n| node_text(n, source) == "_");
                if is_blank
                    && let Some(iface_node) = node.child_by_field_name("type")
                    && let Some(iface_ty) = parse_go_type(iface_node, source)
                    && let Some(val_list) = node.child_by_field_name("value")
                    && let Some(val_expr) = val_list.named_child(0)
                    && let Some(concrete_ty) = extract_go_assertion_concrete_type(val_expr, source)
                    && concrete_ty.qualifier.is_none()
                    && let Some(&from_decl) = type_by_name.get(concrete_ty.name.as_str())
                {
                    ir.relations.push(Relation {
                        from: from_decl,
                        kind: RelationKind::Implements,
                        target: iface_ty,
                        span: node_span(iface_node),
                    });
                }
                continue;
            }
            "function_declaration" | "method_declaration" | "func_literal" => continue,
            _ => {}
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            stack.push(ch);
        }
    }
}

fn extract_go_assertion_concrete_type(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    let mut cur = node;
    loop {
        match cur.kind() {
            "parenthesized_expression" => {
                cur = cur.named_child(0)?;
            }
            "unary_expression" => {
                cur = cur.child_by_field_name("operand")?;
            }
            "composite_literal" => {
                return cur
                    .child_by_field_name("type")
                    .and_then(|t| parse_go_type(t, source));
            }
            "type_conversion_expression" => {
                return cur
                    .child_by_field_name("type")
                    .and_then(|t| parse_go_type(t, source));
            }
            "call_expression" => {
                let func = cur.child_by_field_name("function")?;
                return extract_go_assertion_target_from_callee(func, source);
            }
            _ => return None,
        }
    }
}

fn extract_go_assertion_target_from_callee(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    let mut cur = node;
    loop {
        match cur.kind() {
            "parenthesized_expression" | "pointer_type" | "parenthesized_type" => {
                cur = cur.named_child(0)?;
            }
            "unary_expression" => {
                cur = cur.child_by_field_name("operand")?;
            }
            "generic_type" => {
                cur = cur.child_by_field_name("type")?;
            }
            "type_identifier" | "identifier" => {
                return Some(TypeExpr::named(node_text(cur, source)));
            }
            "qualified_type" | "selector_expression" => {
                let pkg = cur
                    .child_by_field_name("package")
                    .or_else(|| cur.child_by_field_name("operand"))?;
                let name = cur
                    .child_by_field_name("name")
                    .or_else(|| cur.child_by_field_name("field"))?;
                return Some(TypeExpr::qualified(
                    node_text(pkg, source),
                    node_text(name, source),
                ));
            }
            _ => return parse_go_type(cur, source),
        }
    }
}

struct GoMethodSig {
    params: Vec<String>,
    results: Vec<String>,
}

fn collect_go_method_sigs(root: Node<'_>, source: &[u8]) -> HashMap<Span, GoMethodSig> {
    let mut out = HashMap::new();
    let mut c = root.walk();
    for child in root.named_children(&mut c) {
        if child.kind() != "method_declaration" {
            continue;
        }
        let mut params = Vec::new();
        if let Some(plist) = child.child_by_field_name("parameters") {
            let mut pc = plist.walk();
            for p in plist.named_children(&mut pc) {
                if p.kind() == "parameter_declaration"
                    && let Some(ty) = p.child_by_field_name("type")
                {
                    let name_count = p
                        .children_by_field_name("name", &mut p.walk())
                        .count()
                        .max(1);
                    let ty_txt = node_text(ty, source).trim().to_string();
                    for _ in 0..name_count {
                        params.push(ty_txt.clone());
                    }
                }
            }
        }
        let mut results = Vec::new();
        if let Some(res) = child.child_by_field_name("result") {
            if res.kind() == "parameter_list" {
                let mut rc = res.walk();
                for r in res.named_children(&mut rc) {
                    if r.kind() == "parameter_declaration"
                        && let Some(ty) = r.child_by_field_name("type")
                    {
                        let name_count = r
                            .children_by_field_name("name", &mut r.walk())
                            .count()
                            .max(1);
                        let ty_txt = node_text(ty, source).trim().to_string();
                        for _ in 0..name_count {
                            results.push(ty_txt.clone());
                        }
                    }
                }
            } else {
                results.push(node_text(res, source).trim().to_string());
            }
        }
        out.insert(node_span(child), GoMethodSig { params, results });
    }
    out
}

fn mark_go_stdlib_witnesses(root: Node<'_>, source: &[u8], ir: &mut FileIR) {
    let imported_pkgs: HashSet<&str> = ir
        .imports
        .iter()
        .map(|imp| imp.specifier.as_str())
        .collect();
    let has_io = imported_pkgs.contains("io");
    let has_sort = imported_pkgs.contains("sort");
    let has_http = imported_pkgs.contains("net/http");
    let has_net = imported_pkgs.contains("net");

    let sigs = collect_go_method_sigs(root, source);
    if sigs.is_empty() {
        return;
    }

    // Group method indices by receiver base type name.
    let mut methods_by_type: HashMap<SmolStr, Vec<usize>> = HashMap::new();
    for (i, sym) in ir.symbols.iter().enumerate() {
        if sym.kind == SymbolKind::Method
            && let Some(ot) = &sym.owner_type
            && sigs.contains_key(&sym.span)
        {
            methods_by_type.entry(ot.name.clone()).or_default().push(i);
        }
    }

    let mut witnessed_indices: HashSet<usize> = HashSet::new();
    for indices in methods_by_type.values() {
        let has_method = |name: &str, pred: &dyn Fn(&GoMethodSig) -> bool| -> bool {
            indices.iter().any(|&idx| {
                ir.symbols[idx].name == name && sigs.get(&ir.symbols[idx].span).is_some_and(pred)
            })
        };

        let is_byte_slice = |s: &str| s == "[]byte" || s == "[]uint8";
        let is_read_sig = |sig: &GoMethodSig| {
            sig.params.len() == 1
                && is_byte_slice(&sig.params[0])
                && sig.results == ["int", "error"]
        };
        let is_write_sig = is_read_sig;
        let is_close_sig = |sig: &GoMethodSig| sig.params.is_empty() && sig.results == ["error"];

        // sort.Interface: Len() int, Less(int, int) bool, Swap(int, int)
        let is_len_sig = |sig: &GoMethodSig| sig.params.is_empty() && sig.results == ["int"];
        let is_less_sig =
            |sig: &GoMethodSig| sig.params == ["int", "int"] && sig.results == ["bool"];
        let is_swap_sig =
            |sig: &GoMethodSig| sig.params == ["int", "int"] && sig.results.is_empty();
        let has_full_sort = has_method("Len", &is_len_sig)
            && has_method("Less", &is_less_sig)
            && has_method("Swap", &is_swap_sig);

        // http.ResponseWriter: Header() http.Header, Write([]byte) (int, error), WriteHeader(int)
        let is_header_sig = |sig: &GoMethodSig| sig.params.is_empty() && sig.results.len() == 1;
        let is_write_header_sig =
            |sig: &GoMethodSig| sig.params == ["int"] && sig.results.is_empty();
        let has_full_response_writer = has_method("Header", &is_header_sig)
            && has_method("Write", &is_write_sig)
            && has_method("WriteHeader", &is_write_header_sig);

        // net.Conn: Read, Write, Close, LocalAddr, RemoteAddr, SetDeadline, SetReadDeadline, SetWriteDeadline
        let is_addr_sig = |sig: &GoMethodSig| sig.params.is_empty() && sig.results.len() == 1;
        let is_deadline_sig = |sig: &GoMethodSig| sig.params.len() == 1 && sig.results == ["error"];
        let has_full_net_conn = has_method("Read", &is_read_sig)
            && has_method("Write", &is_write_sig)
            && has_method("Close", &is_close_sig)
            && has_method("LocalAddr", &is_addr_sig)
            && has_method("RemoteAddr", &is_addr_sig)
            && has_method("SetDeadline", &is_deadline_sig)
            && has_method("SetReadDeadline", &is_deadline_sig)
            && has_method("SetWriteDeadline", &is_deadline_sig);

        let has_read_or_write =
            has_method("Read", &is_read_sig) || has_method("Write", &is_write_sig);

        for &idx in indices {
            let name = ir.symbols[idx].name.as_str();
            let Some(sig) = sigs.get(&ir.symbols[idx].span) else {
                continue;
            };
            let matched = match name {
                "Len" => is_len_sig(sig) && (has_full_sort || has_sort),
                "Less" => is_less_sig(sig) && (has_full_sort || has_sort),
                "Swap" => is_swap_sig(sig) && (has_full_sort || has_sort),
                "Read" => is_read_sig(sig),
                "Write" => is_write_sig(sig),
                "Close" => {
                    is_close_sig(sig)
                        && (has_io
                            || has_net
                            || has_http
                            || imported_pkgs.contains("os")
                            || has_read_or_write
                            || has_full_net_conn)
                }
                "RoundTrip" => {
                    sig.params.len() == 1
                        && sig.results.len() == 2
                        && sig.results[1] == "error"
                        && (has_http
                            || (sig.params[0].ends_with("Request")
                                && sig.results[0].ends_with("Response")))
                }
                "Header" => is_header_sig(sig) && (has_full_response_writer || has_http),
                "WriteHeader" => is_write_header_sig(sig) && (has_full_response_writer || has_http),
                "Hijack" => {
                    sig.params.is_empty()
                        && sig.results.len() == 3
                        && sig.results[2] == "error"
                        && (has_http
                            || (sig.results[0].ends_with("Conn")
                                && sig.results[1].ends_with("ReadWriter")))
                }
                "LocalAddr" | "RemoteAddr" => is_addr_sig(sig) && (has_full_net_conn || has_net),
                "SetDeadline" | "SetReadDeadline" | "SetWriteDeadline" => {
                    is_deadline_sig(sig) && (has_full_net_conn || has_net)
                }
                _ => false,
            };
            if matched {
                witnessed_indices.insert(idx);
            }
        }
    }

    for idx in witnessed_indices {
        let sp = ir.symbols[idx].name_span;
        ir.symbols[idx].markers.push(Marker {
            name: SmolStr::new_static("go:stdlib-witness"),
            args: None,
            span: sp,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kndo_model::{Receiver, RefKind};
    use kndo_syntax::extract_file;

    fn extract_go(src: &str) -> FileIR {
        let lang = GoLanguage::new();
        let path = ProjectPath::new("pkg/sample.go");
        extract_file(&lang, &path, src.as_bytes()).expect("extract go")
    }

    #[test]
    fn visibility_caps_unexported_receiver_methods_and_members() {
        let ir = extract_go(
            r#"package sample

type callbacks struct {
    ExportedField int
}

type unexportedIface interface {
    ExportedMethod()
}

func (c *callbacks) OnData() {}
func (c callbacks) ByValue() {}
func (c (*callbacks)) ParenRecv() {}

type genericCb[T any] struct{}

func (g genericCb[T]) Handle() {}

type PublicStruct struct {
    VisibleField int
}

func (p *PublicStruct) PublicMethod() {}
"#,
        );
        let vis_of = |name: &str| {
            ir.symbols
                .iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("missing symbol {name}"))
                .visibility
        };
        assert_eq!(vis_of("ExportedField"), Visibility::Namespace);
        assert_eq!(vis_of("ExportedMethod"), Visibility::Namespace);
        assert_eq!(vis_of("OnData"), Visibility::Namespace);
        assert_eq!(vis_of("ByValue"), Visibility::Namespace);
        assert_eq!(vis_of("ParenRecv"), Visibility::Namespace);
        assert_eq!(vis_of("Handle"), Visibility::Namespace);
        assert_eq!(vis_of("VisibleField"), Visibility::Exported);
        assert_eq!(vis_of("PublicMethod"), Visibility::Exported);
    }

    #[test]
    fn var_blank_interface_assertions_emit_implements() {
        let ir = extract_go(
            r#"package sample

type Reader interface {
    Read(p []byte) (int, error)
}

type MyBuf struct{}
type ValBuf struct{}
type PtrBuf struct{}

var _ Reader = (*MyBuf)(nil)
var _ Reader = ValBuf{}
var _ Reader = &PtrBuf{}
"#,
        );
        let has_impl = |ty_name: &str, iface: &str| {
            ir.relations.iter().any(|r| {
                r.kind == RelationKind::Implements
                    && ir.symbols[r.from.index()].name == ty_name
                    && r.target.name == iface
            })
        };
        assert!(
            has_impl("MyBuf", "Reader"),
            "(*MyBuf)(nil) implements Reader"
        );
        assert!(has_impl("ValBuf", "Reader"), "ValBuf{{}} implements Reader");
        assert!(
            has_impl("PtrBuf", "Reader"),
            "&PtrBuf{{}} implements Reader"
        );
    }

    #[test]
    fn elided_struct_literal_keys_extract_member_refs() {
        let ir = extract_go(
            r#"package sample

type Param struct {
    Key   string
    Value int
}

func build(k string, v int) ([]Param, [1]Param, map[string]Param) {
    a := []Param{{Key: k}}
    b := [1]Param{{Value: v}}
    c := map[string]Param{"x": {Key: k, Value: v}}
    return a, b, c
}
"#,
        );
        let key_refs: Vec<_> = ir
            .references
            .iter()
            .filter(|r| r.kind == RefKind::Member && r.name == "Key")
            .collect();
        let val_refs: Vec<_> = ir
            .references
            .iter()
            .filter(|r| r.kind == RefKind::Member && r.name == "Value")
            .collect();
        assert_eq!(key_refs.len(), 2, "expected slice + map Key member refs");
        assert_eq!(val_refs.len(), 2, "expected array + map Value member refs");
        assert!(
            key_refs
                .iter()
                .all(|r| !matches!(r.receiver, Receiver::Unknown))
        );
        assert!(
            val_refs
                .iter()
                .all(|r| !matches!(r.receiver, Receiver::Unknown))
        );
    }

    #[test]
    fn stdlib_witnesses_are_scoped_and_require_signature_or_import() {
        let ir = extract_go(
            r#"package sample

type MySlice []int
func (s MySlice) Len() int { return len(s) }
func (s MySlice) Less(i, j int) bool { return s[i] < s[j] }
func (s MySlice) Swap(i, j int) { s[i], s[j] = s[j], s[i] }

type MyReader struct{}
func (r *MyReader) Read(p []byte) (int, error) { return 0, nil }
func (r *MyReader) Close() error { return nil }

type Unrelated struct{}
func (u *Unrelated) Close() error { return nil }
"#,
        );
        let has_witness = |owner: &str, name: &str| {
            ir.symbols.iter().any(|s| {
                s.name == name
                    && s.owner_type.as_ref().is_some_and(|ot| ot.name == owner)
                    && s.markers.iter().any(|m| m.name == "go:stdlib-witness")
            })
        };
        assert!(has_witness("MySlice", "Len"));
        assert!(has_witness("MySlice", "Less"));
        assert!(has_witness("MySlice", "Swap"));
        assert!(has_witness("MyReader", "Read"));
        assert!(has_witness("MyReader", "Close"));
        assert!(!has_witness("Unrelated", "Close"));
    }
}
