use crate::unread::{collect_suppressions, collect_unread, is_generated_header};
use crate::{Language, LocalBindingSummary, SyntaxError, SyntaxProfile};
use kndo_model::{
    CallbackHintSource, DeclIdx, FileIR, FileRole, Import, ImportIdx, ImportShape, Marker, Param,
    ProjectPath, Receiver, RefIdx, RefKind, Reference, Relation, RelationKind, Span, Symbol,
    SymbolKind, TypeExpr,
};
use smol_str::SmolStr;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use streaming_iterator::StreamingIterator;
use tree_sitter::{Node, Parser, QueryCursor};

#[derive(Debug, Clone)]
struct Scope {
    span: Span,
    parent: Option<usize>,
    hoisted: bool,
    bindings: Vec<LocalBinding>,
}

#[derive(Debug, Clone)]
struct LocalBinding {
    local_id: u32,
    name: SmolStr,
    name_span: Span,
    declared_type: Option<TypeExpr>,
    init_span: Option<Span>,
    iter_span: Option<Span>,
    iter_ident: Option<SmolStr>,
    /// Span of the binding's initializer/iterable expression (for hoisted scopes where uses can
    /// precede declaration textually, e.g. comprehensions, excluding self-reference in RHS).
    rhs_span: Option<Span>,
    /// Span of the innermost scope where this binding is visible.
    decl_start: u32,
}

#[derive(Debug, Clone)]
struct ImportLocal {
    import_idx: ImportIdx,
    is_namespace: bool,
}

/// Maps byte spans inside a parsed buffer back to byte spans in the original host file.
#[derive(Debug, Clone, Copy)]
struct SpanMap {
    buf_start: u32,
    buf_end: u32,
    host_start: u32,
}

impl SpanMap {
    const IDENTITY: Self = Self {
        buf_start: 0,
        buf_end: u32::MAX,
        host_start: 0,
    };

    fn map(self, sp: Span) -> Option<Span> {
        if sp.start < self.buf_start || sp.end > self.buf_end {
            return None;
        }
        Some(Span::new(
            self.host_start + (sp.start - self.buf_start),
            self.host_start + (sp.end - self.buf_start),
        ))
    }
}

/// Parse `source` and run the generic 4-pass `.scm` extractor to build a self-contained `FileIR`.
pub fn extract_file(
    lang: &dyn Language,
    path: &ProjectPath,
    source: &[u8],
) -> Result<FileIR, SyntaxError> {
    if let Some(custom) = lang.extract_custom(path, source) {
        return custom;
    }
    let mut grammar = lang.grammar_for(path);
    let mut parser = Parser::new();
    parser.set_language(&grammar)?;
    let mut tree = parser
        .parse(source, None)
        .ok_or_else(|| SyntaxError::ParseFailed { path: path.clone() })?;
    let mut recovered_buf: Option<Vec<u8>> = None;
    if (tree.root_node().has_error() || lang.needs_syntax_recovery(source))
        && let Some(rec) = lang.recover_parse_source(source)
        && rec.len() == source.len()
        && let Some(rec_tree) = parser.parse(&rec, None)
    {
        let orig_err = collect_unread(tree.root_node(), source).len();
        let new_err = collect_unread(rec_tree.root_node(), &rec).len();
        if !rec_tree.root_node().has_error() || new_err < orig_err {
            tree = rec_tree;
            recovered_buf = Some(rec);
        }
    }
    let parse_src = recovered_buf.as_deref().unwrap_or(source);
    if tree.root_node().has_error()
        && let Some(fb_grammar) = lang.fallback_grammar_for(path, parse_src, tree.root_node())
    {
        let mut fb_parser = Parser::new();
        fb_parser.set_language(&fb_grammar)?;
        if let Some(fb_tree) = fb_parser.parse(parse_src, None) {
            let orig_err = collect_unread(tree.root_node(), parse_src).len();
            let fb_err = collect_unread(fb_tree.root_node(), parse_src).len();
            if !fb_tree.root_node().has_error() || fb_err < orig_err {
                tree = fb_tree;
                grammar = fb_grammar;
                parser.set_language(&grammar)?;
            }
        }
    }
    let root = tree.root_node();
    let queries = lang.queries_for_grammar(path, &grammar);

    let mut ir = FileIR::empty(lang.id());
    ir.namespace = lang.namespace_for(path, parse_src, root);
    ir.role = if is_generated_header(source) {
        FileRole::Generated
    } else {
        lang.file_role(path, source)
    };
    ir.suppressions = collect_suppressions(source);
    ir.unread = collect_unread(root, source);
    ir.line_count = source.iter().filter(|&&b| b == b'\n').count() as u32 + 1;

    // Track byte spans that are declaration/binder/import names so they are never emitted as uses.
    let mut binder_spans: BTreeSet<Span> = BTreeSet::new();

    // --- PASS 1: Symbols & Relations (symbols.scm) ---
    let mut sym_init_spans: HashMap<DeclIdx, Span> = HashMap::new();
    extract_symbols_and_relations(
        lang,
        path,
        parse_src,
        root,
        queries,
        &mut ir,
        &mut binder_spans,
        &mut sym_init_spans,
    );

    // --- PASS 2: Imports ---
    ir.imports = lang.extract_imports(root, parse_src);
    let import_locals = index_import_locals(&ir.imports, &mut binder_spans);

    // --- PASS 3: Lexical Scopes & Local Bindings (scopes.scm) ---
    let mut next_local_id: u32 = 0;
    let scopes = extract_scopes(
        lang,
        parse_src,
        root,
        queries,
        &ir,
        &mut binder_spans,
        &mut next_local_id,
    );
    let mut binding_summaries: Vec<LocalBindingSummary> = scopes
        .iter()
        .flat_map(|s| s.bindings.iter())
        .map(|b| LocalBindingSummary {
            local_id: b.local_id,
            name: b.name.clone(),
            name_span: b.name_span,
            has_declared_type: b.declared_type.is_some(),
        })
        .collect();
    binding_summaries.sort_by_key(|b| b.local_id);
    ir.callback_hints = lang.collect_callback_hints(root, parse_src, &binding_summaries);

    // --- PASS 4: References & Structured Receivers (refs.scm) ---
    let mut expr_ref_by_span: HashMap<Span, RefIdx> = HashMap::new();
    let mut emitted_name_spans: BTreeSet<Span> = BTreeSet::new();
    let top_symbols = index_top_symbols(&ir);
    extract_references_into(
        lang,
        parse_src,
        root,
        queries,
        &scopes,
        &import_locals,
        &top_symbols,
        &binder_spans,
        SpanMap::IDENTITY,
        &mut expr_ref_by_span,
        &mut emitted_name_spans,
        &mut ir,
    );

    // --- PASS 4b: Optional embedded fragments (e.g. re-parsing opaque macro token trees) ---
    extract_embedded_fragments(
        lang,
        &mut parser,
        parse_src,
        root,
        queries,
        &scopes,
        &import_locals,
        &top_symbols,
        SpanMap::IDENTITY,
        &mut next_local_id,
        &mut expr_ref_by_span,
        &mut emitted_name_spans,
        &mut ir,
        0,
    );

    // Link symbol initializers (`const api = createApi()` -> `init_ref`)
    for (decl_idx, init_span) in sym_init_spans {
        if let Some(&ref_idx) = expr_ref_by_span.get(&init_span) {
            ir.symbols[decl_idx.index()].init_ref = Some(ref_idx);
        }
    }

    // Normalize callback `CallArg` spans to the emitted `Reference::span` when mapped
    // via `expr_ref_by_span` (allows language hooks to report either the call expression
    // span or the callee identifier span).
    for hint in &mut ir.callback_hints {
        if let CallbackHintSource::CallArg { ref_span, .. } = &mut hint.source
            && let Some(&ridx) = expr_ref_by_span.get(ref_span)
        {
            *ref_span = ir.references[ridx.index()].span;
        }
    }

    // Language-specific finishing touches (e.g. Go `//go:build`, TS `export { a as b }`).
    lang.post_extract(path, parse_src, root, &mut ir);

    Ok(ir)
}

