use crate::cache::CacheStats;
use kndo_model::{
    DeclIdx, FileIR, FileId, Import, ImportResolution, ImportShape, ImportTiming,
    LanguageSemantics, LineSpan, ManifestIncomplete, ProjectPath, RefIdx, Resolution,
    ResolutionStats, Span, Symbol, SymbolId, UnitId, UnitSpec,
};
use smol_str::SmolStr;
use std::cmp::Reverse;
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
    /// Which symbol each symbol is nested in, from `files`.
    pub nesting: Nesting,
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

    /// The symbol `id` is nested in, as [`Nesting`] finds it.
    pub fn enclosing_symbol(&self, id: SymbolId) -> Option<SymbolId> {
        let file = self.nesting.files.get(id.file.index())?;
        let parent = file.parents.get(id.index.index()).copied().flatten()?;
        Some(SymbolId::new(id.file, parent))
    }

    /// The symbols nested directly in `id`.
    pub fn nested_symbols(&self, id: SymbolId) -> impl Iterator<Item = SymbolId> + '_ {
        let file = self.nesting.files.get(id.file.index());
        let children = file.and_then(|f| f.children.get(id.index.index()));
        children
            .into_iter()
            .flatten()
            .map(move |&child| SymbolId::new(id.file, child))
    }

    /// The innermost symbol whose span holds `span` in `file`: the smallest,
    /// the first of equal ones, as a reference's `enclosing` is found.
    pub fn innermost_symbol(&self, file: FileId, span: Span) -> Option<SymbolId> {
        let symbols = &self.files.get(file.index())?.ir.symbols;
        let nesting = self.nesting.files.get(file.index())?;
        let innermost = nesting.innermost(symbols, span)?;
        Some(SymbolId::new(file, innermost))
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

/// Which symbol each symbol of every file is nested in: the smallest other
/// symbol whose span strictly holds its own, else its `owner`, as for a method
/// assigned to a type outside the type's body. Every language states symbol
/// spans, and deleting a symbol's span deletes the symbols inside it, so code
/// nested in a symbol cannot outlive it.
#[derive(Debug, Clone, Default)]
pub struct Nesting {
    files: Vec<FileNesting>,
}

impl Nesting {
    pub fn new(files: &[GraphFile]) -> Self {
        let files = files.iter().map(|f| FileNesting::new(&f.ir.symbols));
        Self {
            files: files.collect(),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct FileNesting {
    /// The symbol each symbol is nested in.
    parents: Vec<Option<DeclIdx>>,
    /// The symbols nested directly in each symbol.
    children: Vec<Vec<DeclIdx>>,
    /// The symbols by span start, each before the ones its span holds, then
    /// by index.
    by_start: Vec<DeclIdx>,
    /// The symbols whose parent is their `owner`, not a span holding theirs.
    owned: Vec<DeclIdx>,
    /// Two spans overlap without one holding the other, so `by_start` finds
    /// no innermost symbol and a lookup scans.
    overlapping: bool,
}

impl FileNesting {
    fn new(symbols: &[Symbol]) -> Self {
        let mut order: Vec<(Span, DeclIdx)> = symbols
            .iter()
            .enumerate()
            .map(|(i, s)| (s.span, DeclIdx(i as u32)))
            .collect();
        order.sort_by_key(|&(span, i)| (span.start, Reverse(span.end), i));
        let mut parents: Vec<Option<DeclIdx>> = vec![None; symbols.len()];
        let mut overlapping = false;
        // The symbols whose spans hold the current one, outermost first, each
        // with the first symbol of its span.
        let mut holding: Vec<(Span, DeclIdx)> = Vec::new();
        for &(span, i) in &order {
            while let Some(&(top, _)) = holding.last() {
                if top.encloses(span) {
                    break;
                }
                overlapping |= span.start < top.end;
                holding.pop();
            }
            let parent = holding.iter().rev().find(|&&(s, _)| s != span);
            if let Some(slot) = parents.get_mut(i.index()) {
                *slot = parent.map(|&(_, first)| first);
            }
            let first = match holding.last() {
                Some(&(s, first)) if s == span => first,
                _ => i,
            };
            holding.push((span, first));
        }
        if overlapping {
            for (slot, s) in parents.iter_mut().zip(symbols) {
                *slot = smallest_holding(symbols, s.span, |other| other != s.span);
            }
        }
        let mut owned = Vec::new();
        for (i, s) in symbols.iter().enumerate() {
            let i = DeclIdx(i as u32);
            let Some(owner) = s.owner.filter(|&o| o != i) else {
                continue;
            };
            if parents.get(i.index()) == Some(&None) && !is_nested_in(&parents, owner, i) {
                if let Some(slot) = parents.get_mut(i.index()) {
                    *slot = Some(owner);
                }
                owned.push(i);
            }
        }
        let mut children: Vec<Vec<DeclIdx>> = vec![Vec::new(); symbols.len()];
        for (i, parent) in parents.iter().enumerate() {
            if let Some(list) = parent.and_then(|p| children.get_mut(p.index())) {
                list.push(DeclIdx(i as u32));
            }
        }
        Self {
            parents,
            children,
            by_start: order.into_iter().map(|(_, i)| i).collect(),
            owned,
            overlapping,
        }
    }

    /// The innermost symbol whose span holds `span`. When spans nest, it is
    /// the symbol starting last at or before `span` or one that symbol is
    /// nested in.
    fn innermost(&self, symbols: &[Symbol], span: Span) -> Option<DeclIdx> {
        if self.overlapping {
            return smallest_holding(symbols, span, |_| true);
        }
        let span_of = |d: &DeclIdx| symbols.get(d.index()).map(|s| s.span);
        let mut at = self
            .by_start
            .partition_point(|d| span_of(d).is_some_and(|s| s.start <= span.start));
        // The first of the symbols sharing that span.
        while at > 1 && span_of(self.by_start.get(at - 2)?) == span_of(self.by_start.get(at - 1)?) {
            at -= 1;
        }
        let mut current = *self.by_start.get(at.checked_sub(1)?)?;
        // Each step goes to a strictly larger span.
        for _ in 0..=symbols.len() {
            if span_of(&current)?.encloses(span) {
                return Some(current);
            }
            if self.owned.binary_search(&current).is_ok() {
                return None;
            }
            current = self.parents.get(current.index()).copied().flatten()?;
        }
        None
    }
}

/// Whether `inner` is `outer` or nested in it, as `parents` has it so far.
fn is_nested_in(parents: &[Option<DeclIdx>], inner: DeclIdx, outer: DeclIdx) -> bool {
    let mut current = Some(inner);
    for _ in 0..=parents.len() {
        match current {
            Some(c) if c == outer => return true,
            Some(c) => current = parents.get(c.index()).copied().flatten(),
            None => return false,
        }
    }
    true
}

/// The smallest symbol whose span holds `span` and that `counts` accepts by
/// span, the first of equal ones.
fn smallest_holding(
    symbols: &[Symbol],
    span: Span,
    counts: impl Fn(Span) -> bool,
) -> Option<DeclIdx> {
    symbols
        .iter()
        .enumerate()
        .filter(|(_, s)| s.span.encloses(span) && counts(s.span))
        .min_by_key(|&(i, s)| (s.span.end.saturating_sub(s.span.start), i))
        .map(|(i, _)| DeclIdx(i as u32))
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

#[cfg(test)]
mod tests {
    use super::*;
    use kndo_model::SymbolKind;

    fn symbols(spans: &[(u32, u32, Option<u32>)]) -> Vec<Symbol> {
        spans
            .iter()
            .map(|&(start, end, owner)| Symbol {
                name: SmolStr::new("s"),
                kind: SymbolKind::Function,
                visibility: kndo_model::Visibility::File,
                owner: owner.map(DeclIdx),
                owner_type: None,
                exported_as: None,
                additional_exports: Vec::new(),
                span: Span::new(start, end),
                name_span: Span::new(start, start),
                declared_type: None,
                params: Vec::new(),
                return_type: None,
                type_params: Vec::new(),
                init_ref: None,
                markers: Vec::new(),
                body_lines: 1,
                body_fingerprint: None,
                cyclomatic: 1,
                is_static: false,
            })
            .collect()
    }

    fn parents(nesting: &FileNesting) -> Vec<Option<u32>> {
        nesting.parents.iter().map(|p| p.map(|d| d.0)).collect()
    }

    #[test]
    fn a_symbol_is_nested_in_the_smallest_span_strictly_holding_it_else_its_owner() {
        let file = symbols(&[
            (0, 100, None),
            (10, 50, None),
            (20, 30, None),
            (60, 70, None),
            (10, 50, None),
            (200, 210, Some(0)),
        ]);

        let nesting = FileNesting::new(&file);

        assert!(!nesting.overlapping);
        assert_eq!(
            parents(&nesting),
            [None, Some(0), Some(1), Some(0), Some(0), Some(0)]
        );
        assert_eq!(nesting.children.first().map(Vec::len), Some(4));
    }

    #[test]
    fn the_innermost_symbol_is_the_smallest_holding_the_span_and_the_first_of_equal_ones() {
        let laminar = symbols(&[
            (0, 100, None),
            (10, 50, None),
            (20, 30, None),
            (60, 70, None),
            (10, 50, None),
            (25, 25, None),
            (200, 210, Some(0)),
            (205, 208, None),
        ]);
        let overlapping = symbols(&[(0, 20, None), (10, 30, None), (12, 14, None)]);

        for file in [laminar, overlapping] {
            let nesting = FileNesting::new(&file);
            for start in 0..215 {
                for end in start..(start + 60).min(215) {
                    let span = Span::new(start, end);
                    let scanned = smallest_holding(&file, span, |_| true);
                    assert_eq!(nesting.innermost(&file, span), scanned, "{span:?}");
                }
            }
        }
    }

    #[test]
    fn spans_that_overlap_without_holding_are_nested_by_a_scan() {
        let file = symbols(&[(0, 20, None), (10, 30, None), (12, 14, None)]);

        let nesting = FileNesting::new(&file);

        assert!(nesting.overlapping);
        assert_eq!(parents(&nesting), [None, None, Some(0)]);
    }

    #[test]
    fn an_owner_that_would_close_a_cycle_is_no_parent() {
        let file = symbols(&[(0, 100, Some(1)), (10, 20, None)]);

        let nesting = FileNesting::new(&file);

        assert_eq!(parents(&nesting), [None, Some(0)]);
    }
}
