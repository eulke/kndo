use crate::SyntaxError;
use tree_sitter::{Language as TsLanguage, Query};

/// Raw `.scm` query sources provided by a language.
#[derive(Debug, Clone, Copy)]
pub struct QuerySetSource {
    pub scopes: &'static str,
    pub symbols: &'static str,
    pub refs: &'static str,
}

impl QuerySetSource {
    /// Deterministic BLAKE3 digest of the raw `.scm` sources, computed without compiling Tree-sitter queries.
    pub fn source_hash(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        for part in [self.scopes, self.symbols, self.refs] {
            hasher.update(&(part.len() as u64).to_le_bytes());
            hasher.update(part.as_bytes());
        }
        *hasher.finalize().as_bytes()
    }
}

/// Pre-compiled, grammar-validated Tree-sitter queries with resolved capture indices.
///
/// Any unknown node type, unknown field name, or invalid grammar shape fails
/// loudly at query compilation time instead of silently dropping data.
pub struct CompiledQueries {
    pub scopes: Query,
    pub symbols: Query,
    pub refs: Query,
    /// Deterministic BLAKE3 digest of the raw `.scm` sources, used to auto-invalidate
    /// incremental IR caches whenever any query changes.
    pub source_hash: [u8; 32],

    // Pre-resolved capture indices for scopes.scm
    pub cap_scope: Option<u32>,
    pub cap_scope_hoisted: Option<u32>,
    pub cap_bind_name: Option<u32>,
    pub cap_bind_type: Option<u32>,
    pub cap_bind_init: Option<u32>,
    pub cap_bind_iter: Option<u32>,

    // Pre-resolved capture indices for symbols.scm
    pub cap_sym_node: Option<u32>,
    pub cap_sym_name: Option<u32>,
    pub cap_sym_type: Option<u32>,
    pub cap_sym_return_type: Option<u32>,
    pub cap_sym_owner_type: Option<u32>,
    pub cap_sym_init: Option<u32>,
    pub cap_sym_param_name: Option<u32>,
    pub cap_sym_param_type: Option<u32>,
    pub cap_sym_type_param: Option<u32>,
    pub cap_sym_marker: Option<u32>,
    pub cap_rel_node: Option<u32>,
    pub cap_rel_target: Option<u32>,

    // Pre-resolved capture indices for refs.scm
    pub cap_ref_bare: Option<u32>,
    pub cap_ref_type: Option<u32>,
    pub cap_ref_call_node: Option<u32>,
    pub cap_ref_call_callee: Option<u32>,
    pub cap_ref_call_args: Option<u32>,
    pub cap_ref_construct_node: Option<u32>,
    pub cap_ref_construct_type: Option<u32>,
    pub cap_ref_construct_args: Option<u32>,
    pub cap_ref_member_node: Option<u32>,
    pub cap_ref_member_object: Option<u32>,
    pub cap_ref_member_name: Option<u32>,
    pub cap_ref_implicit_node: Option<u32>,
    pub cap_ref_implicit_name: Option<u32>,
    pub cap_ref_implicit_args: Option<u32>,
}

impl CompiledQueries {
    pub fn compile(lang: &TsLanguage, src: QuerySetSource) -> Result<Self, SyntaxError> {
        let scopes = Query::new(lang, src.scopes).map_err(|source| SyntaxError::Query {
            file: "scopes.scm",
            source,
        })?;
        let symbols = Query::new(lang, src.symbols).map_err(|source| SyntaxError::Query {
            file: "symbols.scm",
            source,
        })?;
        let refs = Query::new(lang, src.refs).map_err(|source| SyntaxError::Query {
            file: "refs.scm",
            source,
        })?;

        let source_hash = src.source_hash();

        Ok(Self {
            source_hash,
            cap_scope: scopes.capture_index_for_name("scope"),
            cap_scope_hoisted: scopes.capture_index_for_name("scope.hoisted"),
            cap_bind_name: scopes.capture_index_for_name("bind.name"),
            cap_bind_type: scopes.capture_index_for_name("bind.type"),
            cap_bind_init: scopes.capture_index_for_name("bind.init"),
            cap_bind_iter: scopes.capture_index_for_name("bind.iter"),

            cap_sym_node: symbols.capture_index_for_name("symbol.node"),
            cap_sym_name: symbols.capture_index_for_name("symbol.name"),
            cap_sym_type: symbols.capture_index_for_name("symbol.type"),
            cap_sym_return_type: symbols.capture_index_for_name("symbol.return_type"),
            cap_sym_owner_type: symbols.capture_index_for_name("symbol.owner_type"),
            cap_sym_init: symbols.capture_index_for_name("symbol.init"),
            cap_sym_param_name: symbols.capture_index_for_name("symbol.param.name"),
            cap_sym_param_type: symbols.capture_index_for_name("symbol.param.type"),
            cap_sym_type_param: symbols.capture_index_for_name("symbol.type_param"),
            cap_sym_marker: symbols.capture_index_for_name("symbol.marker"),
            cap_rel_node: symbols.capture_index_for_name("relation.node"),
            cap_rel_target: symbols.capture_index_for_name("relation.target"),

            cap_ref_bare: refs.capture_index_for_name("ref.bare"),
            cap_ref_type: refs.capture_index_for_name("ref.type"),
            cap_ref_call_node: refs.capture_index_for_name("ref.call.node"),
            cap_ref_call_callee: refs.capture_index_for_name("ref.call.callee"),
            cap_ref_call_args: refs.capture_index_for_name("ref.call.args"),
            cap_ref_construct_node: refs.capture_index_for_name("ref.construct.node"),
            cap_ref_construct_type: refs.capture_index_for_name("ref.construct.type"),
            cap_ref_construct_args: refs.capture_index_for_name("ref.construct.args"),
            cap_ref_member_node: refs.capture_index_for_name("ref.member.node"),
            cap_ref_member_object: refs.capture_index_for_name("ref.member.object"),
            cap_ref_member_name: refs.capture_index_for_name("ref.member.name"),
            cap_ref_implicit_node: refs.capture_index_for_name("ref.implicit.node"),
            cap_ref_implicit_name: refs.capture_index_for_name("ref.implicit.name"),
            cap_ref_implicit_args: refs.capture_index_for_name("ref.implicit.args"),

            scopes,
            symbols,
            refs,
        })
    }
}