#[allow(clippy::too_many_arguments)]
fn extract_symbols_and_relations(
    lang: &dyn Language,
    path: &ProjectPath,
    source: &[u8],
    root: Node<'_>,
    queries: &crate::CompiledQueries,
    ir: &mut FileIR,
    binder_spans: &mut BTreeSet<Span>,
    sym_init_spans: &mut HashMap<DeclIdx, Span>,
) {
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&queries.symbols, root, source);

    // Deduplicate symbol captures by name_span (keeping the first/more-specific pattern,
    // e.g. `interface` before generic `type_spec`).
    let mut seen_symbols: BTreeMap<Span, usize> = BTreeMap::new();
    let mut pending_relations: Vec<(Span, RelationKind, TypeExpr, Span)> = Vec::new();
    // Attach parameters/type_params/markers/return_type matched in separate patterns by enclosing decl span.
    let mut extra_params: HashMap<Span, Vec<Param>> = HashMap::new();
    let mut extra_return_type: HashMap<Span, TypeExpr> = HashMap::new();
    let mut extra_type_params: HashMap<Span, Vec<SmolStr>> = HashMap::new();
    let mut extra_markers: HashMap<Span, Vec<Marker>> = HashMap::new();

    while let Some(m) = matches.next() {
        let props = queries.symbols.property_settings(m.pattern_index);
        let prop_str = |key: &str| -> Option<&str> {
            props
                .iter()
                .find(|p| p.key.as_ref() == key)
                .and_then(|p| p.value.as_deref())
        };

        // Check if this match is a relation pattern.
        if let (Some(rel_cap), Some(tgt_cap)) = (queries.cap_rel_node, queries.cap_rel_target) {
            let rel_node = find_cap(m, rel_cap);
            let tgt_node = find_cap(m, tgt_cap);
            if let (Some(rn), Some(tn)) = (rel_node, tgt_node) {
                if let Some(ty) = lang.parse_type_expr(tn, source) {
                    let kind = match prop_str("relation") {
                        Some("implements") => RelationKind::Implements,
                        Some("embeds") => RelationKind::Embeds,
                        _ => RelationKind::Extends,
                    };
                    pending_relations.push((node_span(rn), kind, ty, node_span(tn)));
                }
                continue;
            }
        }

        // Check if this match attaches params / type_params / markers / return_type to a symbol node.
        if let Some(sym_node_cap) = queries.cap_sym_node
            && let Some(sn) = find_cap(m, sym_node_cap)
            && queries.cap_sym_name.and_then(|c| find_cap(m, c)).is_none()
        {
            let decl_span = node_span(sn);
            let profile = lang.syntax_profile();
            let param_name_node = queries.cap_sym_param_name.and_then(|c| find_cap(m, c));
            let param_type_node = queries.cap_sym_param_type.and_then(|c| find_cap(m, c));
            if param_name_node.is_some() || param_type_node.is_some() {
                let p_name = param_name_node
                    .map(|pn| lang.normalize_ident(node_text(pn, source)))
                    .unwrap_or("");
                let p_ty = param_type_node.and_then(|t| lang.parse_type_expr(t, source));
                if let Some(pn) = param_name_node
                    && profile.ident_kinds.contains(&pn.kind())
                {
                    binder_spans.insert(node_span(pn));
                }
                extra_params.entry(decl_span).or_default().push(Param {
                    name: SmolStr::new(p_name),
                    ty: p_ty,
                });
            }
            if let Some(rt_cap) = queries.cap_sym_return_type
                && let Some(rt) = find_cap(m, rt_cap)
                && let Some(ty) = lang.parse_type_expr(rt, source)
            {
                extra_return_type.entry(decl_span).or_insert(ty);
            }
            if let Some(tp_cap) = queries.cap_sym_type_param
                && let Some(tp) = find_cap(m, tp_cap)
            {
                binder_spans.insert(node_span(tp));
                extra_type_params
                    .entry(decl_span)
                    .or_default()
                    .push(SmolStr::new(lang.normalize_ident(node_text(tp, source))));
            }
            if let Some(mk_cap) = queries.cap_sym_marker
                && let Some(mk) = find_cap(m, mk_cap)
            {
                extra_markers.entry(decl_span).or_default().push(Marker {
                    name: SmolStr::new(node_text(mk, source)),
                    args: None,
                    span: node_span(mk),
                });
            }
            continue;
        }

        // Main symbol declaration pattern.
        let Some(name_node) = queries.cap_sym_name.and_then(|c| find_cap(m, c)) else {
            continue;
        };
        let decl_node = queries
            .cap_sym_node
            .and_then(|c| find_cap(m, c))
            .unwrap_or(name_node);

        let name = lang.normalize_ident(node_text(name_node, source));
        let profile = lang.syntax_profile();
        if name.is_empty()
            || profile.blank_idents.contains(&name)
            || lang.is_non_symbol_node(decl_node, source)
        {
            continue;
        }
        let kind = parse_symbol_kind(prop_str("kind").unwrap_or("function"));
        let name_span = node_span(name_node);
        let decl_span = node_span(decl_node);

        if seen_symbols.contains_key(&name_span) {
            continue;
        }

        binder_spans.insert(name_span);

        let declared_type = queries
            .cap_sym_type
            .and_then(|c| find_cap(m, c))
            .and_then(|t| lang.parse_type_expr(t, source));
        let return_type = queries
            .cap_sym_return_type
            .and_then(|c| find_cap(m, c))
            .and_then(|t| lang.parse_type_expr(t, source));
        let owner_type = queries
            .cap_sym_owner_type
            .and_then(|c| find_cap(m, c))
            .and_then(|t| lang.parse_type_expr(t, source));
        let init_node = queries.cap_sym_init.and_then(|c| find_cap(m, c));

        // If declared_type is missing, see if initializer gives an immediate syntactic hint
        // (e.g. `const svc = new UserService()` or `var c = &Config{}`).
        let declared_type =
            declared_type.or_else(|| init_node.and_then(|init| lang.expr_type_hint(init, source)));

        let visibility = lang.symbol_visibility(path, decl_node, name, source);
        let body_lines = (decl_node
            .end_position()
            .row
            .saturating_sub(decl_node.start_position().row)
            + 1) as u32;

        let idx = ir.symbols.len();
        seen_symbols.insert(name_span, idx);
        if let Some(init) = init_node {
            sym_init_spans.insert(DeclIdx(idx as u32), node_span(init));
        }

        let (body_fingerprint, cyclomatic) = if kind.is_callable() {
            let profile = lang.syntax_profile();
            compute_callable_metrics(decl_node, name_span, body_lines, source, &profile)
        } else {
            (None, 0)
        };

        ir.symbols.push(Symbol {
            name: SmolStr::new(name),
            kind,
            visibility,
            owner: None,
            owner_type,
            exported_as: None,
            additional_exports: Vec::new(),
            span: decl_span,
            name_span,
            declared_type,
            params: Vec::new(),
            return_type,
            type_params: Vec::new(),
            init_ref: None,
            markers: Vec::new(),
            body_lines,
            body_fingerprint,
            cyclomatic,
            is_static: false,
        });
    }

    // Sort symbols deterministically by (span.start, name_span.start, kind) and remap init_spans.
    let mut order: Vec<usize> = (0..ir.symbols.len()).collect();
    order.sort_by_key(|&i| {
        (
            ir.symbols[i].span.start,
            ir.symbols[i].name_span.start,
            ir.symbols[i].kind,
        )
    });

    let mut old_to_new = vec![0usize; ir.symbols.len()];
    for (new_idx, &old_idx) in order.iter().enumerate() {
        old_to_new[old_idx] = new_idx;
    }
    let old_symbols = std::mem::take(&mut ir.symbols);
    ir.symbols = order.iter().map(|&i| old_symbols[i].clone()).collect();

    let remapped_inits: HashMap<DeclIdx, Span> = sym_init_spans
        .drain()
        .map(|(old, sp)| (DeclIdx(old_to_new[old.index()] as u32), sp))
        .collect();
    *sym_init_spans = remapped_inits;

    // Attach extra params, return_type, type_params, markers by exact decl span.
    for sym in &mut ir.symbols {
        if let Some(ps) = extra_params.remove(&sym.span) {
            sym.params = ps;
        }
        if sym.return_type.is_none()
            && let Some(rt) = extra_return_type.remove(&sym.span)
        {
            sym.return_type = Some(rt);
        }
        if let Some(tps) = extra_type_params.remove(&sym.span) {
            sym.type_params = tps;
        }
        if let Some(mks) = extra_markers.remove(&sym.span) {
            sym.markers = mks;
        }
    }

    // Assign enclosing `owner` by innermost enclosing type/interface/module symbol span.
    let spans: Vec<(Span, SymbolKind)> = ir.symbols.iter().map(|s| (s.span, s.kind)).collect();
    for i in 0..ir.symbols.len() {
        let my_span = spans[i].0;
        let mut best_owner: Option<(usize, u32)> = None;
        for (j, &(other_span, other_kind)) in spans.iter().enumerate() {
            if i == j {
                continue;
            }
            if (other_kind.is_type_like() || other_kind == SymbolKind::Module)
                && other_span.encloses(my_span)
                && other_span != my_span
            {
                let len = other_span.end - other_span.start;
                if best_owner.is_none_or(|(_, best_len)| len < best_len) {
                    best_owner = Some((j, len));
                }
            }
        }
        if let Some((owner_idx, _)) = best_owner {
            ir.symbols[i].owner = Some(DeclIdx(owner_idx as u32));
        }
    }

    // Attach relations to their declaring type symbol (or first out-of-body extension member).
    for (rel_span, kind, target, target_span) in pending_relations {
        if let Some(owner_idx) = find_enclosing_type_symbol(&ir.symbols, rel_span)
            .or_else(|| find_out_of_body_member_symbol(&ir.symbols, rel_span))
        {
            ir.relations.push(Relation {
                from: owner_idx,
                kind,
                target,
                span: target_span,
            });
        }
    }
}

fn index_import_locals(
    imports: &[Import],
    binder_spans: &mut BTreeSet<Span>,
) -> HashMap<SmolStr, ImportLocal> {
    let mut map = HashMap::new();
    for (i, imp) in imports.iter().enumerate() {
        let idx = ImportIdx(i as u32);
        match &imp.shape {
            ImportShape::Bindings(bs) | ImportShape::Reexport(bs) => {
                for b in bs {
                    binder_spans.insert(b.span);
                    map.insert(
                        b.local.clone(),
                        ImportLocal {
                            import_idx: idx,
                            is_namespace: false,
                        },
                    );
                }
            }
            ImportShape::Namespace { local } => {
                binder_spans.insert(imp.span);
                map.insert(
                    local.clone(),
                    ImportLocal {
                        import_idx: idx,
                        is_namespace: true,
                    },
                );
            }
            _ => {}
        }
    }
    map
}

fn extract_scopes(
    lang: &dyn Language,
    source: &[u8],
    root: Node<'_>,
    queries: &crate::CompiledQueries,
    ir: &FileIR,
    binder_spans: &mut BTreeSet<Span>,
    next_local_id: &mut u32,
) -> Vec<Scope> {
    let mut raw_scopes: BTreeMap<Span, bool> = BTreeMap::new();
    raw_scopes.insert(node_span(root), false);

    let mut raw_bindings: Vec<LocalBinding> = Vec::new();
    collect_scopes_and_bindings(
        lang,
        source,
        root,
        queries,
        ir,
        SpanMap::IDENTITY,
        binder_spans,
        &mut raw_scopes,
        &mut raw_bindings,
    );

    // Build scope tree sorted widest-first so parent is always an earlier index.
    let mut scope_spans: Vec<(Span, bool)> = raw_scopes.into_iter().collect();
    scope_spans.sort_by_key(|(s, _)| (s.start, std::cmp::Reverse(s.end)));

    let mut scopes: Vec<Scope> = Vec::with_capacity(scope_spans.len());
    for (sp, hoisted) in scope_spans {
        let mut parent = None;
        for (i, existing) in scopes.iter().enumerate().rev() {
            if existing.span.encloses(sp) && existing.span != sp {
                parent = Some(i);
                break;
            }
        }
        scopes.push(Scope {
            span: sp,
            parent,
            hoisted,
            bindings: Vec::new(),
        });
    }

    attach_bindings_to_scopes(raw_bindings, &mut scopes, next_local_id);
    scopes
}

