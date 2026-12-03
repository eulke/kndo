use kndo_graph::CodeGraph;
use kndo_model::{
    DeclIdx, DepScope, FileId, ImportResolution, ImportShape, ProjectPath, PublishedSurface,
    ReachColors, Receiver, RefKind, Resolution, Rule, RuleEffect, RulePack, RuleTrigger, SymbolId,
    SymbolKind, TypeExpr, TypeExprKind, UnitKind, Visibility, VisibilityModel,
};
use smol_str::SmolStr;
use std::collections::{HashMap, HashSet, VecDeque};

/// Reachability colors (`PRODUCTION | TEST | TOOLING`) and exemptions for every
/// file and symbol in a `CodeGraph`, computed in a single deterministic flood.
#[derive(Debug, Clone)]
pub struct Liveness {
    file_colors: Vec<ReachColors>,
    symbol_colors: Vec<Vec<ReachColors>>,
    exempt: HashSet<SymbolId>,
    witnesses: HashSet<SymbolId>,
    test_roots: HashSet<SymbolId>,
    /// Files mounted exclusively under test-only mounts (e.g. `#[cfg(test)] mod fixtures;`).
    test_mounted_files: HashSet<FileId>,
    /// Unpublished root library units in library-only repositories (no executables/published units).
    root_library_units: HashSet<usize>,
    /// Names appearing in unresolved/ambiguous references or `ERROR` unread spans.
    /// Kept separate so dead-code analysis degrades cleanly to silence ONLY where
    /// syntax was genuinely ambiguous — never for `External` or discarded locals.
    ambiguous_names: HashSet<SmolStr>,
}

impl Liveness {
    pub fn file_colors(&self, file: FileId) -> ReachColors {
        self.file_colors[file.index()]
    }

    pub fn symbol_colors(&self, sym: SymbolId) -> ReachColors {
        self.symbol_colors[sym.file.index()][sym.index.index()]
    }

    pub fn is_file_alive(&self, file: FileId) -> bool {
        !self.file_colors(file).is_empty()
    }

    pub fn is_symbol_alive(&self, sym: SymbolId) -> bool {
        !self.symbol_colors(sym).is_empty()
    }

    pub fn is_exempt(&self, sym: SymbolId) -> bool {
        self.exempt.contains(&sym)
    }

    pub fn is_witness(&self, sym: SymbolId) -> bool {
        self.witnesses.contains(&sym)
    }

    pub fn is_test_root(&self, sym: SymbolId) -> bool {
        self.test_roots.contains(&sym)
    }

    pub fn is_test_mounted_file(&self, file: FileId) -> bool {
        self.test_mounted_files.contains(&file)
    }

    pub fn is_root_library_unit(&self, unit_idx: usize) -> bool {
        self.root_library_units.contains(&unit_idx)
    }

    pub fn is_ambiguous_name(&self, name: &str) -> bool {
        self.ambiguous_names.contains(name)
    }
}

