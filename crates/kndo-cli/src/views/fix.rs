//! `kndo fix` summary (`Headline`, `Diffstat`, `Next`) and `kndo fix -i` `DiffReviewer` session.

use crate::views::counted;
use kndo::{Finding, Fix, FixOutcome, FixPreview, FixSafety, ProjectPath};
use std::collections::BTreeMap;
use surco_cli::interact::{
    DiffAction, DiffFix, DiffReviewer, NoAnswer, PromptHost, emit_noted, hold,
};
use surco_core::components::{Code, Diffstat, FileRow, Headline, Marked, Next, Noted};
use surco_core::{Block, Depth, Doc, Mark};
use surco_tokens::Tone;

/// Additional context enriching `kndo fix` summary rendering without changing
/// the `--format json` [`FixOutcome`] schema.
#[derive(Debug, Clone, Default)]
pub struct FixSummaryCtx {
    pub include_unsafe: bool,
    pub gated_unsafe: Vec<Fix>,
    pub user_skipped: Vec<(ProjectPath, String)>,
    pub manifest_labels: BTreeMap<ProjectPath, &'static str>,
}

/// Outcome of an interactive [`review_fixes_interactively`] session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteractiveReview {
    pub chosen: Vec<Fix>,
    pub user_skipped: Vec<(ProjectPath, String)>,
    pub quit_early: bool,
    pub cancelled: bool,
}

/// Build the Surco `Doc` for a `FixOutcome` summary with gated-unsafe, user-skipped,
/// and manifest validation context.
pub fn fix_outcome_doc_with_ctx(
    outcome: &FixOutcome,
    elapsed_ms: u128,
    depth: Depth,
    ctx: &FixSummaryCtx,
) -> Doc {
    let total_skipped = outcome.skipped.len() + ctx.gated_unsafe.len() + ctx.user_skipped.len();
    let mark = if !outcome.applied.is_empty() || total_skipped == 0 {
        Mark::Done
    } else {
        Mark::Caution
    };

    let verb = if outcome.dry_run {
        "planned"
    } else {
        "applied"
    };
    let fix_noun = if !ctx.include_unsafe && !outcome.applied.is_empty() {
        "safe fix"
    } else {
        "fix"
    };
    let subject = format!("{verb} {}", counted(outcome.applied.len(), fix_noun));

    let mut headline = Headline::new(mark, subject, "");
    if outcome.dry_run {
        headline = headline.fact_toned(Tone::Running, "dry-run");
    }
    if total_skipped > 0 {
        let label = if outcome.skipped.is_empty() && ctx.user_skipped.is_empty() {
            format!("{} skipped (unsafe)", ctx.gated_unsafe.len())
        } else if outcome.skipped.is_empty() && ctx.gated_unsafe.is_empty() {
            format!("{} skipped by user", ctx.user_skipped.len())
        } else {
            format!("{total_skipped} skipped")
        };
        headline = headline.fact_toned(Tone::Caution, label);
    }
    if outcome.iterations > 1 {
        headline = headline.fact(format!("{} cascade passes", outcome.iterations));
    }
    headline = headline.edge(format!("{elapsed_ms} ms"));

    let mut doc = Doc::new().with(headline);

    let line_counts = parse_diff_line_counts(&outcome.unified_diff);
    let mut notes_by_file: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in &outcome.applied {
        let mut touched: Vec<String> = f
            .ops
            .iter()
            .map(|op| op.path().as_str().to_string())
            .collect();
        touched.sort();
        touched.dedup();
        for p in touched {
            notes_by_file.entry(p).or_default().push(f.title.clone());
        }
    }

    let mut all_files: Vec<(&ProjectPath, bool)> = outcome
        .files_modified
        .iter()
        .map(|p| (p, false))
        .chain(outcome.files_deleted.iter().map(|p| (p, true)))
        .collect();
    all_files.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));

    if !all_files.is_empty() {
        let mut diffstat = Diffstat::new();
        for (path, is_deleted) in all_files {
            let (added, removed) = line_counts.get(path.as_str()).copied().unwrap_or((0, 0));
            let mut row = FileRow::new(path.as_str(), added, removed);
            if is_deleted {
                row = row.with_note("deleted unused file");
            } else if let Some(titles) = notes_by_file.get(path.as_str()) {
                let summary = if titles.len() == 1 {
                    titles[0].clone()
                } else {
                    format!("{} ({} fixes)", titles[0], titles.len())
                };
                let note = match ctx.manifest_labels.get(path) {
                    Some(label) => format!("{label} · {summary}"),
                    None => summary,
                };
                row = row.with_note(note);
            } else if let Some(label) = ctx.manifest_labels.get(path) {
                row = row.with_note(*label);
            }
            diffstat = diffstat.file(row);
        }
        doc = doc
            .with(Block::Heading("changed files".to_string()))
            .with(diffstat);
    } else if outcome.applied.is_empty() && total_skipped == 0 {
        doc = doc.with(Noted::new(Mark::Done, "no eligible fixes"));
    }

    let mut skipped_items = Vec::new();
    for s in &outcome.skipped {
        skipped_items.push(format!("{} — {}", s.title, s.reason));
    }
    for f in &ctx.gated_unsafe {
        let path = fix_primary_path(f);
        if path.is_empty() {
            skipped_items.push(format!("{} (requires --unsafe)", f.title));
        } else {
            skipped_items.push(format!("{path}  {} (requires --unsafe)", f.title));
        }
    }
    for (path, title) in &ctx.user_skipped {
        skipped_items.push(format!("{path}  {title} (skipped)"));
    }
    if !skipped_items.is_empty() {
        doc = doc
            .with(Block::Heading(format!("skipped ({})", skipped_items.len())))
            .with(Marked::new(Mark::Caution, skipped_items));
    }

    if (depth.reaches(Depth::Full) || outcome.dry_run) && !outcome.unified_diff.trim().is_empty() {
        let mut code = Code::whole(
            "diff",
            Some("unified diff".to_string()),
            &outcome.unified_diff,
        );
        if !depth.reaches(Depth::Full) {
            code = code.cut(40, "run with --full for complete diff");
        }
        doc = doc.with(Block::Heading("diff".to_string())).with(code);
    }

    let mut next = Next::new();
    if outcome.dry_run && !outcome.applied.is_empty() {
        let apply_note = if ctx.include_unsafe {
            "apply planned fixes"
        } else {
            "apply planned safe fixes"
        };
        next = next
            .step("kndo fix", apply_note)
            .step("kndo fix -i", "review and apply each fix interactively");
    } else if !outcome.applied.is_empty() {
        next = next
            .step("git diff", "review applied edits")
            .step("kndo check", "verify remaining findings");
    }
    if !ctx.gated_unsafe.is_empty() {
        next = next.step(
            "kndo fix --unsafe --dry-run",
            format!(
                "preview {}",
                counted(ctx.gated_unsafe.len(), "remaining unsafe fix")
            ),
        );
    }
    if outcome
        .skipped
        .iter()
        .any(|s| s.reason.contains("--cascade"))
    {
        next = next.step(
            "kndo fix --cascade",
            "re-run iteratively to resolve overlapping edits",
        );
    }
    if !next.steps.is_empty() {
        doc = doc.with(next);
    }

    doc
}