#[allow(clippy::too_many_arguments)]
fn collect_scopes_and_bindings(
    lang: &dyn Language,
    source: &[u8],
    root: Node<'_>,
    queries: &crate::CompiledQueries,
    ir: &FileIR,
    span_map: SpanMap,
    binder_spans: &mut BTreeSet<Span>,
    raw_scopes: &mut BTreeMap<Span, bool>,
    raw_bindings: &mut Vec<LocalBinding>,
) {
    let profile = lang.syntax_profile();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&queries.scopes, root, source);
    while let Some(m) = matches.next() {
        if let Some(sc_cap) = queries.cap_scope
            && let Some(sc) = find_cap(m, sc_cap)
            && let Some(mapped) = span_map.map(node_span(sc))
            && let std::collections::btree_map::Entry::Vacant(e) = raw_scopes.entry(mapped)
        {
            e.insert(false);
            for (bname, bspan, bty) in lang.implicit_scope_bindings(sc, source) {
                if let Some(mapped_bspan) = span_map.map(bspan) {
                    if mapped_bspan.start != mapped_bspan.end {
                        binder_spans.insert(mapped_bspan);
                    }
                    raw_bindings.push(LocalBinding {
                        local_id: 0,
                        name: bname,
                        name_span: mapped_bspan,
                        declared_type: bty,
                        init_span: None,
                        iter_span: None,
                        iter_ident: None,
                        rhs_span: None,
                        decl_start: mapped.start,
                    });
                }
            }
        }
        if let Some(sc_cap) = queries.cap_scope_hoisted
            && let Some(sc) = find_cap(m, sc_cap)
            && let Some(mapped) = span_map.map(node_span(sc))
        {
            raw_scopes.insert(mapped, true);
        }
        if let Some(bn_cap) = queries.cap_bind_name
            && let Some(bn) = find_cap(m, bn_cap)
        {
            let name = lang.normalize_ident(node_text(bn, source));
            if name.is_empty() || profile.blank_idents.contains(&name) {
                continue;
            }
            let Some(name_span) = span_map.map(node_span(bn)) else {
                continue;
            };
            // Don't treat a file-level / type-level declared Symbol or import binding as a local binding!
            if ir.symbols.iter().any(|s| s.name_span == name_span)
                || ir.imports.iter().any(|imp| {
                    imp.span.encloses(name_span)
                        && matches!(
                            imp.shape,
                            ImportShape::Namespace { .. } | ImportShape::Bindings(_)
                        )
                })
            {
                continue;
            }
            binder_spans.insert(name_span);

            let mut declared_type = queries
                .cap_bind_type
                .and_then(|c| find_cap(m, c))
                .and_then(|t| lang.parse_type_expr(t, source));
            if declared_type.is_none() {
                declared_type = lang.binding_type_hint(ir.role, bn, name, source);
            }
            let raw_init = queries.cap_bind_init.and_then(|c| find_cap(m, c));
            let container_unwrapped = raw_init.is_some_and(|n| {
                contains_unwrap_container_wrapper(
                    n,
                    profile.unwrap_expr_kinds,
                    profile.unwrap_container_expr_kinds,
                )
            });
            let init_node = raw_init.map(|n| unwrap_parens(lang, n, profile.unwrap_expr_kinds));
            let raw_iter = queries.cap_bind_iter.and_then(|c| find_cap(m, c));
            let iter_node = raw_iter.map(|n| unwrap_parens(lang, n, profile.unwrap_expr_kinds));
            if declared_type.is_none()
                && !container_unwrapped
                && let Some(init) = init_node
            {
                declared_type = lang.expr_type_hint(init, source);
            }
            let iter_ident = iter_node.and_then(|n| {
                if profile.ident_kinds.contains(&n.kind()) {
                    let t = node_text(n, source);
                    (!t.is_empty()).then(|| SmolStr::new(t))
                } else {
                    None
                }
            });
            let mapped_init = init_node.and_then(|n| span_map.map(node_span(n)));
            let mapped_iter = iter_node.and_then(|n| span_map.map(node_span(n)));
            // If the initializer is wrapped in a container-unwrapping operator (e.g. `foo()?`),
            // route it through `iter_span` (`Receiver::ElementOf`) so `Option<T>` / `Result<T, E>`
            // unwraps cleanly to `T`.
            let (init_span, iter_span) = if container_unwrapped && mapped_iter.is_none() {
                (None, mapped_init)
            } else {
                (mapped_init, mapped_iter)
            };
            // A local binding is never in scope inside its own initializer or iterable expression
            // (e.g. `let x = x(...)`, `if let Some(t) = t(...)`, `for item in item(...)`).
            let raw_init_sp = raw_init.and_then(|n| span_map.map(node_span(n)));
            let raw_iter_sp = raw_iter.and_then(|n| span_map.map(node_span(n)));
            let rhs_span = match (raw_init_sp, raw_iter_sp) {
                (Some(a), Some(b)) => Some(Span::new(a.start.min(b.start), a.end.max(b.end))),
                (a, b) => a.or(b),
            };
            let decl_start = rhs_span
                .map(|sp| sp.end)
                .or_else(|| init_span.or(iter_span).map(|sp| sp.end))
                .map_or(name_span.start, |end| end.max(name_span.end));
            raw_bindings.push(LocalBinding {
                local_id: 0,
                name: SmolStr::new(name),
                name_span,
                declared_type,
                init_span,
                iter_span,
                iter_ident,
                rhs_span,
                decl_start,
            });
        }
    }
}

fn attach_bindings_to_scopes(
    mut raw_bindings: Vec<LocalBinding>,
    scopes: &mut [Scope],
    next_local_id: &mut u32,
) {
    // Deduplicate bindings by name_span, preferring matches that carry a type, initializer,
    // iterable, or later decl_start (so destructured `if let`/`let` patterns keep RHS ordering).
    raw_bindings.sort_by(|a, b| {
        (
            a.name_span.start,
            a.name_span.end,
            a.name.as_str(),
            a.declared_type.is_none(),
            a.init_span.is_none() && a.iter_span.is_none(),
            a.init_span.is_none(),
            a.iter_span.is_none(),
            std::cmp::Reverse(a.decl_start),
        )
            .cmp(&(
                b.name_span.start,
                b.name_span.end,
                b.name.as_str(),
                b.declared_type.is_none(),
                b.init_span.is_none() && b.iter_span.is_none(),
                b.init_span.is_none(),
                b.iter_span.is_none(),
                std::cmp::Reverse(b.decl_start),
            ))
    });
    raw_bindings.dedup_by(|a, b| a.name_span == b.name_span && a.name == b.name);

    for mut binding in raw_bindings {
        binding.local_id = *next_local_id;
        *next_local_id += 1;
        if let Some(scope_idx) = innermost_scope(scopes, binding.name_span) {
            // If a later constraint in the same scope (e.g. a `where` bound) attaches a type
            // to an earlier untyped binding with the same name, backfill it so earlier uses
            // in the signature (such as return types) see the bound too!
            if let Some(ty) = &binding.declared_type {
                for prev in &mut scopes[scope_idx].bindings {
                    if prev.name == binding.name && prev.declared_type.is_none() {
                        prev.declared_type = Some(ty.clone());
                    }
                }
            }
            scopes[scope_idx].bindings.push(binding);
        }
    }
}

#[derive(Debug)]
enum RawRef<'t> {
    Member {
        expr_span: Span,
        object: Node<'t>,
        name_node: Node<'t>,
        is_call: bool,
        is_path_member: bool,
        arity: Option<u16>,
    },
    Construct {
        expr_span: Span,
        type_node: Node<'t>,
        arity: Option<u16>,
    },
    Call {
        expr_span: Span,
        callee_node: Node<'t>,
        arity: Option<u16>,
    },
    Type {
        name_node: Node<'t>,
    },
    Bare {
        name_node: Node<'t>,
    },
    Implicit {
        expr_span: Span,
        name_node: Node<'t>,
        arity: Option<u16>,
    },
}

impl<'t> RawRef<'t> {
    fn sort_key(&self) -> (u32, u32, u8) {
        // Process smaller/inner expressions BEFORE outer enclosing chains (`a` -> `a.b` -> `a.b().c`).
        match self {
            Self::Bare { name_node } => (
                name_node.end_byte() as u32,
                name_node.start_byte() as u32,
                0,
            ),
            Self::Type { name_node } => (
                name_node.end_byte() as u32,
                name_node.start_byte() as u32,
                1,
            ),
            Self::Implicit { expr_span, .. } => (expr_span.end, expr_span.start, 2),
            Self::Construct { expr_span, .. } => (expr_span.end, expr_span.start, 3),
            Self::Call { expr_span, .. } => (expr_span.end, expr_span.start, 4),
            Self::Member { expr_span, .. } => (expr_span.end, expr_span.start, 5),
        }
    }
}

fn index_top_symbols(ir: &FileIR) -> HashMap<SmolStr, DeclIdx> {
    let mut top_symbols: HashMap<SmolStr, DeclIdx> = HashMap::new();
    for (i, sym) in ir.symbols.iter().enumerate() {
        if sym.owner.is_none() && sym.owner_type.is_none() {
            top_symbols
                .entry(sym.name.clone())
                .or_insert(DeclIdx(i as u32));
        }
    }
    top_symbols
}

const MAX_FRAGMENT_DEPTH: u8 = 3;

