use crate::liveness::Liveness;
use crate::packs::{ImpliedDepsIndex, OverrideSet, RuntimeOverlay};
use crate::runner::is_suppressed;
use crate::unused_code::{UnusedCode, dependency_names, unused_names};
use kndo_graph::{CodeGraph, GraphFile, ResolvedEdge};
use kndo_model::{
    ApiSurface, Check, Confidence, DeclIdx, DepScope, DependencySpec, FileId, FileRole, Finding,
    FindingId, ImportResolution, ImportShape, ImportTiming, ManifestRole, ProjectPath, ReachColors,
    Receiver, RefKind, RelationKind, Resolution, RulePack, Severity, Subject, Symbol, SymbolId,
    SymbolKind, TypeExpr, TypeExprKind, UnitKind, UnitSpec, Visibility, VisibilityModel,
    WorkspaceDepPolicy,
};
use smol_str::SmolStr;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

/// Precompute which files and units contain unresolved source imports or syntax unread spans,
/// so dead-code / test-only checks honestly degrade confidence from `Certain` to `Probable`
/// whenever graph coverage in that scope is incomplete.
pub(crate) fn incomplete_scopes(graph: &CodeGraph, packs: &[RulePack]) -> (Vec<bool>, Vec<bool>) {
    let overlay = RuntimeOverlay::from_packs(packs);
    let mut file_incomplete = vec![false; graph.files.len()];
    let mut unit_incomplete = vec![false; graph.units.len()];
    for f in &graph.files {
        if matches!(
            f.ir.role,
            FileRole::Fixture | FileRole::Generated | FileRole::Docs | FileRole::Example
        ) {
            continue;
        }
        let has_unresolved =
            f.ir.imports
                .iter()
                .zip(&f.import_resolutions)
                .any(|(imp, res)| {
                    imp.span.start != imp.span.end
                        && imp.timing != ImportTiming::Optional
                        && matches!(res, ImportResolution::Unresolved)
                        && !overlay.is_stdlib(f.semantics.ecosystem, imp.specifier.as_str())
                });
        if has_unresolved || !f.ir.unread.is_empty() {
            file_incomplete[f.id.index()] = true;
            if let Some(u) = f.unit {
                unit_incomplete[u.index()] = true;
            }
        }
    }
    (file_incomplete, unit_incomplete)
}

/// Production symbols & files reachable ONLY from tests, honoring `[runtime]` entries from active rule packs.
/// An ambiguous production reference keeps a symbol only from code that is not unused.
pub fn test_only(
    graph: &CodeGraph,
    liveness: &Liveness,
    unused: &UnusedCode,
    packs: &[RulePack],
) -> Vec<Finding> {
    let mut out = Vec::new();
    let has_prod = graph
        .files
        .iter()
        .any(|f| liveness.file_colors(f.id).contains(ReachColors::PRODUCTION));
    if !has_prod {
        return out;
    }
    let (file_incomplete, unit_incomplete) = incomplete_scopes(graph, packs);

    for f in &graph.files {
        let in_non_prod_unit = f.unit.is_some_and(|u| {
            matches!(
                graph.units[u.index()].kind,
                UnitKind::Test | UnitKind::Bench | UnitKind::Tooling | UnitKind::Example
            )
        });
        if !f.ir.role.is_production() || liveness.is_test_mounted_file(f.id) || in_non_prod_unit {
            continue;
        }
        let confidence = if file_incomplete[f.id.index()]
            || f.unit.is_some_and(|u| unit_incomplete[u.index()])
        {
            Confidence::Probable
        } else {
            Confidence::Certain
        };
        let fc = liveness.file_colors(f.id);
        if fc == ReachColors::TEST {
            out.push(Finding::new(
                Check::TestOnly,
                Severity::Info,
                confidence,
                Subject::File {
                    path: f.path.clone(),
                },
                None,
                format!("file `{}` is only reachable from tests", f.path),
            ));
            continue;
        }
        for (i, sym) in f.ir.symbols.iter().enumerate() {
            let sid = SymbolId::new(f.id, DeclIdx(i as u32));
            let sc = liveness.symbol_colors(sid);
            // Symbols explicitly marked as test roots (e.g. `#[cfg(test)] mod tests { ... }`
            // or `@Test` methods) are intentionally test code, not misplaced production code.
            let is_explicit_test = liveness.is_test_root(sid)
                || graph
                    .symbol_owner(sid)
                    .is_some_and(|o| liveness.is_test_root(o));
            let mut dependencies = Vec::new();
            if sc == ReachColors::TEST
                && !liveness.is_exempt(sid)
                && !is_explicit_test
                && !unused.is_ambiguous_symbol(graph, liveness, sid, false, true, &mut dependencies)
            {
                let owner_name = graph
                    .symbol_owner(sid)
                    .map(|o| graph.symbol(o).name.clone());
                let mut finding = Finding::new(
                    Check::TestOnly,
                    Severity::Info,
                    confidence,
                    Subject::Symbol {
                        path: f.path.clone(),
                        owner: owner_name,
                        name: sym.name.clone(),
                        nth: 0,
                    },
                    Some(f.line_span(sym.span)),
                    format!("{} `{}` is only used by tests", sym.kind.as_str(), sym.name),
                );
                if !dependencies.is_empty() {
                    finding.message = format!(
                        "{} `{}` is only used by tests and by {}",
                        sym.kind.as_str(),
                        sym.name,
                        unused_names(&dependencies)
                    );
                    finding.depend_on(dependencies);
                }
                out.push(finding);
            }
        }
    }
    out
}