/// Build a [`DiffFix`] card payload from a planned [`Fix`] and its [`FixPreview`].
pub fn build_diff_fix(
    index: usize,
    total: usize,
    fix: &Fix,
    preview: &FixPreview,
    finding: Option<&Finding>,
) -> DiffFix {
    let mut df = DiffFix::new(&fix.title, preview.path.as_str(), &preview.proposed)
        .header("kndo fix")
        .progress(index + 1, total)
        .safe(fix.safety == FixSafety::Safe)
        .start_line(preview.start_line);

    if let Some(line) = preview.line {
        df = df.line(line);
    }
    if let Some(reason) = concise_reason(fix, preview, finding) {
        df = df.reason(reason);
    }
    if let Some(existing) = &preview.existing {
        df = df.existing(existing.clone());
    }
    if let Some(detail) = preview.verification.verified_detail() {
        df = df.verified(detail);
    }
    df
}

/// Drive interactive `kndo fix -i` confirmation over `surco_cli::interact::DiffReviewer`.
pub fn review_fixes_interactively<H: PromptHost + ?Sized>(
    host: &mut H,
    items: &[(Fix, DiffFix)],
) -> Result<InteractiveReview, String> {
    if items.is_empty() {
        return Ok(InteractiveReview::default());
    }
    if !host.is_attended() {
        return Err(
            "interactive fix review (`kndo fix -i`) requires an interactive terminal (use `--dry-run` to preview or omit `-i` to apply safe fixes)".to_string(),
        );
    }

    let mut review = InteractiveReview::default();
    let mut auto_accept_safe = false;

    for (idx, (fix, diff_fix)) in items.iter().enumerate() {
        if auto_accept_safe && fix.safety == FixSafety::Safe {
            review.chosen.push(fix.clone());
            continue;
        }

        let remaining_safe = items[idx + 1..]
            .iter()
            .filter(|(f, _)| f.safety == FixSafety::Safe)
            .count();
        let allow_all = fix.safety == FixSafety::Safe && remaining_safe > 0;
        let mut reviewer = DiffReviewer::new(diff_fix.clone()).allow_apply_all(allow_all);

        let decision = match hold(host, &mut reviewer) {
            Ok(decision) => decision,
            Err(NoAnswer::Declined) => {
                review.chosen.clear();
                review.user_skipped.clear();
                review.cancelled = true;
                return Ok(review);
            }
            Err(NoAnswer::Interrupted) => {
                return Err("interactive fix review interrupted".to_string());
            }
            Err(NoAnswer::Unreadable(err)) => {
                return Err(format!("interactive fix review failed: {err}"));
            }
            Err(NoAnswer::Failed(msg)) => {
                return Err(format!("interactive fix review failed: {msg}"));
            }
        };

        if let Ok((columns, _)) = host.size() {
            let look = host.look(columns);
            let noted = match decision.action {
                DiffAction::Apply => Noted::new(Mark::Done, format!("applied {}", diff_fix.path)),
                DiffAction::Skip => Noted::new(Mark::Skipped, format!("skipped {}", diff_fix.path)),
                DiffAction::ApplyAllSafe => Noted::new(
                    Mark::Done,
                    format!("applied {} and remaining safe fixes", diff_fix.path),
                ),
                DiffAction::Quit => Noted::new(Mark::Caution, "stopped interactive review"),
            };
            let _ = emit_noted(host, &noted, &look);
        }

        match decision.action {
            DiffAction::Apply => {
                review.chosen.push(fix.clone());
            }
            DiffAction::Skip => {
                review
                    .user_skipped
                    .push((ProjectPath::new(&diff_fix.path), fix.title.clone()));
            }
            DiffAction::ApplyAllSafe => {
                review.chosen.push(fix.clone());
                auto_accept_safe = true;
            }
            DiffAction::Quit => {
                for (rem_fix, rem_df) in &items[idx..] {
                    if auto_accept_safe && rem_fix.safety == FixSafety::Safe {
                        review.chosen.push(rem_fix.clone());
                    } else {
                        review
                            .user_skipped
                            .push((ProjectPath::new(&rem_df.path), rem_fix.title.clone()));
                    }
                }
                review.quit_early = true;
                break;
            }
        }
    }

    Ok(review)
}

