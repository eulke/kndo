use crate::liveness::Liveness;
use kndo_graph::CodeGraph;
use kndo_model::{
    Check, Confidence, DeclIdx, DepScope, FileId, Finding, ImportResolution, ImportShape,
    ImportTiming, ManifestRole, ProjectPath, PublishedSurface, ReachColors, Receiver, RefKind,
    Resolution, Severity, Subject, SymbolId, SymbolKind, TypeExpr, UnitKind, UnitSpec, Visibility,
    VisibilityModel, WorkspaceDepPolicy,
};
use smol_str::SmolStr;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

/// Precompute which files and units contain unresolved source imports or syntax unread spans,
/// so dead-code / test-only checks honestly degrade confidence from `Certain` to `Probable`
/// whenever graph coverage in that scope is incomplete.
fn incomplete_scopes(graph: &CodeGraph) -> (Vec<bool>, Vec<bool>) {
    let mut file_incomplete = vec![false; graph.files.len()];
    let mut unit_incomplete = vec![false; graph.units.len()];
    for f in &graph.files {
        let has_unresolved =
            f.ir.imports
                .iter()
                .zip(&f.import_resolutions)
                .any(|(imp, res)| {
                    imp.span.start != imp.span.end && matches!(res, ImportResolution::Unresolved)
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

/// Unused files and unused symbols.
pub fn unused(graph: &CodeGraph, liveness: &Liveness) -> Vec<Finding> {
    let mut out = Vec::new();
    let (file_incomplete, unit_incomplete) = incomplete_scopes(graph);
    let has_any_live_file = graph.files.iter().any(|f| liveness.is_file_alive(f.id));
    let live_namespaces: HashSet<&[SmolStr]> = graph
        .files
        .iter()
        .filter(|f| liveness.is_file_alive(f.id) && !f.ir.namespace.is_empty())
        .map(|f| f.ir.namespace.as_slice())
        .collect();

    for f in &graph.files {
        // Generated or binary-skipped files belong to their generator, not dead-code analysis.
        if f.ir.is_generated {
            continue;
        }
        let confidence = if file_incomplete[f.id.index()]
            || f.unit.is_some_and(|u| unit_incomplete[u.index()])
        {
            Confidence::Probable
        } else {
            Confidence::Certain
        };

        // 1. Whole-file unused verdict (only when the project has at least one root).
        //    Skip symbol-less package documentation files sharing a live namespace (e.g. `doc.go`).
        if has_any_live_file && !liveness.is_file_alive(f.id) {
            if f.ir.symbols.is_empty()
                && !f.ir.namespace.is_empty()
                && live_namespaces.contains(f.ir.namespace.as_slice())
            {
                continue;
            }
            out.push(Finding::new(
                Check::Unused,
                Severity::Warning,
                confidence,
                Subject::File {
                    path: f.path.clone(),
                },
                None,
                format!(
                    "file `{}` is never imported or reached from any entry",
                    f.path
                ),
            ));
            // Don't flood with per-symbol findings inside an already-unused file.
            continue;
        }

        // 2. Per-symbol unused verdict.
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

            if liveness.is_symbol_alive(sid) || liveness.is_exempt(sid) || liveness.is_witness(sid)
            {
                continue;
            }
            // If this symbol has direct resolved incoming edges from ANY live file, it's alive.
            if graph
                .incoming_for(sid)
                .iter()
                .any(|e| liveness.is_file_alive(e.from_file) || !has_any_live_file)
            {
                continue;
            }
            // Degrade gracefully when a reachable file has an ambiguous reference or parse error
            // mentioning the exact same name!
            if liveness.is_ambiguous_name(sym.name.as_str()) {
                continue;
            }
            // Do not accuse constructors separately from their owner type.
            if sym.kind == SymbolKind::Constructor {
                continue;
            }

            out.push(Finding::new(
                Check::Unused,
                Severity::Warning,
                confidence,
                Subject::Symbol {
                    path: f.path.clone(),
                    owner: owner_name,
                    name: sym.name.clone(),
                    nth,
                },
                Some(f.line_span(sym.span)),
                format!("{} `{}` is never used", sym.kind.as_str(), sym.name),
            ));
        }
    }
    out
}

/// Production symbols & files reachable ONLY from tests (never from production roots).
pub fn test_only(graph: &CodeGraph, liveness: &Liveness) -> Vec<Finding> {
    let mut out = Vec::new();
    let has_prod = graph
        .files
        .iter()
        .any(|f| liveness.file_colors(f.id).contains(ReachColors::PRODUCTION));
    if !has_prod {
        return out;
    }
    let (file_incomplete, unit_incomplete) = incomplete_scopes(graph);

    for f in &graph.files {
        let in_test_unit = f.unit.is_some_and(|u| {
            matches!(
                graph.units[u.index()].kind,
                UnitKind::Test | UnitKind::Bench
            )
        });
        if f.ir.is_test_file
            || liveness.is_test_mounted_file(f.id)
            || in_test_unit
            || f.ir.is_generated
        {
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
            if sc == ReachColors::TEST
                && !liveness.is_exempt(sid)
                && !is_explicit_test
                && !liveness.is_ambiguous_name(sym.name.as_str())
            {
                let owner_name = graph
                    .symbol_owner(sid)
                    .map(|o| graph.symbol(o).name.clone());
                out.push(Finding::new(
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
                ));
            }
        }
    }
    out
}

/// Exported symbols that are ONLY used inside their own file (never imported or accessed
/// from any other file) and are NOT part of a published public surface.
///
/// Built directly on real resolved `incoming_refs` — zero receiver-guessing heuristics!
pub fn internal_only(graph: &CodeGraph, liveness: &Liveness) -> Vec<Finding> {
    let mut out = Vec::new();
    // Pre-index symbols explicitly re-exported by name from another file (`export { X } from`,
    // `pub use foo::X`) — including transitively through intermediate barrel files — so narrowing
    // a symbol cannot break a named re-exporter's compilation.
    let mut reexported_named: HashSet<(FileId, SmolStr)> = HashSet::new();
    let mut reexported_syms: HashSet<SymbolId> = HashSet::new();
    let mut visited_named: HashSet<(FileId, SmolStr)> = HashSet::new();
    let mut visited_all: HashSet<FileId> = HashSet::new();
    for f in &graph.files {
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
                                &mut visited_named,
                                &mut visited_all,
                                &mut reexported_syms,
                            );
                        } else {
                            reexported_named.insert((t, b.imported.clone()));
                            collect_reexported_target_syms(
                                graph,
                                t,
                                b.imported.as_str(),
                                &mut visited_named,
                                &mut visited_all,
                                &mut reexported_syms,
                            );
                        }
                    }
                }
            }
        }
    }

    // Files transitively reached by wildcard barrel re-exports (`export * from`) from any
    // published or root-library unit entrypoint are part of that unit's published API surface.
    let mut reexport_all_surface_files: HashSet<FileId> = HashSet::new();
    let mut barrel_queue: VecDeque<FileId> = VecDeque::new();
    for (u_idx, unit) in graph.units.iter().enumerate() {
        let is_pub_surface = (unit.published || liveness.is_root_library_unit(u_idx))
            && !matches!(
                unit.kind,
                UnitKind::Test | UnitKind::Bench | UnitKind::Tooling | UnitKind::Example
            );
        if !is_pub_surface {
            continue;
        }
        for entry in &unit.entries {
            if let Some(ef) = graph.file_by_path(entry)
                && !ef.ir.is_test_file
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

    for f in &graph.files {
        let in_test_unit = f.unit.is_some_and(|u| {
            matches!(
                graph.units[u.index()].kind,
                UnitKind::Test | UnitKind::Bench
            )
        });
        if f.ir.is_test_file
            || liveness.is_test_mounted_file(f.id)
            || in_test_unit
            || f.ir.is_generated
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
                let is_pub_surface = unit.published || liveness.is_root_library_unit(u.index());
                is_pub_surface
                    && (unit.published_surface == PublishedSurface::AllExports || is_entry)
            });
        if on_published_surface {
            continue;
        }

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
            if liveness.is_ambiguous_name(sym.name.as_str()) {
                continue;
            }
            if reexported_named.contains(&(f.id, sym.name.clone()))
                || reexported_syms.contains(&sid)
            {
                continue;
            }
            if sym.kind.is_type_like() && is_exposed_in_exported_api(graph, f.id, DeclIdx(i as u32))
            {
                continue;
            }
            let incoming = graph.incoming_for(sid);
            if incoming.is_empty() {
                continue;
            }
            let used_outside_file = incoming.iter().any(|e| e.from_file != f.id)
                || graph.type_members.get(&sid).is_some_and(|members| {
                    members
                        .iter()
                        .any(|&mid| graph.incoming_for(mid).iter().any(|e| e.from_file != f.id))
                });
            if !used_outside_file {
                out.push(Finding::new(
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
                ));
            }
        }
    }
    out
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