/// Exported symbols that are ONLY used inside their own file (never imported or accessed
/// from any other file) and are NOT part of a published public surface.
///
/// Built directly on real resolved `incoming_refs` — zero receiver-guessing heuristics!
/// Unused code keeps nothing exported: what refers to a symbol from it, re-exports
/// it or names it in a signature goes away with it. A symbol the user keeps
/// exported, by a suppression or a `packs` exemption, keeps exposing the types
/// in its signature.
pub fn internal_only(
    graph: &CodeGraph,
    liveness: &Liveness,
    unused: &UnusedCode,
    packs: &[RulePack],
) -> Vec<Finding> {
    // Pre-index symbols explicitly re-exported by name from another file (`export { X } from`,
    // `pub use foo::X`) — including transitively through intermediate barrel files — so narrowing
    // a symbol cannot break a named re-exporter's compilation.
    let mut reexported_named: HashSet<(FileId, SmolStr)> = HashSet::new();
    let mut reexported_syms: HashSet<SymbolId> = HashSet::new();
    let mut visited_named: HashSet<(FileId, SmolStr)> = HashSet::new();
    let mut visited_all: HashSet<FileId> = HashSet::new();
    let mut unused_reexports: Vec<UnusedReexports> = Vec::new();
    for f in &graph.files {
        // An unused file's re-exports go with it, so they keep nothing.
        match unused.finding_for(f.id, None) {
            None => collect_file_reexports(
                graph,
                f.id,
                &mut reexported_named,
                &mut reexported_syms,
                &mut visited_named,
                &mut visited_all,
            ),
            Some(finding) => {
                let mut reexports = UnusedReexports {
                    finding,
                    named: HashSet::new(),
                    syms: HashSet::new(),
                };
                collect_file_reexports(
                    graph,
                    f.id,
                    &mut reexports.named,
                    &mut reexports.syms,
                    &mut HashSet::new(),
                    &mut HashSet::new(),
                );
                unused_reexports.push(reexports);
            }
        }
    }

    // Files transitively reached by wildcard barrel re-exports (`export * from`) from any
    // published or root-library unit entrypoint are part of that unit's published API surface.
    let mut reexport_all_surface_files: HashSet<FileId> = HashSet::new();
    let mut barrel_queue: VecDeque<FileId> = VecDeque::new();
    for (u_idx, unit) in graph.units.iter().enumerate() {
        let is_pub_surface = (unit.surface.is_published() || liveness.is_root_library_unit(u_idx))
            && !matches!(
                unit.kind,
                UnitKind::Test | UnitKind::Bench | UnitKind::Tooling | UnitKind::Example
            );
        if !is_pub_surface {
            continue;
        }
        for entry in &unit.entries {
            if let Some(ef) = graph.file_by_path(entry)
                && !ef.ir.role.is_test()
                && !liveness.is_test_mounted_file(ef.id)
            {
                barrel_queue.push_back(ef.id);
            }
        }
    }
    while let Some(fid) = barrel_queue.pop_front() {
        let f = graph.file(fid);
        for (imp, res) in f.ir.imports.iter().zip(&f.import_resolutions) {
            let is_wildcard = matches!(imp.shape, ImportShape::ReexportAll)
                || matches!(
                    &imp.shape,
                    ImportShape::Reexport(bs) if bs.iter().any(|b| b.imported == "*")
                );
            if !is_wildcard {
                continue;
            }
            if let ImportResolution::Files(targets) = res {
                for &t in targets {
                    if reexport_all_surface_files.insert(t) {
                        barrel_queue.push_back(t);
                    }
                }
            }
        }
    }

    let mut found: Vec<(SymbolId, Finding)> = Vec::new();
    // The exposers of each type found, as `exposers` gives them.
    let mut exposed_by: HashMap<SymbolId, Vec<SymbolId>> = HashMap::new();
    for f in &graph.files {
        let in_non_prod_unit = f.unit.is_some_and(|u| {
            matches!(
                graph.units[u.index()].kind,
                UnitKind::Test | UnitKind::Bench | UnitKind::Tooling | UnitKind::Example
            )
        });
        if !f.ir.role.is_production()
            || liveness.is_test_mounted_file(f.id)
            || in_non_prod_unit
            || f.semantics.visibility_model != VisibilityModel::ExplicitExport
        {
            continue;
        }
        let is_entry = f
            .unit
            .is_some_and(|u| graph.units[u.index()].entries.iter().any(|e| e == &f.path));
        // Never advise narrowing exports on a published or root-library unit's public surface.
        let on_published_surface = reexport_all_surface_files.contains(&f.id)
            || f.unit.is_some_and(|u| {
                let unit = &graph.units[u.index()];
                let is_root = liveness.is_root_library_unit(u.index());
                (unit.surface.is_published() || is_root)
                    && (unit.surface == ApiSurface::AllExports
                        || (is_root && unit.surface == ApiSurface::Private)
                        || is_entry)
            });
        if on_published_surface {
            continue;
        }

        // Built for the file's first type found.
        let mut exposures: Option<Exposures> = None;
        for (i, sym) in f.ir.symbols.iter().enumerate() {
            let sid = SymbolId::new(f.id, DeclIdx(i as u32));
            if sym.visibility != Visibility::Exported
                || sym.owner.is_some()
                || sym.owner_type.is_some()
                || liveness.is_exempt(sid)
                || liveness.is_witness(sid)
                || liveness.is_test_root(sid)
                || !liveness.is_symbol_alive(sid)
            {
                continue;
            }
            let mut dependencies = Vec::new();
            if unused.is_ambiguous_symbol(graph, liveness, sid, true, false, &mut dependencies) {
                continue;
            }
            if reexported_named.contains(&(f.id, sym.name.clone()))
                || reexported_syms.contains(&sid)
            {
                continue;
            }
            let incoming = graph.incoming_for(sid);
            if incoming.is_empty() {
                continue;
            }
            let from_elsewhere = |e: &ResolvedEdge| {
                e.from_file != f.id && unused.finding_for(e.from_file, e.from_symbol).is_none()
            };
            let used_outside_file = incoming.iter().any(from_elsewhere)
                || graph.type_members.get(&sid).is_some_and(|members| {
                    members
                        .iter()
                        .any(|&mid| graph.incoming_for(mid).iter().any(from_elsewhere))
                });
            if !used_outside_file {
                let mut finding = Finding::new(
                    Check::InternalOnly,
                    Severity::Info,
                    Confidence::Certain,
                    Subject::Symbol {
                        path: f.path.clone(),
                        owner: None,
                        name: sym.name.clone(),
                        nth: 0,
                    },
                    Some(f.line_span(sym.span)),
                    format!(
                        "{} `{}` is exported but only used inside `{}`",
                        sym.kind.as_str(),
                        sym.name,
                        f.path
                    ),
                );
                let by = match sym.kind.is_type_like() {
                    true => exposers(graph, exposures.get_or_insert_with(|| exposures_in(f)), sid),
                    false => Vec::new(),
                };
                internal_only_dependencies(
                    graph,
                    unused,
                    &unused_reexports,
                    sid,
                    &by,
                    &mut dependencies,
                );
                if !by.is_empty() {
                    exposed_by.insert(sid, by);
                }
                if !dependencies.is_empty() {
                    finding.message = format!(
                        "{} `{}` is exported but only used inside `{}` and by {}",
                        sym.kind.as_str(),
                        sym.name,
                        f.path,
                        unused_names(&dependencies)
                    );
                    finding.depend_on(dependencies);
                }
                found.push((sid, finding));
            }
        }
    }
    let overrides = OverrideSet::from_packs(packs);
    let is_kept = |f: &Finding| is_suppressed(graph, f) || overrides.is_exempt(graph, f);
    drop_exposed_types(unused, &is_kept, &exposed_by, found)
}

/// The findings of `found`, less those for types an exported symbol exposes
/// (see [`exposers`]) unless that symbol is unused or internal-only itself,
/// since narrowing it leaves the type unexposed: a greatest fixed point. A
/// symbol whose finding `is_kept` holds stays exported, so it exposes. A type
/// an internal-only symbol exposes depends on its finding, names it, and is
/// never more confident than it.
fn drop_exposed_types(
    unused: &UnusedCode,
    is_kept: &impl Fn(&Finding) -> bool,
    exposed_by: &HashMap<SymbolId, Vec<SymbolId>>,
    found: Vec<(SymbolId, Finding)>,
) -> Vec<Finding> {
    let kept: HashSet<SymbolId> = found
        .iter()
        .filter(|(_, f)| is_kept(f))
        .map(|&(sid, _)| sid)
        .collect();
    let mut internal: HashSet<SymbolId> = found.iter().map(|&(sid, _)| sid).collect();
    let stays = |s: SymbolId, internal: &HashSet<SymbolId>| {
        (kept.contains(&s) || !internal.contains(&s))
            && unused.finding_for(s.file, Some(s)).is_none()
    };
    let mut exposes: HashMap<SymbolId, Vec<SymbolId>> = HashMap::new();
    for (&sid, by) in exposed_by {
        for &s in by {
            exposes.entry(s).or_default().push(sid);
        }
    }
    let mut exposed: Vec<SymbolId> = exposed_by
        .iter()
        .filter(|(_, by)| by.iter().any(|&s| stays(s, &internal)))
        .map(|(&sid, _)| sid)
        .collect();
    for sid in &exposed {
        internal.remove(sid);
    }
    // A type that leaves the set and stays exposes what it names in turn.
    while let Some(sid) = exposed.pop() {
        if !stays(sid, &internal) {
            continue;
        }
        for &t in exposes.get(&sid).into_iter().flatten() {
            if internal.remove(&t) {
                exposed.push(t);
            }
        }
    }

    let mut out: Vec<(SymbolId, Finding)> = found
        .into_iter()
        .filter(|(sid, _)| internal.contains(sid))
        .collect();
    let index: HashMap<SymbolId, usize> = out
        .iter()
        .enumerate()
        .map(|(i, &(sid, _))| (sid, i))
        .collect();
    // The findings of the internal-only exposers of each finding's subject.
    let exposers_of = |sid: SymbolId| -> Vec<usize> {
        let by = exposed_by.get(&sid).into_iter().flatten();
        let mut on: Vec<usize> = by
            .filter(|&&s| s.file == sid.file && internal.contains(&s))
            .filter_map(|s| index.get(s).copied())
            .collect();
        on.sort_unstable();
        on.dedup();
        on
    };
    let on: Vec<Vec<usize>> = out.iter().map(|&(sid, _)| exposers_of(sid)).collect();
    for (i, on) in on.iter().enumerate() {
        let names: Vec<&Finding> = on
            .iter()
            .filter_map(|&j| out.get(j))
            .map(|(_, f)| f)
            .collect();
        if names.is_empty() {
            continue;
        }
        let message = format!(
            " and exposed by {}",
            dependency_names(&names, "internal-only")
        );
        let ids: Vec<FindingId> = names.iter().map(|f| f.id.clone()).collect();
        if let Some((_, finding)) = out.get_mut(i) {
            finding.message.push_str(&message);
            finding.depends_on.extend(ids);
            finding.depends_on.sort();
            finding.depends_on.dedup();
        }
    }
    // Along a chain of exposers each pass lowers at least one finding.
    for _ in 0..=out.len() {
        let mut lowered = false;
        for (i, on) in on.iter().enumerate() {
            let least = on
                .iter()
                .filter_map(|&j| out.get(j))
                .map(|(_, f)| f.confidence)
                .max();
            if let (Some(least), Some((_, finding))) = (least, out.get_mut(i))
                && finding.confidence < least
            {
                finding.confidence = least;
                lowered = true;
            }
        }
        if !lowered {
            break;
        }
    }
    out.into_iter().map(|(_, f)| f).collect()
}

