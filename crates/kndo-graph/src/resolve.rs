use crate::graph::{CodeGraph, GraphFile, ResolvedEdge};
use kndo_model::{
    AmbiguityReason, DeclIdx, FileIR, FileId, ImportResolution, ImportShape, ImportTiming,
    ManifestIncomplete, ProjectPath, Receiver, RefIdx, Resolution, ResolutionStats, Rule, SymbolId,
    TypeExpr, TypeExprKind, UnitId, UnitSpec, Visibility,
};
use kndo_syntax::{Language, ResolveContext};
use rayon::prelude::*;
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::collections::{BTreeMap, HashMap, HashSet};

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
) -> CodeGraph {
    let n = extracted.len();
    let mut path_to_file: BTreeMap<ProjectPath, FileId> = BTreeMap::new();
    let mut fast_path_to_file: HashMap<&str, FileId> = HashMap::with_capacity(n);
    let mut dir_to_files: HashMap<String, Vec<FileId>> = HashMap::new();
    let mut tree_to_files: HashMap<String, Vec<FileId>> = HashMap::new();
    let mut existing_dirs: HashSet<String> = HashSet::new();
    let existing_paths: HashSet<&ProjectPath> = all_paths.iter().collect();
    for ef in &extracted {
        path_to_file.insert(ef.path.clone(), ef.id);
        fast_path_to_file.insert(ef.path.as_str(), ef.id);
        let dir = ef.path.dir();
        dir_to_files.entry(dir.to_string()).or_default().push(ef.id);
        let mut cur = dir;
        while !cur.is_empty() {
            existing_dirs.insert(cur.to_string());
            tree_to_files
                .entry(cur.to_string())
                .or_default()
                .push(ef.id);
            cur = cur.rsplit_once('/').map_or("", |(parent, _)| parent);
        }
        tree_to_files.entry(String::new()).or_default().push(ef.id);
    }

    // --- Step 1: Resolve imports per file in parallel ---
    let file_lookup = |p: &ProjectPath| fast_path_to_file.get(p.as_str()).copied();
    let file_exists = |p: &ProjectPath| existing_paths.contains(p);
    let dir_files = |dir: &str| dir_to_files.get(dir).cloned().unwrap_or_default();
    let tree_files = |dir: &str| tree_to_files.get(dir).cloned().unwrap_or_default();
    let dir_exists = |dir: &str| existing_dirs.contains(dir);
    let ctx = ResolveContext::new(
        &file_lookup,
        &file_exists,
        &dir_files,
        &tree_files,
        &dir_exists,
        &units,
        path_aliases,
    );

    let import_resolutions: Vec<Vec<ImportResolution>> = extracted
        .par_iter()
        .map(|ef| {
            let lang = languages[ef.lang_idx].as_ref();
            ef.ir
                .imports
                .iter()
                .map(|imp| lang.resolve_import(&imp.specifier, &ef.path, &ctx))
                .collect()
        })
        .collect();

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
            } else if sym.visibility >= Visibility::Namespace {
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
        let track_stats = !ef.ir.is_generated;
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

    let language_rules: Vec<Rule> = languages.iter().flat_map(|l| l.built_in_rules()).collect();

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

struct Resolver<'a> {
    files: &'a [ExtractedFile],
    languages: &'a [Box<dyn Language>],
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
    inferred_local_types: HashMap<(FileId, u32), SymbolId>,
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
                    if let Some(owner_decl) = sym.owner {
                        let owner_id = SymbolId::new(ef.id, owner_decl);
                        self.type_members.entry(owner_id).or_default().push(sid);
                        self.type_member_index
                            .entry(owner_id)
                            .or_default()
                            .entry(sym.name.clone())
                            .or_default()
                            .push(sid);
                        self.resolved_owner.entry(sid).or_insert(owner_id);
                    } else if let Some(owner_ty) = &sym.owner_type {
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
                            }
                            ResolvedType::External
                            | ResolvedType::Unknown
                            | ResolvedType::ModuleNamespace(_) => {}
                        }
                    }
                }
            }
        }

        // 2. Type relations (`extends`, `implements`, `embeds`).
        //    When a relation originates from an out-of-body method (e.g. cross-file
        //    `impl Trait for Type`), lift it onto the resolved owner type if it is a project
        //    type, or keep it on the method itself for implementations on external/builtin types.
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
                        .type_members
                        .get(&sid)
                        .map(|ms| {
                            ms.iter()
                                .map(|&m| {
                                    self.files[m.file.index()].ir.symbols[m.index.index()]
                                        .name
                                        .clone()
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    if !reqs.is_empty() {
                        interfaces.push((ef.lang_idx, sid, reqs));
                    }
                } else if sym.kind == kndo_model::SymbolKind::Type {
                    let methods: HashSet<SmolStr> = self
                        .type_members
                        .get(&sid)
                        .map(|ms| {
                            ms.iter()
                                .filter(|&&m| {
                                    self.files[m.file.index()].ir.symbols[m.index.index()].kind
                                        == kndo_model::SymbolKind::Method
                                })
                                .map(|&m| {
                                    self.files[m.file.index()].ir.symbols[m.index.index()]
                                        .name
                                        .clone()
                                })
                                .collect()
                        })
                        .unwrap_or_default();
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
                if let Receiver::UntypedLocal(local_id) = r.receiver {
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
                            .insert((file_id, local_id), seed_declaring[0]);
                    } else if seed_declaring.len() > 1 {
                        let cand_set: HashSet<SymbolId> = seed_declaring.iter().copied().collect();
                        let roots: Vec<SymbolId> = seed_declaring
                            .iter()
                            .copied()
                            .filter(|&cid| !self.has_ancestor_in_set(cid, &cand_set))
                            .collect();
                        if roots.len() == 1 {
                            self.inferred_local_types
                                .insert((file_id, local_id), roots[0]);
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
                if names
                    .iter()
                    .all(|m| !self.lookup_member_on_type(tid, m.as_str(), None).is_empty())
                {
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
                        .filter(|m| !self.lookup_member_on_type(tid, m.as_str(), None).is_empty())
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
                                && !self.lookup_member_on_type(tid, m.as_str(), None).is_empty()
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
                    .insert((file_id, local_id), roots[0]);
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
                if names
                    .iter()
                    .all(|m| !self.lookup_member_on_type(tid, m.as_str(), None).is_empty())
                {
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
                        .filter(|m| !self.lookup_member_on_type(tid, m.as_str(), None).is_empty())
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
                if names
                    .iter()
                    .all(|m| !self.lookup_member_on_type(tid, m.as_str(), None).is_empty())
                {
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
                        .filter(|m| !self.lookup_member_on_type(tid, m.as_str(), None).is_empty())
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
                let res = self.resolve_bare_cross_file(file_id, lang, r.name.as_str());
                if !res.is_ambiguous() {
                    return res;
                }
                // Fallback: implicit `this.`/`self.` member inherited from a supertype.
                if let Some(owner_id) = self.enclosing_owner_type(file_id, r.enclosing) {
                    let members = self.lookup_member_on_type(owner_id, r.name.as_str(), r.arity);
                    if !members.is_empty() {
                        return Resolution::Project(members);
                    }
                    if self.has_external_supertype(owner_id) {
                        return Resolution::External;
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
                    let members = self.lookup_member_on_type(type_id, r.name.as_str(), r.arity);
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
                if lang.is_universal_member(r.name.as_str()) {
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
                        hits.extend(self.lookup_member_on_type(sup, r.name.as_str(), r.arity));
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
                if lang.is_universal_member(r.name.as_str()) {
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
                let res = self.resolve_member_on_type_expr(file_id, &ty_expr, name.as_str(), arity);
                if res.is_ambiguous()
                    && (lang.transparent_member_wrappers().contains(&name.as_str())
                        || lang.is_universal_member(name.as_str()))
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
                    || lang.is_universal_member(name.as_str());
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
                let res = self.resolve_member_on_resolved_type(prev_ty, name.as_str(), arity);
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
                let res = self.resolve_member_on_resolved_type(elem_ty, name.as_str(), arity);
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
                        || lang.is_universal_member(name.as_str()))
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
                if lang.is_builtin_value(qual.as_str()) || lang.is_builtin_type(qual.as_str()) {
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
                    let inherited_props = self.lookup_member_on_type(owner_id, qual.as_str(), None);
                    if !inherited_props.is_empty() {
                        let mut hits = SmallVec::new();
                        let mut saw_external = false;
                        for prop_id in inherited_props {
                            match self.type_of_symbol(prop_id, scratch) {
                                ResolvedType::Project(tids) => {
                                    for tid in tids {
                                        let m =
                                            self.lookup_member_on_type(tid, name.as_str(), arity);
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
                // 5. Languages where external imports can introduce qualifiers not derivable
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
                // 6. Cross-import extension attachment on an external/untyped static qualifier.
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
                Resolution::Ambiguous {
                    reason: AmbiguityReason::UntypedReceiver,
                    candidates: SmallVec::new(),
                }
            }

            Receiver::UntypedLocal(local_id) => {
                if let Some(&tid) = self.inferred_local_types.get(&(file_id, *local_id)) {
                    let hits = self.lookup_member_on_type(tid, r.name.as_str(), r.arity);
                    if !hits.is_empty() {
                        return Resolution::Project(hits);
                    }
                    if self.has_external_supertype(tid) {
                        return Resolution::External;
                    }
                }
                if lang.is_universal_member(r.name.as_str()) {
                    return Resolution::External;
                }
                Resolution::Ambiguous {
                    reason: AmbiguityReason::UntypedReceiver,
                    candidates: SmallVec::new(),
                }
            }

            Receiver::Implicit => self.resolve_implicit_member(file_id, r.name.as_str(), r.arity),

            Receiver::Unknown => {
                if lang.is_universal_member(r.name.as_str()) {
                    return Resolution::External;
                }
                Resolution::Ambiguous {
                    reason: AmbiguityReason::UntypedReceiver,
                    candidates: SmallVec::new(),
                }
            }
        }
    }

    fn resolve_bare_cross_file(
        &self,
        file_id: FileId,
        lang: &dyn Language,
        name: &str,
    ) -> Resolution {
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
            return Resolution::Project(syms.clone());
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
                return Resolution::Project(hits);
            }
        }
        if lang.is_builtin_type(name) || lang.is_builtin_value(name) {
            return Resolution::External;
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
                return self.resolve_via_import(file_id, kndo_model::ImportIdx(i as u32), name);
            }
            if let Some((i, _)) = ef.ir.imports.iter().enumerate().find(
                |(_, imp)| matches!(&imp.shape, ImportShape::Namespace { local } if local == name),
            ) {
                return self.resolve_via_import(file_id, kndo_model::ImportIdx(i as u32), name);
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
            return Resolution::Project(glob_hits);
        }
        if saw_external_glob {
            return Resolution::External;
        }

        // 5. Direct references to declared dependency root qualifiers (e.g. `dep::item`).
        if sem.implicit_dependency_roots {
            if self.workspace_unit_entries.contains_key(name) {
                return Resolution::External;
            }
            if let Some(uid) = ef.unit
                && self.unit_ext_deps[uid.index()].contains(name)
            {
                return Resolution::External;
            }
        }

        Resolution::Ambiguous {
            reason: AmbiguityReason::UnresolvedName,
            candidates: SmallVec::new(),
        }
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
                let mut hits = SmallVec::new();
                let mut saw_external = false;
                for &t in targets {
                    match self.resolve_export_outcome(t, imported_name) {
                        ExportLookup::Project(h) => hits.extend(h),
                        ExportLookup::External => saw_external = true,
                        ExportLookup::NotFound => {}
                    }
                }
                if hits.is_empty()
                    && !saw_external
                    && matches!(imp.shape, ImportShape::Namespace { .. })
                    && self.languages[ef.lang_idx].semantics().namespace_is_value
                {
                    for &t in targets {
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
        let arity = ef.ir.references[ref_idx.index()].arity;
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
                                            && self.languages[ef.lang_idx]
                                                .is_universal_member(member_name)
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
                        scratch,
                    )
                {
                    sym_res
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
                return self.resolve_package_init_submodules(targets, &ns_chain, file_id, ref_idx);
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
                        if let Some(sub_res) =
                            self.resolve_package_init_submodules(targets, chain, file_id, ref_idx)
                        {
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

    fn resolve_package_init_submodules(
        &self,
        targets: &[FileId],
        chain: &[&str],
        caller_file_id: FileId,
        ref_idx: RefIdx,
    ) -> Option<Resolution> {
        let (&head, rest) = chain.split_first()?;
        let mut cur_targets: SmallVec<[FileId; 4]> = SmallVec::new();
        for &t in targets {
            let tf = &self.files[t.index()];
            let sem = self.languages[tf.lang_idx].semantics();
            let is_pkg_init = sem.package_init_files.contains(&tf.path.file_name());
            for (imp_idx, imp) in tf.ir.imports.iter().enumerate() {
                let matched = match &imp.shape {
                    ImportShape::Namespace { local } if is_pkg_init => local == head,
                    ImportShape::Reexport(bs) => {
                        bs.iter().any(|b| b.local == head && b.imported == "*")
                    }
                    _ => false,
                };
                if matched {
                    match &self.import_resolutions[t.index()][imp_idx] {
                        ImportResolution::Files(sub_targets) => {
                            cur_targets.extend(sub_targets.iter().copied());
                        }
                        ImportResolution::ExternalPackage(_)
                        | ImportResolution::Stdlib
                        | ImportResolution::Asset => return Some(Resolution::External),
                        ImportResolution::Unresolved => {}
                    }
                }
            }
        }
        if cur_targets.is_empty() {
            return None;
        }
        if rest.is_empty() {
            if self.file_value_of_targets[caller_file_id.index()].contains(&ref_idx) {
                return Some(Resolution::External);
            }
            let mut hits = SmallVec::new();
            for &st in &cur_targets {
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
            let mut saw_external = false;
            for &st in &cur_targets {
                match self.resolve_export_outcome(st, member) {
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
        self.resolve_package_init_submodules(&cur_targets, rest, caller_file_id, ref_idx)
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
    ) -> Resolution {
        match resolved_ty {
            ResolvedType::Project(type_ids) => {
                let mut hits = SmallVec::new();
                let mut saw_external = false;
                for tid in type_ids {
                    let m = self.lookup_member_on_type(tid, member_name, arity);
                    if !m.is_empty() {
                        hits.extend(m);
                    } else if self.has_external_supertype(tid) {
                        saw_external = true;
                    } else if let Some(comp) = self.lookup_companion_member(tid, member_name, arity)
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
                            let m = self.lookup_member_on_type(cid, member_name, arity);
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
                resolved_ext = true;
            }
            Resolution::Ambiguous { .. } => {}
        }

        if is_wrapper {
            let recv = r.receiver.clone();
            // First try extracting an inner generic element type (e.g. `Option<Client>.unwrap()` -> `Client`),
            // then fall back to preserving the receiver's own type (e.g. `self.0.lock().unwrap()` -> `Inner`).
            // Only accept `External` after both checks fail to yield a `Project` type, so multi-step
            // wrapper chains (`.lock().unwrap()`, `.as_ref().cloned()`) never drop the inner project type.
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
                if let Some(&tid) = self.inferred_local_types.get(&(file_id, *local_id)) {
                    let mut v = SmallVec::new();
                    v.push(tid);
                    ResolvedType::Project(v)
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

    fn resolve_member_on_type_expr(
        &self,
        file_id: FileId,
        ty_expr: &TypeExpr,
        member_name: &str,
        arity: Option<u16>,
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
        match self.resolve_type_expr(file_id, ty_expr) {
            ResolvedType::Project(type_ids) => {
                let mut hits = SmallVec::new();
                let mut saw_external = false;
                for tid in type_ids {
                    let m = self.lookup_member_on_type(tid, member_name, arity);
                    if !m.is_empty() {
                        hits.extend(m);
                    } else if self.has_external_supertype(tid) {
                        saw_external = true;
                    } else if let Some(comp) = self.lookup_companion_member(tid, member_name, arity)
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
        self.resolve_type_expr_depth(file_id, ty, 0)
    }

    fn resolve_type_expr_depth(&self, file_id: FileId, ty: &TypeExpr, depth: u8) -> ResolvedType {
        if depth > 12 || ty.is_unknown() {
            return ResolvedType::Unknown;
        }
        if matches!(
            ty.kind,
            TypeExprKind::Builtin | TypeExprKind::Map | TypeExprKind::Function
        ) {
            return ResolvedType::External;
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
                                if let Some(res) = self.resolve_package_init_submodules(
                                    targets,
                                    &[imported_name, ty.name.as_str()],
                                    file_id,
                                    RefIdx(0),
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
                                if let Some(res) = self.resolve_package_init_submodules(
                                    targets,
                                    tail,
                                    file_id,
                                    RefIdx(0),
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
            if lang.is_builtin_type(qual.as_str()) || lang.is_builtin_value(qual.as_str()) {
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

        // 2. Same-file type declaration (top-level first, then nested inner types).
        //    Checked BEFORE builtins so project types like `struct Read`, `struct Debug`,
        //    or `struct Error` shadow stdlib/prelude types of the same name.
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
        if lang.is_builtin_type(ty.name.as_str()) {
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
    ) -> SmallVec<[SymbolId; 1]> {
        let mut visited = HashSet::new();
        self.lookup_member_on_type_guarded(type_id, member_name, arity, &mut visited, 0)
    }

    fn lookup_member_on_type_guarded(
        &self,
        type_id: SymbolId,
        member_name: &str,
        arity: Option<u16>,
        visited: &mut HashSet<SymbolId>,
        depth: u8,
    ) -> SmallVec<[SymbolId; 1]> {
        if depth > 12 || !visited.insert(type_id) {
            return SmallVec::new();
        }
        if let Some(direct) = self.lookup_direct_member(type_id, member_name, arity) {
            return direct;
        }
        if self.supertypes.contains_key(&type_id) {
            let mut sup_visited = HashSet::new();
            sup_visited.insert(type_id);
            let inherited =
                self.lookup_inherited_member(type_id, member_name, arity, &mut sup_visited);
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
    ) -> Option<SmallVec<[SymbolId; 1]>> {
        if let Some(direct) = self
            .type_member_index
            .get(&type_id)
            .and_then(|m| m.get(member_name))
            && !direct.is_empty()
        {
            // Narrow overloads by argument count when multiple same-named callables exist.
            if direct.len() > 1
                && let Some(arg_count) = arity
            {
                let narrowed: SmallVec<[SymbolId; 1]> = direct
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
            return Some(direct.clone());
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
            if let Some(direct) = self.lookup_direct_member(sup, member_name, arity) {
                inherited.extend(direct);
            } else {
                inherited.extend(self.lookup_inherited_member(sup, member_name, arity, visited));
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
        if lang.is_universal_member(member_name)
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
