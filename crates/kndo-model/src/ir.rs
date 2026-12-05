use crate::id::{DeclIdx, ImportIdx, RefIdx, Span};
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum SymbolKind {
    Function,
    Method,
    Constructor,
    Type,
    Interface,
    Field,
    Constant,
    Variable,
    EnumVariant,
    Module,
}

impl SymbolKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Method => "method",
            Self::Constructor => "constructor",
            Self::Type => "type",
            Self::Interface => "interface",
            Self::Field => "field",
            Self::Constant => "constant",
            Self::Variable => "variable",
            Self::EnumVariant => "enum-variant",
            Self::Module => "module",
        }
    }

    pub const fn is_type_like(self) -> bool {
        matches!(self, Self::Type | Self::Interface)
    }

    pub const fn is_callable(self) -> bool {
        matches!(self, Self::Function | Self::Method | Self::Constructor)
    }
}

/// Lexical/module visibility of a declaration, ordered narrowest -> widest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Visibility {
    /// Private to its enclosing type/owner.
    Owner,
    /// Private to its file / module.
    File,
    /// Visible within its package / namespace (e.g. Go unexported, Java package-private).
    Namespace,
    /// Visible within its compilation unit and friend units (e.g. Rust `pub(crate)`, Kotlin/Swift `internal`).
    Unit,
    /// Exported outside its unit / file boundary.
    Exported,
}

impl Visibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::File => "file",
            Self::Namespace => "namespace",
            Self::Unit => "unit",
            Self::Exported => "exported",
        }
    }
}

/// Structured type expression captured directly from source syntax.
///
/// Note: IR types are persisted in positional binary format (`postcard`) for the
/// incremental cache, so fields must NOT use `#[serde(skip_serializing_if = ...)]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TypeExpr {
    /// Head type name (e.g. `User`, `Engine`, `Array`).
    pub name: SmolStr,
    /// Optional qualifier (e.g. `http` in `http.Request`, `pkg` in `pkg.Client`).
    #[serde(default)]
    pub qualifier: Option<SmolStr>,
    /// Generic type arguments (e.g. `[User]` in `Promise<User>` or `Vec<User>`).
    #[serde(default)]
    pub args: Vec<TypeExpr>,
    /// Structural wrapper kind (plain named type, slice/array, map, function return, etc.).
    #[serde(default)]
    pub kind: TypeExprKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum TypeExprKind {
    #[default]
    Named,
    /// Refers to the enclosing owner type itself (e.g. `Self` in Rust/Swift).
    SelfType,
    /// Refers to the enclosing owner type's supertype (e.g. `super()` in Python).
    SuperType,
    /// Language primitive or built-in container type whose members live outside the project.
    Builtin,
    Pointer,
    Array,
    Map,
    /// Function type; `args` holds parameter types `[P0, P1, ...]` (optionally followed by return type).
    Function,
    Tuple,
    /// Intersection of multiple constituent types stored in `args` (e.g. `A & B`).
    Intersection,
    Unknown,
}

impl TypeExpr {
    pub fn named(name: impl Into<SmolStr>) -> Self {
        Self {
            name: name.into(),
            qualifier: None,
            args: Vec::new(),
            kind: TypeExprKind::Named,
        }
    }

    pub fn self_type() -> Self {
        Self {
            name: SmolStr::new_static(""),
            qualifier: None,
            args: Vec::new(),
            kind: TypeExprKind::SelfType,
        }
    }

    pub fn super_type() -> Self {
        Self {
            name: SmolStr::new_static(""),
            qualifier: None,
            args: Vec::new(),
            kind: TypeExprKind::SuperType,
        }
    }

    pub fn builtin(name: impl Into<SmolStr>) -> Self {
        Self {
            name: name.into(),
            qualifier: None,
            args: Vec::new(),
            kind: TypeExprKind::Builtin,
        }
    }

    pub fn qualified(qualifier: impl Into<SmolStr>, name: impl Into<SmolStr>) -> Self {
        Self {
            name: name.into(),
            qualifier: Some(qualifier.into()),
            args: Vec::new(),
            kind: TypeExprKind::Named,
        }
    }

    pub fn with_args(mut self, args: Vec<TypeExpr>) -> Self {
        self.args = args;
        self
    }

    pub fn unknown() -> Self {
        Self {
            name: SmolStr::new_static(""),
            qualifier: None,
            args: Vec::new(),
            kind: TypeExprKind::Unknown,
        }
    }