/// What the re-exports of an unused file reach, as `internal_only` indexes them.
struct UnusedReexports<'a> {
    finding: &'a Finding,
    named: HashSet<(FileId, SmolStr)>,
    syms: HashSet<SymbolId>,
}

/// Adds the `unused` findings of the unused code an `internal-only` finding for
/// `sid` relies on: code in another file that refers to it or to a member of
/// it, imports or re-exports it, or is one of its `exposers`.
fn internal_only_dependencies<'a>(
    graph: &CodeGraph,
    unused: &'a UnusedCode,
    unused_reexports: &[UnusedReexports<'a>],
    sid: SymbolId,
    exposers: &[SymbolId],
    dependencies: &mut Vec<&'a Finding>,
) {
    let members = graph.type_members.get(&sid).into_iter().flatten();
    for e in graph
        .incoming_for(sid)
        .iter()
        .chain(members.flat_map(|&mid| graph.incoming_for(mid)))
    {
        if e.from_file != sid.file {
            dependencies.extend(unused.finding_for(e.from_file, e.from_symbol));
        }
    }
    for (file, import) in graph.imports_naming(sid) {
        if file != sid.file {
            dependencies.extend(unused.finding_at(graph, file, import.span));
        }
    }
    let sym = graph.symbol(sid);
    for reexports in unused_reexports {
        if reexports.named.contains(&(sid.file, sym.name.clone())) || reexports.syms.contains(&sid)
        {
            dependencies.push(reexports.finding);
        }
    }
    dependencies.extend(
        exposers
            .iter()
            .filter_map(|s| unused.finding_for(s.file, Some(*s))),
    );
}

/// Indexes what the `Reexport` imports of `file_id` re-export: the (file, name)
/// pairs they name and the symbols they reach through intermediate barrels.
fn collect_file_reexports(
    graph: &CodeGraph,
    file_id: FileId,
    reexported_named: &mut HashSet<(FileId, SmolStr)>,
    reexported_syms: &mut HashSet<SymbolId>,
    visited_named: &mut HashSet<(FileId, SmolStr)>,
    visited_all: &mut HashSet<FileId>,
) {
    let f = graph.file(file_id);
    for (imp, res) in f.ir.imports.iter().zip(&f.import_resolutions) {
        let ImportResolution::Files(targets) = res else {
            continue;
        };
        if let ImportShape::Reexport(bs) = &imp.shape {
            for &t in targets {
                for b in bs {
                    if b.imported == "*" {
                        collect_all_reexported_target_syms(
                            graph,
                            t,
                            visited_named,
                            visited_all,
                            reexported_syms,
                        );
                    } else {
                        reexported_named.insert((t, b.imported.clone()));
                        collect_reexported_target_syms(
                            graph,
                            t,
                            b.imported.as_str(),
                            visited_named,
                            visited_all,
                            reexported_syms,
                        );
                    }
                }
            }
        }
    }
}

fn collect_reexported_target_syms(
    graph: &CodeGraph,
    file_id: FileId,
    name: &str,
    visited_named: &mut HashSet<(FileId, SmolStr)>,
    visited_all: &mut HashSet<FileId>,
    out: &mut HashSet<SymbolId>,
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
            out.insert(SymbolId::new(file_id, DeclIdx(i as u32)));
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
                                collect_all_reexported_target_syms(
                                    graph,
                                    t,
                                    visited_named,
                                    visited_all,
                                    out,
                                );
                            } else {
                                collect_reexported_target_syms(
                                    graph,
                                    t,
                                    b.imported.as_str(),
                                    visited_named,
                                    visited_all,
                                    out,
                                );
                            }
                        }
                    }
                }
            }
            ImportShape::ReexportAll => {
                for &t in targets {
                    collect_reexported_target_syms(graph, t, name, visited_named, visited_all, out);
                }
            }
            _ => {}
        }
    }
}

fn collect_all_reexported_target_syms(
    graph: &CodeGraph,
    file_id: FileId,
    visited_named: &mut HashSet<(FileId, SmolStr)>,
    visited_all: &mut HashSet<FileId>,
    out: &mut HashSet<SymbolId>,
) {
    if !visited_all.insert(file_id) {
        return;
    }
    let f = graph.file(file_id);
    for (i, sym) in f.ir.symbols.iter().enumerate() {
        if sym.owner.is_none()
            && sym.owner_type.is_none()
            && sym.visibility >= Visibility::Namespace
        {
            out.insert(SymbolId::new(file_id, DeclIdx(i as u32)));
        }
    }
    for (imp, res) in f.ir.imports.iter().zip(&f.import_resolutions) {
        let ImportResolution::Files(targets) = res else {
            continue;
        };
        match &imp.shape {
            ImportShape::Reexport(bs) => {
                for &t in targets {
                    for b in bs {
                        if b.imported == "*" {
                            collect_all_reexported_target_syms(
                                graph,
                                t,
                                visited_named,
                                visited_all,
                                out,
                            );
                        } else {
                            collect_reexported_target_syms(
                                graph,
                                t,
                                b.imported.as_str(),
                                visited_named,
                                visited_all,
                                out,
                            );
                        }
                    }
                }
            }
            ImportShape::ReexportAll => {
                for &t in targets {
                    collect_all_reexported_target_syms(graph, t, visited_named, visited_all, out);
                }
            }
            _ => {}
        }
    }
}

fn collect_type_expr_names_simple(ty: &TypeExpr, out: &mut HashSet<String>) {
    if ty.qualifier.is_none()
        && !matches!(
            ty.kind,
            TypeExprKind::Builtin
                | TypeExprKind::SelfType
                | TypeExprKind::SuperType
                | TypeExprKind::Unknown
        )
        && !ty.name.is_empty()
    {
        out.insert(ty.name.to_string());
    }
    for a in &ty.args {
        collect_type_expr_names_simple(a, out);
    }
}

/// The exported symbols of a file by each type name they expose: one their
/// signature, field type, supertype or bound names, directly or through the
/// file's type aliases.
type Exposures = HashMap<String, Vec<DeclIdx>>;

fn exposures_in(f: &GraphFile) -> Exposures {
    // The names each type alias of the file stands for.
    let mut aliases: HashMap<&str, HashSet<String>> = HashMap::new();
    for alias in &f.ir.symbols {
        if alias.kind == SymbolKind::Type
            && let Some(rhs) = &alias.declared_type
        {
            collect_type_expr_names_simple(rhs, aliases.entry(alias.name.as_str()).or_default());
        }
    }
    let mut named: HashMap<usize, HashSet<String>> = HashMap::new();
    for (j, other) in f.ir.symbols.iter().enumerate() {
        if other.visibility != Visibility::Exported {
            continue;
        }
        let names = named.entry(j).or_default();
        let types = other.declared_type.iter().chain(&other.return_type);
        let params = other.params.iter().filter_map(|p| p.ty.as_ref());
        for t in types.chain(params).chain(&other.owner_type) {
            collect_type_expr_names_simple(t, names);
        }
    }
    for rel in &f.ir.relations {
        if let Some(names) = named.get_mut(&rel.from.index()) {
            collect_type_expr_names_simple(&rel.target, names);
        }
    }
    let mut exposures = Exposures::new();
    for (j, names) in &named {
        let mut queue: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut seen: HashSet<&str> = queue.iter().copied().collect();
        while let Some(n) = queue.pop() {
            exposures
                .entry(n.to_string())
                .or_default()
                .push(DeclIdx(*j as u32));
            for next in aliases.get(n).into_iter().flatten() {
                if seen.insert(next.as_str()) {
                    queue.push(next.as_str());
                }
            }
        }
    }
    exposures
}

