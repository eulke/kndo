//! Deterministic, syntax-verified autofix planner and applicator.
//!
//! Zero language coupling: delegates language-specific edits to `Language::propose_symbol_fix`
//! / `Language::propose_import_type_fix` and manifest edits to `ManifestReader::propose_remove_dep`,
//! then verifies every modified file with Tree-sitter's syntax guard before touching disk.
//!
//! A fix is planned and written only together with fixes that remove the code of every
//! finding its finding `depends_on`, so the fixes planned from one analysis are written in one
//! go, leave no finding that analysis did not name (`remaining_findings` says which stay), and
//! never remove what code that stays uses.

use crate::analyze::CheckOptions;
use crate::analyze::checks;
use crate::analyze::unused_code::dependency_names;
use crate::{
    CacheConfig, DiskSource, Kndo, KndoError, Workspace, filter_report_by_confidence,
    filter_report_by_paths,
};
use kndo_graph::GraphFile;
use kndo_model::{
    Check, Confidence, DeclIdx, FileId, FileOp, Finding, FindingId, Fix, FixOutcome, FixSafety,
    ImportResolution, ImportTiming, LineSpan, NoFix, ProjectPath, RefKind, Report, Resolution,
    SkipKind, SkippedFix, Span, Subject, Symbol, SymbolId, TextEdit, Visibility,
};
use kndo_syntax::{ImportFixRequest, Language, ManifestReader, SymbolFixRequest};
use smol_str::SmolStr;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static FIX_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// How a skip that another run of `kndo fix` writes ends its reason.
const RUN_AGAIN: &str = "run `kndo fix` again";

/// Configuration controlling deterministic autofix planning and execution.
pub struct FixOptions {
    pub check_options: CheckOptions,
    pub min_confidence: Confidence,
    /// Include `FixSafety::Unsafe` fixes (manifest dep removal, fields/variants, Go renames,
    /// private-type promotion). Defaults to `false` (Safe fixes only).
    pub include_unsafe: bool,
    /// Allow deleting completely unreachable files (`Check::Unused` on `Subject::File`).
    pub delete_files: bool,
    /// Restrict fixes to findings touching these project-relative paths (e.g. `--since <ref>`).
    pub only_paths: Option<HashSet<ProjectPath>>,
}

impl Default for FixOptions {
    fn default() -> Self {
        Self {
            check_options: CheckOptions::default(),
            min_confidence: Confidence::Possible,
            include_unsafe: false,
            delete_files: true,
            only_paths: None,
        }
    }
}

/// Plan all deterministic fixes eligible under `opts` without modifying any files.
pub fn plan_fixes(ws: &Workspace, opts: &FixOptions) -> Result<Vec<Fix>, KndoError> {
    plan_fixes_for_report(ws, &planned_report(ws, opts), opts)
}

/// The findings `opts` plans fixes for: the report at its confidence and
/// paths.
pub fn planned_report(ws: &Workspace, opts: &FixOptions) -> Report {
    let mut report = ws.check(clone_check_options(&opts.check_options));
    filter_report_by_confidence(&mut report, opts.min_confidence);
    if let Some(ref only_paths) = opts.only_paths {
        filter_report_by_paths(&mut report, only_paths);
    }
    report
}

/// Whether kndo may edit for `finding` at its confidence: it removes code or
/// narrows an export only when it is certain nothing else reaches it, so a
/// probable or possible `unused` or `internal-only` finding gets no fix
/// however it is planned.
fn certain_enough_to_edit(finding: &Finding) -> bool {
    !matches!(finding.check, Check::Unused | Check::InternalOnly)
        || finding.confidence == Confidence::Certain
}

/// What kndo plans for one report: the fixes [`FixOptions`] lets a run
/// write, the unsafe fixes it leaves out, and why each finding without a
/// fix has none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FixPlan {
    /// The fixes a run may write, in report order.
    pub fixes: Vec<Fix>,
    /// The unsafe fixes a run leaves out without `include_unsafe`.
    pub gated_unsafe: Vec<Fix>,
    /// Why kndo plans no fix, by finding, for each finding without one.
    pub no_fix: HashMap<FindingId, NoFix>,
}

impl FixPlan {
    /// Plans the fixes for `report` that `opts` allows, without modifying
    /// any files or analysing the project again. A fix is kept only with
    /// fixes that remove the code of every finding it depends on (see
    /// [`drop_fixes_missing_dependencies`]).
    pub fn new(ws: &Workspace, report: &Report, opts: &FixOptions) -> Result<Self, KndoError> {
        let mut source_cache: HashMap<ProjectPath, Vec<u8>> = HashMap::new();
        let all_files = ws.source.list_files().unwrap_or_default();
        let mut fixes = Vec::new();
        let mut no_fix = HashMap::new();
        for finding in &report.findings {
            let planned = plan_fix(
                ws,
                &report.findings,
                finding,
                opts,
                &all_files,
                &mut source_cache,
            );
            match planned {
                Ok(fix) => fixes.push(fix),
                Err(reason) => {
                    no_fix.insert(finding.id.clone(), reason);
                }
            }
        }
        for dropped in drop_fixes_missing_dependencies(ws, &report.findings, &mut fixes) {
            no_fix.insert(dropped.finding_id, NoFix::MissingDependency);
        }
        let (fixes, gated_unsafe) = fixes
            .into_iter()
            .partition(|fix| fix.safety == FixSafety::Safe || opts.include_unsafe);
        Ok(Self {
            fixes,
            gated_unsafe,
            no_fix,
        })
    }
}

/// Plan deterministic fixes eligible under `opts` for an already-computed `report`
/// without modifying any files or re-running `ws.check()`.
pub fn plan_fixes_for_report(
    ws: &Workspace,
    report: &Report,
    opts: &FixOptions,
) -> Result<Vec<Fix>, KndoError> {
    Ok(FixPlan::new(ws, report, opts)?.fixes)
}

/// The fix for `finding`, one of `findings`, or why kndo plans none.
fn plan_fix(
    ws: &Workspace,
    findings: &[Finding],
    finding: &Finding,
    opts: &FixOptions,
    all_files: &[ProjectPath],
    source_cache: &mut HashMap<ProjectPath, Vec<u8>>,
) -> Result<Fix, NoFix> {
    // The fixes of the findings that resolve it end it. A fix of its own
    // would change code for them to change again: promoting a type an
    // export leaks, when that export is the one to remove or narrow.
    if !finding.resolved_by.is_empty() {
        return Err(NoFix::Resolved);
    }
    // Code goes, or an export narrows, only when nothing else reaches it.
    let editable = || {
        if !certain_enough_to_edit(finding) {
            return Err(NoFix::Uncertain);
        }
        let importers = used_importers(ws, findings, finding);
        match importers.is_empty() {
            true => Ok(()),
            false => Err(NoFix::UsedImports { importers }),
        }
    };
    let proposed = match (finding.check, &finding.subject) {
        (Check::Unused, Subject::File { path }) => {
            if !opts.delete_files {
                return Err(NoFix::KeepsFiles);
            }
            editable()?;
            plan_delete_file(ws, finding, path)
        }
        (
            Check::Unused,
            Subject::Symbol {
                path,
                owner,
                name,
                nth,
            },
        ) => {
            editable()?;
            plan_symbol_fix(
                ws,
                finding,
                path,
                owner.as_deref(),
                name.as_str(),
                *nth,
                None,
                source_cache,
            )
        }
        (
            Check::InternalOnly,
            Subject::Symbol {
                path,
                owner,
                name,
                nth,
            },
        ) => {
            editable()?;
            let target_vis = infer_internal_target_visibility(
                ws,
                findings,
                finding,
                path,
                owner.as_deref(),
                name.as_str(),
                *nth,
            );
            plan_symbol_fix(
                ws,
                finding,
                path,
                owner.as_deref(),
                name.as_str(),
                *nth,
                Some(target_vis),
                source_cache,
            )
        }
        (
            Check::PrivateTypeLeak,
            Subject::Symbol {
                path,
                owner,
                name,
                nth,
            },
        ) => plan_private_type_leak_fix(
            ws,
            finding,
            path,
            owner.as_deref(),
            name.as_str(),
            *nth,
            source_cache,
        ),
        (Check::Cyclic, Subject::Cycle { files }) => {
            plan_cycle_type_import_fix(ws, finding, files, source_cache)
        }
        (Check::UnusedDependency, Subject::Dependency { unit, package }) => {
            plan_remove_dep_fix(ws, finding, unit, package, all_files, source_cache)
        }
        _ => None,
    };
    proposed
        .filter(|fix| !fix.ops.is_empty())
        .ok_or(NoFix::NoEdit)
}

/// Whether `edit` only takes code out: it leaves nothing but whitespace.
fn is_removal(edit: &TextEdit) -> bool {
    edit.replacement.trim().is_empty()
}

/// Whether the removal at `outer` takes the edit at `inner` with it: `inner`
/// sits inside it, an insertion strictly inside rather than at an end.
fn holds(outer: Span, inner: Span) -> bool {
    outer.start <= inner.start
        && inner.end <= outer.end
        && (inner.start < inner.end || (outer.start < inner.start && inner.start < outer.end))
}

/// What the ops of `fixes` take out, by file: each deletion (`None`) and
/// each removal's span, with the index of its fix.
fn removed_code(fixes: &[Fix]) -> HashMap<&ProjectPath, Vec<(Option<Span>, usize)>> {
    let mut removed: HashMap<&ProjectPath, Vec<(Option<Span>, usize)>> = HashMap::new();
    for (at, fix) in fixes.iter().enumerate() {
        for op in &fix.ops {
            match op {
                FileOp::DeleteFile { path } => removed.entry(path).or_default().push((None, at)),
                FileOp::Edit(edit) if is_removal(edit) => {
                    removed
                        .entry(&edit.path)
                        .or_default()
                        .push((Some(edit.span), at));
                }
                FileOp::Edit(_) => {}
            }
        }
    }
    removed
}

/// The index of the first fix in `fixes` for each finding.
fn fix_index(fixes: &[Fix]) -> HashMap<&FindingId, usize> {
    let mut index = HashMap::new();
    for (at, fix) in fixes.iter().enumerate() {
        index.entry(&fix.finding_id).or_insert(at);
    }
    index
}