#[allow(clippy::too_many_arguments)]
fn extract_embedded_fragments(
    lang: &dyn Language,
    parser: &mut Parser,
    source: &[u8],
    root: Node<'_>,
    queries: &crate::CompiledQueries,
    outer_scopes: &[Scope],
    import_locals: &HashMap<SmolStr, ImportLocal>,
    top_symbols: &HashMap<SmolStr, DeclIdx>,
    parent_map: SpanMap,
    next_local_id: &mut u32,
    expr_ref_by_span: &mut HashMap<Span, RefIdx>,
    emitted_name_spans: &mut BTreeSet<Span>,
    ir: &mut FileIR,
    depth: u8,
) {
    if depth >= MAX_FRAGMENT_DEPTH {
        return;
    }
    let fragments = lang.embedded_fragments(root, source);
    if fragments.is_empty() {
        return;
    }
    for frag in fragments {
        let s = frag.inner_span.start as usize;
        let e = frag.inner_span.end as usize;
        if s >= e || e > source.len() {
            continue;
        }
        let Some(host_inner) = parent_map.map(frag.inner_span) else {
            continue;
        };
        let inner_bytes = &source[s..e];
        let mut buf = Vec::with_capacity(frag.prefix.len() + inner_bytes.len() + frag.suffix.len());
        buf.extend_from_slice(frag.prefix.as_bytes());
        buf.extend_from_slice(inner_bytes);
        buf.extend_from_slice(frag.suffix.as_bytes());

        let Some(tree) = parser.parse(&buf, None) else {
            continue;
        };
        let frag_root = tree.root_node();
        if frag_root.has_error() {
            // DSL fragment (e.g. JSON or custom macro grammar like `tokio::select!`) didn't parse
            // as host syntax: conservatively record exact hits against known same-file symbols,
            // explicit imports, `self.member`, and outer-scope typed locals without ever emitting
            // spurious unresolved tokens.
            emit_dsl_known_symbol_hits(
                lang,
                inner_bytes,
                host_inner.start,
                outer_scopes,
                top_symbols,
                import_locals,
                expr_ref_by_span,
                emitted_name_spans,
                ir,
            );
            continue;
        }

        let child_map = SpanMap {
            buf_start: frag.prefix.len() as u32,
            buf_end: (frag.prefix.len() + inner_bytes.len()) as u32,
            host_start: host_inner.start,
        };

        let mut frag_binders: BTreeSet<Span> = BTreeSet::new();
        let mut raw_scopes: BTreeMap<Span, bool> = BTreeMap::new();
        let mut raw_bindings: Vec<LocalBinding> = Vec::new();
        collect_scopes_and_bindings(
            lang,
            &buf,
            frag_root,
            queries,
            ir,
            child_map,
            &mut frag_binders,
            &mut raw_scopes,
            &mut raw_bindings,
        );

        // Extend outer scopes with fragment-local scopes anchored under their enclosing outer scope.
        let mut combined_scopes = outer_scopes.to_vec();
        let mut frag_scope_spans: Vec<(Span, bool)> = raw_scopes.into_iter().collect();
        frag_scope_spans.sort_by_key(|(sp, _)| (sp.start, std::cmp::Reverse(sp.end)));
        for (sp, hoisted) in frag_scope_spans {
            if combined_scopes.iter().any(|existing| existing.span == sp) {
                continue;
            }
            let parent = innermost_scope(&combined_scopes, sp);
            combined_scopes.push(Scope {
                span: sp,
                parent,
                hoisted,
                bindings: Vec::new(),
            });
        }
        attach_bindings_to_scopes(raw_bindings, &mut combined_scopes, next_local_id);

        extract_references_into(
            lang,
            &buf,
            frag_root,
            queries,
            &combined_scopes,
            import_locals,
            top_symbols,
            &frag_binders,
            child_map,
            expr_ref_by_span,
            emitted_name_spans,
            ir,
        );

        extract_embedded_fragments(
            lang,
            parser,
            &buf,
            frag_root,
            queries,
            &combined_scopes,
            import_locals,
            top_symbols,
            child_map,
            next_local_id,
            expr_ref_by_span,
            emitted_name_spans,
            ir,
            depth + 1,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_references_into(
    lang: &dyn Language,
    source: &[u8],
    root: Node<'_>,
    queries: &crate::CompiledQueries,
    scopes: &[Scope],
    import_locals: &HashMap<SmolStr, ImportLocal>,
    top_symbols: &HashMap<SmolStr, DeclIdx>,
    binder_spans: &BTreeSet<Span>,
    span_map: SpanMap,
    expr_ref_by_span: &mut HashMap<Span, RefIdx>,
    emitted_name_spans: &mut BTreeSet<Span>,
    ir: &mut FileIR,
) {
    let profile = lang.syntax_profile();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&queries.refs, root, source);

    // Map call expression spans -> argument counts & callee spans so member calls merge cleanly.
    let mut call_by_callee_span: HashMap<Span, (Span, u16)> = HashMap::new();
    let mut raw_members: Vec<(Span, bool, Node<'_>, Node<'_>)> = Vec::new();
    let path_member_kinds = profile.path_member_kinds;
    let mut raw_calls: Vec<(Span, Node<'_>, u16)> = Vec::new();
    let mut raw_implicits: Vec<(Span, Node<'_>, Option<u16>)> = Vec::new();
    let mut raw_constructs: Vec<(Span, Node<'_>, u16)> = Vec::new();
    let mut raw_types: Vec<Node<'_>> = Vec::new();
    let mut raw_bares: Vec<Node<'_>> = Vec::new();

    // Member names and type-use spans are claimed so the fallback `@ref.bare` doesn't duplicate them.
    let mut claimed_name_spans: BTreeSet<Span> = BTreeSet::new();

    while let Some(m) = matches.next() {
        if let (Some(mn_cap), Some(obj_cap), Some(name_cap)) = (
            queries.cap_ref_member_node,
            queries.cap_ref_member_object,
            queries.cap_ref_member_name,
        ) && let (Some(mn), Some(obj), Some(nm)) = (
            find_cap(m, mn_cap),
            find_cap(m, obj_cap),
            find_cap(m, name_cap),
        ) {
            claimed_name_spans.insert(node_span(nm));
            // If the receiver object is a namespace import alias, claim its span so it isn't
            // ALSO emitted as a spurious bare reference to a symbol inside that namespace.
            if profile.ident_kinds.contains(&obj.kind()) {
                let obj_txt = lang.normalize_ident(node_text(obj, source));
                if import_locals.get(obj_txt).is_some_and(|il| il.is_namespace) {
                    claimed_name_spans.insert(node_span(obj));
                }
            }
            raw_members.push((
                node_span(mn),
                path_member_kinds.contains(&mn.kind()),
                obj,
                nm,
            ));
            continue;
        }

        if let (Some(in_cap), Some(name_cap)) =
            (queries.cap_ref_implicit_node, queries.cap_ref_implicit_name)
            && let (Some(inode), Some(nm)) = (find_cap(m, in_cap), find_cap(m, name_cap))
        {
            let arity = queries
                .cap_ref_implicit_args
                .and_then(|c| find_cap(m, c))
                .map(count_named_children);
            claimed_name_spans.insert(node_span(nm));
            raw_implicits.push((node_span(inode), nm, arity));
            continue;
        }

        if let (Some(cn_cap), Some(ty_cap)) = (
            queries.cap_ref_construct_node,
            queries.cap_ref_construct_type,
        ) && let (Some(cn), Some(tn)) = (find_cap(m, cn_cap), find_cap(m, ty_cap))
        {
            let arity = queries
                .cap_ref_construct_args
                .and_then(|c| find_cap(m, c))
                .map(count_named_children)
                .unwrap_or(0);
            claimed_name_spans.insert(node_span(tn));
            raw_constructs.push((node_span(cn), tn, arity));
            continue;
        }

        if let (Some(cn_cap), Some(callee_cap)) =
            (queries.cap_ref_call_node, queries.cap_ref_call_callee)
            && let (Some(cn), Some(callee)) = (find_cap(m, cn_cap), find_cap(m, callee_cap))
        {
            let arity = queries
                .cap_ref_call_args
                .and_then(|c| find_cap(m, c))
                .map(count_named_children)
                .unwrap_or(0);
            let call_span = node_span(cn);
            let callee_span = node_span(callee);
            call_by_callee_span
                .entry(callee_span)
                .or_insert((call_span, arity));
            raw_calls.push((call_span, callee, arity));
            continue;
        }

        if let Some(ty_cap) = queries.cap_ref_type
            && let Some(tn) = find_cap(m, ty_cap)
        {
            raw_types.push(tn);
            continue;
        }

        if let Some(bare_cap) = queries.cap_ref_bare
            && let Some(bn) = find_cap(m, bare_cap)
        {
            raw_bares.push(bn);
        }
    }

    // Also skip any identifier sitting strictly inside an import statement or pruned subtree
    // declared by the language's `SyntaxProfile`.
    let mut skip_spans: Vec<Span> = if span_map.buf_start == 0 && span_map.buf_end == u32::MAX {
        ir.imports.iter().map(|i| i.span).collect()
    } else {
        Vec::new()
    };
    if !profile.pruned_ref_kinds.is_empty() {
        collect_node_spans_of_kinds(root, profile.pruned_ref_kinds, &mut skip_spans);
    }
    let in_import = |sp: Span| skip_spans.iter().any(|isp| isp.encloses(sp));

    // Combine into a unified bottom-up list (inner expressions before outer chains!).
    let mut items: Vec<RawRef<'_>> = Vec::new();
    let mut member_expr_spans: BTreeSet<Span> = BTreeSet::new();

    for (m_span, is_path_member, obj, nm) in raw_members {
        if in_import(node_span(nm)) || lang.is_non_ref_node(nm, source) {
            continue;
        }
        member_expr_spans.insert(m_span);
        if let Some(&(call_span, arity)) = call_by_callee_span.get(&m_span) {
            items.push(RawRef::Member {
                expr_span: call_span,
                object: obj,
                name_node: nm,
                is_call: true,
                is_path_member,
                arity: Some(arity),
            });
            // Also keep the member node span mapped later.
        } else {
            items.push(RawRef::Member {
                expr_span: m_span,
                object: obj,
                name_node: nm,
                is_call: false,
                is_path_member,
                arity: None,
            });
        }
    }

    let mut bare_call_callee_spans: BTreeSet<Span> = BTreeSet::new();
    for (call_span, callee, arity) in raw_calls {
        let callee_span = node_span(callee);
        // If the callee is a member or implicit-member expression, it was already merged.
        if member_expr_spans.contains(&callee_span)
            || claimed_name_spans.contains(&callee_span)
            || in_import(callee_span)
        {
            continue;
        }
        if profile.ident_kinds.contains(&callee.kind()) {
            bare_call_callee_spans.insert(callee_span);
            claimed_name_spans.insert(callee_span);
            items.push(RawRef::Call {
                expr_span: call_span,
                callee_node: callee,
                arity: Some(arity),
            });
        }
    }

    for (imp_span, name_node, arity) in raw_implicits {
        let sp = node_span(name_node);
        if !in_import(sp) && !lang.is_non_ref_node(name_node, source) {
            items.push(RawRef::Implicit {
                expr_span: imp_span,
                name_node,
                arity,
            });
        }
    }

    for (c_span, ty_node, arity) in raw_constructs {
        if !in_import(node_span(ty_node)) {
            items.push(RawRef::Construct {
                expr_span: c_span,
                type_node: ty_node,
                arity: Some(arity),
            });
        }
    }

    for tn in raw_types {
        let sp = node_span(tn);
        let mapped = span_map.map(sp);
        if !in_import(sp)
            && mapped.is_some_and(|m| !binder_spans.contains(&m))
            && !claimed_name_spans.contains(&sp)
            && !lang.is_non_ref_node(tn, source)
        {
            claimed_name_spans.insert(sp);
            items.push(RawRef::Type { name_node: tn });
        }
    }

    for bn in raw_bares {
        let sp = node_span(bn);
        let mapped = span_map.map(sp);
        if !in_import(sp)
            && mapped.is_some_and(|m| !binder_spans.contains(&m))
            && !claimed_name_spans.contains(&sp)
            && !bare_call_callee_spans.contains(&sp)
            && !is_non_ref_field(bn, &profile)
            && !lang.is_non_ref_node(bn, source)
        {
            items.push(RawRef::Bare { name_node: bn });
        }
    }

    let allows_self_rhs = lang.allows_self_rhs_capture();
    items.sort_by_key(RawRef::sort_key);

    for item in items {
        match item {
            RawRef::Bare { name_node } => {
                let Some(sp) = span_map.map(node_span(name_node)) else {
                    continue;
                };
                if !emitted_name_spans.insert(sp) {
                    continue;
                }
                let name = lang.normalize_ident(node_text(name_node, source));
                if name.is_empty()
                    || profile.blank_idents.contains(&name)
                    || profile.self_keywords.contains(&name)
                    || profile.super_keywords.contains(&name)
                {
                    continue;
                }
                if resolve_local(scopes, name, sp, allows_self_rhs).is_some() {
                    ir.locals_discarded += 1;
                    continue;
                }
                let ref_idx = emit_bare_or_call(
                    ir,
                    top_symbols,
                    import_locals,
                    name,
                    RefKind::Bare,
                    sp,
                    None,
                );
                expr_ref_by_span.insert(sp, ref_idx);
            }
            RawRef::Type { name_node } => {
                let Some(sp) = span_map.map(node_span(name_node)) else {
                    continue;
                };
                if !emitted_name_spans.insert(sp) {
                    continue;
                }
                let name = lang.normalize_ident(node_text(name_node, source));
                if name.is_empty()
                    || profile.blank_idents.contains(&name)
                    || profile.self_keywords.contains(&name)
                {
                    continue;
                }
                // Check enclosing symbol's generic type parameters (`<T>`).
                if is_enclosing_type_param(&ir.symbols, name, sp)
                    || resolve_local(scopes, name, sp, allows_self_rhs).is_some()
                {
                    ir.locals_discarded += 1;
                    continue;
                }
                let ref_idx = emit_bare_or_call(
                    ir,
                    top_symbols,
                    import_locals,
                    name,
                    RefKind::Type,
                    sp,
                    None,
                );
                expr_ref_by_span.insert(sp, ref_idx);
            }
            RawRef::Implicit {
                expr_span,
                name_node,
                arity,
            } => {
                let Some(name_span) = span_map.map(node_span(name_node)) else {
                    continue;
                };
                if !emitted_name_spans.insert(name_span) {
                    continue;
                }
                let name = lang.normalize_ident(node_text(name_node, source));
                if name.is_empty()
                    || profile.blank_idents.contains(&name)
                    || profile.self_keywords.contains(&name)
                {
                    continue;
                }
                let enclosing = find_enclosing_symbol(&ir.symbols, name_span);
                let ref_idx = RefIdx(ir.references.len() as u32);
                ir.references.push(Reference {
                    name: SmolStr::new(name),
                    kind: if arity.is_some() {
                        RefKind::Call
                    } else {
                        RefKind::Member
                    },
                    enclosing,
                    receiver: Receiver::Implicit,
                    arity,
                    local_target: None,
                    via_import: None,
                    span: name_span,
                });
                expr_ref_by_span.entry(name_span).or_insert(ref_idx);
                if let Some(mapped_expr) = span_map.map(expr_span) {
                    expr_ref_by_span.insert(mapped_expr, ref_idx);
                }
            }
            RawRef::Call {
                expr_span,
                callee_node,
                arity,
            } => {
                let Some(sp) = span_map.map(node_span(callee_node)) else {
                    continue;
                };
                if !emitted_name_spans.insert(sp) {
                    continue;
                }
                let name = lang.normalize_ident(node_text(callee_node, source));
                if name.is_empty()
                    || profile.blank_idents.contains(&name)
                    || profile.self_keywords.contains(&name)
                    || profile.super_keywords.contains(&name)
                {
                    continue;
                }
                if resolve_local(scopes, name, sp, allows_self_rhs).is_some() {
                    ir.locals_discarded += 1;
                    continue;
                }
                let ref_idx = emit_bare_or_call(
                    ir,
                    top_symbols,
                    import_locals,
                    name,
                    RefKind::Call,
                    sp,
                    arity,
                );
                expr_ref_by_span.insert(sp, ref_idx);
                if let Some(mapped_expr) = span_map.map(expr_span) {
                    expr_ref_by_span.insert(mapped_expr, ref_idx);
                }
            }
            RawRef::Construct {
                expr_span,
                type_node,
                arity,
            } => {
                let Some(sp) = span_map.map(node_span(type_node)) else {
                    continue;
                };
                if !emitted_name_spans.insert(sp) {
                    continue;
                }
                if let Some(ty) = lang.parse_type_expr(type_node, source) {
                    if let Some(qual) = &ty.qualifier {
                        // Qualified construct like `pkg.Client{}` or `new ns.Client()`.
                        let receiver = if let Some(imp) = import_locals.get(qual) {
                            Receiver::Namespace(imp.import_idx)
                        } else {
                            Receiver::Unbound(qual.clone())
                        };
                        let enclosing = find_enclosing_symbol(&ir.symbols, sp);
                        let ref_idx = RefIdx(ir.references.len() as u32);
                        ir.references.push(Reference {
                            name: ty.name,
                            kind: RefKind::Construct,
                            enclosing,
                            receiver,
                            arity,
                            local_target: None,
                            via_import: None,
                            span: sp,
                        });
                        if let Some(mapped_expr) = span_map.map(expr_span) {
                            expr_ref_by_span.insert(mapped_expr, ref_idx);
                        }
                    } else if !ty.name.is_empty() {
                        if ty.qualifier.is_none()
                            && !top_symbols.contains_key(ty.name.as_str())
                            && !import_locals.contains_key(ty.name.as_str())
                            && resolve_local(scopes, ty.name.as_str(), sp, allows_self_rhs)
                                .is_some()
                        {
                            ir.locals_discarded += 1;
                            continue;
                        }
                        let ref_idx = emit_bare_or_call(
                            ir,
                            top_symbols,
                            import_locals,
                            ty.name.as_str(),
                            RefKind::Construct,
                            sp,
                            arity,
                        );
                        expr_ref_by_span.insert(sp, ref_idx);
                        if let Some(mapped_expr) = span_map.map(expr_span) {
                            expr_ref_by_span.insert(mapped_expr, ref_idx);
                        }
                    }
                }
            }
            RawRef::Member {
                expr_span,
                object,
                name_node,
                is_call,
                is_path_member,
                arity,
            } => {
                let Some(name_span) = span_map.map(node_span(name_node)) else {
                    continue;
                };
                if !emitted_name_spans.insert(name_span) {
                    continue;
                }
                let name = lang.normalize_ident(node_text(name_node, source));
                if name.is_empty()
                    || profile.blank_idents.contains(&name)
                    || profile.self_keywords.contains(&name)
                {
                    continue;
                }
                let enclosing = find_enclosing_symbol(&ir.symbols, name_span);
                let receiver = classify_receiver(
                    lang,
                    &profile,
                    source,
                    object,
                    is_path_member,
                    enclosing,
                    scopes,
                    import_locals,
                    top_symbols,
                    expr_ref_by_span,
                    span_map,
                    ir,
                );
                let ref_idx = RefIdx(ir.references.len() as u32);
                ir.references.push(Reference {
                    name: SmolStr::new(name),
                    kind: if is_call {
                        RefKind::Call
                    } else {
                        RefKind::Member
                    },
                    enclosing,
                    receiver,
                    arity,
                    local_target: None,
                    via_import: None,
                    span: name_span,
                });
                // Map member name, member node, and outer call span (if called) so chains and
                // destructured field patterns link cleanly.
                expr_ref_by_span.entry(name_span).or_insert(ref_idx);
                if let Some(parent) = name_node.parent()
                    && let Some(mapped_parent) = span_map.map(node_span(parent))
                {
                    expr_ref_by_span.insert(mapped_parent, ref_idx);
                }
                if let Some(mapped_expr) = span_map.map(expr_span) {
                    expr_ref_by_span.insert(mapped_expr, ref_idx);
                }
            }
        }
    }
}

fn emit_bare_or_call(
    ir: &mut FileIR,
    top_symbols: &HashMap<SmolStr, DeclIdx>,
    import_locals: &HashMap<SmolStr, ImportLocal>,
    name: &str,
    kind: RefKind,
    span: Span,
    arity: Option<u16>,
) -> RefIdx {
    let enclosing = find_enclosing_symbol(&ir.symbols, span);
    // Check enclosing owner's members first (implicit `this.field` / `this.method()` in OOP languages),
    // then top-level file symbols, then explicit import bindings.
    let owner_member = enclosing
        .and_then(|enc| ir.symbols[enc.index()].owner.or(Some(enc)))
        .and_then(|owner_decl| {
            let matching = || {
                ir.symbols
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.owner == Some(owner_decl) && s.name == name)
            };
            if kind == RefKind::Call {
                arity
                    .and_then(|a| {
                        matching().find(|(_, s)| s.kind.is_callable() && s.params.len() as u16 == a)
                    })
                    .or_else(|| matching().find(|(_, s)| s.kind.is_callable()))
                    .or_else(|| matching().next())
            } else {
                matching()
                    .find(|(_, s)| !s.kind.is_callable())
                    .or_else(|| matching().next())
            }
            .map(|(i, _)| DeclIdx(i as u32))
        });
    // Also match local symbols (e.g. helper functions or type aliases) declared inside the
    // enclosing callable/block span.
    let nested_local_sym = if owner_member.is_none() {
        enclosing.and_then(|enc| {
            let enc_span = ir.symbols[enc.index()].span;
            ir.symbols
                .iter()
                .enumerate()
                .find(|(i, s)| {
                    *i != enc.index()
                        && s.name == name
                        && enc_span.encloses(s.span)
                        && s.span != enc_span
                })
                .map(|(i, _)| DeclIdx(i as u32))
        })
    } else {
        None
    };
    let local_target = owner_member
        .or(nested_local_sym)
        .or_else(|| top_symbols.get(name).copied());
    let via_import = if local_target.is_none() {
        import_locals.get(name).map(|il| il.import_idx)
    } else {
        None
    };
    let ref_idx = RefIdx(ir.references.len() as u32);
    ir.references.push(Reference {
        name: SmolStr::new(name),
        kind,
        enclosing,
        receiver: Receiver::None,
        arity,
        local_target,
        via_import,
        span,
    });
    ref_idx
}

fn self_owner_decl(ir: &FileIR, enclosing: Option<DeclIdx>) -> Option<DeclIdx> {
    let d = enclosing?;
    let s = &ir.symbols[d.index()];
    match s.owner {
        Some(o) if s.owner_type.is_some() && ir.symbols[o.index()].kind == SymbolKind::Module => {
            Some(d)
        }
        Some(o) => Some(o),
        None => Some(d),
    }
}

#[allow(clippy::too_many_arguments)]
fn classify_receiver(
    lang: &dyn Language,
    profile: &SyntaxProfile,
    source: &[u8],
    object: Node<'_>,
    is_path_member: bool,
    enclosing: Option<DeclIdx>,
    scopes: &[Scope],
    import_locals: &HashMap<SmolStr, ImportLocal>,
    top_symbols: &HashMap<SmolStr, DeclIdx>,
    expr_ref_by_span: &HashMap<Span, RefIdx>,
    span_map: SpanMap,
    ir: &FileIR,
) -> Receiver {
    // Unwrap transparent wrapper expressions declared by the language's SyntaxProfile.
    let obj = unwrap_parens(lang, object, profile.unwrap_expr_kinds);
    let obj_span = span_map.map(node_span(obj));
    let obj_text = lang.normalize_ident(node_text(obj, source));

    // 1. Self / super keywords declared by the language.
    if profile.self_keywords.contains(&obj_text) {
        return Receiver::SelfType(self_owner_decl(ir, enclosing));
    }
    if profile.super_keywords.contains(&obj_text) {
        return Receiver::SuperType(self_owner_decl(ir, enclosing));
    }

    // 2. Direct syntactic type hint (constructors, literals, casts).
    if let Some(ty) = lang.expr_type_hint(obj, source) {
        if ty.kind == kndo_model::TypeExprKind::SelfType {
            return Receiver::SelfType(self_owner_decl(ir, enclosing));
        }
        if ty.kind == kndo_model::TypeExprKind::SuperType {
            return Receiver::SuperType(self_owner_decl(ir, enclosing));
        }
        return Receiver::Type(ty);
    }

    // 2b. Type node kinds that can appear directly as a member receiver.
    //     If the node was already emitted as an earlier member/path reference (e.g. `Self::Text`
    //     or `Setting::Fetching` in a struct pattern), prefer `Receiver::ValueOf(prev_ref)` so
    //     `Self::Variant` and qualified enum variants resolve through their actual symbol!
    if profile.type_receiver_kinds.contains(&obj.kind()) {
        if let Some(sp) = obj_span
            && let Some(&prev_ref) = expr_ref_by_span.get(&sp)
        {
            return Receiver::ValueOf(prev_ref);
        }
        if let Some(ty) = lang.parse_type_expr(obj, source) {
            return Receiver::Type(ty);
        }
    }

    // 3. Simple identifier receiver: check local scope -> import -> same-file symbol -> unbound.
    //    For path/namespace accesses (`is_path_member`), skip local value variables when the
    //    qualifier matches an explicit import (so a local variable never shadows a module or
    //    imported type qualifier, while generic type parameters like `W::Output` still resolve).
    let allows_self_rhs = lang.allows_self_rhs_capture();
    if profile.ident_kinds.contains(&obj.kind()) {
        let shadowed_by_import = is_path_member && import_locals.contains_key(obj_text);
        if !shadowed_by_import
            && let Some(sp) = obj_span
            && let Some(binding) = resolve_local(scopes, obj_text, sp, allows_self_rhs)
        {
            if let Some(ty) = &binding.declared_type {
                if ty.kind == kndo_model::TypeExprKind::SelfType {
                    return Receiver::SelfType(self_owner_decl(ir, enclosing));
                }
                // One-hop generic type parameter substitution: if `x: T` and `T: SomeTrait`
                // is bound in an enclosing scope, resolve members against `SomeTrait`.
                if ty.qualifier.is_none()
                    && let Some(tp_bind) =
                        resolve_local(scopes, ty.name.as_str(), sp, allows_self_rhs)
                    && let Some(bound_ty) = &tp_bind.declared_type
                {
                    return Receiver::Type(bound_ty.clone());
                }
                return Receiver::Type(ty.clone());
            }
            if let Some(init_sp) = binding.init_span
                && let Some(&init_ref) = expr_ref_by_span.get(&init_sp)
            {
                return Receiver::ValueOf(init_ref);
            }
            if let Some(iter_sp) = binding.iter_span {
                if let Some(&coll_ref) = expr_ref_by_span.get(&iter_sp) {
                    return Receiver::ElementOf(coll_ref);
                }
                if let Some(ref coll_name) = binding.iter_ident
                    && let Some(coll_bind) =
                        resolve_local(scopes, coll_name.as_str(), iter_sp, allows_self_rhs)
                    && let Some(coll_ty) = &coll_bind.declared_type
                    && let Some(elem_ty) = coll_ty.args.last()
                {
                    return Receiver::Type(elem_ty.clone());
                }
            }
            return Receiver::UntypedLocal(binding.local_id);
        }
        // Check enclosing owner's fields/members (implicit `this.field.foo()`).
        if let Some(owner_decl) =
            enclosing.and_then(|enc| ir.symbols[enc.index()].owner.or(Some(enc)))
            && let Some(member) = ir
                .symbols
                .iter()
                .filter(|s| s.owner == Some(owner_decl) && s.name == obj_text)
                .min_by_key(|s| u8::from(s.kind.is_callable()))
        {
            if let Some(ty) = &member.declared_type {
                return Receiver::Type(ty.clone());
            }
            if let Some(sp) = obj_span
                && let Some(&prev_ref) = expr_ref_by_span.get(&sp)
            {
                return Receiver::ValueOf(prev_ref);
            }
        }
        if let Some(imp) = import_locals.get(obj_text) {
            if imp.is_namespace {
                return Receiver::Namespace(imp.import_idx);
            }
            if let Some(sp) = obj_span
                && let Some(&prev_ref) = expr_ref_by_span.get(&sp)
            {
                return Receiver::ValueOf(prev_ref);
            }
            return Receiver::Namespace(imp.import_idx);
        }
        if let Some(&decl_idx) = top_symbols.get(obj_text) {
            let sym = &ir.symbols[decl_idx.index()];
            if sym.kind.is_type_like() {
                return Receiver::Type(TypeExpr::named(sym.name.clone()));
            }
            if let Some(ty) = &sym.declared_type {
                return Receiver::Type(ty.clone());
            }
            if let Some(sp) = obj_span
                && let Some(&prev_ref) = expr_ref_by_span.get(&sp)
            {
                return Receiver::ValueOf(prev_ref);
            }
        }
        return Receiver::Unbound(SmolStr::new(obj_text));
    }

    // 4. Chained expression (`a.b().c`, `getUser().name`, or `getUser()?.name`): receiver is
    //    the previous reference (unwrapping container types when wrapped in `?` / container-unwrap).
    if let Some(sp) = obj_span
        && let Some(&prev_ref) = expr_ref_by_span.get(&sp)
    {
        if contains_unwrap_container_wrapper(
            object,
            profile.unwrap_expr_kinds,
            profile.unwrap_container_expr_kinds,
        ) {
            return Receiver::ElementOf(prev_ref);
        }
        return Receiver::ValueOf(prev_ref);
    }

    // 4b. Indexed/subscripted container receiver (`container[idx].member`): unwrap the container's
    //     element/value type via `Receiver::ElementOf` on its target expression.
    if let Some(target_node) = lang.index_target_expr(obj) {
        let target = unwrap_parens(lang, target_node, profile.unwrap_expr_kinds);
        if let Some(tsp) = span_map.map(node_span(target)) {
            if let Some(&prev_ref) = expr_ref_by_span.get(&tsp) {
                return Receiver::ElementOf(prev_ref);
            }
            if profile.ident_kinds.contains(&target.kind()) {
                let tname = node_text(target, source);
                if let Some(binding) = resolve_local(scopes, tname, tsp, allows_self_rhs)
                    && let Some(ty) = &binding.declared_type
                {
                    if let Some(elem_ty) = ty.args.last() {
                        return Receiver::Type(elem_ty.clone());
                    }
                    if ty.kind == kndo_model::TypeExprKind::Array && !ty.name.is_empty() {
                        let mut elem_ty = ty.clone();
                        elem_ty.kind = kndo_model::TypeExprKind::Named;
                        return Receiver::Type(elem_ty);
                    }
                    if matches!(
                        ty.kind,
                        kndo_model::TypeExprKind::Map | kndo_model::TypeExprKind::Builtin
                    ) {
                        return Receiver::Type(TypeExpr::builtin(ty.name.clone()));
                    }
                }
            }
        }
    }

    Receiver::Unknown
}

fn contains_unwrap_container_wrapper(
    mut node: Node<'_>,
    unwrap_kinds: &[&str],
    container_kinds: &[&str],
) -> bool {
    if container_kinds.is_empty() {
        return false;
    }
    loop {
        if container_kinds.contains(&node.kind()) {
            return true;
        }
        if unwrap_kinds.contains(&node.kind())
            && let Some(inner) = node.named_child(0)
        {
            node = inner;
        } else {
            return false;
        }
    }
}

fn unwrap_parens<'t>(lang: &dyn Language, mut node: Node<'t>, unwrap_kinds: &[&str]) -> Node<'t> {
    loop {
        if let Some(custom) = lang.unwrap_expr(node) {
            node = custom;
            continue;
        }
        if unwrap_kinds.contains(&node.kind())
            && let Some(inner) = node
                .child_by_field_name("expr")
                .or_else(|| node.named_child(0))
        {
            node = inner;
            continue;
        }
        break;
    }
    node
}

fn innermost_scope(scopes: &[Scope], span: Span) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (i, s) in scopes.iter().enumerate() {
        if s.span.encloses(span) {
            best = Some(i);
        }
    }
    best
}

fn resolve_local<'a>(
    scopes: &'a [Scope],
    name: &str,
    use_span: Span,
    allows_self_rhs: bool,
) -> Option<&'a LocalBinding> {
    let use_scope = innermost_scope(scopes, use_span);
    let mut cur = use_scope;
    while let Some(idx) = cur {
        let scope = &scopes[idx];
        // Pick the latest binding of `name` declared before (or at) the use site in this scope,
        // or anywhere outside the binding's own RHS for hoisted scopes (e.g. comprehensions).
        if let Some(b) = scope.bindings.iter().rev().find(|b| {
            b.name == name
                && if scope.hoisted {
                    !b.rhs_span.is_some_and(|rhs| rhs.encloses(use_span))
                } else {
                    b.decl_start <= use_span.start
                }
        }) {
            return Some(b);
        }
        cur = scope.parent;
    }
    // Fallback for closures / nested blocks capturing an outer binding declared later in the
    // enclosing scope or self-referencing inside its own closure initializer (e.g. `const s = { f() { s.x } }`).
    let mut cur = use_scope.and_then(|idx| scopes[idx].parent);
    while let Some(idx) = cur {
        let scope = &scopes[idx];
        if let Some(b) = scope.bindings.iter().rev().find(|b| {
            b.name == name
                && !b.name_span.encloses(use_span)
                && (allows_self_rhs || !b.rhs_span.is_some_and(|rhs| rhs.encloses(use_span)))
                && (allows_self_rhs || scope.hoisted || b.decl_start <= use_span.start)
        }) {
            return Some(b);
        }
        cur = scope.parent;
    }
    None
}