/// The exported symbols other than type `sid` that expose it, as
/// `exposures` of its file has them or by referring to it as a type from
/// the same unit. While one of them stays exported, narrowing `sid` would
/// leak it.
fn exposers(graph: &CodeGraph, exposures: &Exposures, sid: SymbolId) -> Vec<SymbolId> {
    let f = graph.file(sid.file);
    let name = graph.symbol(sid).name.as_str();
    let mut found: Vec<SymbolId> = exposures
        .get(name)
        .into_iter()
        .flatten()
        .filter(|&&j| j != sid.index)
        .map(|&j| SymbolId::new(sid.file, j))
        .collect();
    // Bounds and annotations in generic signatures (`fn foo<C: Spawning>()`)
    // reach the type as resolved type references.
    for edge in graph.incoming_for(sid) {
        if let Some(from) = edge.from_symbol
            && from != sid
            && graph.symbol(from).visibility == Visibility::Exported
        {
            let from_f = graph.file(edge.from_file);
            let is_type = from_f
                .ir
                .references
                .get(edge.ref_index.index())
                .is_some_and(|r| r.kind == RefKind::Type);
            if is_type
                && (edge.from_file == sid.file || (from_f.unit == f.unit && f.unit.is_some()))
            {
                found.push(from);
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// Detect strongly connected components (load-time import cycles) via Tarjan's algorithm.
pub fn cyclic(graph: &CodeGraph) -> Vec<Finding> {
    let n = graph.files.len();
    let mut index = 0u32;
    let mut indices = vec![None::<u32>; n];
    let mut lowlink = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut stack = Vec::new();
    let mut sccs: Vec<Vec<FileId>> = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn strongconnect(
        v: usize,
        graph: &CodeGraph,
        index: &mut u32,
        indices: &mut [Option<u32>],
        lowlink: &mut [u32],
        on_stack: &mut [bool],
        stack: &mut Vec<usize>,
        sccs: &mut Vec<Vec<FileId>>,
    ) {
        indices[v] = Some(*index);
        lowlink[v] = *index;
        *index += 1;
        stack.push(v);
        on_stack[v] = true;

        if graph.file(FileId(v as u32)).semantics.has_load_time_cycles {
            for &(w_id, timing) in &graph.file_imports[v] {
                if timing != ImportTiming::Load || !graph.file(w_id).semantics.has_load_time_cycles
                {
                    continue;
                }
                let w = w_id.index();
                if indices[w].is_none() {
                    strongconnect(w, graph, index, indices, lowlink, on_stack, stack, sccs);
                    lowlink[v] = lowlink[v].min(lowlink[w]);
                } else if on_stack[w] {
                    lowlink[v] = lowlink[v].min(indices[w].unwrap());
                }
            }
        }

        if lowlink[v] == indices[v].unwrap() {
            let mut comp = Vec::new();
            while let Some(w) = stack.pop() {
                on_stack[w] = false;
                comp.push(FileId(w as u32));
                if w == v {
                    break;
                }
            }
            if comp.len() > 1 {
                comp.sort_by(|a, b| graph.file(*a).path.cmp(&graph.file(*b).path));
                sccs.push(comp);
            }
        }
    }

    for v in 0..n {
        if indices[v].is_none() {
            strongconnect(
                v,
                graph,
                &mut index,
                &mut indices,
                &mut lowlink,
                &mut on_stack,
                &mut stack,
                &mut sccs,
            );
        }
    }

    sccs.into_iter()
        .map(|comp| {
            let files: Vec<ProjectPath> = comp
                .iter()
                .map(|&fid| graph.file(fid).path.clone())
                .collect();
            let desc = files
                .iter()
                .map(ProjectPath::as_str)
                .collect::<Vec<_>>()
                .join(" <-> ");
            Finding::new(
                Check::Cyclic,
                Severity::Warning,
                Confidence::Certain,
                Subject::Cycle { files },
                None,
                format!("load-time import cycle between {desc}"),
            )
        })
        .collect()
}

fn has_colocated_primary_unit(graph: &CodeGraph, u_idx: usize, unit: &UnitSpec) -> bool {
    unit.role == ManifestRole::Supplemental
        && graph.units.iter().enumerate().any(|(other_idx, other)| {
            other_idx != u_idx
                && other.role == ManifestRole::Primary
                && other.ecosystem == unit.ecosystem
                && other.root_dir == unit.root_dir
        })
}

/// Dependencies declared in a unit's manifest that no file in that unit imports,
/// honoring cross-unit `ImportResolution::Files` targets and `[[implied_deps]]` from active rule packs.
/// An import in unused code goes away with it, so it does not count.
pub fn unused_dependencies(
    graph: &CodeGraph,
    unused: &UnusedCode,
    packs: &[RulePack],
) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut unused_code_imported = UnusedCodeImports::new();
    let mut unused_code_cross_unit_files = UnusedCodeImports::new();
    let unit_imported = collect_unit_external_imports(graph, unused, &mut unused_code_imported);
    let cross_unit_files =
        collect_cross_unit_file_imports(graph, unused, &mut unused_code_cross_unit_files);
    let overrides = OverrideSet::from_packs(packs);
    let implied = ImpliedDepsIndex::from_packs(graph, packs, &overrides);

    for (u_idx, unit) in graph.units.iter().enumerate() {
        // Supplemental manifests (e.g. lockfiles or pinned env lists) co-located with a Primary
        // manifest do not own source files and must not emit unused-dependency noise.
        // Non-production units (`Test`, `Bench`, `Example`, `Tooling`) are not library/app packages.
        if has_colocated_primary_unit(graph, u_idx, unit)
            || matches!(
                unit.kind,
                UnitKind::Test | UnitKind::Bench | UnitKind::Example | UnitKind::Tooling
            )
        {
            continue;
        }
        // Collect candidate units whose imports/tool invocations satisfy this dependency.
        // For hoisted `Dev` dependencies on an ancestor workspace unit, child units in the
        // same ecosystem also count as consumers.
        let descendant_units: Vec<usize> = graph
            .units
            .iter()
            .enumerate()
            .filter(|&(other_idx, other)| {
                other_idx != u_idx
                    && other.ecosystem == unit.ecosystem
                    && is_ancestor_dir(unit.root_dir.as_str(), other.root_dir.as_str())
            })
            .map(|(i, _)| i)
            .collect();

        let mut seen_deps: HashSet<(&str, bool)> = HashSet::new();
        for dep in &unit.dependencies {
            if !seen_deps.insert((dep.name.as_str(), dep.is_workspace_local)) {
                continue;
            }
            let same_name_deps: Vec<&kndo_model::DependencySpec> = unit
                .dependencies
                .iter()
                .filter(|d| d.name == dep.name && d.is_workspace_local == dep.is_workspace_local)
                .collect();
            if dep.is_workspace_local
                || same_name_deps.iter().any(|d| {
                    matches!(
                        d.scope,
                        DepScope::Build | DepScope::Ambient | DepScope::Optional
                    )
                })
            {
                continue;
            }
            let check_imports = |idx: usize,
                                 d: &kndo_model::DependencySpec,
                                 imported: Option<&BTreeSet<SmolStr>>,
                                 cross_unit: Option<&BTreeSet<SmolStr>>|
             -> bool {
                let is_imported = imported.is_some_and(|set| {
                    set.iter()
                        .any(|imp| d.matches_import(imp.as_str(), unit.subpackage_separator))
                });
                if is_imported {
                    return true;
                }
                let is_cross_unit_file = cross_unit.is_some_and(|set| {
                    set.iter().any(|imp| {
                        dep_matches_import_ci(d, imp.as_str(), unit.subpackage_separator)
                    })
                });
                if is_cross_unit_file {
                    return true;
                }
                if implied.satisfies_unused(idx, d, unit.subpackage_separator) {
                    return true;
                }
                if implied.satisfies_unused_via_imports(
                    u_idx,
                    idx,
                    d,
                    unit.subpackage_separator,
                    imported,
                    cross_unit,
                ) {
                    return true;
                }
                graph.units[idx].tool_invocations.iter().any(|tool| {
                    let t = tool.as_str();
                    if d.matches_import(t, unit.subpackage_separator) {
                        return true;
                    }
                    let dep_norm = d.name.to_ascii_lowercase().replace('-', "_");
                    let tool_norm = t.to_ascii_lowercase().replace('-', "_");
                    if dep_norm == tool_norm {
                        return true;
                    }
                    if let Some((_, pkg_short)) = dep_norm.rsplit_once('/')
                        && pkg_short == tool_norm
                    {
                        return true;
                    }
                    dep_norm.starts_with(&format!("{tool_norm}_"))
                })
            };
            let check_unit = |idx: usize, d: &kndo_model::DependencySpec| {
                check_imports(idx, d, unit_imported.get(&idx), cross_unit_files.get(&idx))
            };

            let is_used = same_name_deps.iter().any(|d| {
                check_unit(u_idx, d)
                    || (unit.dep_policy == WorkspaceDepPolicy::InheritRootDevDeps
                        && d.scope == DepScope::Dev
                        && descendant_units
                            .iter()
                            .any(|&child_idx| check_unit(child_idx, d)))
            });
            if !is_used {
                // Dev dependencies not found in imports or manifest scripts may still be
                // invoked manually or from external CI, so classify them as Possible.
                let all_dev = same_name_deps.iter().all(|d| d.scope == DepScope::Dev);
                let confidence = if all_dev {
                    Confidence::Possible
                } else {
                    Confidence::Probable
                };
                let mut finding = Finding::new(
                    Check::UnusedDependency,
                    Severity::Warning,
                    confidence,
                    Subject::Dependency {
                        unit: unit.name.clone(),
                        package: dep.name.clone(),
                    },
                    None,
                    format!(
                        "dependency `{}` declared in unit `{}` is never imported",
                        dep.name, unit.name
                    ),
                );
                // The unused code whose imports alone would have used it.
                let mut dependencies: Vec<&Finding> = Vec::new();
                for d in &same_name_deps {
                    let inherited = unit.dep_policy == WorkspaceDepPolicy::InheritRootDevDeps
                        && d.scope == DepScope::Dev;
                    let units = descendant_units.iter().filter(|_| inherited);
                    for &idx in std::iter::once(&u_idx).chain(units) {
                        for (name, findings) in unused_code_imported.get(&idx).into_iter().flatten()
                        {
                            let one = BTreeSet::from([name.clone()]);
                            if check_imports(idx, d, Some(&one), None) {
                                dependencies.extend(findings);
                            }
                        }
                        for (name, findings) in
                            unused_code_cross_unit_files.get(&idx).into_iter().flatten()
                        {
                            let one = BTreeSet::from([name.clone()]);
                            if check_imports(idx, d, None, Some(&one)) {
                                dependencies.extend(findings);
                            }
                        }
                    }
                }
                if !dependencies.is_empty() {
                    finding.message = format!(
                        "dependency `{}` declared in unit `{}` is only imported by {}",
                        dep.name,
                        unit.name,
                        unused_names(&dependencies)
                    );
                    finding.depend_on(dependencies);
                }
                out.push(finding);
            }
        }
    }
    out
}

fn is_ancestor_dir(ancestor: &str, child: &str) -> bool {
    if ancestor.is_empty() {
        return !child.is_empty();
    }
    child
        .strip_prefix(ancestor)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// External packages imported by a unit's files that are not declared in its manifest,
/// honoring `[runtime]` and `[[implied_deps]]` from active rule packs.
/// A package only unused code imports is resolved by the `unused` findings of
/// that code: removing all of it removes every import.
pub fn undeclared_dependencies(
    graph: &CodeGraph,
    unused: &UnusedCode,
    packs: &[RulePack],
) -> Vec<Finding> {
    let mut out = Vec::new();
    let overlay = RuntimeOverlay::from_packs(packs);
    let overrides = OverrideSet::from_packs(packs);
    let implied = ImpliedDepsIndex::from_packs(graph, packs, &overrides);
    let unit_imported = collect_unit_external_imports_for_undeclared(graph, unused, &overlay);

    for (u_idx, unit) in graph.units.iter().enumerate() {
        if matches!(
            unit.kind,
            UnitKind::Test | UnitKind::Bench | UnitKind::Example | UnitKind::Tooling
        ) {
            continue;
        }
        let Some(used) = unit_imported.get(&u_idx) else {
            continue;
        };
        let ancestor_units: Vec<&UnitSpec> =
            if unit.dep_policy == WorkspaceDepPolicy::InheritRootDevDeps {
                graph
                    .units
                    .iter()
                    .enumerate()
                    .filter(|&(other_idx, other)| {
                        other_idx != u_idx
                            && other.ecosystem == unit.ecosystem
                            && is_ancestor_dir(other.root_dir.as_str(), unit.root_dir.as_str())
                    })
                    .map(|(_, u)| u)
                    .collect()
            } else {
                Vec::new()
            };
        let colocated_supplemental: Vec<&UnitSpec> = graph
            .units
            .iter()
            .enumerate()
            .filter(|&(other_idx, other)| {
                other_idx != u_idx
                    && other.role == ManifestRole::Supplemental
                    && other.ecosystem == unit.ecosystem
                    && other.root_dir == unit.root_dir
            })
            .map(|(_, u)| u)
            .collect();
        for (pkg, imports) in used {
            if overlay.is_stdlib(Some(unit.ecosystem.as_str()), pkg.as_str())
                || implied.satisfies_undeclared(u_idx, pkg.as_str(), unit.subpackage_separator)
            {
                continue;
            }
            let declared = unit
                .dependencies
                .iter()
                .any(|d| d.matches_import(pkg.as_str(), unit.subpackage_separator))
                || colocated_supplemental.iter().any(|sup| {
                    sup.dependencies
                        .iter()
                        .any(|d| d.matches_import(pkg.as_str(), unit.subpackage_separator))
                })
                || ancestor_units.iter().any(|anc| {
                    anc.dependencies.iter().any(|d| {
                        matches!(d.scope, DepScope::Dev | DepScope::Ambient)
                            && d.matches_import(pkg.as_str(), unit.subpackage_separator)
                    })
                });
            if !declared {
                let mut finding = Finding::new(
                    Check::UndeclaredDependency,
                    Severity::Warning,
                    Confidence::Probable,
                    Subject::Dependency {
                        unit: unit.name.clone(),
                        package: pkg.clone(),
                    },
                    None,
                    format!(
                        "package `{pkg}` is imported in unit `{}` but not declared in its manifest",
                        unit.name
                    ),
                );
                if let Some(holders) = imports.iter().copied().collect::<Option<Vec<_>>>() {
                    finding.resolve_by(holders);
                }
                out.push(finding);
            }
        }
    }
    out
}

/// Imports that could not be resolved to any project file, stdlib, or external package,
/// honoring `[runtime]` stdlib entries from active rule packs.
pub fn unresolved_imports(graph: &CodeGraph, packs: &[RulePack]) -> Vec<Finding> {
    let mut out = Vec::new();
    let overlay = RuntimeOverlay::from_packs(packs);
    let mut seen: HashSet<(FileId, &str, kndo_model::Span)> = HashSet::new();
    for f in &graph.files {
        if matches!(
            f.ir.role,
            FileRole::Fixture | FileRole::Generated | FileRole::Docs | FileRole::Example
        ) {
            continue;
        }
        let in_test_unit = f.unit.is_some_and(|u| {
            matches!(
                graph.units[u.index()].kind,
                UnitKind::Test | UnitKind::Bench
            )
        });
        let severity = if f.ir.role.is_test() || in_test_unit {
            Severity::Warning
        } else {
            Severity::Error
        };
        for (imp, res) in f.ir.imports.iter().zip(&f.import_resolutions) {
            // Skip synthetic zero-span helper imports (not written in source)
            // and guarded optional imports (`try/except ImportError`).
            if imp.span.start == imp.span.end || imp.timing == ImportTiming::Optional {
                continue;
            }
            if matches!(res, ImportResolution::Unresolved)
                && !overlay.is_stdlib(f.semantics.ecosystem, imp.specifier.as_str())
                && seen.insert((f.id, imp.specifier.as_str(), imp.span))
            {
                out.push(Finding::new(
                    Check::UnresolvedImport,
                    severity,
                    Confidence::Certain,
                    Subject::Import {
                        path: f.path.clone(),
                        specifier: imp.specifier.clone(),
                    },
                    Some(f.line_span(imp.span)),
                    format!(
                        "import `{}` in `{}` could not be resolved",
                        imp.specifier, f.path
                    ),
                ));
            }
        }
    }
    out
}

/// Workspace units declaring the same external package with different version specifiers.
/// A skew that lasts only while declarations `removed` reports as unused
/// dependencies stay is resolved by those findings: the declarations of every
/// version but the one that stays.
pub fn version_skew(graph: &CodeGraph, removed: &[&Finding]) -> Vec<Finding> {
    // Each version of each package, with each unit declaring it and the
    // finding that removes that declaration.
    type Declarations<'a> = Vec<(SmolStr, Option<&'a Finding>)>;
    let mut by_pkg: BTreeMap<SmolStr, BTreeMap<SmolStr, Declarations>> = BTreeMap::new();
    for (u_idx, unit) in graph.units.iter().enumerate() {
        if has_colocated_primary_unit(graph, u_idx, unit) {
            continue;
        }
        for dep in &unit.dependencies {
            if dep.is_workspace_local {
                continue;
            }
            let removal = removed.iter().copied().find(|f| {
                matches!(&f.subject, Subject::Dependency { unit: u, package }
                    if *u == unit.name && *package == dep.name)
            });
            if let Some(ver) = &dep.version {
                by_pkg
                    .entry(dep.name.clone())
                    .or_default()
                    .entry(ver.clone())
                    .or_default()
                    .push((unit.name.clone(), removal));
            }
        }
    }

    let mut out = Vec::new();
    for (pkg, versions) in by_pkg {
        if versions.len() > 1 {
            let summary: Vec<String> = versions
                .iter()
                .map(|(v, decls)| {
                    let units: Vec<&str> = decls.iter().map(|(u, _)| u.as_str()).collect();
                    format!("{v} ({})", units.join(", "))
                })
                .collect();
            let staying: Vec<&SmolStr> = versions
                .iter()
                .filter(|(_, decls)| decls.iter().any(|(_, removal)| removal.is_none()))
                .map(|(v, _)| v)
                .collect();
            let mut finding = Finding::new(
                Check::VersionSkew,
                Severity::Info,
                Confidence::Certain,
                Subject::Dependency {
                    unit: SmolStr::new_static("workspace"),
                    package: pkg.clone(),
                },
                None,
                format!(
                    "package `{pkg}` has multiple versions across workspace: {}",
                    summary.join(" vs ")
                ),
            );
            if staying.len() <= 1 {
                finding.resolve_by(
                    versions
                        .iter()
                        .filter(|(v, _)| !staying.contains(v))
                        .flat_map(|(_, decls)| decls.iter().filter_map(|(_, removal)| *removal)),
                );
            }
            out.push(finding);
        }
    }
    out
}

/// Exported functions/methods whose declared return or parameter type is a non-exported
/// type declared in the same file (gated by strict signature visibility & published library API).
/// A leak through code that `unused` removes, or that is or sits in a symbol
/// `narrowed` reports as internal-only, is resolved by that finding.
pub fn private_type_leak(
    graph: &CodeGraph,
    liveness: &Liveness,
    unused: &UnusedCode,
    narrowed: &[&Finding],
) -> Vec<Finding> {
    let mut out = Vec::new();
    for f in &graph.files {
        if !f.semantics.strict_signature_visibility
            || f.semantics.visibility_model != VisibilityModel::ExplicitExport
            || !f.ir.role.is_production()
            || liveness.is_test_mounted_file(f.id)
        {
            continue;
        }
        let is_published_lib = f.unit.is_some_and(|u| {
            let unit = &graph.units[u.index()];
            unit.kind == UnitKind::Library && unit.surface.is_published()
        });
        if !is_published_lib {
            continue;
        }

        let private_types = private_types(&f.ir.symbols);
        if private_types.is_empty() {
            continue;
        }

        let mut nth_counts: HashMap<(Option<SmolStr>, SmolStr), u32> = HashMap::new();
        for (i, sym) in f.ir.symbols.iter().enumerate() {
            let sid = SymbolId::new(f.id, DeclIdx(i as u32));
            let owner_name = graph
                .symbol_owner(sid)
                .map(|o| graph.symbol(o).name.clone());
            let nth_entry = nth_counts
                .entry((owner_name.clone(), sym.name.clone()))
                .or_insert(0);
            let nth = *nth_entry;
            *nth_entry += 1;

            if sym.visibility != Visibility::Exported
                || !sym.kind.is_callable()
                || liveness.is_test_root(sid)
                || !all_owners_exported(graph, liveness, sid)
            {
                continue;
            }
            let leaked = leaked_types(sym, &private_types);
            if !leaked.is_empty() {
                // The top-level symbol holding `sid`, the only one internal-only narrows.
                let mut top = sid;
                let mut seen = HashSet::new();
                while let Some(owner) = graph.symbol_owner(top).filter(|&o| seen.insert(o)) {
                    top = owner;
                }
                let (top_path, top_name) = (&graph.file(top.file).path, &graph.symbol(top).name);
                let narrowing = narrowed.iter().copied().find(|n| {
                    matches!(&n.subject, Subject::Symbol { path, owner: None, name, .. }
                        if path == top_path && name == top_name)
                });
                let mut finding = Finding::new(
                    Check::PrivateTypeLeak,
                    Severity::Warning,
                    Confidence::Certain,
                    Subject::Symbol {
                        path: f.path.clone(),
                        owner: owner_name,
                        name: sym.name.clone(),
                        nth,
                    },
                    Some(f.line_span(sym.span)),
                    format!(
                        "exported {} `{}` exposes non-exported type(s): {}",
                        sym.kind.as_str(),
                        sym.name,
                        leaked.join(", ")
                    ),
                );
                finding.resolve_by(unused.finding_for(f.id, Some(sid)).or(narrowing));
                out.push(finding);
            }
        }
    }
    out
}

fn all_owners_exported(graph: &CodeGraph, liveness: &Liveness, sid: SymbolId) -> bool {
    let mut cur = sid;
    let mut seen = HashSet::new();
    while let Some(owner) = graph.symbol_owner(cur) {
        if !seen.insert(owner) {
            break;
        }
        if liveness.is_test_root(owner) || graph.symbol(owner).visibility != Visibility::Exported {
            return false;
        }
        cur = owner;
    }
    true
}

/// The types of a file that a signature in it can leak, by name: its
/// non-exported type-like symbols that no exported top-level type shares a
/// name with.
pub fn private_types(symbols: &[Symbol]) -> HashMap<&str, &Symbol> {
    let exported_top_types: HashSet<&str> = symbols
        .iter()
        .filter(|s| {
            s.kind.is_type_like()
                && s.owner.is_none()
                && s.owner_type.is_none()
                && s.visibility == Visibility::Exported
        })
        .map(|s| s.name.as_str())
        .collect();
    let mut private_types: HashMap<&str, &Symbol> = HashMap::new();
    for s in symbols {
        if s.kind.is_type_like()
            && s.visibility < Visibility::Exported
            && !exported_top_types.contains(s.name.as_str())
        {
            private_types.entry(s.name.as_str()).or_insert(s);
        }
    }
    private_types
}

/// The names of the `private_types` that the return and parameter types
/// of `sym` expose, through type arguments and private aliases, sorted and
/// without repeats: what a `private-type-leak` finding on `sym` names, and
/// what its fix promotes.
pub fn leaked_types<'a>(
    sym: &Symbol,
    private_types: &HashMap<&'a str, &'a Symbol>,
) -> Vec<&'a str> {
    let mut leaked: Vec<&str> = Vec::new();
    let mut alias_stack: HashSet<&str> = HashSet::new();
    if let Some(rt) = &sym.return_type {
        collect_leaked_types(rt, private_types, &mut alias_stack, &mut leaked);
    }
    for p in &sym.params {
        if let Some(pt) = &p.ty {
            collect_leaked_types(pt, private_types, &mut alias_stack, &mut leaked);
        }
    }
    leaked.sort();
    leaked.dedup();
    leaked
}

fn collect_leaked_types<'a>(
    ty: &TypeExpr,
    private_types: &HashMap<&'a str, &'a Symbol>,
    stack: &mut HashSet<&'a str>,
    out: &mut Vec<&'a str>,
) {
    if ty.qualifier.is_none()
        && !matches!(
            ty.kind,
            TypeExprKind::Builtin
                | TypeExprKind::SelfType
                | TypeExprKind::SuperType
                | TypeExprKind::Unknown
        )
        && let Some(&priv_sym) = private_types.get(ty.name.as_str())
    {
        if priv_sym.kind == SymbolKind::Type
            && let Some(alias_rhs) = &priv_sym.declared_type
        {
            if stack.insert(priv_sym.name.as_str()) {
                collect_leaked_types(alias_rhs, private_types, stack, out);
                stack.remove(priv_sym.name.as_str());
            } else {
                // Cyclic private type alias cannot be transparently resolved away.
                out.push(priv_sym.name.as_str());
            }
        } else {
            out.push(priv_sym.name.as_str());
        }
    }
    for arg in &ty.args {
        collect_leaked_types(arg, private_types, stack, out);
    }
}