/// The indices of the fixes that remove the code of the finding `id`, whose
/// code sits at `code`: its own fix first, then each fix that deletes its
/// file or removes a span holding its code. `removed` and `index` are
/// [`removed_code`] and [`fix_index`] of those fixes.
fn removers(
    index: &HashMap<&FindingId, usize>,
    removed: &HashMap<&ProjectPath, Vec<(Option<Span>, usize)>>,
    id: &FindingId,
    code: Option<(&ProjectPath, Option<Span>)>,
) -> Vec<usize> {
    let own = index.get(id).copied();
    let around = code.into_iter().flat_map(|(path, span)| {
        removed
            .get(path)
            .into_iter()
            .flatten()
            .filter(move |(taken, _)| match (taken, span) {
                (None, _) => true,
                (Some(taken), Some(span)) => taken.start <= span.start && span.end <= taken.end,
                (Some(_), None) => false,
            })
            .map(|&(_, at)| at)
    });
    own.into_iter().chain(around).collect()
}

/// Where the code of each finding of `findings` that a fix of `fixes`
/// depends on sits (see [`finding_span`]).
fn dependency_code<'f>(
    ws: &Workspace,
    by_id: &HashMap<&FindingId, &'f Finding>,
    fixes: &[Fix],
) -> HashMap<&'f FindingId, (&'f ProjectPath, Option<Span>)> {
    let mut bytes = HashMap::new();
    let mut code = HashMap::new();
    let depends_on = fixes
        .iter()
        .filter_map(|fix| by_id.get(&fix.finding_id))
        .flat_map(|f| &f.depends_on);
    for d in depends_on {
        if let Some(f) = by_id.get(d)
            && let Some(at) = finding_span(ws, f, &mut bytes)
        {
            code.insert(&f.id, at);
        }
    }
    code
}

/// Drops each fix whose finding depends on code that no other fix removes,
/// and makes a fix as unsafe as the fixes it depends on, until nothing
/// changes: a fix never removes what code that stays uses. Returns the
/// dropped fixes, each with the findings it needed.
pub fn drop_fixes_missing_dependencies(
    ws: &Workspace,
    findings: &[Finding],
    fixes: &mut Vec<Fix>,
) -> Vec<SkippedFix> {
    let by_id: HashMap<&FindingId, &Finding> = findings.iter().map(|f| (&f.id, f)).collect();
    let code = dependency_code(ws, &by_id, fixes);
    let mut dropped = Vec::new();
    // Each pass drops a fix or makes a safe one unsafe, or is the last.
    for _ in 0..=2 * fixes.len() {
        let removed = removed_code(fixes);
        let index = fix_index(fixes);
        // For each fix, its safety after this pass, or the findings it
        // depends on whose code no fix removes.
        let next_safety: Vec<Result<FixSafety, Vec<&FindingId>>> = fixes
            .iter()
            .map(|fix| {
                let depends_on = by_id
                    .get(&fix.finding_id)
                    .map_or(&[][..], |f| &f.depends_on);
                let mut safety = Ok(fix.safety);
                for d in depends_on {
                    // The safest fix that removes the code of `d`.
                    let removal = removers(&index, &removed, d, code.get(d).copied())
                        .into_iter()
                        .filter_map(|at| fixes.get(at))
                        .map(|remover| remover.safety)
                        .min_by_key(|safety| *safety == FixSafety::Unsafe);
                    safety = match (safety, removal) {
                        (Ok(_), Some(FixSafety::Unsafe)) => Ok(FixSafety::Unsafe),
                        (Ok(safety), Some(FixSafety::Safe)) => Ok(safety),
                        (Ok(_), None) => Err(vec![d]),
                        (Err(mut missing), None) => {
                            missing.push(d);
                            Err(missing)
                        }
                        (Err(missing), Some(_)) => Err(missing),
                    };
                }
                safety
            })
            .collect();
        if fixes
            .iter()
            .zip(&next_safety)
            .all(|(fix, next)| *next == Ok(fix.safety))
        {
            break;
        }
        let mut next_safety = next_safety.into_iter();
        fixes.retain_mut(|fix| match next_safety.next() {
            Some(Ok(safety)) => {
                fix.safety = safety;
                true
            }
            Some(Err(missing)) => {
                dropped.push(SkippedFix {
                    finding_id: fix.finding_id.clone(),
                    title: fix.title.clone(),
                    kind: SkipKind::MissingDependency,
                    reason: needs_reason(&by_id, &missing),
                });
                false
            }
            None => true,
        });
    }
    dropped
}

/// Why a fix waits: it needs the fixes for `missing`, which are not written.
fn needs_reason(by_id: &HashMap<&FindingId, &Finding>, missing: &[&FindingId]) -> String {
    let named: Vec<&Finding> = missing
        .iter()
        .filter_map(|d| by_id.get(d).copied())
        .collect();
    match named.is_empty() {
        // A finding this run filtered out, as `--since` does.
        true => "needs the fix for a finding this run leaves out".to_string(),
        false => format!(
            "needs the fix for {}",
            dependency_names(&named, "not written")
        ),
    }
}

/// `fix` and the fixes among `planned` it is written with: for each finding
/// it depends on, and theirs in turn, the fix that removes its code.
/// `None` when one has no such fix.
pub fn dependency_fixes(
    ws: &Workspace,
    findings: &[Finding],
    planned: &[Fix],
    fix: &Fix,
) -> Option<Vec<Fix>> {
    let by_id: HashMap<&FindingId, &Finding> = findings.iter().map(|f| (&f.id, f)).collect();
    let code = dependency_code(ws, &by_id, planned);
    let removed = removed_code(planned);
    let index = fix_index(planned);
    let mut chosen = vec![fix.clone()];
    let mut at = 0;
    while let Some(next) = chosen.get(at) {
        let depends_on = by_id
            .get(&next.finding_id)
            .map_or(&[][..], |f| &f.depends_on);
        let mut needed = Vec::new();
        for d in depends_on {
            let removes_it = removers(&index, &removed, d, code.get(d).copied());
            let mut found = removes_it.iter().filter_map(|&i| planned.get(i));
            if found.clone().any(|r| {
                chosen
                    .iter()
                    .chain(&needed)
                    .any(|c| c.finding_id == r.finding_id)
            }) {
                continue;
            }
            needed.push(found.next()?.clone());
        }
        chosen.extend(needed);
        at += 1;
    }
    Some(chosen)
}

/// Where in its file the code `finding` is about sits: the span, or `None`
/// for the whole file. A symbol is the declaration its subject names when
/// that one stands on the finding's lines, since some checks count in `nth`
/// something other than declarations; else the finding's lines say where.
/// `bytes` holds the files read for that.
fn finding_span<'f>(
    ws: &Workspace,
    finding: &'f Finding,
    bytes: &mut HashMap<ProjectPath, Vec<u8>>,
) -> Option<(&'f ProjectPath, Option<Span>)> {
    let (path, declared) = match &finding.subject {
        Subject::File { path } => return Some((path, None)),
        Subject::Symbol {
            path,
            owner,
            name,
            nth,
        } => (path, find_symbol(ws, path, owner.as_deref(), name, *nth)),
        Subject::Import { path, .. } => (path, None),
        Subject::Cycle { .. }
        | Subject::Dependency { .. }
        | Subject::Unit { .. }
        | Subject::Dir { .. }
        | Subject::Repo => return None,
    };
    if let Some((file, _, symbol)) = declared
        && finding
            .lines
            .is_none_or(|lines| file.line_span(symbol.span) == lines)
    {
        return Some((path, Some(symbol.span)));
    }
    let lines = finding.lines?;
    let file = ws.graph.file_by_path(path)?;
    let text = read_cached(ws, path, bytes)?;
    Some((path, Some(lines_span(file, text, lines))))
}

/// The span of `lines` in `text`, the bytes of `file`: from the first byte
/// of the first line that is no whitespace to the last such byte of the
/// last line.
fn lines_span(file: &GraphFile, text: &[u8], lines: LineSpan) -> Span {
    let end_of_text = u32::try_from(text.len()).unwrap_or(u32::MAX);
    let start_of = |line: u32| {
        file.line_starts
            .get(line.saturating_sub(1) as usize)
            .copied()
            .unwrap_or(end_of_text)
    };
    let (start, end) = (start_of(lines.start), start_of(lines.end + 1));
    let piece = text.get(start as usize..end as usize).unwrap_or_default();
    let lead = piece.iter().take_while(|b| b.is_ascii_whitespace()).count();
    let trail = piece
        .iter()
        .rev()
        .take_while(|b| b.is_ascii_whitespace())
        .count();
    if lead == piece.len() {
        return Span::new(start, end);
    }
    Span::new(
        start.saturating_add(lead as u32),
        end.saturating_sub(trail as u32),
    )
}

/// Whether the fix for `finding`, an `unused` one, removes the code at `span`
/// in `path`: the file it deletes, or the symbol it removes.
fn removes(ws: &Workspace, finding: &Finding, path: &ProjectPath, span: Span) -> bool {
    finding.check == Check::Unused
        && match finding_span(ws, finding, &mut HashMap::new()) {
            Some((removed, None)) => removed == path,
            Some((declared, Some(whole))) => {
                declared == path && whole.start <= span.start && span.end <= whole.end
            }
            None => false,
        }
}

/// The files with an import that the fix for `finding` breaks, in code that
/// none of the findings it depends on removes: an import of the file an
/// `unused` finding deletes, one that names the symbol it removes, or one in
/// another file that names the symbol an `internal-only` finding narrows.
fn used_importers(ws: &Workspace, findings: &[Finding], finding: &Finding) -> Vec<ProjectPath> {
    let imports: Vec<(FileId, Span)> = match (finding.check, &finding.subject) {
        (Check::Unused, Subject::File { path }) => {
            let Some(file) = ws.graph.file_by_path(path) else {
                return Vec::new();
            };
            let importers = ws.graph.file_imported_by.get(file.id.index());
            importers
                .into_iter()
                .flatten()
                .flat_map(|&importer| {
                    let g = ws.graph.file(importer);
                    g.ir.imports
                        .iter()
                        .zip(&g.import_resolutions)
                        .filter(|(_, res)| {
                            matches!(res, ImportResolution::Files(targets) if targets.contains(&file.id))
                        })
                        .map(move |(import, _)| (importer, import.span))
                })
                .collect()
        }
        (
            Check::Unused | Check::InternalOnly,
            Subject::Symbol {
                path,
                owner,
                name,
                nth,
            },
        ) => {
            let Some((_, sid, _)) = find_symbol(ws, path, owner.as_deref(), name, *nth) else {
                return Vec::new();
            };
            ws.graph
                .imports_naming(sid)
                .into_iter()
                .filter(|&(file, _)| finding.check == Check::Unused || file != sid.file)
                .map(|(file, import)| (file, import.span))
                .collect()
        }
        _ => return Vec::new(),
    };
    let removed_with: Vec<&Finding> = findings
        .iter()
        .filter(|f| finding.depends_on.contains(&f.id))
        .chain([finding])
        .collect();
    let mut importers: Vec<ProjectPath> = Vec::new();
    for (file, span) in imports {
        let path = &ws.graph.file(file).path;
        if !removed_with.iter().any(|d| removes(ws, d, path, span)) && !importers.contains(path) {
            importers.push(path.clone());
        }
    }
    importers
}

