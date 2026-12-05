//! The code the `unused` check reports, computed once per run and read by
//! every check that weighs references or imports: `unused`, `test-only`,
//! `internal-only`, `unused-dependency` and `undeclared-dependency`.
//!
//! A reference is evidence of use only when the code it sits in is not itself
//! unused. The unused symbols are therefore a greatest fixed point: start from
//! every symbol the liveness flood left unreached in a live file (not exempt,
//! not a witness, not a constructor) and drop a symbol once code outside the
//! set refers to it, through a resolved edge or an ambiguous reference that can
//! target it, until nothing changes. A dead chain or a dead cycle comes out of
//! one analysis instead of one layer per `kndo fix` round. A parse-error span
//! has no known enclosing symbol, so it stays evidence.
//!
//! Code nested in an unused symbol, such as the constructor of an unused class
//! or a function declared in an unused function (see `kndo_graph::Nesting`),
//! is removed with it, so it is unused code too, unless it is used: then so is
//! the code it is nested in, which cannot go without it, and so is what they
//! refer to. A member declared outside its type's body, as in a Rust `impl`
//! block, cannot outlive the type either, so a used one keeps the type. A
//! symbol a liveness rule exempts from findings is not use by itself: nested in
//! unused code, it goes with that code. A symbol the user keeps with
//! `kndo-ignore` or a pack exemption is not unused code: it stays in the source,
//! so what it refers to and the code it is nested in stay used. Its own finding
//! is still produced so the runner counts it as suppressed. An unused file the
//! user keeps is not unused code either.
//!
//! An unused file is deleted whole, which breaks every import of it that
//! stays. Its finding depends on the unused code its imports sit in; an import
//! in used code stays, so the finding names the file that imports it instead.
//! Removing an unused symbol likewise breaks every import that names it, so
//! its finding depends on the unused code such an import sits in.
//!
//! A finding that holds only because the code using its subject is unused
//! lists those `unused` findings in `depends_on`, names them in its message,
//! and is never more confident than they are.

use crate::checks::incomplete_scopes;
use crate::liveness::Liveness;
use crate::packs::OverrideSet;
use crate::runner::is_suppressed;
use kndo_graph::CodeGraph;
use kndo_model::{
    Check, Confidence, DeclIdx, FileId, Finding, ImportResolution, RulePack, Severity, Span,
    Subject, SymbolId, SymbolKind,
};
use smol_str::SmolStr;
use std::collections::{HashMap, HashSet, VecDeque};

/// Unused files and symbols with their `unused` findings.
#[derive(Debug, Clone, Default)]
pub struct UnusedCode {
    /// Every `unused` finding, kept ones included, in file and declaration order.
    findings: Vec<Finding>,
    /// Index into `findings` of each unused file the user does not keep.
    files: HashMap<FileId, usize>,
    /// Index into `findings` of each unused symbol the user does not keep, and
    /// of the nearest such symbol for code nested in one.
    symbols: HashMap<SymbolId, usize>,
    /// The files the liveness flood reached.
    live_files: usize,
}

impl UnusedCode {
    /// Every `unused` finding, including the ones the runner then suppresses.
    pub fn findings(&self) -> &[Finding] {
        &self.findings
    }

    /// The files the liveness flood reached. With none, any reference counts
    /// as use, so only code nothing refers to is unused.
    pub fn live_files(&self) -> usize {
        self.live_files
    }

    /// The `unused` finding that removes the code at `symbol` in `file` (`None`
    /// for top-level code): the file's when the file is unused, else the
    /// symbol's or the one of the unused symbol it is nested in. `None` when
    /// that code is used or kept.
    pub fn finding_for(&self, file: FileId, symbol: Option<SymbolId>) -> Option<&Finding> {
        let index = match self.files.get(&file) {
            Some(index) => Some(index),
            None => symbol.and_then(|s| self.symbols.get(&s)),
        };
        index.and_then(|&i| self.findings.get(i))
    }

    /// The `unused` finding that removes the code at `span` in `file`, as
    /// [`Self::finding_for`] gives it for the innermost symbol around `span`.
    pub fn finding_at(&self, graph: &CodeGraph, file: FileId, span: Span) -> Option<&Finding> {
        if self.symbols.is_empty() {
            return self.finding_for(file, None);
        }
        self.finding_for(file, graph.innermost_symbol(file, span))
    }

    /// Whether used code has an ambiguous reference that can target `sid`, as
    /// [`Liveness::is_ambiguous_symbol`] scopes it. The findings of the unused
    /// code with such a reference go into `dependencies`.
    pub fn is_ambiguous_symbol<'a>(
        &'a self,
        graph: &CodeGraph,
        liveness: &Liveness,
        sid: SymbolId,
        cross_file_only: bool,
        prod_only: bool,
        dependencies: &mut Vec<&'a Finding>,
    ) -> bool {
        liveness.any_ambiguous_site(graph, sid, cross_file_only, prod_only, |file, enclosing| {
            match self.finding_for(file, enclosing) {
                Some(finding) => {
                    dependencies.push(finding);
                    false
                }
                None => true,
            }
        })
    }
}

/// Names the unused code in `dependencies` for a message: "`a`, `b`, `c` and
/// 2 more, which are unused".
pub(crate) fn unused_names(dependencies: &[&Finding]) -> String {
    dependency_names(dependencies, "unused")
}