/// Structurally identical callable bodies (alpha-normalized Type-1 + Type-2 clones),
/// with liveness-aware filtering for test roots, test-mounted files, and trait/interface witnesses.
/// A duplicate in unused code is resolved by the `unused` finding that removes
/// it; one whose earlier bodies are all unused code, by the findings removing them.
pub fn duplicate(graph: &CodeGraph, liveness: &Liveness, unused: &UnusedCode) -> Vec<Finding> {
    const MIN_NON_BRANCHING_DUPLICATE_LINES: u32 = 15;
    let mut groups: BTreeMap<(&str, u64), Vec<SymbolId>> = BTreeMap::new();
    for f in &graph.files {
        if matches!(
            f.ir.role,
            FileRole::Test | FileRole::Bench | FileRole::Fixture | FileRole::Generated
        ) {
            continue;
        }
        if f.unit.is_some_and(|u| {
            matches!(
                graph.units[u.index()].kind,
                UnitKind::Test | UnitKind::Bench
            )
        }) {
            continue;
        }
        if liveness.is_test_mounted_file(f.id) {
            continue;
        }
        for (i, sym) in f.ir.symbols.iter().enumerate() {
            if !sym.kind.is_callable() {
                continue;
            }
            let Some(fp) = sym.body_fingerprint else {
                continue;
            };
            if sym.body_lines < MIN_NON_BRANCHING_DUPLICATE_LINES && sym.cyclomatic <= 1 {
                continue;
            }
            let sid = SymbolId::new(f.id, DeclIdx(i as u32));
            if is_in_test_root_chain(graph, liveness, sid) {
                continue;
            }
            if liveness.is_witness(sid) || is_structural_witness(graph, f, sid, sym) {
                continue;
            }
            groups
                .entry((f.ir.language.as_str(), fp))
                .or_default()
                .push(sid);
        }
    }

    let mut out = Vec::new();
    for (_, mut members) in groups {
        if members.len() < 2 {
            continue;
        }
        members.sort_by(|&a, &b| {
            let fa = graph.file(a.file);
            let fb = graph.file(b.file);
            let sa = graph.symbol(a);
            let sb = graph.symbol(b);
            (fa.path.as_str(), sa.span.start).cmp(&(fb.path.as_str(), sb.span.start))
        });

        let canonical = members[0];
        let c_file = graph.file(canonical.file);
        let c_sym = graph.symbol(canonical);
        let c_line = c_file.line_of(c_sym.span.start);
        let group_size = members.len();

        let removal = |sid: SymbolId| unused.finding_for(sid.file, Some(sid));
        for (k, &dup) in members.iter().enumerate().skip(1) {
            let df = graph.file(dup.file);
            let ds = graph.symbol(dup);
            let owner = graph
                .symbol_owner(dup)
                .map(|oid| graph.symbol(oid).name.clone());
            let mut finding = Finding::new(
                Check::Duplicate,
                Severity::Info,
                Confidence::Probable,
                Subject::Symbol {
                    path: df.path.clone(),
                    owner,
                    name: ds.name.clone(),
                    nth: 0,
                },
                Some(df.line_span(ds.span)),
                format!(
                    "{} `{}` duplicates `{}` at {}:{} ({group_size} structurally identical bodies, {} lines)",
                    ds.kind.as_str(),
                    ds.name,
                    c_sym.name,
                    c_file.path,
                    c_line,
                    ds.body_lines,
                ),
            );
            let earlier = members.iter().take(k).map(|&sid| removal(sid));
            match removal(dup) {
                Some(own) => finding.resolve_by([own]),
                None => {
                    if let Some(removals) = earlier.collect::<Option<Vec<_>>>() {
                        finding.resolve_by(removals);
                    }
                }
            }
            out.push(finding);
        }
    }
    out
}