/// The findings of `findings`, the report `written` was planned from, that
/// stay once `written` is on disk, repeats and all, as analysing the edited
/// project again finds them: all but those whose fix is written, those
/// whose code sits in a file deleted or code removed, and those whose
/// `resolved_by` findings are all gone, through any chain of them. So
/// `kndo fix` says what is left without that second analysis.
///
/// A finding stands where its lines say when its subject's `nth` counts
/// something other than declarations. Findings of one import subject share
/// an id, one for each import of the specifier or one for them all: each
/// stands for the import on its line, and one whose import goes stays
/// while an import of the specifier that no other stands for stays. A
/// metric finding is kept as it was: the next `kndo check` measures it
/// again.
pub fn remaining_findings(ws: &Workspace, findings: &[Finding], written: &[Fix]) -> Vec<Finding> {
    let fixed: HashSet<&FindingId> = written.iter().map(|fix| &fix.finding_id).collect();
    let mut deleted: HashSet<&ProjectPath> = HashSet::new();
    let mut removals: HashMap<&ProjectPath, WrittenEdits<'_>> = HashMap::new();
    for fix in written {
        for op in &fix.ops {
            match op {
                FileOp::DeleteFile { path } => {
                    deleted.insert(path);
                }
                FileOp::Edit(edit) if is_removal(edit) => {
                    removals
                        .entry(&edit.path)
                        .or_default()
                        .push((edit.clone(), &fix.finding_id));
                }
                FileOp::Edit(_) => {}
            }
        }
    }
    let removed: HashMap<&ProjectPath, Vec<Span>> = removals
        .into_iter()
        .map(|(path, edits)| {
            let spans = joined_removals(&edits).into_iter().map(|(r, _)| r.span);
            (path, spans.collect())
        })
        .collect();
    let is_removed = |path: &ProjectPath, span: Option<Span>| {
        deleted.contains(path)
            || span.is_some_and(|span| {
                span.start < span.end
                    && removed.get(path).is_some_and(|spans| {
                        spans
                            .iter()
                            .any(|r| r.start <= span.start && span.end <= r.end)
                    })
            })
    };

    let mut bytes = HashMap::new();
    let mut stays: Vec<bool> = findings
        .iter()
        .map(|f| match &f.subject {
            _ if f.check == Check::Metric => true,
            _ if fixed.contains(&f.id) => false,
            Subject::Cycle { files } => !files.iter().any(|path| deleted.contains(path)),
            // Settled below, a subject at a time.
            Subject::Import { .. } => true,
            _ => match finding_span(ws, f, &mut bytes) {
                Some((path, span)) => !is_removed(path, span),
                None => true,
            },
        })
        .collect();

    let mut imports: BTreeMap<&FindingId, Vec<usize>> = BTreeMap::new();
    for (at, f) in findings.iter().enumerate() {
        if matches!(f.subject, Subject::Import { .. })
            && f.check != Check::Metric
            && !fixed.contains(&f.id)
        {
            imports.entry(&f.id).or_default().push(at);
        }
    }
    for group in imports.values() {
        let Some(Subject::Import { path, specifier }) = group
            .first()
            .and_then(|&at| findings.get(at))
            .map(|f| &f.subject)
        else {
            continue;
        };
        let Some(file) = ws.graph.file_by_path(path) else {
            continue;
        };
        let occurrences: Vec<Span> = file
            .ir
            .imports
            .iter()
            .filter(|import| &import.specifier == specifier)
            .map(|import| import.span)
            .collect();
        // The import each finding of the group stands for: the first on its
        // line that no finding before it took.
        let mut taken = vec![false; occurrences.len()];
        let claims: Vec<Option<usize>> = group
            .iter()
            .map(|&at| {
                let line = findings.get(at)?.lines?.start;
                let claim = (0..occurrences.len()).find(|&i| {
                    taken.get(i) == Some(&false)
                        && occurrences
                            .get(i)
                            .is_some_and(|span| file.line_of(span.start) == line)
                })?;
                if let Some(slot) = taken.get_mut(claim) {
                    *slot = true;
                }
                Some(claim)
            })
            .collect();
        let survives = |i: usize| {
            occurrences
                .get(i)
                .is_some_and(|&span| !is_removed(path, Some(span)))
        };
        let mut unclaimed_survivors = (0..occurrences.len())
            .filter(|&i| taken.get(i) == Some(&false) && survives(i))
            .count();
        for (&at, claim) in group.iter().zip(claims) {
            let stays_here = match claim {
                Some(i) if survives(i) => true,
                _ if unclaimed_survivors > 0 => {
                    unclaimed_survivors -= 1;
                    true
                }
                _ => false,
            };
            if let Some(slot) = stays.get_mut(at) {
                *slot = stays_here;
            }
        }
    }

    // A finding resolved only by findings that are all gone goes too; one
    // this report does not hold is not known to go.
    let held: HashSet<&FindingId> = findings.iter().map(|f| &f.id).collect();
    loop {
        let staying: HashSet<&FindingId> = findings
            .iter()
            .zip(&stays)
            .filter(|(_, stays)| **stays)
            .map(|(f, _)| &f.id)
            .collect();
        let mut changed = false;
        for (f, stays) in findings.iter().zip(stays.iter_mut()) {
            if *stays
                && f.check != Check::Metric
                && !f.resolved_by.is_empty()
                && f.resolved_by
                    .iter()
                    .all(|r| held.contains(r) && !staying.contains(r))
            {
                *stays = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    findings
        .iter()
        .zip(stays)
        .filter(|(_, stays)| *stays)
        .map(|(f, _)| f.clone())
        .collect()
}

/// Plan the fixes `opts` allows from one analysis and write them, or preview
/// them when `dry_run` (see [`apply_selected_fixes`]).
pub fn apply_fixes(
    ws: &Workspace,
    opts: &FixOptions,
    dry_run: bool,
) -> Result<FixOutcome, KndoError> {
    let report = planned_report(ws, opts);
    let plan = FixPlan::new(ws, &report, opts)?;
    apply_selected_fixes(ws, &report.findings, &plan.fixes, dry_run)
}

/// Write `fixes`, planned from `findings`, or preview them when `dry_run`.
///
/// Every writer goes through here, so here a fix is written whole or not
/// at all, and only with the fixes that remove the code its finding
/// depends on: one the syntax guard, an overlap or a missing dependency
/// turns back has no effect at all, and turns back the fixes that need it.
/// Everything is decided in memory before anything is written, no file is
/// left parsing worse than it did, and each file lands on disk by an
/// atomic rename.
pub fn apply_selected_fixes(
    ws: &Workspace,
    findings: &[Finding],
    fixes: &[Fix],
    dry_run: bool,
) -> Result<FixOutcome, KndoError> {
    if !dry_run && ws.root_dir().is_none() {
        return Err(KndoError::NoDiskRoot);
    }
    let mut sources: HashMap<ProjectPath, (Vec<u8>, Option<usize>)> = HashMap::new();
    let (mut outcome, edited, deleted) = simulate_writes(ws, findings, fixes, &mut sources);
    outcome.dry_run = dry_run;

    let mut diff = String::new();
    for (path, after) in &edited {
        let Some((before, _)) = sources.get(path) else {
            continue;
        };
        outcome.files_modified.push(path.clone());
        diff.push_str(&render_unified_diff(path, before, after));
    }
    for path in &deleted {
        outcome.files_deleted.push(path.clone());
        let before = ws.source.read_file(path).unwrap_or_default();
        diff.push_str(&render_deleted_file_diff(path, &before));
    }
    outcome.unified_diff = diff;

    if !dry_run {
        let root = ws.root_dir().ok_or(KndoError::NoDiskRoot)?;
        write_to_disk(root, &edited, &deleted)?;
    }
    Ok(outcome)
}

/// A file as it stood before a write changed it, kept to put back.
struct Original {
    path: ProjectPath,
    abs: std::path::PathBuf,
    bytes: Vec<u8>,
    permissions: std::fs::Permissions,
}

impl Original {
    fn read(path: &ProjectPath, abs: std::path::PathBuf) -> Result<Self, KndoError> {
        Ok(Self {
            path: path.clone(),
            bytes: std::fs::read(&abs)?,
            permissions: std::fs::metadata(&abs)?.permissions(),
            abs,
        })
    }

    fn put_back(&self) -> std::io::Result<()> {
        atomic_write(&self.abs, &self.bytes)?;
        std::fs::set_permissions(&self.abs, self.permissions.clone())
    }
}

/// Writes `edited` and deletes `deleted` under `root`, or leaves them as
/// they were: every path is checked to stay in the project and every file
/// kept as it stands before anything is written, and on the first write
/// that fails every file written or deleted before it is put back. A
/// dependent edit is never left on disk without the edit it depends on.
fn write_to_disk(
    root: &Path,
    edited: &BTreeMap<ProjectPath, Vec<u8>>,
    deleted: &BTreeSet<ProjectPath>,
) -> Result<(), KndoError> {
    let contained = |path: &ProjectPath| {
        verify_contained_disk_path(root, path).map_err(|reason| {
            KndoError::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                reason,
            ))
        })
    };
    let mut writes: Vec<(Original, Option<&[u8]>)> = Vec::new();
    for (path, after) in edited {
        writes.push((Original::read(path, contained(path)?)?, Some(after)));
    }
    for path in deleted {
        let abs = contained(path)?;
        if abs.symlink_metadata().is_ok() {
            writes.push((Original::read(path, abs)?, None));
        }
    }
    for (at, (original, after)) in writes.iter().enumerate() {
        let written = match after {
            Some(after) => atomic_write(&original.abs, after),
            None => std::fs::remove_file(&original.abs),
        };
        if let Err(error) = written {
            let unrestored = writes
                .iter()
                .take(at)
                .rev()
                .filter(|(done, _)| done.put_back().is_err())
                .map(|(done, _)| done.path.clone())
                .collect();
            return Err(KndoError::Write {
                path: original.path.clone(),
                error,
                unrestored,
            });
        }
    }
    Ok(())
}

/// The edits written in one file, each with the finding of the fix it
/// came from. Removals stay as each fix asked for them, and are joined
/// only when the file is edited ([`joined_removals`]).
type WrittenEdits<'f> = Vec<(TextEdit, &'f FindingId)>;

