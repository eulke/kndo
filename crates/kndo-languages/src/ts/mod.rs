use kndo_model::{
    FileIR, Import, ImportBinding, ImportResolution, ImportShape, ImportTiming, ProjectPath,
    SymbolKind, TypeExpr, TypeExprKind, Visibility,
};
use kndo_syntax::extract::{node_span, node_text};
use kndo_syntax::{CompiledQueries, Language, QuerySetSource, ResolveContext, SyntaxProfile};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::collections::HashMap;
use std::sync::OnceLock;
use tree_sitter::Node;

const TS_QUERIES: QuerySetSource = QuerySetSource {
    scopes: include_str!("scopes.scm"),
    symbols: include_str!("symbols.scm"),
    refs: include_str!("refs.scm"),
};

pub struct TypeScriptLanguage {
    ts_queries: OnceLock<CompiledQueries>,
    tsx_queries: OnceLock<CompiledQueries>,
}

impl TypeScriptLanguage {
    pub fn new() -> Self {
        Self {
            ts_queries: OnceLock::new(),
            tsx_queries: OnceLock::new(),
        }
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
        if Self::is_tsx(path) {
            self.tsx_queries.get_or_init(|| {
                CompiledQueries::compile(&self.grammar_for(path), TS_QUERIES).expect(
                    "built-in TSX .scm queries must match tree-sitter-typescript TSX grammar",
                )
            })
        } else {
            self.ts_queries.get_or_init(|| {
                CompiledQueries::compile(&self.grammar_for(path), TS_QUERIES)
                    .expect("built-in TS .scm queries must match tree-sitter-typescript TS grammar")
            })
        }
    }

    fn query_source_hash(&self, _path: &ProjectPath) -> [u8; 32] {
        TS_QUERIES.source_hash()
    }