fn find_enclosing_symbol(symbols: &[Symbol], span: Span) -> Option<DeclIdx> {
    let mut best: Option<(usize, u32)> = None;
    for (i, s) in symbols.iter().enumerate() {
        if s.span.encloses(span) {
            let len = s.span.end - s.span.start;
            if best.is_none_or(|(_, bl)| len < bl) {
                best = Some((i, len));
            }
        }
    }
    best.map(|(i, _)| DeclIdx(i as u32))
}

fn find_out_of_body_member_symbol(symbols: &[Symbol], span: Span) -> Option<DeclIdx> {
    symbols
        .iter()
        .enumerate()
        .find(|(_, s)| s.owner_type.is_some() && span.encloses(s.span))
        .map(|(i, _)| DeclIdx(i as u32))
}

fn find_enclosing_type_symbol(symbols: &[Symbol], span: Span) -> Option<DeclIdx> {
    let mut best: Option<(usize, u32)> = None;
    for (i, s) in symbols.iter().enumerate() {
        if s.kind.is_type_like() && s.span.encloses(span) {
            let len = s.span.end - s.span.start;
            if best.is_none_or(|(_, bl)| len < bl) {
                best = Some((i, len));
            }
        }
    }
    best.map(|(i, _)| DeclIdx(i as u32))
}

