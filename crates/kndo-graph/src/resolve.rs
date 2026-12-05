use crate::graph::{CodeGraph, GraphFile, ResolvedEdge};
use kndo_model::{
    AmbiguityReason, DeclIdx, FileIR, FileId, ImportResolution, ImportShape, ImportTiming,
    LivenessRule, ManifestIncomplete, ProjectPath, Receiver, RefIdx, Resolution, ResolutionStats,
    RulePack, SymbolId, TypeExpr, TypeExprKind, UnitId, UnitSpec, Visibility,
};
use kndo_syntax::{Language, ResolveContext};
use rayon::prelude::*;
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, Default)]
struct EcosystemRuntime {
    builtin_types: HashSet<SmolStr>,
    builtin_values: HashSet<SmolStr>,
    stdlib_modules: Vec<SmolStr>,
    stdlib_prefixes: Vec<SmolStr>,
    universal_members: HashSet<SmolStr>,
}

fn stdlib_prefix_matches(specifier: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return false;
    }
    if prefix.ends_with(['/', '.', ':', '\\']) {
        specifier.starts_with(prefix)
    } else {
        specifier == prefix
            || specifier
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with(['/', '.', ':', '\\']))
    }
}

impl EcosystemRuntime {
    fn is_stdlib(&self, specifier: &str) -> bool {
        if self
            .stdlib_prefixes
            .iter()
            .any(|p| stdlib_prefix_matches(specifier, p.as_str()))
        {
            return true;
        }
        self.stdlib_modules.iter().any(|m| {
            specifier == m.as_str()
                || specifier.strip_prefix(m.as_str()).is_some_and(|rest| {
                    rest.starts_with('/') || rest.starts_with('.') || rest.starts_with("::")
                })
        })
    }
}

/// Overlay of declarative `[runtime]` entries from active `RulePack` packs, keyed by ecosystem.
#[derive(Debug, Clone, Default)]
pub struct RuntimeOverlay {
    global: EcosystemRuntime,
    by_eco: HashMap<SmolStr, EcosystemRuntime>,
}

impl RuntimeOverlay {
    pub fn from_packs(packs: &[RulePack]) -> Self {
        let mut out = Self::default();
        for p in packs {
            let rt = &p.runtime;
            if rt.builtin_types.is_empty()
                && rt.builtin_values.is_empty()
                && rt.stdlib_modules.is_empty()
                && rt.stdlib_prefixes.is_empty()
                && rt.universal_members.is_empty()
            {
                continue;
            }
            let bucket = match &p.pack.ecosystem {
                Some(eco) => out.by_eco.entry(eco.clone()).or_default(),
                None => &mut out.global,
            };
            bucket
                .builtin_types
                .extend(rt.builtin_types.iter().cloned());
            bucket
                .builtin_values
                .extend(rt.builtin_values.iter().cloned());
            bucket
                .stdlib_modules
                .extend(rt.stdlib_modules.iter().cloned());
            bucket
                .stdlib_prefixes
                .extend(rt.stdlib_prefixes.iter().cloned());
            bucket
                .universal_members
                .extend(rt.universal_members.iter().cloned());
        }
        out
    }

    pub fn is_stdlib(&self, eco: Option<&str>, specifier: &str) -> bool {
        self.global.is_stdlib(specifier)
            || eco
                .and_then(|e| self.by_eco.get(e))
                .is_some_and(|b| b.is_stdlib(specifier))
    }

    pub fn is_builtin_type(&self, eco: Option<&str>, name: &str) -> bool {
        self.global.builtin_types.contains(name)
            || eco
                .and_then(|e| self.by_eco.get(e))
                .is_some_and(|b| b.builtin_types.contains(name))
    }

    pub fn is_builtin_value(&self, eco: Option<&str>, name: &str) -> bool {
        self.global.builtin_values.contains(name)
            || eco
                .and_then(|e| self.by_eco.get(e))
                .is_some_and(|b| b.builtin_values.contains(name))
    }

    pub fn is_builtin_type_or_value(&self, eco: Option<&str>, name: &str) -> bool {
        self.is_builtin_type(eco, name) || self.is_builtin_value(eco, name)
    }

    pub fn is_universal_member(&self, eco: Option<&str>, name: &str) -> bool {
        self.global.universal_members.contains(name)
            || eco
                .and_then(|e| self.by_eco.get(e))
                .is_some_and(|b| b.universal_members.contains(name))
    }
}

