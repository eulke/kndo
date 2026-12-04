//! Deterministic, syntax-verified autofix planner and applicator.
//!
//! Zero language coupling: delegates language-specific edits to `Language::propose_symbol_fix`
//! / `Language::propose_import_type_fix` and manifest edits to `ManifestReader::propose_remove_dep`,
//! then verifies every modified file with Tree-sitter's syntax guard before touching disk.

use crate::analyze::CheckOptions;
use crate::{
    CacheConfig, DiskSource, Kndo, KndoError, Workspace, filter_report_by_confidence,
    filter_report_by_paths,
};
use kndo_model::{
    Check, Confidence, DeclIdx, FileOp, Finding, Fix, FixOutcome, FixSafety, ImportResolution,
    ImportTiming, ProjectPath, RefKind, Resolution, SkippedFix, Span, Subject, SymbolId, TextEdit,
    Visibility,
};
use kndo_syntax::{ImportFixRequest, Language, SymbolFixRequest};
use smol_str::SmolStr;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static FIX_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Configuration controlling deterministic autofix planning and execution.
pub struct FixOptions {
    pub check_options: CheckOptions,
    pub min_confidence: Confidence,
    /// Include `FixSafety::Unsafe` fixes (manifest dep removal, fields/variants, Go renames,
    /// private-type promotion). Defaults to `false` (Safe fixes only).
    pub include_unsafe: bool,
    /// Allow deleting completely unreachable files (`Check::Unused` on `Subject::File`).
    pub delete_files: bool,
    /// Re-run analysis after applying fixes (reusing incremental IR cache) until fixed point
    /// so newly orphaned code/files are cleaned in a single pass.
    pub cascade: bool,
    /// Safety cap for `--cascade` iterations (default: 10).
    pub max_iterations: u32,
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
            cascade: false,
            max_iterations: 10,
            only_paths: None,
        }
    }
}

