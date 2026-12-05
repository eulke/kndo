use crate::packs::{
    OverrideSet, RuntimeOverlay, ecosystem_matches_liveness, path_matches_pattern,
    symbol_inherits_from, wildcard_match,
};
use crate::unused_code::compute_unused_code;
use kndo_graph::{CodeGraph, GraphFile};
use kndo_model::{
    ApiSurface, DeclIdx, DepScope, FileId, FileRole, ImportResolution, ImportShape, ProjectPath,
    ReachColors, Receiver, RefKind, RelationKind, Resolution, RuleEffect, RulePack, RuleTrigger,
    Span, SymbolId, SymbolKind, TypeExpr, TypeExprKind, UnitId, UnitKind, Visibility,
    VisibilityModel,
};
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::collections::{HashMap, HashSet, VecDeque};

/// Scoped provenance of an ambiguous reference or `ERROR` unread span.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AmbigSite {
    Unread {
        file: FileId,
        unit: Option<UnitId>,
        eco: Option<&'static str>,
    },
    Bare {
        file: FileId,
        unit: Option<UnitId>,
        eco: Option<&'static str>,
        enclosing: Option<SymbolId>,
        via_import_files: Option<SmallVec<[FileId; 2]>>,
    },
    Member {
        file: FileId,
        unit: Option<UnitId>,
        eco: Option<&'static str>,
        enclosing: Option<SymbolId>,
        target_types: Option<SmallVec<[SymbolId; 2]>>,
        target_files: Option<SmallVec<[FileId; 2]>>,
        is_namespace_or_unbound: bool,
    },
}

impl AmbigSite {
    fn meta(&self) -> (FileId, Option<UnitId>, Option<&'static str>) {
        match *self {
            Self::Unread { file, unit, eco }
            | Self::Bare {
                file, unit, eco, ..
            }
            | Self::Member {
                file, unit, eco, ..
            } => (file, unit, eco),
        }
    }