/// What one fix writes on top of the fixes accepted before it, worked out
/// without writing it.
struct FixWrite<'f> {
    /// Each file it edits: every edit written there with it, and the
    /// file's bytes after them.
    files: Vec<(ProjectPath, WrittenEdits<'f>, Vec<u8>)>,
    /// The files it deletes.
    deletes: Vec<ProjectPath>,
    /// Its ops that write something; the rest sit in code already taken
    /// out.
    ops: Vec<FileOp>,
    /// The finding of the fix that takes out the code its first such op
    /// sits in.
    covered_by: Option<&'f FindingId>,
}

/// Writes `fixes`, planned from `findings`, in memory: which are written,
/// which are skipped and why, which go with code a written fix takes out,
/// the files they change with their bytes after, and the files they
/// delete. `sources` keeps each file's bytes and syntax errors as they
/// stand, read once.
///
/// Fixes are weighed in [`write_order`], a group at a time: each fix of the
/// group is tried on top of what is accepted, then each one written must
/// find the code of every finding it depends on taken out by what is
/// accepted: its file deleted, a removal holding it, or the finding's own
/// fix written. A fix that does not is skipped, everything its group wrote
/// is undone, and the rest of the group is tried again. What a fix depends
/// on is settled before it is weighed, so no decision is taken back once
/// its group is done, and nothing is written until every fix is decided.
/// The outcome lists each fix in the order `fixes` gives it, whatever
/// order it was weighed in.
///
/// An op in a file deleted or code removed by a fix accepted before it goes
/// with that code, so a fix whose every op does is covered, not skipped.
/// An edit equal to one accepted is written by it. Removals that overlap
/// are written as the union of their spans. Any other overlap is skipped
/// for the next run.
fn simulate_writes<'f>(
    ws: &Workspace,
    findings: &'f [Finding],
    fixes: &'f [Fix],
    sources: &mut HashMap<ProjectPath, (Vec<u8>, Option<usize>)>,
) -> (
    FixOutcome,
    BTreeMap<ProjectPath, Vec<u8>>,
    BTreeSet<ProjectPath>,
) {
    let by_id: HashMap<&FindingId, &Finding> = findings.iter().map(|f| (&f.id, f)).collect();
    let code = dependency_code(ws, &by_id, fixes);
    // Each decision with the index of its fix, to report in the order the
    // fixes were given whatever order they were weighed in.
    let mut applied: Vec<(usize, Fix)> = Vec::new();
    let mut skipped: Vec<(usize, SkippedFix)> = Vec::new();
    let mut covered: Vec<(usize, SkippedFix)> = Vec::new();
    let mut accepted: BTreeMap<ProjectPath, WrittenEdits<'f>> = BTreeMap::new();
    let mut file_buffers: BTreeMap<ProjectPath, Vec<u8>> = BTreeMap::new();
    let mut deleted_by: BTreeMap<ProjectPath, &'f FindingId> = BTreeMap::new();
    // The findings whose fix is written.
    let mut written: HashSet<&'f FindingId> = HashSet::new();
    let not_written = |fix: &Fix, kind: SkipKind, reason: String| SkippedFix {
        finding_id: fix.finding_id.clone(),
        title: fix.title.clone(),
        kind,
        reason,
    };

    for group in write_order(fixes, &by_id, &code) {
        let mut members: Vec<(usize, &'f Fix)> = group
            .iter()
            .filter_map(|&at| Some((at, fixes.get(at)?)))
            .collect();
        while !members.is_empty() {
            let touched: BTreeSet<&ProjectPath> = members
                .iter()
                .flat_map(|(_, fix)| fix.ops.iter().map(FileOp::path))
                .collect();
            let saved: Vec<_> = touched
                .iter()
                .map(|&path| {
                    (
                        path.clone(),
                        accepted.get(path).cloned(),
                        file_buffers.get(path).cloned(),
                        deleted_by.get(path).copied(),
                    )
                })
                .collect();
            let mut decided = Vec::new();
            let mut newly_written = Vec::new();
            for &(at, fix) in &members {
                let decision = try_fix(ws, fix, &accepted, &deleted_by, sources).map(|write| {
                    if !write.ops.is_empty() {
                        for (path, edits, after) in write.files {
                            accepted.insert(path.clone(), edits);
                            file_buffers.insert(path, after);
                        }
                        for path in write.deletes {
                            deleted_by.insert(path, &fix.finding_id);
                        }
                        if written.insert(&fix.finding_id) {
                            newly_written.push(&fix.finding_id);
                        }
                    }
                    (write.ops, write.covered_by)
                });
                decided.push((at, fix, decision));
            }
            let is_removed = |d: &FindingId| {
                written.contains(d)
                    || code.get(d).is_some_and(|&(path, span)| {
                        deleted_by.contains_key(path)
                            || span.is_some_and(|span| {
                                let edits = accepted.get(path).map_or(&[][..], Vec::as_slice);
                                joined_removals(edits).iter().any(|(r, _)| {
                                    r.span.start <= span.start && span.end <= r.span.end
                                })
                            })
                    })
            };
            let missing: Vec<(usize, &Fix, Vec<&FindingId>)> = decided
                .iter()
                .filter(|(_, _, decision)| matches!(decision, Ok((ops, _)) if !ops.is_empty()))
                .filter_map(|&(at, fix, _)| {
                    let depends_on = by_id
                        .get(&fix.finding_id)
                        .map_or(&[][..], |f| &f.depends_on);
                    let needs: Vec<&FindingId> =
                        depends_on.iter().filter(|d| !is_removed(d)).collect();
                    (!needs.is_empty()).then_some((at, fix, needs))
                })
                .collect();
            if missing.is_empty() {
                for (at, fix, decision) in decided {
                    match decision {
                        Ok((ops, _)) if !ops.is_empty() => {
                            applied.push((at, Fix { ops, ..fix.clone() }));
                        }
                        Ok((_, covered_by)) => {
                            let named: Vec<&Finding> = covered_by
                                .and_then(|owner| by_id.get(owner).copied())
                                .into_iter()
                                .collect();
                            let reason = match named.is_empty() {
                                true => "inside code this run removes".to_string(),
                                false => format!(
                                    "inside {}",
                                    dependency_names(&named, "removed in this run")
                                ),
                            };
                            covered.push((at, not_written(fix, SkipKind::Covered, reason)));
                        }
                        Err((kind, reason)) => skipped.push((at, not_written(fix, kind, reason))),
                    }
                }
                break;
            }
            // Undo the group, then weigh it again without the fixes that
            // miss what they depend on.
            for (path, edits, after, deleter) in saved {
                match edits {
                    Some(edits) => accepted.insert(path.clone(), edits),
                    None => accepted.remove(&path),
                };
                match after {
                    Some(after) => file_buffers.insert(path.clone(), after),
                    None => file_buffers.remove(&path),
                };
                match deleter {
                    Some(deleter) => deleted_by.insert(path, deleter),
                    None => deleted_by.remove(&path),
                };
            }
            for id in newly_written {
                written.remove(id);
            }
            for &(at, fix, ref needs) in &missing {
                skipped.push((
                    at,
                    not_written(
                        fix,
                        SkipKind::MissingDependency,
                        needs_reason(&by_id, needs),
                    ),
                ));
            }
            members.retain(|(at, _)| !missing.iter().any(|(m, _, _)| m == at));
        }
    }

    file_buffers.retain(|path, after| {
        !deleted_by.contains_key(path)
            && sources.get(path).is_some_and(|(before, _)| before != after)
    });
    let deleted = deleted_by.into_keys().collect();
    fn in_given_order<T>(mut decided: Vec<(usize, T)>) -> Vec<T> {
        decided.sort_by_key(|&(at, _)| at);
        decided.into_iter().map(|(_, it)| it).collect()
    }
    let outcome = FixOutcome {
        applied: in_given_order(applied),
        skipped: in_given_order(skipped),
        covered: in_given_order(covered),
        ..FixOutcome::default()
    };
    (outcome, file_buffers, deleted)
}

/// What writing `fix` on top of the `accepted` edits and the deletions in
/// `deleted_by` takes, worked out without writing it, or why it cannot be
/// written.
fn try_fix<'f>(
    ws: &Workspace,
    fix: &'f Fix,
    accepted: &BTreeMap<ProjectPath, WrittenEdits<'f>>,
    deleted_by: &BTreeMap<ProjectPath, &'f FindingId>,
    sources: &mut HashMap<ProjectPath, (Vec<u8>, Option<usize>)>,
) -> Result<FixWrite<'f>, (SkipKind, String)> {
    for op in &fix.ops {
        let path = op.path();
        if !path.is_safe_relative() {
            return Err((
                SkipKind::UnsafePath,
                format!("unsafe relative path `{path}`"),
            ));
        }
        if let Some(root) = ws.root_dir()
            && let Err(reason) = verify_contained_disk_path(root, path)
        {
            return Err((SkipKind::UnsafePath, reason));
        }
    }

    let mut write = FixWrite {
        files: Vec::new(),
        deletes: Vec::new(),
        ops: Vec::new(),
        covered_by: None,
    };
    let mut new_edits: BTreeMap<&ProjectPath, Vec<&TextEdit>> = BTreeMap::new();
    for op in &fix.ops {
        let edit = match op {
            FileOp::DeleteFile { path } => {
                match deleted_by.get(path) {
                    Some(&owner) => {
                        write.covered_by.get_or_insert(owner);
                    }
                    None => {
                        write.deletes.push(path.clone());
                        write.ops.push(op.clone());
                    }
                }
                continue;
            }
            FileOp::Edit(edit) => edit,
        };
        let written = accepted.get(&edit.path).map_or(&[][..], Vec::as_slice);
        let holder = deleted_by.get(&edit.path).copied().or_else(|| {
            joined_removals(written)
                .into_iter()
                .find(|(removal, _)| holds(removal.span, edit.span))
                .map(|(_, owner)| owner)
        });
        if let Some(owner) = holder {
            write.covered_by.get_or_insert(owner);
            continue;
        }
        write.ops.push(op.clone());
        if written.iter().any(|(e, _)| e == edit) {
            continue;
        }
        let Some((orig, _)) = read_source(ws, sources, &edit.path) else {
            return Err((
                SkipKind::Unreadable,
                format!("failed to read `{}`", edit.path),
            ));
        };
        if edit.span.start > edit.span.end || edit.span.end as usize > orig.len() {
            return Err((
                SkipKind::InvalidEdit,
                format!("span out of bounds in `{}`", edit.path),
            ));
        }
        new_edits.entry(&edit.path).or_default().push(edit);
    }

    // Each file this fix edits, with the edits written there before, under
    // the syntax guard.
    for (path, edits) in new_edits {
        let written = accepted.get(path).map_or(&[][..], Vec::as_slice);
        for (at, edit) in edits.iter().enumerate() {
            if edits
                .iter()
                .skip(at + 1)
                .any(|other| spans_overlap(other.span, edit.span))
            {
                return Err((
                    SkipKind::InvalidEdit,
                    format!("self-overlapping edits in `{path}`"),
                ));
            }
            if written.iter().any(|(w, _)| {
                spans_overlap(w.span, edit.span) && !(is_removal(w) && is_removal(edit))
            }) {
                return Err((
                    SkipKind::Overlap,
                    format!("overlaps another edit in `{path}`; {RUN_AGAIN}"),
                ));
            }
        }
        let joined = edits.iter().any(|edit| {
            is_removal(edit)
                && written
                    .iter()
                    .any(|(w, _)| spans_overlap(w.span, edit.span))
        });
        let mut combined = written.to_vec();
        combined.extend(
            edits
                .into_iter()
                .map(|edit| (edit.clone(), &fix.finding_id)),
        );
        let Some((orig, errors_before)) = sources.get(path) else {
            return Err((SkipKind::Unreadable, format!("failed to read `{path}`")));
        };
        let spliced: Vec<TextEdit> = combined
            .iter()
            .filter(|(edit, _)| !is_removal(edit))
            .map(|(edit, _)| edit.clone())
            .chain(joined_removals(&combined).into_iter().map(|(edit, _)| edit))
            .collect();
        let Some(after) = apply_edits_to_bytes(orig, &spliced) else {
            return Err((
                SkipKind::InvalidEdit,
                format!("invalid byte boundary in `{path}`"),
            ));
        };
        if let Err(reason) = verify_edited_syntax(ws, path, *errors_before, &after) {
            return Err(match joined {
                true => (
                    SkipKind::Overlap,
                    format!("{reason}, once joined with the removal it overlaps; {RUN_AGAIN}"),
                ),
                false => (SkipKind::SyntaxGuard, reason),
            });
        }
        write.files.push((path.clone(), combined, after));
    }
    Ok(write)
}

