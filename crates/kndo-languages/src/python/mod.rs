use kndo_model::{
    DeclIdx, FileIR, FileRole, Import, ImportBinding, ImportResolution, ImportShape, ImportTiming,
    LanguageSemantics, LivenessRule, Marker, ProjectPath, Receiver, RelationKind, RuleEffect,
    RuleTrigger, Span, SymbolKind, TypeExpr, TypeExprKind, Visibility, VisibilityModel,
};
use kndo_syntax::extract::{node_span, node_text};
use kndo_syntax::{CompiledQueries, Language, QuerySetSource, ResolveContext, SyntaxProfile};
use smol_str::SmolStr;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;
use tree_sitter::Node;

const PYTHON_QUERIES: QuerySetSource = QuerySetSource {
    scopes: include_str!("scopes.scm"),
    symbols: include_str!("symbols.scm"),
    refs: include_str!("refs.scm"),
};

pub struct PythonLanguage;

impl PythonLanguage {
    pub fn new() -> Self {
        Self
    }
}

impl Default for PythonLanguage {
    fn default() -> Self {
        Self::new()
    }
}

impl Language for PythonLanguage {
    fn id(&self) -> &'static str {
        "python"
    }

    fn name(&self) -> &'static str {
        "Python"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["py", "pyi"]
    }

    fn comment(&self) -> Option<kndo_syntax::Comment> {
        Some(kndo_syntax::Comment {
            opens: "#",
            closes: None,
        })
    }

    fn grammar_for(&self, _path: &ProjectPath) -> tree_sitter::Language {
        tree_sitter_python::LANGUAGE.into()
    }

    fn queries_for(&self, path: &ProjectPath) -> &CompiledQueries {
        static QUERIES: OnceLock<CompiledQueries> = OnceLock::new();
        QUERIES.get_or_init(|| {
            CompiledQueries::compile(&self.grammar_for(path), PYTHON_QUERIES)
                .expect("built-in Python .scm queries must match tree-sitter-python grammar")
        })
    }

    fn query_source_hash(&self, _path: &ProjectPath) -> [u8; 32] {
        PYTHON_QUERIES.source_hash()
    }

    fn syntax_profile(&self) -> SyntaxProfile {
        SyntaxProfile {
            ident_kinds: &["identifier"],
            unwrap_expr_kinds: &["parenthesized_expression", "await"],
            type_receiver_kinds: &[],
            pruned_ref_kinds: &[
                "comment",
                "string_content",
                "import_statement",
                "import_from_statement",
                "future_import_statement",
            ],
            self_keywords: &["self", "cls"],
            super_keywords: &["super"],
            blank_idents: &["_"],
            non_ref_fields: &[("keyword_argument", "name")],
            branch_kinds: &[
                "if_statement",
                "elif_clause",
                "for_statement",
                "while_statement",
                "except_clause",
                "conditional_expression",
                "case_clause",
                "if_clause",
            ],
            branch_operators: &["and", "or"],
            path_member_kinds: &[],
            unwrap_container_expr_kinds: &[],
        }
    }

    fn semantics(&self) -> LanguageSemantics {
        LanguageSemantics {
            ecosystem: Some("python"),
            visibility_model: VisibilityModel::ConventionOnly,
            visibility_ladder: &[
                Visibility::Owner,
                Visibility::File,
                Visibility::Unit,
                Visibility::Exported,
            ],
            has_load_time_cycles: true,
            namespace_is_value: true,
            package_init_files: &["__init__.py", "__init__.pyi"],
            strict_signature_visibility: false,
            ..LanguageSemantics::default()
        }
    }

    fn extractor_version(&self) -> u32 {
        10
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
                    attached_line_prefixes: &["#", "@"],
                    block_comments: false,
                    leading_wrapper_keywords: &[],
                },
            ),
            _ => None,
        }
    }

    fn transparent_member_wrappers(&self) -> &'static [&'static str] {
        &[
            "copy", "strip", "lstrip", "rstrip", "lower", "upper", "replace",
        ]
    }

    fn ignored_dirs(&self) -> &'static [&'static str] {
        &["__pycache__", ".venv", "venv"]
    }

    fn is_non_symbol_node(&self, decl_node: Node<'_>, source: &[u8]) -> bool {
        if decl_node.kind() == "assignment"
            && let Some(left) = decl_node.child_by_field_name("left")
            && left.kind() == "attribute"
            && let Some(obj) = left.child_by_field_name("object")
            && node_text(obj, source) == "self"
        {
            return !is_inside_class_method(decl_node);
        }
        false
    }

    fn file_role(&self, path: &ProjectPath, _source: &[u8]) -> FileRole {
        let name = path.file_name();
        let s = path.as_str();
        if name.starts_with("test_")
            || name.ends_with("_test.py")
            || s.starts_with("tests/")
            || s.contains("/tests/")
            || s.starts_with("test/")
            || s.contains("/test/")
        {
            FileRole::Test
        } else {
            FileRole::Production
        }
    }

    fn is_universal_member(&self, name: &str) -> bool {
        crate::builtins::python().has_universal_member(name)
    }

    fn is_builtin_type(&self, name: &str) -> bool {
        crate::builtins::python().has_type(name)
    }

    fn is_builtin_value(&self, name: &str) -> bool {
        crate::builtins::python().has_value(name)
    }

    fn is_stdlib(&self, specifier: &str) -> bool {
        crate::builtins::python().has_stdlib(specifier)
    }

    fn namespace_for(&self, path: &ProjectPath, _source: &[u8], _root: Node<'_>) -> Vec<SmolStr> {
        let s = path.as_str();
        let trimmed = s
            .strip_suffix("/__init__.py")
            .or_else(|| s.strip_suffix(".pyi"))
            .or_else(|| s.strip_suffix(".py"))
            .unwrap_or(s);
        trimmed.split('/').map(SmolStr::new).collect()
    }

    fn symbol_visibility(
        &self,
        _path: &ProjectPath,
        decl_node: Node<'_>,
        name: &str,
        _source: &[u8],
    ) -> Visibility {
        // Nested functions/classes inside a function body are file-local closures, never exported.
        if matches!(decl_node.kind(), "function_definition" | "class_definition")
            && is_inside_function(decl_node)
        {
            return Visibility::File;
        }
        // Dunder names (`__init__`, `__repr__`, etc.) are part of Python's public protocol.
        if name.starts_with("__") && name.ends_with("__") && name.len() > 4 {
            return Visibility::Exported;
        }
        // Double-underscore name-mangled private member inside a class.
        if name.starts_with("__") && is_inside_class(decl_node) {
            return Visibility::Owner;
        }
        // Single leading underscore = PEP 8 internal convention (importable within the package).
        if name.starts_with('_') {
            return Visibility::Unit;
        }
        Visibility::Exported
    }

    fn parse_type_expr(&self, node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
        parse_python_type(node, source)
    }

    fn expr_type_hint(&self, node: Node<'_>, _source: &[u8]) -> Option<TypeExpr> {
        match node.kind() {
            "string" | "concatenated_string" => Some(TypeExpr::builtin("str")),
            "integer" => Some(TypeExpr::builtin("int")),
            "float" => Some(TypeExpr::builtin("float")),
            "true" | "false" => Some(TypeExpr::builtin("bool")),
            "list" | "list_comprehension" | "tuple" => Some(TypeExpr {
                name: SmolStr::new_static("list"),
                qualifier: None,
                args: Vec::new(),
                kind: TypeExprKind::Array,
            }),
            "dictionary" | "dictionary_comprehension" => Some(TypeExpr {
                name: SmolStr::new_static("dict"),
                qualifier: None,
                args: Vec::new(),
                kind: TypeExprKind::Map,
            }),
            "set" | "set_comprehension" => Some(TypeExpr::builtin("set")),
            "parenthesized_expression" => node
                .named_child(0)
                .and_then(|inner| self.expr_type_hint(inner, _source)),
            "conditional_expression" => node
                .named_child(0)
                .and_then(|cons| self.expr_type_hint(cons, _source))
                .or_else(|| {
                    node.named_child(2)
                        .and_then(|alt| self.expr_type_hint(alt, _source))
                }),
            "binary_operator" => {
                if let Some(op) = node.child_by_field_name("operator")
                    && node_text(op, _source) == "/"
                {
                    let is_str = |n: Option<Node<'_>>| {
                        n.is_some_and(|c| matches!(c.kind(), "string" | "concatenated_string"))
                    };
                    if is_str(node.child_by_field_name("left"))
                        || is_str(node.child_by_field_name("right"))
                    {
                        return Some(TypeExpr::builtin("Path"));
                    }
                }
                None
            }
            "call" => {
                if let Some(func) = node.child_by_field_name("function")
                    && func.kind() == "identifier"
                    && node_text(func, _source) == "super"
                {
                    return Some(TypeExpr::super_type());
                }
                None
            }
            _ => None,
        }
    }

    fn binding_type_hint(
        &self,
        _role: FileRole,
        bind_node: Node<'_>,
        _name: &str,
        _source: &[u8],
    ) -> Option<TypeExpr> {
        if let Some(parent) = bind_node.parent() {
            if parent.kind() == "dictionary_splat_pattern" {
                return Some(TypeExpr {
                    name: SmolStr::new_static("dict"),
                    qualifier: None,
                    args: Vec::new(),
                    kind: TypeExprKind::Map,
                });
            }
            if parent.kind() == "list_splat_pattern" {
                return Some(TypeExpr {
                    name: SmolStr::new_static("tuple"),
                    qualifier: None,
                    args: Vec::new(),
                    kind: TypeExprKind::Array,
                });
            }
        }
        None
    }

    fn index_target_expr<'a>(&self, node: Node<'a>) -> Option<Node<'a>> {
        if node.kind() == "subscript" {
            return node.child_by_field_name("value");
        }
        None
    }

    fn extract_imports(&self, root: Node<'_>, source: &[u8]) -> Vec<Import> {
        let mut out = Vec::new();
        collect_python_imports(root, source, ImportTiming::Load, &mut out);
        out
    }

    fn resolve_import(
        &self,
        specifier: &str,
        from_file: &ProjectPath,
        ctx: &ResolveContext<'_>,
    ) -> ImportResolution {
        if specifier.is_empty() {
            return ImportResolution::Unresolved;
        }

        // Relative import: `.`, `.app`, `..utils`, etc.
        if specifier.starts_with('.') {
            let dots = specifier.bytes().take_while(|&b| b == b'.').count();
            let rest = &specifier[dots..];
            let mut base = from_file.dir().to_string();
            // 1 dot = current package dir; each additional dot ascends one parent dir.
            for _ in 1..dots {
                base = base
                    .rsplit_once('/')
                    .map_or(String::new(), |(p, _)| p.to_string());
            }
            if rest.is_empty() {
                let init_path = join_dir(&base, "__init__.py");
                if let Some(fid) = ctx.file_id(&init_path) {
                    let mut v = smallvec::SmallVec::new();
                    v.push(fid);
                    return ImportResolution::Files(v);
                }
                return ImportResolution::Unresolved;
            }
            let rel = rest.replace('.', "/");
            if let Some(fid) = probe_python_module(&base, &rel, ctx) {
                let mut v = smallvec::SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
            if let Some((parent_rel, _)) = rel.rsplit_once('/')
                && let Some(fid) = probe_python_module(&base, parent_rel, ctx)
            {
                let mut v = smallvec::SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
            // Fallback: `from . import app` where `app` is a symbol defined/re-exported in `__init__.py`
            // rather than a sibling `app.py` submodule.
            for init_name in ["__init__.py", "__init__.pyi"] {
                let init_path = join_dir(&base, init_name);
                if let Some(fid) = ctx.file_id(&init_path) {
                    let mut v = smallvec::SmallVec::new();
                    v.push(fid);
                    return ImportResolution::Files(v);
                }
            }
            return ImportResolution::Unresolved;
        }

        // Standard library
        let top = specifier.split('.').next().unwrap_or(specifier);
        if self.is_stdlib(top) {
            return ImportResolution::Stdlib;
        }

        // Absolute project module across discovered Python source roots.
        let rel = specifier.replace('.', "/");
        let mut seen_roots = HashSet::new();
        let mut roots: Vec<String> = Vec::new();
        let mut push_root = |r: String| {
            if (r.is_empty() || ctx.dir_exists(&r)) && seen_roots.insert(r.clone()) {
                roots.push(r);
            }
        };

        if let Some(inferred) = infer_python_src_root(from_file) {
            push_root(inferred);
        }
        for unit in ctx.units {
            if unit.ecosystem != "python" {
                continue;
            }
            for sr in &unit.source_roots {
                push_root(sr.as_str().to_string());
            }
            let r = unit.root_dir.as_str();
            if r.is_empty() {
                push_root("src".to_string());
                push_root(String::new());
            } else {
                push_root(format!("{r}/src"));
                push_root(r.to_string());
            }
        }
        push_root("src".to_string());
        push_root(String::new());

        for root in &roots {
            if let Some(fid) = probe_python_module(root, &rel, ctx) {
                let mut v = smallvec::SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
        }
        if let Some((parent_rel, _)) = rel.rsplit_once('/') {
            for root in &roots {
                if let Some(fid) = probe_python_init_only(root, parent_rel, ctx) {
                    let mut v = smallvec::SmallVec::new();
                    v.push(fid);
                    return ImportResolution::Files(v);
                }
            }
            for root in &roots {
                if let Some(fid) = probe_python_module(root, parent_rel, ctx) {
                    let mut v = smallvec::SmallVec::new();
                    v.push(fid);
                    return ImportResolution::Files(v);
                }
            }
        }

        ImportResolution::ExternalPackage(SmolStr::new(top))
    }

    fn built_in_rules(&self) -> Vec<LivenessRule> {
        vec![
            // Python data-model dunder methods (`__init__`, `__repr__`, `__enter__`, etc.).
            LivenessRule {
                id: SmolStr::new_static("py:dunder"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("py:dunder")),
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            // Module-level Python dunder metadata (`__all__`, `__version__`, etc.).
            LivenessRule {
                id: SmolStr::new_static("py:dunder_meta"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("py:dunder_meta")),
                effect: RuleEffect::Exempt,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("py:main"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("py:main")),
                effect: RuleEffect::ProductionRoot,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("py:overload"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("*overload")),
                effect: RuleEffect::Exempt,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("py:dataclass"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("py:dataclass")),
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
            LivenessRule {
                id: SmolStr::new_static("py:importlib-abc"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("py:importlib-abc")),
                effect: RuleEffect::Witness,
                roles: Vec::new(),
            },
        ]
    }

    fn post_extract(&self, path: &ProjectPath, source: &[u8], root: Node<'_>, ir: &mut FileIR) {
        // 0. Reparent `self.attr = ...` fields declared inside `__init__` from the constructor
        //    up to its enclosing class so `obj.attr` and `self.attr` resolve to `Class.attr`.
        let owner_of: Vec<Option<kndo_model::DeclIdx>> =
            ir.symbols.iter().map(|s| s.owner).collect();
        let kind_of: Vec<SymbolKind> = ir.symbols.iter().map(|s| s.kind).collect();
        for sym in &mut ir.symbols {
            if sym.kind == SymbolKind::Field
                && let Some(parent_idx) = sym.owner
                && matches!(
                    kind_of[parent_idx.index()],
                    SymbolKind::Method | SymbolKind::Constructor
                )
                && let Some(class_idx) = owner_of[parent_idx.index()]
            {
                sym.owner = Some(class_idx);
            }
        }

        // A decorator sits in front of the definition it decorates, outside its
        // span, and is captured as one of its markers. What the decorator
        // refers to is code of that definition and goes with it.
        let decorated: Vec<(Span, DeclIdx)> = ir
            .symbols
            .iter()
            .enumerate()
            .flat_map(|(i, s)| {
                let outside = s.markers.iter().filter(|m| !s.span.encloses(m.span));
                outside.map(move |m| (m.span, DeclIdx(i as u32)))
            })
            .collect();
        for r in &mut ir.references {
            if let Some(&(_, decl)) = decorated.iter().find(|(span, _)| span.encloses(r.span)) {
                r.enclosing = Some(decl);
            }
        }

        // 1. Refine symbol kinds (`__init__`/`__new__` -> Constructor, UPPER_CASE var -> Constant),
        //    tag dunder methods & top-level `main`, and normalize decorator marker names.
        for sym in &mut ir.symbols {
            if sym.kind == SymbolKind::Method && sym.owner.is_some() {
                if matches!(sym.name.as_str(), "__init__" | "__new__") {
                    sym.kind = SymbolKind::Constructor;
                }
                if sym.name.starts_with("__") && sym.name.ends_with("__") && sym.name.len() > 4 {
                    sym.markers.push(Marker {
                        name: SmolStr::new_static("py:dunder"),
                        args: None,
                        span: sym.name_span,
                    });
                }
            }
            if sym.kind == SymbolKind::Function && sym.owner.is_none() && sym.name == "main" {
                sym.markers.push(Marker {
                    name: SmolStr::new_static("py:main"),
                    args: None,
                    span: sym.name_span,
                });
            }
            if (sym.owner.is_none()
                && sym.name.starts_with("__")
                && sym.name.ends_with("__")
                && sym.name.len() > 4)
                || (sym.kind == SymbolKind::Field
                    && matches!(
                        sym.name.as_str(),
                        "__slots__" | "__match_args__" | "__dataclass_fields__"
                    ))
            {
                sym.markers.push(Marker {
                    name: SmolStr::new_static("py:dunder_meta"),
                    args: None,
                    span: sym.name_span,
                });
            }
            if sym.kind == SymbolKind::Variable
                && sym.owner.is_none()
                && sym.name.len() > 1
                && sym
                    .name
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            {
                sym.kind = SymbolKind::Constant;
            }
            let mut extra_deprecated = false;
            for m in &mut sym.markers {
                if m.name.starts_with("py:") {
                    continue;
                }
                let cleaned = m.name.trim_start_matches('@');
                let head = cleaned.split('(').next().unwrap_or(cleaned).trim();
                if head.ends_with(".deprecated") {
                    extra_deprecated = true;
                }
                m.name = SmolStr::new(head);
            }
            if extra_deprecated && !sym.markers.iter().any(|m| m.name == "deprecated") {
                sym.markers.push(Marker {
                    name: SmolStr::new_static("deprecated"),
                    args: None,
                    span: sym.name_span,
                });
            }
            if sym.kind == SymbolKind::Type
                && sym
                    .markers
                    .iter()
                    .any(|m| m.name == "dataclass" || m.name.ends_with(".dataclass"))
            {
                sym.markers.push(Marker {
                    name: SmolStr::new_static("py:dataclass"),
                    args: None,
                    span: sym.name_span,
                });
            }
        }

        // Tag `importlib.abc` `*Finder` / `*Loader` protocol methods (`find_spec`, `create_module`, `exec_module`).
        let mut importlib_classes: HashSet<usize> = HashSet::new();
        for rel in &ir.relations {
            if rel.kind == RelationKind::Extends
                && (rel.target.name.ends_with("Finder") || rel.target.name.ends_with("Loader"))
            {
                importlib_classes.insert(rel.from.index());
            }
        }
        if !importlib_classes.is_empty() {
            for sym in &mut ir.symbols {
                if sym.kind == SymbolKind::Method
                    && let Some(owner_idx) = sym.owner
                    && importlib_classes.contains(&owner_idx.index())
                    && matches!(
                        sym.name.as_str(),
                        "find_spec" | "create_module" | "exec_module"
                    )
                {
                    sym.markers.push(Marker {
                        name: SmolStr::new_static("py:importlib-abc"),
                        args: None,
                        span: sym.name_span,
                    });
                }
            }
        }

        // 3. Respect explicit `__all__ = [...]` when declared at module level.
        //    Non-`__all__` top-level symbols stay `Visibility::Unit` so intra-package imports
        //    resolve cleanly while remaining excluded from `Visibility::Exported` public surface.
        let dunder_all = extract_dunder_all(root, source);
        if let Some(ref exported_names) = dunder_all {
            for sym in &mut ir.symbols {
                if sym.owner.is_none()
                    && sym.name != "__all__"
                    && !matches!(sym.visibility, Visibility::File | Visibility::Owner)
                {
                    if exported_names.contains(sym.name.as_str()) {
                        sym.visibility = Visibility::Exported;
                    } else {
                        sym.visibility = Visibility::Unit;
                    }
                }
            }
        }

        // 3b. Cap every member's visibility by its enclosing owner chain (after `__all__` is applied)
        //     so methods/dunders on `_PrivateClass` or non-`__all__` classes stay capped to `Unit`.
        let raw_vis: Vec<Visibility> = ir.symbols.iter().map(|s| s.visibility).collect();
        let owners: Vec<Option<kndo_model::DeclIdx>> = ir.symbols.iter().map(|s| s.owner).collect();
        for (i, sym) in ir.symbols.iter_mut().enumerate() {
            let mut cap = raw_vis[i];
            let mut cur = owners[i];
            let mut depth = 0usize;
            while let Some(owner_idx) = cur {
                if depth >= 16 || owner_idx.index() >= raw_vis.len() {
                    break;
                }
                cap = cap.min(raw_vis[owner_idx.index()]);
                cur = owners[owner_idx.index()];
                depth += 1;
            }
            sym.visibility = cap;
        }

        // 4. Synthesize re-exports for `__init__.py` package barrels AND non-`__init__.py`
        //    shim modules (explicit `from x import Y as Y`, `__all__` entries, or pure shims)
        //    so `from fastapi.testclient import TestClient` resolves through shim modules.
        let is_pkg_init = path.file_name() == "__init__.py" || path.file_name() == "__init__.pyi";
        let self_aliased_spans = if is_pkg_init {
            BTreeSet::new()
        } else {
            collect_self_aliased_import_spans(root, source)
        };
        let from_import_ns_spans = collect_from_import_ns_spans(root, source);
        let is_pure_shim = !is_pkg_init
            && ir
                .symbols
                .iter()
                .all(|s| s.owner.is_none() && s.name == "__all__")
            && ir.imports.iter().any(|imp| {
                imp.timing == ImportTiming::Load
                    && (matches!(imp.shape, ImportShape::Bindings(_) | ImportShape::Glob)
                        || (matches!(imp.shape, ImportShape::Namespace { .. })
                            && from_import_ns_spans.contains_key(&(imp.span.start, imp.span.end))))
            });

        if is_pkg_init || is_pure_shim || dunder_all.is_some() || !self_aliased_spans.is_empty() {
            let mut reexports = Vec::new();
            for imp in &ir.imports {
                if imp.timing != ImportTiming::Load {
                    continue;
                }
                match &imp.shape {
                    ImportShape::Bindings(bs) => {
                        let pub_bs: Vec<ImportBinding> = bs
                            .iter()
                            .filter(|b| {
                                if is_pkg_init {
                                    match &dunder_all {
                                        Some(all) => all.contains(b.local.as_str()),
                                        None => !b.local.starts_with('_'),
                                    }
                                } else {
                                    self_aliased_spans.contains(&(b.span.start, b.span.end))
                                        || dunder_all
                                            .as_ref()
                                            .is_some_and(|all| all.contains(b.local.as_str()))
                                        || (is_pure_shim && !b.local.starts_with('_'))
                                }
                            })
                            .cloned()
                            .collect();
                        if !pub_bs.is_empty() {
                            reexports.push(Import {
                                specifier: imp.specifier.clone(),
                                shape: ImportShape::Reexport(pub_bs),
                                timing: ImportTiming::TypeOnly,
                                span: imp.span,
                            });
                        }
                    }
                    ImportShape::Namespace { local } => {
                        if let Some(base_spec) =
                            from_import_ns_spans.get(&(imp.span.start, imp.span.end))
                        {
                            let is_all_dots = base_spec.bytes().all(|b| b == b'.');
                            if is_all_dots
                                && !is_pkg_init
                                && !self_aliased_spans.contains(&(imp.span.start, imp.span.end))
                            {
                                continue;
                            }
                            let keep = if is_pkg_init {
                                match &dunder_all {
                                    Some(all) => all.contains(local.as_str()),
                                    None => !local.starts_with('_'),
                                }
                            } else {
                                self_aliased_spans.contains(&(imp.span.start, imp.span.end))
                                    || dunder_all
                                        .as_ref()
                                        .is_some_and(|all| all.contains(local.as_str()))
                                    || (is_pure_shim && !local.starts_with('_'))
                            };
                            if keep {
                                let (reexp_spec, imported) = if is_all_dots {
                                    (imp.specifier.clone(), SmolStr::new_static("*"))
                                } else {
                                    let imported_name = imp
                                        .specifier
                                        .strip_prefix(base_spec.as_str())
                                        .and_then(|s| s.strip_prefix('.'))
                                        .unwrap_or(local.as_str());
                                    (SmolStr::new(base_spec), SmolStr::new(imported_name))
                                };
                                reexports.push(Import {
                                    specifier: reexp_spec,
                                    shape: ImportShape::Reexport(vec![ImportBinding {
                                        imported,
                                        local: local.clone(),
                                        span: imp.span,
                                    }]),
                                    timing: ImportTiming::TypeOnly,
                                    span: imp.span,
                                });
                            }
                        }
                    }
                    ImportShape::Glob if is_pkg_init || is_pure_shim || dunder_all.is_some() => {
                        reexports.push(Import {
                            specifier: imp.specifier.clone(),
                            shape: ImportShape::ReexportAll,
                            timing: ImportTiming::TypeOnly,
                            span: imp.span,
                        });
                    }
                    _ => {}
                }
            }
            ir.imports.extend(reexports);
        }

        // 5. `isinstance(x, Cls)` type narrowing inside guarded blocks & early-return guards.
        apply_isinstance_narrowing(source, root, ir);

        // 6. Dynamic `getattr(..., f"prefix_{...}")` / `"prefix_%s"` dispatch prefixes.
        collect_dynamic_getattr_prefixes(source, root, ir);
    }
}

fn collect_dynamic_getattr_prefixes(source: &[u8], root: Node<'_>, ir: &mut FileIR) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "call"
            && let Some(func) = node.child_by_field_name("function")
            && func.kind() == "identifier"
            && matches!(node_text(func, source), "getattr" | "hasattr")
            && let Some(args) = node.child_by_field_name("arguments")
        {
            let mut ac = args.walk();
            let named_args: Vec<Node<'_>> = args.named_children(&mut ac).collect();
            if let Some(&attr_arg) = named_args.get(1)
                && let Some(prefix) = extract_py_prefix_expr(attr_arg, source)
                && prefix.len() >= 3
                && prefix.ends_with('_')
                && prefix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                let sm = SmolStr::new(prefix);
                if !ir.dynamic_member_prefixes.contains(&sm) {
                    ir.dynamic_member_prefixes.push(sm);
                }
            }
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            stack.push(ch);
        }
    }
}

fn extract_py_prefix_expr(mut node: Node<'_>, source: &[u8]) -> Option<String> {
    while node.kind() == "parenthesized_expression" {
        node = node.named_child(0)?;
    }
    match node.kind() {
        "string" => extract_py_fstring_prefix(node, source),
        "binary_operator" => {
            let op = node.child_by_field_name("operator")?;
            let op_txt = node_text(op, source);
            let left = node.child_by_field_name("left")?;
            if op_txt == "%" && left.kind() == "string" {
                let lit = strip_py_string_quotes(node_text(left, source))?;
                let prefix = lit.split('%').next()?;
                (!prefix.is_empty()).then(|| prefix.to_string())
            } else if op_txt == "+" && left.kind() == "string" {
                let lit = strip_py_string_quotes(node_text(left, source))?;
                (!lit.is_empty()).then(|| lit.to_string())
            } else {
                None
            }
        }
        "call" => {
            let func = node.child_by_field_name("function")?;
            if func.kind() == "attribute"
                && let (Some(obj), Some(attr)) = (
                    func.child_by_field_name("object"),
                    func.child_by_field_name("attribute"),
                )
                && node_text(attr, source) == "format"
                && obj.kind() == "string"
            {
                let lit = strip_py_string_quotes(node_text(obj, source))?;
                let prefix = lit.split('{').next()?;
                return (!prefix.is_empty()).then(|| prefix.to_string());
            }
            None
        }
        _ => None,
    }
}

fn extract_py_fstring_prefix(node: Node<'_>, source: &[u8]) -> Option<String> {
    let mut has_interp = false;
    let mut first_content: Option<String> = None;
    let mut c = node.walk();
    for ch in node.named_children(&mut c) {
        match ch.kind() {
            "interpolation" => has_interp = true,
            "string_content" if first_content.is_none() && !has_interp => {
                first_content = Some(node_text(ch, source).to_string());
            }
            _ => {}
        }
    }
    if has_interp { first_content } else { None }
}

fn strip_py_string_quotes(raw: &str) -> Option<&str> {
    let s = raw.trim();
    for q in ["\"\"\"", "'''", "\"", "'"] {
        if let Some(rest) = s.strip_prefix(q).and_then(|r| r.strip_suffix(q)) {
            return Some(rest);
        }
    }
    None
}

fn is_inside_function(node: Node<'_>) -> bool {
    let mut cur = node.parent();
    while let Some(p) = cur {
        match p.kind() {
            "function_definition" => return true,
            "class_definition" | "module" => return false,
            _ => cur = p.parent(),
        }
    }
    false
}

fn is_inside_class(node: Node<'_>) -> bool {
    let mut cur = node.parent();
    while let Some(p) = cur {
        if p.kind() == "class_definition" {
            return true;
        }
        if p.kind() == "function_definition" {
            return false;
        }
        cur = p.parent();
    }
    false
}

fn is_inside_class_method(node: Node<'_>) -> bool {
    let mut cur = node.parent();
    while let Some(p) = cur {
        match p.kind() {
            "function_definition" => return is_inside_class(p),
            "class_definition" => return false,
            _ => cur = p.parent(),
        }
    }
    false
}

fn parse_python_type(node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    match node.kind() {
        "type" => node
            .named_child(0)
            .and_then(|inner| parse_python_type(inner, source)),
        "identifier" => {
            let name = node_text(node, source);
            if name == "Self" {
                Some(TypeExpr::self_type())
            } else if !name.is_empty() {
                Some(TypeExpr::named(name))
            } else {
                None
            }
        }
        "member_type" => {
            let mut c = node.walk();
            let parts: Vec<&str> = node
                .named_children(&mut c)
                .map(|n| node_text(n, source))
                .filter(|s| !s.is_empty())
                .collect();
            if parts.len() >= 2 {
                let name = parts[parts.len() - 1];
                let qual = parts[..parts.len() - 1].join(".");
                Some(TypeExpr::qualified(qual, name))
            } else {
                parts.first().map(|&n| TypeExpr::named(n))
            }
        }
        "attribute" => {
            let obj = node.child_by_field_name("object")?;
            let attr = node.child_by_field_name("attribute")?;
            let q = node_text(obj, source);
            let n = node_text(attr, source);
            if !q.is_empty() && !n.is_empty() {
                Some(TypeExpr::qualified(q, n))
            } else {
                None
            }
        }
        "generic_type" => {
            let base = node.named_child(0)?;
            let base_ty = parse_python_type(base, source)?;
            let mut args = Vec::new();
            if let Some(tp) = node.named_child(1) {
                let mut c = tp.walk();
                for ch in tp.named_children(&mut c) {
                    if let Some(a) = parse_python_type(ch, source) {
                        args.push(a);
                    }
                }
            }
            Some(unwrap_python_generic(base_ty, args))
        }
        "subscript" => {
            let val = node.child_by_field_name("value")?;
            let base_ty = parse_python_type(val, source)?;
            let mut args = Vec::new();
            let mut c = node.walk();
            for ch in node.children_by_field_name("subscript", &mut c) {
                if let Some(a) = parse_python_type(ch, source) {
                    args.push(a);
                }
            }
            Some(unwrap_python_generic(base_ty, args))
        }
        "union_type" => {
            let mut c = node.walk();
            for ch in node.named_children(&mut c) {
                let t = node_text(ch, source).trim();
                if t == "None" {
                    continue;
                }
                if let Some(ty) = parse_python_type(ch, source) {
                    return Some(ty);
                }
            }
            Some(TypeExpr::builtin("None"))
        }
        "binary_operator" => {
            // PEP 604 `Foo | None`
            let left = node.child_by_field_name("left");
            let right = node.child_by_field_name("right");
            for side in [left, right].into_iter().flatten() {
                if node_text(side, source).trim() == "None" {
                    continue;
                }
                if let Some(ty) = parse_python_type(side, source) {
                    return Some(ty);
                }
            }
            None
        }
        "string" => {
            // Forward reference annotation: `"Flask"` or `"app.Flask"`
            let raw = node_text(node, source)
                .trim()
                .trim_matches(|c| c == '"' || c == '\'');
            if raw.is_empty() {
                return None;
            }
            if let Some((q, n)) = raw.rsplit_once('.')
                && is_ident_str(n)
            {
                return Some(TypeExpr::qualified(q, n));
            }
            if is_ident_str(raw) {
                return Some(TypeExpr::named(raw));
            }
            None
        }
        "parenthesized_expression" => node
            .named_child(0)
            .and_then(|inner| parse_python_type(inner, source)),
        "none" => Some(TypeExpr::builtin("None")),
        _ => None,
    }
}

fn unwrap_python_generic(mut base: TypeExpr, args: Vec<TypeExpr>) -> TypeExpr {
    match base.name.as_str() {
        "Optional" | "ClassVar" | "Final" | "Annotated" | "Unpack" => {
            if let Some(first) = args.into_iter().next() {
                return first;
            }
            base
        }
        "Union" => {
            for a in args {
                if a.name != "None" {
                    return a;
                }
            }
            base
        }
        "list" | "List" | "Sequence" | "MutableSequence" | "tuple" | "Tuple" | "set" | "Set"
        | "frozenset" | "Iterable" => TypeExpr {
            name: base.name,
            qualifier: base.qualifier,
            args,
            kind: TypeExprKind::Array,
        },
        "dict" | "Dict" | "Mapping" | "MutableMapping" => TypeExpr {
            name: base.name,
            qualifier: base.qualifier,
            args,
            kind: TypeExprKind::Map,
        },
        "Callable" => TypeExpr {
            name: base.name,
            qualifier: base.qualifier,
            args,
            kind: TypeExprKind::Function,
        },
        _ => {
            base.args = args;
            base
        }
    }
}

fn is_ident_str(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn collect_python_imports(
    node: Node<'_>,
    source: &[u8],
    timing: ImportTiming,
    out: &mut Vec<Import>,
) {
    if node.kind() == "try_statement" && try_catches_import_error(node, source) {
        let try_timing = if timing == ImportTiming::TypeOnly {
            ImportTiming::TypeOnly
        } else {
            ImportTiming::Optional
        };
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            let child_timing = match ch.kind() {
                "block" | "except_clause" => try_timing,
                _ => timing,
            };
            collect_python_imports(ch, source, child_timing, out);
        }
        return;
    }

    let next_timing = match node.kind() {
        "function_definition" | "lambda" => ImportTiming::Lazy,
        "if_statement" => {
            if let Some(cond) = node.child_by_field_name("condition") {
                let cond_txt = node_text(cond, source);
                if cond_txt == "TYPE_CHECKING"
                    || cond_txt.ends_with(".TYPE_CHECKING")
                    || cond_txt == "t.TYPE_CHECKING"
                {
                    ImportTiming::TypeOnly
                } else {
                    timing
                }
            } else {
                timing
            }
        }
        _ => timing,
    };

    match node.kind() {
        "import_statement" => {
            let span = node_span(node);
            let mut c = node.walk();
            for ch in node.children_by_field_name("name", &mut c) {
                match ch.kind() {
                    "dotted_name" => {
                        let spec = node_text(ch, source).trim();
                        if !spec.is_empty() {
                            // `import a.b` binds local `a` in Python.
                            let local = spec.split('.').next().unwrap_or(spec);
                            out.push(Import {
                                specifier: SmolStr::new(spec),
                                shape: ImportShape::Namespace {
                                    local: SmolStr::new(local),
                                },
                                timing: next_timing,
                                span,
                            });
                            if spec.contains('.') {
                                out.push(Import {
                                    specifier: SmolStr::new(local),
                                    shape: ImportShape::Namespace {
                                        local: SmolStr::new(local),
                                    },
                                    timing: next_timing,
                                    span: kndo_model::Span::new(span.start, span.start),
                                });
                            }
                        }
                    }
                    "aliased_import" => {
                        if let Some(name_node) = ch.child_by_field_name("name") {
                            let spec = node_text(name_node, source).trim();
                            let local = ch
                                .child_by_field_name("alias")
                                .map(|a| node_text(a, source).trim())
                                .unwrap_or_else(|| spec.split('.').next().unwrap_or(spec));
                            if !spec.is_empty() && !local.is_empty() {
                                out.push(Import {
                                    specifier: SmolStr::new(spec),
                                    shape: ImportShape::Namespace {
                                        local: SmolStr::new(local),
                                    },
                                    timing: next_timing,
                                    span,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
            return;
        }
        "import_from_statement" => {
            let span = node_span(node);
            let Some(mod_node) = node.child_by_field_name("module_name") else {
                return;
            };
            let base_spec = node_text(mod_node, source).trim();
            if base_spec.is_empty() {
                return;
            }
            // Check wildcard: `from pkg import *`
            let mut c = node.walk();
            if node
                .named_children(&mut c)
                .any(|ch| ch.kind() == "wildcard_import")
            {
                out.push(Import {
                    specifier: SmolStr::new(base_spec),
                    shape: ImportShape::Glob,
                    timing: next_timing,
                    span,
                });
                return;
            }

            let mut bindings = Vec::new();
            let mut bc = node.walk();
            for ch in node.children_by_field_name("name", &mut bc) {
                match ch.kind() {
                    "dotted_name" | "identifier" => {
                        let name = node_text(ch, source).trim();
                        if !name.is_empty() {
                            bindings.push(ImportBinding {
                                imported: SmolStr::new(name),
                                local: SmolStr::new(name),
                                span: node_span(ch),
                            });
                        }
                    }
                    "aliased_import" => {
                        if let Some(orig) = ch.child_by_field_name("name") {
                            let imported = node_text(orig, source).trim();
                            let local = ch
                                .child_by_field_name("alias")
                                .map(|a| node_text(a, source).trim())
                                .unwrap_or(imported);
                            if !imported.is_empty() && !local.is_empty() {
                                bindings.push(ImportBinding {
                                    imported: SmolStr::new(imported),
                                    local: SmolStr::new(local),
                                    span: node_span(ch),
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
            if !bindings.is_empty() {
                // `from . import typing as ft` vs `from . import Flask`, and `from pkg import submod`
                // vs `from pkg import ClassOrConst`: uppercase-first names are symbols from `base_spec`;
                // lowercase non-ALL_CAPS names may be sibling submodules (or symbols in `__init__.py`).
                let is_all_dots = base_spec.bytes().all(|b| b == b'.');
                let mut init_bindings = Vec::new();
                for b in bindings {
                    if b.imported
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_uppercase)
                    {
                        init_bindings.push(b);
                    } else {
                        let spec = if is_all_dots {
                            format!("{base_spec}{}", b.imported)
                        } else {
                            format!("{base_spec}.{}", b.imported)
                        };
                        out.push(Import {
                            specifier: SmolStr::new(spec),
                            shape: ImportShape::Namespace { local: b.local },
                            timing: next_timing,
                            span: b.span,
                        });
                    }
                }
                if !init_bindings.is_empty() {
                    out.push(Import {
                        specifier: SmolStr::new(base_spec),
                        shape: ImportShape::Bindings(init_bindings),
                        timing: next_timing,
                        span,
                    });
                }
            }
            return;
        }
        _ => {}
    }

    let mut c = node.walk();
    for ch in node.named_children(&mut c) {
        collect_python_imports(ch, source, next_timing, out);
    }
}

fn collect_self_aliased_import_spans(root: Node<'_>, source: &[u8]) -> BTreeSet<(u32, u32)> {
    fn visit(node: Node<'_>, source: &[u8], out: &mut BTreeSet<(u32, u32)>) {
        if node.kind() == "import_from_statement" {
            let mut c = node.walk();
            for ch in node.children_by_field_name("name", &mut c) {
                if ch.kind() == "aliased_import"
                    && let Some(orig) = ch.child_by_field_name("name")
                    && let Some(alias) = ch.child_by_field_name("alias")
                {
                    let orig_name = node_text(orig, source).trim();
                    let alias_name = node_text(alias, source).trim();
                    if !orig_name.is_empty() && orig_name == alias_name {
                        let s = node_span(ch);
                        out.insert((s.start, s.end));
                    }
                }
            }
            return;
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            visit(ch, source, out);
        }
    }
    let mut out = BTreeSet::new();
    visit(root, source, &mut out);
    out
}

fn extract_dunder_all(root: Node<'_>, source: &[u8]) -> Option<HashSet<String>> {
    let mut c = root.walk();
    for stmt in root.named_children(&mut c) {
        if stmt.kind() != "expression_statement" {
            continue;
        }
        let Some(assign) = stmt.named_child(0) else {
            continue;
        };
        if assign.kind() != "assignment" {
            continue;
        }
        let Some(left) = assign.child_by_field_name("left") else {
            continue;
        };
        if node_text(left, source) != "__all__" {
            continue;
        }
        let Some(right) = assign.child_by_field_name("right") else {
            continue;
        };
        if !matches!(right.kind(), "list" | "tuple") {
            continue;
        }
        let mut names = HashSet::new();
        let mut rc = right.walk();
        for elem in right.named_children(&mut rc) {
            if elem.kind() == "string" {
                let s = node_text(elem, source)
                    .trim()
                    .trim_matches(|ch| ch == '"' || ch == '\'');
                if !s.is_empty() {
                    names.insert(s.to_string());
                }
            }
        }
        return Some(names);
    }
    None
}

fn join_dir(dir: &str, rel: &str) -> ProjectPath {
    if dir.is_empty() {
        ProjectPath::new(rel)
    } else {
        ProjectPath::new(format!("{dir}/{rel}"))
    }
}

fn probe_python_module(
    root: &str,
    rel: &str,
    ctx: &ResolveContext<'_>,
) -> Option<kndo_model::FileId> {
    for suffix in [".py", "/__init__.py", ".pyi", "/__init__.pyi"] {
        let cand = join_dir(root, &format!("{rel}{suffix}"));
        if let Some(fid) = ctx.file_id(&cand) {
            return Some(fid);
        }
    }
    None
}

fn probe_python_init_only(
    root: &str,
    rel: &str,
    ctx: &ResolveContext<'_>,
) -> Option<kndo_model::FileId> {
    for suffix in ["/__init__.py", "/__init__.pyi"] {
        let cand = join_dir(root, &format!("{rel}{suffix}"));
        if let Some(fid) = ctx.file_id(&cand) {
            return Some(fid);
        }
    }
    None
}

fn infer_python_src_root(from_file: &ProjectPath) -> Option<String> {
    let s = from_file.as_str();
    if let Some(pos) = s.find("/src/") {
        return Some(s[..pos + 4].to_string());
    }
    if s.starts_with("src/") {
        return Some("src".to_string());
    }
    None
}

fn collect_from_import_ns_spans(root: Node<'_>, source: &[u8]) -> HashMap<(u32, u32), String> {
    fn visit(node: Node<'_>, source: &[u8], out: &mut HashMap<(u32, u32), String>) {
        if node.kind() == "import_from_statement" {
            if let Some(mod_node) = node.child_by_field_name("module_name") {
                let base_spec = node_text(mod_node, source).trim().to_string();
                let mut c = node.walk();
                for ch in node.children_by_field_name("name", &mut c) {
                    let is_lower = match ch.kind() {
                        "dotted_name" | "identifier" => !node_text(ch, source)
                            .trim()
                            .as_bytes()
                            .first()
                            .is_some_and(u8::is_ascii_uppercase),
                        "aliased_import" => ch.child_by_field_name("name").is_some_and(|orig| {
                            !node_text(orig, source)
                                .trim()
                                .as_bytes()
                                .first()
                                .is_some_and(u8::is_ascii_uppercase)
                        }),
                        _ => false,
                    };
                    if is_lower {
                        let sp = node_span(ch);
                        out.insert((sp.start, sp.end), base_spec.clone());
                    }
                }
            }
            return;
        }
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            visit(ch, source, out);
        }
    }
    let mut out = HashMap::new();
    visit(root, source, &mut out);
    out
}

fn try_catches_import_error(try_node: Node<'_>, source: &[u8]) -> bool {
    let mut c = try_node.walk();
    for ch in try_node.named_children(&mut c) {
        if ch.kind() != "except_clause" {
            continue;
        }
        let mut vc = ch.walk();
        let values: Vec<Node<'_>> = ch.children_by_field_name("value", &mut vc).collect();
        if values.is_empty() {
            // Bare `except:` catches ImportError as well.
            return true;
        }
        for v in values {
            if node_mentions_import_error(v, source) {
                return true;
            }
        }
    }
    false
}

fn node_mentions_import_error(node: Node<'_>, source: &[u8]) -> bool {
    if node.kind() == "identifier" {
        return matches!(
            node_text(node, source),
            "ImportError" | "ModuleNotFoundError"
        );
    }
    let mut c = node.walk();
    for ch in node.named_children(&mut c) {
        if node_mentions_import_error(ch, source) {
            return true;
        }
    }
    false
}

fn apply_isinstance_narrowing(source: &[u8], root: Node<'_>, ir: &mut FileIR) {
    let mut narrowed_spans: HashMap<Span, TypeExpr> = HashMap::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "if_statement" => {
                if let Some(cond) = node.child_by_field_name("condition")
                    && let Some(body) = node.child_by_field_name("consequence")
                {
                    let mut pos_guards = Vec::new();
                    collect_positive_isinstance_guards(cond, source, &mut pos_guards);
                    for (ident, cls_ty) in pos_guards {
                        record_narrowed_refs_in_range(
                            body,
                            body.start_byte(),
                            body.end_byte(),
                            &ident,
                            &cls_ty,
                            source,
                            &mut narrowed_spans,
                        );
                    }
                    if let Some((ident, cls_ty)) = extract_negated_isinstance(cond, source)
                        && block_always_exits(body)
                        && let Some(parent_block) = node.parent()
                    {
                        record_narrowed_refs_in_range(
                            parent_block,
                            node.end_byte(),
                            parent_block.end_byte(),
                            &ident,
                            &cls_ty,
                            source,
                            &mut narrowed_spans,
                        );
                    }
                }
            }
            "elif_clause" => {
                if let Some(cond) = node.child_by_field_name("condition")
                    && let Some(body) = node.child_by_field_name("consequence")
                {
                    let mut pos_guards = Vec::new();
                    collect_positive_isinstance_guards(cond, source, &mut pos_guards);
                    for (ident, cls_ty) in pos_guards {
                        record_narrowed_refs_in_range(
                            body,
                            body.start_byte(),
                            body.end_byte(),
                            &ident,
                            &cls_ty,
                            source,
                            &mut narrowed_spans,
                        );
                    }
                }
            }
            "assert_statement" => {
                if let Some(expr) = node.named_child(0) {
                    let mut pos_guards = Vec::new();
                    collect_positive_isinstance_guards(expr, source, &mut pos_guards);
                    if !pos_guards.is_empty()
                        && let Some(parent_block) = node.parent()
                    {
                        for (ident, cls_ty) in pos_guards {
                            record_narrowed_refs_in_range(
                                parent_block,
                                node.end_byte(),
                                parent_block.end_byte(),
                                &ident,
                                &cls_ty,
                                source,
                                &mut narrowed_spans,
                            );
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

    if narrowed_spans.is_empty() {
        return;
    }
    for r in &mut ir.references {
        if matches!(
            r.receiver,
            Receiver::UntypedLocal(_) | Receiver::Unknown | Receiver::Type(_)
        ) && let Some(cls_ty) = narrowed_spans.get(&r.span)
        {
            r.receiver = Receiver::Type(cls_ty.clone());
        }
    }
}

fn collect_positive_isinstance_guards(
    mut node: Node<'_>,
    source: &[u8],
    out: &mut Vec<(String, TypeExpr)>,
) {
    while node.kind() == "parenthesized_expression" {
        let Some(inner) = node.named_child(0) else {
            return;
        };
        node = inner;
    }
    if node.kind() == "boolean_operator"
        && node
            .child_by_field_name("operator")
            .is_some_and(|op| node_text(op, source) == "and")
    {
        if let Some(left) = node.child_by_field_name("left") {
            collect_positive_isinstance_guards(left, source, out);
        }
        if let Some(right) = node.child_by_field_name("right") {
            collect_positive_isinstance_guards(right, source, out);
        }
        return;
    }
    if let Some(pair) = parse_isinstance_call(node, source) {
        out.push(pair);
    }
}

fn extract_negated_isinstance(mut node: Node<'_>, source: &[u8]) -> Option<(String, TypeExpr)> {
    while node.kind() == "parenthesized_expression" {
        node = node.named_child(0)?;
    }
    if node.kind() != "not_operator" {
        return None;
    }
    let mut inner = node.child_by_field_name("argument")?;
    while inner.kind() == "parenthesized_expression" {
        inner = inner.named_child(0)?;
    }
    parse_isinstance_call(inner, source)
}

fn parse_isinstance_call(node: Node<'_>, source: &[u8]) -> Option<(String, TypeExpr)> {
    if node.kind() != "call" {
        return None;
    }
    let func = node.child_by_field_name("function")?;
    if node_text(func, source) != "isinstance" {
        return None;
    }
    let args = node.child_by_field_name("arguments")?;
    let arg0 = args.named_child(0)?;
    let arg1 = args.named_child(1)?;
    if arg0.kind() != "identifier" {
        return None;
    }
    let ident = node_text(arg0, source).trim();
    if ident.is_empty() {
        return None;
    }
    let cls_ty = parse_isinstance_class_arg(arg1, source)?;
    if cls_ty.is_unknown() || cls_ty.name == "object" {
        return None;
    }
    Some((ident.to_string(), cls_ty))
}

fn parse_isinstance_class_arg(mut node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
    while node.kind() == "parenthesized_expression" {
        node = node.named_child(0)?;
    }
    if node.kind() == "tuple" {
        let mut candidates = Vec::new();
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            if let Some(ty) = parse_python_type(ch, source)
                && !matches!(ty.name.as_str(), "None" | "NoneType")
            {
                candidates.push(ty);
            }
        }
        return (candidates.len() == 1).then(|| candidates.remove(0));
    }
    parse_python_type(node, source)
}

fn block_always_exits(block: Node<'_>) -> bool {
    let mut c = block.walk();
    let last = block.named_children(&mut c).last();
    last.is_some_and(|stmt| {
        matches!(
            stmt.kind(),
            "return_statement" | "raise_statement" | "continue_statement" | "break_statement"
        )
    })
}

fn record_narrowed_refs_in_range(
    scope_node: Node<'_>,
    range_start: usize,
    range_end: usize,
    ident: &str,
    cls_ty: &TypeExpr,
    source: &[u8],
    out: &mut HashMap<Span, TypeExpr>,
) {
    let effective_end = find_reassignment_byte(scope_node, range_start, range_end, ident, source)
        .unwrap_or(range_end);
    if range_start >= effective_end {
        return;
    }
    let mut stack = vec![scope_node];
    while let Some(n) = stack.pop() {
        if n.end_byte() <= range_start || n.start_byte() >= effective_end {
            continue;
        }
        if n.id() != scope_node.id()
            && matches!(n.kind(), "function_definition" | "class_definition")
        {
            continue;
        }
        if n.kind() == "attribute"
            && n.start_byte() >= range_start
            && n.end_byte() <= effective_end
            && let Some(mut obj) = n.child_by_field_name("object")
            && let Some(attr) = n.child_by_field_name("attribute")
        {
            while obj.kind() == "parenthesized_expression" {
                if let Some(inner) = obj.named_child(0) {
                    obj = inner;
                } else {
                    break;
                }
            }
            if obj.kind() == "identifier" && node_text(obj, source) == ident {
                out.insert(node_span(attr), cls_ty.clone());
            }
        }
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            stack.push(ch);
        }
    }
}

fn find_reassignment_byte(
    scope_node: Node<'_>,
    range_start: usize,
    range_end: usize,
    ident: &str,
    source: &[u8],
) -> Option<usize> {
    let mut earliest: Option<usize> = None;
    let mut stack = vec![scope_node];
    while let Some(n) = stack.pop() {
        if n.end_byte() <= range_start || n.start_byte() >= range_end {
            continue;
        }
        if n.id() != scope_node.id()
            && matches!(
                n.kind(),
                "function_definition" | "class_definition" | "lambda"
            )
        {
            continue;
        }
        let lhs_opt = match n.kind() {
            "assignment" | "augmented_assignment" => n.child_by_field_name("left"),
            "for_statement" => n.child_by_field_name("left"),
            _ => None,
        };
        if let Some(lhs) = lhs_opt
            && n.start_byte() >= range_start
            && n.start_byte() < range_end
            && lhs_binds_ident(lhs, ident, source)
        {
            earliest = Some(earliest.map_or(n.start_byte(), |e| e.min(n.start_byte())));
        }
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            stack.push(ch);
        }
    }
    earliest
}

fn lhs_binds_ident(lhs: Node<'_>, ident: &str, source: &[u8]) -> bool {
    if lhs.kind() == "identifier" {
        return node_text(lhs, source) == ident;
    }
    if matches!(
        lhs.kind(),
        "pattern_list" | "tuple_pattern" | "list_pattern"
    ) {
        let mut c = lhs.walk();
        for ch in lhs.named_children(&mut c) {
            if lhs_binds_ident(ch, ident, source) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use kndo_syntax::extract_file;

    #[test]
    fn python_visibility_capping_and_nested_closure() {
        let lang = PythonLanguage::new();
        let src = br#"
__all__ = ["PublicCls", "outer"]

def outer():
    def inner():
        return 1
    return inner()

class _PrivateCls:
    def __init__(self):
        pass
    def helper(self):
        return 2

class HiddenByAll:
    def method(self):
        return 3

class PublicCls:
    def method(self):
        return 4
"#;
        let ir = extract_file(&lang, &ProjectPath::new("pkg/mod.py"), src).unwrap();
        let vis_of = |name: &str| -> Visibility {
            ir.symbols
                .iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("missing symbol {name}"))
                .visibility
        };
        assert_eq!(vis_of("outer"), Visibility::Exported);
        assert_eq!(vis_of("inner"), Visibility::File);
        assert_eq!(vis_of("_PrivateCls"), Visibility::Unit);
        assert_eq!(vis_of("__init__"), Visibility::Unit);
        assert_eq!(vis_of("helper"), Visibility::Unit);
        assert_eq!(vis_of("HiddenByAll"), Visibility::Unit);
        let hidden_method = ir
            .symbols
            .iter()
            .find(|s| {
                s.name == "method"
                    && s.owner
                        .is_some_and(|o| ir.symbols[o.index()].name == "HiddenByAll")
            })
            .unwrap();
        assert_eq!(hidden_method.visibility, Visibility::Unit);
        let pub_method = ir
            .symbols
            .iter()
            .find(|s| {
                s.name == "method"
                    && s.owner
                        .is_some_and(|o| ir.symbols[o.index()].name == "PublicCls")
            })
            .unwrap();
        assert_eq!(pub_method.visibility, Visibility::Exported);
    }

    #[test]
    fn python_try_import_error_unpack_isinstance_and_protocols() {
        let lang = PythonLanguage::new();
        let src = br#"
from dataclasses import dataclass
from typing import TypedDict, Unpack
import importlib.abc

try:
    import optional_pkg
except ImportError:
    optional_pkg = None

class _Opts(TypedDict):
    timeout: int

def req(**kwargs: Unpack[_Opts]) -> None:
    _ = kwargs

class MyCls:
    def method(self) -> int:
        return 1

def check(x) -> int:
    if isinstance(x, MyCls):
        return x.method()
    return 0

@dataclass
class Cfg:
    host: str

class MyLoader(importlib.abc.Loader):
    def exec_module(self, module) -> None:
        pass
"#;
        let ir = extract_file(&lang, &ProjectPath::new("pkg/app.py"), src).unwrap();
        let opt_imp = ir
            .imports
            .iter()
            .find(|i| i.specifier == "optional_pkg")
            .unwrap();
        assert_eq!(opt_imp.timing, ImportTiming::Optional);

        let req_sym = ir.symbols.iter().find(|s| s.name == "req").unwrap();
        assert_eq!(
            req_sym
                .params
                .first()
                .and_then(|p| p.ty.as_ref())
                .map(|t| t.name.as_str()),
            Some("_Opts")
        );

        let method_ref = ir.references.iter().find(|r| r.name == "method").unwrap();
        assert_eq!(
            method_ref.receiver,
            Receiver::Type(TypeExpr::named("MyCls"))
        );

        let cfg_sym = ir.symbols.iter().find(|s| s.name == "Cfg").unwrap();
        assert!(cfg_sym.markers.iter().any(|m| m.name == "py:dataclass"));

        let exec_sym = ir.symbols.iter().find(|s| s.name == "exec_module").unwrap();
        assert!(
            exec_sym
                .markers
                .iter()
                .any(|m| m.name == "py:importlib-abc")
        );
    }

    #[test]
    fn python_relative_dot_import_synthesizes_reexport_in_init() {
        let lang = PythonLanguage::new();
        let src = br#"from . import submod2
from . import _internal
"#;
        let ir = extract_file(&lang, &ProjectPath::new("pkg/__init__.py"), src).unwrap();
        assert!(
            ir.imports.iter().any(|i| {
                i.specifier == ".submod2"
                    && matches!(
                        &i.shape,
                        ImportShape::Reexport(bs)
                            if bs.len() == 1 && bs[0].imported == "*" && bs[0].local == "submod2"
                    )
            }),
            "expected .submod2 Reexport(*) in __init__.py, got {:?}",
            ir.imports
        );
        assert!(
            !ir.imports.iter().any(|i| {
                i.specifier == "._internal" && matches!(&i.shape, ImportShape::Reexport(_))
            }),
            "private _internal must not be synthesized as Reexport: {:?}",
            ir.imports
        );
    }
}
