use kndo_model::{
    DeclIdx, FileIR, FileRole, Import, ImportResolution, ImportShape, ImportTiming,
    LanguageSemantics, Marker, ProjectPath, Receiver, RefKind, Reference, Span, TypeExpr,
    Visibility, VisibilityModel,
};
use kndo_syntax::extract::{node_span, node_text};
use kndo_syntax::{CompiledQueries, Language, QuerySetSource, ResolveContext, SyntaxProfile};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::OnceLock;
use tree_sitter::Node;

const CSS_QUERIES: QuerySetSource = QuerySetSource {
    scopes: include_str!("scopes.scm"),
    symbols: include_str!("symbols.scm"),
    refs: include_str!("refs.scm"),
};

pub struct CssLanguage;

impl CssLanguage {
    pub fn new() -> Self {
        Self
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

    fn name(&self) -> &'static str {
        "CSS"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["css"]
    }

    fn comment(&self) -> Option<kndo_syntax::Comment> {
        Some(kndo_syntax::Comment {
            opens: "/*",
            closes: Some("*/"),
        })
    }

    fn grammar_for(&self, _path: &ProjectPath) -> tree_sitter::Language {
        tree_sitter_css::LANGUAGE.into()
    }

    fn queries_for(&self, path: &ProjectPath) -> &CompiledQueries {
        static QUERIES: OnceLock<CompiledQueries> = OnceLock::new();
        QUERIES.get_or_init(|| {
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
            path_member_kinds: &[],
            unwrap_container_expr_kinds: &[],
        }
    }

    fn semantics(&self) -> LanguageSemantics {
        LanguageSemantics {
            ecosystem: None,
            visibility_model: VisibilityModel::FlatGlobal,
            visibility_ladder: &[Visibility::Exported],
            strict_signature_visibility: false,
            ..LanguageSemantics::default()
        }
    }

    fn file_role(&self, path: &ProjectPath, source: &[u8]) -> FileRole {
        let s = path.as_str();
        if s.ends_with(".min.css") {
            return FileRole::Generated;
        }
        if !source.is_empty()
            && let Ok(text) = std::str::from_utf8(source)
        {
            let mut line_count = 0usize;
            let mut max_line_len = 0usize;
            for line in text.lines() {
                line_count += 1;
                if line.len() > max_line_len {
                    max_line_len = line.len();
                }
                if line_count > 10 {
                    break;
                }
            }
            if line_count <= 10 && max_line_len > 1000 {
                return FileRole::Generated;
            }
        }
        for dir in [
            "__tests__/",
            "fixtures/",
            "test/",
            "tests/",
            "testdata/",
            "snapshots/",
            "__snapshots__/",
        ] {
            if s.starts_with(dir) || s.contains(&format!("/{dir}")) {
                return FileRole::Test;
            }
        }
        if s.contains(".test.") || s.contains(".spec.") {
            FileRole::Test
        } else {
            FileRole::Production
        }
    }

    fn extractor_version(&self) -> u32 {
        3
    }

    fn needs_syntax_recovery(&self, source: &[u8]) -> bool {
        [
            b"@plugin".as_slice(),
            b"@config".as_slice(),
            b"@source".as_slice(),
            b"@custom-variant".as_slice(),
            b"@utility".as_slice(),
            b"@variant".as_slice(),
        ]
        .iter()
        .any(|pat| source.windows(pat.len()).any(|w| w == *pat))
    }

    fn recover_parse_source(&self, source: &[u8]) -> Option<Vec<u8>> {
        recover_css_syntax(source)
    }

    fn is_builtin_type(&self, name: &str) -> bool {
        crate::builtins::css().has_type(name)
    }

    fn is_builtin_value(&self, name: &str) -> bool {
        crate::builtins::css().has_value(name)
    }

    fn is_stdlib(&self, specifier: &str) -> bool {
        crate::builtins::css().has_stdlib(specifier)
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
        if let Some(stripped) = clean.strip_prefix('/') {
            let mut candidates: Vec<ProjectPath> = Vec::new();
            let mut push_cand = |p: ProjectPath| {
                if !candidates.contains(&p) {
                    candidates.push(p);
                }
            };
            let mut push_base = |base: &str, rel: &str| {
                let p = if base.is_empty() {
                    ProjectPath::new(rel)
                } else {
                    ProjectPath::new(base).join(rel)
                };
                push_cand(p);
            };

            let css_dir = from_file.dir();
            push_base(css_dir, stripped);
            for sub in ["public", "static", "assets", "docs"] {
                let b = if css_dir.is_empty() {
                    sub.to_string()
                } else {
                    format!("{css_dir}/{sub}")
                };
                push_base(&b, stripped);
            }

            if let Some(unit) = ctx
                .units
                .iter()
                .filter(|u| {
                    let r = u.root_dir.as_str();
                    r.is_empty()
                        || from_file.as_str() == r
                        || (from_file.as_str().starts_with(r)
                            && from_file.as_str().as_bytes().get(r.len()) == Some(&b'/'))
                })
                .max_by_key(|u| u.root_dir.as_str().len())
            {
                let ur = unit.root_dir.as_str();
                push_base(ur, stripped);
                for sub in ["public", "static", "assets", "docs"] {
                    let b = if ur.is_empty() {
                        sub.to_string()
                    } else {
                        format!("{ur}/{sub}")
                    };
                    push_base(&b, stripped);
                }
            }

            let mut cur = css_dir;
            while !cur.is_empty() {
                push_base(cur, stripped);
                for sub in ["public", "static", "assets", "docs"] {
                    push_base(&format!("{cur}/{sub}"), stripped);
                }
                cur = cur.rsplit_once('/').map_or("", |(parent, _)| parent);
            }

            push_base("", stripped);
            for sub in ["public", "static", "assets", "docs"] {
                push_base(sub, stripped);
            }

            for cand in &candidates {
                if let Some(fid) = ctx.file_id(cand) {
                    let mut v = SmallVec::new();
                    v.push(fid);
                    return ImportResolution::Files(v);
                }
                if ctx.file_exists(cand) {
                    return ImportResolution::Asset;
                }
            }
            return ImportResolution::Unresolved;
        }

        let cand = ProjectPath::new(from_file.dir()).join(clean);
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
        tag_css_at_rule_markers(root, source, ir);
        enclose_rule_refs(root, ir);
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
    if node.kind() == "arguments" {
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            if ch.kind() == "string_value" {
                let s = node_text(ch, source)
                    .trim()
                    .trim_matches(|ch| ch == '"' || ch == '\'');
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            }
        }
        let raw = node_text(node, source).trim();
        let inner = raw
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or(raw)
            .trim()
            .trim_matches(|ch| ch == '"' || ch == '\'');
        if !inner.is_empty() {
            return Some(inner.to_string());
        }
        return None;
    }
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

/// A rule whose only selector names one class goes with that class: `kndo
/// fix` deletes the whole rule (see `propose_symbol_fix`), so what its
/// declarations refer to is code of the class. In nested rules the
/// innermost one's class wins.
fn enclose_rule_refs(root: Node<'_>, ir: &mut FileIR) {
    let decl_at: HashMap<(u32, u32), DeclIdx> = ir
        .symbols
        .iter()
        .enumerate()
        .map(|(i, s)| ((s.span.start, s.span.end), DeclIdx(i as u32)))
        .collect();
    let mut rules: Vec<(Span, DeclIdx)> = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        let selectors = children.iter().find(|n| n.kind() == "selectors");
        let block = children.iter().find(|n| n.kind() == "block");
        if node.kind() == "rule_set"
            && let (Some(selectors), Some(block)) = (selectors, block)
            && selectors.named_child_count() == 1
        {
            let mut classes = Vec::new();
            let mut inside = vec![*selectors];
            while let Some(n) = inside.pop() {
                let at = (n.start_byte() as u32, n.end_byte() as u32);
                match (n.kind(), decl_at.get(&at)) {
                    ("class_selector", Some(&decl)) => classes.push(decl),
                    _ => {
                        let mut c = n.walk();
                        inside.extend(n.named_children(&mut c));
                    }
                }
            }
            if let [class] = classes.as_slice() {
                rules.push((node_span(*block), *class));
            }
        }
        stack.extend(children);
    }
    // Larger blocks first, so a rule nested in another encloses last.
    rules.sort_by_key(|(span, _)| Reverse(span.end.saturating_sub(span.start)));
    let mut free: Vec<usize> = (0..ir.references.len())
        .filter(|&i| ir.references.get(i).is_some_and(|r| r.enclosing.is_none()))
        .collect();
    free.sort_by_key(|&i| ir.references.get(i).map(|r| r.span.start));
    for (block, class) in rules {
        let start_of = |i: &usize| ir.references.get(*i).map_or(0, |r| r.span.start);
        let from = free.partition_point(|i| start_of(i) < block.start);
        let to = free.partition_point(|i| start_of(i) < block.end);
        for &i in free.get(from..to).into_iter().flatten() {
            if let Some(r) = ir.references.get_mut(i)
                && block.encloses(r.span)
            {
                r.enclosing = Some(class);
            }
        }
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

fn tag_css_at_rule_markers(root: Node<'_>, source: &[u8], ir: &mut FileIR) {
    let mut at_rules: Vec<(Span, SmolStr)> = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "at_rule" {
            let mut c = node.walk();
            for ch in node.named_children(&mut c) {
                if ch.kind() == "at_keyword" {
                    let kw = node_text(ch, source).trim().trim_start_matches('@');
                    if !kw.is_empty() {
                        at_rules.push((node_span(node), SmolStr::new(kw)));
                    }
                    break;
                }
            }
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            stack.push(ch);
        }
    }
    if at_rules.is_empty() {
        return;
    }
    for sym in &mut ir.symbols {
        if let Some((_, kw)) = at_rules
            .iter()
            .filter(|(sp, _)| sp.encloses(sym.span))
            .min_by_key(|(sp, _)| sp.end - sp.start)
        {
            let marker_name = SmolStr::new(format!("css:at-rule:{kw}"));
            if !sym.markers.iter().any(|m| m.name == marker_name) {
                sym.markers.push(Marker {
                    name: marker_name,
                    args: None,
                    span: sym.name_span,
                });
            }
        }
    }
}

/// Byte-length-preserving source recovery for CSS4/Tailwind v4 at-rules unsupported by
/// `tree-sitter-css` (`@plugin "..."`, `@config "..."`, `@source "..."`, `@custom-variant ...`,
/// `@utility ... { ... }`, `@variant ... { ... }`). Preserves exact byte offsets and newlines.
fn recover_css_syntax(source: &[u8]) -> Option<Vec<u8>> {
    let mut out = source.to_vec();
    let n = out.len();
    let mut changed = false;
    let mut i = 0usize;

    while i < n {
        if out[i] == b'/' && i + 1 < n && out[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(out[i] == b'*' && out[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(n);
            continue;
        }
        if out[i] == b'"' || out[i] == b'\'' {
            let q = out[i];
            i += 1;
            while i < n {
                if out[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if out[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if out[i] != b'@' {
            i += 1;
            continue;
        }

        let name_start = i + 1;
        let mut name_end = name_start;
        while name_end < n
            && (out[name_end].is_ascii_alphanumeric()
                || out[name_end] == b'-'
                || out[name_end] == b'_')
        {
            name_end += 1;
        }
        if name_end == name_start {
            i += 1;
            continue;
        }
        let kw = &out[name_start..name_end];

        if kw == b"plugin" {
            let mut j = name_end;
            while j < n && matches!(out[j], b' ' | b'\t') {
                j += 1;
            }
            if j < n && (out[j] == b'"' || out[j] == b'\'') {
                let q = out[j];
                j += 1;
                while j < n && out[j] != q && out[j] != b'\n' {
                    if out[j] == b'\\' && j + 1 < n {
                        j += 2;
                    } else {
                        j += 1;
                    }
                }
                if j < n && out[j] == q {
                    j += 1;
                    while j < n && matches!(out[j], b' ' | b'\t') {
                        j += 1;
                    }
                    if j < n && out[j] == b';' {
                        out[name_start..name_end].copy_from_slice(b"import");
                        changed = true;
                        i = j + 1;
                        continue;
                    }
                }
            }
        }

        if matches!(
            kw,
            b"plugin" | b"config" | b"source" | b"custom-variant" | b"utility" | b"variant"
        ) {
            let mut j = name_end;
            let mut paren_depth = 0usize;
            let mut brace_depth = 0usize;
            let mut stmt_end = None;
            while j < n {
                if out[j] == b'/' && j + 1 < n && out[j + 1] == b'*' {
                    j += 2;
                    while j + 1 < n && !(out[j] == b'*' && out[j + 1] == b'/') {
                        j += 1;
                    }
                    j = (j + 2).min(n);
                    continue;
                }
                if out[j] == b'"' || out[j] == b'\'' {
                    let q = out[j];
                    j += 1;
                    while j < n {
                        if out[j] == b'\\' && j + 1 < n {
                            j += 2;
                            continue;
                        }
                        if out[j] == q {
                            j += 1;
                            break;
                        }
                        j += 1;
                    }
                    continue;
                }
                match out[j] {
                    b'(' => paren_depth += 1,
                    b')' => paren_depth = paren_depth.saturating_sub(1),
                    b'{' if paren_depth == 0 => brace_depth += 1,
                    b'}' if paren_depth == 0 && brace_depth > 0 => {
                        brace_depth -= 1;
                        if brace_depth == 0 {
                            stmt_end = Some(j + 1);
                            break;
                        }
                    }
                    b';' if paren_depth == 0 && brace_depth == 0 => {
                        stmt_end = Some(j + 1);
                        break;
                    }
                    _ => {}
                }
                j += 1;
            }
            let end = stmt_end.unwrap_or_else(|| {
                let mut e = name_end;
                while e < n && out[e] != b'\n' {
                    e += 1;
                }
                e
            });
            for b in &mut out[i..end] {
                if *b != b'\n' {
                    *b = b' ';
                }
            }
            changed = true;
            i = end;
            continue;
        }

        i = name_end;
    }

    changed.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kndo_model::FileId;
    use kndo_syntax::extract_file;

    #[test]
    fn css_url_integer_prefix_and_root_relative_unresolved() {
        let lang = CssLanguage::new();
        let src = br#"
.bg { background: url(1x1.jpg); }
.icon { background: url('/img/missing.png'); }
"#;
        let ir = extract_file(&lang, &ProjectPath::new("site/static/css/main.css"), src).unwrap();
        assert_eq!(ir.imports.len(), 2);
        assert_eq!(ir.imports[0].specifier, "1x1.jpg");
        assert_eq!(ir.imports[1].specifier, "/img/missing.png");

        let dummy_lookup = |_p: &ProjectPath| -> Option<FileId> { None };
        let dummy_exists = |_p: &ProjectPath| false;
        let dummy_files = |_d: &str| -> Vec<FileId> { Vec::new() };
        let dummy_dir_exists = |_d: &str| false;
        let ctx = ResolveContext::new(
            &dummy_lookup,
            &dummy_exists,
            &dummy_files,
            &dummy_files,
            &dummy_dir_exists,
            &[],
            &[],
        );
        let res = lang.resolve_import(
            "/img/missing.png",
            &ProjectPath::new("site/static/css/main.css"),
            &ctx,
        );
        assert_eq!(res, ImportResolution::Unresolved);
    }

    #[test]
    fn css_minified_detection_and_tailwind_v4_recovery() {
        let lang = CssLanguage::new();
        assert_eq!(
            lang.file_role(&ProjectPath::new("dist/animate.min.css"), b""),
            FileRole::Generated
        );
        let long_line = format!(".a{{color:red;{} }}\n", "/*x*/".repeat(250));
        assert_eq!(
            lang.file_role(&ProjectPath::new("dist/bundle.css"), long_line.as_bytes()),
            FileRole::Generated
        );

        let tw_src = br#"@import "tailwindcss";
@plugin "tailwindcss-animate";
@source "../src";
@custom-variant dark (&:is(.dark *));
@utility tab-4 {
  tab-size: 4;
}
@theme inline {
  --color-brand: #123456;
}
"#;
        let ir = extract_file(&lang, &ProjectPath::new("app/globals.css"), tw_src).unwrap();
        assert!(
            ir.unread.is_empty(),
            "expected zero unread spans after Tailwind v4 recovery, got {:?}",
            ir.unread
        );
        assert!(
            ir.imports
                .iter()
                .any(|i| i.specifier == "tailwindcss-animate"),
            "expected @plugin import preserved, got {:?}",
            ir.imports
        );
        let brand = ir
            .symbols
            .iter()
            .find(|s| s.name == "--color-brand")
            .expect("--color-brand symbol");
        assert!(
            brand.markers.iter().any(|m| m.name == "css:at-rule:theme"),
            "expected css:at-rule:theme marker, got {:?}",
            brand.markers
        );
    }
}