pub fn compute_liveness(graph: &CodeGraph, rule_packs: &[RulePack]) -> Liveness {
    let n_files = graph.files.len();
    let mut file_colors = vec![ReachColors::empty(); n_files];
    let mut symbol_colors: Vec<Vec<ReachColors>> = graph
        .files
        .iter()
        .map(|f| vec![ReachColors::empty(); f.ir.symbols.len()])
        .collect();
    let mut exempt: HashSet<SymbolId> = HashSet::new();
    let mut witnesses: HashSet<SymbolId> = HashSet::new();
    let mut test_roots: HashSet<SymbolId> = HashSet::new();
    let mut ambiguous_names: HashSet<SmolStr> = HashSet::new();

    let all_rules: Vec<&Rule> = graph
        .language_rules
        .iter()
        .chain(rule_packs.iter().flat_map(|p| p.rules.iter()))
        .collect();

    let mut file_queue: VecDeque<(FileId, ReachColors)> = VecDeque::new();
    let mut sym_queue: VecDeque<(SymbolId, ReachColors)> = VecDeque::new();

    let mut seed_file = |fid: FileId, color: ReachColors| {
        let added = color - file_colors[fid.index()];
        if !added.is_empty() {
            file_colors[fid.index()] |= added;
            file_queue.push_back((fid, added));
        }
    };
    let mut seed_sym = |sid: SymbolId, color: ReachColors| {
        let added = color - symbol_colors[sid.file.index()][sid.index.index()];
        if !added.is_empty() {
            symbol_colors[sid.file.index()][sid.index.index()] |= added;
            sym_queue.push_back((sid, added));
        }
    };

    // --- 1. Seed file-level roots (unit entries, launched files, test/tooling files) ---
    let mut entry_files: HashSet<FileId> = HashSet::new();
    for unit in &graph.units {
        let color = match unit.kind {
            UnitKind::Test | UnitKind::Bench => ReachColors::TEST,
            UnitKind::Tooling | UnitKind::Example => ReachColors::TOOLING,
            UnitKind::Library | UnitKind::Executable => ReachColors::PRODUCTION,
        };
        for entry in &unit.entries {
            if let Some(&fid) = graph.path_to_file.get(entry) {
                entry_files.insert(fid);
                seed_file(fid, color);
            }
        }
    }
    for &fid in &graph.launched_files {
        entry_files.insert(fid);
        seed_file(fid, ReachColors::PRODUCTION);
    }

    // Identify files mounted exclusively via `ImportShape::TestMount` (transitively).
    let test_mounted_files = compute_test_mounted_files(graph, &entry_files);

    // Identify root unpublished library units in pure library repositories (no executables,
    // no published units, and no explicit production-root entry symbols like `main` in that unit).
    let root_library_units = compute_root_library_units(graph, &all_rules);

    for f in &graph.files {
        if f.ir.is_test_file || test_mounted_files.contains(&f.id) {
            seed_file(f.id, ReachColors::TEST);
        }
        // Unit kind roots (e.g. every file in a Test or Tooling unit).
        if let Some(uid) = f.unit {
            match graph.units[uid.index()].kind {
                UnitKind::Test | UnitKind::Bench => seed_file(f.id, ReachColors::TEST),
                UnitKind::Tooling => seed_file(f.id, ReachColors::TOOLING),
                _ => {}
            }
        }
        // File-path declarative rules seed the matching file directly even if it has no symbols.
        for rule in &all_rules {
            if let RuleTrigger::FilePath(pat) = &rule.trigger
                && wildcard_match(pat.as_str(), f.path.as_str())
            {
                match rule.effect {
                    RuleEffect::ProductionRoot => seed_file(f.id, ReachColors::PRODUCTION),
                    RuleEffect::TestRoot => seed_file(f.id, ReachColors::TEST),
                    RuleEffect::ToolingRoot => seed_file(f.id, ReachColors::TOOLING),
                    RuleEffect::Witness | RuleEffect::Exempt => {}
                }
            }
        }
    }

    // --- 2. Seed symbol-level roots (entries, published API, markers, rules) ---
    for f in &graph.files {
        let is_entry_file = entry_files.contains(&f.id);
        let is_test_f = f.ir.is_test_file || test_mounted_files.contains(&f.id);
        let unit_is_non_prod = f.unit.is_some_and(|uid| {
            matches!(
                graph.units[uid.index()].kind,
                UnitKind::Test | UnitKind::Bench | UnitKind::Tooling | UnitKind::Example
            )
        });

        for (i, sym) in f.ir.symbols.iter().enumerate() {
            let sid = SymbolId::new(f.id, DeclIdx(i as u32));

            // Exported symbols of an entry file or published/root-library unit surface are part of its public API.
            if sym.visibility == Visibility::Exported && !is_test_f && !unit_is_non_prod {
                let effective_exported = match graph.symbol_owner(sid) {
                    Some(owner) => graph.symbol(owner).visibility == Visibility::Exported,
                    None => true,
                };
                let surface_all = f.unit.is_some_and(|uid| {
                    let u = &graph.units[uid.index()];
                    (u.published || root_library_units.contains(&uid.index()))
                        && u.published_surface == PublishedSurface::AllExports
                });
                if effective_exported && (is_entry_file || surface_all) {
                    seed_sym(sid, ReachColors::PRODUCTION);
                    seed_file(f.id, ReachColors::PRODUCTION);
                }
            }

            // Evaluate declarative rules (`language_rules` + user `rule_packs`).
            for rule in &all_rules {
                if rule_matches(graph, sid, rule) {
                    match rule.effect {
                        RuleEffect::ProductionRoot => {
                            seed_sym(sid, ReachColors::PRODUCTION);
                            seed_file(f.id, ReachColors::PRODUCTION);
                        }
                        RuleEffect::TestRoot => {
                            test_roots.insert(sid);
                            seed_sym(sid, ReachColors::TEST);
                            seed_file(f.id, ReachColors::TEST);
                        }
                        RuleEffect::ToolingRoot => {
                            seed_sym(sid, ReachColors::TOOLING);
                            seed_file(f.id, ReachColors::TOOLING);
                        }
                        RuleEffect::Witness => {
                            witnesses.insert(sid);
                        }
                        RuleEffect::Exempt => {
                            exempt.insert(sid);
                        }
                    }
                }
            }
        }

        // Re-exports from a production entry file (`export { X } from`, `pub use foo::X`)
        // expose their targets as part of the entry file's public surface.
        if is_entry_file && !is_test_f && !unit_is_non_prod {
            let mut reexp_syms = Vec::new();
            collect_reexported_symbols(
                graph,
                f.id,
                &mut HashSet::new(),
                &mut HashSet::new(),
                &mut reexp_syms,
            );
            for sid in reexp_syms {
                seed_sym(sid, ReachColors::PRODUCTION);
                seed_file(sid.file, ReachColors::PRODUCTION);
            }
        }
    }

    // Precompute published-surface symbols for `PublishedSurface::EntriesOnly` units so
    // non-exported contract types referenced only by private helpers are never promoted to surface.
    let published_surface_syms = compute_published_surface_syms(
        graph,
        &entry_files,
        &test_mounted_files,
        &root_library_units,
    );

    // Pre-index live namespace-import file dependencies for languages where `namespace_is_value`
    // is enabled (covers empty modules and dotted `import pkg.mod` values).
    let mut file_ns_targets: Vec<Vec<FileId>> = vec![Vec::new(); n_files];
    let mut sym_ns_targets: HashMap<SymbolId, Vec<FileId>> = HashMap::new();
    for f in &graph.files {
        if !f.semantics.namespace_is_value {
            continue;
        }
        for (r_idx, r) in f.ir.references.iter().enumerate() {
            if f.ref_resolutions[r_idx].is_ambiguous() {
                continue;
            }
            let targets = namespace_import_targets_for_ref(graph, f, r);
            if targets.is_empty() {
                continue;
            }
            if let Some(enc) = r.enclosing {
                sym_ns_targets
                    .entry(SymbolId::new(f.id, enc))
                    .or_default()
                    .extend(targets);
            } else {
                file_ns_targets[f.id.index()].extend(targets);
            }
        }
    }

    // --- 3. Propagate colors across real symbol & file edges until fixpoint ---
    while !file_queue.is_empty() || !sym_queue.is_empty() {
        while let Some((fid, color)) = file_queue.pop_front() {
            let f = graph.file(fid);
            // Package initializer files (e.g. `__init__.py`) execute when any module in the
            // package (or a nested subpackage) is reached.
            if !f.semantics.package_init_files.is_empty() {
                let mut cur_dir = f.path.dir();
                while !cur_dir.is_empty() {
                    let mut found_init = false;
                    for init_name in f.semantics.package_init_files {
                        let init_path = ProjectPath::new(format!("{cur_dir}/{init_name}"));
                        if let Some(&init_fid) = graph.path_to_file.get(&init_path) {
                            found_init = true;
                            if init_fid != fid {
                                let added = color - file_colors[init_fid.index()];
                                if !added.is_empty() {
                                    file_colors[init_fid.index()] |= added;
                                    file_queue.push_back((init_fid, added));
                                }
                            }
                        }
                    }
                    if !found_init {
                        break;
                    }
                    cur_dir = cur_dir.rsplit_once('/').map_or("", |(p, _)| p);
                }
            }
            // Top-level live references using `ImportShape::Namespace` keep target files alive.
            for &t in &file_ns_targets[fid.index()] {
                let added = color - file_colors[t.index()];
                if !added.is_empty() {
                    file_colors[t.index()] |= added;
                    file_queue.push_back((t, added));
                }
            }
            // File-level top-level references (enclosing == None) keep their targets alive.
            for (r_idx, r) in f.ir.references.iter().enumerate() {
                if r.enclosing.is_none()
                    && let Resolution::Project(targets) = &f.ref_resolutions[r_idx]
                {
                    for &t in targets {
                        let added = color - symbol_colors[t.file.index()][t.index.index()];
                        if !added.is_empty() {
                            symbol_colors[t.file.index()][t.index.index()] |= added;
                            sym_queue.push_back((t, added));
                        }
                        let f_added = color - file_colors[t.file.index()];
                        if !f_added.is_empty() {
                            file_colors[t.file.index()] |= f_added;
                            file_queue.push_back((t.file, f_added));
                        }
                    }
                }
            }
            // Side-effect, re-export, mount, and barrel-file imports propagate file liveness directly.
            // Test-gated mounts (`TestMount`) propagate ONLY `ReachColors::TEST`.
            for (i, imp) in f.ir.imports.iter().enumerate() {
                let is_test_mount = matches!(imp.shape, ImportShape::TestMount);
                let always_live_edge = is_test_mount
                    || matches!(
                        imp.shape,
                        ImportShape::SideEffect
                            | ImportShape::Reexport(_)
                            | ImportShape::ReexportAll
                            | ImportShape::Mount
                            | ImportShape::Include
                    );
                let edge_color = if is_test_mount {
                    ReachColors::TEST
                } else {
                    color
                };
                if let ImportResolution::Files(targets) = &f.import_resolutions[i] {
                    for &t in targets {
                        let tf = graph.file(t);
                        let target_is_barrel = tf.ir.imports.iter().any(|ti| {
                            matches!(
                                ti.shape,
                                ImportShape::Reexport(_) | ImportShape::ReexportAll
                            )
                        });
                        // Global stylesheets / flat-global assets linked via `<link rel="stylesheet">`
                        // or `@import` execute unconditionally even if they declare only tag rules.
                        let target_is_flat_global_glob = matches!(imp.shape, ImportShape::Glob)
                            && tf.semantics.visibility_model == VisibilityModel::FlatGlobal;
                        if always_live_edge || target_is_barrel || target_is_flat_global_glob {
                            let added = edge_color - file_colors[t.index()];
                            if !added.is_empty() {
                                file_colors[t.index()] |= added;
                                file_queue.push_back((t, added));
                            }
                        }
                    }
                }
            }
            // Test files (including test-mounted helper files and test-only workspace units)
            // root all symbols declared inside them.
            let in_test_unit = f.unit.is_some_and(|u| {
                matches!(
                    graph.units[u.index()].kind,
                    UnitKind::Test | UnitKind::Bench
                )
            });
            if color.contains(ReachColors::TEST)
                && (f.ir.is_test_file || test_mounted_files.contains(&f.id) || in_test_unit)
            {
                for (i, slot) in symbol_colors[fid.index()].iter_mut().enumerate() {
                    let sid = SymbolId::new(fid, DeclIdx(i as u32));
                    let added = ReachColors::TEST - *slot;
                    if !added.is_empty() {
                        *slot |= added;
                        sym_queue.push_back((sid, added));
                    }
                }
            }
        }

        while let Some((sid, color)) = sym_queue.pop_front() {
            // A live symbol makes its file alive.
            let f_added = color - file_colors[sid.file.index()];
            if !f_added.is_empty() {
                file_colors[sid.file.index()] |= f_added;
                file_queue.push_back((sid.file, f_added));
            }
            // A live member keeps its owner type alive.
            if let Some(owner) = graph.symbol_owner(sid) {
                let o_added = color - symbol_colors[owner.file.index()][owner.index.index()];
                if !o_added.is_empty() {
                    symbol_colors[owner.file.index()][owner.index.index()] |= o_added;
                    sym_queue.push_back((owner, o_added));
                }
            }
            // Live references inside this symbol that use `ImportShape::Namespace` keep
            // target files alive even when the target module contains zero declarations.
            if let Some(ns_targets) = sym_ns_targets.get(&sid) {
                for &t in ns_targets {
                    let tf_added = color - file_colors[t.index()];
                    if !tf_added.is_empty() {
                        file_colors[t.index()] |= tf_added;
                        file_queue.push_back((t, tf_added));
                    }
                }
            }
            // Follow every real outgoing reference from this symbol!
            for edge in graph.outgoing_for(sid) {
                let t = edge.to_symbol;
                let added = color - symbol_colors[t.file.index()][t.index.index()];
                if !added.is_empty() {
                    symbol_colors[t.file.index()][t.index.index()] |= added;
                    sym_queue.push_back((t, added));
                }
                let tf_added = color - file_colors[t.file.index()];
                if !tf_added.is_empty() {
                    file_colors[t.file.index()] |= tf_added;
                    file_queue.push_back((t.file, tf_added));
                }
            }
            // Method-level interface/trait dispatch propagation:
            // - A live concrete method overriding a supertype interface method keeps that
            //   interface method alive with the same color.
            // - A live interface method propagates its color to direct method-level implementors
            //   (e.g. `impl Trait for BuiltinType` where no project owner type exists).
            let cur_sym = graph.symbol(sid);
            if cur_sym.kind == SymbolKind::Method
                && let Some(owner) = graph.symbol_owner(sid)
            {
                let cur_name = cur_sym.name.as_str();
                if graph.symbol(owner).kind == SymbolKind::Interface {
                    if let Some(subs) = graph.subtypes.get(&owner) {
                        for &sub in subs {
                            let sub_sym = graph.symbol(sub);
                            if sub_sym.kind == SymbolKind::Method && sub_sym.name == cur_name {
                                witnesses.insert(sub);
                                let s_added =
                                    color - symbol_colors[sub.file.index()][sub.index.index()];
                                if !s_added.is_empty() {
                                    symbol_colors[sub.file.index()][sub.index.index()] |= s_added;
                                    sym_queue.push_back((sub, s_added));
                                }
                            }
                        }
                    }
                } else if let Some(sups) = graph.supertypes.get(&owner) {
                    let mut sup_stack: Vec<SymbolId> = sups.clone();
                    let mut seen_sups = HashSet::new();
                    while let Some(sup) = sup_stack.pop() {
                        if !seen_sups.insert(sup) {
                            continue;
                        }
                        if graph.symbol(sup).kind == SymbolKind::Interface
                            && let Some(sup_members) = graph.type_members.get(&sup)
                        {
                            for &sm in sup_members {
                                let sm_sym = graph.symbol(sm);
                                if sm_sym.kind == SymbolKind::Method && sm_sym.name == cur_name {
                                    let sm_added =
                                        color - symbol_colors[sm.file.index()][sm.index.index()];
                                    if !sm_added.is_empty() {
                                        symbol_colors[sm.file.index()][sm.index.index()] |=
                                            sm_added;
                                        sym_queue.push_back((sm, sm_added));
                                    }
                                }
                            }
                        }
                        if let Some(next_sups) = graph.supertypes.get(&sup) {
                            sup_stack.extend(next_sups.iter().copied());
                        }
                    }
                }
            }
            // If `sid` is a live type, check witnesses:
            // - members overriding a supertype member (internal or external) stay alive with their owner;
            // - if the owner type itself is a witness (e.g. serialization/CLI derive macro), its
            //   fields and enum variants are structurally consumed by that witness too!
            // - if `contract_type_members_are_surface` is enabled and `sid` is a `PRODUCTION`-live
            //   exported contract type (`Interface` or type alias) in a published/root-library unit,
            //   its exported members form part of the published API surface!
            let is_published_contract = color.contains(ReachColors::PRODUCTION)
                && f_of(graph, sid.file)
                    .semantics
                    .contract_type_members_are_surface
                && cur_sym.visibility == Visibility::Exported
                && is_contract_type(cur_sym)
                && f_of(graph, sid.file).unit.is_some_and(|uid| {
                    let u = &graph.units[uid.index()];
                    (u.published || root_library_units.contains(&uid.index()))
                        && !matches!(
                            u.kind,
                            UnitKind::Test
                                | UnitKind::Bench
                                | UnitKind::Tooling
                                | UnitKind::Example
                        )
                        && (u.published_surface == PublishedSurface::AllExports
                            || published_surface_syms.contains(&sid))
                });
            if let Some(members) = graph.type_members.get(&sid) {
                let has_ext_super = graph
                    .external_supertypes
                    .get(&sid)
                    .is_some_and(|v| !v.is_empty());
                let owner_is_witness = witnesses.contains(&sid);
                for &mid in members {
                    let m_sym = graph.symbol(mid);
                    if is_published_contract && m_sym.visibility == Visibility::Exported {
                        let m_added = ReachColors::PRODUCTION
                            - symbol_colors[mid.file.index()][mid.index.index()];
                        if !m_added.is_empty() {
                            symbol_colors[mid.file.index()][mid.index.index()] |= m_added;
                            sym_queue.push_back((mid, m_added));
                        }
                    }
                    if m_sym.kind == SymbolKind::Constructor
                        && m_sym.visibility == Visibility::Exported
                        && cur_sym.visibility == Visibility::Exported
                    {
                        let m_added = color - symbol_colors[mid.file.index()][mid.index.index()];
                        if !m_added.is_empty() {
                            symbol_colors[mid.file.index()][mid.index.index()] |= m_added;
                            sym_queue.push_back((mid, m_added));
                        }
                    }
                    let m_name = m_sym.name.as_str();
                    let overrides_super = has_ext_super || supertype_has_member(graph, sid, m_name);
                    let data_member_of_witness = owner_is_witness
                        && matches!(m_sym.kind, SymbolKind::Field | SymbolKind::EnumVariant);
                    if overrides_super || data_member_of_witness || witnesses.contains(&mid) {
                        witnesses.insert(mid);
                        let m_added = color - symbol_colors[mid.file.index()][mid.index.index()];
                        if !m_added.is_empty() {
                            symbol_colors[mid.file.index()][mid.index.index()] |= m_added;
                            sym_queue.push_back((mid, m_added));
                        }
                    }
                }
            }
        }
    }

    // --- 4. Collect ambiguous names & unread names ONLY from reachable files ---
    for f in &graph.files {
        if file_colors[f.id.index()].is_empty() {
            continue;
        }
        for u in &f.ir.unread {
            for name in &u.names {
                ambiguous_names.insert(name.clone());
            }
        }
        for (i, res) in f.ref_resolutions.iter().enumerate() {
            if res.is_ambiguous() {
                ambiguous_names.insert(f.ir.references[i].name.clone());
            }
        }
    }

    Liveness {
        file_colors,
        symbol_colors,
        exempt,
        witnesses,
        test_roots,
        test_mounted_files,
        root_library_units,
        ambiguous_names,
    }
}