fn concise_reason(fix: &Fix, preview: &FixPreview, finding: Option<&Finding>) -> Option<String> {
    let base = match finding {
        Some(f) if !f.message.trim().is_empty() => truncate_chars(f.message.trim(), 72),
        _ => fix.check.as_str().to_string(),
    };
    let extra = if preview.files_touched > 1 {
        Some(format!("{} files", preview.files_touched))
    } else if preview.edits_count > 1 {
        Some(format!("{} edits", preview.edits_count))
    } else {
        None
    };
    Some(match extra {
        Some(tag) => format!("{base}; {tag}"),
        None => base,
    })
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

fn fix_primary_path(fix: &Fix) -> &str {
    fix.ops
        .first()
        .map(|op| op.path().as_str())
        .unwrap_or_default()
}

fn parse_hunk_header(line: &str) -> Option<(usize, usize)> {
    let rest = line.strip_prefix("@@ -")?;
    let (old_part, after_old) = rest.split_once(" +")?;
    let (new_part, _) = after_old.split_once(" @@")?;
    let old_cnt = old_part
        .split_once(',')
        .map_or(Some(1), |(_, c)| c.parse::<usize>().ok())?;
    let new_cnt = new_part
        .split_once(',')
        .map_or(Some(1), |(_, c)| c.parse::<usize>().ok())?;
    Some((old_cnt, new_cnt))
}

fn parse_diff_line_counts(unified_diff: &str) -> BTreeMap<String, (u64, u64)> {
    let mut counts: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut current: Option<String> = None;
    let mut in_hunk: Option<(usize, usize)> = None;

    for line in unified_diff.lines() {
        if let Some((ref mut old_rem, ref mut new_rem)) = in_hunk {
            if line.starts_with('\\') {
                continue;
            }
            if let Some(ref path) = current {
                let entry = counts.entry(path.clone()).or_insert((0, 0));
                if line.starts_with('+') {
                    entry.0 += 1;
                    *new_rem = new_rem.saturating_sub(1);
                } else if line.starts_with('-') {
                    entry.1 += 1;
                    *old_rem = old_rem.saturating_sub(1);
                } else {
                    *old_rem = old_rem.saturating_sub(1);
                    *new_rem = new_rem.saturating_sub(1);
                }
            } else {
                if line.starts_with('+') {
                    *new_rem = new_rem.saturating_sub(1);
                } else if line.starts_with('-') {
                    *old_rem = old_rem.saturating_sub(1);
                } else {
                    *old_rem = old_rem.saturating_sub(1);
                    *new_rem = new_rem.saturating_sub(1);
                }
            }
            if *old_rem == 0 && *new_rem == 0 {
                in_hunk = None;
            }
            continue;
        }

        if let Some(rest) = line.strip_prefix("--- ") {
            let p = rest.strip_prefix("a/").unwrap_or(rest).trim();
            if p != "/dev/null" {
                current = Some(p.to_string());
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("+++ ") {
            let p = rest.strip_prefix("b/").unwrap_or(rest).trim();
            if p != "/dev/null" {
                current = Some(p.to_string());
            }
            continue;
        }
        if let Some(hunk) = parse_hunk_header(line) {
            if hunk != (0, 0) {
                in_hunk = Some(hunk);
            }
            continue;
        }
    }

    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::{DocSurface, render_doc};
    use kndo::{
        Check, FileOp, FixOptions, FixVerification, Kndo, SkippedFix, Span, Subject, TextEdit,
    };
    use surco_cli::interact::MockHost;
    use surco_cli::{ColorWhen, Terminal};
    use surco_core::{Glyphs, InAscii, Look, Stroke, Surface, Width};
    use surco_test::TestDriver;

    fn sample_ts_workspace() -> kndo::Workspace {
        Kndo::from_memory([
            (
                "package.json",
                r#"{
  "name": "demo",
  "private": true,
  "main": "src/entry.ts",
  "dependencies": {
    "chalk": "^5.0.0",
    "left-pad": "^1.3.0"
  }
}
"#,
            ),
            (
                "src/entry.ts",
                r#"import chalk from "chalk";
import { roundCents } from "./calc";

console.log(chalk.green("ok"), roundCents(1.234));
"#,
            ),
            (
                "src/calc.ts",
                r#"// Internal rounding helper
export function roundCents(n: number): number {
  return Math.round(n * 100) / 100;
}
export function helperUsed(): number {
  return roundCents(2);
}
"#,
            ),
            (
                "src/dead.ts",
                r#"export function neverCalled(): number {
  return 42;
}
"#,
            ),
        ])
        .expect("workspace")
    }

    #[test]
    fn inspect_fix_produces_treesitter_manifest_rejected_and_delete_previews() {
        let ws = sample_ts_workspace();
        let report = ws.check(kndo::analyze::CheckOptions::default());
        let finding_by_id: BTreeMap<_, _> = report.findings.iter().map(|f| (&f.id, f)).collect();
        let fixes = ws
            .plan_fixes_for_report(
                &report,
                &FixOptions {
                    include_unsafe: true,
                    ..FixOptions::default()
                },
            )
            .expect("plan fixes");

        let mut saw_ts = false;
        let mut saw_manifest = false;
        let mut saw_delete = false;

        for f in &fixes {
            let preview = ws.inspect_fix(f).expect("inspect fix");
            let df = build_diff_fix(
                0,
                fixes.len(),
                f,
                &preview,
                finding_by_id.get(&f.finding_id).copied(),
            );
            assert_eq!(df.header.as_deref(), Some("kndo fix"));
            match &preview.verification {
                FixVerification::TreeSitter {
                    language_id,
                    after_errors,
                    ..
                } => {
                    assert_eq!(*language_id, "typescript");
                    assert_eq!(*after_errors, 0);
                    assert_eq!(
                        preview.verification.verified_detail().as_deref(),
                        Some("tree-sitter-typescript: 0 errors")
                    );
                    saw_ts = true;
                }
                FixVerification::ManifestValid { label } => {
                    assert_eq!(*label, "JSON valid");
                    assert_eq!(
                        preview.verification.verified_detail().as_deref(),
                        Some("JSON valid")
                    );
                    saw_manifest = true;
                }
                FixVerification::NotApplicable => {
                    if matches!(f.ops.first(), Some(FileOp::DeleteFile { .. })) {
                        assert!(preview.proposed.is_empty());
                        assert!(preview.existing.is_some());
                        saw_delete = true;
                    }
                }
                FixVerification::Rejected { reason } => {
                    panic!("unexpected rejection for valid fix: {reason}");
                }
            }
        }
        assert!(saw_ts, "expected Tree-sitter verified TS fix");
        assert!(saw_manifest, "expected JSON valid manifest fix");
        assert!(saw_delete, "expected DeleteFile fix preview");

        // Construct a fix that breaks TypeScript syntax and verify Rejected
        let bad_fix = Fix {
            finding_id: kndo::FindingId::derive(
                Check::Unused,
                None,
                &Subject::File {
                    path: ProjectPath::new("src/calc.ts"),
                },
            ),
            check: Check::Unused,
            title: "broken edit".to_string(),
            safety: FixSafety::Safe,
            ops: vec![FileOp::Edit(TextEdit {
                path: ProjectPath::new("src/calc.ts"),
                span: Span::new(26, 42),
                replacement: "(((".to_string(),
            })],
        };
        let bad_preview = ws.inspect_fix(&bad_fix).expect("inspect bad fix");
        assert!(matches!(
            bad_preview.verification,
            FixVerification::Rejected { .. }
        ));
        assert!(bad_preview.verification.verified_detail().is_none());
    }

    #[test]
    fn parse_diff_line_counts_handles_double_dash_and_plus_code_lines() {
        let diff = "\
--- a/src/query.sql
+++ b/src/query.sql
@@ -1,3 +1,3 @@
 SELECT 1;
--- legacy SQL comment
+++ added marker line
 SELECT 2;
";
        let counts = parse_diff_line_counts(diff);
        assert_eq!(counts.get("src/query.sql"), Some(&(1, 1)));
        assert_eq!(counts.len(), 1);
    }

    #[test]
    fn fix_outcome_doc_with_ctx_renders_truthful_summary_across_formats() {
        let mut manifest_labels = BTreeMap::new();
        manifest_labels.insert(ProjectPath::new("package.json"), "JSON valid");
        let outcome = FixOutcome {
            dry_run: false,
            iterations: 2,
            applied: vec![Fix {
                finding_id: kndo::FindingId::derive(
                    Check::UnusedDependency,
                    None,
                    &Subject::Dependency {
                        unit: "demo".into(),
                        package: "left-pad".into(),
                    },
                ),
                check: Check::UnusedDependency,
                title: "rm `left-pad`".to_string(),
                safety: FixSafety::Unsafe,
                ops: vec![FileOp::Edit(TextEdit {
                    path: ProjectPath::new("package.json"),
                    span: Span::new(0, 1),
                    replacement: String::new(),
                })],
            }],
            skipped: vec![SkippedFix {
                finding_id: kndo::FindingId::derive(
                    Check::Unused,
                    None,
                    &Subject::File {
                        path: ProjectPath::new("src/a.ts"),
                    },
                ),
                title: "remove `foo`".to_string(),
                reason: "overlaps another edit in `src/a.ts` (re-run with --cascade)".to_string(),
            }],
            files_modified: vec![ProjectPath::new("package.json")],
            files_deleted: vec![],
            unified_diff: "--- a/package.json\n+++ b/package.json\n@@ -4,1 +4,0 @@\n-    \"left-pad\": \"^1.3.0\"\n".to_string(),
        };
        let ctx = FixSummaryCtx {
            include_unsafe: false,
            gated_unsafe: vec![Fix {
                finding_id: kndo::FindingId::derive(
                    Check::UnusedDependency,
                    None,
                    &Subject::Dependency {
                        unit: "demo".into(),
                        package: "chalk".into(),
                    },
                ),
                check: Check::UnusedDependency,
                title: "remove unused dep `chalk`".to_string(),
                safety: FixSafety::Unsafe,
                ops: vec![FileOp::Edit(TextEdit {
                    path: ProjectPath::new("package.json"),
                    span: Span::new(0, 1),
                    replacement: String::new(),
                })],
            }],
            user_skipped: vec![(
                ProjectPath::new("src/calc.ts"),
                "unexport `helper`".to_string(),
            )],
            manifest_labels,
        };

        let doc = fix_outcome_doc_with_ctx(&outcome, 68, Depth::Full, &ctx);
        for surface in [DocSurface::Text, DocSurface::Markdown, DocSurface::Html] {
            let out = render_doc(&doc, surface, ColorWhen::Never, "kndo fix");
            assert!(out.contains("applied 1 safe fix"), "{out}");
            assert!(out.contains("2 cascade passes"), "{out}");
            assert!(out.contains("JSON valid"), "{out}");
            assert!(out.contains("requires --unsafe"), "{out}");
            assert!(out.contains("kndo fix --unsafe --dry-run"), "{out}");
            assert!(out.contains("kndo fix --cascade"), "{out}");
        }
    }

    fn make_test_items() -> Vec<(Fix, DiffFix)> {
        let f1 = Fix {
            finding_id: kndo::FindingId::derive(
                Check::InternalOnly,
                None,
                &Subject::File {
                    path: ProjectPath::new("src/orders/calc.ts"),
                },
            ),
            check: Check::InternalOnly,
            title: "Remove unused export keyword from `roundCents`".to_string(),
            safety: FixSafety::Safe,
            ops: vec![FileOp::Edit(TextEdit {
                path: ProjectPath::new("src/orders/calc.ts"),
                span: Span::new(0, 7),
                replacement: String::new(),
            })],
        };
        let df1 = DiffFix::new(
            &f1.title,
            "src/orders/calc.ts",
            "// Internal rounding helper\nfunction roundCents(n: number): number {\n  return Math.round(n * 100) / 100;\n}",
        )
        .header("kndo fix")
        .progress(1, 3)
        .safe(true)
        .line(19)
        .start_line(18)
        .reason("only used inside this file")
        .existing("// Internal rounding helper\nexport function roundCents(n: number): number {\n  return Math.round(n * 100) / 100;\n}")
        .verified("tree-sitter-typescript: 0 errors");

        let f2 = Fix {
            finding_id: kndo::FindingId::derive(
                Check::Unused,
                None,
                &Subject::File {
                    path: ProjectPath::new("src/auth/legacy.ts"),
                },
            ),
            check: Check::Unused,
            title: "Remove unused function `deadFn`".to_string(),
            safety: FixSafety::Safe,
            ops: vec![FileOp::Edit(TextEdit {
                path: ProjectPath::new("src/auth/legacy.ts"),
                span: Span::new(0, 10),
                replacement: String::new(),
            })],
        };
        let df2 = DiffFix::new(&f2.title, "src/auth/legacy.ts", "")
            .header("kndo fix")
            .progress(2, 3)
            .safe(true)
            .line(10)
            .start_line(10)
            .reason("never referenced")
            .existing("export function deadFn() { return 1; }")
            .verified("tree-sitter-typescript: 0 errors");

        let f3 = Fix {
            finding_id: kndo::FindingId::derive(
                Check::UnusedDependency,
                None,
                &Subject::Dependency {
                    unit: "demo".into(),
                    package: "moment".into(),
                },
            ),
            check: Check::UnusedDependency,
            title: "Remove unused dependency `moment`".to_string(),
            safety: FixSafety::Unsafe,
            ops: vec![FileOp::Edit(TextEdit {
                path: ProjectPath::new("package.json"),
                span: Span::new(0, 10),
                replacement: String::new(),
            })],
        };
        let df3 = DiffFix::new(&f3.title, "package.json", "")
            .header("kndo fix")
            .progress(3, 3)
            .safe(false)
            .line(8)
            .start_line(8)
            .reason("declared but never imported")
            .existing("    \"moment\": \"^2.30.1\",")
            .verified("JSON valid");

        vec![(f1, df1), (f2, df2), (f3, df3)]
    }

    #[test]
    fn diff_reviewer_renders_card_and_ascii_via_test_driver() {
        let items = make_test_items();
        let reviewer = DiffReviewer::new(items[0].1.clone()).allow_apply_all(true);
        let driver = TestDriver::interact(reviewer, 96, 26).expect("interact driver");
        driver.check_contains("kndo fix").expect("header");
        driver.check_contains("needs you").expect("pill");
        driver
            .check_contains("src/orders/calc.ts:19")
            .expect("location");
        driver
            .check_contains("tree-sitter-typescript: 0 errors")
            .expect("verification");
        driver
            .check_contains("apply all")
            .expect("apply all option");

        let ascii_host = MockHost::new(90, 26)
            .with_look(Look {
                glyphs: Glyphs::Ascii,
                ..Look::default()
            })
            .with_attended(true);
        let reviewer_ascii = DiffReviewer::new(items[0].1.clone()).allow_apply_all(true);
        let ascii_driver =
            TestDriver::interact_with_host(reviewer_ascii, ascii_host).expect("ascii driver");
        ascii_driver.check_ascii().expect("pure ASCII card");
    }

    #[test]
    fn review_fixes_interactively_handles_y_n_a_q_esc_ctrl_c_eof_and_unattended() {
        let items = make_test_items();

        // Unattended non-TTY returns error
        let mut unattended = MockHost::new(90, 26).with_attended(false);
        let err = review_fixes_interactively(&mut unattended, &items).unwrap_err();
        assert!(err.contains("requires an interactive terminal"), "{err}");

        // Empty items returns cleanly even when unattended
        let empty = review_fixes_interactively(&mut unattended, &[]).expect("empty ok");
        assert!(empty.chosen.is_empty());
        assert!(!empty.cancelled);

        // `y`, `n`, `y` across safe + unsafe
        let mut host_yny = MockHost::new(96, 26);
        host_yny.push_strokes([
            Stroke::Insert('y'),
            Stroke::Insert('n'),
            Stroke::Insert('y'),
        ]);
        let run_yny = TestDriver::run_interact(host_yny, |h| {
            Ok(review_fixes_interactively(h, &items).expect("yny"))
        })
        .expect("run yny");
        assert_eq!(run_yny.scrollback().len(), 3);
        let res_yny = run_yny.into_result().expect("yny result");
        assert_eq!(res_yny.chosen.len(), 2);
        assert_eq!(res_yny.user_skipped.len(), 1);

        // `a` on Safe item 1 auto-accepts Safe item 2, then prompts on Unsafe item 3 (`n`)
        let mut host_a_n = MockHost::new(96, 26);
        host_a_n.push_strokes([Stroke::Insert('a'), Stroke::Insert('n')]);
        let run_a_n = TestDriver::run_interact(host_a_n, |h| {
            Ok(review_fixes_interactively(h, &items).expect("a then n"))
        })
        .expect("run a_n");
        let res_a_n = run_a_n.into_result().expect("a_n result");
        assert_eq!(res_a_n.chosen.len(), 2);
        assert_eq!(res_a_n.user_skipped.len(), 1);
        assert_eq!(res_a_n.user_skipped[0].0.as_str(), "package.json");

        // `y` then `q` applies first and skips remaining 2
        let mut host_yq = MockHost::new(96, 26);
        host_yq.push_strokes([Stroke::Insert('y'), Stroke::Insert('q')]);
        let res_yq = review_fixes_interactively(&mut host_yq, &items).expect("yq");
        assert_eq!(res_yq.chosen.len(), 1);
        assert_eq!(res_yq.user_skipped.len(), 2);
        assert!(res_yq.quit_early);

        // `Esc` (`Stroke::Decline`) cancels with zero chosen
        let mut host_esc = MockHost::new(96, 26);
        host_esc.push_strokes([Stroke::Insert('y'), Stroke::Decline]);
        let res_esc = review_fixes_interactively(&mut host_esc, &items).expect("esc");
        assert!(res_esc.cancelled);
        assert!(res_esc.chosen.is_empty());

        // `Ctrl-C` (`Stroke::Interrupt`) aborts with error
        let mut host_int = MockHost::new(96, 26);
        host_int.push_stroke(Stroke::Interrupt);
        let err_int = review_fixes_interactively(&mut host_int, &items).unwrap_err();
        assert!(err_int.contains("interrupted"), "{err_int}");

        // UnexpectedEof returns error
        let mut host_eof = MockHost::new(96, 26).with_eof_on_empty(true);
        let err_eof = review_fixes_interactively(&mut host_eof, &items).unwrap_err();
        assert!(err_eof.contains("failed"), "{err_eof}");
    }

    #[test]
    fn review_fixes_interactively_a_then_q_applies_trailing_safe_and_skips_unsafe() {
        let mut items = make_test_items();
        // Reorder to [Safe, Unsafe, Safe]
        items.swap(1, 2);
        assert_eq!(items[0].0.safety, FixSafety::Safe);
        assert_eq!(items[1].0.safety, FixSafety::Unsafe);
        assert_eq!(items[2].0.safety, FixSafety::Safe);

        // `a` on Safe[0], then `q` on Unsafe[1] -> both Safe items chosen, Unsafe[1] skipped
        let mut host_aq = MockHost::new(96, 26);
        host_aq.push_strokes([Stroke::Insert('a'), Stroke::Insert('q')]);
        let run_aq = TestDriver::run_interact(host_aq, |h| {
            Ok(review_fixes_interactively(h, &items).expect("a then q"))
        })
        .expect("run a_q");
        let res_aq = run_aq.into_result().expect("a_q result");
        assert!(res_aq.quit_early);
        assert!(!res_aq.cancelled);
        assert_eq!(res_aq.chosen.len(), 2);
        assert_eq!(res_aq.chosen[0].title, items[0].0.title);
        assert_eq!(res_aq.chosen[1].title, items[2].0.title);
        assert_eq!(res_aq.user_skipped.len(), 1);
        assert_eq!(res_aq.user_skipped[0].0.as_str(), "package.json");
        assert_eq!(res_aq.chosen.len() + res_aq.user_skipped.len(), items.len());

        // `y` on Safe[0], then `q` on Unsafe[1] -> only Safe[0] chosen; Unsafe[1] and Safe[2] skipped
        let mut host_yq = MockHost::new(96, 26);
        host_yq.push_strokes([Stroke::Insert('y'), Stroke::Insert('q')]);
        let res_yq = review_fixes_interactively(&mut host_yq, &items).expect("y then q");
        assert!(res_yq.quit_early);
        assert_eq!(res_yq.chosen.len(), 1);
        assert_eq!(res_yq.user_skipped.len(), 2);

        // `a` on Safe[0], then `Esc` on Unsafe[1] -> cancelled, 0 chosen
        let mut host_a_esc = MockHost::new(96, 26);
        host_a_esc.push_strokes([Stroke::Insert('a'), Stroke::Decline]);
        let res_a_esc = review_fixes_interactively(&mut host_a_esc, &items).expect("a then esc");
        assert!(res_a_esc.cancelled);
        assert!(res_a_esc.chosen.is_empty());
        assert!(res_a_esc.user_skipped.is_empty());

        // `a` on Safe[0], then `Ctrl-C` on Unsafe[1] -> interrupted error
        let mut host_a_int = MockHost::new(96, 26);
        host_a_int.push_strokes([Stroke::Insert('a'), Stroke::Interrupt]);
        let err_a_int = review_fixes_interactively(&mut host_a_int, &items).unwrap_err();
        assert!(err_a_int.contains("interrupted"), "{err_a_int}");
    }

    #[test]
    fn diffstat_preserves_manifest_validation_labels_at_80_columns() {
        let mut manifest_labels = BTreeMap::new();
        manifest_labels.insert(ProjectPath::new("Cargo.toml"), "TOML valid");
        manifest_labels.insert(ProjectPath::new("pyproject.toml"), "TOML valid");
        manifest_labels.insert(ProjectPath::new("package.json"), "JSON valid");

        let mk_fix = |path: &str, pkg: &str| Fix {
            finding_id: kndo::FindingId::derive(
                Check::UnusedDependency,
                None,
                &Subject::Dependency {
                    unit: "demo".into(),
                    package: pkg.into(),
                },
            ),
            check: Check::UnusedDependency,
            title: format!("remove unused dependency `{pkg}` from `{path}`"),
            safety: FixSafety::Unsafe,
            ops: vec![FileOp::Edit(TextEdit {
                path: ProjectPath::new(path),
                span: Span::new(0, 1),
                replacement: String::new(),
            })],
        };

        let outcome = FixOutcome {
            dry_run: true,
            iterations: 1,
            applied: vec![
                mk_fix("Cargo.toml", "unused_crate"),
                mk_fix("pyproject.toml", "requests"),
                mk_fix("package.json", "left-pad"),
            ],
            skipped: vec![],
            files_modified: vec![
                ProjectPath::new("Cargo.toml"),
                ProjectPath::new("pyproject.toml"),
                ProjectPath::new("package.json"),
            ],
            files_deleted: vec![],
            unified_diff: "\
--- a/Cargo.toml
+++ b/Cargo.toml
@@ -4,1 +4,0 @@
-unused_crate = \"0.1\"
--- a/pyproject.toml
+++ b/pyproject.toml
@@ -4,1 +4,0 @@
-    \"requests\",
--- a/package.json
+++ b/package.json
@@ -4,1 +4,0 @@
-    \"left-pad\": \"^1.3.0\"
"
            .to_string(),
        };
        let ctx = FixSummaryCtx {
            include_unsafe: true,
            gated_unsafe: vec![],
            user_skipped: vec![],
            manifest_labels,
        };

        let doc = fix_outcome_doc_with_ctx(&outcome, 12, Depth::Glance, &ctx);

        for glyphs in [Glyphs::Unicode, Glyphs::Ascii] {
            let look = Look {
                width: Width::exact(80),
                glyphs,
                ..Look::default()
            };
            let term = Terminal::on(look);
            let rendered = if glyphs == Glyphs::Ascii {
                term.draw(&doc.in_ascii())
            } else {
                term.draw(&doc)
            };
            let cargo_line = rendered
                .lines()
                .find(|l| l.contains("Cargo.toml"))
                .expect("Cargo.toml line");
            assert!(
                cargo_line.contains("TOML valid"),
                "expected TOML valid in 80-col Cargo.toml row: {cargo_line}"
            );
            let py_line = rendered
                .lines()
                .find(|l| l.contains("pyproject.toml"))
                .expect("pyproject.toml line");
            assert!(
                py_line.contains("TOML valid"),
                "expected TOML valid in 80-col pyproject.toml row: {py_line}"
            );
            let npm_line = rendered
                .lines()
                .find(|l| l.contains("package.json"))
                .expect("package.json line");
            assert!(
                npm_line.contains("JSON valid"),
                "expected JSON valid in 80-col package.json row: {npm_line}"
            );
        }
    }
}