fn type_expr_mentions(ty: &TypeExpr, name: &str) -> bool {
    if ty.qualifier.is_none() && ty.name == name {
        return true;
    }
    ty.args.iter().any(|a| type_expr_mentions(a, name))
}

/// True if type/interface `decl` in `file_id` is exposed in the signature, field type,
/// trait/supertype relation, or type bound of any OTHER exported symbol in the same file
/// (so narrowing its visibility would break compilation / create a private-type leak).
fn is_exposed_in_exported_api(graph: &CodeGraph, file_id: FileId, decl: DeclIdx) -> bool {
    let f = graph.file(file_id);
    let sym = &f.ir.symbols[decl.index()];
    let name = sym.name.as_str();
    let sid = SymbolId::new(file_id, decl);

    for (j, other) in f.ir.symbols.iter().enumerate() {
        if j == decl.index() || other.visibility != Visibility::Exported {
            continue;
        }
        if other
            .declared_type
            .as_ref()
            .is_some_and(|t| type_expr_mentions(t, name))
        {
            return true;
        }
        if other
            .return_type
            .as_ref()
            .is_some_and(|t| type_expr_mentions(t, name))
        {
            return true;
        }
        if other
            .params
            .iter()
            .any(|p| p.ty.as_ref().is_some_and(|t| type_expr_mentions(t, name)))
        {
            return true;
        }
        if other
            .owner_type
            .as_ref()
            .is_some_and(|t| type_expr_mentions(t, name))
        {
            return true;
        }
    }

    for rel in &f.ir.relations {
        if rel.from != decl
            && f.ir.symbols[rel.from.index()].visibility == Visibility::Exported
            && type_expr_mentions(&rel.target, name)
        {
            return true;
        }
    }

    // Also catch trait/interface bounds in generic signatures (e.g. `pub fn foo<C: Spawning>(...)`)
    // where the bound appears as a resolved `RefKind::Type` incoming edge from an exported symbol.
    if sym.kind == SymbolKind::Interface {
        for edge in graph.incoming_for(sid) {
            if edge.from_file == file_id
                && let Some(from_sym) = edge.from_symbol
                && from_sym != sid
                && graph.symbol(from_sym).visibility == Visibility::Exported
                && f.ir.references[edge.ref_index.index()].kind == RefKind::Type
            {
                return true;
            }
        }
    }

    false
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

/// Dependencies declared in a unit's manifest that no file in that unit imports.
pub fn unused_dependencies(graph: &CodeGraph) -> Vec<Finding> {
    let mut out = Vec::new();
    let unit_imported = collect_unit_external_imports(graph, true);

    for (u_idx, unit) in graph.units.iter().enumerate() {
        // Supplemental manifests (e.g. lockfiles or pinned env lists) co-located with a Primary
        // manifest do not own source files and must not emit unused-dependency noise.
        if has_colocated_primary_unit(graph, u_idx, unit) {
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

        for dep in &unit.dependencies {
            if dep.is_workspace_local
                || matches!(
                    dep.scope,
                    DepScope::Build | DepScope::Ambient | DepScope::Optional
                )
            {
                continue;
            }
            let check_unit = |idx: usize| -> bool {
                let is_imported = unit_imported.get(&idx).is_some_and(|set| {
                    set.iter()
                        .any(|imp| dep.matches_import(imp.as_str(), unit.subpackage_separator))
                });
                if is_imported {
                    return true;
                }
                graph.units[idx].tool_invocations.iter().any(|tool| {
                    let t = tool.as_str();
                    if dep.matches_import(t, unit.subpackage_separator) {
                        return true;
                    }
                    let dep_norm = dep.name.to_ascii_lowercase().replace('-', "_");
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

            let is_used = check_unit(u_idx)
                || (unit.dep_policy == WorkspaceDepPolicy::InheritRootDevDeps
                    && dep.scope == DepScope::Dev
                    && descendant_units
                        .iter()
                        .any(|&child_idx| check_unit(child_idx)));
            if !is_used {
                // Dev dependencies not found in imports or manifest scripts may still be
                // invoked manually or from external CI, so classify them as Possible.
                let confidence = if dep.scope == DepScope::Dev {
                    Confidence::Possible
                } else {
                    Confidence::Probable
                };
                out.push(Finding::new(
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
                ));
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

/// External packages imported by a unit's files that are not declared in its manifest.
pub fn undeclared_dependencies(graph: &CodeGraph) -> Vec<Finding> {
    let mut out = Vec::new();
    let unit_imported = collect_unit_external_imports(graph, false);

    for (u_idx, unit) in graph.units.iter().enumerate() {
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
        for pkg in used {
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
                out.push(Finding::new(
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
                ));
            }
        }
    }
    out
}

/// Imports that could not be resolved to any project file, stdlib, or external package.
pub fn unresolved_imports(graph: &CodeGraph) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut seen: HashSet<(FileId, &str, kndo_model::Span)> = HashSet::new();
    for f in &graph.files {
        for (imp, res) in f.ir.imports.iter().zip(&f.import_resolutions) {
            // Skip synthetic zero-span helper imports (not written in source).
            if imp.span.start == imp.span.end {
                continue;
            }
            if matches!(res, ImportResolution::Unresolved)
                && seen.insert((f.id, imp.specifier.as_str(), imp.span))
            {
                out.push(Finding::new(
                    Check::UnresolvedImport,
                    Severity::Error,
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
pub fn version_skew(graph: &CodeGraph) -> Vec<Finding> {
    let mut by_pkg: BTreeMap<SmolStr, BTreeMap<SmolStr, Vec<SmolStr>>> = BTreeMap::new();
    for (u_idx, unit) in graph.units.iter().enumerate() {
        if has_colocated_primary_unit(graph, u_idx, unit) {
            continue;
        }
        for dep in &unit.dependencies {
            if dep.is_workspace_local {
                continue;
            }
            if let Some(ver) = &dep.version {
                by_pkg
                    .entry(dep.name.clone())
                    .or_default()
                    .entry(ver.clone())
                    .or_default()
                    .push(unit.name.clone());
            }
        }
    }

    let mut out = Vec::new();
    for (pkg, versions) in by_pkg {
        if versions.len() > 1 {
            let summary: Vec<String> = versions
                .iter()
                .map(|(v, us)| format!("{v} ({})", us.join(", ")))
                .collect();
            out.push(Finding::new(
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
            ));
        }
    }
    out
}

/// Exported functions/methods whose declared return or parameter type is a non-exported
/// type declared in the same file.
pub fn private_type_leak(graph: &CodeGraph, liveness: &Liveness) -> Vec<Finding> {
    let mut out = Vec::new();
    for f in &graph.files {
        let in_test_unit = f.unit.is_some_and(|u| {
            matches!(
                graph.units[u.index()].kind,
                UnitKind::Test | UnitKind::Bench
            )
        });
        if f.ir.is_test_file
            || liveness.is_test_mounted_file(f.id)
            || in_test_unit
            || f.ir.is_generated
        {
            continue;
        }
        let private_types: HashSet<&str> =
            f.ir.symbols
                .iter()
                .filter(|s| s.kind.is_type_like() && s.visibility < Visibility::Exported)
                .map(|s| s.name.as_str())
                .collect();
        if private_types.is_empty() {
            continue;
        }
        for (i, sym) in f.ir.symbols.iter().enumerate() {
            let sid = SymbolId::new(f.id, DeclIdx(i as u32));
            if sym.visibility != Visibility::Exported
                || !sym.kind.is_callable()
                || liveness.is_test_root(sid)
                || graph
                    .symbol_owner(sid)
                    .is_some_and(|o| liveness.is_test_root(o))
            {
                continue;
            }
            let mut leaked: Vec<&str> = Vec::new();
            if let Some(rt) = &sym.return_type
                && rt.qualifier.is_none()
                && private_types.contains(rt.name.as_str())
            {
                leaked.push(rt.name.as_str());
            }
            for p in &sym.params {
                if let Some(pt) = &p.ty
                    && pt.qualifier.is_none()
                    && private_types.contains(pt.name.as_str())
                {
                    leaked.push(pt.name.as_str());
                }
            }
            if !leaked.is_empty() {
                leaked.sort();
                leaked.dedup();
                out.push(Finding::new(
                    Check::PrivateTypeLeak,
                    Severity::Warning,
                    Confidence::Certain,
                    Subject::Symbol {
                        path: f.path.clone(),
                        owner: None,
                        name: sym.name.clone(),
                        nth: 0,
                    },
                    Some(f.line_span(sym.span)),
                    format!(
                        "exported {} `{}` exposes non-exported type(s): {}",
                        sym.kind.as_str(),
                        sym.name,
                        leaked.join(", ")
                    ),
                ));
            }
        }
    }
    out
}

/// Structurally identical callable bodies (alpha-normalized Type-1 + Type-2 clones).
pub fn duplicate(graph: &CodeGraph) -> Vec<Finding> {
    let mut groups: BTreeMap<(&str, u64), Vec<SymbolId>> = BTreeMap::new();
    for f in &graph.files {
        if f.ir.is_test_file || f.ir.is_generated {
            continue;
        }
        for (i, sym) in f.ir.symbols.iter().enumerate() {
            if sym.kind.is_callable()
                && let Some(fp) = sym.body_fingerprint
            {
                groups
                    .entry((f.ir.language.as_str(), fp))
                    .or_default()
                    .push(SymbolId::new(f.id, DeclIdx(i as u32)));
            }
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

        for &dup in &members[1..] {
            let df = graph.file(dup.file);
            let ds = graph.symbol(dup);
            let owner = graph
                .symbol_owner(dup)
                .map(|oid| graph.symbol(oid).name.clone());
            out.push(Finding::new(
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
            ));
        }
    }
    out
}

fn collect_unit_external_imports(
    graph: &CodeGraph,
    include_synthetic: bool,
) -> HashMap<usize, BTreeSet<SmolStr>> {
    let mut map: HashMap<usize, BTreeSet<SmolStr>> = HashMap::new();
    for f in &graph.files {
        let Some(uid) = f.unit else {
            continue;
        };
        let entry = map.entry(uid.index()).or_default();
        for (imp, res) in f.ir.imports.iter().zip(&f.import_resolutions) {
            if !include_synthetic && imp.span.start == imp.span.end {
                continue;
            }
            if let ImportResolution::ExternalPackage(pkg) = res {
                entry.insert(pkg.clone());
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
                    .any(|d| d.matches_import(pkg, unit.subpackage_separator))
            {
                entry.insert(SmolStr::new(pkg));
            }
        }
    }
    map
}