#[inline]
fn f_of(graph: &CodeGraph, fid: FileId) -> &kndo_graph::GraphFile {
    graph.file(fid)
}

#[inline]
fn is_contract_type(sym: &kndo_model::Symbol) -> bool {
    sym.kind == SymbolKind::Interface
        || (sym.kind == SymbolKind::Type && sym.declared_type.is_some())
}

fn namespace_import_targets_for_ref(
    graph: &CodeGraph,
    f: &kndo_graph::GraphFile,
    r: &kndo_model::Reference,
) -> Vec<FileId> {
    if let Some(idx) = r.via_import {
        let Some(imp) = f.ir.imports.get(idx.index()) else {
            return Vec::new();
        };
        let ImportShape::Namespace { local } = &imp.shape else {
            return Vec::new();
        };
        let local_dot = format!("{local}.");
        if imp.specifier == local.as_str() || !imp.specifier.starts_with(&local_dot) {
            return match &f.import_resolutions[idx.index()] {
                ImportResolution::Files(targets) => targets.to_vec(),
                _ => Vec::new(),
            };
        }
        return collect_exact_or_package_init_targets(graph, f, local.as_str(), local.as_str());
    }

    let mut rev_segs = vec![r.name.as_str()];
    let mut cur_recv = &r.receiver;
    let mut root_imp = None;
    for _ in 0..16 {
        match cur_recv {
            Receiver::Namespace(idx) => {
                root_imp = Some(*idx);
                break;
            }
            Receiver::ValueOf(prev_ref) => {
                let prev = &f.ir.references[prev_ref.index()];
                rev_segs.push(prev.name.as_str());
                cur_recv = &prev.receiver;
            }
            _ => return Vec::new(),
        }
    }
    let Some(root_idx) = root_imp else {
        return Vec::new();
    };
    let Some(imp) = f.ir.imports.get(root_idx.index()) else {
        return Vec::new();
    };
    let ImportShape::Namespace { local } = &imp.shape else {
        return Vec::new();
    };
    rev_segs.reverse();
    let full_spec = format!("{local}.{}", rev_segs.join("."));
    collect_exact_or_package_init_targets(graph, f, local.as_str(), &full_spec)
}