/// Plan all deterministic fixes eligible under `opts` without modifying any files.
pub fn plan_fixes(ws: &Workspace, opts: &FixOptions) -> Result<Vec<Fix>, KndoError> {
    let mut report = ws.check(clone_check_options(&opts.check_options));
    filter_report_by_confidence(&mut report, opts.min_confidence);
    if let Some(ref only_paths) = opts.only_paths {
        filter_report_by_paths(&mut report, only_paths);
    }

    let mut source_cache: HashMap<ProjectPath, Vec<u8>> = HashMap::new();
    let all_files = ws.source.list_files().unwrap_or_default();
    let mut fixes = Vec::new();
    let mut promoted_types: HashSet<(ProjectPath, SmolStr)> = HashSet::new();

    for finding in &report.findings {
        let proposed = match (finding.check, &finding.subject) {
            (Check::Unused, Subject::File { path }) => {
                plan_delete_file(ws, finding, path, opts.delete_files)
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
                if finding.confidence != Confidence::Certain {
                    None
                } else {
                    plan_symbol_fix(
                        ws,
                        finding,
                        path,
                        owner.as_deref(),
                        name.as_str(),
                        *nth,
                        None,
                        &mut source_cache,
                    )
                }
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
                let target_vis = infer_internal_target_visibility(
                    ws,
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
                    &mut source_cache,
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
                &mut promoted_types,
                &mut source_cache,
            ),
            (Check::Cyclic, Subject::Cycle { files }) => {
                plan_cycle_type_import_fix(ws, finding, files, &mut source_cache)
            }
            (Check::UnusedDependency, Subject::Dependency { unit, package }) => {
                plan_remove_dep_fix(ws, finding, unit, package, &all_files, &mut source_cache)
            }
            _ => None,
        };

        if let Some(fix) = proposed
            && (fix.safety == FixSafety::Safe || opts.include_unsafe)
            && !fix.ops.is_empty()
        {
            fixes.push(fix);
        }
    }

    Ok(fixes)
}

/// Apply `opts` in either preview (`dry_run = true`) or write (`dry_run = false`) mode,
/// supporting fixed-point `--cascade` cleanup backed by the incremental IR cache.
pub fn apply_fixes(
    ws: &Workspace,
    opts: &FixOptions,
    dry_run: bool,
) -> Result<FixOutcome, KndoError> {
    let first_fixes = plan_fixes(ws, opts)?;
    let mut outcome = apply_selected_fixes(ws, &first_fixes, dry_run)?;
    outcome.iterations = 1;

    if dry_run || !opts.cascade || outcome.applied.is_empty() {
        return Ok(outcome);
    }

    let root = ws.root_dir().ok_or(KndoError::NoDiskRoot)?;
    let max_iter = opts.max_iterations.max(1);
    let mut all_modified: BTreeSet<ProjectPath> = outcome.files_modified.iter().cloned().collect();
    let mut all_deleted: BTreeSet<ProjectPath> = outcome.files_deleted.iter().cloned().collect();

    for iter in 2..=max_iter {
        let next_ws = rebuild_disk_workspace(root, ws)?;
        let next_fixes = plan_fixes(&next_ws, opts)?;
        if next_fixes.is_empty() {
            break;
        }
        let round = apply_selected_fixes(&next_ws, &next_fixes, false)?;
        if round.applied.is_empty() {
            outcome.skipped.extend(round.skipped);
            break;
        }
        outcome.iterations = iter;
        outcome.applied.extend(round.applied);
        outcome.skipped.extend(round.skipped);
        for p in round.files_modified {
            all_modified.insert(p);
        }
        for p in round.files_deleted {
            all_modified.remove(&p);
            all_deleted.insert(p);
        }
        if !round.unified_diff.is_empty() {
            if !outcome.unified_diff.is_empty() && !outcome.unified_diff.ends_with('\n') {
                outcome.unified_diff.push('\n');
            }
            outcome.unified_diff.push_str(&round.unified_diff);
        }
    }

    outcome.files_modified = all_modified.into_iter().collect();
    outcome.files_deleted = all_deleted.into_iter().collect();
    Ok(outcome)
}

/// Apply an explicit list of planned `Fix`es (used by both `apply_fixes` and interactive mode).
///
/// Enforces:
/// 1. Non-overlapping span validation.
/// 2. Multi-file fix atomicity (if any file edit of a multi-file fix fails, the whole fix skips).
/// 3. Tree-sitter syntax guard: never applies an edit that increases parse errors.
/// 4. Atomic disk writes (`temp file + rename`).
pub fn apply_selected_fixes(
    ws: &Workspace,
    fixes: &[Fix],
    dry_run: bool,
) -> Result<FixOutcome, KndoError> {
    if !dry_run && ws.root_dir().is_none() {
        return Err(KndoError::NoDiskRoot);
    }

    let mut outcome = FixOutcome {
        dry_run,
        iterations: 1,
        ..FixOutcome::default()
    };
    if fixes.is_empty() {
        return Ok(outcome);
    }

    // 1. Collect scheduled file deletions first.
    let mut delete_paths: BTreeSet<ProjectPath> = BTreeSet::new();
    let mut active_fix_indices: Vec<usize> = Vec::new();
    for (idx, fix) in fixes.iter().enumerate() {
        let mut is_delete_only = true;
        for op in &fix.ops {
            if let FileOp::DeleteFile { path } = op {
                delete_paths.insert(path.clone());
            } else {
                is_delete_only = false;
            }
        }
        if is_delete_only {
            outcome.applied.push(fix.clone());
        } else {
            active_fix_indices.push(idx);
        }
    }

    // 2. Validate and simulate text edits per fix atomically against current file buffers.
    let mut file_buffers: BTreeMap<ProjectPath, Vec<u8>> = BTreeMap::new();
    let mut orig_buffers: BTreeMap<ProjectPath, Vec<u8>> = BTreeMap::new();
    let mut orig_error_counts: HashMap<ProjectPath, Option<usize>> = HashMap::new();
    let mut used_spans_by_file: HashMap<ProjectPath, Vec<Span>> = HashMap::new();
    let mut accepted_edits_by_file: BTreeMap<ProjectPath, Vec<TextEdit>> = BTreeMap::new();

    for idx in active_fix_indices {
        let fix = &fixes[idx];
        // Skip edits touching a file already being deleted.
        if fix
            .ops
            .iter()
            .any(|op| matches!(op, FileOp::Edit(e) if delete_paths.contains(&e.path)))
        {
            outcome.skipped.push(SkippedFix {
                finding_id: fix.finding_id.clone(),
                title: fix.title.clone(),
                reason: "target file is scheduled for deletion".to_string(),
            });
            continue;
        }

        let mut edits_for_fix: BTreeMap<ProjectPath, Vec<TextEdit>> = BTreeMap::new();
        let mut overlap_reason: Option<String> = None;

        for op in &fix.ops {
            let FileOp::Edit(edit) = op else {
                continue;
            };
            // Ensure original bytes are loaded.
            if !orig_buffers.contains_key(&edit.path) {
                let Ok(bytes) = ws.source.read_file(&edit.path) else {
                    overlap_reason = Some(format!("failed to read `{}`", edit.path));
                    break;
                };
                let lang = language_for_path(ws, &edit.path);
                let errs = lang.and_then(|l| l.count_syntax_errors(&edit.path, &bytes));
                orig_error_counts.insert(edit.path.clone(), errs);
                orig_buffers.insert(edit.path.clone(), bytes.clone());
                file_buffers.insert(edit.path.clone(), bytes);
            }
            let orig_len = orig_buffers[&edit.path].len() as u32;
            if edit.span.start > edit.span.end || edit.span.end > orig_len {
                overlap_reason = Some(format!("span out of bounds in `{}`", edit.path));
                break;
            }
            let taken = used_spans_by_file.entry(edit.path.clone()).or_default();
            if taken.iter().any(|s| spans_overlap(*s, edit.span)) {
                overlap_reason = Some(format!(
                    "overlaps another edit in `{}` (re-run with --cascade)",
                    edit.path
                ));
                break;
            }
            let local_list = edits_for_fix.entry(edit.path.clone()).or_default();
            if local_list.iter().any(|e| spans_overlap(e.span, edit.span)) {
                overlap_reason = Some(format!("self-overlapping edits in `{}`", edit.path));
                break;
            }
            local_list.push(edit.clone());
        }

        if let Some(reason) = overlap_reason {
            outcome.skipped.push(SkippedFix {
                finding_id: fix.finding_id.clone(),
                title: fix.title.clone(),
                reason,
            });
            continue;
        }

        // Simulate combining this fix's edits with all previously accepted edits on each touched
        // file, and run the Tree-sitter syntax guard on every touched file.
        let mut candidate_buffers: Vec<(ProjectPath, Vec<u8>)> = Vec::new();
        let mut syntax_err_reason: Option<String> = None;

        for (path, new_edits) in &edits_for_fix {
            let mut combined = accepted_edits_by_file
                .get(path)
                .cloned()
                .unwrap_or_default();
            combined.extend(new_edits.iter().cloned());
            let orig = &orig_buffers[path];
            let Some(after) = apply_edits_to_bytes(orig, &combined) else {
                syntax_err_reason = Some(format!("invalid byte boundary in `{path}`"));
                break;
            };
            if let Some(orig_errs) = orig_error_counts.get(path).copied().flatten()
                && let Some(lang) = language_for_path(ws, path)
                && let Some(after_errs) = lang.count_syntax_errors(path, &after)
                && after_errs > orig_errs
            {
                syntax_err_reason = Some(format!(
                    "syntax guard rejected edit in `{path}` ({orig_errs} -> {after_errs} parse errors)"
                ));
                break;
            }
            candidate_buffers.push((path.clone(), after));
        }

        if let Some(reason) = syntax_err_reason {
            outcome.skipped.push(SkippedFix {
                finding_id: fix.finding_id.clone(),
                title: fix.title.clone(),
                reason,
            });
            continue;
        }

        // Commit accepted fix into working buffers.
        for (path, new_edits) in edits_for_fix {
            let taken = used_spans_by_file.entry(path.clone()).or_default();
            for e in &new_edits {
                taken.push(e.span);
            }
            accepted_edits_by_file
                .entry(path)
                .or_default()
                .extend(new_edits);
        }
        for (path, after) in candidate_buffers {
            file_buffers.insert(path, after);
        }
        outcome.applied.push(fix.clone());
    }

    // 3. Build unified diff for all modified & deleted files.
    let mut diff_out = String::new();
    for (path, after) in &file_buffers {
        if delete_paths.contains(path) {
            continue;
        }
        let before = &orig_buffers[path];
        if before == after {
            continue;
        }
        outcome.files_modified.push(path.clone());
        diff_out.push_str(&render_unified_diff(path, before, after));
    }
    for path in &delete_paths {
        outcome.files_deleted.push(path.clone());
        let before = ws.source.read_file(path).unwrap_or_default();
        diff_out.push_str(&render_deleted_file_diff(path, &before));
    }
    outcome.unified_diff = diff_out;

    // 4. Write atomically to disk if not dry_run.
    if !dry_run {
        let root = ws.root_dir().ok_or(KndoError::NoDiskRoot)?;
        for path in &outcome.files_modified {
            let abs = root.join(path.as_str());
            atomic_write(&abs, &file_buffers[path])?;
        }
        for path in &outcome.files_deleted {
            let abs = root.join(path.as_str());
            if abs.exists() {
                std::fs::remove_file(&abs)?;
            }
        }
    }

    Ok(outcome)
}

/// Preview the unified diff of a single `Fix` (used by interactive mode `-i`).
pub fn preview_single_fix(ws: &Workspace, fix: &Fix) -> Result<String, KndoError> {
    let outcome = apply_selected_fixes(ws, std::slice::from_ref(fix), true)?;
    Ok(outcome.unified_diff)
}

// --- Per-check planners ---

fn plan_delete_file(
    ws: &Workspace,
    finding: &Finding,
    path: &ProjectPath,
    allow_delete: bool,
) -> Option<Fix> {
    if !allow_delete || finding.confidence != Confidence::Certain {
        return None;
    }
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
    let (file_id, sym_idx) = find_symbol(ws, path, owner, name, nth)?;
    let file = ws.graph.file(file_id);
    let sym = &file.ir.symbols[sym_idx];
    let lang = language_for_path(ws, path)?;
    let source = read_cached(ws, path, source_cache)?;

    let sid = SymbolId::new(file_id, DeclIdx(sym_idx as u32));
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

fn infer_internal_target_visibility(
    ws: &Workspace,
    path: &ProjectPath,
    owner: Option<&str>,
    name: &str,
    nth: u32,
) -> Visibility {
    let Some((file_id, sym_idx)) = find_symbol(ws, path, owner, name, nth) else {
        return Visibility::Unit;
    };
    let sid = SymbolId::new(file_id, DeclIdx(sym_idx as u32));
    let incoming = ws.graph.incoming_for(sid);
    if !incoming.is_empty() && incoming.iter().all(|e| e.from_file == file_id) {
        Visibility::File
    } else {
        Visibility::Unit
    }
}

#[allow(clippy::too_many_arguments)]
fn plan_private_type_leak_fix(
    ws: &Workspace,
    finding: &Finding,
    path: &ProjectPath,
    owner: Option<&str>,
    name: &str,
    nth: u32,
    promoted_types: &mut HashSet<(ProjectPath, SmolStr)>,
    source_cache: &mut HashMap<ProjectPath, Vec<u8>>,
) -> Option<Fix> {
    let (file_id, sym_idx) = find_symbol(ws, path, owner, name, nth)?;
    let file = ws.graph.file(file_id);
    let callable = &file.ir.symbols[sym_idx];

    // Collect private type names leaked in the callable's return type or parameters.
    let mut leaked_names: Vec<&str> = Vec::new();
    if let Some(rt) = &callable.return_type
        && rt.qualifier.is_none()
    {
        leaked_names.push(rt.name.as_str());
    }
    for p in &callable.params {
        if let Some(pt) = &p.ty
            && pt.qualifier.is_none()
        {
            leaked_names.push(pt.name.as_str());
        }
    }

    let lang = language_for_path(ws, path)?;
    let source = read_cached(ws, path, source_cache)?;
    let file_symbol_names: Vec<SmolStr> = file.ir.symbols.iter().map(|s| s.name.clone()).collect();

    for tname in leaked_names {
        let Some(t_sym) = file.ir.symbols.iter().find(|s| {
            s.kind.is_type_like() && s.visibility < Visibility::Exported && s.name == tname
        }) else {
            continue;
        };
        if !promoted_types.insert((path.clone(), t_sym.name.clone())) {
            continue;
        }
        let req = SymbolFixRequest {
            finding,
            path,
            source,
            symbol: t_sym,
            target_visibility: Some(Visibility::Exported),
            incoming_ref_spans: &[],
            file_symbol_names: &file_symbol_names,
        };
        if let Some(fix) = lang.propose_symbol_fix(&req) {
            return Some(fix);
        }
    }
    None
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
    for i in 0..cycle_files.len() {
        let from_path = &cycle_files[i];
        let to_path = &cycle_files[(i + 1) % cycle_files.len()];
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
            .find(|(imp, res)| {
                imp.timing == ImportTiming::Load
                    && imp.span.start < imp.span.end
                    && matches!(res, ImportResolution::Files(targets) if targets.contains(&to_file.id))
            })
            .map(|(imp, _)| imp);
        let Some(import) = matching_import else {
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
        if refs_to_target == 0 || !all_type_only {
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

fn find_symbol(
    ws: &Workspace,
    path: &ProjectPath,
    owner: Option<&str>,
    name: &str,
    nth: u32,
) -> Option<(kndo_model::FileId, usize)> {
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
            return Some((f.id, i));
        }
        seen += 1;
    }
    None
}

fn language_for_path<'a>(ws: &'a Workspace, path: &ProjectPath) -> Option<&'a dyn Language> {
    let ext = path.extension()?;
    ws.languages
        .iter()
        .find(|l| l.extensions().contains(&ext))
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

fn apply_edits_to_bytes(orig: &[u8], edits: &[TextEdit]) -> Option<Vec<u8>> {
    let mut sorted: Vec<&TextEdit> = edits.iter().collect();
    sorted.sort_by(|a, b| {
        b.span
            .start
            .cmp(&a.span.start)
            .then(b.span.end.cmp(&a.span.end))
    });
    let mut buf = orig.to_vec();
    for edit in sorted {
        let s = edit.span.start as usize;
        let e = edit.span.end as usize;
        if s > e || e > buf.len() {
            return None;
        }
        buf.splice(s..e, edit.replacement.as_bytes().iter().copied());
    }
    Some(buf)
}

fn atomic_write(target: &Path, content: &[u8]) -> Result<(), KndoError> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let seq = FIX_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".kndo-fix-{}-{seq}.tmp", std::process::id()));
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, target)?;
    Ok(())
}