/// The removals among `edits` joined into disjoint spans where they
/// overlap, through any chain of overlaps, each with the replacement and
/// the finding of the removal that starts first: written in their place,
/// they take out exactly the bytes the removals asked for.
fn joined_removals<'f>(edits: &[(TextEdit, &'f FindingId)]) -> Vec<(TextEdit, &'f FindingId)> {
    let mut removals: Vec<&(TextEdit, &FindingId)> =
        edits.iter().filter(|(edit, _)| is_removal(edit)).collect();
    removals.sort_by_key(|(edit, _)| (edit.span.start, edit.span.end));
    let mut joined: Vec<(TextEdit, &FindingId)> = Vec::new();
    for (edit, owner) in removals {
        match joined.last_mut() {
            Some((last, _)) if spans_overlap(last.span, edit.span) => {
                last.span = Span::new(last.span.start, last.span.end.max(edit.span.end));
            }
            _ => joined.push((edit.clone(), *owner)),
        }
    }
    joined
}

/// The order [`simulate_writes`] weighs `fixes` in, as groups weighed
/// together. A removal comes before every edit it holds and a deletion
/// before every edit in its file, so an edit goes with the code it sits in
/// at any depth; and a fix comes after the fixes that remove the code its
/// finding depends on, so what it needs is settled before it is weighed.
/// Fixes that come round to each other this way form one group. Among the
/// groups that are ready, the one holding the fix given first comes first.
fn write_order(
    fixes: &[Fix],
    by_id: &HashMap<&FindingId, &Finding>,
    code: &HashMap<&FindingId, (&ProjectPath, Option<Span>)>,
) -> Vec<Vec<usize>> {
    let removed = removed_code(fixes);
    let index = fix_index(fixes);
    let before: Vec<Vec<usize>> = fixes
        .iter()
        .enumerate()
        .map(|(at, fix)| {
            let mut before: BTreeSet<usize> = BTreeSet::new();
            for op in &fix.ops {
                let FileOp::Edit(edit) = op else {
                    continue;
                };
                for &(taken, by) in removed.get(&edit.path).into_iter().flatten() {
                    if by != at
                        && taken.is_none_or(|taken| taken != edit.span && holds(taken, edit.span))
                    {
                        before.insert(by);
                    }
                }
            }
            let depends_on = by_id
                .get(&fix.finding_id)
                .map_or(&[][..], |f| &f.depends_on);
            for d in depends_on {
                let removes_it = removers(&index, &removed, d, code.get(d).copied());
                if !removes_it.contains(&at) {
                    before.extend(removes_it);
                }
            }
            before.into_iter().collect()
        })
        .collect();
    ordered_groups(&before)
}

/// The strongly connected components of the graph in which node `i` comes
/// after each node in `before[i]`, each sorted, in an order that puts every
/// component after the ones it comes after; among the components that are
/// ready, the one holding the smallest node first.
#[expect(
    clippy::indexing_slicing,
    reason = "every index is a node below `before.len()`, as are the entries of `before`, or a component Tarjan's walk numbered below `components.len()`"
)]
fn ordered_groups(before: &[Vec<usize>]) -> Vec<Vec<usize>> {
    const UNSEEN: usize = usize::MAX;
    let nodes = before.len();
    // Tarjan's algorithm, walked with a stack of its own.
    let mut order = vec![UNSEEN; nodes];
    let mut low = vec![0; nodes];
    let mut on_stack = vec![false; nodes];
    let mut stack = Vec::new();
    let mut component = vec![0; nodes];
    let mut components: Vec<Vec<usize>> = Vec::new();
    let mut next = 0;
    for root in 0..nodes {
        if order[root] != UNSEEN {
            continue;
        }
        order[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root);
        on_stack[root] = true;
        let mut walk = vec![(root, 0)];
        while let Some(&(node, edge)) = walk.last() {
            if let Some(&target) = before[node].get(edge) {
                if let Some(top) = walk.last_mut() {
                    top.1 += 1;
                }
                if order[target] == UNSEEN {
                    order[target] = next;
                    low[target] = next;
                    next += 1;
                    stack.push(target);
                    on_stack[target] = true;
                    walk.push((target, 0));
                } else if on_stack[target] {
                    low[node] = low[node].min(order[target]);
                }
                continue;
            }
            walk.pop();
            if let Some(&(parent, _)) = walk.last() {
                low[parent] = low[parent].min(low[node]);
            }
            if low[node] == order[node] {
                let mut members = Vec::new();
                while let Some(member) = stack.pop() {
                    on_stack[member] = false;
                    component[member] = components.len();
                    members.push(member);
                    if member == node {
                        break;
                    }
                }
                members.sort_unstable();
                components.push(members);
            }
        }
    }

    // The components in order, by Kahn's algorithm.
    let mut waits_on = vec![0usize; components.len()];
    let mut then: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); components.len()];
    for (node, firsts) in before.iter().enumerate() {
        for &first in firsts {
            let (from, to) = (component[first], component[node]);
            if from != to && then[from].insert(to) {
                waits_on[to] += 1;
            }
        }
    }
    let smallest = |members: &[usize]| members.first().copied().unwrap_or(UNSEEN);
    let mut ready: BinaryHeap<Reverse<(usize, usize)>> = components
        .iter()
        .enumerate()
        .filter(|(at, _)| waits_on[*at] == 0)
        .map(|(at, members)| Reverse((smallest(members), at)))
        .collect();
    let mut groups = Vec::with_capacity(components.len());
    while let Some(Reverse((_, at))) = ready.pop() {
        for &to in &then[at] {
            waits_on[to] = waits_on[to].saturating_sub(1);
            if waits_on[to] == 0 {
                ready.push(Reverse((smallest(&components[to]), to)));
            }
        }
        groups.push(std::mem::take(&mut components[at]));
    }
    groups
}

/// The bytes of `path` as they stand and the syntax errors its grammar finds
/// in them, read into `sources` the first time.
fn read_source<'s>(
    ws: &Workspace,
    sources: &'s mut HashMap<ProjectPath, (Vec<u8>, Option<usize>)>,
    path: &ProjectPath,
) -> Option<&'s (Vec<u8>, Option<usize>)> {
    if !sources.contains_key(path) {
        let bytes = ws.source.read_file(path).ok()?;
        let errors = language_for_path(ws, path).and_then(|l| l.count_syntax_errors(path, &bytes));
        sources.insert(path.clone(), (bytes, errors));
    }
    sources.get(path)
}

/// The syntax guard every edit passes before it is written: `after`, the
/// edited bytes of `path`, is refused when the file's grammar finds more
/// parse errors in it than `errors_before`, or when the file has no grammar
/// and its manifest reader rejects it. `Err` holds the reason.
pub(crate) fn verify_edited_syntax(
    ws: &Workspace,
    path: &ProjectPath,
    errors_before: Option<usize>,
    after: &[u8],
) -> Result<(), String> {
    if let Some(before) = errors_before
        && let Some(lang) = language_for_path(ws, path)
        && let Some(errors_after) = lang.count_syntax_errors(path, after)
        && errors_after > before
    {
        return Err(format!(
            "syntax guard rejected edit in `{path}` ({before} -> {errors_after} parse errors)"
        ));
    }
    if language_for_path(ws, path).is_none()
        && let Some(reader) = manifest_reader_for_path(ws, path)
        && let Some(Err(err)) = reader.validate_manifest(path, after)
    {
        return Err(format!("manifest guard rejected edit in `{path}`: {err}"));
    }
    Ok(())
}

/// Writes `bytes` to `path` under `root` atomically, checking right before
/// the write that the path stays inside `root`.
pub(crate) fn write_contained_file(
    root: &Path,
    path: &ProjectPath,
    bytes: &[u8],
) -> Result<(), KndoError> {
    let abs = verify_contained_disk_path(root, path).map_err(|reason| {
        KndoError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            reason,
        ))
    })?;
    Ok(atomic_write(&abs, bytes)?)
}