fn collect_exact_or_package_init_targets(
    graph: &CodeGraph,
    f: &kndo_graph::GraphFile,
    local: &str,
    full_spec: &str,
) -> Vec<FileId> {
    let mut out = Vec::new();
    for (i, cand) in f.ir.imports.iter().enumerate() {
        let ImportShape::Namespace { local: cl } = &cand.shape else {
            continue;
        };
        if cl != local {
            continue;
        }
        if cand.specifier == full_spec
            && let ImportResolution::Files(targets) = &f.import_resolutions[i]
        {
            out.extend_from_slice(targets.as_slice());
        }
    }
    if !out.is_empty() || f.semantics.package_init_files.is_empty() {
        out.sort();
        out.dedup();
        return out;
    }

    // Intermediate dotted package segment (e.g. `pymin.sub` when `import pymin.sub.mod_a`):
    // activate ONLY the package's initializer file, never leaf sibling modules.
    let prefix_dot = format!("{full_spec}.");
    let prefix_slash = full_spec.replace('.', "/");
    let slash_suffix = format!("/{prefix_slash}");
    for (i, cand) in f.ir.imports.iter().enumerate() {
        let ImportShape::Namespace { local: cl } = &cand.shape else {
            continue;
        };
        if cl != local || !cand.specifier.starts_with(&prefix_dot) {
            continue;
        }
        if let ImportResolution::Files(targets) = &f.import_resolutions[i] {
            for &t in targets {
                let mut cur_dir = graph.file(t).path.dir();
                while !cur_dir.is_empty() {
                    if cur_dir == prefix_slash || cur_dir.ends_with(&slash_suffix) {
                        for init_name in f.semantics.package_init_files {
                            let init_path = ProjectPath::new(format!("{cur_dir}/{init_name}"));
                            if let Some(&init_fid) = graph.path_to_file.get(&init_path) {
                                out.push(init_fid);
                            }
                        }
                        break;
                    }
                    cur_dir = cur_dir.rsplit_once('/').map_or("", |(p, _)| p);
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

fn collect_type_expr_names(ty: &TypeExpr, out: &mut HashSet<SmolStr>) {
    if !ty.name.is_empty() && ty.kind != TypeExprKind::Builtin {
        out.insert(ty.name.clone());
    }
    for arg in &ty.args {
        collect_type_expr_names(arg, out);
    }
}

fn is_effective_exported(graph: &CodeGraph, sid: SymbolId) -> bool {
    if graph.symbol(sid).visibility != Visibility::Exported {
        return false;
    }
    match graph.symbol_owner(sid) {
        Some(owner) => graph.symbol(owner).visibility == Visibility::Exported,
        None => true,
    }
}

fn is_prod_surface_eligible(graph: &CodeGraph, sid: SymbolId) -> bool {
    let f = graph.file(sid.file);
    if f.ir.is_test_file || !is_effective_exported(graph, sid) {
        return false;
    }
    f.unit.is_some_and(|uid| {
        !matches!(
            graph.units[uid.index()].kind,
            UnitKind::Test | UnitKind::Bench | UnitKind::Tooling | UnitKind::Example
        )
    })
}

fn compute_published_surface_syms(
    graph: &CodeGraph,
    entry_files: &HashSet<FileId>,
    test_mounted_files: &HashSet<FileId>,
    root_library_units: &HashSet<usize>,
) -> HashSet<SymbolId> {
    let mut surface: HashSet<SymbolId> = HashSet::new();
    let mut queue: VecDeque<SymbolId> = VecDeque::new();

    let mut enqueue = |sid: SymbolId| {
        if is_prod_surface_eligible(graph, sid) && surface.insert(sid) {
            queue.push_back(sid);
        }
    };

    for f in &graph.files {
        if !entry_files.contains(&f.id) || f.ir.is_test_file || test_mounted_files.contains(&f.id) {
            continue;
        }
        let is_entries_only_pub = f.unit.is_some_and(|uid| {
            let u = &graph.units[uid.index()];
            (u.published || root_library_units.contains(&uid.index()))
                && u.published_surface == PublishedSurface::EntriesOnly
                && !matches!(
                    u.kind,
                    UnitKind::Test | UnitKind::Bench | UnitKind::Tooling | UnitKind::Example
                )
        });
        if !is_entries_only_pub {
            continue;
        }
        for i in 0..f.ir.symbols.len() {
            enqueue(SymbolId::new(f.id, DeclIdx(i as u32)));
        }
        let mut reexp_syms = Vec::new();
        collect_reexported_symbols(
            graph,
            f.id,
            &mut HashSet::new(),
            &mut HashSet::new(),
            &mut reexp_syms,
        );
        for rsid in reexp_syms {
            enqueue(rsid);
        }
    }

    while let Some(sid) = queue.pop_front() {
        let sym = graph.symbol(sid);
        if let Some(members) = graph.type_members.get(&sid) {
            for &mid in members {
                if is_prod_surface_eligible(graph, mid) && surface.insert(mid) {
                    queue.push_back(mid);
                }
            }
        }
        if let Some(sups) = graph.supertypes.get(&sid) {
            for &sup in sups {
                if is_prod_surface_eligible(graph, sup) && surface.insert(sup) {
                    queue.push_back(sup);
                }
            }
        }
        let f = graph.file(sid.file);
        if is_contract_type(sym) || (sym.kind == SymbolKind::Field && sym.init_ref.is_none()) {
            for edge in graph.outgoing_for(sid) {
                if f.ir.references[edge.ref_index.index()].kind == RefKind::Type
                    && is_prod_surface_eligible(graph, edge.to_symbol)
                    && surface.insert(edge.to_symbol)
                {
                    queue.push_back(edge.to_symbol);
                }
            }
        } else {
            let mut sig_names: HashSet<SmolStr> = HashSet::new();
            if let Some(dt) = &sym.declared_type {
                collect_type_expr_names(dt, &mut sig_names);
            }
            if let Some(rt) = &sym.return_type {
                collect_type_expr_names(rt, &mut sig_names);
            }
            for p in &sym.params {
                if let Some(pt) = &p.ty {
                    collect_type_expr_names(pt, &mut sig_names);
                }
            }
            if !sig_names.is_empty() {
                for edge in graph.outgoing_for(sid) {
                    let r = &f.ir.references[edge.ref_index.index()];
                    if r.kind == RefKind::Type
                        && (sig_names.contains(&r.name)
                            || sig_names.contains(&graph.symbol(edge.to_symbol).name))
                        && is_prod_surface_eligible(graph, edge.to_symbol)
                        && surface.insert(edge.to_symbol)
                    {
                        queue.push_back(edge.to_symbol);
                    }
                }
            }
        }
    }

    surface
}

fn compute_test_mounted_files(graph: &CodeGraph, entry_files: &HashSet<FileId>) -> HashSet<FileId> {
    let mut incoming_mounts: Vec<Vec<(FileId, bool)>> = vec![Vec::new(); graph.files.len()];
    for f in &graph.files {
        for (imp, res) in f.ir.imports.iter().zip(&f.import_resolutions) {
            let is_test_mount = match imp.shape {
                ImportShape::TestMount => true,
                ImportShape::Mount => false,
                _ => continue,
            };
            if let ImportResolution::Files(targets) = res {
                for &t in targets {
                    if t != f.id {
                        incoming_mounts[t.index()].push((f.id, is_test_mount));
                    }
                }
            }
        }
    }

    let mut test_mounted: HashSet<FileId> = HashSet::new();
    loop {
        let mut changed = false;
        for f in &graph.files {
            if f.ir.is_test_file || entry_files.contains(&f.id) || test_mounted.contains(&f.id) {
                continue;
            }
            let mounts = &incoming_mounts[f.id.index()];
            if mounts.is_empty() {
                continue;
            }
            let all_test = mounts.iter().all(|&(src, is_test_mount)| {
                is_test_mount || graph.file(src).ir.is_test_file || test_mounted.contains(&src)
            });
            if all_test {
                test_mounted.insert(f.id);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    test_mounted
}

fn compute_root_library_units(graph: &CodeGraph, all_rules: &[&Rule]) -> HashSet<usize> {
    let mut out = HashSet::new();
    if graph.units.is_empty() {
        return out;
    }
    let has_exec_or_published = graph
        .units
        .iter()
        .any(|u| u.kind == UnitKind::Executable || u.published);
    if has_exec_or_published {
        return out;
    }
    // Check which units contain an explicit ProductionRoot symbol (such as `fn main()`).
    let mut unit_has_prod_root: HashSet<usize> = HashSet::new();
    for f in &graph.files {
        let Some(uid) = f.unit else {
            continue;
        };
        if f.ir.is_test_file {
            continue;
        }
        for i in 0..f.ir.symbols.len() {
            let sid = SymbolId::new(f.id, DeclIdx(i as u32));
            if all_rules
                .iter()
                .any(|r| r.effect == RuleEffect::ProductionRoot && rule_matches(graph, sid, r))
            {
                unit_has_prod_root.insert(uid.index());
                break;
            }
        }
    }
    if !unit_has_prod_root.is_empty() {
        return out;
    }

    // Pure unpublished library repository: top-level library units (not depended on by another
    // non-test unit in the same ecosystem) form the repository's public library API.
    for (i, u) in graph.units.iter().enumerate() {
        if u.kind != UnitKind::Library || u.published_surface != PublishedSurface::AllExports {
            continue;
        }
        let depended_on_by_prod = graph.units.iter().enumerate().any(|(j, other)| {
            j != i
                && other.ecosystem == u.ecosystem
                && !matches!(other.kind, UnitKind::Test | UnitKind::Bench)
                && other.dependencies.iter().any(|dep| {
                    dep.scope != DepScope::Dev
                        && (dep.name == u.name
                            || dep.matches_import(u.name.as_str(), u.subpackage_separator)
                            || u.module_path
                                .as_deref()
                                .is_some_and(|m| dep.matches_import(m, u.subpackage_separator)))
                })
        });
        if !depended_on_by_prod {
            out.insert(i);
        }
    }
    out
}

fn collect_reexported_symbols(
    graph: &CodeGraph,
    file_id: FileId,
    visited_all: &mut HashSet<FileId>,
    visited_named: &mut HashSet<(FileId, SmolStr)>,
    out: &mut Vec<SymbolId>,
) {
    if !visited_all.insert(file_id) {
        return;
    }
    let f = graph.file(file_id);
    for (imp, res) in f.ir.imports.iter().zip(&f.import_resolutions) {
        let ImportResolution::Files(targets) = res else {
            continue;
        };
        match &imp.shape {
            ImportShape::Reexport(bs) => {
                for &t in targets {
                    let tf = graph.file(t);
                    for b in bs {
                        if b.imported == "*" {
                            for (i, sym) in tf.ir.symbols.iter().enumerate() {
                                if sym.owner.is_none()
                                    && sym.owner_type.is_none()
                                    && sym.visibility == Visibility::Exported
                                {
                                    out.push(SymbolId::new(t, DeclIdx(i as u32)));
                                }
                            }
                            collect_reexported_symbols(graph, t, visited_all, visited_named, out);
                            continue;
                        }
                        let mut found = false;
                        for (i, sym) in tf.ir.symbols.iter().enumerate() {
                            if sym.owner.is_none()
                                && sym.owner_type.is_none()
                                && sym.visibility >= Visibility::Namespace
                                && (sym.exported_as.as_ref().unwrap_or(&sym.name) == &b.imported
                                    || sym.additional_exports.contains(&b.imported))
                            {
                                out.push(SymbolId::new(t, DeclIdx(i as u32)));
                                found = true;
                            }
                        }
                        if !found {
                            collect_reexported_named(
                                graph,
                                t,
                                b.imported.as_str(),
                                visited_all,
                                visited_named,
                                out,
                            );
                        }
                    }
                }
            }
            ImportShape::ReexportAll => {
                for &t in targets {
                    let tf = graph.file(t);
                    for (i, sym) in tf.ir.symbols.iter().enumerate() {
                        if sym.owner.is_none()
                            && sym.owner_type.is_none()
                            && sym.visibility == Visibility::Exported
                        {
                            out.push(SymbolId::new(t, DeclIdx(i as u32)));
                        }
                    }
                    collect_reexported_symbols(graph, t, visited_all, visited_named, out);
                }
            }
            _ => {}
        }
    }
}

fn collect_reexported_named(
    graph: &CodeGraph,
    file_id: FileId,
    name: &str,
    visited_all: &mut HashSet<FileId>,
    visited_named: &mut HashSet<(FileId, SmolStr)>,
    out: &mut Vec<SymbolId>,
) {
    if !visited_named.insert((file_id, SmolStr::new(name))) {
        return;
    }
    let f = graph.file(file_id);
    let mut found = false;
    for (i, sym) in f.ir.symbols.iter().enumerate() {
        if sym.owner.is_none()
            && sym.owner_type.is_none()
            && sym.visibility >= Visibility::Namespace
            && (sym.exported_as.as_ref().unwrap_or(&sym.name) == name
                || sym.additional_exports.iter().any(|a| a == name))
        {
            out.push(SymbolId::new(file_id, DeclIdx(i as u32)));
            found = true;
        }
    }
    if found {
        return;
    }
    for (imp, res) in f.ir.imports.iter().zip(&f.import_resolutions) {
        let ImportResolution::Files(targets) = res else {
            continue;
        };
        match &imp.shape {
            ImportShape::Reexport(bs) => {
                for b in bs {
                    if b.local == name {
                        for &t in targets {
                            if b.imported == "*" {
                                let tf = graph.file(t);
                                for (i, sym) in tf.ir.symbols.iter().enumerate() {
                                    if sym.owner.is_none()
                                        && sym.owner_type.is_none()
                                        && sym.visibility == Visibility::Exported
                                    {
                                        out.push(SymbolId::new(t, DeclIdx(i as u32)));
                                    }
                                }
                                collect_reexported_symbols(
                                    graph,
                                    t,
                                    visited_all,
                                    visited_named,
                                    out,
                                );
                            } else {
                                collect_reexported_named(
                                    graph,
                                    t,
                                    b.imported.as_str(),
                                    visited_all,
                                    visited_named,
                                    out,
                                );
                            }
                        }
                    }
                }
            }
            ImportShape::ReexportAll => {
                for &t in targets {
                    collect_reexported_named(graph, t, name, visited_all, visited_named, out);
                }
            }
            _ => {}
        }
    }
}

fn supertype_has_member(graph: &CodeGraph, type_id: SymbolId, name: &str) -> bool {
    let mut stack: Vec<SymbolId> = graph.supertypes.get(&type_id).cloned().unwrap_or_default();
    let mut seen = HashSet::new();
    while let Some(sup) = stack.pop() {
        if !seen.insert(sup) {
            continue;
        }
        if let Some(ms) = graph.type_members.get(&sup)
            && ms.iter().any(|&m| graph.symbol(m).name == name)
        {
            return true;
        }
        if let Some(nexts) = graph.supertypes.get(&sup) {
            stack.extend(nexts.iter().copied());
        }
    }
    false
}

fn rule_matches(graph: &CodeGraph, sid: SymbolId, rule: &Rule) -> bool {
    let f = graph.file(sid.file);
    let sym = graph.symbol(sid);
    match &rule.trigger {
        RuleTrigger::Marker(pat) => sym
            .markers
            .iter()
            .any(|m| wildcard_match(pat.as_str(), m.name.as_str())),
        RuleTrigger::Name {
            pattern,
            test_files_only,
        } => {
            if *test_files_only && !f.ir.is_test_file {
                return false;
            }
            let top_level_only = matches!(
                rule.effect,
                RuleEffect::ProductionRoot | RuleEffect::TestRoot | RuleEffect::ToolingRoot
            );
            if top_level_only && (sym.owner.is_some() || sym.owner_type.is_some()) {
                return false;
            }
            wildcard_match(pattern.as_str(), sym.name.as_str())
        }
        RuleTrigger::InheritsFrom { base, member } => {
            if let Some(m_pat) = member
                && !wildcard_match(m_pat.as_str(), sym.name.as_str())
            {
                return false;
            }
            let type_id = graph.symbol_owner(sid).unwrap_or(sid);
            if let Some(exts) = graph.external_supertypes.get(&type_id)
                && exts
                    .iter()
                    .any(|e| wildcard_match(base.as_str(), e.as_str()))
            {
                return true;
            }
            if let Some(sups) = graph.supertypes.get(&type_id)
                && sups
                    .iter()
                    .any(|&s| wildcard_match(base.as_str(), graph.symbol(s).name.as_str()))
            {
                return true;
            }
            false
        }
        RuleTrigger::FilePath(pat) => {
            if !wildcard_match(pat.as_str(), f.path.as_str()) {
                return false;
            }
            // FilePath rules seed top-level exported symbols (or exempt/witness any symbol).
            let is_root = matches!(
                rule.effect,
                RuleEffect::ProductionRoot | RuleEffect::TestRoot | RuleEffect::ToolingRoot
            );
            if is_root {
                sym.visibility == Visibility::Exported
                    && sym.owner.is_none()
                    && sym.owner_type.is_none()
            } else {
                true
            }
        }
    }
}

/// Simple `*` wildcard matcher.
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let mut rest = text;
    if !parts[0].is_empty() {
        let Some(after) = rest.strip_prefix(parts[0]) else {
            return false;
        };
        rest = after;
    }
    for part in &parts[1..parts.len() - 1] {
        if part.is_empty() {
            continue;
        }
        let Some(pos) = rest.find(part) else {
            return false;
        };
        rest = &rest[pos + part.len()..];
    }
    let last = parts[parts.len() - 1];
    if !last.is_empty() {
        rest.ends_with(last)
    } else {
        true
    }
}