    fn visibility_ladder(&self) -> &'static [Visibility] {
        &[Visibility::Owner, Visibility::File, Visibility::Exported]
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
                "as_expression",
                "non_null_expression",
                "await_expression",
            ],
            type_receiver_kinds: &[],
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
        s.contains("/__tests__/")
            || s.starts_with("__tests__/")
            || s.contains(".test.")
            || s.contains(".spec.")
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

    fn has_load_time_cycles(&self) -> bool {
        true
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
        matches!(name, "toString" | "valueOf" | "hasOwnProperty")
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
        false
    }

    fn is_builtin_type(&self, name: &str) -> bool {
        matches!(
            name,
            "string"
                | "number"
                | "boolean"
                | "void"
                | "never"
                | "any"
                | "unknown"
                | "null"
                | "undefined"
                | "object"
                | "symbol"
                | "bigint"
                | "Array"
                | "ReadonlyArray"
                | "Promise"
                | "Map"
                | "Set"
                | "WeakMap"
                | "WeakSet"
                | "Record"
                | "Partial"
                | "Required"
                | "Readonly"
                | "Pick"
                | "Omit"
                | "Exclude"
                | "Extract"
                | "NonNullable"
                | "ReturnType"
                | "Parameters"
                | "Awaited"
                | "Error"
                | "RegExp"
                | "Date"
                | "URL"
                | "Buffer"
                | "Uint8Array"
                | "Function"
                | "Object"
                | "String"
                | "Number"
                | "Boolean"
                | "ImportMeta"
                | "HTMLElement"
                | "Element"
                | "Document"
                | "Window"
                | "Event"
                | "EventTarget"
                | "Node"
                | "AbortSignal"
                | "AbortController"
                | "Response"
                | "Request"
                | "Headers"
                | "URLSearchParams"
                | "ReadableStream"
                | "WritableStream"
                | "TransformStream"
                | "PromiseLike"
                | "Iterable"
                | "AsyncIterable"
                | "Iterator"
                | "Generator"
                | "ThisType"
                | "PropertyKey"
                | "ConstructorParameters"
                | "InstanceType"
                | "ArrayBuffer"
                | "SharedArrayBuffer"
                | "DataView"
                | "Int8Array"
                | "Int32Array"
                | "Float64Array"
        )
    }

    fn is_builtin_value(&self, name: &str) -> bool {
        matches!(
            name,
            "undefined"
                | "null"
                | "true"
                | "false"
                | "NaN"
                | "Infinity"
                | "console"
                | "process"
                | "globalThis"
                | "global"
                | "self"
                | "window"
                | "document"
                | "navigator"
                | "location"
                | "history"
                | "localStorage"
                | "sessionStorage"
                | "performance"
                | "crypto"
                | "getComputedStyle"
                | "requestAnimationFrame"
                | "cancelAnimationFrame"
                | "structuredClone"
                | "atob"
                | "btoa"
                | "AbortController"
                | "AbortSignal"
                | "Headers"
                | "Request"
                | "Response"
                | "FormData"
                | "Blob"
                | "File"
                | "ReadableStream"
                | "WritableStream"
                | "TransformStream"
                | "TextEncoder"
                | "TextDecoder"
                | "WebSocket"
                | "Worker"
                | "MessageChannel"
                | "BroadcastChannel"
                | "MutationObserver"
                | "IntersectionObserver"
                | "ResizeObserver"
                | "Event"
                | "CustomEvent"
                | "HTMLElement"
                | "Element"
                | "Node"
                | "Math"
                | "JSON"
                | "Object"
                | "Array"
                | "String"
                | "Number"
                | "Boolean"
                | "Symbol"
                | "BigInt"
                | "Date"
                | "RegExp"
                | "Error"
                | "TypeError"
                | "RangeError"
                | "SyntaxError"
                | "Promise"
                | "Map"
                | "Set"
                | "WeakMap"
                | "WeakSet"
                | "Proxy"
                | "Reflect"
                | "URL"
                | "URLSearchParams"
                | "Buffer"
                | "fetch"
                | "setTimeout"
                | "clearTimeout"
                | "setInterval"
                | "clearInterval"
                | "queueMicrotask"
                | "parseInt"
                | "parseFloat"
                | "isNaN"
                | "isFinite"
                | "encodeURIComponent"
                | "decodeURIComponent"
                | "require"
                | "module"
                | "exports"
                | "__dirname"
                | "__filename"
                | "describe"
                | "it"
                | "test"
                | "expect"
                | "beforeEach"
                | "afterEach"
                | "beforeAll"
                | "afterAll"
                | "vi"
                | "jest"
        )
    }

    fn is_stdlib(&self, specifier: &str) -> bool {
        if specifier.starts_with("node:") || specifier.starts_with("bun:") {
            return true;
        }
        let head = specifier.split('/').next().unwrap_or("");
        matches!(
            head,
            "assert"
                | "async_hooks"
                | "buffer"
                | "child_process"
                | "cluster"
                | "console"
                | "constants"
                | "crypto"
                | "dgram"
                | "diagnostics_channel"
                | "dns"
                | "domain"
                | "events"
                | "fs"
                | "http"
                | "http2"
                | "https"
                | "inspector"
                | "module"
                | "net"
                | "os"
                | "path"
                | "perf_hooks"
                | "process"
                | "punycode"
                | "querystring"
                | "readline"
                | "repl"
                | "stream"
                | "string_decoder"
                | "timers"
                | "tls"
                | "trace_events"
                | "tty"
                | "url"
                | "util"
                | "v8"
                | "vm"
                | "wasi"
                | "worker_threads"
                | "zlib"
        )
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
        // Class / interface members default to public (capped by their owner class in engine).
        if matches!(
            decl_node.kind(),
            "method_definition"
                | "method_signature"
                | "abstract_method_signature"
                | "public_field_definition"
                | "property_signature"
        ) {
            return Visibility::Exported;
        }
        // Top-level declaration wrapped in `export_statement`?
        let mut cur = decl_node.parent();
        for _ in 0..3 {
            if let Some(p) = cur {
                if p.kind() == "export_statement" {
                    return Visibility::Exported;
                }
                cur = p.parent();
            } else {
                break;
            }
        }
        Visibility::File
    }

    fn parse_type_expr(&self, node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
        parse_ts_type(node, source)
    }

    fn expr_type_hint(&self, node: Node<'_>, source: &[u8]) -> Option<TypeExpr> {
        match node.kind() {
            "new_expression" => node
                .child_by_field_name("constructor")
                .and_then(|c| parse_ts_expr_type_name(c, source)),
            "as_expression" | "satisfies_expression" => {
                node.named_child(1).and_then(|t| parse_ts_type(t, source))
            }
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

    fn post_extract(&self, _path: &ProjectPath, source: &[u8], root: Node<'_>, ir: &mut FileIR) {
        // Handle `export { local }` and `export { local as alias }` clauses without `from`:
        // promote local top-level symbols to `Visibility::Exported` and record `exported_as`.
        let mut clause_exports: HashMap<String, String> = HashMap::new();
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
                            clause_exports.insert(local, exported);
                        }
                    }
                }
            }
        }

        if !clause_exports.is_empty() {
            for sym in &mut ir.symbols {
                if sym.owner.is_none()
                    && let Some(exported) = clause_exports.get(sym.name.as_str())
                {
                    sym.visibility = Visibility::Exported;
                    if exported != sym.name.as_str() {
                        sym.exported_as = Some(SmolStr::new(exported));
                    }
                }
            }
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

        // Reclassify JS/TS `constructor` methods as `SymbolKind::Constructor` and
        // top-level arrow function constants as `SymbolKind::Function`.
        for sym in &mut ir.symbols {
            if sym.kind == SymbolKind::Method && sym.name == "constructor" {
                sym.kind = SymbolKind::Constructor;
            } else if sym.kind == SymbolKind::Constant
                && let Some(ty) = &sym.declared_type
                && ty.kind == TypeExprKind::Function
            {
                sym.kind = SymbolKind::Function;
            }
        }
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
        if child.kind() == "export_clause" {
            let mut sc = child.walk();
            for spec_node in child.named_children(&mut sc) {
                if spec_node.kind() != "export_specifier" {
                    continue;
                }
                if let Some(name_node) = spec_node.child_by_field_name("name") {
                    let imported = SmolStr::new(node_text(name_node, source));
                    let (local, span) = if let Some(alias) = spec_node.child_by_field_name("alias")
                    {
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
        for ext in ["ts", "tsx", "mts", "cts", "js", "jsx"] {
            let cand = ProjectPath::new(format!("{stem}.{ext}"));
            if let Some(id) = ctx.file_id(&cand) {
                return Some(id);
            }
        }
    }
    // Extensionless probe (`./foo` -> `./foo.ts`, `./foo/index.ts`, ...)
    const EXTS: &[&str] = &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"];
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
