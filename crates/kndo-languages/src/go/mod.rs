use kndo_model::{
    FileIR, Import, ImportResolution, ImportShape, ImportTiming, ProjectPath, Rule, RuleEffect,
    RuleTrigger, TypeExpr, TypeExprKind, Visibility,
};
use kndo_syntax::extract::{node_span, node_text};
use kndo_syntax::{CompiledQueries, Language, QuerySetSource, ResolveContext, SyntaxProfile};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::sync::OnceLock;
use tree_sitter::Node;

const GO_QUERIES: QuerySetSource = QuerySetSource {
    scopes: include_str!("scopes.scm"),
    symbols: include_str!("symbols.scm"),
    refs: include_str!("refs.scm"),
};

pub struct GoLanguage {
    queries: OnceLock<CompiledQueries>,
}

impl GoLanguage {
    pub fn new() -> Self {
        Self {
            queries: OnceLock::new(),
        }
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

    fn extensions(&self) -> &'static [&'static str] {
        &["go"]
    }

    fn grammar_for(&self, _path: &ProjectPath) -> tree_sitter::Language {
        tree_sitter_go::LANGUAGE.into()
    }

    fn queries_for(&self, path: &ProjectPath) -> &CompiledQueries {
        self.queries.get_or_init(|| {
            CompiledQueries::compile(&self.grammar_for(path), GO_QUERIES)
                .expect("built-in Go .scm queries must match tree-sitter-go grammar")
        })
    }

    fn query_source_hash(&self, _path: &ProjectPath) -> [u8; 32] {
        GO_QUERIES.source_hash()
    }

    fn visibility_ladder(&self) -> &'static [Visibility] {
        &[Visibility::Namespace, Visibility::Exported]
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
            type_receiver_kinds: &["qualified_type", "generic_type", "pointer_type"],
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
        }
    }

    fn co_compiles_namespace(&self) -> bool {
        true
    }

    fn structural_interfaces(&self) -> bool {
        true
    }

    fn implicit_external_qualifiers(&self) -> bool {
        true
    }

    fn is_test_file(&self, path: &ProjectPath) -> bool {
        path.as_str().ends_with("_test.go")
    }

    fn is_builtin_type(&self, name: &str) -> bool {
        matches!(
            name,
            "any"
                | "bool"
                | "byte"
                | "comparable"
                | "complex64"
                | "complex128"
                | "error"
                | "float32"
                | "float64"
                | "int"
                | "int8"
                | "int16"
                | "int32"
                | "int64"
                | "rune"
                | "string"
                | "uint"
                | "uint8"
                | "uint16"
                | "uint32"
                | "uint64"
                | "uintptr"
                | "map"
        )
    }

    fn is_builtin_value(&self, name: &str) -> bool {
        matches!(
            name,
            "true"
                | "false"
                | "iota"
                | "nil"
                | "append"
                | "cap"
                | "clear"
                | "close"
                | "complex"
                | "copy"
                | "delete"
                | "imag"
                | "len"
                | "make"
                | "max"
                | "min"
                | "new"
                | "panic"
                | "print"
                | "println"
                | "real"
                | "recover"
        )
    }

    fn is_stdlib(&self, specifier: &str) -> bool {
        // In Go, standard library packages have no dot in the first path segment (`fmt`, `net/http`).
        let first = specifier.split('/').next().unwrap_or("");
        !first.is_empty() && !first.contains('.') && !specifier.starts_with('.')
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

    fn symbol_visibility(
        &self,
        _path: &ProjectPath,
        _decl_node: Node<'_>,
        name: &str,
        _source: &[u8],
    ) -> Visibility {
        if name.chars().next().is_some_and(|c| c.is_uppercase()) {
            Visibility::Exported
        } else {
            Visibility::Namespace
        }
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

    fn built_in_rules(&self) -> Vec<Rule> {
        vec![
            Rule {
                id: SmolStr::new_static("go:main"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("go:main")),
                effect: RuleEffect::ProductionRoot,
            },
            Rule {
                id: SmolStr::new_static("go:init"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("init"),
                    test_files_only: false,
                },
                effect: RuleEffect::ProductionRoot,
            },
            Rule {
                id: SmolStr::new_static("go:test-funcs"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("Test*"),
                    test_files_only: true,
                },
                effect: RuleEffect::TestRoot,
            },
            Rule {
                id: SmolStr::new_static("go:bench-funcs"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("Benchmark*"),
                    test_files_only: true,
                },
                effect: RuleEffect::TestRoot,
            },
            Rule {
                id: SmolStr::new_static("go:fuzz-funcs"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("Fuzz*"),
                    test_files_only: true,
                },
                effect: RuleEffect::TestRoot,
            },
            Rule {
                id: SmolStr::new_static("go:example-funcs"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("Example*"),
                    test_files_only: true,
                },
                effect: RuleEffect::TestRoot,
            },
            // Standard Go stdlib interfaces dispatched structurally (encoding/json, fmt, io, http, sql, sort).
            Rule {
                id: SmolStr::new_static("go:stdlib-marshal-json"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("MarshalJSON"),
                    test_files_only: false,
                },
                effect: RuleEffect::Witness,
            },
            Rule {
                id: SmolStr::new_static("go:stdlib-unmarshal-json"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("UnmarshalJSON"),
                    test_files_only: false,
                },
                effect: RuleEffect::Witness,
            },
            Rule {
                id: SmolStr::new_static("go:stdlib-marshal-text"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("MarshalText"),
                    test_files_only: false,
                },
                effect: RuleEffect::Witness,
            },
            Rule {
                id: SmolStr::new_static("go:stdlib-unmarshal-text"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("UnmarshalText"),
                    test_files_only: false,
                },
                effect: RuleEffect::Witness,
            },
            Rule {
                id: SmolStr::new_static("go:stdlib-marshal-binary"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("MarshalBinary"),
                    test_files_only: false,
                },
                effect: RuleEffect::Witness,
            },
            Rule {
                id: SmolStr::new_static("go:stdlib-unmarshal-binary"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("UnmarshalBinary"),
                    test_files_only: false,
                },
                effect: RuleEffect::Witness,
            },
            Rule {
                id: SmolStr::new_static("go:stdlib-serve-http"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("ServeHTTP"),
                    test_files_only: false,
                },
                effect: RuleEffect::Witness,
            },
            Rule {
                id: SmolStr::new_static("go:stdlib-stringer"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("String"),
                    test_files_only: false,
                },
                effect: RuleEffect::Witness,
            },
            Rule {
                id: SmolStr::new_static("go:stdlib-error"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("Error"),
                    test_files_only: false,
                },
                effect: RuleEffect::Witness,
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
                    && sym.kind == kndo_model::SymbolKind::Function
                {
                    sym.markers.push(kndo_model::Marker {
                        name: SmolStr::new_static("go:main"),
                        args: None,
                        span: sym.name_span,
                    });
                }
            }
        }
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