fn is_enclosing_type_param(symbols: &[Symbol], name: &str, span: Span) -> bool {
    symbols
        .iter()
        .any(|s| s.span.encloses(span) && s.type_params.iter().any(|tp| tp == name))
}

fn parse_symbol_kind(s: &str) -> SymbolKind {
    match s {
        "function" => SymbolKind::Function,
        "method" => SymbolKind::Method,
        "constructor" => SymbolKind::Constructor,
        "type" => SymbolKind::Type,
        "interface" => SymbolKind::Interface,
        "field" => SymbolKind::Field,
        "constant" => SymbolKind::Constant,
        "variable" => SymbolKind::Variable,
        "enum-variant" => SymbolKind::EnumVariant,
        "module" => SymbolKind::Module,
        _ => SymbolKind::Function,
    }
}

fn find_cap<'t>(m: &tree_sitter::QueryMatch<'_, 't>, idx: u32) -> Option<Node<'t>> {
    m.captures.iter().find(|c| c.index == idx).map(|c| c.node)
}

fn collect_node_spans_of_kinds(root: Node<'_>, kinds: &[&str], out: &mut Vec<Span>) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if kinds.contains(&node.kind()) {
            out.push(node_span(node));
            continue;
        }
        let mut c = node.walk();
        for ch in node.children(&mut c) {
            stack.push(ch);
        }
    }
}