/// Names the code in `dependencies` for a message, with what it is: "`a`,
/// `b`, `c` and 2 more, which are internal-only".
pub fn dependency_names(dependencies: &[&Finding], what: &str) -> String {
    let mut subjects: Vec<&Subject> = dependencies.iter().map(|f| &f.subject).collect();
    subjects.sort();
    let (list, count) = name_list(subjects.into_iter().map(short_name).collect());
    let verb = if count == 1 { "is" } else { "are" };
    format!("{list}, which {verb} {what}")
}

/// `names` for a message, in order and without repeats: "`a`, `b`, `c` and
/// 2 more". Also how many names there are.
fn name_list(mut names: Vec<String>) -> (String, usize) {
    const NAMED: usize = 3;
    let mut seen = HashSet::new();
    names.retain(|n| seen.insert(n.clone()));
    let shown: Vec<String> = names.iter().take(NAMED).map(|n| format!("`{n}`")).collect();
    let list = match (shown.split_last(), names.len().saturating_sub(NAMED)) {
        (None, _) => String::new(),
        (Some((only, [])), _) => only.clone(),
        (Some((last, rest)), 0) => format!("{} and {last}", rest.join(", ")),
        (Some(_), more) => format!("{} and {more} more", shown.join(", ")),
    };
    (list, names.len())
}

fn short_name(subject: &Subject) -> String {
    match subject {
        Subject::Symbol {
            owner: Some(owner),
            name,
            ..
        } => format!("{owner}.{name}"),
        Subject::Symbol { name, .. } => name.to_string(),
        other => other.render(),
    }
}

/// One finding the `unused` check may produce: a whole file (`symbol` is
/// `None`) or a symbol the flood left unreached.
struct Candidate {
    file: FileId,
    symbol: Option<SymbolId>,
    finding: Finding,
    kept: bool,
}

/// The code a candidate is referred to from, gathered before the fixed point.
#[derive(Default)]
struct UsedBy {
    /// Symbols that refer to it and are unused code when the search starts.
    symbols: Vec<SymbolId>,
    /// Files the flood never reached that refer to it.
    dead_files: Vec<FileId>,
}

