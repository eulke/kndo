use kndo_model::{
    FileIR, Import, ImportResolution, ImportShape, ImportTiming, ProjectPath, Receiver, RefKind,
    Reference, TypeExpr, Visibility,
};
use kndo_syntax::extract::{node_span, node_text};
use kndo_syntax::{CompiledQueries, Language, QuerySetSource, ResolveContext, SyntaxProfile};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::sync::OnceLock;
use tree_sitter::Node;

const CSS_QUERIES: QuerySetSource = QuerySetSource {
    scopes: include_str!("scopes.scm"),
    symbols: include_str!("symbols.scm"),
    refs: include_str!("refs.scm"),
};

pub struct CssLanguage {
    queries: OnceLock<CompiledQueries>,
}

impl CssLanguage {
    pub fn new() -> Self {
        Self {
            queries: OnceLock::new(),
        }
    }
}

impl Default for CssLanguage {
    fn default() -> Self {
        Self::new()
    }
}

impl Language for CssLanguage {
    fn id(&self) -> &'static str {
        "css"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["css"]
    }

    fn grammar_for(&self, _path: &ProjectPath) -> tree_sitter::Language {
        tree_sitter_css::LANGUAGE.into()
    }

    fn queries_for(&self, path: &ProjectPath) -> &CompiledQueries {
        self.queries.get_or_init(|| {
            CompiledQueries::compile(&self.grammar_for(path), CSS_QUERIES)
                .expect("built-in CSS .scm queries must match tree-sitter-css grammar")
        })
    }

    fn query_source_hash(&self, _path: &ProjectPath) -> [u8; 32] {
        CSS_QUERIES.source_hash()
    }

    fn syntax_profile(&self) -> SyntaxProfile {
        SyntaxProfile {
            ident_kinds: &[
                "plain_value",
                "property_name",
                "class_name",
                "keyframes_name",
            ],
            unwrap_expr_kinds: &[],
            type_receiver_kinds: &[],
            pruned_ref_kinds: &["comment"],
            self_keywords: &[],
            super_keywords: &[],
            blank_idents: &[],
            non_ref_fields: &[],
            branch_kinds: &[],
            branch_operators: &[],
        }
    }

    fn visibility_ladder(&self) -> &'static [Visibility] {
        &[Visibility::File, Visibility::Exported]
    }

    fn is_test_file(&self, _path: &ProjectPath) -> bool {
        false
    }

    fn is_builtin_type(&self, _name: &str) -> bool {
        false
    }

    fn is_builtin_value(&self, name: &str) -> bool {
        matches!(
            name,
            "none"
                | "auto"
                | "inherit"
                | "initial"
                | "unset"
                | "revert"
                | "linear"
                | "ease"
                | "ease-in"
                | "ease-out"
                | "ease-in-out"
                | "infinite"
                | "forwards"
                | "backwards"
                | "both"
                | "alternate"
                | "alternate-reverse"
                | "reverse"
                | "normal"
                | "running"
                | "paused"
        )
    }

    fn is_stdlib(&self, specifier: &str) -> bool {
        specifier.starts_with("http://")
            || specifier.starts_with("https://")
            || specifier.starts_with("data:")
    }

    fn namespace_for(&self, path: &ProjectPath, _source: &[u8], _root: Node<'_>) -> Vec<SmolStr> {
        path.as_str().split('/').map(SmolStr::new).collect()
    }

    fn symbol_visibility(
        &self,
        _path: &ProjectPath,
        _decl_node: Node<'_>,
        _name: &str,
        _source: &[u8],
    ) -> Visibility {
        Visibility::Exported
    }

    fn parse_type_expr(&self, _node: Node<'_>, _source: &[u8]) -> Option<TypeExpr> {
        None
    }

    fn extract_imports(&self, root: Node<'_>, source: &[u8]) -> Vec<Import> {
        let mut out = Vec::new();
        collect_css_imports(root, source, &mut out);
        out
    }

    fn resolve_import(
        &self,
        specifier: &str,
        from_file: &ProjectPath,
        ctx: &ResolveContext<'_>,
    ) -> ImportResolution {
        let clean = specifier
            .trim()
            .split('?')
            .next()
            .unwrap_or("")
            .split('#')
            .next()
            .unwrap_or("")
            .trim();
        if clean.is_empty() {
            return ImportResolution::Unresolved;
        }
        if clean.starts_with("http://")
            || clean.starts_with("https://")
            || clean.starts_with("//")
            || clean.starts_with("data:")
        {
            return ImportResolution::Stdlib;
        }

        // Relative or root-relative stylesheet / asset path
        let cand = if let Some(stripped) = clean.strip_prefix('/') {
            ProjectPath::new(stripped)
        } else {
            ProjectPath::new(from_file.dir()).join(clean)
        };
        if let Some(fid) = ctx.file_id(&cand) {
            let mut v = SmallVec::new();
            v.push(fid);
            return ImportResolution::Files(v);
        }
        if ctx.file_exists(&cand) {
            return ImportResolution::Asset;
        }

        // Package import (`@import "normalize.css";` or `~pkg/style.css`)
        let pkg = clean.trim_start_matches('~');
        if !pkg.starts_with('.') {
            let top = if pkg.starts_with('@') {
                let mut parts = pkg.splitn(3, '/');
                match (parts.next(), parts.next()) {
                    (Some(a), Some(b)) => format!("{a}/{b}"),
                    _ => pkg.to_string(),
                }
            } else {
                pkg.split('/').next().unwrap_or(pkg).to_string()
            };
            return ImportResolution::ExternalPackage(SmolStr::new(top));
        }

        ImportResolution::Unresolved
    }

    fn post_extract(&self, _path: &ProjectPath, source: &[u8], root: Node<'_>, ir: &mut FileIR) {
        // Extract animation keyframe references (`animation: fadeIn 1s;` / `animation-name: fadeIn;`)
        // and fallback `var(--token)` references safely by appending to `ir.references`.
        collect_css_animation_refs(root, source, ir);
    }

    fn propose_symbol_fix(
        &self,
        req: &kndo_syntax::SymbolFixRequest<'_>,
    ) -> Option<kndo_model::Fix> {
        use crate::fix_helpers::*;
        if req.finding.check != kndo_model::Check::Unused {
            return None;
        }
        // For CSS class selectors (`.dead-btn`), expand span to the enclosing `rule_set` ONLY
        // when this class is the sole selector in that rule (never touch shared `.live, .dead`).
        if req.symbol.kind == kndo_model::SymbolKind::Variable {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&self.grammar_for(req.path)).ok()?;
            let tree = parser.parse(req.source, None)?;
            let node = tree.root_node().descendant_for_byte_range(
                req.symbol.span.start as usize,
                req.symbol.span.end as usize,
            )?;
            let mut cur = node;
            let mut rule_span = None;
            while let Some(parent) = cur.parent() {
                if parent.kind() == "selectors" {
                    // Only delete the entire rule_set when this selector is the sole selector.
                    if parent.named_child_count() != 1 {
                        return None;
                    }
                }
                if parent.kind() == "rule_set" {
                    rule_span = Some(kndo_model::Span::new(
                        parent.start_byte() as u32,
                        parent.end_byte() as u32,
                    ));
                    break;
                }
                cur = parent;
            }
            let span = rule_span?;
            let mut sym_copy = req.symbol.clone();
            sym_copy.span = span;
            let expanded_req = kndo_syntax::SymbolFixRequest {
                finding: req.finding,
                path: req.path,
                source: req.source,
                symbol: &sym_copy,
                target_visibility: req.target_visibility,
                incoming_ref_spans: req.incoming_ref_spans,
                file_symbol_names: req.file_symbol_names,
            };
            return propose_delete_symbol(
                &expanded_req,
                DeleteStyle {
                    attached_line_prefixes: &[],
                    block_comments: true,
                    leading_wrapper_keywords: &[],
                },
            );
        }
        propose_delete_symbol(
            req,
            DeleteStyle {
                attached_line_prefixes: &[],
                block_comments: true,
                leading_wrapper_keywords: &[],
            },
        )
    }
}

