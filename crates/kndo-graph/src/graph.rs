use crate::cache::CacheStats;
use kndo_model::{
    DeclIdx, FileIR, FileId, Import, ImportResolution, ImportShape, ImportTiming,
    LanguageSemantics, LineSpan, ManifestIncomplete, ProjectPath, RefIdx, Resolution,
    ResolutionStats, Span, Symbol, SymbolId, UnitId, UnitSpec,
};
use smol_str::SmolStr;
use std::collections::{BTreeMap, HashMap};

/// One resolved edge from a reference site to a project symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedEdge {
    pub from_file: FileId,
    pub from_symbol: Option<SymbolId>,
    pub ref_index: RefIdx,
    pub to_symbol: SymbolId,
    pub span: Span,
}

/// Complete resolved record for one source file in the `CodeGraph`.
#[derive(Debug, Clone)]
pub struct GraphFile {
    pub id: FileId,
    pub path: ProjectPath,
    pub unit: Option<UnitId>,
    pub ir: FileIR,
    pub import_resolutions: Vec<ImportResolution>,
    pub ref_resolutions: Vec<Resolution>,
    /// Declarative language semantics for this file.
    pub semantics: LanguageSemantics,
    /// Byte offsets of the start of each 1-based line (for fast Span -> LineSpan).
    pub line_starts: Vec<u32>,
}

impl GraphFile {
    pub fn line_span(&self, span: Span) -> LineSpan {
        let start = self.line_of(span.start);
        let end = self.line_of(span.end.saturating_sub(1).max(span.start));
        LineSpan::new(start, end)
    }

    pub fn line_of(&self, byte_offset: u32) -> u32 {
        match self.line_starts.binary_search(&byte_offset) {
            Ok(idx) => (idx + 1) as u32,
            Err(idx) => idx.max(1) as u32,
        }
    }
}

/// The unified, immutable, resolved project graph shared by queries AND analyses.
#[derive(Debug, Clone)]
pub struct CodeGraph {
    pub files: Vec<GraphFile>,
    pub path_to_file: BTreeMap<ProjectPath, FileId>,
    /// Full discovered non-ignored workspace file inventory (including non-source files).
    pub project_files: Vec<ProjectPath>,
    pub units: Vec<UnitSpec>,
    pub manifest_incomplete: Vec<ManifestIncomplete>,
    pub launched_files: Vec<FileId>,
    /// Forward edges: `from_symbol -> references it makes to project symbols`.
    pub outgoing_refs: HashMap<SymbolId, Vec<ResolvedEdge>>,
    /// Reverse edges: `to_symbol -> every reference site across the project targeting it`.
    pub incoming_refs: HashMap<SymbolId, Vec<ResolvedEdge>>,
    /// File-level import graph: `from_file -> [(to_file, timing)]`.
    pub file_imports: Vec<Vec<(FileId, ImportTiming)>>,
    /// Reverse file-level import graph: `to_file -> [importing_files]`.
    pub file_imported_by: Vec<Vec<FileId>>,
    /// Members belonging to each type symbol (including out-of-body Go methods!).
    pub type_members: HashMap<SymbolId, Vec<SymbolId>>,
    /// Resolved owner type for out-of-body methods (e.g. Go receiver type in another file).
    pub resolved_owner: HashMap<SymbolId, SymbolId>,
    /// Resolved supertypes / embedded types (`Extends`, `Implements`, `Embeds`).
    pub supertypes: HashMap<SymbolId, Vec<SymbolId>>,
    /// Reverse hierarchy (`supertype -> subtypes`).
    pub subtypes: HashMap<SymbolId, Vec<SymbolId>>,
    /// External base type names for symbols implementing/extending types outside the project.
    pub external_supertypes: HashMap<SymbolId, Vec<SmolStr>>,
    /// Built-in language rules collected from active languages.
    pub language_rules: Vec<kndo_model::LivenessRule>,
    /// Aggregate resolution telemetry.
    pub stats: ResolutionStats,
    /// Per-build incremental IR cache telemetry (never included in serialized reports).
    pub cache_stats: CacheStats,
}