/// Computes the unused files and symbols of `graph` and their findings.
pub fn compute_unused_code(
    graph: &CodeGraph,
    liveness: &Liveness,
    packs: &[RulePack],
) -> UnusedCode {
    let overrides = OverrideSet::from_packs(packs);
    // A pack that disables `unused` keeps every finding of it, so nothing is
    // unused code and every reference counts, as before this rule.
    let keeps_all = overrides.is_check_disabled(Check::Unused);
    let is_kept =
        |f: &Finding| keeps_all || is_suppressed(graph, f) || overrides.is_exempt(graph, f);
    let live_files = graph
        .files
        .iter()
        .filter(|f| liveness.is_file_alive(f.id))
        .count();
    let has_any_live_file = live_files > 0;
    let candidates = collect_candidates(graph, liveness, packs, has_any_live_file, &is_kept);

    let candidate_of: HashMap<SymbolId, usize> = candidates
        .iter()
        .enumerate()
        .filter_map(|(i, c)| c.symbol.map(|s| (s, i)))
        .collect();
    let file_candidate_of: HashMap<FileId, usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| c.symbol.is_none() && !c.kept)
        .map(|(i, c)| (c.file, i))
        .collect();
    // Out of the unused set, code the flood reached or a candidate is used
    // code, whose references count. Other code, such as an exempt symbol, is
    // used or unused with the code it is nested in.
    let is_alive_or_candidate =
        |sid: SymbolId| liveness.is_symbol_alive(sid) || candidate_of.contains_key(&sid);
    let mut unused: HashSet<SymbolId> = candidates
        .iter()
        .filter(|c| !c.kept)
        .filter_map(|c| c.symbol)
        .collect();

    // What refers to each candidate, against the starting set. A candidate
    // that used code refers to drops out of the set right away.
    let mut used_by: HashMap<SymbolId, UsedBy> = HashMap::new();
    let mut uses: HashMap<SymbolId, Vec<SymbolId>> = HashMap::new();
    let mut queue: VecDeque<SymbolId> = VecDeque::new();
    // Without a live file the flood anchors nothing, so every symbol would be
    // unused code; there any reference counts as use, as before this rule.
    // Code nested in a symbol is no reference to it and keeps it only when
    // used, with or without a live file.
    let unused_from = |from: Option<SymbolId>| {
        from.filter(|&s| {
            has_any_live_file && nearest_unused(graph, s, &unused, &is_alive_or_candidate).is_some()
        })
    };
    for candidate in &candidates {
        let Some(sid) = candidate.symbol else {
            continue;
        };
        let mut found = UsedBy::default();
        let mut has_live_use = false;
        for e in graph.incoming_for(sid) {
            // A file the flood never reached refers to it from unused code,
            // unless the user keeps that file.
            if file_candidate_of.contains_key(&e.from_file) {
                found.dead_files.push(e.from_file);
                continue;
            }
            match unused_from(e.from_symbol) {
                Some(from) => found.symbols.push(from),
                None => {
                    has_live_use = true;
                    break;
                }
            }
        }
        if !has_live_use {
            has_live_use = liveness.any_ambiguous_site(graph, sid, false, false, |_, enclosing| {
                match unused_from(enclosing) {
                    Some(from) => {
                        found.symbols.push(from);
                        false
                    }
                    None => true,
                }
            });
        }
        // Code that cannot outlive the candidate: what is nested in it and
        // its members declared outside its body. Used, it keeps the
        // candidate; unused, it releases the candidate when it is used,
        // without being what the candidate's finding depends on. Code nested
        // in an unused member is that member's to weigh.
        let outside_body = graph
            .type_members
            .get(&sid)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&member| {
                graph.symbol(member).owner_type.is_some()
                    && (!has_any_live_file || liveness.is_file_alive(member.file))
            });
        let mut members: Vec<SymbolId> = Vec::new();
        let mut inside: Vec<SymbolId> = outside_body.chain(graph.nested_symbols(sid)).collect();
        while let Some(member) = inside.pop() {
            if has_live_use {
                break;
            }
            match nearest_unused(graph, member, &unused, &is_alive_or_candidate) {
                Some(from) if from == member => members.push(from),
                Some(_) => inside.extend(graph.nested_symbols(member)),
                None => has_live_use = true,
            }
        }
        if has_live_use {
            if !candidate.kept {
                queue.push_back(sid);
            }
            continue;
        }
        if !candidate.kept {
            for &from in found.symbols.iter().chain(&members) {
                uses.entry(from).or_default().push(sid);
            }
        }
        used_by.insert(sid, found);
    }
    for sid in &queue {
        unused.remove(sid);
    }

    // Greatest fixed point. A symbol out of the set is used code, and so is
    // what it and the code nested in it refer to: `uses` holds those
    // references under the unused symbol they sit in.
    while let Some(dropped) = queue.pop_front() {
        for &target in uses.get(&dropped).into_iter().flatten() {
            if unused.remove(&target) {
                queue.push_back(target);
            }
        }
    }

    // The candidate whose finding removes the code at `span` in `file`.
    let unused_at = |file: FileId, span: Span| match file_candidate_of.get(&file) {
        Some(&index) => Some(index),
        None => graph
            .innermost_symbol(file, span)
            .and_then(|s| nearest_unused(graph, s, &unused, &is_alive_or_candidate))
            .and_then(|s| candidate_of.get(&s).copied()),
    };

    // `None` for a candidate that is not reported, else the candidates its
    // finding depends on.
    let mut dependencies: Vec<Option<Vec<usize>>> = Vec::with_capacity(candidates.len());
    // For an unused file, the used files that import it.
    let mut used_importers: HashMap<usize, Vec<FileId>> = HashMap::new();
    for (index, candidate) in candidates.iter().enumerate() {
        let Some(sid) = candidate.symbol else {
            // Deleting the file breaks every import of it that stays: one in
            // unused code goes with that code, one in used code keeps the file.
            let mut depends_on: Vec<usize> = Vec::new();
            let mut used: Vec<FileId> = Vec::new();
            for &importer in graph
                .file_imported_by
                .get(candidate.file.index())
                .into_iter()
                .flatten()
            {
                let g = graph.file(importer);
                for (import, resolution) in g.ir.imports.iter().zip(&g.import_resolutions) {
                    if !matches!(resolution, ImportResolution::Files(targets) if targets.contains(&candidate.file))
                    {
                        continue;
                    }
                    match unused_at(importer, import.span) {
                        Some(on) => depends_on.push(on),
                        None => used.push(importer),
                    }
                }
            }
            depends_on.sort_unstable();
            depends_on.dedup();
            used.dedup();
            if !used.is_empty() {
                used_importers.insert(index, used);
            }
            dependencies.push(Some(depends_on));
            continue;
        };
        let reported = unused.contains(&sid) || candidate.kept;
        let Some(found) = used_by.get(&sid).filter(|_| reported) else {
            dependencies.push(None);
            continue;
        };
        let mut depends_on: Vec<usize> = Vec::new();
        let mut has_live_use = false;
        for &from in &found.symbols {
            match nearest_unused(graph, from, &unused, &is_alive_or_candidate) {
                Some(nearest) if nearest == sid => {}
                Some(nearest) => depends_on.extend(candidate_of.get(&nearest).copied()),
                None => has_live_use = true,
            }
        }
        if has_live_use {
            dependencies.push(None);
            continue;
        }
        depends_on.extend(
            found
                .dead_files
                .iter()
                .filter_map(|f| file_candidate_of.get(f).copied()),
        );
        // Removing the symbol breaks every import that names it: one in
        // unused code goes with that code, one in used code keeps the fix
        // back (see `kndo::fix::used_importers`).
        depends_on.extend(
            graph
                .imports_naming(sid)
                .into_iter()
                .filter_map(|(file, import)| unused_at(file, import.span))
                .filter(|&on| on != index),
        );
        depends_on.sort_unstable();
        depends_on.dedup();
        dependencies.push(Some(depends_on));
    }

    let candidates = propagate_confidence(candidates, &dependencies);
    let mut out = build_unused_code(
        graph,
        &candidates,
        &dependencies,
        &used_importers,
        &unused,
        &is_alive_or_candidate,
    );
    out.live_files = live_files;
    out
}

/// The nearest unused symbol `sid` is or is nested in, stopping at used code:
/// a symbol out of `unused` that the flood reached or that is a candidate.
/// `None` for code in a file the flood never reached, which the caller weighs.
fn nearest_unused(
    graph: &CodeGraph,
    sid: SymbolId,
    unused: &HashSet<SymbolId>,
    is_alive_or_candidate: &impl Fn(SymbolId) -> bool,
) -> Option<SymbolId> {
    let mut current = sid;
    // Nesting has no cycle, so the chain ends; the bound guards against one.
    for _ in 0..=graph.file(sid.file).ir.symbols.len() {
        if unused.contains(&current) {
            return Some(current);
        }
        if is_alive_or_candidate(current) {
            return None;
        }
        current = graph.enclosing_symbol(current)?;
    }
    None
}