    pub fn is_unknown(&self) -> bool {
        self.kind == TypeExprKind::Unknown
            || (self.kind == TypeExprKind::Named && self.name.is_empty())
            || (self.kind == TypeExprKind::Intersection && self.args.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Param {
    pub name: SmolStr,
    #[serde(default)]
    pub ty: Option<TypeExpr>,
}

/// Decorator, annotation, attribute, or pragma attached to a symbol or file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Marker {
    pub name: SmolStr,
    #[serde(default)]
    pub args: Option<SmolStr>,
    pub span: Span,
}

/// A project-level declaration inside a file (locals & parameters never appear here).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Symbol {
    pub name: SmolStr,
    pub kind: SymbolKind,
    pub visibility: Visibility,
    /// Enclosing declaration in the same file (class/struct/interface/namespace).
    #[serde(default)]
    pub owner: Option<DeclIdx>,
    /// Owner type name when declared outside the type body (e.g. Go receiver `(c *Context)`,
    /// Rust `impl Foo`, Swift `extension Foo`), which may live in another file of the package.
    #[serde(default)]
    pub owner_type: Option<TypeExpr>,
    /// Export alias when exported under a different name (`export default`, `export { a as b }`).
    #[serde(default)]
    pub exported_as: Option<SmolStr>,
    /// Additional export names when a symbol is both exported inline and re-aliased
    /// (`export type output = ...; export type { output as infer };`).
    #[serde(default)]
    pub additional_exports: Vec<SmolStr>,
    pub span: Span,
    pub name_span: Span,
    /// Declared type for fields/vars/consts/type-aliases.
    #[serde(default)]
    pub declared_type: Option<TypeExpr>,
    /// Parameters for functions/methods/constructors.
    #[serde(default)]
    pub params: Vec<Param>,
    /// Declared return type for callables.
    #[serde(default)]
    pub return_type: Option<TypeExpr>,
    /// Generic type parameter names declared on this symbol (`<T, U>`).
    #[serde(default)]
    pub type_params: Vec<SmolStr>,
    /// Initializer expression reference (e.g. `const api = createApi()` -> RefIdx of `createApi`),
    /// allowing the cross-file resolver to derive this symbol's type when not written explicitly.
    #[serde(default)]
    pub init_ref: Option<RefIdx>,
    #[serde(default)]
    pub markers: Vec<Marker>,
    #[serde(default)]
    pub body_lines: u32,
    /// Alpha-normalized structural AST fingerprint for callable clone detection (`Check::Duplicate`).
    #[serde(default)]
    pub body_fingerprint: Option<u64>,
    /// McCabe cyclomatic complexity of callable bodies (`1` + branch count), used by `Check::Crap`.
    #[serde(default)]
    pub cyclomatic: u16,
    /// True when this member is declared static / type-level (callable without an instance).
    #[serde(default)]
    pub is_static: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum RelationKind {
    Extends,
    Implements,
    Embeds,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Relation {
    pub from: DeclIdx,
    pub kind: RelationKind,
    pub target: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ImportTiming {
    /// Executed at module load time (participates in import cycles).
    Load,
    /// Executed lazily (dynamic `import()`, inside function body).
    Lazy,
    /// Erased at runtime (`import type` in TypeScript).
    TypeOnly,
    /// Guarded optional import (e.g. `try/except ImportError`); excluded from
    /// unresolved/undeclared/incomplete checks while still crediting declared deps.
    Optional,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ImportBinding {
    /// Name exported by the target module (`*` or `default` when applicable).
    pub imported: SmolStr,
    /// Local name bound inside the importing file.
    pub local: SmolStr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum ImportShape {
    Bindings(Vec<ImportBinding>),
    Namespace {
        local: SmolStr,
    },
    Glob,
    SideEffect,
    Reexport(Vec<ImportBinding>),
    ReexportAll,
    Mount,
    /// Module mount gated to test builds only (e.g. `#[cfg(test)] mod fixtures;`).
    TestMount,
    Include,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Import {
    pub specifier: SmolStr,
    pub shape: ImportShape,
    pub timing: ImportTiming,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum RefKind {
    Bare,
    Member,
    Call,
    Type,
    Construct,
}

/// Structured receiver of a member access (`recv.name`) — never flattened to raw text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Receiver {
    /// Not a member access (bare identifier / type name).
    None,
    /// `this.x` / `self.x` inside an owner declaration.
    SelfType(Option<DeclIdx>),
    /// `super.x` inside an owner declaration.
    SuperType(Option<DeclIdx>),
    /// Receiver has a known written type (from local/param/field annotation, constructor, cast, literal).
    Type(TypeExpr),
    /// Receiver is the value of another reference in this file (`a.b().c` -> receiver of `c` is `ValueOf(b)`).
    ValueOf(RefIdx),
    /// Receiver is an element yielded by iterating a collection reference (`for item in xs { item.foo() }`).
    ElementOf(RefIdx),
    /// Receiver is a namespace import alias (`pkg.Foo` -> `Namespace(import_idx)`).
    Namespace(ImportIdx),
    /// Receiver is a bare name not bound in this file (e.g. a package-level var/type in another Go file).
    Unbound(SmolStr),
    /// Receiver is an untyped local variable/parameter identified by a file-local binding ID,
    /// enabling structural duck-type intersection across all member accesses on that same local.
    UntypedLocal(u32),
    /// Member access whose receiver type is omitted at the usage site and inferred contextually
    /// (e.g., leading-dot enum cases or static members).
    Implicit,
    /// Receiver is an expression whose type was not written in the file (untyped param, dynamic expr).
    Unknown,
}

/// A non-local reference that survives per-file scope resolution and enters the project graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Reference {
    pub name: SmolStr,
    pub kind: RefKind,
    /// The declaration whose body/signature contains this reference (`None` at top level).
    #[serde(default)]
    pub enclosing: Option<DeclIdx>,
    pub receiver: Receiver,
    /// Call argument count when `kind` is `Call` or `Construct` (used to narrow overloads).
    #[serde(default)]
    pub arity: Option<u16>,
    /// Set immediately during per-file pass if the reference resolved to a declaration in this same file.
    #[serde(default)]
    pub local_target: Option<DeclIdx>,
    /// Set immediately if a bare name matched an explicit import binding in this file.
    #[serde(default)]
    pub via_import: Option<ImportIdx>,
    pub span: Span,
}

/// Byte span Tree-sitter failed to parse (`ERROR` / `MISSING`), plus raw identifier tokens inside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UnreadSpan {
    pub span: Span,
    pub names: Vec<SmolStr>,
}

/// Inline `kndo-ignore` comment directive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Suppression {
    /// Category name or `"*"` for all.
    pub category: SmolStr,
    /// 1-based line number of the comment (applies to same or next non-empty line).
    pub line: u32,
    pub span: Span,
}

/// Semantic role of a file in the project (production source, tests, fixtures, examples, etc.).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum FileRole {
    #[default]
    Production,
    Test,
    Fixture,
    Example,
    Docs,
    Tooling,
    Bench,
    Generated,
}

impl FileRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Production => "production",
            Self::Test => "test",
            Self::Fixture => "fixture",
            Self::Example => "example",
            Self::Docs => "docs",
            Self::Tooling => "tooling",
            Self::Bench => "bench",
            Self::Generated => "generated",
        }
    }

    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Production => 0,
            Self::Test => 1,
            Self::Fixture => 2,
            Self::Example => 3,
            Self::Docs => 4,
            Self::Tooling => 5,
            Self::Bench => 6,
            Self::Generated => 7,
        }
    }

    pub const fn is_test(self) -> bool {
        matches!(self, Self::Test)
    }

    pub const fn is_generated(self) -> bool {
        matches!(self, Self::Generated)
    }

    pub const fn is_production(self) -> bool {
        matches!(self, Self::Production)
    }
}