fn verify_contained_disk_path(
    root: &Path,
    path: &ProjectPath,
) -> Result<std::path::PathBuf, String> {
    if !path.is_safe_relative() {
        return Err(format!("unsafe relative path `{path}`"));
    }
    let canon_root =
        std::fs::canonicalize(root).map_err(|e| format!("failed to canonicalize root: {e}"))?;
    let mut cur = root.to_path_buf();
    for comp in Path::new(path.as_str()).components() {
        let std::path::Component::Normal(seg) = comp else {
            return Err(format!("unsafe path component in `{path}`"));
        };
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!("symlink path rejected: `{path}`"));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("failed to inspect `{path}`: {e}")),
        }
    }
    if std::fs::symlink_metadata(&cur).is_ok() {
        let canon_target = std::fs::canonicalize(&cur)
            .map_err(|e| format!("failed to canonicalize `{path}`: {e}"))?;
        if !canon_target.starts_with(&canon_root) {
            return Err(format!("path escapes project root: `{path}`"));
        }
    }
    if let Some(parent) = cur.parent()
        && std::fs::symlink_metadata(parent).is_ok()
    {
        let canon_parent = std::fs::canonicalize(parent)
            .map_err(|e| format!("failed to canonicalize parent of `{path}`: {e}"))?;
        if !canon_parent.starts_with(&canon_root) {
            return Err(format!("parent directory escapes project root: `{path}`"));
        }
    }
    Ok(cur)
}

/// Post-edit syntax or manifest verification result for a [`FixPreview`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixVerification {
    TreeSitter {
        language_id: &'static str,
        before_errors: usize,
        after_errors: usize,
    },
    ManifestValid {
        label: &'static str,
    },
    Rejected {
        reason: String,
    },
    NotApplicable,
}

impl FixVerification {
    /// Human-readable verification badge detail when verification succeeded.
    pub fn verified_detail(&self) -> Option<String> {
        match self {
            Self::TreeSitter {
                language_id,
                before_errors,
                after_errors,
            } if after_errors <= before_errors => {
                Some(format!("tree-sitter-{language_id}: {after_errors} errors"))
            }
            Self::ManifestValid { label } => Some((*label).to_string()),
            _ => None,
        }
    }
}

/// Structured preview of one planned [`Fix`] for interactive review and summaries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixPreview {
    pub path: ProjectPath,
    pub line: Option<usize>,
    pub start_line: usize,
    pub existing: Option<String>,
    pub proposed: String,
    pub files_touched: usize,
    pub edits_count: usize,
    pub verification: FixVerification,
    pub unified_diff: String,
}

/// The syntax errors one grammar finds in a file as it stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntaxErrors {
    /// The id of the language whose grammar read the file.
    pub language_id: &'static str,
    pub count: usize,
}

/// Lines a change adds and removes, counted the way a unified diff counts them:
/// a line edited in place is one removed and one added.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LineDelta {
    pub added: usize,
    pub removed: usize,
}

impl std::ops::Add for LineDelta {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            added: self.added + other.added,
            removed: self.removed + other.removed,
        }
    }
}

impl std::iter::Sum for LineDelta {
    fn sum<I: Iterator<Item = Self>>(deltas: I) -> Self {
        deltas.fold(Self::default(), std::ops::Add::add)
    }
}

/// Lines `fix` would add and remove if written, without touching disk.
/// Reads each touched file once through `source_cache`.
pub(crate) fn line_delta(
    ws: &Workspace,
    fix: &Fix,
    source_cache: &mut HashMap<ProjectPath, Vec<u8>>,
) -> LineDelta {
    let mut edits_by_file: BTreeMap<&ProjectPath, Vec<TextEdit>> = BTreeMap::new();
    let mut delta = LineDelta::default();
    for op in &fix.ops {
        match op {
            FileOp::Edit(edit) => edits_by_file
                .entry(&edit.path)
                .or_default()
                .push(edit.clone()),
            FileOp::DeleteFile { path } => {
                if let Some(before) = read_cached(ws, path, source_cache) {
                    delta.removed += String::from_utf8_lossy(before).lines().count();
                }
            }
        }
    }
    for (path, edits) in edits_by_file {
        let Some(before) = read_cached(ws, path, source_cache) else {
            continue;
        };
        let Some(after) = apply_edits_to_bytes(before, &edits) else {
            continue;
        };
        let old_text = String::from_utf8_lossy(before);
        let new_text = String::from_utf8_lossy(&after);
        let old_lines: Vec<&str> = old_text.lines().collect();
        let new_lines: Vec<&str> = new_text.lines().collect();
        for op in lcs_diff(&old_lines, &new_lines) {
            match op {
                DiffOp::Equal(_) => {}
                DiffOp::Delete(_) => delta.removed += 1,
                DiffOp::Insert(_) => delta.added += 1,
            }
        }
    }
    delta
}

const MAX_DELETE_PREVIEW_LINES: usize = 12;
const MAX_EDIT_PREVIEW_LINES: usize = 14;

/// Inspect a single planned [`Fix`], extracting its primary before/after hunk,
/// genuine Tree-sitter or manifest syntax verification, and full unified diff
/// without modifying disk.
pub fn inspect_single_fix(ws: &Workspace, fix: &Fix) -> Result<FixPreview, KndoError> {
    let unique_files: BTreeSet<ProjectPath> = fix.ops.iter().map(|op| op.path().clone()).collect();
    let files_touched = unique_files.len();
    let edits_count = fix.ops.len();

    let mut edits_by_file: BTreeMap<ProjectPath, Vec<TextEdit>> = BTreeMap::new();
    let mut delete_files: Vec<ProjectPath> = Vec::new();
    let mut first_edit_path: Option<ProjectPath> = None;

    for op in &fix.ops {
        match op {
            FileOp::Edit(edit) => {
                if first_edit_path.is_none() {
                    first_edit_path = Some(edit.path.clone());
                }
                edits_by_file
                    .entry(edit.path.clone())
                    .or_default()
                    .push(edit.clone());
            }
            FileOp::DeleteFile { path } => {
                delete_files.push(path.clone());
            }
        }
    }

    let Some(primary_path) = first_edit_path else {
        let primary_path = delete_files
            .first()
            .cloned()
            .unwrap_or_else(|| ProjectPath::new(""));
        let before = ws.source.read_file(&primary_path).unwrap_or_default();
        let text = String::from_utf8_lossy(&before);
        let snippet: String = text
            .lines()
            .take(MAX_DELETE_PREVIEW_LINES)
            .collect::<Vec<_>>()
            .join("\n");
        let mut unified_diff = String::new();
        for del in &delete_files {
            let bytes = ws.source.read_file(del).unwrap_or_default();
            unified_diff.push_str(&render_deleted_file_diff(del, &bytes));
        }
        return Ok(FixPreview {
            path: primary_path,
            line: Some(1),
            start_line: 1,
            existing: (!snippet.is_empty()).then_some(snippet),
            proposed: String::new(),
            files_touched,
            edits_count,
            verification: FixVerification::NotApplicable,
            unified_diff,
        });
    };

    let mut unified_diff = String::new();
    let mut primary_pair: Option<(Vec<u8>, Vec<u8>)> = None;
    let mut primary_verification = FixVerification::NotApplicable;
    let mut fallback_verification = FixVerification::NotApplicable;
    let mut rejected: Option<FixVerification> = None;

    for (path, edits) in &edits_by_file {
        let orig = ws.source.read_file(path)?;
        let (after, ver) = match apply_edits_to_bytes(&orig, edits) {
            Some(after) => {
                let ver = verify_post_edit(ws, path, &orig, &after);
                (after, ver)
            }
            None => (
                orig.clone(),
                FixVerification::Rejected {
                    reason: format!("invalid byte boundary in `{path}`"),
                },
            ),
        };
        if matches!(ver, FixVerification::Rejected { .. }) && rejected.is_none() {
            rejected = Some(ver.clone());
        }
        if path == &primary_path {
            primary_verification = ver.clone();
            primary_pair = Some((orig.clone(), after.clone()));
        } else if matches!(fallback_verification, FixVerification::NotApplicable)
            && !matches!(ver, FixVerification::NotApplicable)
        {
            fallback_verification = ver;
        }
        if orig != after {
            unified_diff.push_str(&render_unified_diff(path, &orig, &after));
        }
    }
    for del in &delete_files {
        let bytes = ws.source.read_file(del).unwrap_or_default();
        unified_diff.push_str(&render_deleted_file_diff(del, &bytes));
    }

    let verification = if let Some(rej) = rejected {
        rej
    } else if !matches!(primary_verification, FixVerification::NotApplicable) {
        primary_verification
    } else {
        fallback_verification
    };

    let (orig, after) = primary_pair.unwrap_or_default();
    let (line, start_line, existing, proposed) = extract_preview_hunk(&orig, &after);

    Ok(FixPreview {
        path: primary_path,
        line,
        start_line,
        existing,
        proposed,
        files_touched,
        edits_count,
        verification,
        unified_diff,
    })
}

fn verify_post_edit(
    ws: &Workspace,
    path: &ProjectPath,
    orig: &[u8],
    after: &[u8],
) -> FixVerification {
    if let Some(lang) = language_for_path(ws, path) {
        if let (Some(before_errors), Some(after_errors)) = (
            lang.count_syntax_errors(path, orig),
            lang.count_syntax_errors(path, after),
        ) {
            if after_errors > before_errors {
                return FixVerification::Rejected {
                    reason: format!(
                        "syntax guard rejected edit in `{path}` ({before_errors} -> {after_errors} parse errors)"
                    ),
                };
            }
            return FixVerification::TreeSitter {
                language_id: lang.id(),
                before_errors,
                after_errors,
            };
        }
        return FixVerification::NotApplicable;
    }
    if let Some(reader) = manifest_reader_for_path(ws, path) {
        return match reader.validate_manifest(path, after) {
            Some(Ok(label)) => FixVerification::ManifestValid { label },
            Some(Err(reason)) => FixVerification::Rejected { reason },
            None => FixVerification::NotApplicable,
        };
    }
    FixVerification::NotApplicable
}

