use kndo_model::{
    FileIR, Import, ImportBinding, ImportResolution, ImportShape, ImportTiming, Marker,
    ProjectPath, Rule, RuleEffect, RuleTrigger, SymbolKind, TypeExpr, TypeExprKind, Visibility,
};
use kndo_syntax::extract::{node_span, node_text};
use kndo_syntax::{CompiledQueries, Language, QuerySetSource, ResolveContext, SyntaxProfile};
use smol_str::SmolStr;
use std::collections::HashSet;
use std::sync::OnceLock;
use tree_sitter::Node;

const PYTHON_QUERIES: QuerySetSource = QuerySetSource {
    scopes: include_str!("scopes.scm"),
    symbols: include_str!("symbols.scm"),
    refs: include_str!("refs.scm"),
};

pub struct PythonLanguage {
    queries: OnceLock<CompiledQueries>,
}

impl PythonLanguage {
    pub fn new() -> Self {
        Self {
            queries: OnceLock::new(),
        }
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

    fn extensions(&self) -> &'static [&'static str] {
        &["py", "pyi"]
    }

    fn grammar_for(&self, _path: &ProjectPath) -> tree_sitter::Language {
        tree_sitter_python::LANGUAGE.into()
    }

    fn queries_for(&self, path: &ProjectPath) -> &CompiledQueries {
        self.queries.get_or_init(|| {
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
                "string",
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
        }
    }

    fn visibility_ladder(&self) -> &'static [Visibility] {
        &[
            Visibility::Owner,
            Visibility::File,
            Visibility::Unit,
            Visibility::Exported,
        ]
    }

    fn extractor_version(&self) -> u32 {
        2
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

    fn has_load_time_cycles(&self) -> bool {
        true
    }

    fn transparent_member_wrappers(&self) -> &'static [&'static str] {
        &[
            "copy", "strip", "lstrip", "rstrip", "lower", "upper", "replace",
        ]
    }