pub struct ExtractedFile {
    pub id: FileId,
    pub path: ProjectPath,
    pub lang_idx: usize,
    pub unit: Option<UnitId>,
    pub ir: FileIR,
    pub line_starts: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ResolvedType {
    Project(SmallVec<[SymbolId; 1]>),
    ModuleNamespace(SmallVec<[FileId; 1]>),
    External,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExportLookup {
    Project(SmallVec<[SymbolId; 1]>),
    External,
    NotFound,
}

/// Assemble extracted files & manifests into a fully resolved `CodeGraph`.
#[allow(clippy::too_many_arguments)]
pub fn assemble_and_resolve(
    extracted: Vec<ExtractedFile>,
    all_paths: &[ProjectPath],
    languages: &[Box<dyn Language>],
    units: Vec<UnitSpec>,
    path_aliases: &[kndo_model::PathAlias],
    manifest_incomplete: Vec<ManifestIncomplete>,
    launched_paths: &[ProjectPath],
    packs: &[RulePack],
) -> CodeGraph {
    let n = extracted.len();
    let mut path_to_file: BTreeMap<ProjectPath, FileId> = BTreeMap::new();
    let mut fast_path_to_file: HashMap<&str, FileId> = HashMap::with_capacity(n);
    let mut dir_to_files: HashMap<String, Vec<FileId>> = HashMap::new();
    let mut tree_to_files: HashMap<String, Vec<FileId>> = HashMap::new();
    let mut tree_ext_to_files: HashMap<(String, String), Vec<FileId>> = HashMap::new();
    let mut existing_dirs: HashSet<String> = HashSet::new();
    let existing_paths: HashSet<&ProjectPath> = all_paths.iter().collect();
    for ef in &extracted {
        path_to_file.insert(ef.path.clone(), ef.id);
        fast_path_to_file.insert(ef.path.as_str(), ef.id);
        let dir = ef.path.dir();
        let ext = ef.path.extension().map(|e| e.to_ascii_lowercase());
        dir_to_files.entry(dir.to_string()).or_default().push(ef.id);
        let mut cur = dir;
        while !cur.is_empty() {
            existing_dirs.insert(cur.to_string());
            tree_to_files
                .entry(cur.to_string())
                .or_default()
                .push(ef.id);
            if let Some(ref ext_str) = ext {
                tree_ext_to_files
                    .entry((cur.to_string(), ext_str.clone()))
                    .or_default()
                    .push(ef.id);
            }
            cur = cur.rsplit_once('/').map_or("", |(parent, _)| parent);
        }
        tree_to_files.entry(String::new()).or_default().push(ef.id);
        if let Some(ext_str) = ext {
            tree_ext_to_files
                .entry((String::new(), ext_str))
                .or_default()
                .push(ef.id);
        }
    }

    // --- Step 1: Resolve imports per file in parallel ---
    let file_lookup = |p: &ProjectPath| fast_path_to_file.get(p.as_str()).copied();
    let file_exists = |p: &ProjectPath| existing_paths.contains(p);
    let dir_files = |dir: &str| dir_to_files.get(dir).cloned().unwrap_or_default();
    let tree_files = |dir: &str| tree_to_files.get(dir).cloned().unwrap_or_default();
    let ext_tree_files = |dir: &str, ext: &str| {
        tree_ext_to_files
            .get(&(dir.to_string(), ext.to_ascii_lowercase()))
            .cloned()
            .unwrap_or_default()
    };
    let dir_exists = |dir: &str| existing_dirs.contains(dir);
    let ctx = ResolveContext::new(
        &file_lookup,
        &file_exists,
        &dir_files,
        &tree_files,
        &dir_exists,
        &units,
        path_aliases,
    )
    .with_files_with_ext(&ext_tree_files);

    let runtime_overlay = RuntimeOverlay::from_packs(packs);

    let mut import_resolutions: Vec<Vec<ImportResolution>> = extracted
        .par_iter()
        .map(|ef| {
            let lang = languages[ef.lang_idx].as_ref();
            let eco = lang.semantics().ecosystem;
            ef.ir
                .imports
                .iter()
                .map(|imp| {
                    let res = lang.resolve_import(&imp.specifier, &ef.path, &ctx);
                    match &res {
                        ImportResolution::ExternalPackage(pkg)
                            if runtime_overlay.is_stdlib(eco, &imp.specifier)
                                || runtime_overlay.is_stdlib(eco, pkg.as_str()) =>
                        {
                            ImportResolution::Stdlib
                        }
                        ImportResolution::Unresolved
                            if runtime_overlay.is_stdlib(eco, &imp.specifier) =>
                        {
                            ImportResolution::Stdlib
                        }
                        _ => res,
                    }
                })
                .collect()
        })
        .collect();

    // Index declared package namespaces across co-compiled files (e.g. when a file's `package`
    // header differs from its directory path) and resolve matching `ExternalPackage` imports to
    // project files cleanly.
    type CoCompiledNsKey = (Option<&'static str>, Vec<SmolStr>);
    let mut ns_files: HashMap<CoCompiledNsKey, SmallVec<[FileId; 1]>> = HashMap::new();
    for ef in &extracted {
        let sem = languages[ef.lang_idx].semantics();
        if sem.co_compiles_namespace && !ef.ir.namespace.is_empty() {
            ns_files
                .entry((sem.ecosystem, ef.ir.namespace.clone()))
                .or_default()
                .push(ef.id);
        }
    }
    if !ns_files.is_empty() {
        for (ef, res_list) in extracted.iter().zip(import_resolutions.iter_mut()) {
            let sem = languages[ef.lang_idx].semantics();
            if !sem.co_compiles_namespace {
                continue;
            }
            let Some(sep) = ef.unit.and_then(|u| units[u.index()].subpackage_separator) else {
                continue;
            };
            for (imp, res) in ef.ir.imports.iter().zip(res_list.iter_mut()) {
                if !matches!(res, ImportResolution::ExternalPackage(_)) {
                    continue;
                }
                let raw = imp.specifier.trim();
                let is_wild = raw.strip_suffix('*').is_some_and(|pre| pre.ends_with(sep));
                let clean = if is_wild {
                    &raw[..raw.len() - 1 - sep.len_utf8()]
                } else {
                    raw
                };
                let segs: Vec<SmolStr> = clean
                    .split(sep)
                    .filter(|s| !s.is_empty())
                    .map(SmolStr::new)
                    .collect();
                if segs.is_empty() {
                    continue;
                }
                let mut candidate_lens: SmallVec<[usize; 3]> = SmallVec::new();
                if is_wild {
                    candidate_lens.push(segs.len());
                } else {
                    if let Some(upper_idx) = segs
                        .iter()
                        .position(|s| s.chars().next().is_some_and(|c| c.is_ascii_uppercase()))
                        && upper_idx > 0
                    {
                        candidate_lens.push(upper_idx);
                    }
                    if segs.len() >= 2 && !candidate_lens.contains(&(segs.len() - 1)) {
                        candidate_lens.push(segs.len() - 1);
                    }
                    if !candidate_lens.contains(&segs.len()) {
                        candidate_lens.push(segs.len());
                    }
                }
                for len in candidate_lens {
                    let key = (sem.ecosystem, segs[..len].to_vec());
                    if let Some(fids) = ns_files.get(&key)
                        && !fids.is_empty()
                    {
                        *res = ImportResolution::Files(fids.clone());
                        break;
                    }
                }
            }
        }
    }

    let mut file_imports: Vec<Vec<(FileId, ImportTiming)>> = vec![Vec::new(); n];
    let mut file_imported_by: Vec<Vec<FileId>> = vec![Vec::new(); n];

    for (ef, res_list) in extracted.iter().zip(&import_resolutions) {
        for (imp, res) in ef.ir.imports.iter().zip(res_list) {
            if let ImportResolution::Files(targets) = res {
                for &t in targets {
                    if t != ef.id {
                        file_imports[ef.id.index()].push((t, imp.timing));
                        file_imported_by[t.index()].push(ef.id);
                    }
                }
            }
        }
    }
    for adj in &mut file_imports {
        adj.sort_by_key(|&(f, _)| f);
        adj.dedup();
    }
    for adj in &mut file_imported_by {
        adj.sort();
        adj.dedup();
    }

    // --- Step 2: Build O(1) namespace, export, and top-level symbol lookup tables ---
    let mut ns_symbols: HashMap<Vec<SmolStr>, HashMap<SmolStr, SmallVec<[SymbolId; 1]>>> =
        HashMap::new();
    let mut file_exports: Vec<HashMap<SmolStr, SmallVec<[SymbolId; 1]>>> = Vec::with_capacity(n);
    let mut file_member_exports: Vec<HashMap<SmolStr, SmallVec<[SymbolId; 1]>>> =
        Vec::with_capacity(n);
    let mut file_top_symbols: Vec<HashMap<SmolStr, SymbolId>> = Vec::with_capacity(n);
    let mut file_same_slot_siblings: Vec<HashMap<DeclIdx, SmallVec<[SymbolId; 2]>>> =
        Vec::with_capacity(n);
    let mut file_has_reexports: Vec<bool> = Vec::with_capacity(n);

    for ef in &extracted {
        let mut exports: HashMap<SmolStr, SmallVec<[SymbolId; 1]>> = HashMap::new();
        let mut member_exports: HashMap<SmolStr, SmallVec<[SymbolId; 1]>> = HashMap::new();
        let mut top_syms: HashMap<SmolStr, SymbolId> = HashMap::new();
        type SymbolSlotKey = (
            Option<DeclIdx>,
            Option<SmolStr>,
            kndo_model::SymbolKind,
            SmolStr,
        );
        let mut slot_groups: HashMap<SymbolSlotKey, SmallVec<[DeclIdx; 2]>> = HashMap::new();
        let has_ns = !ef.ir.namespace.is_empty();
        let ns_entry = if has_ns {
            Some(ns_symbols.entry(ef.ir.namespace.clone()).or_default())
        } else {
            None
        };
        let mut ns_map = ns_entry;
        for (i, sym) in ef.ir.symbols.iter().enumerate() {
            let decl_idx = DeclIdx(i as u32);
            let sid = SymbolId::new(ef.id, decl_idx);
            let owner_ty_name = sym.owner_type.as_ref().map(|t| t.name.clone());
            slot_groups
                .entry((sym.owner, owner_ty_name, sym.kind, sym.name.clone()))
                .or_default()
                .push(decl_idx);
            if sym.owner.is_none() && sym.owner_type.is_none() {
                top_syms.entry(sym.name.clone()).or_insert(sid);
                if sym.visibility >= Visibility::Namespace {
                    let export_name = sym.exported_as.as_ref().unwrap_or(&sym.name).clone();
                    exports.entry(export_name).or_default().push(sid);
                    for extra in &sym.additional_exports {
                        exports.entry(extra.clone()).or_default().push(sid);
                    }
                }
                if let Some(ref mut nmap) = ns_map {
                    nmap.entry(sym.name.clone()).or_default().push(sid);
                }
            } else if sym.visibility >= Visibility::Namespace || sym.kind.is_type_like() {
                member_exports
                    .entry(sym.name.clone())
                    .or_default()
                    .push(sid);
            }
        }
        let mut siblings: HashMap<DeclIdx, SmallVec<[SymbolId; 2]>> = HashMap::new();
        for decls in slot_groups.into_values() {
            if decls.len() > 1 {
                let sids: SmallVec<[SymbolId; 2]> =
                    decls.iter().map(|&d| SymbolId::new(ef.id, d)).collect();
                for &d in &decls {
                    siblings.insert(d, sids.clone());
                }
            }
        }
        let has_reexport = ef.ir.imports.iter().any(|imp| {
            matches!(
                imp.shape,
                ImportShape::Reexport(_) | ImportShape::ReexportAll
            )
        });
        file_exports.push(exports);
        file_member_exports.push(member_exports);
        file_top_symbols.push(top_syms);
        file_same_slot_siblings.push(siblings);
        file_has_reexports.push(has_reexport);
    }

    // Pre-index workspace unit entry files first, then compute per-unit external dependencies
    // so unit ordering never misclassifies a workspace crate declared later in `units` as external.
    let mut workspace_unit_entries: HashMap<SmolStr, SmallVec<[FileId; 2]>> = HashMap::new();
    for u in &units {
        let mut entry_fids: SmallVec<[FileId; 2]> = SmallVec::new();
        for ep in &u.entries {
            if let Some(&fid) = fast_path_to_file.get(ep.as_str())
                && !entry_fids.contains(&fid)
            {
                entry_fids.push(fid);
            }
        }
        if !entry_fids.is_empty() {
            workspace_unit_entries
                .entry(u.name.clone())
                .or_default()
                .extend(entry_fids.iter().copied());
            if let Some(mp) = &u.module_path
                && mp != &u.name
            {
                workspace_unit_entries
                    .entry(mp.clone())
                    .or_default()
                    .extend(entry_fids.iter().copied());
            }
        }
    }
    let mut unit_ext_deps: Vec<HashSet<SmolStr>> = Vec::with_capacity(units.len());
    for u in &units {
        let mut ext_names: HashSet<SmolStr> = HashSet::new();
        for dep in &u.dependencies {
            let is_ws_crate = workspace_unit_entries.contains_key(dep.name.as_str())
                || dep
                    .import_names
                    .iter()
                    .any(|a| workspace_unit_entries.contains_key(a.as_str()));
            if !is_ws_crate {
                ext_names.insert(dep.name.clone());
                for alias in &dep.import_names {
                    ext_names.insert(alias.clone());
                }
            }
        }
        unit_ext_deps.push(ext_names);
    }

    let file_value_of_targets: Vec<HashSet<RefIdx>> = extracted
        .iter()
        .map(|ef| {
            ef.ir
                .references
                .iter()
                .filter_map(|r| match r.receiver {
                    Receiver::ValueOf(pr) | Receiver::ElementOf(pr) => Some(pr),
                    _ => None,
                })
                .collect()
        })
        .collect();

    let mut resolver = Resolver {
        files: &extracted,
        languages,
        runtime_overlay: &runtime_overlay,
        import_resolutions: &import_resolutions,
        ns_symbols: &ns_symbols,
        file_exports: &file_exports,
        file_member_exports: &file_member_exports,
        file_top_symbols: &file_top_symbols,
        file_same_slot_siblings: &file_same_slot_siblings,
        file_has_reexports: &file_has_reexports,
        file_value_of_targets: &file_value_of_targets,
        workspace_unit_entries: &workspace_unit_entries,
        unit_ext_deps: &unit_ext_deps,
        type_members: HashMap::new(),
        type_member_index: HashMap::new(),
        resolved_owner: HashMap::new(),
        supertypes: HashMap::new(),
        subtypes: HashMap::new(),
        external_supertypes: HashMap::new(),
        external_extension_members: HashMap::new(),
        external_extension_by_name: HashMap::new(),
        implicit_members: HashMap::new(),
        inferred_local_types: HashMap::new(),
        inferred_ref_types: HashMap::new(),
        inferred_sym_types: HashMap::new(),
    };

    // --- Step 3: Wire member ownership, type hierarchy, and duck-type untyped locals ---
    resolver.build_type_tables();
    resolver.apply_callback_hints();
    resolver.infer_untyped_locals();

    // --- Step 4: Resolve every reference in parallel across files (per-thread memo + cycle-safe) ---
    let all_ref_resolutions: Vec<Vec<Resolution>> = extracted
        .par_iter()
        .map_init(ResolveScratch::default, |scratch, ef| {
            let mut refs_out = Vec::with_capacity(ef.ir.references.len());
            for r_idx in 0..ef.ir.references.len() {
                let rid = RefIdx(r_idx as u32);
                refs_out.push(resolver.resolve_ref(ef.id, rid, scratch));
            }
            refs_out
        })
        .collect();

    let mut stats = ResolutionStats::default();
    let mut outgoing_refs: HashMap<SymbolId, Vec<ResolvedEdge>> = HashMap::new();
    let mut incoming_refs: HashMap<SymbolId, Vec<ResolvedEdge>> = HashMap::new();

    for (ef, refs_out) in extracted.iter().zip(&all_ref_resolutions) {
        let track_stats = !ef.ir.role.is_generated();
        if track_stats {
            stats.locals_discarded += ef.ir.locals_discarded as u64;
            stats.unread_spans += ef.ir.unread.len() as u64;
        }
        for (r_idx, res) in refs_out.iter().enumerate() {
            let rid = RefIdx(r_idx as u32);
            match res {
                Resolution::Project(targets) => {
                    if track_stats {
                        stats.resolved_project += 1;
                    }
                    let r = &ef.ir.references[r_idx];
                    let from_symbol = r.enclosing.map(|d| SymbolId::new(ef.id, d));
                    for &to_symbol in targets {
                        // Do not record a self-reference to the exact same declaration as keeping it alive.
                        if from_symbol == Some(to_symbol) {
                            continue;
                        }
                        let edge = ResolvedEdge {
                            from_file: ef.id,
                            from_symbol,
                            ref_index: rid,
                            to_symbol,
                            span: r.span,
                        };
                        if let Some(fs) = from_symbol {
                            outgoing_refs.entry(fs).or_default().push(edge.clone());
                        }
                        incoming_refs.entry(to_symbol).or_default().push(edge);
                    }
                }
                Resolution::External => {
                    if track_stats {
                        stats.resolved_external += 1;
                    }
                }
                Resolution::Ambiguous { .. } => {
                    if track_stats {
                        stats.ambiguous += 1;
                    }
                }
            }
        }
    }

    let type_members = resolver.type_members;
    let resolved_owner = resolver.resolved_owner;
    let supertypes = resolver.supertypes;
    let subtypes = resolver.subtypes;
    let external_supertypes = resolver.external_supertypes;

    let launched_files: Vec<FileId> = launched_paths
        .iter()
        .filter_map(|p| path_to_file.get(p).copied())
        .collect();

    let language_rules: Vec<LivenessRule> =
        languages.iter().flat_map(|l| l.built_in_rules()).collect();

    let files: Vec<GraphFile> = extracted
        .into_iter()
        .zip(import_resolutions)
        .zip(all_ref_resolutions)
        .map(|((ef, imp_res), ref_res)| {
            let semantics = languages[ef.lang_idx].semantics();
            GraphFile {
                id: ef.id,
                path: ef.path,
                unit: ef.unit,
                ir: ef.ir,
                import_resolutions: imp_res,
                ref_resolutions: ref_res,
                semantics,
                line_starts: ef.line_starts,
            }
        })
        .collect();

    CodeGraph {
        files,
        path_to_file,
        project_files: all_paths.to_vec(),
        units,
        manifest_incomplete,
        launched_files,
        outgoing_refs,
        incoming_refs,
        file_imports,
        file_imported_by,
        type_members,
        resolved_owner,
        supertypes,
        subtypes,
        external_supertypes,
        language_rules,
        stats,
        cache_stats: crate::cache::CacheStats::default(),
    }
}

type ExternalExtensionKey = (usize, Option<SmolStr>, SmolStr);
type ExternalExtensionMap =
    HashMap<ExternalExtensionKey, HashMap<SmolStr, SmallVec<[SymbolId; 1]>>>;
type TypeParamSubst = HashMap<SmolStr, (TypeExpr, FileId)>;
type ResolvedHintEntry = ((FileId, u32), SmallVec<[SymbolId; 1]>);

struct Resolver<'a> {
    files: &'a [ExtractedFile],
    languages: &'a [Box<dyn Language>],
    runtime_overlay: &'a RuntimeOverlay,
    import_resolutions: &'a [Vec<ImportResolution>],
    ns_symbols: &'a HashMap<Vec<SmolStr>, HashMap<SmolStr, SmallVec<[SymbolId; 1]>>>,
    file_exports: &'a [HashMap<SmolStr, SmallVec<[SymbolId; 1]>>],
    file_member_exports: &'a [HashMap<SmolStr, SmallVec<[SymbolId; 1]>>],
    file_top_symbols: &'a [HashMap<SmolStr, SymbolId>],
    file_same_slot_siblings: &'a [HashMap<DeclIdx, SmallVec<[SymbolId; 2]>>],
    file_has_reexports: &'a [bool],
    file_value_of_targets: &'a [HashSet<RefIdx>],
    workspace_unit_entries: &'a HashMap<SmolStr, SmallVec<[FileId; 2]>>,
    unit_ext_deps: &'a [HashSet<SmolStr>],
    type_members: HashMap<SymbolId, Vec<SymbolId>>,
    type_member_index: HashMap<SymbolId, HashMap<SmolStr, SmallVec<[SymbolId; 1]>>>,
    resolved_owner: HashMap<SymbolId, SymbolId>,
    supertypes: HashMap<SymbolId, Vec<SymbolId>>,
    subtypes: HashMap<SymbolId, Vec<SymbolId>>,
    external_supertypes: HashMap<SymbolId, Vec<SmolStr>>,
    external_extension_members: ExternalExtensionMap,
    external_extension_by_name: HashMap<(usize, SmolStr), SmallVec<[SymbolId; 1]>>,
    implicit_members: HashMap<(usize, SmolStr), SmallVec<[SymbolId; 2]>>,
    inferred_local_types: HashMap<(FileId, u32), SmallVec<[SymbolId; 1]>>,
    inferred_ref_types: HashMap<(FileId, RefIdx), SymbolId>,
    inferred_sym_types: HashMap<SymbolId, SymbolId>,
}

/// Per-thread memoization & cycle-guard scratchpad used during parallel Step 4 resolution.
#[derive(Default)]
struct ResolveScratch {
    ref_cache: HashMap<(FileId, RefIdx), Resolution>,
    in_progress_refs: HashSet<(FileId, RefIdx)>,
    in_progress_types: HashSet<SymbolId>,
}

impl<'a> Resolver<'a> {
    #[inline]
    fn is_builtin_type(&self, lang: &dyn Language, name: &str) -> bool {
        lang.is_builtin_type(name)
            || self
                .runtime_overlay
                .is_builtin_type(lang.semantics().ecosystem, name)
    }

    #[inline]
    fn is_builtin_value(&self, lang: &dyn Language, name: &str) -> bool {
        lang.is_builtin_value(name)
            || self
                .runtime_overlay
                .is_builtin_value(lang.semantics().ecosystem, name)
    }

    #[inline]
    fn is_universal_member(&self, lang: &dyn Language, name: &str) -> bool {
        lang.is_universal_member(name)
            || self
                .runtime_overlay
                .is_universal_member(lang.semantics().ecosystem, name)
    }

    fn build_type_tables(&mut self) {
        // 1. In-body members (`owner: Some(decl_idx)`) and out-of-body methods/nested types (`owner_type: Some(ty)`).
        //    Attach type-like members first so methods on extension-nested types find their owner type.
        for attach_types in [true, false] {
            for ef in self.files {
                for (i, sym) in ef.ir.symbols.iter().enumerate() {
                    if sym.kind.is_type_like() != attach_types {
                        continue;
                    }
                    let sid = SymbolId::new(ef.id, DeclIdx(i as u32));
                    if sym.kind == kndo_model::SymbolKind::EnumVariant
                        || (sym.is_static && (sym.owner.is_some() || sym.owner_type.is_some()))
                    {
                        self.implicit_members
                            .entry((ef.lang_idx, sym.name.clone()))
                            .or_default()
                            .push(sid);
                    }
                    let owner_is_module = sym.owner.is_some_and(|od| {
                        ef.ir.symbols[od.index()].kind == kndo_model::SymbolKind::Module
                    });
                    let prefer_owner_type =
                        sym.owner_type.is_some() && (sym.owner.is_none() || owner_is_module);
                    let mut attached_via_owner_type = false;
                    if prefer_owner_type && let Some(owner_ty) = &sym.owner_type {
                        let cross_ext = self.languages[ef.lang_idx]
                            .semantics()
                            .cross_import_extensions;
                        match self.resolve_type_expr(ef.id, owner_ty) {
                            ResolvedType::Project(owners) => {
                                for owner_id in owners {
                                    if !cross_ext
                                        && self.files[owner_id.file.index()].ir.namespace
                                            != ef.ir.namespace
                                    {
                                        continue;
                                    }
                                    self.type_members.entry(owner_id).or_default().push(sid);
                                    self.type_member_index
                                        .entry(owner_id)
                                        .or_default()
                                        .entry(sym.name.clone())
                                        .or_default()
                                        .push(sid);
                                    self.resolved_owner.entry(sid).or_insert(owner_id);
                                    attached_via_owner_type = true;
                                }
                            }
                            ResolvedType::External | ResolvedType::Unknown if cross_ext => {
                                self.external_extension_members
                                    .entry((
                                        ef.lang_idx,
                                        owner_ty.qualifier.clone(),
                                        owner_ty.name.clone(),
                                    ))
                                    .or_default()
                                    .entry(sym.name.clone())
                                    .or_default()
                                    .push(sid);
                                self.external_extension_by_name
                                    .entry((ef.lang_idx, sym.name.clone()))
                                    .or_default()
                                    .push(sid);
                                attached_via_owner_type = true;
                            }
                            ResolvedType::External
                            | ResolvedType::Unknown
                            | ResolvedType::ModuleNamespace(_) => {}
                        }
                    }
                    if !attached_via_owner_type && let Some(owner_decl) = sym.owner {
                        let owner_id = SymbolId::new(ef.id, owner_decl);
                        self.type_members.entry(owner_id).or_default().push(sid);
                        self.type_member_index
                            .entry(owner_id)
                            .or_default()
                            .entry(sym.name.clone())
                            .or_default()
                            .push(sid);
                        self.resolved_owner.entry(sid).or_insert(owner_id);
                    }
                }
            }
        }

        // 2. Type relations (`extends`, `implements`, `embeds`).
        //    When a relation originates from an out-of-body method (e.g. cross-file
        //    `impl Trait for Type`), lift it onto the resolved owner type if it is a project
        //    type, or keep it on the method itself for implementations on external/builtin types.
        let mut type_embeds: HashMap<SymbolId, Vec<SymbolId>> = HashMap::new();
        for ef in self.files {
            for rel in &ef.ir.relations {
                let raw_from = SymbolId::new(ef.id, rel.from);
                let from_id =
                    if ef.ir.symbols[rel.from.index()].kind == kndo_model::SymbolKind::Method {
                        self.resolved_owner
                            .get(&raw_from)
                            .copied()
                            .unwrap_or(raw_from)
                    } else {
                        raw_from
                    };
                let is_embed = rel.kind == kndo_model::RelationKind::Embeds;
                match self.resolve_type_expr(ef.id, &rel.target) {
                    ResolvedType::Project(targets) => {
                        for target_id in targets {
                            if target_id != from_id {
                                let sups = self.supertypes.entry(from_id).or_default();
                                if !sups.contains(&target_id) {
                                    sups.push(target_id);
                                }
                                let subs = self.subtypes.entry(target_id).or_default();
                                if !subs.contains(&from_id) {
                                    subs.push(from_id);
                                }
                                if is_embed {
                                    let embs = type_embeds.entry(from_id).or_default();
                                    if !embs.contains(&target_id) {
                                        embs.push(target_id);
                                    }
                                }
                            }
                        }
                    }
                    ResolvedType::ModuleNamespace(files) => {
                        let mut default_targets = SmallVec::<[SymbolId; 2]>::new();
                        for f in files {
                            if let ExportLookup::Project(defs) =
                                self.resolve_export_outcome(f, "default")
                            {
                                default_targets.extend(defs);
                            }
                        }
                        if !default_targets.is_empty() {
                            for target_id in default_targets {
                                if target_id != from_id {
                                    let sups = self.supertypes.entry(from_id).or_default();
                                    if !sups.contains(&target_id) {
                                        sups.push(target_id);
                                    }
                                    let subs = self.subtypes.entry(target_id).or_default();
                                    if !subs.contains(&from_id) {
                                        subs.push(from_id);
                                    }
                                    if is_embed {
                                        let embs = type_embeds.entry(from_id).or_default();
                                        if !embs.contains(&target_id) {
                                            embs.push(target_id);
                                        }
                                    }
                                }
                            }
                        } else {
                            let base_name = match &rel.target.qualifier {
                                Some(q) => SmolStr::new(format!("{q}.{}", rel.target.name)),
                                None => rel.target.name.clone(),
                            };
                            let ext = self.external_supertypes.entry(from_id).or_default();
                            if !ext.contains(&base_name) {
                                ext.push(base_name);
                            }
                        }
                    }
                    ResolvedType::External | ResolvedType::Unknown => {
                        let base_name = match &rel.target.qualifier {
                            Some(q) => SmolStr::new(format!("{q}.{}", rel.target.name)),
                            None => rel.target.name.clone(),
                        };
                        let ext = self.external_supertypes.entry(from_id).or_default();
                        if !ext.contains(&base_name) {
                            ext.push(base_name);
                        }
                    }
                }
            }
        }

        // 3. Structural interface satisfaction (e.g. Go): any concrete type whose method set
        //    covers all methods of a non-empty interface in the same language is wired as a subtype
        //    so its implementing methods are recognized as witnesses.
        //    Traverses `RelationKind::Embeds` edges transitively with a cycle guard.
        let mut interfaces: Vec<(usize, SymbolId, Vec<SmolStr>)> = Vec::new();
        let mut concrete_methods: Vec<(usize, SymbolId, HashSet<SmolStr>)> = Vec::new();

        for ef in self.files {
            let lang = self.languages[ef.lang_idx].as_ref();
            if !lang.semantics().structural_interfaces {
                continue;
            }
            for (i, sym) in ef.ir.symbols.iter().enumerate() {
                let sid = SymbolId::new(ef.id, DeclIdx(i as u32));
                if sym.kind == kndo_model::SymbolKind::Interface {
                    let reqs: Vec<SmolStr> = self
                        .collect_methods_with_embeds(sid, &type_embeds, false)
                        .into_iter()
                        .collect();
                    if !reqs.is_empty() {
                        interfaces.push((ef.lang_idx, sid, reqs));
                    }
                } else if sym.kind == kndo_model::SymbolKind::Type {
                    let methods = self.collect_methods_with_embeds(sid, &type_embeds, true);
                    if !methods.is_empty() {
                        concrete_methods.push((ef.lang_idx, sid, methods));
                    }
                }
            }
        }

        for (c_lang, cid, c_methods) in &concrete_methods {
            for (i_lang, iid, reqs) in &interfaces {
                if c_lang == i_lang && cid != iid && reqs.iter().all(|req| c_methods.contains(req))
                {
                    self.supertypes.entry(*cid).or_default().push(*iid);
                    self.subtypes.entry(*iid).or_default().push(*cid);
                }
            }
        }
    }

    fn collect_methods_with_embeds(
        &self,
        root_sid: SymbolId,
        type_embeds: &HashMap<SymbolId, Vec<SymbolId>>,
        methods_only: bool,
    ) -> HashSet<SmolStr> {
        let mut out = HashSet::new();
        let mut visited = HashSet::new();
        let mut stack = vec![root_sid];
        while let Some(sid) = stack.pop() {
            if !visited.insert(sid) {
                continue;
            }
            if let Some(ms) = self.type_members.get(&sid) {
                for &m in ms {
                    let sym = &self.files[m.file.index()].ir.symbols[m.index.index()];
                    if !methods_only || sym.kind == kndo_model::SymbolKind::Method {
                        out.insert(sym.name.clone());
                    }
                }
            }
            if let Some(embedded) = type_embeds.get(&sid) {
                stack.extend(embedded.iter().copied());
            }
        }
        out
    }

    /// Evaluate `FileIR::callback_hints` (contextual parameter types for untyped callbacks/closures)
    /// before general duck-type inference runs.
    fn apply_callback_hints(&mut self) {
        let mut scratch = ResolveScratch::default();
        let mut resolved_hints: Vec<ResolvedHintEntry> = Vec::new();
        for ef in self.files {
            if ef.ir.callback_hints.is_empty() {
                continue;
            }
            let mut ref_by_span: HashMap<kndo_model::Span, RefIdx> = HashMap::new();
            for (idx, r) in ef.ir.references.iter().enumerate() {
                ref_by_span.entry(r.span).or_insert(RefIdx(idx as u32));
            }
            for hint in &ef.ir.callback_hints {
                let param_tids = match &hint.source {
                    kndo_model::CallbackHintSource::TypeMember {
                        container_type,
                        member_path,
                    } => self.resolve_type_member_callback_param(
                        ef.id,
                        container_type,
                        member_path,
                        hint.param_index,
                    ),
                    kndo_model::CallbackHintSource::CallArg {
                        ref_span,
                        arg_index,
                    } => {
                        let Some(&ridx) = ref_by_span.get(ref_span) else {
                            continue;
                        };
                        self.resolve_call_arg_callback_param(
                            ef.id,
                            ridx,
                            *arg_index,
                            hint.param_index,
                            &mut scratch,
                        )
                    }
                };
                if !param_tids.is_empty() {
                    resolved_hints.push(((ef.id, hint.local_id), param_tids));
                }
            }
        }
        for (k, tids) in resolved_hints {
            self.inferred_local_types.insert(k, tids);
        }
    }

    fn substitute_type_expr(
        ty: &TypeExpr,
        ty_file: FileId,
        subst: &TypeParamSubst,
    ) -> (TypeExpr, FileId) {
        if ty.qualifier.is_none()
            && let Some((bound_ty, bound_file)) = subst.get(&ty.name)
        {
            return (bound_ty.clone(), *bound_file);
        }
        (ty.clone(), ty_file)
    }

    fn build_type_param_subst(
        &self,
        target_sid: SymbolId,
        args: &[TypeExpr],
        arg_file: FileId,
        outer_subst: &TypeParamSubst,
    ) -> TypeParamSubst {
        let target_sym = &self.files[target_sid.file.index()].ir.symbols[target_sid.index.index()];
        let mut next = HashMap::new();
        for (tp, arg) in target_sym.type_params.iter().zip(args) {
            next.insert(
                tp.clone(),
                Self::substitute_type_expr(arg, arg_file, outer_subst),
            );
        }
        next
    }

    fn extract_callback_param_from_type(
        &self,
        ty: &TypeExpr,
        ty_file: FileId,
        param_index: u16,
        subst: &TypeParamSubst,
        depth: u8,
    ) -> SmallVec<[SymbolId; 1]> {
        if depth > 8 || ty.is_unknown() {
            return SmallVec::new();
        }
        if ty.qualifier.is_none()
            && let Some((bound_ty, bound_file)) = subst.get(&ty.name)
        {
            return self.extract_callback_param_from_type(
                bound_ty,
                *bound_file,
                param_index,
                &HashMap::new(),
                depth + 1,
            );
        }
        if ty.kind == TypeExprKind::Function {
            let p_idx = param_index as usize;
            let p_opt = if ty.args.len() >= 2 && ty.args[0].kind == TypeExprKind::Tuple {
                ty.args[0].args.get(p_idx)
            } else {
                ty.args.get(p_idx)
            };
            if let Some(p_ty) = p_opt {
                let (sub_ty, sub_file) = Self::substitute_type_expr(p_ty, ty_file, subst);
                if sub_ty.kind == TypeExprKind::Intersection {
                    let mut all = SmallVec::new();
                    for m in &sub_ty.args {
                        let (sm, sf) = Self::substitute_type_expr(m, sub_file, subst);
                        if let ResolvedType::Project(tids) = self.resolve_type_expr(sf, &sm) {
                            all.extend(tids);
                        }
                    }
                    all.sort();
                    all.dedup();
                    return all;
                }
                if let ResolvedType::Project(tids) = self.resolve_type_expr(sub_file, &sub_ty) {
                    return tids;
                }
            }
            return SmallVec::new();
        }
        if ty.kind == TypeExprKind::Intersection {
            let mut combined = SmallVec::new();
            for member in &ty.args {
                combined.extend(self.extract_callback_param_from_type(
                    member,
                    ty_file,
                    param_index,
                    subst,
                    depth + 1,
                ));
            }
            combined.sort();
            combined.dedup();
            return combined;
        }
        if let ResolvedType::Project(targets) = self.resolve_type_expr(ty_file, ty) {
            for target_sid in targets {
                let target_sym =
                    &self.files[target_sid.file.index()].ir.symbols[target_sid.index.index()];
                if target_sym.kind == kndo_model::SymbolKind::Type
                    && let Some(rhs) = &target_sym.declared_type
                {
                    let next_subst =
                        self.build_type_param_subst(target_sid, &ty.args, ty_file, subst);
                    let hits = self.extract_callback_param_from_type(
                        rhs,
                        target_sid.file,
                        param_index,
                        &next_subst,
                        depth + 1,
                    );
                    if !hits.is_empty() {
                        return hits;
                    }
                }
            }
        }
        SmallVec::new()
    }

    fn resolve_type_member_callback_param(
        &self,
        file_id: FileId,
        container_type: &TypeExpr,
        member_path: &[SmolStr],
        param_index: u16,
    ) -> SmallVec<[SymbolId; 1]> {
        if member_path.is_empty() {
            return self.extract_callback_param_from_type(
                container_type,
                file_id,
                param_index,
                &HashMap::new(),
                0,
            );
        }
        let ResolvedType::Project(cids) = self.resolve_type_expr(file_id, container_type) else {
            return SmallVec::new();
        };
        let empty_subst = HashMap::new();
        let mut cur_types: Vec<(SymbolId, TypeParamSubst)> = cids
            .into_iter()
            .map(|cid| {
                let subst =
                    self.build_type_param_subst(cid, &container_type.args, file_id, &empty_subst);
                (cid, subst)
            })
            .collect();

        for (step_idx, seg) in member_path.iter().enumerate() {
            let is_last = step_idx + 1 == member_path.len();
            let mut next_types: Vec<(SymbolId, TypeParamSubst)> = Vec::new();
            for (cid, subst) in &cur_types {
                let member_sids = self.lookup_member_on_type(*cid, seg.as_str(), None, None);
                for msid in member_sids {
                    let msym = &self.files[msid.file.index()].ir.symbols[msid.index.index()];
                    if is_last {
                        if msym.kind.is_callable()
                            && msym.declared_type.is_none()
                            && let Some(param) = msym.params.get(param_index as usize)
                            && let Some(pty) = &param.ty
                        {
                            let (sub_ty, sub_file) =
                                Self::substitute_type_expr(pty, msid.file, subst);
                            if let ResolvedType::Project(tids) =
                                self.resolve_type_expr(sub_file, &sub_ty)
                            {
                                return tids;
                            }
                        }
                        if let Some(dt) = &msym.declared_type {
                            let hits = self.extract_callback_param_from_type(
                                dt,
                                msid.file,
                                param_index,
                                subst,
                                0,
                            );
                            if !hits.is_empty() {
                                return hits;
                            }
                        }
                    } else {
                        if self.type_members.get(&msid).is_some_and(|v| !v.is_empty()) {
                            next_types.push((msid, subst.clone()));
                        }
                        if let Some(dt) = &msym.declared_type {
                            let (sub_ty, sub_file) =
                                Self::substitute_type_expr(dt, msid.file, subst);
                            if let ResolvedType::Project(ncids) =
                                self.resolve_type_expr(sub_file, &sub_ty)
                            {
                                for ncid in ncids {
                                    let nsubst = self.build_type_param_subst(
                                        ncid,
                                        &sub_ty.args,
                                        sub_file,
                                        subst,
                                    );
                                    next_types.push((ncid, nsubst));
                                }
                            }
                        }
                    }
                }
            }
            if is_last || next_types.is_empty() {
                break;
            }
            cur_types = next_types;
        }
        SmallVec::new()
    }

    fn resolve_call_arg_callback_param(
        &self,
        file_id: FileId,
        ref_idx: RefIdx,
        arg_index: u16,
        param_index: u16,
        scratch: &mut ResolveScratch,
    ) -> SmallVec<[SymbolId; 1]> {
        let Resolution::Project(callees) = self.resolve_ref(file_id, ref_idx, scratch) else {
            return SmallVec::new();
        };
        let empty_subst = HashMap::new();
        for callee_sid in callees {
            let callee_sym =
                &self.files[callee_sid.file.index()].ir.symbols[callee_sid.index.index()];
            if let Some(param) = callee_sym.params.get(arg_index as usize)
                && let Some(pty) = &param.ty
            {
                let hits = self.extract_callback_param_from_type(
                    pty,
                    callee_sid.file,
                    param_index,
                    &empty_subst,
                    0,
                );
                if !hits.is_empty() {
                    return hits;
                }
            } else if callee_sym.params.is_empty()
                && let Some(dt) = &callee_sym.declared_type
            {
                // Variable/field whose declared_type is a function type (`const f: (cb: ...) => void`).
                let arg_ty =
                    self.unwrap_function_arg_type(dt, callee_sid.file, arg_index, &empty_subst, 0);
                if let Some((pty, pfile, psubst)) = arg_ty {
                    let hits =
                        self.extract_callback_param_from_type(&pty, pfile, param_index, &psubst, 0);
                    if !hits.is_empty() {
                        return hits;
                    }
                }
            }
        }
        SmallVec::new()
    }

    fn unwrap_function_arg_type(
        &self,
        ty: &TypeExpr,
        ty_file: FileId,
        arg_index: u16,
        subst: &TypeParamSubst,
        depth: u8,
    ) -> Option<(TypeExpr, FileId, TypeParamSubst)> {
        if depth > 8 || ty.is_unknown() {
            return None;
        }
        if ty.kind == TypeExprKind::Function {
            let idx = arg_index as usize;
            let p = if ty.args.len() >= 2 && ty.args[0].kind == TypeExprKind::Tuple {
                ty.args[0].args.get(idx)?
            } else {
                ty.args.get(idx)?
            };
            let (sp, sf) = Self::substitute_type_expr(p, ty_file, subst);
            return Some((sp, sf, subst.clone()));
        }
        if let ResolvedType::Project(targets) = self.resolve_type_expr(ty_file, ty) {
            for target_sid in targets {
                let target_sym =
                    &self.files[target_sid.file.index()].ir.symbols[target_sid.index.index()];
                if target_sym.kind == kndo_model::SymbolKind::Type
                    && let Some(rhs) = &target_sym.declared_type
                {
                    let next_subst =
                        self.build_type_param_subst(target_sid, &ty.args, ty_file, subst);
                    if let Some(res) = self.unwrap_function_arg_type(
                        rhs,
                        target_sid.file,
                        arg_index,
                        &next_subst,
                        depth + 1,
                    ) {
                        return Some(res);
                    }
                }
            }
        }
        None
    }

    /// Structural duck-typing for untyped local variables/parameters (`Receiver::UntypedLocal`):
    /// groups every member accessed on the same `(file_id, local_id)` and intersects the project
    /// types declaring those members. Infers a type ONLY when the intersection yields a unique
    /// declaring type (zero fuzzy guessing when multiple distinct types share a generic method name).
    fn infer_untyped_locals(&mut self) {
        // 1. Index `(lang_idx, member_name) -> declaring type SymbolIds`.
        let mut member_to_types: HashMap<(usize, SmolStr), Vec<SymbolId>> = HashMap::new();
        for (&tid, members) in &self.type_member_index {
            let lang_idx = self.files[tid.file.index()].lang_idx;
            for member_name in members.keys() {
                member_to_types
                    .entry((lang_idx, member_name.clone()))
                    .or_default()
                    .push(tid);
            }
        }
        for v in member_to_types.values_mut() {
            v.sort();
            v.dedup();
        }

        // 2. Collect unique member names accessed on each `(file_id, local_id)`.
        let mut local_members: HashMap<(FileId, u32), Vec<SmolStr>> = HashMap::new();
        for ef in self.files {
            for r in &ef.ir.references {
                if let Receiver::UntypedLocal(local_id) = r.receiver
                    && !self.inferred_local_types.contains_key(&(ef.id, local_id))
                {
                    let list = local_members.entry((ef.id, local_id)).or_default();
                    if !list.contains(&r.name) {
                        list.push(r.name.clone());
                    }
                }
            }
        }

        // 3. Intersect candidate types per local (including inherited members via `lookup_direct_member`
        //    and `supertypes` so a subtype like `Flask` calling both `Flask` and `Scaffold` methods matches!).
        for ((file_id, local_id), names) in local_members {
            let lang_idx = self.files[file_id.index()].lang_idx;
            if names.is_empty() {
                continue;
            }
            // Start with the smallest declaring-type bucket (plus all its subtypes!).
            let mut best_seed: Option<&Vec<SymbolId>> = None;
            for m in &names {
                if let Some(types) = member_to_types.get(&(lang_idx, m.clone()))
                    && best_seed.is_none_or(|b| types.len() < b.len())
                {
                    best_seed = Some(types);
                }
            }
            let Some(seed_declaring) = best_seed else {
                continue;
            };

            // For a single member access, require a unique root declarer (collapsing inheritance
            // chains so a trait + its implementors collapse to the trait) and a non-trivial
            // identifier length (`>= 4`) to avoid matching generic names like `id`, `get`, `ok`.
            if names.len() == 1 {
                if names[0].len() >= 4 {
                    if seed_declaring.len() == 1 {
                        self.inferred_local_types
                            .insert((file_id, local_id), smallvec::smallvec![seed_declaring[0]]);
                    } else if seed_declaring.len() > 1 {
                        let cand_set: HashSet<SymbolId> = seed_declaring.iter().copied().collect();
                        let roots: Vec<SymbolId> = seed_declaring
                            .iter()
                            .copied()
                            .filter(|&cid| !self.has_ancestor_in_set(cid, &cand_set))
                            .collect();
                        if roots.len() == 1 {
                            self.inferred_local_types
                                .insert((file_id, local_id), smallvec::smallvec![roots[0]]);
                        }
                    }
                }
                continue;
            }

            // Expand seed declarers to include their subtypes (so a class inheriting some members
            // and declaring others is found), then keep only candidates supporting ALL accessed members.
            let mut candidates: Vec<SymbolId> = Vec::new();
            let mut seen_cand: HashSet<SymbolId> = HashSet::new();
            let mut queue: Vec<SymbolId> = seed_declaring.clone();
            while let Some(tid) = queue.pop() {
                if !seen_cand.insert(tid) {
                    continue;
                }
                if names.iter().all(|m| {
                    !self
                        .lookup_member_on_type(tid, m.as_str(), None, None)
                        .is_empty()
                }) {
                    candidates.push(tid);
                }
                if let Some(subs) = self.subtypes.get(&tid) {
                    queue.extend(subs.iter().copied());
                }
            }
            if candidates.is_empty() && names.len() >= 3 {
                let mut best_score = 0usize;
                let mut best_types: Vec<SymbolId> = Vec::new();
                let mut seen_cand2: HashSet<SymbolId> = HashSet::new();
                let mut queue2: Vec<SymbolId> = Vec::new();
                for m in &names {
                    if let Some(ts) = member_to_types.get(&(lang_idx, m.clone())) {
                        queue2.extend(ts.iter().copied());
                    }
                }
                while let Some(tid) = queue2.pop() {
                    if !seen_cand2.insert(tid) {
                        continue;
                    }
                    let matched = names
                        .iter()
                        .filter(|m| {
                            !self
                                .lookup_member_on_type(tid, m.as_str(), None, None)
                                .is_empty()
                        })
                        .count();
                    if matched >= 2 && matched * 2 > names.len() {
                        if matched > best_score {
                            best_score = matched;
                            best_types.clear();
                            best_types.push(tid);
                        } else if matched == best_score {
                            best_types.push(tid);
                        }
                    }
                    if let Some(subs) = self.subtypes.get(&tid) {
                        queue2.extend(subs.iter().copied());
                    }
                }
                candidates = best_types;
            }
            if candidates.is_empty() {
                // External-supertype fallback (e.g. `res.cookie(...); res.end();` where `res`
                // extends external `http.ServerResponse`): if a unique project type with an
                // external supertype matches all project-defined non-trivial members (`len >= 4`),
                // infer it so both project and external-supertype calls resolve cleanly.
                let mut ext_cands: Vec<SymbolId> = Vec::new();
                let mut seen_ext: HashSet<SymbolId> = HashSet::new();
                let mut q_ext: Vec<SymbolId> = Vec::new();
                for m in &names {
                    if m.len() >= 4
                        && let Some(ts) = member_to_types.get(&(lang_idx, m.clone()))
                    {
                        q_ext.extend(ts.iter().copied());
                    }
                }
                while let Some(tid) = q_ext.pop() {
                    if !seen_ext.insert(tid) {
                        continue;
                    }
                    if self.has_external_supertype(tid)
                        && names.iter().any(|m| {
                            m.len() >= 4
                                && !self
                                    .lookup_member_on_type(tid, m.as_str(), None, None)
                                    .is_empty()
                        })
                    {
                        ext_cands.push(tid);
                    }
                    if let Some(subs) = self.subtypes.get(&tid) {
                        q_ext.extend(subs.iter().copied());
                    }
                }
                if !ext_cands.is_empty() {
                    ext_cands.sort();
                    ext_cands.dedup();
                    let eset: HashSet<SymbolId> = ext_cands.iter().copied().collect();
                    let eroots: Vec<SymbolId> = ext_cands
                        .into_iter()
                        .filter(|&cid| !self.has_ancestor_in_set(cid, &eset))
                        .collect();
                    if eroots.len() == 1 {
                        candidates = eroots;
                    }
                }
            }
            if candidates.is_empty() {
                continue;
            }
            candidates.sort();
            candidates.dedup();

            // Collapse inheritance chains: keep the most general (root-most) type(s) in `candidates`
            // that already satisfy all accessed members (e.g. if both `Scaffold` and `Flask` satisfy
            // `{route, register_blueprint}`, collapse to `[Scaffold]`).
            let cand_set: HashSet<SymbolId> = candidates.iter().copied().collect();
            let roots: Vec<SymbolId> = candidates
                .iter()
                .copied()
                .filter(|&cid| !self.has_ancestor_in_set(cid, &cand_set))
                .collect();

            if roots.len() == 1 {
                self.inferred_local_types
                    .insert((file_id, local_id), smallvec::smallvec![roots[0]]);
            }
        }

        // 4. Structural duck-typing for unannotated expression/call results (`ValueOf(prev_ref)`),
        //    such as `var app = express(); app.set(...); app.use(...);` or destructured results
        //    when `prev_ref` has >= 2 distinct member accesses pointing to a unique root type.
        let mut ref_members: HashMap<(FileId, RefIdx), Vec<SmolStr>> = HashMap::new();
        for ef in self.files {
            for r in &ef.ir.references {
                if let Receiver::ValueOf(prev_ref) = r.receiver {
                    let list = ref_members.entry((ef.id, prev_ref)).or_default();
                    if !list.contains(&r.name) {
                        list.push(r.name.clone());
                    }
                }
            }
        }
        for ((file_id, prev_ref), names) in ref_members {
            if names.len() < 2 {
                continue;
            }
            let lang_idx = self.files[file_id.index()].lang_idx;
            let mut best_seed: Option<&Vec<SymbolId>> = None;
            for m in &names {
                if let Some(types) = member_to_types.get(&(lang_idx, m.clone()))
                    && best_seed.is_none_or(|b| types.len() < b.len())
                {
                    best_seed = Some(types);
                }
            }
            let Some(seed_declaring) = best_seed else {
                continue;
            };
            let mut candidates: Vec<SymbolId> = Vec::new();
            let mut seen_cand: HashSet<SymbolId> = HashSet::new();
            let mut queue: Vec<SymbolId> = seed_declaring.clone();
            while let Some(tid) = queue.pop() {
                if !seen_cand.insert(tid) {
                    continue;
                }
                if names.iter().all(|m| {
                    !self
                        .lookup_member_on_type(tid, m.as_str(), None, None)
                        .is_empty()
                }) {
                    candidates.push(tid);
                }
                if let Some(subs) = self.subtypes.get(&tid) {
                    queue.extend(subs.iter().copied());
                }
            }
            if candidates.is_empty() && names.len() >= 3 {
                // Majority fallback for dynamic-property objects (e.g. `app.set` + `app.use` + `app.get` + `app.listen`
                // where `get` is generated in a loop): pick the unique type matching >=2 and >50% of accessed members.
                let mut best_score = 0usize;
                let mut best_types: Vec<SymbolId> = Vec::new();
                let mut seen_cand2: HashSet<SymbolId> = HashSet::new();
                let mut queue2: Vec<SymbolId> = Vec::new();
                for m in &names {
                    if let Some(ts) = member_to_types.get(&(lang_idx, m.clone())) {
                        queue2.extend(ts.iter().copied());
                    }
                }
                while let Some(tid) = queue2.pop() {
                    if !seen_cand2.insert(tid) {
                        continue;
                    }
                    let matched = names
                        .iter()
                        .filter(|m| {
                            !self
                                .lookup_member_on_type(tid, m.as_str(), None, None)
                                .is_empty()
                        })
                        .count();
                    if matched >= 2 && matched * 2 > names.len() {
                        if matched > best_score {
                            best_score = matched;
                            best_types.clear();
                            best_types.push(tid);
                        } else if matched == best_score {
                            best_types.push(tid);
                        }
                    }
                    if let Some(subs) = self.subtypes.get(&tid) {
                        queue2.extend(subs.iter().copied());
                    }
                }
                candidates = best_types;
            }
            if candidates.is_empty() {
                continue;
            }
            candidates.sort();
            candidates.dedup();
            let cand_set: HashSet<SymbolId> = candidates.iter().copied().collect();
            let roots: Vec<SymbolId> = candidates
                .iter()
                .copied()
                .filter(|&cid| !self.has_ancestor_in_set(cid, &cand_set))
                .collect();
            if roots.len() == 1 {
                self.inferred_ref_types
                    .insert((file_id, prev_ref), roots[0]);
            }
        }

        // 5. Structural duck-typing for unannotated file-level variables/constants (`var app = module.exports = express()`)
        //    accessed across multiple member expressions whose separate `prev_ref`s share the same `local_target`.
        let mut sym_members: HashMap<SymbolId, Vec<SmolStr>> = HashMap::new();
        for ef in self.files {
            for r in &ef.ir.references {
                if let Receiver::ValueOf(prev_ref) = r.receiver {
                    let prev = &ef.ir.references[prev_ref.index()];
                    if matches!(prev.receiver, Receiver::None)
                        && let Some(decl_idx) = prev.local_target
                    {
                        let list = sym_members
                            .entry(SymbolId::new(ef.id, decl_idx))
                            .or_default();
                        if !list.contains(&r.name) {
                            list.push(r.name.clone());
                        }
                    }
                }
            }
        }
        for (sym_id, names) in sym_members {
            if names.len() < 2 {
                continue;
            }
            let sym = &self.files[sym_id.file.index()].ir.symbols[sym_id.index.index()];
            if sym.declared_type.is_some() || sym.return_type.is_some() {
                continue;
            }
            let lang_idx = self.files[sym_id.file.index()].lang_idx;
            let mut best_seed: Option<&Vec<SymbolId>> = None;
            for m in &names {
                if let Some(types) = member_to_types.get(&(lang_idx, m.clone()))
                    && best_seed.is_none_or(|b| types.len() < b.len())
                {
                    best_seed = Some(types);
                }
            }
            let Some(seed_declaring) = best_seed else {
                continue;
            };
            let mut candidates: Vec<SymbolId> = Vec::new();
            let mut seen_cand: HashSet<SymbolId> = HashSet::new();
            let mut queue: Vec<SymbolId> = seed_declaring.clone();
            while let Some(tid) = queue.pop() {
                if !seen_cand.insert(tid) {
                    continue;
                }
                if names.iter().all(|m| {
                    !self
                        .lookup_member_on_type(tid, m.as_str(), None, None)
                        .is_empty()
                }) {
                    candidates.push(tid);
                }
                if let Some(subs) = self.subtypes.get(&tid) {
                    queue.extend(subs.iter().copied());
                }
            }
            if candidates.is_empty() && names.len() >= 3 {
                let mut best_score = 0usize;
                let mut best_types: Vec<SymbolId> = Vec::new();
                let mut seen_cand2: HashSet<SymbolId> = HashSet::new();
                let mut queue2: Vec<SymbolId> = Vec::new();
                for m in &names {
                    if let Some(ts) = member_to_types.get(&(lang_idx, m.clone())) {
                        queue2.extend(ts.iter().copied());
                    }
                }
                while let Some(tid) = queue2.pop() {
                    if !seen_cand2.insert(tid) {
                        continue;
                    }
                    let matched = names
                        .iter()
                        .filter(|m| {
                            !self
                                .lookup_member_on_type(tid, m.as_str(), None, None)
                                .is_empty()
                        })
                        .count();
                    if matched >= 2 && matched * 2 > names.len() {
                        if matched > best_score {
                            best_score = matched;
                            best_types.clear();
                            best_types.push(tid);
                        } else if matched == best_score {
                            best_types.push(tid);
                        }
                    }
                    if let Some(subs) = self.subtypes.get(&tid) {
                        queue2.extend(subs.iter().copied());
                    }
                }
                candidates = best_types;
            }
            if candidates.is_empty() {
                continue;
            }
            candidates.sort();
            candidates.dedup();
            let cand_set: HashSet<SymbolId> = candidates.iter().copied().collect();
            let roots: Vec<SymbolId> = candidates
                .iter()
                .copied()
                .filter(|&cid| !self.has_ancestor_in_set(cid, &cand_set))
                .collect();
            if roots.len() == 1 {
                self.inferred_sym_types.insert(sym_id, roots[0]);
            }
        }
    }

    fn has_ancestor_in_set(&self, tid: SymbolId, set: &HashSet<SymbolId>) -> bool {
        let mut stack: Vec<SymbolId> = self.supertypes.get(&tid).cloned().unwrap_or_default();
        let mut seen = HashSet::new();
        while let Some(sup) = stack.pop() {
            if !seen.insert(sup) {
                continue;
            }
            if set.contains(&sup) {
                return true;
            }
            if let Some(next) = self.supertypes.get(&sup) {
                stack.extend(next.iter().copied());
            }
        }
        false
    }

    fn resolve_ref(
        &self,
        file_id: FileId,
        ref_idx: RefIdx,
        scratch: &mut ResolveScratch,
    ) -> Resolution {
        let key = (file_id, ref_idx);
        if let Some(cached) = scratch.ref_cache.get(&key) {
            return cached.clone();
        }
        if !scratch.in_progress_refs.insert(key) {
            return Resolution::Ambiguous {
                reason: AmbiguityReason::UntypedReceiver,
                candidates: SmallVec::new(),
            };
        }
        let res = self.compute_ref(file_id, ref_idx, scratch);
        scratch.in_progress_refs.remove(&key);
        scratch.ref_cache.insert(key, res.clone());
        res
    }

    fn compute_ref(
        &self,
        file_id: FileId,
        ref_idx: RefIdx,
        scratch: &mut ResolveScratch,
    ) -> Resolution {
        let ef = &self.files[file_id.index()];
        let lang = self.languages[ef.lang_idx].as_ref();
        let r = &ef.ir.references[ref_idx.index()];

        // Fast path 1: same-file declaration target already resolved in syntax pass.
        // If multiple declarations share the exact same slot in this file (e.g. mutually exclusive
        // conditional-compilation alternatives or overload signatures), target all of them.
        if let Some(local_decl) = r.local_target
            && matches!(r.receiver, Receiver::None)
        {
            if let Some(siblings) = self.file_same_slot_siblings[file_id.index()].get(&local_decl) {
                return Resolution::Project(siblings.iter().copied().collect());
            }
            return Resolution::one(SymbolId::new(file_id, local_decl));
        }

        // Fast path 2: bare reference bound by an explicit import binding in this file.
        if let Some(imp_idx) = r.via_import
            && matches!(r.receiver, Receiver::None)
        {
            return self.resolve_via_import(file_id, imp_idx, r.name.as_str());
        }

        // Dispatch on structured receiver!
        match &r.receiver {
            Receiver::None => {
                let (res, from_ext_glob) =
                    self.resolve_bare_cross_file_tagged(file_id, lang, r.name.as_str());
                if matches!(res, Resolution::Project(_)) || (!res.is_ambiguous() && !from_ext_glob)
                {
                    return res;
                }
                // Fallback: implicit `this.`/`self.` member inherited from a supertype.
                let mut saw_ext_super = false;
                if let Some(owner_id) = self.enclosing_owner_type(file_id, r.enclosing) {
                    let members = self.lookup_member_on_type(
                        owner_id,
                        r.name.as_str(),
                        r.arity,
                        callable_pref(r.kind),
                    );
                    if !members.is_empty() {
                        return Resolution::Project(members);
                    }
                    if self.has_external_supertype(owner_id) {
                        saw_ext_super = true;
                    }
                }
                if lang.semantics().cross_import_extensions
                    && let Some(enc_decl) = r.enclosing
                    && let Some(owner_ty) = &ef.ir.symbols[enc_decl.index()].owner_type
                {
                    let ext_hits = self.lookup_external_extension(
                        file_id,
                        owner_ty.qualifier.as_deref(),
                        owner_ty.name.as_str(),
                        r.name.as_str(),
                        r.arity,
                    );
                    if !ext_hits.is_empty() {
                        return Resolution::Project(ext_hits);
                    }
                }
                if from_ext_glob || saw_ext_super {
                    return Resolution::External;
                }
                res
            }

            Receiver::Namespace(imp_idx) => {
                self.resolve_namespace_member(file_id, *imp_idx, r.name.as_str(), ref_idx, scratch)
            }

            Receiver::SelfType(owner_opt) => {
                if let Some(owner_decl) = owner_opt {
                    let owner_sym = SymbolId::new(file_id, *owner_decl);
                    // For out-of-body methods (Go/Rust/Swift), redirect to the resolved owner type.
                    let type_id = self
                        .resolved_owner
                        .get(&owner_sym)
                        .copied()
                        .unwrap_or(owner_sym);
                    let members = self.lookup_member_on_type(
                        type_id,
                        r.name.as_str(),
                        r.arity,
                        callable_pref(r.kind),
                    );
                    if !members.is_empty() {
                        return Resolution::Project(members);
                    }
                    if self.has_external_supertype(type_id) {
                        return Resolution::External;
                    }
                    if lang.semantics().cross_import_extensions
                        && !self.resolved_owner.contains_key(&owner_sym)
                        && let Some(owner_ty) = &ef.ir.symbols[owner_decl.index()].owner_type
                    {
                        let ext_hits = self.lookup_external_extension(
                            file_id,
                            owner_ty.qualifier.as_deref(),
                            owner_ty.name.as_str(),
                            r.name.as_str(),
                            r.arity,
                        );
                        if !ext_hits.is_empty() {
                            return Resolution::Project(ext_hits);
                        }
                        if matches!(
                            self.resolve_type_expr(file_id, owner_ty),
                            ResolvedType::External
                        ) {
                            return Resolution::External;
                        }
                    }
                }
                if self.is_universal_member(lang, r.name.as_str()) {
                    return Resolution::External;
                }
                Resolution::Ambiguous {
                    reason: AmbiguityReason::UntypedReceiver,
                    candidates: SmallVec::new(),
                }
            }

            Receiver::SuperType(owner_opt) => {
                if let Some(owner_decl) = owner_opt {
                    let owner_sym = SymbolId::new(file_id, *owner_decl);
                    let type_id = self
                        .resolved_owner
                        .get(&owner_sym)
                        .copied()
                        .unwrap_or(owner_sym);
                    let supers = self.supertypes.get(&type_id).cloned().unwrap_or_default();
                    let mut hits = SmallVec::new();
                    for sup in supers {
                        hits.extend(self.lookup_member_on_type(
                            sup,
                            r.name.as_str(),
                            r.arity,
                            callable_pref(r.kind),
                        ));
                    }
                    if !hits.is_empty() {
                        hits.sort();
                        hits.dedup();
                        return Resolution::Project(hits);
                    }
                    if self.has_external_supertype(type_id) {
                        return Resolution::External;
                    }
                }
                if self.is_universal_member(lang, r.name.as_str()) {
                    return Resolution::External;
                }
                Resolution::Ambiguous {
                    reason: AmbiguityReason::UntypedReceiver,
                    candidates: SmallVec::new(),
                }
            }

            Receiver::Type(ty_expr) => {
                let ty_expr = ty_expr.clone();
                let name = r.name.clone();
                let arity = r.arity;
                let res = self.resolve_member_on_type_expr_at(
                    file_id,
                    &ty_expr,
                    name.as_str(),
                    arity,
                    callable_pref(r.kind),
                    Some(r.span),
                );
                if res.is_ambiguous()
                    && (lang.transparent_member_wrappers().contains(&name.as_str())
                        || self.is_universal_member(lang, name.as_str()))
                {
                    return Resolution::External;
                }
                res
            }

            Receiver::ValueOf(prev_ref) => {
                let prev_ref = *prev_ref;
                let name = r.name.clone();
                let arity = r.arity;
                let sem = lang.semantics();
                if let Some(ns_res) =
                    self.resolve_value_of_namespace_chain(file_id, prev_ref, name.as_str(), ref_idx)
                {
                    return ns_res;
                }
                let is_fallback = lang.transparent_member_wrappers().contains(&name.as_str())
                    || self.is_universal_member(lang, name.as_str());
                let mut prev_ty = self.type_of_ref(file_id, prev_ref, scratch);
                if matches!(prev_ty, ResolvedType::Unknown) {
                    if let Some(&tid) = self.inferred_ref_types.get(&(file_id, prev_ref)) {
                        let mut v = SmallVec::new();
                        v.push(tid);
                        prev_ty = ResolvedType::Project(v);
                    } else {
                        let prev = &ef.ir.references[prev_ref.index()];
                        if matches!(prev.receiver, Receiver::None)
                            && let Some(decl_idx) = prev.local_target
                            && let Some(&tid) = self
                                .inferred_sym_types
                                .get(&SymbolId::new(file_id, decl_idx))
                        {
                            let mut v = SmallVec::new();
                            v.push(tid);
                            prev_ty = ResolvedType::Project(v);
                        }
                    }
                }
                let prev_is_external = matches!(prev_ty, ResolvedType::External);
                let res = self.resolve_member_on_resolved_type(
                    prev_ty,
                    name.as_str(),
                    arity,
                    callable_pref(r.kind),
                );
                if prev_is_external
                    && sem.cross_import_extensions
                    && let Some(ext_hits) = self.resolve_external_extension_for_chain(
                        file_id,
                        Some(prev_ref),
                        name.as_str(),
                        arity,
                    )
                {
                    return Resolution::Project(ext_hits);
                }
                if res.is_ambiguous() && is_fallback {
                    return Resolution::External;
                }
                res
            }

            Receiver::ElementOf(coll_ref) => {
                let coll_ref = *coll_ref;
                let name = r.name.clone();
                let arity = r.arity;
                let sem = lang.semantics();
                let elem_ty = self.element_type_of_ref(file_id, coll_ref, scratch);
                let elem_is_external = matches!(elem_ty, ResolvedType::External);
                let res = self.resolve_member_on_resolved_type(
                    elem_ty,
                    name.as_str(),
                    arity,
                    callable_pref(r.kind),
                );
                if elem_is_external
                    && sem.cross_import_extensions
                    && let Some(ext_hits) = self.resolve_external_extension_for_chain(
                        file_id,
                        None,
                        name.as_str(),
                        arity,
                    )
                {
                    return Resolution::Project(ext_hits);
                }
                if res.is_ambiguous()
                    && (lang.transparent_member_wrappers().contains(&name.as_str())
                        || self.is_universal_member(lang, name.as_str()))
                {
                    return Resolution::External;
                }
                res
            }

            Receiver::Unbound(qual) => {
                let qual = qual.clone();
                let name = r.name.clone();
                let arity = r.arity;
                let sem = lang.semantics();
                // 1. Builtin global object (`console.log`, `Math.max`, `Object.keys`, `JSON.parse`).
                if self.is_builtin_value(lang, qual.as_str())
                    || self.is_builtin_type(lang, qual.as_str())
                {
                    if sem.cross_import_extensions {
                        let ext_hits = self.lookup_external_extension(
                            file_id,
                            None,
                            qual.as_str(),
                            name.as_str(),
                            arity,
                        );
                        if !ext_hits.is_empty() {
                            return Resolution::Project(ext_hits);
                        }
                    }
                    return Resolution::External;
                }
                // 2. Co-compiled namespace symbol in another file.
                if sem.co_compiles_namespace
                    && !ef.ir.namespace.is_empty()
                    && let Some(syms) = self
                        .ns_symbols
                        .get(&ef.ir.namespace)
                        .and_then(|m| m.get(qual.as_str()))
                {
                    let syms = syms.clone();
                    let mut hits = SmallVec::new();
                    let mut saw_external = false;
                    for sid in syms {
                        match self.type_of_symbol(sid, scratch) {
                            ResolvedType::Project(tids) => {
                                for tid in tids {
                                    hits.extend(self.lookup_member_on_type(
                                        tid,
                                        name.as_str(),
                                        arity,
                                        callable_pref(r.kind),
                                    ));
                                }
                            }
                            ResolvedType::ModuleNamespace(files) => {
                                for f in files {
                                    match self.resolve_export_outcome(f, name.as_str()) {
                                        ExportLookup::Project(h) => hits.extend(h),
                                        ExportLookup::External => saw_external = true,
                                        ExportLookup::NotFound => {}
                                    }
                                }
                            }
                            ResolvedType::External => saw_external = true,
                            ResolvedType::Unknown => {}
                        }
                    }
                    if !hits.is_empty() {
                        hits.sort();
                        hits.dedup();
                        return Resolution::Project(hits);
                    }
                    if saw_external {
                        return Resolution::External;
                    }
                }
                // 3. Implicit `this.`/`self.` property inherited from a supertype
                //    (e.g. `eventMonitor.request(...)` inside a subclass).
                if let Some(owner_id) = self.enclosing_owner_type(file_id, r.enclosing) {
                    let inherited_props =
                        self.lookup_member_on_type(owner_id, qual.as_str(), None, Some(false));
                    if !inherited_props.is_empty() {
                        let mut hits = SmallVec::new();
                        let mut saw_external = false;
                        for prop_id in inherited_props {
                            match self.type_of_symbol(prop_id, scratch) {
                                ResolvedType::Project(tids) => {
                                    for tid in tids {
                                        let m = self.lookup_member_on_type(
                                            tid,
                                            name.as_str(),
                                            arity,
                                            callable_pref(r.kind),
                                        );
                                        if !m.is_empty() {
                                            hits.extend(m);
                                        } else if self.has_external_supertype(tid) {
                                            saw_external = true;
                                        }
                                    }
                                }
                                ResolvedType::ModuleNamespace(files) => {
                                    for f in files {
                                        match self.resolve_export_outcome(f, name.as_str()) {
                                            ExportLookup::Project(h) => hits.extend(h),
                                            ExportLookup::External => saw_external = true,
                                            ExportLookup::NotFound => {}
                                        }
                                    }
                                }
                                ResolvedType::External => saw_external = true,
                                ResolvedType::Unknown => {}
                            }
                        }
                        if !hits.is_empty() {
                            hits.sort();
                            hits.dedup();
                            return Resolution::Project(hits);
                        }
                        if saw_external {
                            return Resolution::External;
                        }
                    } else if self.has_external_supertype(owner_id) {
                        return Resolution::External;
                    }
                }
                // 3b. Nested types or properties inside `extension ExternalType` (e.g. `Expires.parse`
                //     inside `extension HTTPFields`).
                if sem.cross_import_extensions
                    && let Some(enc_decl) = r.enclosing
                    && let Some(ext_owner_ty) = &ef.ir.symbols[enc_decl.index()].owner_type
                {
                    let ext_props = self.lookup_external_extension(
                        file_id,
                        ext_owner_ty.qualifier.as_deref(),
                        ext_owner_ty.name.as_str(),
                        qual.as_str(),
                        None,
                    );
                    if !ext_props.is_empty() {
                        let mut hits = SmallVec::new();
                        let mut saw_external = false;
                        for prop_id in ext_props {
                            match self.type_of_symbol(prop_id, scratch) {
                                ResolvedType::Project(tids) => {
                                    for tid in tids {
                                        let m = self.lookup_member_on_type(
                                            tid,
                                            name.as_str(),
                                            arity,
                                            callable_pref(r.kind),
                                        );
                                        if !m.is_empty() {
                                            hits.extend(m);
                                        } else if self.has_external_supertype(tid) {
                                            saw_external = true;
                                        }
                                    }
                                }
                                ResolvedType::ModuleNamespace(files) => {
                                    for f in files {
                                        match self.resolve_export_outcome(f, name.as_str()) {
                                            ExportLookup::Project(h) => hits.extend(h),
                                            ExportLookup::External => saw_external = true,
                                            ExportLookup::NotFound => {}
                                        }
                                    }
                                }
                                ResolvedType::External => saw_external = true,
                                ResolvedType::Unknown => {}
                            }
                        }
                        if !hits.is_empty() {
                            hits.sort();
                            hits.dedup();
                            return Resolution::Project(hits);
                        }
                        if saw_external {
                            return Resolution::External;
                        }
                    }
                }
                // 4. Languages where declared dependencies can be referenced directly as
                //    top-level path qualifiers without an explicit import statement.
                if sem.implicit_dependency_roots {
                    if let Some(entries) = self.workspace_unit_entries.get(qual.as_str()) {
                        let mut hits = SmallVec::new();
                        let mut saw_external = false;
                        for &entry_fid in entries {
                            match self.resolve_export_outcome(entry_fid, name.as_str()) {
                                ExportLookup::Project(h) => hits.extend(h),
                                ExportLookup::External => saw_external = true,
                                ExportLookup::NotFound => {}
                            }
                        }
                        if !hits.is_empty() {
                            hits.sort();
                            hits.dedup();
                            return Resolution::Project(hits);
                        }
                        if saw_external {
                            return Resolution::External;
                        }
                    }
                    if let Some(uid) = ef.unit
                        && self.unit_ext_deps[uid.index()].contains(qual.as_str())
                    {
                        if sem.cross_import_extensions {
                            let ext_hits = self.lookup_external_extension(
                                file_id,
                                None,
                                qual.as_str(),
                                name.as_str(),
                                arity,
                            );
                            if !ext_hits.is_empty() {
                                return Resolution::Project(ext_hits);
                            }
                        }
                        return Resolution::External;
                    }
                }
                // 4b. Glob-imported module/namespace qualifier (`import ModA` -> `ModA.SubType`
                //     or `ModType.staticMember` where `ModType` is exported by `ModA`).
                for (i, imp) in ef.ir.imports.iter().enumerate() {
                    if matches!(imp.shape, ImportShape::Glob) && !imp.specifier.contains('/') {
                        let is_module_qual = imp.specifier == qual.as_str()
                            || imp.specifier.split('.').next() == Some(qual.as_str());
                        match &self.import_resolutions[file_id.index()][i] {
                            ImportResolution::Files(targets) => {
                                let mut hits = SmallVec::new();
                                let mut saw_external = false;
                                if is_module_qual {
                                    for &t in targets {
                                        match self.resolve_export_outcome(t, name.as_str()) {
                                            ExportLookup::Project(h) => hits.extend(h),
                                            ExportLookup::External => saw_external = true,
                                            ExportLookup::NotFound => {}
                                        }
                                    }
                                } else {
                                    for &t in targets {
                                        match self.resolve_export_outcome(t, qual.as_str()) {
                                            ExportLookup::Project(type_ids) => {
                                                for tid in type_ids {
                                                    let m = self.lookup_member_on_type(
                                                        tid,
                                                        name.as_str(),
                                                        arity,
                                                        callable_pref(r.kind),
                                                    );
                                                    if !m.is_empty() {
                                                        hits.extend(m);
                                                    } else if self.has_external_supertype(tid) {
                                                        saw_external = true;
                                                    }
                                                }
                                            }
                                            ExportLookup::External => saw_external = true,
                                            ExportLookup::NotFound => {}
                                        }
                                    }
                                }
                                if !hits.is_empty() {
                                    hits.sort();
                                    hits.dedup();
                                    return Resolution::Project(hits);
                                }
                                if saw_external {
                                    return Resolution::External;
                                }
                            }
                            ImportResolution::ExternalPackage(_)
                            | ImportResolution::Stdlib
                            | ImportResolution::Asset
                                if is_module_qual =>
                            {
                                if sem.cross_import_extensions {
                                    let ext_hits = self.lookup_external_extension(
                                        file_id,
                                        None,
                                        qual.as_str(),
                                        name.as_str(),
                                        arity,
                                    );
                                    if !ext_hits.is_empty() {
                                        return Resolution::Project(ext_hits);
                                    }
                                }
                                return Resolution::External;
                            }
                            ImportResolution::ExternalPackage(_)
                            | ImportResolution::Stdlib
                            | ImportResolution::Asset
                            | ImportResolution::Unresolved => {}
                        }
                    }
                }
                // 5. Cross-import extension attachment on an external/untyped static qualifier.
                //    Checked BEFORE `implicit_external_qualifiers` so project extensions on imported
                //    external types are not starved when any external module is imported.
                if sem.cross_import_extensions {
                    let ext_hits = self.lookup_external_extension(
                        file_id,
                        None,
                        qual.as_str(),
                        name.as_str(),
                        arity,
                    );
                    if !ext_hits.is_empty() {
                        return Resolution::Project(ext_hits);
                    }
                }
                // 6. Languages where external imports can introduce qualifiers not derivable
                //    from the import path spelling (declared via `implicit_external_qualifiers`).
                if sem.implicit_external_qualifiers {
                    let has_external_imp = ef
                        .ir
                        .imports
                        .iter()
                        .zip(&self.import_resolutions[file_id.index()])
                        .any(|(imp, ir)| {
                            matches!(ir, ImportResolution::ExternalPackage(_))
                                || (matches!(imp.shape, ImportShape::Glob)
                                    && matches!(ir, ImportResolution::Stdlib))
                        });
                    if has_external_imp {
                        return Resolution::External;
                    }
                }
                Resolution::Ambiguous {
                    reason: AmbiguityReason::UntypedReceiver,
                    candidates: SmallVec::new(),
                }
            }

            Receiver::UntypedLocal(local_id) => {
                if let Some(tids) = self.inferred_local_types.get(&(file_id, *local_id)) {
                    let res = self.resolve_member_on_resolved_type(
                        ResolvedType::Project(tids.clone()),
                        r.name.as_str(),
                        r.arity,
                        callable_pref(r.kind),
                    );
                    if !res.is_ambiguous() {
                        return res;
                    }
                }
                if self.is_universal_member(lang, r.name.as_str()) {
                    return Resolution::External;
                }
                Resolution::Ambiguous {
                    reason: AmbiguityReason::UntypedReceiver,
                    candidates: SmallVec::new(),
                }
            }

            Receiver::Implicit => self.resolve_implicit_member(file_id, r.name.as_str(), r.arity),

            Receiver::Unknown => {
                if self.is_universal_member(lang, r.name.as_str()) {
                    return Resolution::External;
                }
                if lang.semantics().ecosystem.is_none()
                    && matches!(
                        r.kind,
                        kndo_model::RefKind::Member | kndo_model::RefKind::Call
                    )
                {
                    return self.resolve_cross_lang_template_member(
                        file_id,
                        r.name.as_str(),
                        r.arity,
                    );
                }
                Resolution::Ambiguous {
                    reason: AmbiguityReason::UntypedReceiver,
                    candidates: SmallVec::new(),
                }
            }
        }
    }

    fn resolve_cross_lang_template_member(
        &self,
        file_id: FileId,
        member_name: &str,
        arity: Option<u16>,
    ) -> Resolution {
        let ef = &self.files[file_id.index()];
        let caller_dir = ef.path.dir();
        let mut dir_hits: SmallVec<[SymbolId; 1]> = SmallVec::new();
        let mut unit_hits: SmallVec<[SymbolId; 1]> = SmallVec::new();

        for other in self.files {
            if other.id == file_id
                || !other.ir.role.is_production()
                || (ef.unit.is_some() && other.unit != ef.unit)
            {
                continue;
            }
            let same_dir = other.path.dir() == caller_dir;
            if !same_dir && ef.unit.is_none() {
                continue;
            }
            let Some(sids) = self.file_member_exports[other.id.index()].get(member_name) else {
                continue;
            };
            for &sid in sids {
                let sym = &other.ir.symbols[sid.index.index()];
                if sym.visibility != Visibility::Exported
                    || !matches!(
                        sym.kind,
                        kndo_model::SymbolKind::Method | kndo_model::SymbolKind::Field
                    )
                {
                    continue;
                }
                if let Some(arg_count) = arity
                    && sym.kind.is_callable()
                    && sym.params.len() as u16 != arg_count
                {
                    continue;
                }
                if same_dir {
                    dir_hits.push(sid);
                } else {
                    unit_hits.push(sid);
                }
            }
        }

        let mut hits = if !dir_hits.is_empty() {
            dir_hits
        } else {
            unit_hits
        };
        if !hits.is_empty() {
            hits.sort();
            hits.dedup();
            return Resolution::Project(hits);
        }
        Resolution::External
    }

    fn resolve_bare_cross_file_tagged(
        &self,
        file_id: FileId,
        lang: &dyn Language,
        name: &str,
    ) -> (Resolution, bool) {
        let ef = &self.files[file_id.index()];
        let sem = lang.semantics();

        // 1. Co-compiled package siblings (Go package scope across files!).
        if sem.co_compiles_namespace
            && !ef.ir.namespace.is_empty()
            && let Some(syms) = self
                .ns_symbols
                .get(&ef.ir.namespace)
                .and_then(|m| m.get(name))
        {
            return (Resolution::Project(syms.clone()), false);
        }

        // 1b. Flat-global custom tokens (e.g. CSS custom properties `--foo` declared in `:root`
        //     of another stylesheet in the same unit without an explicit `@import`).
        if sem.visibility_model == kndo_model::VisibilityModel::FlatGlobal && name.starts_with("--")
        {
            let mut hits = SmallVec::new();
            for other in self.files {
                if other.id != file_id
                    && other.lang_idx == ef.lang_idx
                    && other.unit == ef.unit
                    && let Some(syms) = self.file_exports[other.id.index()].get(name)
                {
                    hits.extend(syms.iter().copied());
                }
            }
            if !hits.is_empty() {
                hits.sort();
                hits.dedup();
                return (Resolution::Project(hits), false);
            }
        }
        if self.is_builtin_type(lang, name) || self.is_builtin_value(lang, name) {
            return (Resolution::External, false);
        }

        // 3. Namespace import used as a bare value when `namespace_is_value` is enabled.
        if sem.namespace_is_value {
            if let Some((i, _)) = ef.ir.imports.iter().enumerate().find(|(_, imp)| {
                matches!(
                    &imp.shape,
                    ImportShape::Namespace { local }
                        if local == name && !imp.specifier.starts_with(&format!("{local}."))
                )
            }) {
                return (
                    self.resolve_via_import(file_id, kndo_model::ImportIdx(i as u32), name),
                    false,
                );
            }
            if let Some((i, _)) = ef.ir.imports.iter().enumerate().find(
                |(_, imp)| matches!(&imp.shape, ImportShape::Namespace { local } if local == name),
            ) {
                return (
                    self.resolve_via_import(file_id, kndo_model::ImportIdx(i as u32), name),
                    false,
                );
            }
        }

        // 4. Glob imports (`import . "pkg"`).
        let mut saw_external_glob = false;
        let mut glob_hits = SmallVec::new();
        for (i, imp) in ef.ir.imports.iter().enumerate() {
            if matches!(imp.shape, ImportShape::Glob) {
                match &self.import_resolutions[file_id.index()][i] {
                    ImportResolution::Files(targets) => {
                        for &t in targets {
                            match self.resolve_export_outcome(t, name) {
                                ExportLookup::Project(h) => glob_hits.extend(h),
                                ExportLookup::External => saw_external_glob = true,
                                ExportLookup::NotFound => {}
                            }
                        }
                    }
                    ImportResolution::ExternalPackage(_)
                    | ImportResolution::Stdlib
                    | ImportResolution::Asset => {
                        saw_external_glob = true;
                    }
                    ImportResolution::Unresolved => {}
                }
            }
        }
        if !glob_hits.is_empty() {
            glob_hits.sort();
            glob_hits.dedup();
            return (Resolution::Project(glob_hits), false);
        }
        if saw_external_glob {
            return (Resolution::External, true);
        }

        // 5. Direct references to declared dependency root qualifiers (e.g. `dep::item`).
        if sem.implicit_dependency_roots {
            if self.workspace_unit_entries.contains_key(name) {
                return (Resolution::External, false);
            }
            if let Some(uid) = ef.unit
                && self.unit_ext_deps[uid.index()].contains(name)
            {
                return (Resolution::External, false);
            }
        }

        (
            Resolution::Ambiguous {
                reason: AmbiguityReason::UnresolvedName,
                candidates: SmallVec::new(),
            },
            false,
        )
    }

    fn resolve_via_import(
        &self,
        file_id: FileId,
        imp_idx: kndo_model::ImportIdx,
        local_name: &str,
    ) -> Resolution {
        let ef = &self.files[file_id.index()];
        let imp = &ef.ir.imports[imp_idx.index()];
        if let ImportShape::Namespace { local } = &imp.shape
            && self.languages[ef.lang_idx].semantics().namespace_is_value
        {
            let local_dot = format!("{local}.");
            if imp.specifier.starts_with(&local_dot) {
                for (ci, cand) in ef.ir.imports.iter().enumerate() {
                    if let ImportShape::Namespace { local: cl } = &cand.shape
                        && cl == local
                        && cand.specifier == local.as_str()
                    {
                        return self.resolve_via_import(
                            file_id,
                            kndo_model::ImportIdx(ci as u32),
                            local_name,
                        );
                    }
                }
                let any_resolved = ef.ir.imports.iter().enumerate().any(|(ci, cand)| {
                    matches!(&cand.shape, ImportShape::Namespace { local: cl } if cl == local)
                        && !matches!(
                            self.import_resolutions[file_id.index()][ci],
                            ImportResolution::Unresolved
                        )
                });
                return if any_resolved {
                    Resolution::External
                } else {
                    Resolution::Ambiguous {
                        reason: AmbiguityReason::UnresolvedName,
                        candidates: SmallVec::new(),
                    }
                };
            }
        }
        let imported_name = match &imp.shape {
            ImportShape::Bindings(bs) | ImportShape::Reexport(bs) => bs
                .iter()
                .find(|b| b.local == local_name)
                .map_or(local_name, |b| b.imported.as_str()),
            _ => local_name,
        };
        match &self.import_resolutions[file_id.index()][imp_idx.index()] {
            ImportResolution::Files(targets) => {
                let is_ns_val = matches!(imp.shape, ImportShape::Namespace { .. })
                    && self.languages[ef.lang_idx].semantics().namespace_is_value;
                let ns_tail = if is_ns_val {
                    let t = imp.specifier.rsplit('.').next().unwrap_or(imported_name);
                    (!t.is_empty()).then_some(t)
                } else {
                    None
                };

                let mut hits = SmallVec::new();
                let mut saw_external = false;
                let mut all_pkg_init_fallback = is_ns_val && !targets.is_empty();
                for &t in targets {
                    let tf = &self.files[t.index()];
                    let t_sem = self.languages[tf.lang_idx].semantics();
                    let is_pkg_init_fallback = is_ns_val
                        && t_sem.package_init_files.contains(&tf.path.file_name())
                        && ns_tail.is_some_and(|tail| {
                            tf.ir.namespace.last().map(SmolStr::as_str) != Some(tail)
                        });
                    if !is_pkg_init_fallback {
                        all_pkg_init_fallback = false;
                    }
                    let lookup_name = if is_pkg_init_fallback {
                        ns_tail.unwrap_or(imported_name)
                    } else {
                        imported_name
                    };
                    match self.resolve_export_outcome(t, lookup_name) {
                        ExportLookup::Project(h) => hits.extend(h),
                        ExportLookup::External => saw_external = true,
                        ExportLookup::NotFound => {}
                    }
                }
                if hits.is_empty()
                    && !saw_external
                    && matches!(
                        imp.shape,
                        ImportShape::Bindings(_) | ImportShape::Reexport(_)
                    )
                    && let Some(sub_res) = self.resolve_via_import_submodule_chain(
                        file_id,
                        imp_idx,
                        imported_name,
                        targets,
                    )
                {
                    return sub_res;
                }
                if hits.is_empty() && !saw_external && is_ns_val {
                    if all_pkg_init_fallback {
                        return Resolution::External;
                    }
                    for &t in targets {
                        let tf = &self.files[t.index()];
                        let t_sem = self.languages[tf.lang_idx].semantics();
                        let is_pkg_init_fallback =
                            t_sem.package_init_files.contains(&tf.path.file_name())
                                && ns_tail.is_some_and(|tail| {
                                    tf.ir.namespace.last().map(SmolStr::as_str) != Some(tail)
                                });
                        if is_pkg_init_fallback {
                            continue;
                        }
                        for syms in self.file_exports[t.index()].values() {
                            hits.extend(syms.iter().copied());
                        }
                        if hits.is_empty() {
                            hits.extend(self.file_top_symbols[t.index()].values().copied());
                        }
                    }
                    if hits.is_empty() && !targets.is_empty() {
                        return Resolution::External;
                    }
                }
                if !hits.is_empty() {
                    hits.sort();
                    hits.dedup();
                    Resolution::Project(hits)
                } else if saw_external {
                    Resolution::External
                } else {
                    Resolution::Ambiguous {
                        reason: AmbiguityReason::UnresolvedName,
                        candidates: SmallVec::new(),
                    }
                }
            }
            ImportResolution::ExternalPackage(_)
            | ImportResolution::Stdlib
            | ImportResolution::Asset => Resolution::External,
            ImportResolution::Unresolved => Resolution::Ambiguous {
                reason: AmbiguityReason::UnresolvedName,
                candidates: SmallVec::new(),
            },
        }
    }

    fn resolve_namespace_member(
        &self,
        file_id: FileId,
        imp_idx: kndo_model::ImportIdx,
        member_name: &str,
        ref_idx: RefIdx,
        scratch: &mut ResolveScratch,
    ) -> Resolution {
        let ef = &self.files[file_id.index()];
        let imp = &ef.ir.imports[imp_idx.index()];
        let ref_rec = &ef.ir.references[ref_idx.index()];
        let arity = ref_rec.arity;
        let prefer_callable = callable_pref(ref_rec.kind);
        let ns_is_val = self.languages[ef.lang_idx].semantics().namespace_is_value;
        if ns_is_val
            && let ImportShape::Namespace { local } = &imp.shape
            && imp.specifier.starts_with(&format!("{local}."))
        {
            if let Some(ns_res) =
                self.resolve_namespace_chain(file_id, imp_idx, &[member_name], ref_idx)
            {
                return ns_res;
            }
            let any_external = ef.ir.imports.iter().enumerate().any(|(ci, cand)| {
                matches!(&cand.shape, ImportShape::Namespace { local: cl } if cl == local)
                    && matches!(
                        self.import_resolutions[file_id.index()][ci],
                        ImportResolution::ExternalPackage(_)
                            | ImportResolution::Stdlib
                            | ImportResolution::Asset
                    )
            });
            return if any_external {
                Resolution::External
            } else {
                Resolution::Ambiguous {
                    reason: AmbiguityReason::UnresolvedName,
                    candidates: SmallVec::new(),
                }
            };
        }
        match &self.import_resolutions[file_id.index()][imp_idx.index()] {
            ImportResolution::Files(targets) => {
                let mut hits = SmallVec::new();
                let mut saw_external = false;
                for &t in targets {
                    match self.resolve_export_outcome(t, member_name) {
                        ExportLookup::Project(h) => hits.extend(h),
                        ExportLookup::External => saw_external = true,
                        ExportLookup::NotFound => {
                            if let ExportLookup::Project(default_syms) =
                                self.resolve_export_outcome(t, "default")
                            {
                                match self.resolve_member_on_resolved_type(
                                    ResolvedType::Project(default_syms.clone()),
                                    member_name,
                                    arity,
                                    prefer_callable,
                                ) {
                                    Resolution::Project(h) => hits.extend(h),
                                    Resolution::External => saw_external = true,
                                    Resolution::Ambiguous { .. } => {
                                        let mut found = false;
                                        for dsid in default_syms {
                                            match self.resolve_member_on_resolved_type(
                                                self.type_of_symbol(dsid, scratch),
                                                member_name,
                                                arity,
                                                prefer_callable,
                                            ) {
                                                Resolution::Project(h) => {
                                                    hits.extend(h);
                                                    found = true;
                                                }
                                                Resolution::External => {
                                                    saw_external = true;
                                                    found = true;
                                                }
                                                Resolution::Ambiguous { .. } => {}
                                            }
                                        }
                                        if !found
                                            && self.is_universal_member(
                                                self.languages[ef.lang_idx].as_ref(),
                                                member_name,
                                            )
                                        {
                                            saw_external = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if !hits.is_empty() {
                    hits.sort();
                    hits.dedup();
                    Resolution::Project(hits)
                } else if saw_external {
                    Resolution::External
                } else if ns_is_val
                    && let Some(ns_res) =
                        self.resolve_namespace_chain(file_id, imp_idx, &[member_name], ref_idx)
                {
                    ns_res
                } else if ns_is_val
                    && let Some(sym_res) = self.resolve_package_init_symbol_fallback(
                        targets,
                        imp.specifier.as_str(),
                        member_name,
                        arity,
                        prefer_callable,
                        scratch,
                    )
                {
                    sym_res
                } else if let Some(sub_res) =
                    self.resolve_via_import_submodule_chain(file_id, imp_idx, member_name, targets)
                {
                    sub_res
                } else {
                    Resolution::Ambiguous {
                        reason: AmbiguityReason::UnresolvedName,
                        candidates: SmallVec::new(),
                    }
                }
            }
            ImportResolution::ExternalPackage(_)
            | ImportResolution::Stdlib
            | ImportResolution::Asset => Resolution::External,
            ImportResolution::Unresolved => {
                if ns_is_val
                    && let Some(ns_res) =
                        self.resolve_namespace_chain(file_id, imp_idx, &[member_name], ref_idx)
                {
                    return ns_res;
                }
                Resolution::Ambiguous {
                    reason: AmbiguityReason::UnresolvedName,
                    candidates: SmallVec::new(),
                }
            }
        }
    }

    fn resolve_value_of_namespace_chain(
        &self,
        file_id: FileId,
        prev_ref: RefIdx,
        member_name: &str,
        ref_idx: RefIdx,
    ) -> Option<Resolution> {
        let ef = &self.files[file_id.index()];
        let mut rev_segs: Vec<&str> = vec![member_name];
        let mut cur = prev_ref;
        let mut root_imp = None;
        let mut root_via_imp = None;
        for _ in 0..16 {
            let r = &ef.ir.references[cur.index()];
            rev_segs.push(r.name.as_str());
            match r.receiver {
                Receiver::Namespace(imp_idx) => {
                    root_imp = Some(imp_idx);
                    break;
                }
                Receiver::None if r.via_import.is_some() => {
                    root_via_imp = r.via_import;
                    break;
                }
                Receiver::ValueOf(inner) => cur = inner,
                _ => return None,
            }
        }
        rev_segs.reverse();
        if let Some(imp_idx) = root_imp {
            return self.resolve_namespace_chain(file_id, imp_idx, &rev_segs, ref_idx);
        }
        if let Some(imp_idx) = root_via_imp {
            let imp = &ef.ir.imports[imp_idx.index()];
            let head = rev_segs[0];
            let rest = &rev_segs[1..];
            if rest.is_empty() {
                return None;
            }
            let imported_name = match &imp.shape {
                ImportShape::Bindings(bs) | ImportShape::Reexport(bs) => bs
                    .iter()
                    .find(|b| b.local == head)
                    .map_or(head, |b| b.imported.as_str()),
                _ => return None,
            };
            if let ImportResolution::Files(targets) =
                &self.import_resolutions[file_id.index()][imp_idx.index()]
            {
                let mut ns_chain: Vec<&str> = Vec::with_capacity(1 + rest.len());
                ns_chain.push(imported_name);
                ns_chain.extend_from_slice(rest);
                let mut visited = HashSet::new();
                if let Some(res) = self.resolve_submodule_step(
                    targets,
                    &ns_chain,
                    Some((file_id, ref_idx)),
                    0,
                    &mut visited,
                ) {
                    return Some(res);
                }
                if imp.specifier.contains("::") {
                    let segs: Vec<&str> = imp
                        .specifier
                        .split("::")
                        .filter(|s| !s.is_empty())
                        .collect();
                    for start in 1..segs.len() {
                        let mut full_chain: SmallVec<[&str; 8]> = SmallVec::new();
                        full_chain.extend_from_slice(&segs[start..]);
                        full_chain.extend_from_slice(&ns_chain);
                        let mut v2 = HashSet::new();
                        if let Some(res) = self.resolve_submodule_step(
                            targets,
                            &full_chain,
                            Some((file_id, ref_idx)),
                            0,
                            &mut v2,
                        ) {
                            return Some(res);
                        }
                    }
                }
                return None;
            }
        }
        None
    }

    fn resolve_namespace_chain(
        &self,
        file_id: FileId,
        imp_idx: kndo_model::ImportIdx,
        chain: &[&str],
        ref_idx: RefIdx,
    ) -> Option<Resolution> {
        let ef = &self.files[file_id.index()];
        let ImportShape::Namespace { local } = &ef.ir.imports[imp_idx.index()].shape else {
            return None;
        };
        let local_str = local.as_str();
        // Collect `imp_idx` plus any sibling namespace import sharing the same `local`
        // (e.g. `import pkg.mod_a` alongside `import pkg.mod_b` or `import pkg`), then evaluate
        // in strict priority order: exact module -> member on module -> strict prefix -> root export.
        let mut candidate_indices: SmallVec<[usize; 8]> = SmallVec::new();
        candidate_indices.push(imp_idx.index());
        for (i, imp) in ef.ir.imports.iter().enumerate() {
            if i != imp_idx.index()
                && matches!(&imp.shape, ImportShape::Namespace { local: other } if other == local)
            {
                candidate_indices.push(i);
            }
        }

        // Pass 1: exact module match (`chain == tail_segs`).
        for &cand_idx in &candidate_indices {
            let cand_imp = &ef.ir.imports[cand_idx];
            let Some(tail) = cand_imp
                .specifier
                .strip_prefix(local_str)
                .and_then(|rest| rest.strip_prefix('.'))
            else {
                continue;
            };
            let tail_segs: Vec<&str> = tail.split('.').collect();
            if chain == tail_segs.as_slice() {
                match &self.import_resolutions[file_id.index()][cand_idx] {
                    ImportResolution::Files(targets) => {
                        if self.file_value_of_targets[file_id.index()].contains(&ref_idx) {
                            return Some(Resolution::External);
                        }
                        let mut hits = SmallVec::new();
                        for &t in targets {
                            for syms in self.file_exports[t.index()].values() {
                                hits.extend(syms.iter().copied());
                            }
                            if hits.is_empty() {
                                hits.extend(self.file_top_symbols[t.index()].values().copied());
                            }
                        }
                        if !hits.is_empty() {
                            hits.sort();
                            hits.dedup();
                            return Some(Resolution::Project(hits));
                        } else if !targets.is_empty() {
                            return Some(Resolution::External);
                        }
                    }
                    ImportResolution::ExternalPackage(_)
                    | ImportResolution::Stdlib
                    | ImportResolution::Asset => return Some(Resolution::External),
                    ImportResolution::Unresolved => {}
                }
            }
        }

        // Pass 2: member on matched module (`chain.len() == tail_segs.len() + 1`).
        for &cand_idx in &candidate_indices {
            let cand_imp = &ef.ir.imports[cand_idx];
            let Some(tail) = cand_imp
                .specifier
                .strip_prefix(local_str)
                .and_then(|rest| rest.strip_prefix('.'))
            else {
                continue;
            };
            let tail_segs: Vec<&str> = tail.split('.').collect();
            if chain.len() == tail_segs.len() + 1 && chain[..tail_segs.len()] == *tail_segs {
                let member_name = chain[tail_segs.len()];
                return match &self.import_resolutions[file_id.index()][cand_idx] {
                    ImportResolution::Files(targets) => {
                        let mut hits = SmallVec::new();
                        let mut saw_external = false;
                        for &t in targets {
                            match self.resolve_export_outcome(t, member_name) {
                                ExportLookup::Project(h) => hits.extend(h),
                                ExportLookup::External => saw_external = true,
                                ExportLookup::NotFound => {}
                            }
                        }
                        if !hits.is_empty() {
                            hits.sort();
                            hits.dedup();
                            Some(Resolution::Project(hits))
                        } else if saw_external {
                            Some(Resolution::External)
                        } else {
                            Some(Resolution::Ambiguous {
                                reason: AmbiguityReason::UnresolvedName,
                                candidates: SmallVec::new(),
                            })
                        }
                    }
                    ImportResolution::ExternalPackage(_)
                    | ImportResolution::Stdlib
                    | ImportResolution::Asset => Some(Resolution::External),
                    ImportResolution::Unresolved => Some(Resolution::Ambiguous {
                        reason: AmbiguityReason::UnresolvedName,
                        candidates: SmallVec::new(),
                    }),
                };
            }
        }

        // Pass 3: strict package prefix (`chain.len() < tail_segs.len()`).
        for &cand_idx in &candidate_indices {
            let cand_imp = &ef.ir.imports[cand_idx];
            let Some(tail) = cand_imp
                .specifier
                .strip_prefix(local_str)
                .and_then(|rest| rest.strip_prefix('.'))
            else {
                continue;
            };
            let tail_segs: Vec<&str> = tail.split('.').collect();
            if chain.len() < tail_segs.len() && tail_segs[..chain.len()] == *chain {
                match &self.import_resolutions[file_id.index()][cand_idx] {
                    ImportResolution::Files(_)
                    | ImportResolution::ExternalPackage(_)
                    | ImportResolution::Stdlib
                    | ImportResolution::Asset => return Some(Resolution::External),
                    ImportResolution::Unresolved => {}
                }
            }
        }

        // Pass 4: root package export (`cand.specifier == local_str` for 1-segment `chain`,
        // or re-exported submodule namespace chains from a package-init file like `flask.json.dump`).
        if !chain.is_empty() {
            let member_name = chain[0];
            for &cand_idx in &candidate_indices {
                let cand_imp = &ef.ir.imports[cand_idx];
                if cand_idx != imp_idx.index() && cand_imp.specifier != local_str {
                    continue;
                }
                match &self.import_resolutions[file_id.index()][cand_idx] {
                    ImportResolution::Files(targets) => {
                        if chain.len() == 1 {
                            let mut hits = SmallVec::new();
                            let mut saw_external = false;
                            for &t in targets {
                                match self.resolve_export_outcome(t, member_name) {
                                    ExportLookup::Project(h) => hits.extend(h),
                                    ExportLookup::External => saw_external = true,
                                    ExportLookup::NotFound => {}
                                }
                            }
                            if !hits.is_empty() {
                                hits.sort();
                                hits.dedup();
                                return Some(Resolution::Project(hits));
                            } else if saw_external {
                                return Some(Resolution::External);
                            }
                        }
                        let mut visited = HashSet::new();
                        if let Some(sub_res) = self.resolve_submodule_step(
                            targets,
                            chain,
                            Some((file_id, ref_idx)),
                            0,
                            &mut visited,
                        ) {
                            return Some(sub_res);
                        }
                    }
                    ImportResolution::ExternalPackage(_)
                    | ImportResolution::Stdlib
                    | ImportResolution::Asset => return Some(Resolution::External),
                    ImportResolution::Unresolved => {}
                }
            }
        }
        None
    }

    fn resolve_via_import_submodule_chain(
        &self,
        file_id: FileId,
        imp_idx: kndo_model::ImportIdx,
        member_name: &str,
        targets: &[FileId],
    ) -> Option<Resolution> {
        let ef = &self.files[file_id.index()];
        let imp = &ef.ir.imports[imp_idx.index()];
        if !imp.specifier.contains("::") {
            return None;
        }
        let segs: Vec<&str> = imp
            .specifier
            .split("::")
            .filter(|s| !s.is_empty())
            .collect();
        if segs.len() < 2 {
            return None;
        }
        for start in 1..segs.len() {
            let mut chain: SmallVec<[&str; 6]> = SmallVec::new();
            chain.extend_from_slice(&segs[start..]);
            chain.push(member_name);
            let mut visited = HashSet::new();
            if let Some(res) = self.resolve_submodule_step(targets, &chain, None, 0, &mut visited) {
                return Some(res);
            }
        }
        None
    }

    fn resolve_submodule_step(
        &self,
        targets: &[FileId],
        chain: &[&str],
        caller_ref: Option<(FileId, RefIdx)>,
        depth: u8,
        visited: &mut HashSet<(FileId, SmolStr, usize)>,
    ) -> Option<Resolution> {
        if depth > 8 || chain.is_empty() {
            return None;
        }
        let (&head, rest) = chain.split_first()?;
        let mut direct_sub_targets: SmallVec<[FileId; 4]> = SmallVec::new();
        let mut reexport_hits: SmallVec<[SymbolId; 1]> = SmallVec::new();
        let mut saw_external = false;

        for &t in targets {
            if !visited.insert((t, SmolStr::new(head), rest.len())) {
                continue;
            }
            let tf = &self.files[t.index()];
            let sem = self.languages[tf.lang_idx].semantics();
            let is_pkg_init = sem.package_init_files.contains(&tf.path.file_name());
            for (imp_idx, imp) in tf.ir.imports.iter().enumerate() {
                let is_file_mount = tf.ir.imports.iter().any(|m| {
                    matches!(m.shape, ImportShape::Mount | ImportShape::TestMount)
                        && (m.span == imp.span || m.specifier == imp.specifier)
                });
                match &imp.shape {
                    ImportShape::Namespace { local }
                        if (is_pkg_init || is_file_mount) && local == head =>
                    {
                        match &self.import_resolutions[t.index()][imp_idx] {
                            ImportResolution::Files(sub_targets) => {
                                direct_sub_targets.extend(sub_targets.iter().copied());
                            }
                            ImportResolution::ExternalPackage(_)
                            | ImportResolution::Stdlib
                            | ImportResolution::Asset => saw_external = true,
                            ImportResolution::Unresolved => {}
                        }
                    }
                    ImportShape::Reexport(bs) => {
                        for b in bs {
                            if b.local != head {
                                continue;
                            }
                            match &self.import_resolutions[t.index()][imp_idx] {
                                ImportResolution::Files(sub_targets) => {
                                    if b.imported == "*" {
                                        direct_sub_targets.extend(sub_targets.iter().copied());
                                    } else {
                                        if rest.is_empty() {
                                            for &st in sub_targets {
                                                match self
                                                    .resolve_export_outcome(st, b.imported.as_str())
                                                {
                                                    ExportLookup::Project(h) => {
                                                        reexport_hits.extend(h)
                                                    }
                                                    ExportLookup::External => saw_external = true,
                                                    ExportLookup::NotFound => {}
                                                }
                                            }
                                        }
                                        let mut next_chain: SmallVec<[&str; 6]> = SmallVec::new();
                                        next_chain.push(b.imported.as_str());
                                        next_chain.extend_from_slice(rest);
                                        if let Some(sub_res) = self.resolve_submodule_step(
                                            sub_targets,
                                            &next_chain,
                                            caller_ref,
                                            depth + 1,
                                            visited,
                                        ) {
                                            match sub_res {
                                                Resolution::Project(h) => reexport_hits.extend(h),
                                                Resolution::External => saw_external = true,
                                                Resolution::Ambiguous { .. } => {}
                                            }
                                        }
                                    }
                                }
                                ImportResolution::ExternalPackage(_)
                                | ImportResolution::Stdlib
                                | ImportResolution::Asset => saw_external = true,
                                ImportResolution::Unresolved => {}
                            }
                        }
                    }
                    ImportShape::ReexportAll => {
                        if let ImportResolution::Files(sub_targets) =
                            &self.import_resolutions[t.index()][imp_idx]
                            && let Some(sub_res) = self.resolve_submodule_step(
                                sub_targets,
                                chain,
                                caller_ref,
                                depth + 1,
                                visited,
                            )
                        {
                            match sub_res {
                                Resolution::Project(h) => reexport_hits.extend(h),
                                Resolution::External => saw_external = true,
                                Resolution::Ambiguous { .. } => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        if !reexport_hits.is_empty() {
            reexport_hits.sort();
            reexport_hits.dedup();
            return Some(Resolution::Project(reexport_hits));
        }

        if !direct_sub_targets.is_empty() {
            if rest.is_empty() {
                if caller_ref
                    .is_some_and(|(cf, r)| self.file_value_of_targets[cf.index()].contains(&r))
                {
                    return Some(Resolution::External);
                }
                let mut hits = SmallVec::new();
                for &st in &direct_sub_targets {
                    for syms in self.file_exports[st.index()].values() {
                        hits.extend(syms.iter().copied());
                    }
                    if hits.is_empty() {
                        hits.extend(self.file_top_symbols[st.index()].values().copied());
                    }
                }
                if !hits.is_empty() {
                    hits.sort();
                    hits.dedup();
                    return Some(Resolution::Project(hits));
                }
                return Some(Resolution::External);
            }
            if rest.len() == 1 {
                let member = rest[0];
                let mut hits = SmallVec::new();
                let mut sub_ext = false;
                for &st in &direct_sub_targets {
                    match self.resolve_export_outcome(st, member) {
                        ExportLookup::Project(h) => hits.extend(h),
                        ExportLookup::External => sub_ext = true,
                        ExportLookup::NotFound => {}
                    }
                }
                if !hits.is_empty() {
                    hits.sort();
                    hits.dedup();
                    return Some(Resolution::Project(hits));
                } else if sub_ext {
                    return Some(Resolution::External);
                }
            }
            if let Some(res) = self.resolve_submodule_step(
                &direct_sub_targets,
                rest,
                caller_ref,
                depth + 1,
                visited,
            ) {
                return Some(res);
            }
        }

        if saw_external {
            Some(Resolution::External)
        } else {
            None
        }
    }

    /// When a relative submodule-style import (`from . import app` -> `.app`) fell back to a
    /// package-init file (`__init__.py`) because `app.py` does not exist, resolve `app` as an
    /// exported symbol of that package-init file and look up `member_name` on its type.
    fn resolve_package_init_symbol_fallback(
        &self,
        targets: &[FileId],
        specifier: &str,
        member_name: &str,
        arity: Option<u16>,
        prefer_callable: Option<bool>,
        scratch: &mut ResolveScratch,
    ) -> Option<Resolution> {
        let tail = specifier.rsplit('.').next().unwrap_or(specifier);
        if tail.is_empty() {
            return None;
        }
        for &t in targets {
            let tf = &self.files[t.index()];
            let sem = self.languages[tf.lang_idx].semantics();
            if !sem.package_init_files.contains(&tf.path.file_name()) {
                continue;
            }
            if tf.ir.namespace.last().map(SmolStr::as_str) == Some(tail) {
                continue;
            }
            if let ExportLookup::Project(syms) = self.resolve_export_outcome(t, tail) {
                let mut hits = SmallVec::new();
                let mut saw_external = false;
                for sid in syms {
                    match self.resolve_member_on_resolved_type(
                        self.type_of_symbol(sid, scratch),
                        member_name,
                        arity,
                        prefer_callable,
                    ) {
                        Resolution::Project(h) => hits.extend(h),
                        Resolution::External => saw_external = true,
                        Resolution::Ambiguous { .. } => {}
                    }
                }
                if !hits.is_empty() {
                    hits.sort();
                    hits.dedup();
                    return Some(Resolution::Project(hits));
                }
                if saw_external {
                    return Some(Resolution::External);
                }
            }
        }
        None
    }

    /// O(1) direct export lookup; allocates a cycle-guard set only when the file actually
    /// declares barrel re-exports (`export { x } from` / `export * from`).
    /// Falls back to visible type members in `file_id` (covering static/nested member imports).
    fn resolve_export_outcome(&self, file_id: FileId, name: &str) -> ExportLookup {
        if let Some(hits) = self.file_exports[file_id.index()].get(name) {
            return ExportLookup::Project(hits.clone());
        }
        if self.file_has_reexports[file_id.index()] {
            match self.resolve_export(file_id, name, &mut HashSet::new()) {
                ExportLookup::Project(reexp) => return ExportLookup::Project(reexp),
                ExportLookup::External => return ExportLookup::External,
                ExportLookup::NotFound => {}
            }
        }
        if let Some(member_hits) = self.file_member_exports[file_id.index()].get(name) {
            return ExportLookup::Project(member_hits.clone());
        }
        ExportLookup::NotFound
    }

    fn enclosing_owner_type(
        &self,
        file_id: FileId,
        enclosing: Option<DeclIdx>,
    ) -> Option<SymbolId> {
        let enc_decl = enclosing?;
        let enc_sid = SymbolId::new(file_id, enc_decl);
        if let Some(&ext_owner) = self.resolved_owner.get(&enc_sid) {
            return Some(ext_owner);
        }
        let sym = &self.files[file_id.index()].ir.symbols[enc_decl.index()];
        if let Some(owner_decl) = sym.owner {
            return Some(SymbolId::new(file_id, owner_decl));
        }
        if sym.kind.is_type_like() {
            return Some(enc_sid);
        }
        None
    }

    fn resolve_member_on_resolved_type(
        &self,
        resolved_ty: ResolvedType,
        member_name: &str,
        arity: Option<u16>,
        prefer_callable: Option<bool>,
    ) -> Resolution {
        match resolved_ty {
            ResolvedType::Project(type_ids) => {
                let mut hits = SmallVec::new();
                let mut saw_external = false;
                for tid in type_ids {
                    let m = self.lookup_member_on_type(tid, member_name, arity, prefer_callable);
                    if !m.is_empty() {
                        hits.extend(m);
                    } else if self.has_external_supertype(tid) {
                        saw_external = true;
                    } else if let Some(comp) =
                        self.lookup_companion_member(tid, member_name, arity, prefer_callable)
                    {
                        match comp {
                            Resolution::Project(ch) => hits.extend(ch),
                            Resolution::External => saw_external = true,
                            Resolution::Ambiguous { .. } => {}
                        }
                    }
                }
                if !hits.is_empty() {
                    hits.sort();
                    hits.dedup();
                    Resolution::Project(hits)
                } else if saw_external {
                    Resolution::External
                } else {
                    Resolution::Ambiguous {
                        reason: AmbiguityReason::UntypedReceiver,
                        candidates: SmallVec::new(),
                    }
                }
            }
            ResolvedType::ModuleNamespace(files) => {
                let mut hits = SmallVec::new();
                let mut saw_external = false;
                for f in files {
                    match self.resolve_export_outcome(f, member_name) {
                        ExportLookup::Project(h) => hits.extend(h),
                        ExportLookup::External => saw_external = true,
                        ExportLookup::NotFound => {}
                    }
                }
                if !hits.is_empty() {
                    hits.sort();
                    hits.dedup();
                    Resolution::Project(hits)
                } else if saw_external {
                    Resolution::External
                } else {
                    Resolution::Ambiguous {
                        reason: AmbiguityReason::UnresolvedName,
                        candidates: SmallVec::new(),
                    }
                }
            }
            ResolvedType::External => Resolution::External,
            ResolvedType::Unknown => Resolution::Ambiguous {
                reason: AmbiguityReason::UntypedReceiver,
                candidates: SmallVec::new(),
            },
        }
    }

    /// Resolve companion value-position members when a type-like symbol (`interface Foo`)
    /// shares its name with a value binding (`const Foo: Constructor<Foo>`).
    fn lookup_companion_member(
        &self,
        type_id: SymbolId,
        member_name: &str,
        arity: Option<u16>,
        prefer_callable: Option<bool>,
    ) -> Option<Resolution> {
        let ef = &self.files[type_id.file.index()];
        let sym = &ef.ir.symbols[type_id.index.index()];
        if !sym.kind.is_type_like() || sym.owner.is_some() || sym.owner_type.is_some() {
            return None;
        }
        for (i, s) in ef.ir.symbols.iter().enumerate() {
            if s.owner.is_none()
                && s.owner_type.is_none()
                && !s.kind.is_type_like()
                && s.name == sym.name
                && let Some(dt) = &s.declared_type
            {
                let comp_sid = SymbolId::new(type_id.file, DeclIdx(i as u32));
                if comp_sid == type_id {
                    continue;
                }
                match self.resolve_type_expr(type_id.file, dt) {
                    ResolvedType::Project(cids) => {
                        let mut hits = SmallVec::new();
                        let mut saw_ext = false;
                        for cid in cids {
                            if cid == type_id {
                                continue;
                            }
                            let m = self.lookup_member_on_type(
                                cid,
                                member_name,
                                arity,
                                prefer_callable,
                            );
                            if !m.is_empty() {
                                hits.extend(m);
                            } else if self.has_external_supertype(cid) {
                                saw_ext = true;
                            }
                        }
                        if !hits.is_empty() {
                            hits.sort();
                            hits.dedup();
                            return Some(Resolution::Project(hits));
                        }
                        if saw_ext {
                            return Some(Resolution::External);
                        }
                    }
                    ResolvedType::ModuleNamespace(files) => {
                        let mut hits = SmallVec::new();
                        let mut saw_ext = false;
                        for f in files {
                            match self.resolve_export_outcome(f, member_name) {
                                ExportLookup::Project(h) => hits.extend(h),
                                ExportLookup::External => saw_ext = true,
                                ExportLookup::NotFound => {}
                            }
                        }
                        if !hits.is_empty() {
                            hits.sort();
                            hits.dedup();
                            return Some(Resolution::Project(hits));
                        }
                        if saw_ext {
                            return Some(Resolution::External);
                        }
                    }
                    ResolvedType::External => return Some(Resolution::External),
                    ResolvedType::Unknown => {}
                }
            }
        }
        None
    }

    /// Resolve the resulting value type of an expression reference, transparently unwrapping
    /// language-declared wrapper methods (e.g. `.unwrap()`, `.clone()`, `.iter()`, `.orElse()`)
    /// when the reference does not resolve to a project-defined symbol with its own return type.
    fn type_of_ref(
        &self,
        file_id: FileId,
        ref_idx: RefIdx,
        scratch: &mut ResolveScratch,
    ) -> ResolvedType {
        let ef = &self.files[file_id.index()];
        let lang = self.languages[ef.lang_idx].as_ref();
        let r = &ef.ir.references[ref_idx.index()];
        let is_wrapper = lang
            .transparent_member_wrappers()
            .contains(&r.name.as_str());

        let mut resolved_ext = false;
        let mut resolved_fallback_ext = false;
        match self.resolve_ref(file_id, ref_idx, scratch) {
            Resolution::Project(targets) => {
                let is_member_ref = r.kind == kndo_model::RefKind::Member;
                let member_name = r.name.clone();
                let mut tids = SmallVec::new();
                let mut saw_ext = false;
                for t in targets {
                    let resolved = if is_member_ref {
                        let t_sym = &self.files[t.file.index()].ir.symbols[t.index.index()];
                        if !t_sym.kind.is_callable()
                            && let Some(param) = t_sym.params.iter().find(|p| p.name == member_name)
                            && let Some(pty) = &param.ty
                        {
                            self.resolve_type_expr(t.file, pty)
                        } else {
                            self.type_of_symbol(t, scratch)
                        }
                    } else {
                        self.type_of_symbol(t, scratch)
                    };
                    match resolved {
                        ResolvedType::Project(ts) => tids.extend(ts),
                        ResolvedType::ModuleNamespace(fs) => {
                            return ResolvedType::ModuleNamespace(fs);
                        }
                        ResolvedType::External => saw_ext = true,
                        ResolvedType::Unknown => {}
                    }
                }
                if !tids.is_empty() {
                    tids.sort();
                    tids.dedup();
                    return ResolvedType::Project(tids);
                }
                if saw_ext {
                    resolved_ext = true;
                }
            }
            Resolution::External => {
                if is_wrapper
                    && matches!(
                        r.receiver,
                        Receiver::ValueOf(_) | Receiver::ElementOf(_) | Receiver::Type(_)
                    )
                {
                    resolved_fallback_ext = true;
                } else {
                    resolved_ext = true;
                }
            }
            Resolution::Ambiguous { .. } => {}
        }

        if is_wrapper {
            let recv = r.receiver.clone();
            // First try extracting an inner generic element type (e.g. `Option<Client>.unwrap()` -> `Client`),
            // then fall back to preserving the receiver's own type (e.g. `self.0.lock().unwrap()` -> `Inner`).
            // Only accept `External` after both checks fail to yield a `Project` type, so multi-step
            // wrapper chains (`.lock().unwrap()`, `.as_ref().cloned()`) never drop the inner project type,
            // and wrapper fallbacks on untyped receivers stay `Unknown` so `inferred_ref_types` can run.
            let unwrapped = self.element_type_of_receiver(file_id, &recv, scratch);
            if matches!(unwrapped, ResolvedType::Project(_)) {
                return unwrapped;
            }
            let same = self.type_of_receiver(file_id, &recv, scratch);
            if matches!(same, ResolvedType::Project(_)) {
                return same;
            }
            if matches!(unwrapped, ResolvedType::External) || matches!(same, ResolvedType::External)
            {
                return ResolvedType::External;
            }
            if resolved_fallback_ext {
                return ResolvedType::Unknown;
            }
        }

        if resolved_ext {
            ResolvedType::External
        } else {
            ResolvedType::Unknown
        }
    }

    fn type_of_receiver(
        &self,
        file_id: FileId,
        recv: &Receiver,
        scratch: &mut ResolveScratch,
    ) -> ResolvedType {
        match recv {
            Receiver::Type(ty) => self.resolve_type_expr(file_id, ty),
            Receiver::ValueOf(inner) => self.type_of_ref(file_id, *inner, scratch),
            Receiver::ElementOf(inner) => self.element_type_of_ref(file_id, *inner, scratch),
            Receiver::SelfType(Some(owner_decl)) => {
                let sym = SymbolId::new(file_id, *owner_decl);
                let tid = self.resolved_owner.get(&sym).copied().unwrap_or(sym);
                let mut v = SmallVec::new();
                v.push(tid);
                ResolvedType::Project(v)
            }
            Receiver::UntypedLocal(local_id) => {
                if let Some(tids) = self.inferred_local_types.get(&(file_id, *local_id)) {
                    ResolvedType::Project(tids.clone())
                } else {
                    ResolvedType::Unknown
                }
            }
            _ => ResolvedType::Unknown,
        }
    }

    fn element_type_of_receiver(
        &self,
        file_id: FileId,
        recv: &Receiver,
        scratch: &mut ResolveScratch,
    ) -> ResolvedType {
        match recv {
            Receiver::Type(ty) => self.resolve_element_of_type_expr(file_id, ty),
            Receiver::ValueOf(inner) => self.element_type_of_ref(file_id, *inner, scratch),
            Receiver::ElementOf(inner) => self.element_type_of_ref(file_id, *inner, scratch),
            _ => ResolvedType::Unknown,
        }
    }

    /// Resolve the element type yielded when iterating or unwrapping `coll_ref`
    /// (e.g. `Vec<GraphFile>` -> `GraphFile`, `Option<Client>` -> `Client`, `HashMap<K, V>` -> `V`).
    fn element_type_of_ref(
        &self,
        file_id: FileId,
        coll_ref: RefIdx,
        scratch: &mut ResolveScratch,
    ) -> ResolvedType {
        let ef = &self.files[file_id.index()];
        let lang = self.languages[ef.lang_idx].as_ref();
        let r = &ef.ir.references[coll_ref.index()];
        if lang
            .transparent_member_wrappers()
            .contains(&r.name.as_str())
        {
            let recv = r.receiver.clone();
            let elem = self.element_type_of_receiver(file_id, &recv, scratch);
            if !matches!(elem, ResolvedType::Unknown) {
                return elem;
            }
        }
        match self.resolve_ref(file_id, coll_ref, scratch) {
            Resolution::Project(targets) => {
                let mut tids = SmallVec::new();
                let mut saw_ext = false;
                for t in targets {
                    match self.element_type_of_symbol(t) {
                        ResolvedType::Project(ts) => tids.extend(ts),
                        ResolvedType::External => saw_ext = true,
                        ResolvedType::Unknown | ResolvedType::ModuleNamespace(_) => {}
                    }
                }
                if !tids.is_empty() {
                    tids.sort();
                    tids.dedup();
                    ResolvedType::Project(tids)
                } else if saw_ext {
                    ResolvedType::External
                } else {
                    ResolvedType::Unknown
                }
            }
            Resolution::External => ResolvedType::External,
            Resolution::Ambiguous { .. } => ResolvedType::Unknown,
        }
    }

    fn element_type_of_symbol(&self, sid: SymbolId) -> ResolvedType {
        let sym = &self.files[sid.file.index()].ir.symbols[sid.index.index()];
        let ty_opt = if sym.kind.is_callable() {
            sym.return_type.as_ref()
        } else {
            sym.declared_type.as_ref()
        };
        let Some(ty) = ty_opt else {
            return ResolvedType::Unknown;
        };
        let elem = if ty.kind == TypeExprKind::Map {
            ty.args.last()
        } else {
            ty.args.first()
        };
        if let Some(inner) = elem {
            if inner.kind == TypeExprKind::SelfType
                && let Some(owner_id) = self
                    .resolved_owner
                    .get(&sid)
                    .copied()
                    .or_else(|| sym.owner.map(|o| SymbolId::new(sid.file, o)))
            {
                let mut v = SmallVec::new();
                v.push(owner_id);
                return ResolvedType::Project(v);
            }
            return self.resolve_type_expr(sid.file, inner);
        }
        // Slice/array types (`&[T]`, `[T; N]`, `T[]`) store their element type directly in `ty.name`
        // with `kind == Array` and empty `args`.
        if ty.kind == TypeExprKind::Array && !ty.name.is_empty() {
            let mut elem_ty = ty.clone();
            elem_ty.kind = TypeExprKind::Named;
            return self.resolve_type_expr(sid.file, &elem_ty);
        }
        ResolvedType::Unknown
    }

    fn resolve_element_of_type_expr(&self, file_id: FileId, ty: &TypeExpr) -> ResolvedType {
        let elem = if ty.kind == TypeExprKind::Map {
            ty.args.last()
        } else {
            ty.args.first()
        };
        if let Some(inner) = elem {
            return self.resolve_type_expr(file_id, inner);
        }
        if ty.kind == TypeExprKind::Array && !ty.name.is_empty() {
            let mut elem_ty = ty.clone();
            elem_ty.kind = TypeExprKind::Named;
            return self.resolve_type_expr(file_id, &elem_ty);
        }
        ResolvedType::Unknown
    }

    /// Look up an exported symbol in `file_id`, following `export { x } from` and `export * from`
    /// barrel chains (including external/stdlib re-exports) with cycle protection.
    fn resolve_export(
        &self,
        file_id: FileId,
        name: &str,
        visited: &mut HashSet<FileId>,
    ) -> ExportLookup {
        if !visited.insert(file_id) {
            return ExportLookup::NotFound;
        }
        // 1. Direct top-level declarations in this file (O(1) pre-indexed).
        if let Some(hits) = self.file_exports[file_id.index()].get(name) {
            return ExportLookup::Project(hits.clone());
        }
        if !self.file_has_reexports[file_id.index()] {
            return ExportLookup::NotFound;
        }

        let ef = &self.files[file_id.index()];
        let mut out = SmallVec::new();
        let mut saw_external = false;

        // 2. Follow explicit re-exports (`export { a as b } from './c'`) & barrel `export * from`.
        for (i, imp) in ef.ir.imports.iter().enumerate() {
            let res = &self.import_resolutions[file_id.index()][i];
            match &imp.shape {
                ImportShape::Reexport(bs) => {
                    for b in bs {
                        if b.local == name {
                            match res {
                                ImportResolution::Files(targets) => {
                                    if b.imported == "*" {
                                        for &t in targets {
                                            for syms in self.file_exports[t.index()].values() {
                                                out.extend(syms.iter().copied());
                                            }
                                            if out.is_empty() {
                                                out.extend(
                                                    self.file_top_symbols[t.index()]
                                                        .values()
                                                        .copied(),
                                                );
                                            }
                                        }
                                        if out.is_empty() && !targets.is_empty() {
                                            saw_external = true;
                                        }
                                    } else {
                                        for &t in targets {
                                            match self.resolve_export(
                                                t,
                                                b.imported.as_str(),
                                                visited,
                                            ) {
                                                ExportLookup::Project(hits) => out.extend(hits),
                                                ExportLookup::External => saw_external = true,
                                                ExportLookup::NotFound => {}
                                            }
                                        }
                                    }
                                }
                                ImportResolution::ExternalPackage(_)
                                | ImportResolution::Stdlib
                                | ImportResolution::Asset => {
                                    saw_external = true;
                                }
                                ImportResolution::Unresolved => {}
                            }
                        }
                    }
                }
                ImportShape::ReexportAll => match res {
                    ImportResolution::Files(targets) => {
                        for &t in targets {
                            match self.resolve_export(t, name, visited) {
                                ExportLookup::Project(hits) => out.extend(hits),
                                ExportLookup::External => saw_external = true,
                                ExportLookup::NotFound => {}
                            }
                        }
                    }
                    ImportResolution::ExternalPackage(_)
                    | ImportResolution::Stdlib
                    | ImportResolution::Asset => {
                        saw_external = true;
                    }
                    ImportResolution::Unresolved => {}
                },
                _ => {}
            }
        }
        if !out.is_empty() {
            ExportLookup::Project(out)
        } else if saw_external {
            ExportLookup::External
        } else {
            ExportLookup::NotFound
        }
    }

    fn resolve_member_on_type_expr_at(
        &self,
        file_id: FileId,
        ty_expr: &TypeExpr,
        member_name: &str,
        arity: Option<u16>,
        prefer_callable: Option<bool>,
        ref_span: Option<kndo_model::Span>,
    ) -> Resolution {
        let ef = &self.files[file_id.index()];
        let cross_ext = self.languages[ef.lang_idx]
            .semantics()
            .cross_import_extensions;
        // Array/slice types (`T[]`, `[]T`) carry builtin array methods (`.length`, `.map`, `.slice`, ...).
        if ty_expr.kind == TypeExprKind::Array {
            if cross_ext {
                let ext_hits = self.lookup_external_extension(
                    file_id,
                    ty_expr.qualifier.as_deref(),
                    ty_expr.name.as_str(),
                    member_name,
                    arity,
                );
                if !ext_hits.is_empty() {
                    return Resolution::Project(ext_hits);
                }
                if ty_expr.qualifier.is_none()
                    && let Some(ext_hits) =
                        self.resolve_external_extension_for_chain(file_id, None, member_name, arity)
                {
                    return Resolution::Project(ext_hits);
                }
            }
            return Resolution::External;
        }
        match self.resolve_type_expr_at(file_id, ty_expr, ref_span, 0) {
            ResolvedType::Project(type_ids) => {
                let mut hits = SmallVec::new();
                let mut saw_external = false;
                for tid in type_ids {
                    let m = self.lookup_member_on_type(tid, member_name, arity, prefer_callable);
                    if !m.is_empty() {
                        hits.extend(m);
                    } else if self.has_external_supertype(tid) {
                        saw_external = true;
                    } else if let Some(comp) =
                        self.lookup_companion_member(tid, member_name, arity, prefer_callable)
                    {
                        match comp {
                            Resolution::Project(ch) => hits.extend(ch),
                            Resolution::External => saw_external = true,
                            Resolution::Ambiguous { .. } => {}
                        }
                    }
                }
                if !hits.is_empty() {
                    hits.sort();
                    hits.dedup();
                    Resolution::Project(hits)
                } else if saw_external {
                    Resolution::External
                } else {
                    Resolution::Ambiguous {
                        reason: AmbiguityReason::UntypedReceiver,
                        candidates: SmallVec::new(),
                    }
                }
            }
            ResolvedType::ModuleNamespace(files) => {
                let mut hits = SmallVec::new();
                let mut saw_external = false;
                for f in files {
                    match self.resolve_export_outcome(f, member_name) {
                        ExportLookup::Project(h) => hits.extend(h),
                        ExportLookup::External => saw_external = true,
                        ExportLookup::NotFound => {}
                    }
                }
                if !hits.is_empty() {
                    hits.sort();
                    hits.dedup();
                    Resolution::Project(hits)
                } else if saw_external {
                    Resolution::External
                } else {
                    Resolution::Ambiguous {
                        reason: AmbiguityReason::UnresolvedName,
                        candidates: SmallVec::new(),
                    }
                }
            }
            ResolvedType::External => {
                if cross_ext {
                    let ext_hits = self.lookup_external_extension(
                        file_id,
                        ty_expr.qualifier.as_deref(),
                        ty_expr.name.as_str(),
                        member_name,
                        arity,
                    );
                    if !ext_hits.is_empty() {
                        return Resolution::Project(ext_hits);
                    }
                    if ty_expr.qualifier.is_none()
                        && let Some(ext_hits) = self.resolve_external_extension_for_chain(
                            file_id,
                            None,
                            member_name,
                            arity,
                        )
                    {
                        return Resolution::Project(ext_hits);
                    }
                }
                Resolution::External
            }
            ResolvedType::Unknown => {
                if cross_ext {
                    let ext_hits = self.lookup_external_extension(
                        file_id,
                        ty_expr.qualifier.as_deref(),
                        ty_expr.name.as_str(),
                        member_name,
                        arity,
                    );
                    if !ext_hits.is_empty() {
                        return Resolution::Project(ext_hits);
                    }
                }
                Resolution::Ambiguous {
                    reason: AmbiguityReason::UntypedReceiver,
                    candidates: SmallVec::new(),
                }
            }
        }
    }

    fn type_of_symbol(&self, sid: SymbolId, scratch: &mut ResolveScratch) -> ResolvedType {
        if !scratch.in_progress_types.insert(sid) {
            return ResolvedType::Unknown;
        }
        let res = self.compute_type_of_symbol(sid, scratch);
        scratch.in_progress_types.remove(&sid);
        res
    }

    fn compute_type_of_symbol(&self, sid: SymbolId, scratch: &mut ResolveScratch) -> ResolvedType {
        let ef = &self.files[sid.file.index()];
        let sym = &ef.ir.symbols[sid.index.index()];

        if sym.kind.is_type_like() {
            // For type aliases (`type MyAlias = OtherType`), resolve the RHS if it's a named type!
            if let Some(aliased) = &sym.declared_type
                && !aliased.is_unknown()
                && aliased.name != sym.name
                && self.type_members.get(&sid).is_none_or(Vec::is_empty)
            {
                let aliased = aliased.clone();
                let target = self.resolve_type_expr(sid.file, &aliased);
                if !matches!(target, ResolvedType::Unknown) {
                    return target;
                }
            }
            let mut v = SmallVec::new();
            v.push(sid);
            return ResolvedType::Project(v);
        }

        if sym.kind.is_callable() {
            if let Some(ret) = &sym.return_type {
                let ret = ret.clone();
                if ret.kind == TypeExprKind::SelfType
                    && let Some(owner_id) = self
                        .resolved_owner
                        .get(&sid)
                        .copied()
                        .or_else(|| sym.owner.map(|o| SymbolId::new(sid.file, o)))
                {
                    let mut v = SmallVec::new();
                    v.push(owner_id);
                    return ResolvedType::Project(v);
                }
                return self.resolve_type_expr(sid.file, &ret);
            }
            return ResolvedType::Unknown;
        }

        if let Some(decl_ty) = &sym.declared_type {
            let decl_ty = decl_ty.clone();
            return self.resolve_type_expr(sid.file, &decl_ty);
        }

        // Non-callable symbols carrying named/positional payload fields (e.g. struct-like enum
        // variants) act as their own field container during pattern destructuring.
        if sym.kind == kndo_model::SymbolKind::EnumVariant && !sym.params.is_empty() {
            let mut v = SmallVec::new();
            v.push(sid);
            return ResolvedType::Project(v);
        }

        if let Some(init_ref) = sym.init_ref {
            match self.resolve_ref(sid.file, init_ref, scratch) {
                Resolution::Project(targets) => {
                    let mut tids = SmallVec::new();
                    let mut saw_ext = false;
                    for t in targets {
                        match self.type_of_symbol(t, scratch) {
                            ResolvedType::Project(ts) => tids.extend(ts),
                            ResolvedType::ModuleNamespace(fs) => {
                                return ResolvedType::ModuleNamespace(fs);
                            }
                            ResolvedType::External => saw_ext = true,
                            ResolvedType::Unknown => {}
                        }
                    }
                    if !tids.is_empty() {
                        tids.sort();
                        tids.dedup();
                        return ResolvedType::Project(tids);
                    }
                    if saw_ext {
                        return ResolvedType::External;
                    }
                }
                Resolution::External => return ResolvedType::External,
                Resolution::Ambiguous { .. } => {}
            }
        }

        ResolvedType::Unknown
    }

    fn resolve_type_expr(&self, file_id: FileId, ty: &TypeExpr) -> ResolvedType {
        self.resolve_type_expr_at(file_id, ty, None, 0)
    }

    fn resolve_type_expr_depth(&self, file_id: FileId, ty: &TypeExpr, depth: u8) -> ResolvedType {
        self.resolve_type_expr_at(file_id, ty, None, depth)
    }

    fn resolve_type_expr_at(
        &self,
        file_id: FileId,
        ty: &TypeExpr,
        ref_span: Option<kndo_model::Span>,
        depth: u8,
    ) -> ResolvedType {
        if depth > 12 || ty.is_unknown() {
            return ResolvedType::Unknown;
        }
        if matches!(
            ty.kind,
            TypeExprKind::Builtin | TypeExprKind::Map | TypeExprKind::Function
        ) {
            return ResolvedType::External;
        }
        if ty.kind == TypeExprKind::Intersection {
            let mut hits = SmallVec::new();
            let mut saw_external = false;
            for member in &ty.args {
                match self.resolve_type_expr_depth(file_id, member, depth + 1) {
                    ResolvedType::Project(ids) => hits.extend(ids),
                    ResolvedType::External => saw_external = true,
                    ResolvedType::Unknown | ResolvedType::ModuleNamespace(_) => {}
                }
            }
            if !hits.is_empty() {
                hits.sort();
                hits.dedup();
                return ResolvedType::Project(hits);
            }
            return if saw_external {
                ResolvedType::External
            } else {
                ResolvedType::Unknown
            };
        }
        let ef = &self.files[file_id.index()];
        let lang = self.languages[ef.lang_idx].as_ref();
        let sem = lang.semantics();

        // 1. Qualified type (`pkg.Type`, `Module.Outer.Inner`): resolve through namespace, glob,
        //    implicit dependency roots, or nested static member types.
        if let Some(qual) = &ty.qualifier {
            let mut matched_ns = false;
            for (i, imp) in ef.ir.imports.iter().enumerate() {
                let matches_qual = match &imp.shape {
                    ImportShape::Namespace { local } => {
                        local == qual
                            || (sem.namespace_is_value
                                && imp.specifier == *qual
                                && imp
                                    .specifier
                                    .strip_prefix(local.as_str())
                                    .is_some_and(|r| r.starts_with('.')))
                    }
                    ImportShape::Glob => {
                        imp.specifier == *qual
                            || imp.specifier.split('.').next() == Some(qual.as_str())
                    }
                    ImportShape::Bindings(bs) | ImportShape::Reexport(bs)
                        if sem.namespace_is_value =>
                    {
                        bs.iter().any(|b| b.local == qual.as_str())
                    }
                    _ => false,
                };
                if matches_qual {
                    match &self.import_resolutions[file_id.index()][i] {
                        ImportResolution::Files(targets) => {
                            let mut hits = SmallVec::new();
                            let mut saw_external = false;
                            if let ImportShape::Bindings(bs) | ImportShape::Reexport(bs) =
                                &imp.shape
                            {
                                let imported_name = bs
                                    .iter()
                                    .find(|b| b.local == qual.as_str())
                                    .map_or(qual.as_str(), |b| b.imported.as_str());
                                let mut visited = HashSet::new();
                                if let Some(res) = self.resolve_submodule_step(
                                    targets,
                                    &[imported_name, ty.name.as_str()],
                                    None,
                                    0,
                                    &mut visited,
                                ) {
                                    match res {
                                        Resolution::Project(h) => return ResolvedType::Project(h),
                                        Resolution::External => return ResolvedType::External,
                                        Resolution::Ambiguous { .. } => {}
                                    }
                                }
                            } else {
                                for &t in targets {
                                    match self.resolve_export_outcome(t, ty.name.as_str()) {
                                        ExportLookup::Project(h) => hits.extend(h),
                                        ExportLookup::External => saw_external = true,
                                        ExportLookup::NotFound => {}
                                    }
                                }
                            }
                            if !hits.is_empty() {
                                hits.sort();
                                hits.dedup();
                                return ResolvedType::Project(hits);
                            }
                            if saw_external {
                                return ResolvedType::External;
                            }
                            if matches!(imp.shape, ImportShape::Namespace { .. }) {
                                matched_ns = true;
                            }
                        }
                        ImportResolution::ExternalPackage(_)
                        | ImportResolution::Stdlib
                        | ImportResolution::Asset => return ResolvedType::External,
                        ImportResolution::Unresolved => {
                            if matches!(imp.shape, ImportShape::Namespace { .. }) {
                                matched_ns = true;
                            }
                        }
                    }
                }
            }
            // Dotted namespace/reexport qualifier (`core.util.Foo` -> `core` + `["util", "Foo"]`).
            if sem.namespace_is_value && qual.contains('.') {
                let mut parts: Vec<&str> = qual.split('.').collect();
                let root = parts[0];
                parts.push(ty.name.as_str());
                let tail = &parts[1..];
                for (i, imp) in ef.ir.imports.iter().enumerate() {
                    if let ImportShape::Namespace { local } = &imp.shape
                        && local == root
                    {
                        match &self.import_resolutions[file_id.index()][i] {
                            ImportResolution::Files(targets) => {
                                let mut visited = HashSet::new();
                                if let Some(res) = self.resolve_submodule_step(
                                    targets,
                                    tail,
                                    None,
                                    0,
                                    &mut visited,
                                ) {
                                    match res {
                                        Resolution::Project(h) => return ResolvedType::Project(h),
                                        Resolution::External => return ResolvedType::External,
                                        Resolution::Ambiguous { .. } => {}
                                    }
                                }
                            }
                            ImportResolution::ExternalPackage(_)
                            | ImportResolution::Stdlib
                            | ImportResolution::Asset => return ResolvedType::External,
                            ImportResolution::Unresolved => {}
                        }
                    }
                }
            }
            if matched_ns {
                return ResolvedType::Unknown;
            }
            if sem.implicit_dependency_roots
                && let Some(entries) = self.workspace_unit_entries.get(qual.as_str())
            {
                let mut hits = SmallVec::new();
                let mut saw_external = false;
                for &entry_fid in entries {
                    match self.resolve_export_outcome(entry_fid, ty.name.as_str()) {
                        ExportLookup::Project(h) => hits.extend(h),
                        ExportLookup::External => saw_external = true,
                        ExportLookup::NotFound => {}
                    }
                }
                if !hits.is_empty() {
                    hits.sort();
                    hits.dedup();
                    return ResolvedType::Project(hits);
                }
                if saw_external {
                    return ResolvedType::External;
                }
            }
            if self.is_builtin_type(lang, qual.as_str())
                || self.is_builtin_value(lang, qual.as_str())
            {
                return ResolvedType::External;
            }
            // Nested static/member type (`Outer.Inner`, `Module.Outer.Inner`, `A::B::C`).
            let outer_ty = if let Some((prefix_q, prefix_n)) = qual.rsplit_once("::") {
                TypeExpr::qualified(prefix_q, prefix_n)
            } else if let Some((prefix_q, prefix_n)) = qual.rsplit_once('.') {
                TypeExpr::qualified(prefix_q, prefix_n)
            } else {
                TypeExpr::named(qual.clone())
            };
            match self.resolve_type_expr_depth(file_id, &outer_ty, depth + 1) {
                ResolvedType::Project(outers) => {
                    let mut hits = SmallVec::new();
                    let mut visited = HashSet::new();
                    for outer_id in outers {
                        hits.extend(self.lookup_member_on_type_guarded(
                            outer_id,
                            ty.name.as_str(),
                            None,
                            None,
                            &mut visited,
                            depth + 1,
                        ));
                    }
                    if !hits.is_empty() {
                        hits.sort();
                        hits.dedup();
                        return ResolvedType::Project(hits);
                    }
                }
                ResolvedType::ModuleNamespace(files) => {
                    let mut hits = SmallVec::new();
                    let mut saw_ext = false;
                    for f in files {
                        match self.resolve_export_outcome(f, ty.name.as_str()) {
                            ExportLookup::Project(h) => hits.extend(h),
                            ExportLookup::External => saw_ext = true,
                            ExportLookup::NotFound => {}
                        }
                    }
                    if !hits.is_empty() {
                        hits.sort();
                        hits.dedup();
                        return ResolvedType::Project(hits);
                    }
                    if saw_ext {
                        return ResolvedType::External;
                    }
                }
                ResolvedType::External => return ResolvedType::External,
                ResolvedType::Unknown => {}
            }
            return ResolvedType::External;
        }

        // 2. Same-file type declaration (function-scoped local type first if `ref_span` is given,
        //    then top-level, then nested inner types).
        //    Checked BEFORE builtins so project types like `struct Read`, `struct Debug`,
        //    or `struct Error` shadow stdlib/prelude types of the same name.
        if let Some(sp) = ref_span
            && let Some(fn_span) = ef
                .ir
                .symbols
                .iter()
                .filter(|s| s.kind.is_callable() && s.span.encloses(sp))
                .map(|s| s.span)
                .min_by_key(|s| s.end - s.start)
            && let Some((ti, _)) = ef.ir.symbols.iter().enumerate().find(|(_, s)| {
                s.kind.is_type_like()
                    && s.name == ty.name
                    && fn_span.encloses(s.span)
                    && s.span != fn_span
            })
        {
            let mut v = SmallVec::new();
            v.push(SymbolId::new(file_id, DeclIdx(ti as u32)));
            return ResolvedType::Project(v);
        }
        if let Some(&sid) = self.file_top_symbols[file_id.index()].get(ty.name.as_str()) {
            let sym = &ef.ir.symbols[sid.index.index()];
            if sym.kind.is_type_like() {
                let mut v = SmallVec::new();
                v.push(sid);
                return ResolvedType::Project(v);
            }
            if let Some((ti, _)) = ef.ir.symbols.iter().enumerate().find(|(_, s)| {
                s.owner.is_none()
                    && s.owner_type.is_none()
                    && s.kind.is_type_like()
                    && s.name == ty.name
            }) {
                let mut v = SmallVec::new();
                v.push(SymbolId::new(file_id, DeclIdx(ti as u32)));
                return ResolvedType::Project(v);
            }
            if let Some(dt) = &sym.declared_type {
                return self.resolve_type_expr_depth(file_id, dt, depth + 1);
            }
            if sym.init_ref.is_some() {
                let resolved = self.type_of_symbol(sid, &mut ResolveScratch::default());
                if !matches!(resolved, ResolvedType::Unknown) {
                    return resolved;
                }
            }
            let mut v = SmallVec::new();
            v.push(sid);
            return ResolvedType::Project(v);
        }
        if let Some(nested) = self.file_member_exports[file_id.index()].get(ty.name.as_str()) {
            let nested_types: SmallVec<[SymbolId; 1]> = nested
                .iter()
                .copied()
                .filter(|&sid| ef.ir.symbols[sid.index.index()].kind.is_type_like())
                .collect();
            if !nested_types.is_empty() {
                return ResolvedType::Project(nested_types);
            }
        }

        // 3. Explicit imported (or re-exported) type binding in this file (also shadows builtins!).
        for (i, imp) in ef.ir.imports.iter().enumerate() {
            match &imp.shape {
                ImportShape::Bindings(bs) | ImportShape::Reexport(bs) => {
                    if let Some(b) = bs.iter().find(|b| b.local == ty.name) {
                        return match &self.import_resolutions[file_id.index()][i] {
                            ImportResolution::Files(targets) => {
                                let mut hits = SmallVec::new();
                                let mut saw_external = false;
                                for &t in targets {
                                    match self.resolve_export_outcome(t, b.imported.as_str()) {
                                        ExportLookup::Project(h) => hits.extend(h),
                                        ExportLookup::External => saw_external = true,
                                        ExportLookup::NotFound => {}
                                    }
                                }
                                if !hits.is_empty() {
                                    hits.sort();
                                    hits.dedup();
                                    ResolvedType::Project(hits)
                                } else if saw_external {
                                    ResolvedType::External
                                } else if let Some(sub_res) = self
                                    .resolve_via_import_submodule_chain(
                                        file_id,
                                        kndo_model::ImportIdx(i as u32),
                                        b.imported.as_str(),
                                        targets,
                                    )
                                {
                                    match sub_res {
                                        Resolution::Project(h) => ResolvedType::Project(h),
                                        Resolution::External => ResolvedType::External,
                                        Resolution::Ambiguous { .. } => ResolvedType::Unknown,
                                    }
                                } else {
                                    ResolvedType::Unknown
                                }
                            }
                            ImportResolution::ExternalPackage(_)
                            | ImportResolution::Stdlib
                            | ImportResolution::Asset => ResolvedType::External,
                            ImportResolution::Unresolved => ResolvedType::Unknown,
                        };
                    }
                }
                ImportShape::Namespace { local } if local == &ty.name => {
                    return match &self.import_resolutions[file_id.index()][i] {
                        ImportResolution::Files(targets) => {
                            if sem.namespace_is_value
                                && let Some(tail) =
                                    imp.specifier.rsplit('.').next().filter(|s| !s.is_empty())
                            {
                                let mut hits = SmallVec::new();
                                let mut saw_external = false;
                                let mut all_pkg_init_fallback = !targets.is_empty();
                                for &t in targets {
                                    let tf = &self.files[t.index()];
                                    let t_sem = self.languages[tf.lang_idx].semantics();
                                    let is_fallback =
                                        t_sem.package_init_files.contains(&tf.path.file_name())
                                            && tf.ir.namespace.last().map(SmolStr::as_str)
                                                != Some(tail);
                                    if !is_fallback {
                                        all_pkg_init_fallback = false;
                                        continue;
                                    }
                                    match self.resolve_export_outcome(t, tail) {
                                        ExportLookup::Project(h) => hits.extend(h),
                                        ExportLookup::External => saw_external = true,
                                        ExportLookup::NotFound => {}
                                    }
                                }
                                if !hits.is_empty() {
                                    hits.sort();
                                    hits.dedup();
                                    return ResolvedType::Project(hits);
                                }
                                if saw_external || all_pkg_init_fallback {
                                    return ResolvedType::External;
                                }
                            }
                            ResolvedType::ModuleNamespace(targets.clone())
                        }
                        ImportResolution::ExternalPackage(_)
                        | ImportResolution::Stdlib
                        | ImportResolution::Asset => ResolvedType::External,
                        ImportResolution::Unresolved => ResolvedType::Unknown,
                    };
                }
                _ => {}
            }
        }

        // 4. Builtin / primitive type (`string`, `int`, `Promise`, `Option`, ...).
        if self.is_builtin_type(lang, ty.name.as_str()) {
            return ResolvedType::External;
        }

        // 5. Same co-compiled package namespace (Go!).
        if sem.co_compiles_namespace
            && !ef.ir.namespace.is_empty()
            && let Some(syms) = self
                .ns_symbols
                .get(&ef.ir.namespace)
                .and_then(|m| m.get(ty.name.as_str()))
        {
            return ResolvedType::Project(syms.clone());
        }

        // 6. Glob-imported types (`use super::*;`, `import pkg.*;`).
        let mut saw_external_glob = false;
        let mut glob_hits = SmallVec::new();
        for (i, imp) in ef.ir.imports.iter().enumerate() {
            if matches!(imp.shape, ImportShape::Glob) {
                match &self.import_resolutions[file_id.index()][i] {
                    ImportResolution::Files(targets) => {
                        for &t in targets {
                            match self.resolve_export_outcome(t, ty.name.as_str()) {
                                ExportLookup::Project(h) => glob_hits.extend(h),
                                ExportLookup::External => saw_external_glob = true,
                                ExportLookup::NotFound => {}
                            }
                        }
                    }
                    ImportResolution::ExternalPackage(_)
                    | ImportResolution::Stdlib
                    | ImportResolution::Asset => {
                        saw_external_glob = true;
                    }
                    ImportResolution::Unresolved => {}
                }
            }
        }
        if !glob_hits.is_empty() {
            glob_hits.sort();
            glob_hits.dedup();
            return ResolvedType::Project(glob_hits);
        }
        if saw_external_glob {
            return ResolvedType::External;
        }

        ResolvedType::Unknown
    }

    fn lookup_member_on_type(
        &self,
        type_id: SymbolId,
        member_name: &str,
        arity: Option<u16>,
        prefer_callable: Option<bool>,
    ) -> SmallVec<[SymbolId; 1]> {
        let mut visited = HashSet::new();
        self.lookup_member_on_type_guarded(
            type_id,
            member_name,
            arity,
            prefer_callable,
            &mut visited,
            0,
        )
    }

    fn lookup_member_on_type_guarded(
        &self,
        type_id: SymbolId,
        member_name: &str,
        arity: Option<u16>,
        prefer_callable: Option<bool>,
        visited: &mut HashSet<SymbolId>,
        depth: u8,
    ) -> SmallVec<[SymbolId; 1]> {
        if depth > 12 || !visited.insert(type_id) {
            return SmallVec::new();
        }
        if let Some(direct) =
            self.lookup_direct_member(type_id, member_name, arity, prefer_callable)
        {
            return direct;
        }
        if self.supertypes.contains_key(&type_id) {
            let mut sup_visited = HashSet::new();
            sup_visited.insert(type_id);
            let inherited = self.lookup_inherited_member(
                type_id,
                member_name,
                arity,
                prefer_callable,
                &mut sup_visited,
            );
            if !inherited.is_empty() {
                return inherited;
            }
        }
        // Dereference `type Alias = Target` when looking up members on a type alias.
        let sym = &self.files[type_id.file.index()].ir.symbols[type_id.index.index()];
        if sym.kind == kndo_model::SymbolKind::Type
            && let Some(aliased) = &sym.declared_type
            && !aliased.is_unknown()
            && let ResolvedType::Project(targets) =
                self.resolve_type_expr_depth(type_id.file, aliased, depth + 1)
        {
            let mut hits = SmallVec::new();
            for tid in targets {
                hits.extend(self.lookup_member_on_type_guarded(
                    tid,
                    member_name,
                    arity,
                    prefer_callable,
                    visited,
                    depth + 1,
                ));
            }
            if !hits.is_empty() {
                hits.sort();
                hits.dedup();
                return hits;
            }
        }
        SmallVec::new()
    }

    fn lookup_direct_member(
        &self,
        type_id: SymbolId,
        member_name: &str,
        arity: Option<u16>,
        prefer_callable: Option<bool>,
    ) -> Option<SmallVec<[SymbolId; 1]>> {
        if let Some(direct) = self
            .type_member_index
            .get(&type_id)
            .and_then(|m| m.get(member_name))
            && !direct.is_empty()
        {
            let filtered: SmallVec<[SymbolId; 1]>;
            let pool: &[SymbolId] = if direct.len() > 1
                && let Some(want_callable) = prefer_callable
            {
                filtered = direct
                    .iter()
                    .copied()
                    .filter(|&mid| {
                        let sym = &self.files[mid.file.index()].ir.symbols[mid.index.index()];
                        sym.kind.is_callable() == want_callable
                    })
                    .collect();
                if !filtered.is_empty() {
                    &filtered
                } else {
                    direct
                }
            } else {
                direct
            };
            // Narrow overloads by argument count when multiple same-named callables exist.
            if pool.len() > 1
                && let Some(arg_count) = arity
            {
                let narrowed: SmallVec<[SymbolId; 1]> = pool
                    .iter()
                    .copied()
                    .filter(|&mid| {
                        let sym = &self.files[mid.file.index()].ir.symbols[mid.index.index()];
                        sym.params.len() as u16 == arg_count
                    })
                    .collect();
                if !narrowed.is_empty() {
                    return Some(narrowed);
                }
            }
            return Some(pool.iter().copied().collect());
        }
        // Fallback: positional/named payload fields stored on non-callable types or enum variants
        // (e.g. tuple-struct `.0`/`.1` fields and struct-variant pattern fields).
        let sym = &self.files[type_id.file.index()].ir.symbols[type_id.index.index()];
        if !sym.kind.is_callable() && sym.params.iter().any(|p| p.name == member_name) {
            let mut v = SmallVec::new();
            v.push(type_id);
            return Some(v);
        }
        None
    }

    fn lookup_inherited_member(
        &self,
        type_id: SymbolId,
        member_name: &str,
        arity: Option<u16>,
        prefer_callable: Option<bool>,
        visited: &mut HashSet<SymbolId>,
    ) -> SmallVec<[SymbolId; 1]> {
        let Some(supers) = self.supertypes.get(&type_id) else {
            return SmallVec::new();
        };
        let mut inherited = SmallVec::new();
        for &sup in supers {
            if !visited.insert(sup) {
                continue;
            }
            if let Some(direct) =
                self.lookup_direct_member(sup, member_name, arity, prefer_callable)
            {
                inherited.extend(direct);
            } else {
                inherited.extend(self.lookup_inherited_member(
                    sup,
                    member_name,
                    arity,
                    prefer_callable,
                    visited,
                ));
            }
        }
        if !inherited.is_empty() {
            inherited.sort();
            inherited.dedup();
        }
        inherited
    }

    fn has_external_supertype(&self, type_id: SymbolId) -> bool {
        self.has_external_supertype_depth(type_id, 0)
    }

    fn has_external_supertype_depth(&self, type_id: SymbolId, depth: u8) -> bool {
        if depth > 12 {
            return false;
        }
        let mut stack = vec![type_id];
        let mut seen = HashSet::new();
        while let Some(cur) = stack.pop() {
            if seen.len() >= 128 || !seen.insert(cur) {
                continue;
            }
            if self
                .external_supertypes
                .get(&cur)
                .is_some_and(|v| !v.is_empty())
            {
                return true;
            }
            if let Some(supers) = self.supertypes.get(&cur) {
                stack.extend(supers.iter().copied());
            }
            let sym = &self.files[cur.file.index()].ir.symbols[cur.index.index()];
            if sym.kind == kndo_model::SymbolKind::Type
                && let Some(aliased) = &sym.declared_type
                && !aliased.is_unknown()
            {
                match self.resolve_type_expr_depth(cur.file, aliased, depth + 1) {
                    ResolvedType::Project(targets) => stack.extend(targets),
                    ResolvedType::External => return true,
                    ResolvedType::Unknown | ResolvedType::ModuleNamespace(_) => {}
                }
            }
        }
        false
    }

    fn resolve_implicit_member(
        &self,
        caller_file: FileId,
        member_name: &str,
        arity: Option<u16>,
    ) -> Resolution {
        let lang_idx = self.files[caller_file.index()].lang_idx;
        let Some(raw) = self
            .implicit_members
            .get(&(lang_idx, SmolStr::new(member_name)))
        else {
            return Resolution::External;
        };

        let mut same_file: SmallVec<[SymbolId; 1]> = SmallVec::new();
        let mut cross_file: SmallVec<[SymbolId; 1]> = SmallVec::new();

        for &sid in raw {
            if sid.file == caller_file {
                same_file.push(sid);
                continue;
            }
            let ext_f = &self.files[sid.file.index()];
            let ext_sym = &ext_f.ir.symbols[sid.index.index()];
            if ext_sym.visibility <= Visibility::File {
                continue;
            }
            let visible = self.is_extension_visible_in(caller_file, sid)
                || (ext_sym.visibility >= Visibility::Unit
                    && self.import_resolutions[caller_file.index()].iter().any(
                        |res| matches!(res, ImportResolution::Files(ts) if ts.contains(&sid.file)),
                    ));
            if visible {
                cross_file.push(sid);
            }
        }

        let mut hits = if !same_file.is_empty() {
            same_file
        } else {
            cross_file
        };
        if hits.is_empty() {
            return Resolution::External;
        }
        if hits.len() > 1
            && let Some(arg_count) = arity
        {
            let narrowed: SmallVec<[SymbolId; 1]> = hits
                .iter()
                .copied()
                .filter(|&mid| {
                    let sym = &self.files[mid.file.index()].ir.symbols[mid.index.index()];
                    !sym.kind.is_callable() || sym.params.len() as u16 == arg_count
                })
                .collect();
            if !narrowed.is_empty() {
                hits = narrowed;
            }
        }
        hits.sort();
        hits.dedup();
        Resolution::Project(hits)
    }

    fn is_extension_visible_in(&self, caller_file: FileId, ext_sid: SymbolId) -> bool {
        if ext_sid.file == caller_file {
            return true;
        }
        let ext_f = &self.files[ext_sid.file.index()];
        let ext_sym = &ext_f.ir.symbols[ext_sid.index.index()];
        if ext_sym.visibility <= Visibility::File {
            return false;
        }
        let caller_f = &self.files[caller_file.index()];
        if ext_sym.visibility == Visibility::Namespace {
            return !ext_f.ir.namespace.is_empty() && ext_f.ir.namespace == caller_f.ir.namespace;
        }
        if ext_sym.visibility == Visibility::Unit {
            return (caller_f.unit.is_some() && caller_f.unit == ext_f.unit)
                || (caller_f.unit.is_none()
                    && ext_f.unit.is_none()
                    && !ext_f.ir.namespace.is_empty()
                    && ext_f.ir.namespace == caller_f.ir.namespace);
        }
        // Visibility::Exported: visible in same unit/namespace, or when caller imports ext_sid.file.
        if (caller_f.unit.is_some() && caller_f.unit == ext_f.unit)
            || (!ext_f.ir.namespace.is_empty() && ext_f.ir.namespace == caller_f.ir.namespace)
        {
            return true;
        }
        self.import_resolutions[caller_file.index()]
            .iter()
            .any(|res| matches!(res, ImportResolution::Files(ts) if ts.contains(&ext_sid.file)))
    }

    fn narrow_extension_arity(
        &self,
        mut hits: SmallVec<[SymbolId; 1]>,
        arity: Option<u16>,
    ) -> SmallVec<[SymbolId; 1]> {
        if hits.len() > 1
            && let Some(arg_count) = arity
        {
            let narrowed: SmallVec<[SymbolId; 1]> = hits
                .iter()
                .copied()
                .filter(|&mid| {
                    let sym = &self.files[mid.file.index()].ir.symbols[mid.index.index()];
                    sym.params.len() as u16 == arg_count
                })
                .collect();
            if !narrowed.is_empty() {
                hits = narrowed;
            }
        }
        hits.sort();
        hits.dedup();
        hits
    }

    fn lookup_external_extension(
        &self,
        caller_file: FileId,
        qualifier: Option<&str>,
        type_name: &str,
        member_name: &str,
        arity: Option<u16>,
    ) -> SmallVec<[SymbolId; 1]> {
        let lang_idx = self.files[caller_file.index()].lang_idx;
        let Some(by_member) = self.external_extension_members.get(&(
            lang_idx,
            qualifier.map(SmolStr::new),
            SmolStr::new(type_name),
        )) else {
            return SmallVec::new();
        };
        let Some(raw) = by_member.get(member_name) else {
            return SmallVec::new();
        };
        let hits: SmallVec<[SymbolId; 1]> = raw
            .iter()
            .copied()
            .filter(|&sid| self.is_extension_visible_in(caller_file, sid))
            .collect();
        self.narrow_extension_arity(hits, arity)
    }

    fn unbound_chain_parts(
        &self,
        ef: &ExtractedFile,
        mut cur: RefIdx,
    ) -> Option<(Option<SmolStr>, SmolStr)> {
        let mut rev_segs: Vec<&str> = Vec::new();
        for _ in 0..16 {
            let r = &ef.ir.references[cur.index()];
            rev_segs.push(r.name.as_str());
            match &r.receiver {
                Receiver::Unbound(root) => {
                    rev_segs.push(root.as_str());
                    rev_segs.reverse();
                    let name = SmolStr::new(*rev_segs.last()?);
                    let qualifier = if rev_segs.len() > 1 {
                        Some(SmolStr::new(rev_segs[..rev_segs.len() - 1].join(".")))
                    } else {
                        None
                    };
                    return Some((qualifier, name));
                }
                Receiver::ValueOf(inner) => cur = *inner,
                _ => return None,
            }
        }
        None
    }

    fn resolve_external_extension_for_chain(
        &self,
        caller_file: FileId,
        prev_ref: Option<RefIdx>,
        member_name: &str,
        arity: Option<u16>,
    ) -> Option<SmallVec<[SymbolId; 1]>> {
        let ef = &self.files[caller_file.index()];
        let mut prev_qualifier: Option<SmolStr> = None;
        if let Some(pr) = prev_ref {
            let prev = &ef.ir.references[pr.index()];
            if let Some((q, n)) = self.unbound_chain_parts(ef, pr) {
                let hits = self.lookup_external_extension(
                    caller_file,
                    q.as_deref(),
                    n.as_str(),
                    member_name,
                    arity,
                );
                if !hits.is_empty() {
                    return Some(hits);
                }
                if let Some(root_q) = &q {
                    let root_name = root_q.split('.').next().unwrap_or(root_q.as_str());
                    let root_hits = self.lookup_external_extension(
                        caller_file,
                        None,
                        root_name,
                        member_name,
                        arity,
                    );
                    if !root_hits.is_empty() {
                        return Some(root_hits);
                    }
                    prev_qualifier = Some(root_q.clone());
                }
            } else if let Receiver::Type(ty) = &prev.receiver {
                let hits = self.lookup_external_extension(
                    caller_file,
                    ty.qualifier.as_deref(),
                    ty.name.as_str(),
                    member_name,
                    arity,
                );
                if !hits.is_empty() {
                    return Some(hits);
                }
                if let Some(q) = &ty.qualifier {
                    prev_qualifier = Some(q.clone());
                }
            }
        }
        let lang = self.languages[ef.lang_idx].as_ref();
        if self.is_universal_member(lang, member_name)
            || lang.transparent_member_wrappers().contains(&member_name)
        {
            return None;
        }
        let raw = self
            .external_extension_by_name
            .get(&(ef.lang_idx, SmolStr::new(member_name)))?;
        let visible: SmallVec<[SymbolId; 1]> = raw
            .iter()
            .copied()
            .filter(|&sid| {
                if !self.is_extension_visible_in(caller_file, sid) {
                    return false;
                }
                if let Some(pq) = &prev_qualifier
                    && let Some(ot) =
                        &self.files[sid.file.index()].ir.symbols[sid.index.index()].owner_type
                    && ot.qualifier.as_deref().is_some_and(|oq| oq != pq.as_str())
                {
                    return false;
                }
                true
            })
            .collect();
        if visible.is_empty() {
            return None;
        }
        let mut owner_keys: HashSet<(Option<&str>, &str)> = HashSet::new();
        for &sid in &visible {
            if let Some(ot) = &self.files[sid.file.index()].ir.symbols[sid.index.index()].owner_type
            {
                owner_keys.insert((ot.qualifier.as_deref(), ot.name.as_str()));
            }
        }
        if owner_keys.len() == 1 {
            Some(self.narrow_extension_arity(visible, arity))
        } else {
            None
        }
    }
}

fn callable_pref(kind: kndo_model::RefKind) -> Option<bool> {
    match kind {
        kndo_model::RefKind::Call => Some(true),
        kndo_model::RefKind::Member | kndo_model::RefKind::Bare => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kndo_model::{
        CallbackHintSource, CallbackParamHint, FileRole, Import, ImportBinding, ImportTiming,
        LanguageSemantics, Marker, Param, RefKind, Reference, Relation, RelationKind, Span, Symbol,
        SymbolKind,
    };
    use kndo_syntax::SyntaxProfile;
    use kndo_syntax::tree_sitter::Node;

    struct MockLanguage {
        id: &'static str,
        sem: LanguageSemantics,
        import_map: HashMap<(String, String), ImportResolution>,
    }

    impl MockLanguage {
        fn new(id: &'static str, sem: LanguageSemantics) -> Self {
            Self {
                id,
                sem,
                import_map: HashMap::new(),
            }
        }
    }

    impl Language for MockLanguage {
        fn id(&self) -> &'static str {
            self.id
        }
        fn name(&self) -> &'static str {
            self.id
        }
        fn extensions(&self) -> &'static [&'static str] {
            &["mock"]
        }
        fn syntax_profile(&self) -> SyntaxProfile {
            SyntaxProfile::default()
        }
        fn semantics(&self) -> LanguageSemantics {
            self.sem
        }
        fn file_role(&self, _path: &ProjectPath, _source: &[u8]) -> FileRole {
            FileRole::Production
        }
        fn is_builtin_type(&self, _name: &str) -> bool {
            false
        }
        fn is_builtin_value(&self, _name: &str) -> bool {
            false
        }
        fn is_stdlib(&self, _specifier: &str) -> bool {
            false
        }
        fn namespace_for(
            &self,
            _path: &ProjectPath,
            _source: &[u8],
            _root: Node<'_>,
        ) -> Vec<SmolStr> {
            Vec::new()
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
        fn extract_imports(&self, _root: Node<'_>, _source: &[u8]) -> Vec<Import> {
            Vec::new()
        }
        fn resolve_import(
            &self,
            specifier: &str,
            from_file: &ProjectPath,
            _ctx: &ResolveContext<'_>,
        ) -> ImportResolution {
            self.import_map
                .get(&(from_file.as_str().to_string(), specifier.to_string()))
                .cloned()
                .unwrap_or(ImportResolution::Unresolved)
        }
    }

    fn make_sym(name: &str, kind: SymbolKind) -> Symbol {
        Symbol {
            name: SmolStr::new(name),
            kind,
            visibility: Visibility::Exported,
            owner: None,
            owner_type: None,
            exported_as: None,
            additional_exports: Vec::new(),
            span: Span::new(0, 10),
            name_span: Span::new(0, 5),
            declared_type: None,
            params: Vec::new(),
            return_type: None,
            type_params: Vec::new(),
            init_ref: None,
            markers: Vec::<Marker>::new(),
            body_lines: 1,
            body_fingerprint: None,
            cyclomatic: 1,
            is_static: false,
        }
    }

    fn make_ref(name: &str, kind: RefKind, receiver: Receiver) -> Reference {
        Reference {
            name: SmolStr::new(name),
            kind,
            enclosing: None,
            receiver,
            arity: None,
            local_target: None,
            via_import: None,
            span: Span::new(10, 15),
        }
    }

    #[test]
    fn embeds_transitive_structural_interfaces_with_cycle_guard() {
        let sem = LanguageSemantics {
            ecosystem: Some("eco_a"),
            structural_interfaces: true,
            co_compiles_namespace: true,
            ..LanguageSemantics::default()
        };
        let lang: Box<dyn Language> = Box::new(MockLanguage::new("mock_a", sem));

        // File 0: Interface BaseI { Ping() }, Interface SubI { embeds BaseI },
        // Type Inner { Ping() }, Type Outer { embeds Inner }. Also cyclic CycleA <-> CycleB.
        let mut ir = FileIR::empty("mock_a");
        ir.namespace = vec![SmolStr::new_static("pkg")];
        // 0: BaseI
        ir.symbols.push(make_sym("BaseI", SymbolKind::Interface));
        // 1: Ping on BaseI
        let mut ping_i = make_sym("Ping", SymbolKind::Method);
        ping_i.owner = Some(DeclIdx(0));
        ir.symbols.push(ping_i);
        // 2: SubI (embeds BaseI)
        ir.symbols.push(make_sym("SubI", SymbolKind::Interface));
        ir.relations.push(Relation {
            from: DeclIdx(2),
            kind: RelationKind::Embeds,
            target: TypeExpr::named("BaseI"),
            span: Span::new(0, 5),
        });
        // 3: Inner
        ir.symbols.push(make_sym("Inner", SymbolKind::Type));
        // 4: Ping on Inner
        let mut ping_impl = make_sym("Ping", SymbolKind::Method);
        ping_impl.owner = Some(DeclIdx(3));
        ir.symbols.push(ping_impl);
        // 5: Outer (embeds Inner)
        ir.symbols.push(make_sym("Outer", SymbolKind::Type));
        ir.relations.push(Relation {
            from: DeclIdx(5),
            kind: RelationKind::Embeds,
            target: TypeExpr::named("Inner"),
            span: Span::new(0, 5),
        });
        // 6, 7: cyclic embeds CycleA <-> CycleB to verify cycle guard terminates
        ir.symbols.push(make_sym("CycleA", SymbolKind::Type));
        ir.symbols.push(make_sym("CycleB", SymbolKind::Type));
        ir.relations.push(Relation {
            from: DeclIdx(6),
            kind: RelationKind::Embeds,
            target: TypeExpr::named("CycleB"),
            span: Span::new(0, 5),
        });
        ir.relations.push(Relation {
            from: DeclIdx(7),
            kind: RelationKind::Embeds,
            target: TypeExpr::named("CycleA"),
            span: Span::new(0, 5),
        });

        let ef = ExtractedFile {
            id: FileId(0),
            path: ProjectPath::new("a.mock"),
            lang_idx: 0,
            unit: None,
            ir,
            line_starts: vec![0],
        };
        let graph = assemble_and_resolve(
            vec![ef],
            &[ProjectPath::new("a.mock")],
            &[lang],
            Vec::new(),
            &[],
            Vec::new(),
            &[],
            &[],
        );

        let sub_i = SymbolId::new(FileId(0), DeclIdx(2));
        let outer = SymbolId::new(FileId(0), DeclIdx(5));
        assert!(
            graph
                .subtypes
                .get(&sub_i)
                .is_some_and(|s| s.contains(&outer)),
            "Outer embedding Inner.Ping should structurally satisfy SubI embedding BaseI.Ping"
        );
    }

    #[test]
    fn submodule_step_resolves_pub_mod_and_named_reexport_chains() {
        let sem = LanguageSemantics {
            ecosystem: Some("eco_a"),
            ..LanguageSemantics::default()
        };
        let mut mock = MockLanguage::new("mock_a", sem);
        mock.import_map.insert(
            ("app/lib.mock".into(), "core_crate".into()),
            ImportResolution::Files(smallvec::smallvec![FileId(1)]),
        );
        mock.import_map.insert(
            ("core/lib.mock".into(), "mod:layout".into()),
            ImportResolution::Files(smallvec::smallvec![FileId(2)]),
        );
        mock.import_map.insert(
            ("app/consumer.mock".into(), "crate::layout".into()),
            ImportResolution::Files(smallvec::smallvec![FileId(0)]),
        );
        let lang: Box<dyn Language> = Box::new(mock);

        // File 0: app/lib.mock (`pub use core_crate::layout;`)
        let mut f0 = FileIR::empty("mock_a");
        f0.imports.push(Import {
            specifier: SmolStr::new_static("core_crate"),
            shape: ImportShape::Reexport(vec![ImportBinding {
                imported: SmolStr::new_static("layout"),
                local: SmolStr::new_static("layout"),
                span: Span::new(0, 6),
            }]),
            timing: ImportTiming::Load,
            span: Span::new(0, 10),
        });

        // File 1: core/lib.mock (`pub mod layout;` -> Mount + Namespace)
        let mut f1 = FileIR::empty("mock_a");
        f1.imports.push(Import {
            specifier: SmolStr::new_static("mod:layout"),
            shape: ImportShape::Mount,
            timing: ImportTiming::Load,
            span: Span::new(0, 10),
        });
        f1.imports.push(Import {
            specifier: SmolStr::new_static("mod:layout"),
            shape: ImportShape::Namespace {
                local: SmolStr::new_static("layout"),
            },
            timing: ImportTiming::Load,
            span: Span::new(0, 10),
        });

        // File 2: core/layout.mock (`pub struct Rect`)
        let mut f2 = FileIR::empty("mock_a");
        f2.symbols.push(make_sym("Rect", SymbolKind::Type));

        // File 3: app/consumer.mock (`use crate::layout::Rect;`)
        let mut f3 = FileIR::empty("mock_a");
        f3.imports.push(Import {
            specifier: SmolStr::new_static("crate::layout"),
            shape: ImportShape::Bindings(vec![ImportBinding {
                imported: SmolStr::new_static("Rect"),
                local: SmolStr::new_static("Rect"),
                span: Span::new(0, 4),
            }]),
            timing: ImportTiming::Load,
            span: Span::new(0, 12),
        });
        let mut r = make_ref("Rect", RefKind::Type, Receiver::None);
        r.via_import = Some(kndo_model::ImportIdx(0));
        f3.references.push(r);

        let files = vec![
            ExtractedFile {
                id: FileId(0),
                path: ProjectPath::new("app/lib.mock"),
                lang_idx: 0,
                unit: None,
                ir: f0,
                line_starts: vec![0],
            },
            ExtractedFile {
                id: FileId(1),
                path: ProjectPath::new("core/lib.mock"),
                lang_idx: 0,
                unit: None,
                ir: f1,
                line_starts: vec![0],
            },
            ExtractedFile {
                id: FileId(2),
                path: ProjectPath::new("core/layout.mock"),
                lang_idx: 0,
                unit: None,
                ir: f2,
                line_starts: vec![0],
            },
            ExtractedFile {
                id: FileId(3),
                path: ProjectPath::new("app/consumer.mock"),
                lang_idx: 0,
                unit: None,
                ir: f3,
                line_starts: vec![0],
            },
        ];
        let paths: Vec<_> = files.iter().map(|f| f.path.clone()).collect();
        let graph = assemble_and_resolve(
            files,
            &paths,
            &[lang],
            Vec::new(),
            &[],
            Vec::new(),
            &[],
            &[],
        );

        let expected_rect = SymbolId::new(FileId(2), DeclIdx(0));
        assert_eq!(
            graph.file(FileId(3)).ref_resolutions[0],
            Resolution::one(expected_rect)
        );
    }

    #[test]
    fn external_extension_resolves_before_external_glob_and_implicit_qualifiers() {
        let sem = LanguageSemantics {
            ecosystem: Some("eco_a"),
            cross_import_extensions: true,
            implicit_external_qualifiers: true,
            ..LanguageSemantics::default()
        };
        let mut mock = MockLanguage::new("mock_a", sem);
        mock.import_map.insert(
            ("ext.mock".into(), "ExtPkg".into()),
            ImportResolution::ExternalPackage(SmolStr::new_static("ExtPkg")),
        );
        let lang: Box<dyn Language> = Box::new(mock);

        let mut ir = FileIR::empty("mock_a");
        ir.imports.push(Import {
            specifier: SmolStr::new_static("ExtPkg"),
            shape: ImportShape::Glob,
            timing: ImportTiming::Load,
            span: Span::new(0, 10),
        });
        // 0: extension ExtType { func helper() {} }
        let mut helper = make_sym("helper", SymbolKind::Method);
        helper.owner_type = Some(TypeExpr::named("ExtType"));
        ir.symbols.push(helper);
        // 1: extension ExtType { func caller() { helper(); Nested.parse(); ExtType.helper() } }
        let mut caller = make_sym("caller", SymbolKind::Method);
        caller.owner_type = Some(TypeExpr::named("ExtType"));
        ir.symbols.push(caller);
        // 2: extension ExtType { struct Nested }
        let mut nested = make_sym("Nested", SymbolKind::Type);
        nested.owner_type = Some(TypeExpr::named("ExtType"));
        ir.symbols.push(nested);
        // 3: Nested.parse
        let mut parse = make_sym("parse", SymbolKind::Method);
        parse.owner = Some(DeclIdx(2));
        parse.is_static = true;
        ir.symbols.push(parse);

        let mut r0 = make_ref("helper", RefKind::Call, Receiver::None);
        r0.enclosing = Some(DeclIdx(1));
        let mut r1 = make_ref(
            "parse",
            RefKind::Call,
            Receiver::Unbound(SmolStr::new_static("Nested")),
        );
        r1.enclosing = Some(DeclIdx(1));
        let mut r2 = make_ref(
            "helper",
            RefKind::Call,
            Receiver::Unbound(SmolStr::new_static("ExtType")),
        );
        r2.enclosing = Some(DeclIdx(1));
        ir.references = vec![r0, r1, r2];

        let ef = ExtractedFile {
            id: FileId(0),
            path: ProjectPath::new("ext.mock"),
            lang_idx: 0,
            unit: None,
            ir,
            line_starts: vec![0],
        };
        let graph = assemble_and_resolve(
            vec![ef],
            &[ProjectPath::new("ext.mock")],
            &[lang],
            Vec::new(),
            &[],
            Vec::new(),
            &[],
            &[],
        );

        let refs = &graph.file(FileId(0)).ref_resolutions;
        assert_eq!(
            refs[0],
            Resolution::one(SymbolId::new(FileId(0), DeclIdx(0)))
        );
        assert_eq!(
            refs[1],
            Resolution::one(SymbolId::new(FileId(0), DeclIdx(3)))
        );
        assert_eq!(
            refs[2],
            Resolution::one(SymbolId::new(FileId(0), DeclIdx(0)))
        );
    }

    #[test]
    fn callback_hints_resolve_type_member_generic_alias_and_call_arg() {
        let sem = LanguageSemantics {
            ecosystem: Some("eco_a"),
            ..LanguageSemantics::default()
        };
        let mut mock = MockLanguage::new("mock_a", sem);
        mock.import_map.insert(
            ("use.mock".into(), "./types".into()),
            ImportResolution::Files(smallvec::smallvec![FileId(0)]),
        );
        let lang: Box<dyn Language> = Box::new(mock);

        // File 0: types.mock
        let mut f0 = FileIR::empty("mock_a");
        // 0: BaseIssue, 1: BaseIssue.expected
        f0.symbols.push(make_sym("BaseIssue", SymbolKind::Type));
        let mut expected = make_sym("expected", SymbolKind::Field);
        expected.owner = Some(DeclIdx(0));
        f0.symbols.push(expected);
        // 2: type ErrorMessage<TIssue> = (TIssue) -> string
        let mut err_msg = make_sym("ErrorMessage", SymbolKind::Type);
        err_msg.type_params = vec![SmolStr::new_static("TIssue")];
        err_msg.declared_type = Some(TypeExpr {
            name: SmolStr::new_static("Function"),
            qualifier: None,
            args: vec![TypeExpr::named("TIssue"), TypeExpr::builtin("string")],
            kind: TypeExprKind::Function,
        });
        f0.symbols.push(err_msg);
        // 3: interface Language { 4: schema: ErrorMessage<BaseIssue> }
        f0.symbols.push(make_sym("Language", SymbolKind::Interface));
        let mut schema = make_sym("schema", SymbolKind::Field);
        schema.owner = Some(DeclIdx(3));
        schema.declared_type =
            Some(TypeExpr::named("ErrorMessage").with_args(vec![TypeExpr::named("BaseIssue")]));
        f0.symbols.push(schema);
        // 5: Request, 6: Request.headers
        f0.symbols.push(make_sym("Request", SymbolKind::Type));
        let mut headers = make_sym("headers", SymbolKind::Field);
        headers.owner = Some(DeclIdx(5));
        f0.symbols.push(headers);
        // 7: fn register(path: string, handler: (Request) -> void)
        let mut register = make_sym("register", SymbolKind::Function);
        register.params = vec![
            Param {
                name: SmolStr::new_static("path"),
                ty: Some(TypeExpr::builtin("string")),
            },
            Param {
                name: SmolStr::new_static("handler"),
                ty: Some(TypeExpr {
                    name: SmolStr::new_static("Function"),
                    qualifier: None,
                    args: vec![TypeExpr::named("Request"), TypeExpr::builtin("void")],
                    kind: TypeExprKind::Function,
                }),
            },
        ];
        f0.symbols.push(register);

        // File 1: use.mock
        let mut f1 = FileIR::empty("mock_a");
        f1.imports.push(Import {
            specifier: SmolStr::new_static("./types"),
            shape: ImportShape::Bindings(vec![
                ImportBinding {
                    imported: SmolStr::new_static("Language"),
                    local: SmolStr::new_static("Language"),
                    span: Span::new(0, 8),
                },
                ImportBinding {
                    imported: SmolStr::new_static("register"),
                    local: SmolStr::new_static("register"),
                    span: Span::new(10, 18),
                },
            ]),
            timing: ImportTiming::Load,
            span: Span::new(0, 20),
        });
        let mut call_reg = make_ref("register", RefKind::Call, Receiver::None);
        call_reg.via_import = Some(kndo_model::ImportIdx(0));
        call_reg.span = Span::new(30, 38);
        let r_issue = make_ref("expected", RefKind::Member, Receiver::UntypedLocal(0));
        let r_req = make_ref("headers", RefKind::Member, Receiver::UntypedLocal(1));
        f1.references = vec![call_reg, r_issue, r_req];
        f1.callback_hints = vec![
            CallbackParamHint {
                local_id: 0,
                source: CallbackHintSource::TypeMember {
                    container_type: TypeExpr::named("Language"),
                    member_path: vec![SmolStr::new_static("schema")],
                },
                param_index: 0,
            },
            CallbackParamHint {
                local_id: 1,
                source: CallbackHintSource::CallArg {
                    ref_span: Span::new(30, 38),
                    arg_index: 1,
                },
                param_index: 0,
            },
        ];

        let files = vec![
            ExtractedFile {
                id: FileId(0),
                path: ProjectPath::new("types.mock"),
                lang_idx: 0,
                unit: None,
                ir: f0,
                line_starts: vec![0],
            },
            ExtractedFile {
                id: FileId(1),
                path: ProjectPath::new("use.mock"),
                lang_idx: 0,
                unit: None,
                ir: f1,
                line_starts: vec![0],
            },
        ];
        let paths = vec![ProjectPath::new("types.mock"), ProjectPath::new("use.mock")];
        let graph = assemble_and_resolve(
            files,
            &paths,
            &[lang],
            Vec::new(),
            &[],
            Vec::new(),
            &[],
            &[],
        );

        let refs = &graph.file(FileId(1)).ref_resolutions;
        assert_eq!(
            refs[1],
            Resolution::one(SymbolId::new(FileId(0), DeclIdx(1)))
        );
        assert_eq!(
            refs[2],
            Resolution::one(SymbolId::new(FileId(0), DeclIdx(6)))
        );
    }

    #[test]
    fn namespace_init_fallback_resolves_imported_alias_without_leaking_unrelated() {
        let sem = LanguageSemantics {
            ecosystem: Some("eco_a"),
            namespace_is_value: true,
            package_init_files: &["__init__.mock"],
            ..LanguageSemantics::default()
        };
        let mut mock = MockLanguage::new("mock_a", sem);
        mock.import_map.insert(
            ("app.mock".into(), "pkg.foo".into()),
            ImportResolution::Files(smallvec::smallvec![FileId(0)]),
        );
        mock.import_map.insert(
            ("app.mock".into(), "pkg.missing".into()),
            ImportResolution::Files(smallvec::smallvec![FileId(0)]),
        );
        let lang: Box<dyn Language> = Box::new(mock);

        // File 0: pkg/__init__.mock
        let mut f0 = FileIR::empty("mock_a");
        f0.namespace = vec![SmolStr::new_static("pkg")];
        f0.symbols.push(make_sym("foo", SymbolKind::Function));
        f0.symbols.push(make_sym("unrelated", SymbolKind::Function));

        // File 1: app.mock (`from pkg import foo as bar`, `from pkg import missing as baz`)
        let mut f1 = FileIR::empty("mock_a");
        f1.imports.push(Import {
            specifier: SmolStr::new_static("pkg.foo"),
            shape: ImportShape::Namespace {
                local: SmolStr::new_static("bar"),
            },
            timing: ImportTiming::Load,
            span: Span::new(0, 10),
        });
        f1.imports.push(Import {
            specifier: SmolStr::new_static("pkg.missing"),
            shape: ImportShape::Namespace {
                local: SmolStr::new_static("baz"),
            },
            timing: ImportTiming::Load,
            span: Span::new(12, 22),
        });
        let mut r_bar = make_ref("bar", RefKind::Call, Receiver::None);
        r_bar.via_import = Some(kndo_model::ImportIdx(0));
        let mut r_baz = make_ref("baz", RefKind::Call, Receiver::None);
        r_baz.via_import = Some(kndo_model::ImportIdx(1));
        f1.references = vec![r_bar, r_baz];

        let files = vec![
            ExtractedFile {
                id: FileId(0),
                path: ProjectPath::new("pkg/__init__.mock"),
                lang_idx: 0,
                unit: None,
                ir: f0,
                line_starts: vec![0],
            },
            ExtractedFile {
                id: FileId(1),
                path: ProjectPath::new("app.mock"),
                lang_idx: 0,
                unit: None,
                ir: f1,
                line_starts: vec![0],
            },
        ];
        let paths = vec![
            ProjectPath::new("pkg/__init__.mock"),
            ProjectPath::new("app.mock"),
        ];
        let graph = assemble_and_resolve(
            files,
            &paths,
            &[lang],
            Vec::new(),
            &[],
            Vec::new(),
            &[],
            &[],
        );

        let refs = &graph.file(FileId(1)).ref_resolutions;
        assert_eq!(
            refs[0],
            Resolution::one(SymbolId::new(FileId(0), DeclIdx(0)))
        );
        assert_eq!(refs[1], Resolution::External);
    }

    #[test]
    fn cross_lang_template_member_resolves_same_dir_without_polluting_ambiguous() {
        let code_sem = LanguageSemantics {
            ecosystem: Some("eco_a"),
            ..LanguageSemantics::default()
        };
        let tmpl_sem = LanguageSemantics {
            ecosystem: None,
            ..LanguageSemantics::default()
        };
        let code_lang: Box<dyn Language> = Box::new(MockLanguage::new("mock_code", code_sem));
        let tmpl_lang: Box<dyn Language> = Box::new(MockLanguage::new("mock_tmpl", tmpl_sem));

        let mut f_code = FileIR::empty("mock_code");
        f_code.symbols.push(make_sym("Ctx", SymbolKind::Type));
        let mut has_ext = make_sym("HasExt", SymbolKind::Method);
        has_ext.owner = Some(DeclIdx(0));
        f_code.symbols.push(has_ext);

        let mut f_tmpl = FileIR::empty("mock_tmpl");
        f_tmpl.references = vec![
            make_ref("HasExt", RefKind::Member, Receiver::Unknown),
            make_ref("IsDir", RefKind::Member, Receiver::Unknown),
        ];

        let files = vec![
            ExtractedFile {
                id: FileId(0),
                path: ProjectPath::new("dir/handler.mock"),
                lang_idx: 0,
                unit: None,
                ir: f_code,
                line_starts: vec![0],
            },
            ExtractedFile {
                id: FileId(1),
                path: ProjectPath::new("dir/page.mock"),
                lang_idx: 1,
                unit: None,
                ir: f_tmpl,
                line_starts: vec![0],
            },
        ];
        let paths = vec![
            ProjectPath::new("dir/handler.mock"),
            ProjectPath::new("dir/page.mock"),
        ];
        let graph = assemble_and_resolve(
            files,
            &paths,
            &[code_lang, tmpl_lang],
            Vec::new(),
            &[],
            Vec::new(),
            &[],
            &[],
        );

        let refs = &graph.file(FileId(1)).ref_resolutions;
        assert_eq!(
            refs[0],
            Resolution::one(SymbolId::new(FileId(0), DeclIdx(1)))
        );
        assert_eq!(refs[1], Resolution::External);
    }

    #[test]
    fn zero_arg_tuple_callback_does_not_fall_through_to_return_type() {
        let sem = LanguageSemantics {
            ecosystem: Some("eco_a"),
            ..LanguageSemantics::default()
        };
        let lang: Box<dyn Language> = Box::new(MockLanguage::new("mock_a", sem));

        // File 0: RetType { secret }, OtherType { secret } (disables unique duck-typing),
        // type ZeroFn = () => RetType, const holder: () => RetType
        let mut f0 = FileIR::empty("mock_a");
        f0.symbols.push(make_sym("RetType", SymbolKind::Type));
        let mut secret = make_sym("secret", SymbolKind::Field);
        secret.owner = Some(DeclIdx(0));
        f0.symbols.push(secret);
        f0.symbols.push(make_sym("OtherType", SymbolKind::Type));
        let mut other_secret = make_sym("secret", SymbolKind::Field);
        other_secret.owner = Some(DeclIdx(2));
        f0.symbols.push(other_secret);

        let zero_fn_type = TypeExpr {
            name: SmolStr::new_static("Function"),
            qualifier: None,
            args: vec![
                TypeExpr {
                    name: SmolStr::new_static("Tuple"),
                    qualifier: None,
                    args: Vec::new(),
                    kind: TypeExprKind::Tuple,
                },
                TypeExpr::named("RetType"),
            ],
            kind: TypeExprKind::Function,
        };
        let mut zero_fn_alias = make_sym("ZeroFn", SymbolKind::Type);
        zero_fn_alias.declared_type = Some(zero_fn_type.clone());
        f0.symbols.push(zero_fn_alias);

        let mut holder = make_sym("holder", SymbolKind::Variable);
        holder.declared_type = Some(zero_fn_type);
        f0.symbols.push(holder);

        // File 1: callback hints probing param_index = 1 on `ZeroFn` and arg_index = 1 on `holder`.
        let mut f1 = FileIR::empty("mock_a");
        f1.imports.push(Import {
            specifier: SmolStr::new_static("./types"),
            shape: ImportShape::Bindings(vec![
                ImportBinding {
                    imported: SmolStr::new_static("ZeroFn"),
                    local: SmolStr::new_static("ZeroFn"),
                    span: Span::new(0, 6),
                },
                ImportBinding {
                    imported: SmolStr::new_static("holder"),
                    local: SmolStr::new_static("holder"),
                    span: Span::new(8, 14),
                },
            ]),
            timing: ImportTiming::Load,
            span: Span::new(0, 16),
        });
        let mut call_holder = make_ref("holder", RefKind::Call, Receiver::None);
        call_holder.via_import = Some(kndo_model::ImportIdx(0));
        call_holder.span = Span::new(20, 26);
        let r_secret_via_type = make_ref("secret", RefKind::Member, Receiver::UntypedLocal(0));
        let r_secret_via_arg = make_ref("secret", RefKind::Member, Receiver::UntypedLocal(1));
        f1.references = vec![call_holder, r_secret_via_type, r_secret_via_arg];
        f1.callback_hints = vec![
            CallbackParamHint {
                local_id: 0,
                source: CallbackHintSource::TypeMember {
                    container_type: TypeExpr::named("ZeroFn"),
                    member_path: Vec::new(),
                },
                param_index: 1,
            },
            CallbackParamHint {
                local_id: 1,
                source: CallbackHintSource::CallArg {
                    ref_span: Span::new(20, 26),
                    arg_index: 1,
                },
                param_index: 0,
            },
        ];

        let files = vec![
            ExtractedFile {
                id: FileId(0),
                path: ProjectPath::new("types.mock"),
                lang_idx: 0,
                unit: None,
                ir: f0,
                line_starts: vec![0],
            },
            ExtractedFile {
                id: FileId(1),
                path: ProjectPath::new("use.mock"),
                lang_idx: 0,
                unit: None,
                ir: f1,
                line_starts: vec![0],
            },
        ];
        let paths = vec![ProjectPath::new("types.mock"), ProjectPath::new("use.mock")];
        let graph = assemble_and_resolve(
            files,
            &paths,
            &[lang],
            Vec::new(),
            &[],
            Vec::new(),
            &[],
            &[],
        );

        let refs = &graph.file(FileId(1)).ref_resolutions;
        assert!(
            matches!(
                refs[1],
                Resolution::Ambiguous {
                    reason: kndo_model::AmbiguityReason::UntypedReceiver,
                    ..
                }
            ),
            "expected UntypedReceiver (not RetType.secret), got {:?}",
            refs[1]
        );
        assert!(
            matches!(
                refs[2],
                Resolution::Ambiguous {
                    reason: kndo_model::AmbiguityReason::UntypedReceiver,
                    ..
                }
            ),
            "expected UntypedReceiver (not RetType.secret), got {:?}",
            refs[2]
        );
    }
}