fn extract_preview_hunk(
    orig: &[u8],
    after: &[u8],
) -> (Option<usize>, usize, Option<String>, String) {
    let old_text = String::from_utf8_lossy(orig);
    let new_text = String::from_utf8_lossy(after);
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();
    let ops = lcs_diff(&old_lines, &new_lines);

    let Some(first_diff) = ops.iter().position(|op| !matches!(op, DiffOp::Equal(_))) else {
        let preview = new_lines
            .iter()
            .take(MAX_EDIT_PREVIEW_LINES)
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
        return (Some(1), 1, None, preview);
    };

    let run: Vec<&DiffOp> = ops
        .iter()
        .skip(first_diff)
        .take_while(|op| !matches!(op, DiffOp::Equal(_)))
        .collect();
    let run_end = first_diff + run.len();

    let has_insert = run.iter().any(|op| matches!(op, DiffOp::Insert(_)));
    let has_delete = run.iter().any(|op| matches!(op, DiffOp::Delete(_)));

    let first_changed_line = 1 + ops
        .iter()
        .take(first_diff)
        .filter(|op| !matches!(op, DiffOp::Insert(_)))
        .count();

    if has_delete && !has_insert {
        let del_lines: Vec<&str> = run
            .iter()
            .filter_map(|op| match op {
                DiffOp::Delete(l) => Some(*l),
                _ => None,
            })
            .take(MAX_DELETE_PREVIEW_LINES)
            .collect();
        return (
            Some(first_changed_line),
            first_changed_line,
            Some(del_lines.join("\n")),
            String::new(),
        );
    }

    let hunk_start = first_diff.saturating_sub(1);
    let hunk = ops.iter().take(run_end + 1).skip(hunk_start);
    let start_line = 1 + ops
        .iter()
        .take(hunk_start)
        .filter(|op| !matches!(op, DiffOp::Insert(_)))
        .count();

    let before_hunk = hunk
        .clone()
        .filter_map(|op| match op {
            DiffOp::Equal(l) | DiffOp::Delete(l) => Some(*l),
            DiffOp::Insert(_) => None,
        })
        .take(MAX_EDIT_PREVIEW_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    let after_hunk = hunk
        .filter_map(|op| match op {
            DiffOp::Equal(l) | DiffOp::Insert(l) => Some(*l),
            DiffOp::Delete(_) => None,
        })
        .take(MAX_EDIT_PREVIEW_LINES)
        .collect::<Vec<_>>()
        .join("\n");

    (
        Some(first_changed_line),
        start_line,
        (!before_hunk.is_empty()).then_some(before_hunk),
        after_hunk,
    )
}

// --- Per-check planners ---

fn plan_delete_file(ws: &Workspace, finding: &Finding, path: &ProjectPath) -> Option<Fix> {
    let f = ws.graph.file_by_path(path)?;
    if f.ir.role.is_generated() {
        return None;
    }
    Some(Fix {
        finding_id: finding.id.clone(),
        check: finding.check,
        title: format!("delete unused file `{path}`"),
        safety: FixSafety::Safe,
        ops: vec![FileOp::DeleteFile { path: path.clone() }],
    })
}

#[allow(clippy::too_many_arguments)]
fn plan_symbol_fix(
    ws: &Workspace,
    finding: &Finding,
    path: &ProjectPath,
    owner: Option<&str>,
    name: &str,
    nth: u32,
    target_visibility: Option<Visibility>,
    source_cache: &mut HashMap<ProjectPath, Vec<u8>>,
) -> Option<Fix> {
    let (file, sid, sym) = find_symbol(ws, path, owner, name, nth)?;
    let lang = language_for_path(ws, path)?;
    let source = read_cached(ws, path, source_cache)?;

    let incoming_ref_spans: Vec<(ProjectPath, Span)> = ws
        .graph
        .incoming_for(sid)
        .iter()
        .map(|edge| (ws.graph.file(edge.from_file).path.clone(), edge.span))
        .collect();
    let file_symbol_names: Vec<SmolStr> = file.ir.symbols.iter().map(|s| s.name.clone()).collect();

    let req = SymbolFixRequest {
        finding,
        path,
        source,
        symbol: sym,
        target_visibility,
        incoming_ref_spans: &incoming_ref_spans,
        file_symbol_names: &file_symbol_names,
    };
    lang.propose_symbol_fix(&req)
}

/// How far to narrow the symbol `finding`, an `internal-only` one of
/// `findings`, reports: to its file when only code in that file refers to it,
/// once the unused code the finding depends on goes, else to its unit.
fn infer_internal_target_visibility(
    ws: &Workspace,
    findings: &[Finding],
    finding: &Finding,
    path: &ProjectPath,
    owner: Option<&str>,
    name: &str,
    nth: u32,
) -> Visibility {
    let Some((_, sid, _)) = find_symbol(ws, path, owner, name, nth) else {
        return Visibility::Unit;
    };
    let dependencies: Vec<&Finding> = findings
        .iter()
        .filter(|f| finding.depends_on.contains(&f.id))
        .collect();
    let incoming: Vec<_> = ws
        .graph
        .incoming_for(sid)
        .iter()
        .filter(|e| {
            let from = &ws.graph.file(e.from_file).path;
            !dependencies.iter().any(|d| removes(ws, d, from, e.span))
        })
        .collect();
    if !incoming.is_empty() && incoming.iter().all(|e| e.from_file == sid.file) {
        Visibility::File
    } else {
        Visibility::Unit
    }
}

#[allow(clippy::too_many_arguments)]
/// One fix promoting every type `finding` names as leaked, the types the
/// analysis names ([`checks::leaked_types`]), or none when any of them has
/// no edit: promoting some leaves the finding standing.
fn plan_private_type_leak_fix(
    ws: &Workspace,
    finding: &Finding,
    path: &ProjectPath,
    owner: Option<&str>,
    name: &str,
    nth: u32,
    source_cache: &mut HashMap<ProjectPath, Vec<u8>>,
) -> Option<Fix> {
    let (file, _, callable) = find_symbol(ws, path, owner, name, nth)?;
    let private_types = checks::private_types(&file.ir.symbols);
    let leaked = checks::leaked_types(callable, &private_types);
    let lang = language_for_path(ws, path)?;
    let source = read_cached(ws, path, source_cache)?;
    let file_symbol_names: Vec<SmolStr> = file.ir.symbols.iter().map(|s| s.name.clone()).collect();

    let mut promotions = Vec::with_capacity(leaked.len());
    for type_name in &leaked {
        let req = SymbolFixRequest {
            finding,
            path,
            source,
            symbol: private_types.get(type_name)?,
            target_visibility: Some(Visibility::Exported),
            incoming_ref_spans: &[],
            file_symbol_names: &file_symbol_names,
        };
        promotions.push(lang.propose_symbol_fix(&req)?);
    }
    let mut promotions = promotions.into_iter();
    let mut fix = promotions.next()?;
    for next in promotions {
        fix.safety = fix.safety.max(next.safety);
        fix.ops.extend(next.ops);
    }
    if leaked.len() > 1 {
        let names: Vec<String> = leaked.iter().map(|name| format!("`{name}`")).collect();
        fix.title = format!(
            "promote leaked private types {} to public",
            names.join(", ")
        );
    }
    Some(fix)
}

fn plan_cycle_type_import_fix(
    ws: &Workspace,
    finding: &Finding,
    cycle_files: &[ProjectPath],
    source_cache: &mut HashMap<ProjectPath, Vec<u8>>,
) -> Option<Fix> {
    if cycle_files.len() < 2 {
        return None;
    }
    for (from_path, to_path) in cycle_files.iter().zip(cycle_files.iter().cycle().skip(1)) {
        let Some(from_file) = ws.graph.file_by_path(from_path) else {
            continue;
        };
        let Some(to_file) = ws.graph.file_by_path(to_path) else {
            continue;
        };
        let Some(lang) = language_for_path(ws, from_path) else {
            continue;
        };

        // Find load-time import from `from_file` -> `to_file`.
        let matching_import = from_file
            .ir
            .imports
            .iter()
            .zip(&from_file.import_resolutions)
            .enumerate()
            .find(|(_, (imp, res))| {
                imp.timing == ImportTiming::Load
                    && imp.span.start < imp.span.end
                    && matches!(res, ImportResolution::Files(targets) if targets.contains(&to_file.id))
            })
            .map(|(at, (imp, _))| (at, imp));
        let Some((at, import)) = matching_import else {
            continue;
        };

        // Verify every direct (non-member) usage reference in `from_file` targeting `to_file`
        // (excluding the import specifier itself) is in a type position!
        // Member accesses like `cfg.id` on a typed parameter do not require a runtime import.
        let mut refs_to_target = 0usize;
        let mut all_type_only = true;
        for (r, res) in from_file
            .ir
            .references
            .iter()
            .zip(&from_file.ref_resolutions)
        {
            if r.span.start >= import.span.start && r.span.end <= import.span.end {
                continue;
            }
            if !matches!(r.receiver, kndo_model::Receiver::None) {
                continue;
            }
            if let Resolution::Project(targets) = res
                && targets.iter().any(|sid| sid.file == to_file.id)
            {
                refs_to_target += 1;
                if r.kind != RefKind::Type {
                    all_type_only = false;
                    break;
                }
            }
        }
        if refs_to_target == 0
            || !all_type_only
            || !is_acyclic_without(ws, cycle_files, from_file.id, at)
        {
            continue;
        }

        let Some(source) = read_cached(ws, from_path, source_cache) else {
            continue;
        };
        let req = ImportFixRequest {
            finding,
            path: from_path,
            source,
            import,
        };
        if let Some(fix) = lang.propose_import_type_fix(&req) {
            return Some(fix);
        }
    }
    None
}

/// Whether the load-time imports among `cycle_files` form no cycle once the
/// import at index `converted` of `from` no longer loads its target. A cycle
/// finding names a whole strongly connected component, so converting one
/// import of a component with more than one cycle leaves a smaller cycle.
fn is_acyclic_without(
    ws: &Workspace,
    cycle_files: &[ProjectPath],
    from: FileId,
    converted: usize,
) -> bool {
    let files: Vec<FileId> = cycle_files
        .iter()
        .filter_map(|p| ws.graph.file_by_path(p).map(|f| f.id))
        .collect();
    let loads = |f: FileId| -> Vec<FileId> {
        let g = ws.graph.file(f);
        g.ir.imports
            .iter()
            .zip(&g.import_resolutions)
            .enumerate()
            .filter(|(at, (imp, _))| {
                imp.timing == ImportTiming::Load && (f, *at) != (from, converted)
            })
            .filter_map(|(_, (_, res))| match res {
                ImportResolution::Files(targets) => Some(targets.iter().copied()),
                _ => None,
            })
            .flatten()
            .filter(|t| *t != f && files.contains(t))
            .collect()
    };
    let edges: Vec<(FileId, Vec<FileId>)> = files.iter().map(|&f| (f, loads(f))).collect();
    // Acyclic when every file can be put in order, each after what loads it.
    let mut loaded_by: HashMap<FileId, usize> = files.iter().map(|&f| (f, 0)).collect();
    for target in edges.iter().flat_map(|(_, targets)| targets) {
        if let Some(n) = loaded_by.get_mut(target) {
            *n += 1;
        }
    }
    let mut ready: Vec<FileId> = files
        .iter()
        .copied()
        .filter(|f| loaded_by.get(f) == Some(&0))
        .collect();
    let mut ordered = 0;
    while let Some(f) = ready.pop() {
        ordered += 1;
        let targets = edges.iter().filter(|(g, _)| *g == f).flat_map(|(_, t)| t);
        for target in targets {
            if let Some(n) = loaded_by.get_mut(target) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    ready.push(*target);
                }
            }
        }
    }
    ordered == files.len()
}