/// Source of an expected callback signature for an untyped callback/closure parameter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum CallbackHintSource {
    /// Callback sits at `member_path` inside an annotated container type
    /// (e.g. `const cfg: Config = { onEvent: (ev) => ... }`).
    TypeMember {
        container_type: TypeExpr,
        member_path: Vec<SmolStr>,
    },
    /// Callback is passed as argument `arg_index` (or trailing closure) to a call
    /// whose extracted `Reference` lives at `ref_span` in the same file.
    CallArg { ref_span: Span, arg_index: u16 },
}

/// Contextual parameter type hint binding an untyped closure/callback local parameter
/// to parameter `param_index` of the function type at `source`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CallbackParamHint {
    pub local_id: u32,
    pub source: CallbackHintSource,
    pub param_index: u16,
}

/// Complete, self-contained, cacheable extraction output for a single source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FileIR {
    pub language: SmolStr,
    /// Package / namespace segments (e.g. `["github.com/gin-gonic/gin", "binding"]` or file path).
    #[serde(default)]
    pub namespace: Vec<SmolStr>,
    #[serde(default)]
    pub role: FileRole,
    /// Build constraints such as Go `//go:build` tags.
    #[serde(default)]
    pub build_tags: Vec<SmolStr>,
    pub symbols: Vec<Symbol>,
    pub relations: Vec<Relation>,
    pub imports: Vec<Import>,
    pub references: Vec<Reference>,
    pub unread: Vec<UnreadSpan>,
    #[serde(default)]
    pub suppressions: Vec<Suppression>,
    /// Contextual callback/closure parameter hints resolved cross-file by `kndo-graph`.
    #[serde(default)]
    pub callback_hints: Vec<CallbackParamHint>,
    /// Dynamic member-dispatch prefixes (e.g. `getattr(x, f"visit_{...}")`) extracted from code.
    #[serde(default)]
    pub dynamic_member_prefixes: Vec<SmolStr>,
    /// Count of identifier references retired locally as local variables / parameters.
    pub locals_discarded: u32,
    pub line_count: u32,
}

impl FileIR {
    pub fn empty(language: impl Into<SmolStr>) -> Self {
        Self {
            language: language.into(),
            namespace: Vec::new(),
            role: FileRole::Production,
            build_tags: Vec::new(),
            symbols: Vec::new(),
            relations: Vec::new(),
            imports: Vec::new(),
            references: Vec::new(),
            unread: Vec::new(),
            suppressions: Vec::new(),
            callback_hints: Vec::new(),
            dynamic_member_prefixes: Vec::new(),
            locals_discarded: 0,
            line_count: 0,
        }
    }
}