fn is_in_test_root_chain(graph: &CodeGraph, liveness: &Liveness, sid: SymbolId) -> bool {
    let mut cur = Some(sid);
    let mut seen = HashSet::new();
    while let Some(id) = cur {
        if !seen.insert(id) {
            break;
        }
        if liveness.is_test_root(id) {
            return true;
        }
        cur = graph.symbol_owner(id);
    }
    false
}

fn is_structural_witness(
    graph: &CodeGraph,
    f: &kndo_graph::GraphFile,
    sid: SymbolId,
    sym: &Symbol,
) -> bool {
    if f.ir
        .relations
        .iter()
        .any(|rel| rel.kind == RelationKind::Implements && rel.from == sid.index)
    {
        return true;
    }
    if sym.kind != SymbolKind::Method {
        return false;
    }
    let Some(owner) = graph.symbol_owner(sid) else {
        return false;
    };
    if crate::liveness::supertype_has_member(graph, owner, sym.name.as_str()) {
        return true;
    }
    let file_marks_method_implements = f.ir.relations.iter().any(|rel| {
        rel.kind == RelationKind::Implements
            && f.ir
                .symbols
                .get(rel.from.index())
                .is_some_and(|s| s.kind == SymbolKind::Method)
    });
    if file_marks_method_implements {
        return false;
    }
    graph
        .external_supertypes
        .get(&owner)
        .is_some_and(|v| !v.is_empty())
        || graph
            .file(owner.file)
            .ir
            .relations
            .iter()
            .any(|rel| rel.kind == RelationKind::Implements && rel.from == owner.index)
}

