use kndo_model::{
    FileIR, Import, ImportResolution, ImportShape, ImportTiming, Marker, ProjectPath, Rule,
    RuleEffect, RuleTrigger, SymbolKind, TypeExpr, TypeExprKind, Visibility,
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

pub struct SwiftLanguage {
    queries: OnceLock<CompiledQueries>,
}

impl SwiftLanguage {
    pub fn new() -> Self {
        Self {
            queries: OnceLock::new(),
        }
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
        self.queries.get_or_init(|| {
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
            unwrap_expr_kinds: &["tuple_expression", "as_expression"],
            type_receiver_kinds: &["user_type"],
            pruned_ref_kinds: &[
                "comment",
                "multiline_comment",
                "line_string_literal",
                "multi_line_string_literal",
                "import_declaration",
                "attribute",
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

    fn visibility_ladder(&self) -> &'static [Visibility] {
        &[
            Visibility::Owner,
            Visibility::File,
            Visibility::Unit,
            Visibility::Exported,
        ]
    }

    fn ignored_dirs(&self) -> &'static [&'static str] {
        &[".build", ".swiftpm", "DerivedData", "Pods", "Carthage"]
    }

    fn co_compiles_namespace(&self) -> bool {
        true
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
        1
    }

    fn propose_symbol_fix(&self, req: &kndo_syntax::SymbolFixRequest<'_>) -> Option<kndo_model::Fix> {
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
        matches!(
            name,
            "Int"
                | "Int8"
                | "Int16"
                | "Int32"
                | "Int64"
                | "UInt"
                | "UInt8"
                | "UInt16"
                | "UInt32"
                | "UInt64"
                | "Float"
                | "Float16"
                | "Float32"
                | "Float64"
                | "Double"
                | "Bool"
                | "String"
                | "Substring"
                | "Character"
                | "StaticString"
                | "Void"
                | "Never"
                | "Any"
                | "AnyObject"
                | "AnyHashable"
                | "Optional"
                | "Array"
                | "ArraySlice"
                | "Dictionary"
                | "Set"
                | "Result"
                | "Error"
                | "LocalizedError"
                | "CustomStringConvertible"
                | "CustomDebugStringConvertible"
                | "Equatable"
                | "Hashable"
                | "Comparable"
                | "Codable"
                | "Encodable"
                | "Decodable"
                | "Sendable"
                | "Identifiable"
                | "CaseIterable"
                | "RawRepresentable"
                | "Sequence"
                | "Collection"
                | "BidirectionalCollection"
                | "RandomAccessCollection"
                | "MutableCollection"
                | "RangeReplaceableCollection"
                | "IteratorProtocol"
                | "AsyncSequence"
                | "AsyncIteratorProtocol"
                | "AsyncStream"
                | "AsyncThrowingStream"
                | "Task"
                | "TaskGroup"
                | "ThrowingTaskGroup"
                | "Actor"
                | "MainActor"
                | "Range"
                | "ClosedRange"
                | "PartialRangeFrom"
                | "PartialRangeThrough"
                | "PartialRangeUpTo"
                | "KeyPath"
                | "WritableKeyPath"
                | "ReferenceWritableKeyPath"
                | "ObjectIdentifier"
                | "UnsafePointer"
                | "UnsafeMutablePointer"
                | "UnsafeRawPointer"
                | "UnsafeMutableRawPointer"
                | "UnsafeBufferPointer"
                | "UnsafeMutableBufferPointer"
                | "Data"
                | "Date"
                | "URL"
                | "URLRequest"
                | "URLResponse"
                | "HTTPURLResponse"
                | "URLSession"
                | "URLSessionTask"
                | "URLSessionDataTask"
                | "URLSessionDownloadTask"
                | "URLSessionUploadTask"
                | "URLSessionConfiguration"
                | "URLComponents"
                | "URLQueryItem"
                | "URLCredential"
                | "URLAuthenticationChallenge"
                | "URLCache"
                | "CachedURLResponse"
                | "UUID"
                | "TimeInterval"
                | "DispatchQueue"
                | "DispatchTime"
                | "DispatchGroup"
                | "DispatchSemaphore"
                | "JSONEncoder"
                | "JSONDecoder"
                | "JSONSerialization"
                | "Notification"
                | "NotificationCenter"
                | "FileManager"
                | "Bundle"
                | "UserDefaults"
                | "Locale"
                | "Calendar"
                | "TimeZone"
                | "NSObject"
                | "NSError"
                | "NSString"
                | "NSNumber"
                | "NSData"
                | "NSURL"
                | "NSCache"
                | "NSLock"
                | "NSRecursiveLock"
                | "OperationQueue"
                | "Operation"
                | "RunLoop"
                | "Timer"
                | "ProcessInfo"
                | "IndexPath"
                | "IndexSet"
                | "CharacterSet"
                | "Scanner"
                | "Decimal"
                | "Measurement"
                | "Progress"
                | "InputStream"
                | "OutputStream"
                | "Stream"
                | "XCTestCase"
                | "XCTestExpectation"
                | "SecTrust"
                | "SecCertificate"
                | "SecKey"
                | "SecPolicy"
        )
    }

    fn is_builtin_value(&self, name: &str) -> bool {
        matches!(
            name,
            "true"
                | "false"
                | "nil"
                | "print"
                | "debugPrint"
                | "dump"
                | "fatalError"
                | "precondition"
                | "preconditionFailure"
                | "assert"
                | "assertionFailure"
                | "min"
                | "max"
                | "abs"
                | "swap"
                | "zip"
                | "stride"
                | "sequence"
                | "repeatElement"
                | "type"
                | "withUnsafePointer"
                | "withUnsafeMutablePointer"
                | "withUnsafeBytes"
                | "withUnsafeMutableBytes"
                | "withCheckedContinuation"
                | "withCheckedThrowingContinuation"
                | "withTaskGroup"
                | "withThrowingTaskGroup"
                | "withTaskCancellationHandler"
                | "withExtendedLifetime"
                | "numericCast"
                | "unsafeBitCast"
                | "unsafeDowncast"
                | "isKnownUniquelyReferenced"
                | "XCTAssert"
                | "XCTAssertTrue"
                | "XCTAssertFalse"
                | "XCTAssertEqual"
                | "XCTAssertNotEqual"
                | "XCTAssertNil"
                | "XCTAssertNotNil"
                | "XCTAssertThrowsError"
                | "XCTAssertNoThrow"
                | "XCTFail"
                | "XCTUnwrap"
                | "XCTSkip"
                | "expect"
        )
    }

    fn is_stdlib(&self, specifier: &str) -> bool {
        let top = specifier.split('.').next().unwrap_or(specifier);
        is_swift_stdlib(top)
    }

    fn namespace_for(&self, path: &ProjectPath, _source: &[u8], _root: Node<'_>) -> Vec<SmolStr> {
        let s = path.as_str();
        // Package.swift is its own manifest scope.
        if path.file_name() == "Package.swift" {
            return vec![SmolStr::new_static("__manifest__"), SmolStr::new(s)];
        }
        // Standard SPM layout: `Sources/<Target>/...` or `Tests/<Target>/...`
        let segs: Vec<&str> = s.split('/').collect();
        for (i, &seg) in segs.iter().enumerate() {
            if seg == "Sources"
                && i + 1 < segs.len()
                && !segs[i + 1].ends_with(".swift")
            {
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
            "line_string_literal" | "multi_line_string_literal" => Some(TypeExpr::builtin("String")),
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
        if is_swift_stdlib(mod_name) {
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
        let is_manifest = path.file_name() == "Package.swift";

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
            if sym.name == "main"
                && sym.owner.is_some_and(|o| main_owners[o.index()])
            {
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
            if sym.kind == SymbolKind::Variable
                && header.split_whitespace().any(|w| w == "let")
            {
                sym.kind = SymbolKind::Constant;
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
                .and_then(|n| parse_swift_type(n, source))
            {
                args.push(k);
            }
            if let Some(v) = node
                .child_by_field_name("value")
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
        if !matches!(ch.kind(), "function_body" | "class_body" | "enum_class_body") {
            collect_swift_imports(ch, source, out);
        }
    }
}

fn is_swift_stdlib(module: &str) -> bool {
    matches!(
        module,
        "Swift"
            | "Foundation"
            | "FoundationNetworking"
            | "UIKit"
            | "AppKit"
            | "SwiftUI"
            | "Combine"
            | "Dispatch"
            | "CoreFoundation"
            | "CoreGraphics"
            | "CoreData"
            | "CoreLocation"
            | "CoreImage"
            | "CoreAnimation"
            | "CoreServices"
            | "QuartzCore"
            | "CFNetwork"
            | "Network"
            | "Security"
            | "CommonCrypto"
            | "CryptoKit"
            | "os"
            | "OSLog"
            | "Darwin"
            | "Glibc"
            | "Musl"
            | "WinSDK"
            | "XCTest"
            | "Testing"
            | "PackageDescription"
            | "AVFoundation"
            | "WebKit"
            | "MapKit"
            | "StoreKit"
            | "CloudKit"
            | "Metal"
            | "Accelerate"
            | "Observation"
            | "Synchronization"
            | "RegexBuilder"
            | "UniformTypeIdentifiers"
            | "SystemConfiguration"
            | "MobileCoreServices"
            | "WatchKit"
            | "WidgetKit"
            | "UserNotifications"
            | "AuthenticationServices"
            | "BackgroundTasks"
            | "MetricKit"
    )
}