/// The `unused` finding the check could produce for each file and symbol, in
/// file and declaration order, before any reference is weighed.
fn collect_candidates(
    graph: &CodeGraph,
    liveness: &Liveness,
    packs: &[RulePack],
    has_any_live_file: bool,
    is_kept: &impl Fn(&Finding) -> bool,
) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    let (file_incomplete, unit_incomplete) = incomplete_scopes(graph, packs);
    let live_namespaces: HashSet<&[SmolStr]> = graph
        .files
        .iter()
        .filter(|f| liveness.is_file_alive(f.id) && !f.ir.namespace.is_empty())
        .map(|f| f.ir.namespace.as_slice())
        .collect();

    for f in &graph.files {
        // Generated or binary-skipped files belong to their generator, not dead-code analysis.
        if f.ir.role.is_generated() {
            continue;
        }
        let incomplete = file_incomplete.get(f.id.index()) == Some(&true)
            || f.unit
                .is_some_and(|u| unit_incomplete.get(u.index()) == Some(&true));
        let confidence = if incomplete {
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
            let finding = Finding::new(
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
            );
            candidates.push(Candidate {
                file: f.id,
                symbol: None,
                kept: is_kept(&finding),
                finding,
            });
            // Don't flood with per-symbol findings inside an already-unused file.
            continue;
        }

        // 2. Per-symbol candidates.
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

            // Constructors go with their owner type rather than on their own.
            if liveness.is_symbol_alive(sid)
                || liveness.is_exempt(sid)
                || liveness.is_witness(sid)
                || sym.kind == SymbolKind::Constructor
            {
                continue;
            }
            let finding = Finding::new(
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
            );
            candidates.push(Candidate {
                file: f.id,
                symbol: Some(sid),
                kept: is_kept(&finding),
                finding,
            });
        }
    }
    candidates
}

/// Lowers each candidate's confidence to that of the least confident candidate
/// it depends on, through chains and cycles.
fn propagate_confidence(
    mut candidates: Vec<Candidate>,
    dependencies: &[Option<Vec<usize>>],
) -> Vec<Candidate> {
    let mut dependents: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, on) in dependencies.iter().enumerate() {
        for &d in on.iter().flatten() {
            dependents.entry(d).or_default().push(i);
        }
    }
    let mut queue: VecDeque<usize> = dependents.keys().copied().collect();
    while let Some(d) = queue.pop_front() {
        let Some(confidence) = candidates.get(d).map(|c| c.finding.confidence) else {
            continue;
        };
        for &i in dependents.get(&d).into_iter().flatten() {
            if let Some(candidate) = candidates.get_mut(i)
                && candidate.finding.confidence < confidence
            {
                candidate.finding.confidence = confidence;
                queue.push_back(i);
            }
        }
    }
    candidates
}