fn dep_matches_import_ci(dep: &DependencySpec, imported: &str, sep: Option<char>) -> bool {
    if dep.matches_import(imported, sep) {
        return true;
    }
    let imp_low = imported.to_ascii_lowercase();
    let matches_tok = |tok: &str| -> bool {
        let tok_low = tok.to_ascii_lowercase();
        if tok_low == imp_low {
            return true;
        }
        if let Some(s) = sep
            && let Some(rest) = imp_low.strip_prefix(tok_low.as_str())
            && rest.starts_with(s)
        {
            return true;
        }
        false
    };
    matches_tok(dep.name.as_str()) || dep.import_names.iter().any(|n| matches_tok(n.as_str()))
}

/// What unused code imports, per unit: each name with the `unused` findings of
/// the code importing it.
type UnusedCodeImports<'a> = HashMap<usize, BTreeMap<SmolStr, Vec<&'a Finding>>>;

fn collect_cross_unit_file_imports<'a>(
    graph: &CodeGraph,
    unused: &'a UnusedCode,
    in_unused_code: &mut UnusedCodeImports<'a>,
) -> HashMap<usize, BTreeSet<SmolStr>> {
    let mut map: HashMap<usize, BTreeSet<SmolStr>> = HashMap::new();
    for f in &graph.files {
        let Some(uid) = f.unit else {
            continue;
        };
        let unit = &graph.units[uid.index()];
        for (imp, res) in f.ir.imports.iter().zip(&f.import_resolutions) {
            let ImportResolution::Files(targets) = res else {
                continue;
            };
            let unused_code = unused.finding_at(graph, f.id, imp.span);
            let mut names = BTreeSet::new();
            for &t in targets {
                let tf = graph.file(t);
                let Some(target_uid) = tf.unit else {
                    continue;
                };
                if target_uid == uid {
                    continue;
                }
                let target_unit = &graph.units[target_uid.index()];
                if target_unit.ecosystem != unit.ecosystem {
                    continue;
                }
                let entry = match unused_code {
                    None => map.entry(uid.index()).or_default(),
                    Some(_) => &mut names,
                };
                entry.insert(target_unit.name.clone());
                if let Some(mp) = &target_unit.module_path {
                    entry.insert(mp.clone());
                }
                if !imp.specifier.is_empty()
                    && !imp.specifier.starts_with('.')
                    && !imp.specifier.starts_with('/')
                {
                    entry.insert(imp.specifier.clone());
                }
            }
            if let Some(finding) = unused_code {
                let imported = in_unused_code.entry(uid.index()).or_default();
                for name in names {
                    imported.entry(name).or_default().push(finding);
                }
            }
        }
    }
    map
}