fn clone_check_options(opts: &CheckOptions) -> CheckOptions {
    CheckOptions {
        checks: opts.checks.clone(),
        rule_packs_v2: opts.rule_packs_v2.clone(),
        custom_checks: Vec::new(),
        coverage: opts.coverage.clone(),
        crap_threshold: opts.crap_threshold,
    }
}

fn rebuild_disk_workspace(root: &Path, prev: &Workspace) -> Result<Workspace, KndoError> {
    let src = DiskSource::new(root)?;
    let builder = Kndo::builder()
        .source(src)
        .cache(match &prev.cache_config {
            CacheConfig::Disabled => CacheConfig::Disabled,
            other => other.clone(),
        })
        .with_rule_packs_v2(prev.explicit_rule_packs_v2.clone());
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
    while i < ops.len() {
        if matches!(ops[i], DiffOp::Equal(_)) {
            i += 1;
            continue;
        }
        let hunk_start = i.saturating_sub(2);
        let mut hunk_end = i;
        let mut eq_run = 0;
        while hunk_end < ops.len() {
            if matches!(ops[hunk_end], DiffOp::Equal(_)) {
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

        let old_start = ops[..hunk_start]
            .iter()
            .filter(|op| !matches!(op, DiffOp::Insert(_)))
            .count()
            + 1;
        let new_start = ops[..hunk_start]
            .iter()
            .filter(|op| !matches!(op, DiffOp::Delete(_)))
            .count()
            + 1;
        let old_cnt = ops[hunk_start..hunk_end]
            .iter()
            .filter(|op| !matches!(op, DiffOp::Insert(_)))
            .count();
        let new_cnt = ops[hunk_start..hunk_end]
            .iter()
            .filter(|op| !matches!(op, DiffOp::Delete(_)))
            .count();

        out.push_str(&format!(
            "@@ -{old_start},{old_cnt} +{new_start},{new_cnt} @@\n"
        ));
        for op in &ops[hunk_start..hunk_end] {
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
    // Trim common prefix & suffix for O(changed^2) fast diffing on large files.
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < (a.len() - pre)
        && suf < (b.len() - pre)
        && a[a.len() - 1 - suf] == b[b.len() - 1 - suf]
    {
        suf += 1;
    }
    let ma = &a[pre..a.len() - suf];
    let mb = &b[pre..b.len() - suf];

    let mut ops = Vec::with_capacity(a.len() + b.len());
    for &l in &a[..pre] {
        ops.push(DiffOp::Equal(l));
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

    for &l in &a[a.len() - suf..] {
        ops.push(DiffOp::Equal(l));
    }
    ops
}