    fn ignored_dirs(&self) -> &'static [&'static str] {
        &[
            "__pycache__",
            ".venv",
            "venv",
            ".tox",
            ".mypy_cache",
            ".pytest_cache",
            ".ruff_cache",
        ]
    }

    fn is_test_file(&self, path: &ProjectPath) -> bool {
        let name = path.file_name();
        let s = path.as_str();
        name.starts_with("test_")
            || name.ends_with("_test.py")
            || name == "conftest.py"
            || s.starts_with("tests/")
            || s.contains("/tests/")
            || s.starts_with("test/")
            || s.contains("/test/")
    }

    fn is_builtin_type(&self, name: &str) -> bool {
        matches!(
            name,
            "int"
                | "float"
                | "str"
                | "bytes"
                | "bytearray"
                | "memoryview"
                | "bool"
                | "None"
                | "object"
                | "type"
                | "list"
                | "dict"
                | "set"
                | "frozenset"
                | "tuple"
                | "range"
                | "slice"
                | "complex"
                | "Any"
                | "Union"
                | "Optional"
                | "Literal"
                | "Final"
                | "ClassVar"
                | "Annotated"
                | "Callable"
                | "Iterable"
                | "Iterator"
                | "Generator"
                | "AsyncIterator"
                | "AsyncGenerator"
                | "Awaitable"
                | "Coroutine"
                | "Sequence"
                | "MutableSequence"
                | "Mapping"
                | "MutableMapping"
                | "Set"
                | "AbstractSet"
                | "MutableSet"
                | "List"
                | "Dict"
                | "Tuple"
                | "Type"
                | "TypeVar"
                | "ParamSpec"
                | "TypeVarTuple"
                | "Generic"
                | "Protocol"
                | "TypedDict"
                | "NamedTuple"
                | "NoReturn"
                | "Never"
                | "Self"
                | "Exception"
                | "BaseException"
                | "ValueError"
                | "TypeError"
                | "KeyError"
                | "IndexError"
                | "AttributeError"
                | "RuntimeError"
                | "NotImplementedError"
                | "StopIteration"
                | "OSError"
                | "IOError"
                | "ImportError"
                | "ModuleNotFoundError"
                | "LookupError"
                | "AssertionError"
                | "ZeroDivisionError"
                | "FileNotFoundError"
                | "PermissionError"
                | "TimeoutError"
                | "Warning"
                | "DeprecationWarning"
                | "UserWarning"
                | "RuntimeWarning"
                | "FutureWarning"
        )
    }

    fn is_builtin_value(&self, name: &str) -> bool {
        matches!(
            name,
            "True"
                | "False"
                | "None"
                | "Ellipsis"
                | "NotImplemented"
                | "abs"
                | "aiter"
                | "all"
                | "anext"
                | "any"
                | "ascii"
                | "bin"
                | "bool"
                | "breakpoint"
                | "bytearray"
                | "bytes"
                | "callable"
                | "chr"
                | "classmethod"
                | "compile"
                | "complex"
                | "delattr"
                | "dict"
                | "dir"
                | "divmod"
                | "enumerate"
                | "eval"
                | "exec"
                | "filter"
                | "float"
                | "format"
                | "frozenset"
                | "getattr"
                | "globals"
                | "hasattr"
                | "hash"
                | "help"
                | "hex"
                | "id"
                | "input"
                | "int"
                | "isinstance"
                | "issubclass"
                | "iter"
                | "len"
                | "list"
                | "locals"
                | "map"
                | "max"
                | "memoryview"
                | "min"
                | "next"
                | "object"
                | "oct"
                | "open"
                | "ord"
                | "pow"
                | "print"
                | "property"
                | "range"
                | "repr"
                | "reversed"
                | "round"
                | "set"
                | "setattr"
                | "slice"
                | "sorted"
                | "staticmethod"
                | "str"
                | "sum"
                | "super"
                | "tuple"
                | "type"
                | "vars"
                | "zip"
                | "__import__"
                | "__name__"
                | "__file__"
                | "__doc__"
                | "__package__"
                | "__spec__"
                | "__all__"
                | "__annotations__"
                | "__builtins__"
                | "__dict__"
                | "__class__"
                | "__debug__"
                | "__version__"
                | "TYPE_CHECKING"
        )
    }

    fn is_stdlib(&self, specifier: &str) -> bool {
        let top = specifier.split('.').next().unwrap_or(specifier);
        is_python_stdlib(top)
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
            return if is_inside_class(decl_node) {
                Visibility::Owner
            } else {
                Visibility::Unit
            };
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
            _ => None,
        }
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
            // Fallback: `from . import app` where `app` is a symbol defined/re-exported in `__init__.py`
            // rather than a sibling `app.py` submodule.
            let init_path = join_dir(&base, "__init__.py");
            if let Some(fid) = ctx.file_id(&init_path) {
                let mut v = smallvec::SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
            return ImportResolution::Unresolved;
        }

        // Standard library
        let top = specifier.split('.').next().unwrap_or(specifier);
        if is_python_stdlib(top) {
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

        ImportResolution::ExternalPackage(SmolStr::new(top))
    }

    fn built_in_rules(&self) -> Vec<Rule> {
        vec![
            // Python data-model dunder methods (`__init__`, `__repr__`, `__enter__`, etc.).
            Rule {
                id: SmolStr::new_static("py:dunder"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("py:dunder")),
                effect: RuleEffect::Witness,
            },
            // Module-level Python dunder metadata (`__all__`, `__version__`, etc.).
            Rule {
                id: SmolStr::new_static("py:dunder_meta"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("py:dunder_meta")),
                effect: RuleEffect::Exempt,
            },
            Rule {
                id: SmolStr::new_static("py:main"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("py:main")),
                effect: RuleEffect::ProductionRoot,
            },
            Rule {
                id: SmolStr::new_static("py:pytest_func"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("test_*"),
                    test_files_only: true,
                },
                effect: RuleEffect::TestRoot,
            },
            Rule {
                id: SmolStr::new_static("py:pytest_class"),
                trigger: RuleTrigger::Name {
                    pattern: SmolStr::new_static("Test*"),
                    test_files_only: true,
                },
                effect: RuleEffect::TestRoot,
            },
            Rule {
                id: SmolStr::new_static("py:pytest_fixture"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("*fixture*")),
                effect: RuleEffect::TestRoot,
            },
            Rule {
                id: SmolStr::new_static("py:overload"),
                trigger: RuleTrigger::Marker(SmolStr::new_static("*overload")),
                effect: RuleEffect::Exempt,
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
            if sym.owner.is_none()
                && sym.name.starts_with("__")
                && sym.name.ends_with("__")
                && sym.name.len() > 4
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
            for m in &mut sym.markers {
                if m.name.starts_with("py:") {
                    continue;
                }
                let cleaned = m.name.trim_start_matches('@');
                let head = cleaned.split('(').next().unwrap_or(cleaned).trim();
                m.name = SmolStr::new(head);
            }
        }

        // 3. Respect explicit `__all__ = [...]` when declared at module level.
        let dunder_all = extract_dunder_all(root, source);
        if let Some(ref exported_names) = dunder_all {
            for sym in &mut ir.symbols {
                if sym.owner.is_none() && sym.name != "__all__" {
                    if exported_names.contains(sym.name.as_str()) {
                        sym.visibility = Visibility::Exported;
                    } else {
                        sym.visibility = Visibility::File;
                    }
                }
            }
        }

        // 4. In `__init__.py` package barrels, re-export imported public bindings (or `__all__`
        //    entries) so `from pkg import Foo` resolves through `pkg/__init__.py` to `pkg/foo.py#Foo`.
        if path.file_name() == "__init__.py" || path.file_name() == "__init__.pyi" {
            let mut reexports = Vec::new();
            for imp in &ir.imports {
                if imp.timing != ImportTiming::Load {
                    continue;
                }
                match &imp.shape {
                    ImportShape::Bindings(bs) => {
                        let pub_bs: Vec<ImportBinding> = bs
                            .iter()
                            .filter(|b| match &dunder_all {
                                Some(all) => all.contains(b.local.as_str()),
                                None => !b.local.starts_with('_'),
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
                    ImportShape::Glob => {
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
    }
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
        "Optional" | "ClassVar" | "Final" | "Annotated" => {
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
                // `from . import typing as ft` vs `from . import Flask`:
                // uppercase names are symbols from `__init__.py`; lowercase names may be sibling submodules.
                if base_spec.bytes().all(|b| b == b'.') {
                    let mut init_bindings = Vec::new();
                    for b in bindings {
                        if b.imported
                            .as_bytes()
                            .first()
                            .is_some_and(u8::is_ascii_uppercase)
                        {
                            init_bindings.push(b);
                        } else {
                            out.push(Import {
                                specifier: SmolStr::new(format!("{base_spec}{}", b.imported)),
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
                } else {
                    out.push(Import {
                        specifier: SmolStr::new(base_spec),
                        shape: ImportShape::Bindings(bindings),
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

fn is_python_stdlib(top: &str) -> bool {
    matches!(
        top,
        "__future__"
            | "abc"
            | "aifc"
            | "argparse"
            | "array"
            | "ast"
            | "asyncio"
            | "atexit"
            | "base64"
            | "bdb"
            | "binascii"
            | "bisect"
            | "builtins"
            | "bz2"
            | "calendar"
            | "cgi"
            | "cgitb"
            | "chunk"
            | "cmath"
            | "cmd"
            | "code"
            | "codecs"
            | "codeop"
            | "collections"
            | "colorsys"
            | "compileall"
            | "concurrent"
            | "configparser"
            | "contextlib"
            | "contextvars"
            | "copy"
            | "copyreg"
            | "cProfile"
            | "csv"
            | "ctypes"
            | "curses"
            | "dataclasses"
            | "datetime"
            | "dbm"
            | "decimal"
            | "difflib"
            | "dis"
            | "distutils"
            | "doctest"
            | "email"
            | "encodings"
            | "enum"
            | "errno"
            | "faulthandler"
            | "fcntl"
            | "filecmp"
            | "fileinput"
            | "fnmatch"
            | "fractions"
            | "ftplib"
            | "functools"
            | "gc"
            | "getopt"
            | "getpass"
            | "gettext"
            | "glob"
            | "graphlib"
            | "grp"
            | "gzip"
            | "hashlib"
            | "heapq"
            | "hmac"
            | "html"
            | "http"
            | "imaplib"
            | "imghdr"
            | "importlib"
            | "inspect"
            | "io"
            | "ipaddress"
            | "itertools"
            | "json"
            | "keyword"
            | "lib2to3"
            | "linecache"
            | "locale"
            | "logging"
            | "lzma"
            | "mailbox"
            | "marshal"
            | "math"
            | "mimetypes"
            | "mmap"
            | "modulefinder"
            | "multiprocessing"
            | "netrc"
            | "numbers"
            | "operator"
            | "optparse"
            | "os"
            | "pathlib"
            | "pdb"
            | "pickle"
            | "pickletools"
            | "pipes"
            | "pkgutil"
            | "platform"
            | "plistlib"
            | "poplib"
            | "posix"
            | "posixpath"
            | "pprint"
            | "profile"
            | "pstats"
            | "pty"
            | "pwd"
            | "py_compile"
            | "pyclbr"
            | "pydoc"
            | "queue"
            | "quopri"
            | "random"
            | "re"
            | "readline"
            | "reprlib"
            | "resource"
            | "rlcompleter"
            | "runpy"
            | "sched"
            | "secrets"
            | "select"
            | "selectors"
            | "shelve"
            | "shlex"
            | "shutil"
            | "signal"
            | "site"
            | "smtplib"
            | "sndhdr"
            | "socket"
            | "socketserver"
            | "sqlite3"
            | "ssl"
            | "stat"
            | "statistics"
            | "string"
            | "stringprep"
            | "struct"
            | "subprocess"
            | "sunau"
            | "symtable"
            | "sys"
            | "sysconfig"
            | "syslog"
            | "tabnanny"
            | "tarfile"
            | "telnetlib"
            | "tempfile"
            | "termios"
            | "test"
            | "textwrap"
            | "threading"
            | "time"
            | "timeit"
            | "tkinter"
            | "token"
            | "tokenize"
            | "tomllib"
            | "trace"
            | "traceback"
            | "tracemalloc"
            | "tty"
            | "turtle"
            | "turtledemo"
            | "types"
            | "typing"
            | "unicodedata"
            | "unittest"
            | "urllib"
            | "uu"
            | "uuid"
            | "venv"
            | "warnings"
            | "wave"
            | "weakref"
            | "webbrowser"
            | "winreg"
            | "winsound"
            | "wsgiref"
            | "xdrlib"
            | "xml"
            | "xmlrpc"
            | "zipapp"
            | "zipfile"
            | "zipimport"
            | "zlib"
            | "zoneinfo"
    )
}