fn collect_unit_external_imports<'a>(
    graph: &CodeGraph,
    unused: &'a UnusedCode,
    in_unused_code: &mut UnusedCodeImports<'a>,
) -> HashMap<usize, BTreeSet<SmolStr>> {
    let mut map: HashMap<usize, BTreeSet<SmolStr>> = HashMap::new();
    for f in &graph.files {
        let Some(uid) = f.unit else {
            continue;
        };
        let entry = map.entry(uid.index()).or_default();
        let mut import_in_unused_code = |pkg: &SmolStr, finding: &'a Finding| {
            in_unused_code
                .entry(uid.index())
                .or_default()
                .entry(pkg.clone())
                .or_default()
                .push(finding);
        };
        for (imp, res) in f.ir.imports.iter().zip(&f.import_resolutions) {
            if let ImportResolution::ExternalPackage(pkg) = res {
                match unused.finding_at(graph, f.id, imp.span) {
                    None => {
                        entry.insert(pkg.clone());
                    }
                    Some(finding) => import_in_unused_code(pkg, finding),
                }
            }
        }
        // Also count direct qualifier references to declared dependencies resolved via
        // `implicit_dependency_roots` without an explicit import statement.
        let unit = &graph.units[uid.index()];
        for (r, res) in f.ir.references.iter().zip(&f.ref_resolutions) {
            if !matches!(res, Resolution::External) {
                continue;
            }
            let cand = match &r.receiver {
                Receiver::Unbound(qual) => Some(qual.as_str()),
                Receiver::None => Some(r.name.as_str()),
                _ => None,
            };
            if let Some(pkg) = cand
                && unit
                    .dependencies
                    .iter()
                    .any(|d| dep_matches_import_ci(d, pkg, unit.subpackage_separator))
            {
                let enclosing = r.enclosing.map(|d| SymbolId::new(f.id, d));
                match unused.finding_for(f.id, enclosing) {
                    None => {
                        entry.insert(SmolStr::new(pkg));
                    }
                    Some(finding) => import_in_unused_code(&SmolStr::new(pkg), finding),
                }
            }
        }
    }
    map
}

/// The external packages each unit's files import, each with one entry per
/// import of it: the `unused` finding of the code it sits in, `None` in used code.
fn collect_unit_external_imports_for_undeclared<'a>(
    graph: &CodeGraph,
    unused: &'a UnusedCode,
    overlay: &RuntimeOverlay,
) -> HashMap<usize, BTreeMap<SmolStr, Vec<Option<&'a Finding>>>> {
    let mut map: HashMap<usize, BTreeMap<SmolStr, Vec<Option<&'a Finding>>>> = HashMap::new();
    for f in &graph.files {
        if f.ir.role == FileRole::Tooling {
            continue;
        }
        let Some(uid) = f.unit else {
            continue;
        };
        let entry = map.entry(uid.index()).or_default();
        for (imp, res) in f.ir.imports.iter().zip(&f.import_resolutions) {
            if imp.span.start == imp.span.end || imp.timing == ImportTiming::Optional {
                continue;
            }
            if let ImportResolution::ExternalPackage(pkg) = res {
                if overlay.is_stdlib(f.semantics.ecosystem, pkg.as_str())
                    || overlay.is_stdlib(f.semantics.ecosystem, imp.specifier.as_str())
                {
                    continue;
                }
                entry
                    .entry(pkg.clone())
                    .or_default()
                    .push(unused.finding_at(graph, f.id, imp.span));
            }
        }
        let unit = &graph.units[uid.index()];
        for (r, res) in f.ir.references.iter().zip(&f.ref_resolutions) {
            if !matches!(res, Resolution::External) {
                continue;
            }
            let cand = match &r.receiver {
                Receiver::Unbound(qual) => Some(qual.as_str()),
                Receiver::None => Some(r.name.as_str()),
                _ => None,
            };
            if let Some(pkg) = cand
                && !overlay.is_builtin_type_or_value(f.semantics.ecosystem, pkg)
                && unit
                    .dependencies
                    .iter()
                    .any(|d| d.matches_import(pkg, unit.subpackage_separator))
            {
                entry.entry(SmolStr::new(pkg)).or_default().push(None);
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use kndo_graph::{GraphFile, Nesting};
    use kndo_model::{FileIR, Import, ImportShape, LanguageSemantics, Span, Symbol, UnitId};

    fn make_graph_with_file(
        path: &str,
        role: FileRole,
        unit: Option<UnitId>,
        imports: Vec<(Import, ImportResolution)>,
        symbols: Vec<Symbol>,
        units: Vec<UnitSpec>,
    ) -> CodeGraph {
        let mut ir = FileIR::empty("mock_lang");
        ir.role = role;
        ir.symbols = symbols;
        let mut import_resolutions = Vec::new();
        for (imp, res) in imports {
            ir.imports.push(imp);
            import_resolutions.push(res);
        }
        let gf = GraphFile {
            id: FileId(0),
            path: ProjectPath::new(path),
            unit,
            ir,
            import_resolutions,
            ref_resolutions: Vec::new(),
            semantics: LanguageSemantics::default(),
            line_starts: vec![0],
        };
        let mut path_to_file = BTreeMap::new();
        path_to_file.insert(ProjectPath::new(path), FileId(0));
        CodeGraph {
            nesting: Nesting::new(std::slice::from_ref(&gf)),
            files: vec![gf],
            path_to_file,
            project_files: vec![ProjectPath::new(path)],
            units,
            manifest_incomplete: Vec::new(),
            launched_files: Vec::new(),
            outgoing_refs: HashMap::new(),
            incoming_refs: HashMap::new(),
            file_imports: vec![Vec::new()],
            file_imported_by: vec![Vec::new()],
            type_members: HashMap::new(),
            resolved_owner: HashMap::new(),
            supertypes: HashMap::new(),
            subtypes: HashMap::new(),
            external_supertypes: HashMap::new(),
            language_rules: Vec::new(),
            stats: Default::default(),
            cache_stats: Default::default(),
        }
    }

    fn make_unit(dependencies: Vec<DependencySpec>) -> UnitSpec {
        UnitSpec {
            name: SmolStr::new_static("app"),
            ecosystem: SmolStr::new_static("eco_a"),
            kind: UnitKind::Library,
            root_dir: ProjectPath::new(""),
            source_roots: Vec::new(),
            excludes: Vec::new(),
            entries: Vec::new(),
            surface: ApiSurface::AllExports,
            subpackage_separator: Some('.'),
            module_path: None,
            dependencies,
            tool_invocations: Vec::new(),
            friends: Vec::new(),
            role: ManifestRole::Primary,
            dep_policy: WorkspaceDepPolicy::StrictPerUnit,
        }
    }

    #[test]
    fn optional_imports_suppress_undeclared_unresolved_incomplete_while_keeping_unused_credit() {
        let unit = make_unit(vec![DependencySpec {
            name: SmolStr::new_static("declared_opt"),
            import_names: Vec::new(),
            scope: DepScope::Runtime,
            version: None,
            is_workspace_local: false,
        }]);
        let imports = vec![
            (
                Import {
                    specifier: SmolStr::new_static("declared_opt"),
                    shape: ImportShape::SideEffect,
                    timing: ImportTiming::Optional,
                    span: Span::new(10, 30),
                },
                ImportResolution::ExternalPackage(SmolStr::new_static("declared_opt")),
            ),
            (
                Import {
                    specifier: SmolStr::new_static("undeclared_opt"),
                    shape: ImportShape::SideEffect,
                    timing: ImportTiming::Optional,
                    span: Span::new(40, 60),
                },
                ImportResolution::ExternalPackage(SmolStr::new_static("undeclared_opt")),
            ),
            (
                Import {
                    specifier: SmolStr::new_static("missing_opt"),
                    shape: ImportShape::SideEffect,
                    timing: ImportTiming::Optional,
                    span: Span::new(70, 90),
                },
                ImportResolution::Unresolved,
            ),
        ];
        let graph = make_graph_with_file(
            "src/mod.mock",
            FileRole::Production,
            Some(UnitId(0)),
            imports,
            Vec::new(),
            vec![unit],
        );

        assert!(
            unused_dependencies(&graph, &UnusedCode::default(), &[]).is_empty(),
            "optional import should still credit declared dependency"
        );
        assert!(
            undeclared_dependencies(&graph, &UnusedCode::default(), &[]).is_empty(),
            "optional import should not trigger undeclared-dependency"
        );
        assert!(
            unresolved_imports(&graph, &[]).is_empty(),
            "optional import should not trigger unresolved-import"
        );
        let (file_inc, unit_inc) = incomplete_scopes(&graph, &[]);
        assert!(!file_inc[0] && !unit_inc[0]);
    }

    #[test]
    fn tooling_role_skips_undeclared_dependency() {
        let unit = make_unit(Vec::new());
        let imports = vec![(
            Import {
                specifier: SmolStr::new_static("build_plugin"),
                shape: ImportShape::SideEffect,
                timing: ImportTiming::Load,
                span: Span::new(0, 20),
            },
            ImportResolution::ExternalPackage(SmolStr::new_static("build_plugin")),
        )];
        let graph = make_graph_with_file(
            "build.mock",
            FileRole::Tooling,
            Some(UnitId(0)),
            imports,
            Vec::new(),
            vec![unit],
        );

        assert!(
            undeclared_dependencies(&graph, &UnusedCode::default(), &[]).is_empty(),
            "FileRole::Tooling should not emit undeclared-dependency"
        );
    }
}