fn plan_remove_dep_fix(
    ws: &Workspace,
    finding: &Finding,
    unit_name: &SmolStr,
    package: &SmolStr,
    all_files: &[ProjectPath],
    source_cache: &mut HashMap<ProjectPath, Vec<u8>>,
) -> Option<Fix> {
    let unit = ws.graph.units.iter().find(|u| u.name == *unit_name)?;
    for reader in &ws.manifest_readers {
        if reader.ecosystem() != unit.ecosystem.as_str() {
            continue;
        }
        for path in all_files {
            if path.dir() == unit.root_dir.as_str() && reader.claims(path) {
                let Some(bytes) = read_cached(ws, path, source_cache) else {
                    continue;
                };
                if let Some(edit) = reader.propose_remove_dep(path, bytes, package.as_str()) {
                    return Some(Fix {
                        finding_id: finding.id.clone(),
                        check: finding.check,
                        title: format!("remove unused dependency `{package}` from `{path}`"),
                        safety: FixSafety::Unsafe,
                        ops: vec![FileOp::Edit(edit)],
                    });
                }
            }
        }
    }
    None
}

// --- Internal helpers ---

fn find_symbol<'a>(
    ws: &'a Workspace,
    path: &ProjectPath,
    owner: Option<&str>,
    name: &str,
    nth: u32,
) -> Option<(&'a GraphFile, SymbolId, &'a Symbol)> {
    let f = ws.graph.file_by_path(path)?;
    let mut seen = 0u32;
    for (i, sym) in f.ir.symbols.iter().enumerate() {
        if sym.name != name {
            continue;
        }
        let sid = SymbolId::new(f.id, DeclIdx(i as u32));
        let sym_owner = ws
            .graph
            .symbol_owner(sid)
            .map(|o| ws.graph.symbol(o).name.as_str());
        if sym_owner != owner {
            continue;
        }
        if seen == nth {
            return Some((f, sid, sym));
        }
        seen += 1;
    }
    None
}

pub(crate) fn language_for_path<'a>(
    ws: &'a Workspace,
    path: &ProjectPath,
) -> Option<&'a dyn Language> {
    let ext = path.extension()?;
    ws.languages
        .iter()
        .find(|l| l.extensions().contains(&ext))
        .map(Box::as_ref)
}

pub(crate) fn manifest_reader_for_path<'a>(
    ws: &'a Workspace,
    path: &ProjectPath,
) -> Option<&'a dyn ManifestReader> {
    ws.manifest_readers
        .iter()
        .find(|r| r.claims(path))
        .map(Box::as_ref)
}

fn read_cached<'a>(
    ws: &Workspace,
    path: &ProjectPath,
    cache: &'a mut HashMap<ProjectPath, Vec<u8>>,
) -> Option<&'a [u8]> {
    if !cache.contains_key(path) {
        let bytes = ws.source.read_file(path).ok()?;
        cache.insert(path.clone(), bytes);
    }
    cache.get(path).map(Vec::as_slice)
}

fn spans_overlap(a: Span, b: Span) -> bool {
    if a.start == a.end && b.start == b.end {
        return a.start == b.start;
    }
    if a.start == a.end {
        return a.start >= b.start && a.start < b.end;
    }
    if b.start == b.end {
        return b.start >= a.start && b.start < a.end;
    }
    a.start < b.end && b.start < a.end
}

/// `orig` with `edits` spliced in, or `None` when one falls outside it or
/// two overlap: spliced over each other, they would cut bytes neither asked
/// for.
fn apply_edits_to_bytes(orig: &[u8], edits: &[TextEdit]) -> Option<Vec<u8>> {
    let mut sorted: Vec<&TextEdit> = edits.iter().collect();
    sorted.sort_by(|a, b| {
        b.span
            .start
            .cmp(&a.span.start)
            .then(b.span.end.cmp(&a.span.end))
    });
    let mut buf = orig.to_vec();
    // Spliced from the end, each edit ends where the one after it starts at
    // the latest.
    let mut bound = orig.len();
    for edit in sorted {
        let s = edit.span.start as usize;
        let e = edit.span.end as usize;
        if s > e || e > bound {
            return None;
        }
        buf.splice(s..e, edit.replacement.as_bytes().iter().copied());
        bound = s;
    }
    Some(buf)
}

/// Writes `content` to `target` by a rename, so the file is either as it
/// was or whole, with the permissions it had. No temporary file is left
/// behind when the write fails.
fn atomic_write(target: &Path, content: &[u8]) -> std::io::Result<()> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let seq = FIX_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".kndo-fix-{}-{seq}.tmp", std::process::id()));
    let written = std::fs::write(&tmp, content)
        .and_then(|()| match std::fs::metadata(target) {
            Ok(meta) => std::fs::set_permissions(&tmp, meta.permissions()),
            Err(_) => Ok(()),
        })
        .and_then(|()| std::fs::rename(&tmp, target));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

fn clone_check_options(opts: &CheckOptions) -> CheckOptions {
    CheckOptions {
        checks: opts.checks.clone(),
        packs: opts.packs.clone(),
        custom_checks: Vec::new(),
        coverage: opts.coverage.clone(),
        crap_threshold: opts.crap_threshold,
    }
}

pub(crate) fn rebuild_disk_workspace(
    root: &Path,
    prev: &Workspace,
) -> Result<Workspace, KndoError> {
    let src = DiskSource::new(root)?;
    let builder = Kndo::builder()
        .source(src)
        .cache(match &prev.cache_config {
            CacheConfig::Disabled => CacheConfig::Disabled,
            other => other.clone(),
        })
        .with_packs(prev.explicit_packs.clone());
    builder.build()
}

/// Minimal deterministic unified diff generator (zero extra crate dependencies).
fn render_unified_diff(path: &ProjectPath, before: &[u8], after: &[u8]) -> String {
    let old_text = String::from_utf8_lossy(before);
    let new_text = String::from_utf8_lossy(after);
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();

    let mut out = format!("--- a/{path}\n+++ b/{path}\n");
    let ops = lcs_diff(&old_lines, &new_lines);
    let mut i = 0;
    while let Some(op) = ops.get(i) {
        if matches!(op, DiffOp::Equal(_)) {
            i += 1;
            continue;
        }
        let hunk_start = i.saturating_sub(2);
        let mut hunk_end = i;
        let mut eq_run = 0;
        while let Some(op) = ops.get(hunk_end) {
            if matches!(op, DiffOp::Equal(_)) {
                eq_run += 1;
                if eq_run > 4 {
                    hunk_end -= 2;
                    break;
                }
            } else {
                eq_run = 0;
            }
            hunk_end += 1;
        }
        let hunk_end = hunk_end.min(ops.len());
        let head = ops.iter().take(hunk_start);
        let hunk = ops.iter().take(hunk_end).skip(hunk_start);

        let old_start = head
            .clone()
            .filter(|op| !matches!(op, DiffOp::Insert(_)))
            .count()
            + 1;
        let new_start = head.filter(|op| !matches!(op, DiffOp::Delete(_))).count() + 1;
        let old_cnt = hunk
            .clone()
            .filter(|op| !matches!(op, DiffOp::Insert(_)))
            .count();
        let new_cnt = hunk
            .clone()
            .filter(|op| !matches!(op, DiffOp::Delete(_)))
            .count();

        out.push_str(&format!(
            "@@ -{old_start},{old_cnt} +{new_start},{new_cnt} @@\n"
        ));
        for op in hunk {
            match op {
                DiffOp::Equal(l) => {
                    out.push(' ');
                    out.push_str(l);
                    out.push('\n');
                }
                DiffOp::Delete(l) => {
                    out.push('-');
                    out.push_str(l);
                    out.push('\n');
                }
                DiffOp::Insert(l) => {
                    out.push('+');
                    out.push_str(l);
                    out.push('\n');
                }
            }
        }
        i = hunk_end;
    }
    out
}

fn render_deleted_file_diff(path: &ProjectPath, before: &[u8]) -> String {
    let text = String::from_utf8_lossy(before);
    let lines: Vec<&str> = text.lines().collect();
    let mut out = format!(
        "--- a/{path}\n+++ /dev/null\n@@ -1,{} +0,0 @@\n",
        lines.len()
    );
    for l in lines {
        out.push('-');
        out.push_str(l);
        out.push('\n');
    }
    out
}

#[derive(Clone, Copy)]
enum DiffOp<'a> {
    Equal(&'a str),
    Delete(&'a str),
    Insert(&'a str),
}

fn lcs_diff<'a>(a: &[&'a str], b: &[&'a str]) -> Vec<DiffOp<'a>> {
    let mut ops = Vec::with_capacity(a.len() + b.len());

    // Trim common prefix & suffix for O(changed^2) fast diffing on large files.
    let (mut ma, mut mb) = (a, b);
    while let ([x, a_rest @ ..], [y, b_rest @ ..]) = (ma, mb)
        && x == y
    {
        ops.push(DiffOp::Equal(x));
        (ma, mb) = (a_rest, b_rest);
    }
    let mut suf = 0;
    while let ([a_rest @ .., x], [b_rest @ .., y]) = (ma, mb)
        && x == y
    {
        suf += 1;
        (ma, mb) = (a_rest, b_rest);
    }

    if ma.len() * mb.len() > 250_000 {
        // Fallback for giant single-hunk diffs: delete old middle, insert new middle.
        for &l in ma {
            ops.push(DiffOp::Delete(l));
        }
        for &l in mb {
            ops.push(DiffOp::Insert(l));
        }
    } else {
        lcs_middle(ma, mb, &mut ops);
    }

    for &l in a.iter().skip(a.len() - suf) {
        ops.push(DiffOp::Equal(l));
    }
    ops
}

/// The longest common subsequence of `ma` and `mb`, pushed onto `ops` as
/// equal, deleted and inserted lines.
#[expect(
    clippy::indexing_slicing,
    reason = "`dp` is (n + 1) x (m + 1) and every loop keeps `i < n` and `j < m`, so each index into `dp`, `ma` and `mb` is in range"
)]
fn lcs_middle<'a>(ma: &[&'a str], mb: &[&'a str], ops: &mut Vec<DiffOp<'a>>) {
    let n = ma.len();
    let m = mb.len();
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if ma[i] == mb[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if ma[i] == mb[j] {
            ops.push(DiffOp::Equal(ma[i]));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            ops.push(DiffOp::Delete(ma[i]));
            i += 1;
        } else {
            ops.push(DiffOp::Insert(mb[j]));
            j += 1;
        }
    }
    while i < n {
        ops.push(DiffOp::Delete(ma[i]));
        i += 1;
    }
    while j < m {
        ops.push(DiffOp::Insert(mb[j]));
        j += 1;
    }
}