    /// The declaration whose body or signature contains the site, `None` at top
    /// level. A parse-error span has no reliable one, so it reports `None` too.
    fn enclosing(&self) -> Option<SymbolId> {
        match *self {
            Self::Unread { .. } => None,
            Self::Bare { enclosing, .. } | Self::Member { enclosing, .. } => enclosing,
        }
    }
}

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
    /// Scoped sites of unresolved/ambiguous references or `ERROR` unread spans.
    /// Kept separate so dead-code analysis degrades cleanly to silence ONLY where
    /// syntax was genuinely ambiguous and could plausibly target the symbol.
    ambiguous_sites: HashMap<SmolStr, Vec<AmbigSite>>,
    /// Transitive unit dependency reachability: `unit_reaches[u]` contains every unit
    /// index reachable from `u` (including `u` itself).
    unit_reaches: Vec<HashSet<usize>>,
    /// Unitless files (`unit == None`) reachable via imports from each unit.
    unit_reaches_none_files: Vec<HashSet<FileId>>,
    /// Units reachable via imports from each unitless file.
    none_file_reaches_units: HashMap<FileId, HashSet<usize>>,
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
        self.ambiguous_sites.contains_key(name)
    }

    /// Scoped ambiguity check: returns `true` only if at least one ambiguous reference or
    /// `ERROR` unread span with `sym`'s name can plausibly target `sid` given ecosystem,
    /// unit reachability, visibility, receiver/import scoping, and check mode.
    pub fn is_ambiguous_symbol(
        &self,
        graph: &CodeGraph,
        sid: SymbolId,
        cross_file_only: bool,
        prod_only: bool,
    ) -> bool {
        self.any_ambiguous_site(graph, sid, cross_file_only, prod_only, |_, _| true)
    }

    /// Like [`Self::is_ambiguous_symbol`], but counts only the sites for which
    /// `counts(file, enclosing)` is true, so a caller can pass over sites in
    /// code it already knows to be unused.
    pub fn any_ambiguous_site(
        &self,
        graph: &CodeGraph,
        sid: SymbolId,
        cross_file_only: bool,
        prod_only: bool,
        mut counts: impl FnMut(FileId, Option<SymbolId>) -> bool,
    ) -> bool {
        let sym = graph.symbol(sid);
        let Some(sites) = self.ambiguous_sites.get(sym.name.as_str()) else {
            return false;
        };
        let g = graph.file(sid.file);
        let g_owner = graph.symbol_owner(sid);
        let is_member = g_owner.is_some() || sym.owner_type.is_some();

        for site in sites {
            let (site_file, site_unit, site_eco) = site.meta();
            if cross_file_only && site_file == sid.file {
                continue;
            }
            if prod_only
                && !self
                    .file_colors(site_file)
                    .contains(ReachColors::PRODUCTION)
            {
                continue;
            }
            if let (Some(se), Some(ge)) = (site_eco, g.semantics.ecosystem)
                && se != ge
            {
                continue;
            }
            if !self.is_unit_reachable(graph, site_file, site_unit, sid.file, g.unit) {
                continue;
            }
            let sf = graph.file(site_file);
            match site {
                AmbigSite::Unread { .. } => {
                    if (site_file == sid.file
                        || cross_file_visibility_allows(graph, g, sym, sf, site_unit))
                        && counts(site_file, site.enclosing())
                    {
                        return true;
                    }
                }
                AmbigSite::Bare {
                    via_import_files, ..
                } => {
                    if let Some(tf) = via_import_files
                        && !tf.contains(&sid.file)
                    {
                        continue;
                    }
                    if site_file == sid.file {
                        if counts(site_file, site.enclosing()) {
                            return true;
                        }
                        continue;
                    }
                    if !cross_file_visibility_allows(graph, g, sym, sf, site_unit) {
                        continue;
                    }
                    if is_member
                        && sym.kind != SymbolKind::EnumVariant
                        && via_import_files.is_none()
                    {
                        continue;
                    }
                    if counts(site_file, site.enclosing()) {
                        return true;
                    }
                }
                AmbigSite::Member {
                    target_types,
                    target_files,
                    is_namespace_or_unbound,
                    ..
                } => {
                    if let Some(tt) = target_types {
                        let Some(owner) = g_owner else {
                            continue;
                        };
                        if !tt.contains(&owner) && !shares_type_hierarchy(graph, owner, tt) {
                            continue;
                        }
                        if site_file != sid.file
                            && !cross_file_visibility_allows(graph, g, sym, sf, site_unit)
                        {
                            continue;
                        }
                        if counts(site_file, site.enclosing()) {
                            return true;
                        }
                        continue;
                    }
                    if let Some(tf) = target_files {
                        if !tf.contains(&sid.file) {
                            continue;
                        }
                        if site_file != sid.file
                            && !cross_file_visibility_allows(graph, g, sym, sf, site_unit)
                        {
                            continue;
                        }
                        if counts(site_file, site.enclosing()) {
                            return true;
                        }
                        continue;
                    }
                    if site_file != sid.file
                        && !cross_file_visibility_allows(graph, g, sym, sf, site_unit)
                    {
                        continue;
                    }
                    if !is_member
                        && !*is_namespace_or_unbound
                        && !(g.semantics.namespace_is_value
                            && sym.visibility == Visibility::Exported)
                    {
                        continue;
                    }
                    if counts(site_file, site.enclosing()) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn is_unit_reachable(
        &self,
        graph: &CodeGraph,
        site_file: FileId,
        site_unit: Option<kndo_model::UnitId>,
        target_file: FileId,
        target_unit: Option<kndo_model::UnitId>,
    ) -> bool {
        if site_file == target_file || graph.units.is_empty() {
            return true;
        }
        match (site_unit, target_unit) {
            (Some(su), Some(gu)) => self.unit_reaches[su.index()].contains(&gu.index()),
            (Some(su), None) => {
                self.unit_reaches_none_files[su.index()].contains(&target_file)
                    || same_co_compiles_namespace(graph, site_file, target_file)
            }
            (None, Some(gu)) => {
                self.none_file_reaches_units
                    .get(&site_file)
                    .is_some_and(|us| us.contains(&gu.index()))
                    || same_co_compiles_namespace(graph, site_file, target_file)
            }
            (None, None) => true,
        }
    }
}

struct ActiveLivenessRule<'a> {
    ecosystem: Option<&'a str>,
    trigger: RuleTrigger,
    effect: RuleEffect,
    roles: &'a [FileRole],
}

/// The files and symbols reachable from the project's roots.
///
/// An import lexically enclosed in a symbol runs with that symbol's code, so
/// one inside unused code keeps no file alive. Which code is unused is a
/// greatest fixed point over what the flood reached (see `UnusedCode`), so
/// the flood runs again without the imports unused code holds until no more
/// turn up. A project with no such import in code the flood left unreached
/// floods once.
pub fn compute_liveness(graph: &CodeGraph, packs: &[RulePack]) -> Liveness {
    let mut ignored: HashSet<(FileId, usize)> = HashSet::new();
    loop {
        let liveness = flood(graph, packs, &ignored);
        // The imports that keep a file alive from inside code the flood
        // left unreached.
        let mut enclosed: Vec<(FileId, usize, Span)> = Vec::new();
        for f in graph.files.iter().filter(|f| liveness.is_file_alive(f.id)) {
            for (i, imp) in f.ir.imports.iter().enumerate() {
                let unreached = graph
                    .innermost_symbol(f.id, imp.span)
                    .is_some_and(|s| !liveness.is_symbol_alive(s));
                if unreached && !ignored.contains(&(f.id, i)) && keeps_alive(graph, f, i) {
                    enclosed.push((f.id, i, imp.span));
                }
            }
        }
        if enclosed.is_empty() {
            return liveness;
        }
        let unused = compute_unused_code(graph, &liveness, packs);
        let before = ignored.len();
        for (file, i, span) in enclosed {
            if unused.finding_at(graph, file, span).is_some() {
                ignored.insert((file, i));
            }
        }
        if ignored.len() == before {
            return liveness;
        }
    }
}

/// Whether import `i` of `f` keeps the files it resolves to alive whatever
/// it binds: it runs their code, re-exports them, or one is a barrel or a
/// flat-global file it globs.
fn keeps_alive(graph: &CodeGraph, f: &GraphFile, i: usize) -> bool {
    let (Some(imp), Some(ImportResolution::Files(targets))) =
        (f.ir.imports.get(i), f.import_resolutions.get(i))
    else {
        return false;
    };
    targets
        .iter()
        .any(|&t| keeps_alive_target(graph, &imp.shape, t))
}

/// Whether an import of `shape` keeps `target` alive by itself (see `keeps_alive`).
fn keeps_alive_target(graph: &CodeGraph, shape: &ImportShape, target: FileId) -> bool {
    let tf = graph.file(target);
    let always = matches!(
        shape,
        ImportShape::TestMount
            | ImportShape::SideEffect
            | ImportShape::Reexport(_)
            | ImportShape::ReexportAll
            | ImportShape::Mount
            | ImportShape::Include
    );
    let target_is_barrel = tf.ir.imports.iter().any(|ti| {
        matches!(
            ti.shape,
            ImportShape::Reexport(_) | ImportShape::ReexportAll
        )
    });
    // Global stylesheets / flat-global assets linked via `<link rel="stylesheet">`
    // or `@import` execute unconditionally even if they declare only tag rules.
    let target_is_flat_global_glob = matches!(shape, ImportShape::Glob)
        && tf.semantics.visibility_model == VisibilityModel::FlatGlobal;
    always || target_is_barrel || target_is_flat_global_glob
}

/// The flood from the project's roots, leaving out the `ignored` imports.
fn flood(graph: &CodeGraph, packs: &[RulePack], ignored: &HashSet<(FileId, usize)>) -> Liveness {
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
    let mut ambiguous_sites: HashMap<SmolStr, Vec<AmbigSite>> = HashMap::new();

    let overrides = OverrideSet::from_packs(packs);
    let runtime_overlay = RuntimeOverlay::from_packs(packs);

    let mut rules: Vec<ActiveLivenessRule<'_>> = Vec::new();
    for lr in &graph.language_rules {
        if overrides.is_rule_disabled(Some(lr.id.as_str())) {
            continue;
        }
        rules.push(ActiveLivenessRule {
            ecosystem: None,
            trigger: lr.trigger.clone(),
            effect: lr.effect,
            roles: &lr.roles,
        });
    }
    for p in packs {
        let eco = p.pack.ecosystem.as_deref();
        for lr in &p.liveness {
            if overrides.is_rule_disabled(Some(lr.id.as_str())) {
                continue;
            }
            rules.push(ActiveLivenessRule {
                ecosystem: eco,
                trigger: lr.trigger.clone(),
                effect: lr.effect,
                roles: &lr.roles,
            });
        }
        for fr in &p.files {
            if overrides.is_rule_disabled(fr.id.as_deref()) {
                continue;
            }
            if let Some(eff) = fr.effect {
                rules.push(ActiveLivenessRule {
                    ecosystem: eco,
                    trigger: RuleTrigger::FilePath(fr.pattern.clone()),
                    effect: eff,
                    roles: &[],
                });
            }
        }
    }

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
    let root_library_units = compute_root_library_units(graph, &rules);

    for f in &graph.files {
        match f.ir.role {
            FileRole::Test | FileRole::Bench | FileRole::Fixture => {
                seed_file(f.id, ReachColors::TEST);
            }
            FileRole::Example | FileRole::Docs | FileRole::Tooling => {
                seed_file(f.id, ReachColors::TOOLING);
            }
            FileRole::Production | FileRole::Generated => {}
        }
        if test_mounted_files.contains(&f.id) {
            seed_file(f.id, ReachColors::TEST);
        }
        // Unit kind roots (e.g. every non-generated file in a Test, Bench, Tooling, or Example unit).
        if !f.ir.role.is_generated()
            && let Some(uid) = f.unit
        {
            match graph.units[uid.index()].kind {
                UnitKind::Test | UnitKind::Bench => seed_file(f.id, ReachColors::TEST),
                UnitKind::Tooling | UnitKind::Example => seed_file(f.id, ReachColors::TOOLING),
                UnitKind::Library | UnitKind::Executable => {}
            }
        }
        // File-path declarative rules seed the matching file directly even if it has no symbols.
        for rule in &rules {
            if let RuleTrigger::FilePath(pat) = &rule.trigger
                && ecosystem_matches_liveness(rule.ecosystem, f.semantics.ecosystem)
                && (rule.roles.is_empty() || rule.roles.contains(&f.ir.role))
                && path_matches_pattern(pat.as_str(), f.path.as_str())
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

    // Precompute `VisibilityModel::FlatGlobal` files imported exclusively via `ImportShape::Include`
    // from non-`FlatGlobal` host code in units with zero `FlatGlobal` `Glob` importers (e.g.
    // stylesheets embedded via `include_str!` / asset inclusion when no HTML/DOM links exist).
    let mut unit_has_flat_global_glob: HashSet<Option<usize>> = HashSet::new();
    let mut include_only_flat_global_candidates: HashSet<FileId> = HashSet::new();
    let mut glob_targeted_files: HashSet<FileId> = HashSet::new();
    for f in &graph.files {
        for (i, imp) in f.ir.imports.iter().enumerate() {
            if matches!(imp.shape, ImportShape::Glob) {
                if f.semantics.visibility_model == VisibilityModel::FlatGlobal {
                    unit_has_flat_global_glob.insert(f.unit.map(|u| u.index()));
                }
                if let ImportResolution::Files(targets) = &f.import_resolutions[i] {
                    glob_targeted_files.extend(targets.iter().copied());
                }
            } else if matches!(imp.shape, ImportShape::Include)
                && f.semantics.visibility_model != VisibilityModel::FlatGlobal
                && let ImportResolution::Files(targets) = &f.import_resolutions[i]
            {
                for &t in targets {
                    if graph.file(t).semantics.visibility_model == VisibilityModel::FlatGlobal {
                        include_only_flat_global_candidates.insert(t);
                    }
                }
            }
        }
    }
    let include_only_flat_global_files: HashSet<FileId> = include_only_flat_global_candidates
        .into_iter()
        .filter(|fid| {
            let f = graph.file(*fid);
            !glob_targeted_files.contains(fid)
                && !unit_has_flat_global_glob.contains(&f.unit.map(|u| u.index()))
        })
        .collect();

    // Index dynamic member-dispatch prefixes (e.g. `getattr(x, f"prefix_{...}")`) per unit
    // so live files declaring dynamic dispatch mark matching `Method`s in the same unit as witnesses.
    let mut unit_methods_by_unit: HashMap<Option<usize>, Vec<SymbolId>> = HashMap::new();
    for f in &graph.files {
        let uid = f.unit.map(|u| u.index());
        let entry = unit_methods_by_unit.entry(uid).or_default();
        for (i, sym) in f.ir.symbols.iter().enumerate() {
            if sym.kind == SymbolKind::Method {
                entry.push(SymbolId::new(f.id, DeclIdx(i as u32)));
            }
        }
    }
    let mut applied_dynamic_files: HashSet<FileId> = HashSet::new();

    // --- 2. Seed symbol-level roots (entries, published API, markers, rules) ---
    for f in &graph.files {
        let is_entry_file = entry_files.contains(&f.id);
        let is_prod_file = f.ir.role.is_production() && !test_mounted_files.contains(&f.id);
        let unit_is_non_prod = f.unit.is_some_and(|uid| {
            matches!(
                graph.units[uid.index()].kind,
                UnitKind::Test | UnitKind::Bench | UnitKind::Tooling | UnitKind::Example
            )
        });

        for (i, sym) in f.ir.symbols.iter().enumerate() {
            let sid = SymbolId::new(f.id, DeclIdx(i as u32));

            // Exported symbols of an entry file or published/root-library unit surface are part of its public API.
            if sym.visibility == Visibility::Exported && is_prod_file && !unit_is_non_prod {
                let effective_exported = match graph.symbol_owner(sid) {
                    Some(owner) => graph.symbol(owner).visibility == Visibility::Exported,
                    None => true,
                };
                let surface_all = f.unit.is_some_and(|uid| {
                    let u = &graph.units[uid.index()];
                    let is_root = root_library_units.contains(&uid.index());
                    u.surface == ApiSurface::AllExports
                        || (is_root && u.surface == ApiSurface::Private)
                });
                if effective_exported && (is_entry_file || surface_all) {
                    seed_sym(sid, ReachColors::PRODUCTION);
                    seed_file(f.id, ReachColors::PRODUCTION);
                }
            }

            // Evaluate declarative liveness rules (built-in language rules + active rule packs).
            for rule in &rules {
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
        if is_entry_file && is_prod_file && !unit_is_non_prod {
            let mut reexp_syms = Vec::new();
            collect_reexported_symbols(
                graph,
                f.id,
                &mut HashSet::new(),
                &mut HashSet::new(),
                &mut reexp_syms,
            );
            let is_pub_surface_unit = f.unit.is_some_and(|uid| {
                let u = &graph.units[uid.index()];
                u.surface.is_published() || root_library_units.contains(&uid.index())
            });
            let mut visited_members = HashSet::new();
            for sid in reexp_syms {
                seed_sym(sid, ReachColors::PRODUCTION);
                seed_file(sid.file, ReachColors::PRODUCTION);
                if is_pub_surface_unit {
                    propagate_exported_members(graph, sid, &mut visited_members, &mut seed_sym);
                }
            }
        }
    }

    // Precompute co-compiled external-type extension files (e.g. Swift/Kotlin `extension ExternalType`)
    // and trait-impl-only inline modules (e.g. `mod foreign_impls { impl Trait for Ext { ... } }`).
    let ext_only_files: Vec<FileId> = graph
        .files
        .iter()
        .filter(|f| {
            !f.ir.role.is_generated()
                && f.semantics.cross_import_extensions
                && f.semantics.co_compiles_namespace
                && (!f.ir.symbols.is_empty() || !f.ir.relations.is_empty())
                && !f
                    .ir
                    .symbols
                    .iter()
                    .any(|s| s.owner.is_none() && s.owner_type.is_none())
        })
        .map(|f| f.id)
        .collect();

    let trait_impl_modules: Vec<Vec<SymbolId>> = graph
        .files
        .iter()
        .map(|f| compute_trait_impl_only_modules(graph, f))
        .collect();

    // Precompute published-surface symbols for `ApiSurface::EntriesOnly` units so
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
                if ignored.contains(&(fid, i)) {
                    continue;
                }
                let edge_color = if matches!(imp.shape, ImportShape::TestMount) {
                    ReachColors::TEST
                } else {
                    color
                };
                if let ImportResolution::Files(targets) = &f.import_resolutions[i] {
                    for &t in targets {
                        if keeps_alive_target(graph, &imp.shape, t) {
                            let added = edge_color - file_colors[t.index()];
                            if !added.is_empty() {
                                file_colors[t.index()] |= added;
                                file_queue.push_back((t, added));
                            }
                        }
                    }
                }
            }
            // Seed embedded `FlatGlobal` files reached via `ImportShape::Include` when their unit
            // has no `FlatGlobal` `Glob` importers (e.g. embedded CSS without HTML templates).
            if include_only_flat_global_files.contains(&fid) {
                for (i, slot) in symbol_colors[fid.index()].iter_mut().enumerate() {
                    let sid = SymbolId::new(fid, DeclIdx(i as u32));
                    witnesses.insert(sid);
                    let added = color - *slot;
                    if !added.is_empty() {
                        *slot |= added;
                        sym_queue.push_back((sid, added));
                    }
                }
            }
            // Seed methods in the same unit matched by dynamic member-dispatch prefixes on live files.
            if !f.ir.dynamic_member_prefixes.is_empty()
                && applied_dynamic_files.insert(fid)
                && let Some(unit_methods) = unit_methods_by_unit.get(&f.unit.map(|u| u.index()))
            {
                for &msid in unit_methods {
                    let m_name = graph.symbol(msid).name.as_str();
                    if f.ir
                        .dynamic_member_prefixes
                        .iter()
                        .any(|pre| m_name.starts_with(pre.as_str()))
                    {
                        witnesses.insert(msid);
                        let added = color - symbol_colors[msid.file.index()][msid.index.index()];
                        if !added.is_empty() {
                            symbol_colors[msid.file.index()][msid.index.index()] |= added;
                            sym_queue.push_back((msid, added));
                        }
                    }
                }
            }
            // Seed trait-impl-only inline modules when their enclosing file becomes live.
            for &msid in &trait_impl_modules[fid.index()] {
                if !test_roots.contains(&msid) {
                    let m_added = color - symbol_colors[fid.index()][msid.index.index()];
                    if !m_added.is_empty() {
                        symbol_colors[fid.index()][msid.index.index()] |= m_added;
                        sym_queue.push_back((msid, m_added));
                    }
                }
            }
            // Seed co-compiled external-type extension files sharing namespace or unit with `f`.
            if !f.ir.role.is_generated() && !ext_only_files.is_empty() {
                for &ext_fid in &ext_only_files {
                    if ext_fid == fid {
                        continue;
                    }
                    let ef = graph.file(ext_fid);
                    if ef.ir.language != f.ir.language {
                        continue;
                    }
                    let same_scope = if !ef.ir.namespace.is_empty() && !f.ir.namespace.is_empty() {
                        ef.ir.namespace == f.ir.namespace
                            && (ef.unit == f.unit || ef.unit.is_none() || f.unit.is_none())
                    } else {
                        ef.unit.is_some() && ef.unit == f.unit
                    };
                    if same_scope {
                        let e_color = if ef.ir.role.is_production() {
                            color & (ReachColors::PRODUCTION | ReachColors::TOOLING)
                        } else {
                            color
                        };
                        let e_added = e_color - file_colors[ext_fid.index()];
                        if !e_added.is_empty() {
                            file_colors[ext_fid.index()] |= e_added;
                            file_queue.push_back((ext_fid, e_added));
                        }
                    }
                }
            }
            // Non-production files & units (`Test`, `Bench`, `Fixture`, `Example`, `Docs`, `Tooling`)
            // root all symbols declared inside them under their corresponding color.
            if !f.ir.role.is_generated() {
                let is_test_role = matches!(
                    f.ir.role,
                    FileRole::Test | FileRole::Bench | FileRole::Fixture
                );
                let in_test_unit = f.unit.is_some_and(|u| {
                    matches!(
                        graph.units[u.index()].kind,
                        UnitKind::Test | UnitKind::Bench
                    )
                });
                if color.contains(ReachColors::TEST)
                    && (is_test_role || test_mounted_files.contains(&f.id) || in_test_unit)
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

                let is_tooling_role = matches!(
                    f.ir.role,
                    FileRole::Example | FileRole::Docs | FileRole::Tooling
                );
                let in_tooling_unit = f.unit.is_some_and(|u| {
                    matches!(
                        graph.units[u.index()].kind,
                        UnitKind::Tooling | UnitKind::Example
                    )
                });
                if color.contains(ReachColors::TOOLING) && (is_tooling_role || in_tooling_unit) {
                    for (i, slot) in symbol_colors[fid.index()].iter_mut().enumerate() {
                        let sid = SymbolId::new(fid, DeclIdx(i as u32));
                        let added = ReachColors::TOOLING - *slot;
                        if !added.is_empty() {
                            *slot |= added;
                            sym_queue.push_back((sid, added));
                        }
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
            // Method/property-level interface/trait dispatch propagation:
            // - A live concrete method/property overriding a supertype interface member keeps that
            //   interface member alive with the same color.
            // - A live interface member propagates its color to implementors (both direct
            //   method-level implementors like `impl Trait for BuiltinType` and subtype
            //   `type_members` across sub-interfaces and concrete implementors).
            let cur_sym = graph.symbol(sid);
            if matches!(cur_sym.kind, SymbolKind::Method | SymbolKind::Field)
                && let Some(owner) = graph.symbol_owner(sid)
            {
                let cur_name = cur_sym.name.as_str();
                if graph.symbol(owner).kind == SymbolKind::Interface {
                    let mut sub_stack: Vec<SymbolId> =
                        graph.subtypes.get(&owner).cloned().unwrap_or_default();
                    let mut seen_subs = HashSet::new();
                    while let Some(sub) = sub_stack.pop() {
                        if !seen_subs.insert(sub) {
                            continue;
                        }
                        let sub_sym = graph.symbol(sub);
                        if matches!(sub_sym.kind, SymbolKind::Method | SymbolKind::Field)
                            && sub_sym.name == cur_name
                        {
                            witnesses.insert(sub);
                            let s_added =
                                color - symbol_colors[sub.file.index()][sub.index.index()];
                            if !s_added.is_empty() {
                                symbol_colors[sub.file.index()][sub.index.index()] |= s_added;
                                sym_queue.push_back((sub, s_added));
                            }
                        } else if sub_sym.kind.is_type_like() {
                            if let Some(members) = graph.type_members.get(&sub) {
                                for &mid in members {
                                    let m_sym = graph.symbol(mid);
                                    if matches!(m_sym.kind, SymbolKind::Method | SymbolKind::Field)
                                        && m_sym.name == cur_name
                                    {
                                        witnesses.insert(mid);
                                        let m_added = color
                                            - symbol_colors[mid.file.index()][mid.index.index()];
                                        if !m_added.is_empty() {
                                            symbol_colors[mid.file.index()][mid.index.index()] |=
                                                m_added;
                                            sym_queue.push_back((mid, m_added));
                                        }
                                    }
                                }
                            }
                            if let Some(next_subs) = graph.subtypes.get(&sub) {
                                sub_stack.extend(next_subs.iter().copied());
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
                                if matches!(sm_sym.kind, SymbolKind::Method | SymbolKind::Field)
                                    && sm_sym.name == cur_name
                                {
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
                    let is_root = root_library_units.contains(&uid.index());
                    (u.surface.is_published() || is_root)
                        && !matches!(
                            u.kind,
                            UnitKind::Test
                                | UnitKind::Bench
                                | UnitKind::Tooling
                                | UnitKind::Example
                        )
                        && (u.surface == ApiSurface::AllExports
                            || (is_root && u.surface == ApiSurface::Private)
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

    // --- 4. Precompute unit dependency reachability & collect scoped ambiguous sites ---
    let UnitReachability {
        unit_reaches,
        unit_reaches_none_files,
        none_file_reaches_units,
    } = compute_unit_reachability(graph);

    for f in &graph.files {
        if file_colors[f.id.index()].is_empty() {
            continue;
        }
        for u in &f.ir.unread {
            for name in &u.names {
                let site = AmbigSite::Unread {
                    file: f.id,
                    unit: f.unit,
                    eco: f.semantics.ecosystem,
                };
                let list = ambiguous_sites.entry(name.clone()).or_default();
                if !list.contains(&site) {
                    list.push(site);
                }
            }
        }
        for (i, res) in f.ref_resolutions.iter().enumerate() {
            if res.is_ambiguous() {
                let r = &f.ir.references[i];
                let name = &r.name;
                let enclosing = r.enclosing.map(|d| SymbolId::new(f.id, d));
                if runtime_overlay.is_builtin_type_or_value(f.semantics.ecosystem, name.as_str())
                    || runtime_overlay.is_universal_member(f.semantics.ecosystem, name.as_str())
                {
                    continue;
                }
                let site = match &r.receiver {
                    Receiver::None => {
                        let via_import_files = r.via_import.and_then(|imp_idx| {
                            match f.import_resolutions.get(imp_idx.index()) {
                                Some(ImportResolution::Files(targets)) => {
                                    Some(expand_reexport_targets(graph, targets))
                                }
                                _ => None,
                            }
                        });
                        AmbigSite::Bare {
                            file: f.id,
                            unit: f.unit,
                            eco: f.semantics.ecosystem,
                            enclosing,
                            via_import_files,
                        }
                    }
                    recv => {
                        let target_types = match recv {
                            Receiver::SelfType(Some(d)) | Receiver::SuperType(Some(d)) => {
                                let raw_owner = SymbolId::new(f.id, *d);
                                let resolved = graph
                                    .resolved_owner
                                    .get(&raw_owner)
                                    .copied()
                                    .unwrap_or(raw_owner);
                                Some(smallvec::smallvec![resolved])
                            }
                            _ => None,
                        };
                        let target_files = if let Receiver::Namespace(imp_idx) = recv {
                            match f.import_resolutions.get(imp_idx.index()) {
                                Some(ImportResolution::Files(targets)) => {
                                    Some(expand_reexport_targets(graph, targets))
                                }
                                _ => None,
                            }
                        } else {
                            let ns_targets = namespace_import_targets_for_ref(graph, f, r);
                            if !ns_targets.is_empty() {
                                Some(expand_reexport_targets(graph, &ns_targets))
                            } else {
                                None
                            }
                        };
                        let is_namespace_or_unbound =
                            matches!(recv, Receiver::Namespace(_) | Receiver::Unbound(_));
                        AmbigSite::Member {
                            file: f.id,
                            unit: f.unit,
                            eco: f.semantics.ecosystem,
                            enclosing,
                            target_types,
                            target_files,
                            is_namespace_or_unbound,
                        }
                    }
                };
                let list = ambiguous_sites.entry(name.clone()).or_default();
                if !list.contains(&site) {
                    list.push(site);
                }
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
        ambiguous_sites,
        unit_reaches,
        unit_reaches_none_files,
        none_file_reaches_units,
    }
}

struct UnitReachability {
    unit_reaches: Vec<HashSet<usize>>,
    unit_reaches_none_files: Vec<HashSet<FileId>>,
    none_file_reaches_units: HashMap<FileId, HashSet<usize>>,
}

fn compute_unit_reachability(graph: &CodeGraph) -> UnitReachability {
    let n_units = graph.units.len();
    let mut unit_reaches: Vec<HashSet<usize>> = vec![HashSet::new(); n_units];
    for (i, set) in unit_reaches.iter_mut().enumerate() {
        set.insert(i);
    }

    for (u_idx, unit) in graph.units.iter().enumerate() {
        for (t_idx, target) in graph.units.iter().enumerate() {
            if u_idx == t_idx {
                continue;
            }
            let dep_match = unit.ecosystem == target.ecosystem
                && unit.dependencies.iter().any(|dep| {
                    dep.name == target.name
                        || dep.matches_import(target.name.as_str(), target.subpackage_separator)
                        || target
                            .module_path
                            .as_deref()
                            .is_some_and(|m| dep.matches_import(m, target.subpackage_separator))
                });
            let friend_match = target.friends.iter().any(|fr| fr == &unit.name);
            if dep_match || friend_match {
                unit_reaches[u_idx].insert(t_idx);
            }
        }
    }

    for f in &graph.files {
        if let Some(su) = f.unit {
            for &(t, _) in &graph.file_imports[f.id.index()] {
                if let Some(tu) = graph.file(t).unit {
                    unit_reaches[su.index()].insert(tu.index());
                }
            }
        }
    }

    // Also propagate through unitless (`unit == None`) intermediate files.
    let mut none_direct_units: HashMap<FileId, HashSet<usize>> = HashMap::new();
    let mut none_direct_nones: HashMap<FileId, Vec<FileId>> = HashMap::new();
    for f in &graph.files {
        if f.unit.is_some() {
            continue;
        }
        let mut units_hit = HashSet::new();
        let mut nones_hit = Vec::new();
        for &(t, _) in &graph.file_imports[f.id.index()] {
            if let Some(tu) = graph.file(t).unit {
                units_hit.insert(tu.index());
            } else if t != f.id {
                nones_hit.push(t);
            }
        }
        none_direct_units.insert(f.id, units_hit);
        none_direct_nones.insert(f.id, nones_hit);
    }

    // BFS over unitless files to find all units directly reachable from each unitless file.
    let mut none_file_reaches_units: HashMap<FileId, HashSet<usize>> = HashMap::new();
    let mut none_file_reaches_nones: HashMap<FileId, HashSet<FileId>> = HashMap::new();
    for f in &graph.files {
        if f.unit.is_some() {
            continue;
        }
        let mut seen_nones: HashSet<FileId> = HashSet::new();
        let mut hit_units: HashSet<usize> = HashSet::new();
        let mut q: VecDeque<FileId> = VecDeque::new();
        seen_nones.insert(f.id);
        q.push_back(f.id);
        while let Some(cur) = q.pop_front() {
            if let Some(us) = none_direct_units.get(&cur) {
                hit_units.extend(us.iter().copied());
            }
            if let Some(ns) = none_direct_nones.get(&cur) {
                for &nf in ns {
                    if seen_nones.insert(nf) {
                        q.push_back(nf);
                    }
                }
            }
        }
        none_file_reaches_units.insert(f.id, hit_units);
        none_file_reaches_nones.insert(f.id, seen_nones);
    }

    for f in &graph.files {
        if let Some(su) = f.unit {
            for &(t, _) in &graph.file_imports[f.id.index()] {
                if graph.file(t).unit.is_none()
                    && let Some(us) = none_file_reaches_units.get(&t)
                {
                    unit_reaches[su.index()].extend(us.iter().copied());
                }
            }
        }
    }

    // Transitive closure of `unit_reaches`.
    loop {
        let mut changed = false;
        for u in 0..n_units {
            let cur: Vec<usize> = unit_reaches[u].iter().copied().collect();
            for dep_u in cur {
                let next: Vec<usize> = unit_reaches[dep_u].iter().copied().collect();
                for n in next {
                    if unit_reaches[u].insert(n) {
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    // Expand `none_file_reaches_units` with the full `unit_reaches` closure.
    for us in none_file_reaches_units.values_mut() {
        let base: Vec<usize> = us.iter().copied().collect();
        for u in base {
            us.extend(unit_reaches[u].iter().copied());
        }
    }

    // Compute `unit_reaches_none_files`: unitless files reachable from any unit in `unit_reaches[u]`.
    let mut direct_unit_none_files: Vec<HashSet<FileId>> = vec![HashSet::new(); n_units];
    for f in &graph.files {
        if let Some(su) = f.unit {
            for &(t, _) in &graph.file_imports[f.id.index()] {
                if graph.file(t).unit.is_none() {
                    if let Some(nones) = none_file_reaches_nones.get(&t) {
                        direct_unit_none_files[su.index()].extend(nones.iter().copied());
                    } else {
                        direct_unit_none_files[su.index()].insert(t);
                    }
                }
            }
        }
    }
    let mut unit_reaches_none_files: Vec<HashSet<FileId>> = vec![HashSet::new(); n_units];
    for u in 0..n_units {
        for &ru in &unit_reaches[u] {
            unit_reaches_none_files[u].extend(direct_unit_none_files[ru].iter().copied());
        }
    }

    UnitReachability {
        unit_reaches,
        unit_reaches_none_files,
        none_file_reaches_units,
    }
}

fn expand_reexport_targets(graph: &CodeGraph, initial: &[FileId]) -> SmallVec<[FileId; 2]> {
    let mut out: SmallVec<[FileId; 2]> = SmallVec::new();
    let mut seen: HashSet<FileId> = HashSet::new();
    let mut q: VecDeque<FileId> = VecDeque::new();
    for &fid in initial {
        if seen.insert(fid) {
            out.push(fid);
            q.push_back(fid);
        }
    }
    while let Some(fid) = q.pop_front() {
        let tf = graph.file(fid);
        for (imp, res) in tf.ir.imports.iter().zip(&tf.import_resolutions) {
            if matches!(
                imp.shape,
                ImportShape::Reexport(_) | ImportShape::ReexportAll
            ) && let ImportResolution::Files(targets) = res
            {
                for &t in targets {
                    if seen.insert(t) {
                        out.push(t);
                        q.push_back(t);
                    }
                }
            }
        }
    }
    out
}

fn same_co_compiles_namespace(graph: &CodeGraph, a: FileId, b: FileId) -> bool {
    let fa = graph.file(a);
    let fb = graph.file(b);
    fa.semantics.co_compiles_namespace
        && fb.semantics.co_compiles_namespace
        && !fa.ir.namespace.is_empty()
        && fa.ir.namespace == fb.ir.namespace
}

fn same_unit_or_friend(
    graph: &CodeGraph,
    site_unit: Option<UnitId>,
    target_unit: Option<UnitId>,
) -> bool {
    match (site_unit, target_unit) {
        (Some(su), Some(gu)) => {
            su == gu
                || graph.units[gu.index()]
                    .friends
                    .iter()
                    .any(|fr| fr == &graph.units[su.index()].name)
        }
        (None, None) => true,
        _ => false,
    }
}

fn cross_file_visibility_allows(
    graph: &CodeGraph,
    g: &kndo_graph::GraphFile,
    sym: &kndo_model::Symbol,
    sf: &kndo_graph::GraphFile,
    site_unit: Option<UnitId>,
) -> bool {
    match sym.visibility {
        Visibility::Owner | Visibility::File => false,
        Visibility::Namespace => {
            if g.semantics.co_compiles_namespace {
                sf.semantics.co_compiles_namespace
                    && !g.ir.namespace.is_empty()
                    && sf.ir.namespace == g.ir.namespace
            } else {
                same_unit_or_friend(graph, site_unit, g.unit)
            }
        }
        Visibility::Unit => same_unit_or_friend(graph, site_unit, g.unit),
        Visibility::Exported => true,
    }
}

fn shares_type_hierarchy(graph: &CodeGraph, owner: SymbolId, targets: &[SymbolId]) -> bool {
    let mut stack: Vec<SymbolId> = vec![owner];
    let mut seen: HashSet<SymbolId> = HashSet::new();
    while let Some(cur) = stack.pop() {
        if !seen.insert(cur) {
            continue;
        }
        if targets.contains(&cur) {
            return true;
        }
        if let Some(sups) = graph.supertypes.get(&cur) {
            stack.extend(sups.iter().copied());
        }
    }
    let mut stack: Vec<SymbolId> = targets.to_vec();
    let mut seen: HashSet<SymbolId> = HashSet::new();
    while let Some(cur) = stack.pop() {
        if !seen.insert(cur) {
            continue;
        }
        if cur == owner {
            return true;
        }
        if let Some(sups) = graph.supertypes.get(&cur) {
            stack.extend(sups.iter().copied());
        }
    }
    false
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
    if !f.ir.role.is_production() || !is_effective_exported(graph, sid) {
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
        if !entry_files.contains(&f.id)
            || !f.ir.role.is_production()
            || test_mounted_files.contains(&f.id)
        {
            continue;
        }
        let is_entries_only_pub = f.unit.is_some_and(|uid| {
            let u = &graph.units[uid.index()];
            (u.surface.is_published() || root_library_units.contains(&uid.index()))
                && u.surface == ApiSurface::EntriesOnly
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
            if f.ir.role.is_test() || entry_files.contains(&f.id) || test_mounted.contains(&f.id) {
                continue;
            }
            let mounts = &incoming_mounts[f.id.index()];
            if mounts.is_empty() {
                continue;
            }
            let all_test = mounts.iter().all(|&(src, is_test_mount)| {
                is_test_mount || graph.file(src).ir.role.is_test() || test_mounted.contains(&src)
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

fn compute_root_library_units(
    graph: &CodeGraph,
    rules: &[ActiveLivenessRule<'_>],
) -> HashSet<usize> {
    let mut out = HashSet::new();
    if graph.units.is_empty() {
        return out;
    }
    let has_exec_or_published = graph
        .units
        .iter()
        .any(|u| u.kind == UnitKind::Executable || u.surface.is_published());
    if has_exec_or_published {
        return out;
    }
    // Check which units contain an explicit ProductionRoot symbol (such as `fn main()`).
    let mut unit_has_prod_root: HashSet<usize> = HashSet::new();
    for f in &graph.files {
        let Some(uid) = f.unit else {
            continue;
        };
        if !f.ir.role.is_production() {
            continue;
        }
        for i in 0..f.ir.symbols.len() {
            let sid = SymbolId::new(f.id, DeclIdx(i as u32));
            if rules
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
    // non-test unit in the same ecosystem, and without explicit entries narrowing their surface)
    // form the repository's public library API.
    for (i, u) in graph.units.iter().enumerate() {
        if u.kind != UnitKind::Library
            || u.surface == ApiSurface::EntriesOnly
            || !u.entries.is_empty()
        {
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

pub(crate) fn supertype_has_member(graph: &CodeGraph, type_id: SymbolId, name: &str) -> bool {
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

fn propagate_exported_members(
    graph: &CodeGraph,
    sid: SymbolId,
    visited: &mut HashSet<SymbolId>,
    seed_sym: &mut impl FnMut(SymbolId, ReachColors),
) {
    if !visited.insert(sid) {
        return;
    }
    if let Some(members) = graph.type_members.get(&sid) {
        for &mid in members {
            let m_sym = graph.symbol(mid);
            if m_sym.visibility == Visibility::Exported {
                seed_sym(mid, ReachColors::PRODUCTION);
                propagate_exported_members(graph, mid, visited, seed_sym);
            }
        }
    }
}

fn compute_trait_impl_only_modules(graph: &CodeGraph, f: &kndo_graph::GraphFile) -> Vec<SymbolId> {
    let mut out = Vec::new();
    for (i, sym) in f.ir.symbols.iter().enumerate() {
        if sym.kind != SymbolKind::Module || sym.owner.is_some() {
            continue;
        }
        let sid = SymbolId::new(f.id, DeclIdx(i as u32));
        let mut inner_count = 0usize;
        let mut all_trait_impls = true;
        for (j, other) in f.ir.symbols.iter().enumerate() {
            if j == i || !sym.span.encloses(other.span) {
                continue;
            }
            inner_count += 1;
            let osid = SymbolId::new(f.id, DeclIdx(j as u32));
            let has_rel =
                f.ir.relations.iter().any(|rel| {
                    rel.kind == RelationKind::Implements && rel.from == DeclIdx(j as u32)
                });
            let has_super = graph.supertypes.get(&osid).is_some_and(|v| !v.is_empty())
                || graph
                    .external_supertypes
                    .get(&osid)
                    .is_some_and(|v| !v.is_empty());
            let owner_has_super = graph.symbol_owner(osid).is_some_and(|o| {
                o != sid
                    && (graph.supertypes.get(&o).is_some_and(|v| !v.is_empty())
                        || graph
                            .external_supertypes
                            .get(&o)
                            .is_some_and(|v| !v.is_empty()))
            });
            if !(has_rel || has_super || owner_has_super) {
                all_trait_impls = false;
                break;
            }
        }
        let has_inner_impl_rel = inner_count > 0
            || f.ir
                .relations
                .iter()
                .any(|rel| rel.kind == RelationKind::Implements && sym.span.encloses(rel.span));
        if all_trait_impls && has_inner_impl_rel {
            out.push(sid);
        }
    }
    out
}

fn rule_matches(graph: &CodeGraph, sid: SymbolId, rule: &ActiveLivenessRule<'_>) -> bool {
    let f = graph.file(sid.file);
    if !ecosystem_matches_liveness(rule.ecosystem, f.semantics.ecosystem) {
        return false;
    }
    if !rule.roles.is_empty() && !rule.roles.contains(&f.ir.role) {
        return false;
    }
    let sym = graph.symbol(sid);
    match &rule.trigger {
        RuleTrigger::Marker(pat) => sym
            .markers
            .iter()
            .any(|m| wildcard_match(pat.as_str(), m.name.as_str())),
        RuleTrigger::Name { pattern, roles } => {
            if !roles.is_empty() && !roles.contains(&f.ir.role) {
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
            symbol_inherits_from(graph, sid, base.as_str())
        }
        RuleTrigger::FilePath(pat) => {
            if !path_matches_pattern(pat.as_str(), f.path.as_str()) {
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