impl CodeGraph {
    pub fn file(&self, id: FileId) -> &GraphFile {
        &self.files[id.index()]
    }

    pub fn file_by_path(&self, path: &ProjectPath) -> Option<&GraphFile> {
        self.path_to_file.get(path).map(|&id| self.file(id))
    }

    pub fn symbol(&self, id: SymbolId) -> &Symbol {
        &self.files[id.file.index()].ir.symbols[id.index.index()]
    }

    pub fn symbol_owner(&self, id: SymbolId) -> Option<SymbolId> {
        if let Some(&ext_owner) = self.resolved_owner.get(&id) {
            return Some(ext_owner);
        }
        self.symbol(id).owner.map(|o| SymbolId::new(id.file, o))
    }

    pub fn all_symbols(&self) -> impl Iterator<Item = (SymbolId, &Symbol)> {
        self.files.iter().flat_map(|f| {
            f.ir.symbols
                .iter()
                .enumerate()
                .map(move |(i, s)| (SymbolId::new(f.id, DeclIdx(i as u32)), s))
        })
    }

    pub fn format_symbol(&self, id: SymbolId) -> String {
        format!("{}#{}", self.file(id.file).path, self.symbol_name(id))
    }

    /// The symbol as a reader names it inside its file: `name`, or
    /// `Owner.name` for a member.
    pub fn symbol_name(&self, id: SymbolId) -> String {
        let sym = self.symbol(id);
        match self.symbol_owner(id) {
            Some(owner_id) => format!("{}.{}", self.symbol(owner_id).name, sym.name),
            None => sym.name.to_string(),
        }
    }

    pub fn symbol_line_span(&self, id: SymbolId) -> LineSpan {
        let f = self.file(id.file);
        f.line_span(self.symbol(id).span)
    }

    pub fn incoming_for(&self, id: SymbolId) -> &[ResolvedEdge] {
        self.incoming_refs.get(&id).map_or(&[], Vec::as_slice)
    }

    pub fn outgoing_for(&self, id: SymbolId) -> &[ResolvedEdge] {
        self.outgoing_refs.get(&id).map_or(&[], Vec::as_slice)
    }

    /// The imports that bind or re-export `id` by name, each with the file it
    /// sits in: an import resolving to `id`'s file whose binding names `id`,
    /// or names a member only when no top-level symbol of that file has the
    /// name, as an export lookup reads it.
    pub fn imports_naming(&self, id: SymbolId) -> Vec<(FileId, &Import)> {
        let Some(target) = self.files.get(id.file.index()) else {
            return Vec::new();
        };
        let named = |s: &Symbol, name: &SmolStr| {
            &s.name == name
                || s.exported_as.as_ref() == Some(name)
                || s.additional_exports.contains(name)
        };
        let top_level = |s: &Symbol| s.owner.is_none() && s.owner_type.is_none();
        let symbol = self.symbol(id);
        let names_it = |name: &SmolStr| {
            named(symbol, name)
                && (top_level(symbol)
                    || !target
                        .ir
                        .symbols
                        .iter()
                        .any(|s| top_level(s) && named(s, name)))
        };
        let importers = self
            .file_imported_by
            .get(id.file.index())
            .into_iter()
            .flatten();
        let mut found = Vec::new();
        for &importer in importers.chain([&id.file]) {
            let file = self.file(importer);
            for (import, resolution) in file.ir.imports.iter().zip(&file.import_resolutions) {
                let (ImportShape::Bindings(bindings) | ImportShape::Reexport(bindings)) =
                    &import.shape
                else {
                    continue;
                };
                if matches!(resolution, ImportResolution::Files(targets) if targets.contains(&id.file))
                    && bindings.iter().any(|b| names_it(&b.imported))
                {
                    found.push((importer, import));
                }
            }
        }
        found
    }
}

pub fn compute_line_starts(source: &[u8]) -> Vec<u32> {
    let mut starts = vec![0u32];
    for (i, &b) in source.iter().enumerate() {
        if b == b'\n' {
            starts.push((i + 1) as u32);
        }
    }
    starts
}