fn count_named_children(node: Node<'_>) -> u16 {
    node.named_child_count() as u16
}

const MIN_DUPLICATE_LINES: u32 = 8;
const MIN_DUPLICATE_NODES: u32 = 38;

/// Scan a DSL fragment that could not be parsed as normal host syntax and record references
/// ONLY for identifier tokens that match a known same-file symbol, explicit import binding,
/// `self.member`, or outer-scope local variable followed by `.member` (e.g. `tokio::select!`).
#[allow(clippy::too_many_arguments)]
fn emit_dsl_known_symbol_hits(
    lang: &dyn Language,
    inner: &[u8],
    host_base: u32,
    outer_scopes: &[Scope],
    top_symbols: &HashMap<SmolStr, DeclIdx>,
    import_locals: &HashMap<SmolStr, ImportLocal>,
    expr_ref_by_span: &HashMap<Span, RefIdx>,
    emitted_name_spans: &mut BTreeSet<Span>,
    ir: &mut FileIR,
) {
    let profile = lang.syntax_profile();
    let mut i = 0usize;
    while i < inner.len() {
        let b = inner[i];
        // Skip line comments inside DSL fragments.
        if b == b'/' && inner.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < inner.len() && inner[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Skip string literals so quoted JSON keys don't falsely match symbol names.
        if b == b'"' {
            i += 1;
            while i < inner.len() {
                if inner[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if inner[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < inner.len() && (inner[i].is_ascii_alphanumeric() || inner[i] == b'_') {
                i += 1;
            }
            let Ok(ident) = std::str::from_utf8(&inner[start..i]) else {
                continue;
            };
            let ident_sp = Span::new(host_base + start as u32, host_base + i as u32);
            let imp_local = import_locals.get(ident);
            let is_top = top_symbols.contains_key(ident);
            let is_self = profile.self_keywords.contains(&ident);
            let local_binding = if !is_self {
                resolve_local(
                    outer_scopes,
                    ident,
                    ident_sp,
                    lang.allows_self_rhs_capture(),
                )
            } else {
                None
            };

            if imp_local.is_none() && !is_top && !is_self && local_binding.is_none() {
                continue;
            }

            // Look ahead for `::member` or `.member` on a matched namespace, type, `self`, or local.
            let mut look = i;
            while look < inner.len() && inner[look].is_ascii_whitespace() {
                look += 1;
            }
            let sep_len = if inner.get(look..look + 2) == Some(b"::") {
                2
            } else if inner.get(look) == Some(&b'.') {
                1
            } else {
                0
            };
            if sep_len > 0 {
                let mut m_start = look + sep_len;
                while m_start < inner.len() && inner[m_start].is_ascii_whitespace() {
                    m_start += 1;
                }
                if m_start < inner.len()
                    && (inner[m_start].is_ascii_alphabetic() || inner[m_start] == b'_')
                {
                    let mut m_end = m_start + 1;
                    while m_end < inner.len()
                        && (inner[m_end].is_ascii_alphanumeric() || inner[m_end] == b'_')
                    {
                        m_end += 1;
                    }
                    if let Ok(member) = std::str::from_utf8(&inner[m_start..m_end]) {
                        let m_sp = Span::new(host_base + m_start as u32, host_base + m_end as u32);
                        let enclosing = find_enclosing_symbol(&ir.symbols, m_sp);
                        let receiver = if is_self && sep_len == 1 {
                            Some(Receiver::SelfType(self_owner_decl(ir, enclosing)))
                        } else if let Some(bind) = local_binding
                            && sep_len == 1
                        {
                            if let Some(ty) = &bind.declared_type {
                                Some(Receiver::Type(ty.clone()))
                            } else if let Some(init_sp) = bind.init_span
                                && let Some(&init_ref) = expr_ref_by_span.get(&init_sp)
                            {
                                Some(Receiver::ValueOf(init_ref))
                            } else if let Some(iter_sp) = bind.iter_span
                                && let Some(&coll_ref) = expr_ref_by_span.get(&iter_sp)
                            {
                                Some(Receiver::ElementOf(coll_ref))
                            } else {
                                Some(Receiver::UntypedLocal(bind.local_id))
                            }
                        } else if let Some(il) = imp_local
                            && il.is_namespace
                        {
                            Some(Receiver::Namespace(il.import_idx))
                        } else if sep_len == 2 && (is_top || imp_local.is_some()) {
                            Some(Receiver::Type(TypeExpr::named(ident)))
                        } else {
                            None
                        };
                        if let Some(recv) = receiver {
                            if !is_self
                                && local_binding.is_none()
                                && imp_local.is_none_or(|il| !il.is_namespace)
                                && emitted_name_spans.insert(ident_sp)
                            {
                                emit_bare_or_call(
                                    ir,
                                    top_symbols,
                                    import_locals,
                                    ident,
                                    RefKind::Bare,
                                    ident_sp,
                                    None,
                                );
                            }
                            let mut last_ref_idx: Option<RefIdx> = None;
                            if emitted_name_spans.insert(m_sp) {
                                let idx = RefIdx(ir.references.len() as u32);
                                ir.references.push(Reference {
                                    name: SmolStr::new(member),
                                    kind: RefKind::Member,
                                    enclosing,
                                    receiver: recv,
                                    arity: None,
                                    local_target: None,
                                    via_import: None,
                                    span: m_sp,
                                });
                                last_ref_idx = Some(idx);
                            }
                            i = m_end;
                            // Continue chaining `.field.method` accesses inside DSL macros
                            // (e.g. `ready.ctx.awake.watch(&log)` inside `tokio::select!`).
                            while let Some(prev_idx) = last_ref_idx {
                                let mut next_look = i;
                                while next_look < inner.len()
                                    && inner[next_look].is_ascii_whitespace()
                                {
                                    next_look += 1;
                                }
                                if inner.get(next_look) != Some(&b'.') {
                                    break;
                                }
                                let mut nm_start = next_look + 1;
                                while nm_start < inner.len()
                                    && inner[nm_start].is_ascii_whitespace()
                                {
                                    nm_start += 1;
                                }
                                if nm_start >= inner.len()
                                    || !(inner[nm_start].is_ascii_alphabetic()
                                        || inner[nm_start] == b'_')
                                {
                                    break;
                                }
                                let mut nm_end = nm_start + 1;
                                while nm_end < inner.len()
                                    && (inner[nm_end].is_ascii_alphanumeric()
                                        || inner[nm_end] == b'_')
                                {
                                    nm_end += 1;
                                }
                                let Ok(next_member) = std::str::from_utf8(&inner[nm_start..nm_end])
                                else {
                                    break;
                                };
                                let nm_sp = Span::new(
                                    host_base + nm_start as u32,
                                    host_base + nm_end as u32,
                                );
                                if emitted_name_spans.insert(nm_sp) {
                                    let idx = RefIdx(ir.references.len() as u32);
                                    ir.references.push(Reference {
                                        name: SmolStr::new(next_member),
                                        kind: RefKind::Member,
                                        enclosing,
                                        receiver: Receiver::ValueOf(prev_idx),
                                        arity: None,
                                        local_target: None,
                                        via_import: None,
                                        span: nm_sp,
                                    });
                                    last_ref_idx = Some(idx);
                                } else {
                                    last_ref_idx = None;
                                }
                                i = nm_end;
                            }
                            continue;
                        }
                    }
                }
            }

            if is_self || local_binding.is_some() || imp_local.is_some_and(|il| il.is_namespace) {
                continue;
            }
            if emitted_name_spans.insert(ident_sp) {
                emit_bare_or_call(
                    ir,
                    top_symbols,
                    import_locals,
                    ident,
                    RefKind::Bare,
                    ident_sp,
                    None,
                );
            }
        } else {
            i += 1;
        }
    }
}

/// Single-pass walk over a callable AST node computing both:
/// - an alpha-normalized structural fingerprint (Type-1 + Type-2 clone detection), and
/// - McCabe cyclomatic complexity (`1 + branch_count`) driven purely by `SyntaxProfile`.
fn compute_callable_metrics(
    decl_node: Node<'_>,
    name_span: Span,
    body_lines: u32,
    source: &[u8],
    profile: &SyntaxProfile,
) -> (Option<u64>, u16) {
    let mut hasher = blake3::Hasher::new();
    let mut alpha_ids: HashMap<&str, u32> = HashMap::new();
    let mut next_alpha: u32 = 0;
    let mut node_count: u32 = 0;
    let mut branches: u32 = 0;

    let mut stack: Vec<Node<'_>> = vec![decl_node];
    while let Some(node) = stack.pop() {
        if node.is_extra() {
            continue;
        }
        let sp = node_span(node);
        // Skip the declaration's own name token so two identically-structured functions
        // with different names produce the exact same structural fingerprint.
        if sp == name_span {
            continue;
        }
        let kind = node.kind();
        if profile.branch_kinds.contains(&kind) {
            branches += 1;
        }

        let child_count = node.child_count();
        node_count += 1;
        hasher.update(&node.kind_id().to_le_bytes());

        if child_count == 0 {
            let text = node_text(node, source);
            if profile.branch_operators.contains(&text) {
                branches += 1;
            }
            if profile.ident_kinds.contains(&kind) {
                let id = *alpha_ids.entry(text).or_insert_with(|| {
                    let cur = next_alpha;
                    next_alpha += 1;
                    cur
                });
                hasher.update(&[1u8]);
                hasher.update(&id.to_le_bytes());
            } else {
                hasher.update(&[2u8]);
                hasher.update(&(text.len() as u32).to_le_bytes());
                hasher.update(text.as_bytes());
            }
        } else {
            hasher.update(&(child_count as u32).to_le_bytes());
            for i in (0..child_count).rev() {
                if let Some(ch) = node.child(i) {
                    stack.push(ch);
                }
            }
        }
    }

    let fp = if body_lines >= MIN_DUPLICATE_LINES && node_count >= MIN_DUPLICATE_NODES {
        let digest = hasher.finalize();
        let bytes: [u8; 8] = digest.as_bytes()[..8].try_into().unwrap();
        Some(u64::from_le_bytes(bytes))
    } else {
        None
    };

    let cyclomatic = (1 + branches).min(u32::from(u16::MAX)) as u16;
    (fp, cyclomatic)
}

fn is_non_ref_field(node: Node<'_>, profile: &crate::SyntaxProfile) -> bool {
    if profile.non_ref_fields.is_empty() {
        return false;
    }
    let Some(parent) = node.parent() else {
        return false;
    };
    let pk = parent.kind();
    profile.non_ref_fields.iter().any(|&(p, field)| {
        p == pk
            && parent
                .child_by_field_name(field)
                .is_some_and(|c| c.id() == node.id())
    })
}

pub fn node_span(node: Node<'_>) -> Span {
    Span::new(node.start_byte() as u32, node.end_byte() as u32)
}

#[inline]
pub fn node_text<'a>(node: Node<'_>, source: &'a [u8]) -> &'a str {
    node.utf8_text(source).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_local_respects_allows_self_rhs_capture_flag() {
        // Outer scope (0..100) contains `let f = if cond { f(1) } else { 0 };`
        // where `rhs_span = Some(8..50)` and `decl_start = 50`.
        // Inner branch scope (12..45) encloses `use_span = (20..21)`.
        let scopes = vec![
            Scope {
                span: Span::new(0, 100),
                parent: None,
                hoisted: false,
                bindings: vec![LocalBinding {
                    local_id: 0,
                    name: SmolStr::new_static("f"),
                    name_span: Span::new(4, 5),
                    declared_type: None,
                    init_span: Some(Span::new(8, 50)),
                    iter_span: None,
                    iter_ident: None,
                    rhs_span: Some(Span::new(8, 50)),
                    decl_start: 50,
                }],
            },
            Scope {
                span: Span::new(12, 45),
                parent: Some(0),
                hoisted: false,
                bindings: Vec::new(),
            },
        ];

        let use_span = Span::new(20, 21);
        assert!(resolve_local(&scopes, "f", use_span, true).is_some());
        assert!(resolve_local(&scopes, "f", use_span, false).is_none());

        // When an earlier outer binding `let f` exists before `rhs_span`, `!allows_self_rhs`
        // falls back to the earlier binding rather than capturing the shadowed RHS binding.
        let scopes_with_prior = vec![
            Scope {
                span: Span::new(0, 120),
                parent: None,
                hoisted: false,
                bindings: vec![
                    LocalBinding {
                        local_id: 10,
                        name: SmolStr::new_static("f"),
                        name_span: Span::new(1, 2),
                        declared_type: None,
                        init_span: None,
                        iter_span: None,
                        iter_ident: None,
                        rhs_span: None,
                        decl_start: 3,
                    },
                    LocalBinding {
                        local_id: 11,
                        name: SmolStr::new_static("f"),
                        name_span: Span::new(14, 15),
                        declared_type: None,
                        init_span: Some(Span::new(18, 60)),
                        iter_span: None,
                        iter_ident: None,
                        rhs_span: Some(Span::new(18, 60)),
                        decl_start: 60,
                    },
                ],
            },
            Scope {
                span: Span::new(22, 55),
                parent: Some(0),
                hoisted: false,
                bindings: Vec::new(),
            },
        ];
        let found = resolve_local(&scopes_with_prior, "f", Span::new(30, 31), false)
            .expect("should resolve to earlier outer binding");
        assert_eq!(found.local_id, 10);

        // Later-line shadowing `let f = ...` (decl_start > use_span.start) must NOT be captured
        // in non-hoisted `!allows_self_rhs` scopes even from an inner closure/match-arm scope.
        let scopes_with_later = vec![
            Scope {
                span: Span::new(0, 140),
                parent: None,
                hoisted: false,
                bindings: vec![LocalBinding {
                    local_id: 20,
                    name: SmolStr::new_static("f"),
                    name_span: Span::new(90, 91),
                    declared_type: None,
                    init_span: Some(Span::new(94, 120)),
                    iter_span: None,
                    iter_ident: None,
                    rhs_span: Some(Span::new(94, 120)),
                    decl_start: 120,
                }],
            },
            Scope {
                span: Span::new(10, 50),
                parent: Some(0),
                hoisted: false,
                bindings: Vec::new(),
            },
        ];
        assert!(resolve_local(&scopes_with_later, "f", Span::new(20, 21), false).is_none());
        assert!(resolve_local(&scopes_with_later, "f", Span::new(20, 21), true).is_some());
    }
}