/// The findings of the reported candidates, and where each unused file and
/// symbol, and the code nested in one, finds its finding.
fn build_unused_code(
    graph: &CodeGraph,
    candidates: &[Candidate],
    dependencies: &[Option<Vec<usize>>],
    used_importers: &HashMap<usize, Vec<FileId>>,
    unused: &HashSet<SymbolId>,
    is_alive_or_candidate: &impl Fn(SymbolId) -> bool,
) -> UnusedCode {
    let mut out = UnusedCode::default();
    for (index, (candidate, on)) in candidates.iter().zip(dependencies).enumerate() {
        let Some(on) = on else {
            continue;
        };
        let mut finding = candidate.finding.clone();
        let on: Vec<&Finding> = on
            .iter()
            .filter_map(|&d| candidates.get(d))
            .map(|c| &c.finding)
            .collect();
        let path = &graph.file(candidate.file).path;
        match (candidate.symbol, used_importers.get(&index)) {
            (None, Some(importers)) => {
                let mut paths: Vec<String> = importers
                    .iter()
                    .map(|&f| graph.file(f).path.to_string())
                    .collect();
                paths.sort();
                let (list, count) = name_list(paths);
                let verb = if count == 1 { "uses" } else { "use" };
                finding.message =
                    format!("file `{path}` is imported by {list}, which {verb} nothing from it");
            }
            (None, None) if !on.is_empty() => {
                finding.message =
                    format!("file `{path}` is only imported by {}", unused_names(&on));
            }
            (Some(sid), _) if !on.is_empty() => {
                let sym = graph.symbol(sid);
                finding.message = format!(
                    "{} `{}` is only used by {}",
                    sym.kind.as_str(),
                    sym.name,
                    unused_names(&on)
                );
            }
            _ => {}
        }
        finding.depend_on(on);
        let index = out.findings.len();
        out.findings.push(finding);
        match candidate.symbol {
            None if !candidate.kept => {
                out.files.insert(candidate.file, index);
            }
            Some(sid) if unused.contains(&sid) => {
                out.symbols.insert(sid, index);
                let mut stack: Vec<SymbolId> = graph.nested_symbols(sid).collect();
                while let Some(member) = stack.pop() {
                    if unused.contains(&member) || is_alive_or_candidate(member) {
                        continue;
                    }
                    out.symbols.insert(member, index);
                    stack.extend(graph.nested_symbols(member));
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::liveness::compute_liveness;
    use kndo_graph::{GraphFile, Nesting, ResolvedEdge};
    use kndo_model::{
        AmbiguityReason, FileIR, FileRole, FindingId, Import, ImportShape, ImportTiming,
        LanguageSemantics, LivenessRule, ProjectPath, Receiver, RefIdx, RefKind, Reference,
        Resolution, RuleEffect, RuleTrigger, Suppression, Symbol, TypeExpr, UnreadSpan, Visibility,
        VisibilityModel,
    };
    use std::collections::BTreeMap;

    /// A project whose launched files are its roots. Each symbol takes one
    /// line of its own, ten bytes a line.
    struct Fixture {
        graph: CodeGraph,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                graph: CodeGraph {
                    files: Vec::new(),
                    path_to_file: BTreeMap::new(),
                    project_files: Vec::new(),
                    units: Vec::new(),
                    manifest_incomplete: Vec::new(),
                    launched_files: Vec::new(),
                    outgoing_refs: HashMap::new(),
                    incoming_refs: HashMap::new(),
                    file_imports: Vec::new(),
                    file_imported_by: Vec::new(),
                    type_members: HashMap::new(),
                    resolved_owner: HashMap::new(),
                    supertypes: HashMap::new(),
                    subtypes: HashMap::new(),
                    external_supertypes: HashMap::new(),
                    language_rules: Vec::new(),
                    nesting: Nesting::default(),
                    stats: Default::default(),
                    cache_stats: Default::default(),
                },
            }
        }

        fn file(&mut self, path: &str, launched: bool) -> FileId {
            let id = FileId(self.graph.files.len() as u32);
            let path = ProjectPath::new(path);
            self.graph.files.push(GraphFile {
                id,
                path: path.clone(),
                unit: None,
                ir: FileIR::empty("lang_a"),
                import_resolutions: Vec::new(),
                ref_resolutions: Vec::new(),
                semantics: LanguageSemantics::default(),
                line_starts: (0..400).map(|line| line * 10).collect(),
            });
            self.graph.path_to_file.insert(path.clone(), id);
            self.graph.project_files.push(path);
            self.graph.file_imports.push(Vec::new());
            self.graph.file_imported_by.push(Vec::new());
            if launched {
                self.graph.launched_files.push(id);
            }
            id
        }

        fn symbol(
            &mut self,
            file: FileId,
            name: &str,
            kind: SymbolKind,
            owner: Option<SymbolId>,
        ) -> SymbolId {
            let ir = &mut self.graph.files[file.index()].ir;
            let index = ir.symbols.len() as u32;
            let span = Span::new(index * 10, index * 10 + 5);
            ir.symbols.push(Symbol {
                name: SmolStr::new(name),
                kind,
                visibility: Visibility::File,
                owner: owner.map(|o| o.index),
                owner_type: None,
                exported_as: None,
                additional_exports: Vec::new(),
                span,
                name_span: span,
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
            });
            let sid = SymbolId::new(file, DeclIdx(index));
            if let Some(owner) = owner {
                self.graph.type_members.entry(owner).or_default().push(sid);
            }
            self.graph.nesting = Nesting::new(&self.graph.files);
            sid
        }

        fn function(&mut self, file: FileId, name: &str) -> SymbolId {
            self.symbol(file, name, SymbolKind::Function, None)
        }

        /// A root the flood starts from.
        fn root(&mut self, file: FileId, name: &str) -> SymbolId {
            let sid = self.function(file, name);
            self.graph.files[file.index()].ir.symbols[sid.index.index()].visibility =
                Visibility::Exported;
            sid
        }

        fn reference(
            &mut self,
            file: FileId,
            from: Option<SymbolId>,
            name: &str,
            receiver: Receiver,
            resolution: Resolution,
        ) -> RefIdx {
            let f = &mut self.graph.files[file.index()];
            let index = RefIdx(f.ir.references.len() as u32);
            f.ir.references.push(Reference {
                name: SmolStr::new(name),
                kind: RefKind::Call,
                enclosing: from.map(|s| s.index),
                receiver,
                arity: None,
                local_target: None,
                via_import: None,
                span: Span::new(1, 2),
            });
            f.ref_resolutions.push(resolution);
            index
        }

        fn refer(&mut self, file: FileId, from: Option<SymbolId>, to: SymbolId) {
            let name = self.graph.symbol(to).name.clone();
            let ref_index = self.reference(file, from, &name, Receiver::None, Resolution::one(to));
            let edge = ResolvedEdge {
                from_file: file,
                from_symbol: from,
                ref_index,
                to_symbol: to,
                span: Span::new(1, 2),
            };
            if let Some(from) = from {
                self.graph
                    .outgoing_refs
                    .entry(from)
                    .or_default()
                    .push(edge.clone());
            }
            self.graph.incoming_refs.entry(to).or_default().push(edge);
        }

        fn refer_ambiguously(
            &mut self,
            file: FileId,
            from: Option<SymbolId>,
            name: &str,
            receiver: Receiver,
        ) {
            let resolution = Resolution::Ambiguous {
                reason: AmbiguityReason::UntypedReceiver,
                candidates: Default::default(),
            };
            self.reference(file, from, name, receiver, resolution);
        }

        /// An import at `span` in `from` of the file `to`.
        fn import(&mut self, from: FileId, span: Span, to: FileId) {
            let f = &mut self.graph.files[from.index()];
            f.ir.imports.push(Import {
                specifier: SmolStr::new("other"),
                shape: ImportShape::Bindings(Vec::new()),
                timing: ImportTiming::Load,
                span,
            });
            f.import_resolutions
                .push(ImportResolution::Files(std::iter::once(to).collect()));
            self.graph.file_imports[from.index()].push((to, ImportTiming::Load));
            self.graph.file_imported_by[to.index()].push(from);
        }

        fn keep(&mut self, sid: SymbolId) {
            let line = self
                .graph
                .file(sid.file)
                .line_of(self.graph.symbol(sid).span.start);
            self.graph.files[sid.file.index()]
                .ir
                .suppressions
                .push(Suppression {
                    category: SmolStr::new("unused"),
                    line,
                    span: Span::new(0, 0),
                });
        }

        fn unused(&self) -> UnusedCode {
            compute_unused_code(&self.graph, &compute_liveness(&self.graph, &[]), &[])
        }
    }

    fn finding<'a>(unused: &'a UnusedCode, name: &str) -> Option<&'a Finding> {
        unused
            .findings()
            .iter()
            .find(|f| matches!(&f.subject, Subject::Symbol { name: n, .. } if n == name))
    }

    fn reported(unused: &UnusedCode) -> Vec<String> {
        let mut names: Vec<String> = unused
            .findings()
            .iter()
            .map(|f| f.subject.render())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_chain_of_unused_functions_is_reported_in_one_analysis() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let a = fx.function(main, "a");
        let b = fx.function(main, "b");
        let c = fx.function(main, "c");
        fx.refer(main, Some(a), b);
        fx.refer(main, Some(b), c);

        let unused = fx.unused();

        assert_eq!(
            reported(&unused),
            ["src/main.x#a", "src/main.x#b", "src/main.x#c"]
        );
        let a = finding(&unused, "a").unwrap();
        let b = finding(&unused, "b").unwrap();
        let c = finding(&unused, "c").unwrap();
        assert!(a.depends_on.is_empty());
        assert_eq!(a.message, "function `a` is never used");
        assert_eq!(b.depends_on, std::slice::from_ref(&a.id));
        assert_eq!(c.depends_on, std::slice::from_ref(&b.id));
        assert_eq!(
            c.message,
            "function `c` is only used by `b`, which is unused"
        );
    }

    #[test]
    fn a_chain_that_used_code_refers_to_stays_used() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let a = fx.function(main, "a");
        let b = fx.function(main, "b");
        let c = fx.function(main, "c");
        fx.refer(main, Some(a), b);
        fx.refer(main, Some(b), c);
        // Top-level code the flood does not follow still uses `a`.
        fx.refer_ambiguously(main, None, "a", Receiver::None);

        assert!(fx.unused().findings().is_empty());
    }

    #[test]
    fn without_a_live_file_any_reference_is_use() {
        let mut fx = Fixture::new();
        let lib = fx.file("src/lib.x", false);
        let a = fx.function(lib, "a");
        let b = fx.function(lib, "b");
        fx.refer(lib, Some(a), b);

        assert_eq!(reported(&fx.unused()), ["src/lib.x#a"]);
    }

    #[test]
    fn without_a_live_file_an_unused_member_keeps_no_type() {
        let mut fx = Fixture::new();
        let lib = fx.file("src/lib.x", false);
        let obsolete = fx.symbol(lib, "Obsolete", SymbolKind::Type, None);
        fx.symbol(lib, "m", SymbolKind::Method, Some(obsolete));

        assert_eq!(
            reported(&fx.unused()),
            ["src/lib.x#Obsolete", "src/lib.x#Obsolete.m"]
        );
    }

    #[test]
    fn a_file_the_user_keeps_uses_what_it_refers_to() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let needed = fx.function(main, "needed");
        let plugin = fx.file("src/plugin.x", false);
        let caller = fx.function(plugin, "caller");
        fx.refer(plugin, Some(caller), needed);
        fx.graph.files[plugin.index()]
            .ir
            .suppressions
            .push(Suppression {
                category: SmolStr::new("unused"),
                line: 1,
                span: Span::new(0, 0),
            });

        let unused = fx.unused();

        assert_eq!(reported(&unused), ["src/plugin.x"]);
        assert!(unused.finding_for(plugin, None).is_none());
        assert!(unused.finding_for(main, Some(needed)).is_none());
    }

    #[test]
    fn a_dead_cycle_is_reported_with_each_side_depending_on_the_other() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let a = fx.function(main, "a");
        let b = fx.function(main, "b");
        fx.refer(main, Some(a), b);
        fx.refer(main, Some(b), a);

        let unused = fx.unused();

        let a = finding(&unused, "a").unwrap();
        let b = finding(&unused, "b").unwrap();
        assert_eq!(a.depends_on, std::slice::from_ref(&b.id));
        assert_eq!(b.depends_on, std::slice::from_ref(&a.id));
    }

    #[test]
    fn a_function_only_its_own_body_refers_to_is_never_used() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let recurse = fx.function(main, "recurse");
        fx.refer_ambiguously(main, Some(recurse), "recurse", Receiver::None);

        let unused = fx.unused();

        let recurse = finding(&unused, "recurse").unwrap();
        assert!(recurse.depends_on.is_empty());
        assert_eq!(recurse.message, "function `recurse` is never used");
    }

    #[test]
    fn a_kept_symbol_in_a_chain_keeps_what_it_refers_to() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let a = fx.function(main, "a");
        let kept = fx.function(main, "kept");
        let c = fx.function(main, "c");
        fx.refer(main, Some(a), kept);
        fx.refer(main, Some(kept), c);
        fx.keep(kept);

        let unused = fx.unused();

        assert_eq!(reported(&unused), ["src/main.x#a", "src/main.x#kept"]);
        let a = finding(&unused, "a").unwrap();
        assert_eq!(
            finding(&unused, "kept").unwrap().depends_on,
            std::slice::from_ref(&a.id)
        );
        assert!(unused.finding_for(main, Some(c)).is_none());
    }

    #[test]
    fn a_symbol_only_an_unused_file_refers_to_depends_on_that_file() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let helper = fx.function(main, "helper");
        let old = fx.file("src/old.x", false);
        let caller = fx.function(old, "caller");
        fx.refer(old, Some(caller), helper);

        let unused = fx.unused();

        let file = unused.finding_for(old, None).unwrap();
        assert_eq!(file.subject.render(), "src/old.x");
        let helper = finding(&unused, "helper").unwrap();
        assert_eq!(helper.depends_on, std::slice::from_ref(&file.id));
        assert_eq!(
            helper.message,
            "function `helper` is only used by `src/old.x`, which is unused"
        );
    }

    #[test]
    fn a_file_only_unused_code_imports_depends_on_it() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let fetched = fx.function(main, "fetched");
        let lazy = fx.file("src/lazy.x", false);
        let old = fx.file("src/old.x", false);
        let older = fx.file("src/older.x", false);
        // An import inside `fetched`.
        let inside = fx.graph.symbol(fetched).span.start + 1;
        fx.import(main, Span::new(inside, inside + 1), lazy);
        fx.import(old, Span::new(0, 1), older);

        let unused = fx.unused();

        let fetched = finding(&unused, "fetched").unwrap();
        let lazy = unused.finding_for(lazy, None).unwrap();
        assert_eq!(lazy.depends_on, std::slice::from_ref(&fetched.id));
        assert_eq!(
            lazy.message,
            "file `src/lazy.x` is only imported by `fetched`, which is unused"
        );
        let old = unused.finding_for(old, None).unwrap();
        let older = unused.finding_for(older, None).unwrap();
        assert_eq!(older.depends_on, std::slice::from_ref(&old.id));
        assert_eq!(
            older.message,
            "file `src/older.x` is only imported by `src/old.x`, which is unused"
        );
    }

    #[test]
    fn a_file_used_code_imports_names_the_importer() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let stale = fx.file("src/stale.x", false);
        let old = fx.file("src/old.x", false);
        fx.import(main, Span::new(100, 101), stale);
        fx.import(old, Span::new(0, 1), stale);

        let unused = fx.unused();

        let old = unused.finding_for(old, None).unwrap();
        let stale = unused.finding_for(stale, None).unwrap();
        assert_eq!(
            stale.message,
            "file `src/stale.x` is imported by `src/main.x`, which uses nothing from it"
        );
        assert_eq!(stale.depends_on, std::slice::from_ref(&old.id));
    }

    #[test]
    fn an_ambiguous_call_inside_an_unused_function_is_no_use() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let shape = fx.symbol(main, "Shape", SymbolKind::Type, None);
        let area = fx.symbol(main, "area", SymbolKind::Method, Some(shape));
        let caller = fx.function(main, "caller");
        fx.refer_ambiguously(main, Some(caller), "area", Receiver::Unknown);

        let unused = fx.unused();

        let caller = finding(&unused, "caller").unwrap();
        let area_finding = finding(&unused, "area").unwrap();
        assert_eq!(area_finding.depends_on, std::slice::from_ref(&caller.id));
        assert_eq!(
            unused.finding_for(main, Some(area)).map(|f| &f.id),
            Some(&area_finding.id)
        );
    }

    #[test]
    fn a_constructor_of_an_unused_type_goes_with_it() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let shape = fx.symbol(main, "Shape", SymbolKind::Type, None);
        let new = fx.symbol(main, "new", SymbolKind::Constructor, Some(shape));
        let helper = fx.function(main, "helper");
        fx.refer(main, Some(new), helper);

        let unused = fx.unused();

        let shape = finding(&unused, "Shape").unwrap();
        assert_eq!(
            finding(&unused, "helper").unwrap().depends_on,
            std::slice::from_ref(&shape.id)
        );
        assert_eq!(
            unused.finding_for(main, Some(new)).map(|f| &f.id),
            Some(&shape.id)
        );

        // Once the type is used, so is what its constructor refers to.
        fx.refer_ambiguously(main, None, "Shape", Receiver::None);
        assert!(fx.unused().findings().is_empty());
    }

    #[test]
    fn used_code_nested_in_a_symbol_keeps_it_and_what_it_refers_to() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let module = fx.symbol(main, "extra", SymbolKind::Module, None);
        let run = fx.symbol(main, "run", SymbolKind::Function, Some(module));
        let helper = fx.function(main, "helper");
        fx.refer(main, Some(run), helper);
        fx.refer_ambiguously(main, None, "run", Receiver::None);

        assert!(fx.unused().findings().is_empty());
    }

    #[test]
    fn a_used_member_declared_outside_its_type_keeps_the_type() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let events = fx.symbol(main, "Events", SymbolKind::Type, None);
        // A method of an `impl Events` block: declared outside the type's
        // body, it belongs to the type.
        let new = fx.symbol(main, "new", SymbolKind::Method, None);
        fx.graph.files[main.index()].ir.symbols[new.index.index()].owner_type =
            Some(TypeExpr::named("Events"));
        fx.graph.type_members.entry(events).or_default().push(new);
        fx.refer_ambiguously(main, None, "new", Receiver::Unknown);

        assert!(fx.unused().findings().is_empty());
    }

    #[test]
    fn a_kept_symbol_keeps_the_code_it_is_nested_in() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let module = fx.symbol(main, "extra", SymbolKind::Module, None);
        let run = fx.symbol(main, "run", SymbolKind::Function, Some(module));
        fx.keep(run);

        let unused = fx.unused();

        assert_eq!(reported(&unused), ["src/main.x#extra.run"]);
        assert!(unused.finding_for(main, Some(module)).is_none());
    }

    #[test]
    fn an_exempt_symbol_goes_with_the_code_it_is_nested_in() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let module = fx.symbol(main, "extra", SymbolKind::Module, None);
        let handler = fx.symbol(main, "handler", SymbolKind::Function, Some(module));
        let helper = fx.function(main, "helper");
        fx.refer(main, Some(handler), helper);
        fx.graph.language_rules.push(LivenessRule::new(
            "handlers",
            RuleTrigger::Name {
                pattern: SmolStr::new("handler"),
                roles: Vec::new(),
            },
            RuleEffect::Exempt,
        ));

        let unused = fx.unused();

        assert_eq!(reported(&unused), ["src/main.x#extra", "src/main.x#helper"]);
        let extra = finding(&unused, "extra").unwrap();
        assert_eq!(
            finding(&unused, "helper").unwrap().depends_on,
            std::slice::from_ref(&extra.id)
        );
        assert_eq!(
            unused.finding_for(main, Some(handler)).map(|f| &f.id),
            Some(&extra.id)
        );
    }

    #[test]
    fn a_probable_finding_makes_what_depends_on_it_probable() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let helper = fx.function(main, "helper");
        let partial = fx.file("src/partial.x", true);
        fx.root(partial, "start");
        // A span the parser could not read leaves this file's analysis incomplete.
        fx.graph.files[partial.index()].ir.unread.push(UnreadSpan {
            span: Span::new(0, 1),
            names: Vec::new(),
        });
        let a = fx.function(partial, "a");
        let b = fx.function(partial, "b");
        fx.refer(partial, Some(a), b);
        fx.refer(partial, Some(b), helper);

        let unused = fx.unused();

        assert_eq!(
            finding(&unused, "a").unwrap().confidence,
            Confidence::Probable
        );
        assert_eq!(
            finding(&unused, "helper").unwrap().confidence,
            Confidence::Probable
        );
    }

    #[test]
    fn test_only_counts_no_ambiguous_call_from_unused_code() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let helper = fx.function(main, "helper");
        let other = fx.function(main, "other");
        let caller = fx.function(main, "caller");
        fx.refer_ambiguously(main, Some(caller), "helper", Receiver::None);
        let tests = fx.file("tests/main.x", false);
        fx.graph.files[tests.index()].ir.role = FileRole::Test;
        let check = fx.root(tests, "check");
        fx.refer(tests, Some(check), helper);
        fx.refer(tests, Some(check), other);

        let liveness = compute_liveness(&fx.graph, &[]);
        let unused = compute_unused_code(&fx.graph, &liveness, &[]);
        let test_only = crate::checks::test_only(&fx.graph, &liveness, &unused, &[]);

        let caller = finding(&unused, "caller").unwrap();
        let messages: Vec<(&str, &[FindingId])> = test_only
            .iter()
            .map(|f| (f.message.as_str(), f.depends_on.as_slice()))
            .collect();
        assert_eq!(
            messages,
            [
                (
                    "function `helper` is only used by tests and by `caller`, which is unused",
                    std::slice::from_ref(&caller.id)
                ),
                ("function `other` is only used by tests", &[][..]),
            ]
        );
    }

    #[test]
    fn internal_only_counts_no_reference_from_unused_code_in_another_file() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        let start = fx.root(main, "main");
        let old = fx.function(main, "old");
        let lib = fx.file("src/lib.x", false);
        fx.graph.files[lib.index()].semantics.visibility_model = VisibilityModel::ExplicitExport;
        let api = fx.root(lib, "api");
        let helper = fx.root(lib, "helper");
        fx.refer(main, Some(start), api);
        fx.refer(lib, Some(api), helper);
        fx.refer(main, Some(old), helper);

        let liveness = compute_liveness(&fx.graph, &[]);
        let unused = compute_unused_code(&fx.graph, &liveness, &[]);
        let internal_only = crate::checks::internal_only(&fx.graph, &liveness, &unused, &[]);

        let old = finding(&unused, "old").unwrap();
        let messages: Vec<(&str, &[FindingId])> = internal_only
            .iter()
            .map(|f| (f.message.as_str(), f.depends_on.as_slice()))
            .collect();
        assert_eq!(
            messages,
            [(
                "function `helper` is exported but only used inside `src/lib.x` and by `old`, \
                 which is unused",
                std::slice::from_ref(&old.id)
            )]
        );
    }

    #[test]
    fn code_inside_an_unused_function_goes_with_its_finding() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        fx.function(main, "old");

        let unused = fx.unused();

        let old = finding(&unused, "old").unwrap();
        let at = |start, end| unused.finding_at(&fx.graph, main, Span::new(start, end));
        assert_eq!(at(11, 13).map(|f| &f.id), Some(&old.id));
        assert!(at(1, 2).is_none(), "inside used `main`");
        assert!(at(20, 21).is_none(), "top-level code");
    }

    #[test]
    fn dependencies_are_sorted_and_named_three_at_most() {
        let mut fx = Fixture::new();
        let main = fx.file("src/main.x", true);
        fx.root(main, "main");
        let helper = fx.function(main, "helper");
        for name in ["d", "b", "a", "c"] {
            let caller = fx.function(main, name);
            fx.refer(main, Some(caller), helper);
        }

        let first = fx.unused();
        let helper = finding(&first, "helper").unwrap();

        let mut ids: Vec<FindingId> = ["a", "b", "c", "d"]
            .iter()
            .map(|n| finding(&first, n).unwrap().id.clone())
            .collect();
        ids.sort();
        assert_eq!(helper.depends_on, ids);
        assert_eq!(
            helper.message,
            "function `helper` is only used by `a`, `b`, `c` and 1 more, which are unused"
        );
        assert_eq!(fx.unused().findings(), first.findings());
    }
}