fn collect_css_imports(node: Node<'_>, source: &[u8], out: &mut Vec<Import>) {
    match node.kind() {
        "import_statement" => {
            if let Some(spec) = extract_first_css_url_or_string(node, source) {
                out.push(Import {
                    specifier: SmolStr::new(spec),
                    // `@import` brings custom properties and keyframes into scope.
                    shape: ImportShape::Glob,
                    timing: ImportTiming::Load,
                    span: node_span(node),
                });
            }
            return;
        }
        "call_expression" => {
            if let Some(fn_node) = node.named_child(0)
                && fn_node.kind() == "function_name"
                && node_text(fn_node, source).eq_ignore_ascii_case("url")
                && let Some(spec) = extract_first_css_url_or_string(node, source)
            {
                out.push(Import {
                    specifier: SmolStr::new(spec),
                    shape: ImportShape::SideEffect,
                    timing: ImportTiming::Load,
                    span: node_span(node),
                });
            }
            return;
        }
        _ => {}
    }

    let mut c = node.walk();
    for ch in node.named_children(&mut c) {
        collect_css_imports(ch, source, out);
    }
}

fn extract_first_css_url_or_string(node: Node<'_>, source: &[u8]) -> Option<String> {
    let mut c = node.walk();
    for ch in node.named_children(&mut c) {
        match ch.kind() {
            "string_value" => {
                let s = node_text(ch, source)
                    .trim()
                    .trim_matches(|ch| ch == '"' || ch == '\'');
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            }
            "plain_value" if node.kind() == "arguments" => {
                let s = node_text(ch, source).trim();
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            }
            "call_expression" | "arguments" => {
                if let Some(found) = extract_first_css_url_or_string(ch, source) {
                    return Some(found);
                }
            }
            _ => {}
        }
    }
    None
}

fn collect_css_animation_refs(node: Node<'_>, source: &[u8], ir: &mut FileIR) {
    if node.kind() == "declaration" {
        let mut c = node.walk();
        let mut prop_name: Option<&str> = None;
        for ch in node.named_children(&mut c) {
            if ch.kind() == "property_name" {
                prop_name = Some(node_text(ch, source));
                continue;
            }
            if matches!(prop_name, Some("animation" | "animation-name"))
                && ch.kind() == "plain_value"
            {
                let val = node_text(ch, source).trim();
                if !val.is_empty() && !is_css_animation_keyword(val) {
                    let local_target = ir
                        .symbols
                        .iter()
                        .enumerate()
                        .find(|(_, s)| s.name == val)
                        .map(|(i, _)| kndo_model::DeclIdx(i as u32));
                    ir.references.push(Reference {
                        name: SmolStr::new(val),
                        kind: RefKind::Bare,
                        enclosing: None,
                        receiver: Receiver::None,
                        arity: None,
                        local_target,
                        via_import: None,
                        span: node_span(ch),
                    });
                }
            }
        }
    }
    let mut c = node.walk();
    for ch in node.named_children(&mut c) {
        collect_css_animation_refs(ch, source, ir);
    }
}

fn is_css_animation_keyword(s: &str) -> bool {
    matches!(
        s,
        "none"
            | "infinite"
            | "linear"
            | "ease"
            | "ease-in"
            | "ease-out"
            | "ease-in-out"
            | "step-start"
            | "step-end"
            | "normal"
            | "reverse"
            | "alternate"
            | "alternate-reverse"
            | "forwards"
            | "backwards"
            | "both"
            | "running"
            | "paused"
            | "inherit"
            | "initial"
            | "unset"
    )
}
