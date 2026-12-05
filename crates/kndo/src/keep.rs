//! Keep a finding: write the inline `kndo-ignore` comment that says a reader
//! looked at it and chose to leave the code as it is.
//!
//! The comment goes on a new line of its own above the finding's first line,
//! indented like that line, so the analyzer reads it as the line before the
//! finding. A whole-file finding is refused, though the analyzer would read
//! line 1 for it: a comment there would also keep whatever is declared on
//! line 2, and the reader could not tell the two apart. A finding whose line
//! above already holds a `kndo-ignore` comment is refused too: a new line
//! between that comment and its code would cut the older keep off.
//!
//! The edit runs through the autofix writer ([`crate::fix::apply_selected_fixes`])
//! after three checks on the edited bytes, any of which refuses the keep and
//! writes nothing: the grammar reads the new text as a comment and not as
//! part of a string, kndo reads it back as a suppression for this finding on
//! that line, and the writer's syntax guard finds no more parse errors than
//! before.

use crate::Workspace;
use crate::fix::{apply_selected_fixes, language_for_path};
use kndo_model::{
    Check, FileOp, Finding, FindingId, Fix, FixOutcome, FixSafety, ProjectPath, Span, TextEdit,
};
use kndo_syntax::Comment;
use kndo_syntax::unread::collect_suppressions;
use smol_str::SmolStr;
use std::fmt;

/// Where the comment that keeps one finding goes, before the reader gives a
/// reason. Made by [`Workspace::plan_keep`], written by [`Workspace::apply_keep`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeepPlan {
    finding_id: FindingId,
    check: Check,
    path: ProjectPath,
    line: u32,
    offset: u32,
    indent: String,
    newline: &'static str,
    comment: Comment,
    category: SmolStr,
}

/// Why kndo writes no keep comment for a finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeepRefused {
    /// The finding has no line in a file a comment can go above: a
    /// dependency in a manifest, a whole file, a directory, a unit.
    NoLine,
    /// kndo writes no comments in this file's language.
    NoComment { path: ProjectPath },
    /// The line above already holds a `kndo-ignore` comment, which a new
    /// line under it would cut off from the code it keeps.
    CommentAbove { line: u32, category: SmolStr },
    /// The reason is empty, spans lines, or would end the comment.
    Reason(String),
    /// The edited file failed a check, or could not be read or written.
    Unverified(String),
}

impl fmt::Display for KeepRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoLine => f.write_str("this finding has no line a comment can go above"),
            Self::NoComment { path } => write!(f, "kndo writes no comments in `{path}`"),
            Self::CommentAbove { line, category } => write!(
                f,
                "line {line} already holds a `kndo-ignore` comment: add `{category}` to its list"
            ),
            Self::Reason(why) | Self::Unverified(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for KeepRefused {}

impl KeepPlan {
    /// The file the comment goes in.
    pub fn path(&self) -> &ProjectPath {
        &self.path
    }

    /// The 1-based line the comment takes; the code below moves down one.
    pub fn line(&self) -> u32 {
        self.line
    }

    /// The comment as written for `reason`, without its indent:
    /// `// kndo-ignore: unused -- why it stays`.
    pub fn comment(&self, reason: &str) -> String {
        let closes = self
            .comment
            .closes
            .map(|c| format!(" {c}"))
            .unwrap_or_default();
        format!(
            "{} kndo-ignore: {} -- {}{closes}",
            self.comment.opens,
            self.category,
            reason.trim()
        )
    }

    /// Refuses a reason that is empty, spans lines, or would end the comment.
    fn validate_reason(&self, reason: &str) -> Result<(), KeepRefused> {
        let reason = reason.trim();
        if reason.is_empty() {
            return Err(KeepRefused::Reason("a keep needs a reason".to_string()));
        }
        if reason.contains(['\n', '\r']) {
            return Err(KeepRefused::Reason("a reason is one line".to_string()));
        }
        if let Some(closes) = self.comment.closes
            && reason.contains(closes)
        {
            return Err(KeepRefused::Reason(format!(
                "a reason cannot hold `{closes}`, which ends the comment"
            )));
        }
        Ok(())
    }
}

/// A file may open with this mark; the comment for line 1 goes after it.
const BYTE_ORDER_MARK: char = '\u{feff}';

/// How the first line of `text` that ends, ends.
fn newline_of(text: &str) -> Option<&'static str> {
    let end = text.find('\n')?;
    Some(if text[..end].ends_with('\r') {
        "\r\n"
    } else {
        "\n"
    })
}

/// Where the comment keeping `finding` goes, or why there is none.
pub(crate) fn plan_keep(ws: &Workspace, finding: &Finding) -> Result<KeepPlan, KeepRefused> {
    let (Some(path), Some(lines)) = (finding.subject.path(), finding.lines) else {
        return Err(KeepRefused::NoLine);
    };
    let comment = language_for_path(ws, path)
        .and_then(|l| l.comment())
        .ok_or_else(|| KeepRefused::NoComment { path: path.clone() })?;
    let source = ws
        .source
        .read_file(path)
        .map_err(|e| KeepRefused::Unverified(format!("cannot read `{path}`: {e}")))?;
    let category = finding
        .rule_id
        .clone()
        .unwrap_or_else(|| SmolStr::new(finding.check.as_str()));
    if let Some(above) = collect_suppressions(&source)
        .iter()
        .find(|s| s.line + 1 == lines.start)
    {
        return Err(KeepRefused::CommentAbove {
            line: above.line,
            category,
        });
    }
    let text = String::from_utf8_lossy(&source);
    let mut at = 0usize;
    let mut found = None;
    for (n, line) in text.split_inclusive('\n').enumerate() {
        if n + 1 == lines.start as usize {
            found = Some(line);
            break;
        }
        at += line.len();
    }
    let mut line = found.ok_or(KeepRefused::NoLine)?;
    if let Some(after_mark) = line.strip_prefix(BYTE_ORDER_MARK).filter(|_| at == 0) {
        at = BYTE_ORDER_MARK.len_utf8();
        line = after_mark;
    }
    let indent: String = line
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    Ok(KeepPlan {
        finding_id: finding.id.clone(),
        check: finding.check,
        path: path.clone(),
        line: lines.start,
        offset: at as u32,
        indent,
        newline: newline_of(line)
            .or_else(|| newline_of(&text))
            .unwrap_or("\n"),
        comment,
        category,
    })
}

/// Check the edit `plan` makes with `reason`, then write it.
pub(crate) fn apply_keep(
    ws: &Workspace,
    plan: &KeepPlan,
    reason: &str,
) -> Result<FixOutcome, KeepRefused> {
    plan.validate_reason(reason)?;
    let comment = plan.comment(reason);
    let written = format!("{}{comment}{}", plan.indent, plan.newline);
    let language = language_for_path(ws, &plan.path).ok_or_else(|| KeepRefused::NoComment {
        path: plan.path.clone(),
    })?;
    let mut after = ws
        .source
        .read_file(&plan.path)
        .map_err(|e| KeepRefused::Unverified(format!("cannot read `{}`: {e}", plan.path)))?;
    let at = plan.offset as usize;
    if at > after.len() {
        return Err(KeepRefused::Unverified(format!(
            "`{}` changed since kndo read it",
            plan.path
        )));
    }
    after.splice(at..at, written.bytes());

    let starts = at + plan.indent.len();
    let span = Span::new(starts as u32, (starts + comment.len()) as u32);
    match language.reads_comment(&plan.path, &after, span) {
        None => {
            return Err(KeepRefused::Unverified(format!(
                "kndo cannot parse `{}` to check the comment",
                plan.path
            )));
        }
        Some(false) => {
            return Err(KeepRefused::Unverified(format!(
                "line {} of `{}` is inside code or a string, where a comment would change it",
                plan.line, plan.path
            )));
        }
        Some(true) => {}
    }
    if !collect_suppressions(&after)
        .iter()
        .any(|s| s.line == plan.line && s.category == plan.category)
    {
        return Err(KeepRefused::Unverified(format!(
            "kndo would not read `{comment}` as a keep for this finding"
        )));
    }

    let fix = Fix {
        finding_id: plan.finding_id.clone(),
        check: plan.check,
        title: format!("keep at {}:{}", plan.path, plan.line),
        safety: FixSafety::Safe,
        ops: vec![FileOp::Edit(TextEdit {
            path: plan.path.clone(),
            span: Span::new(plan.offset, plan.offset),
            replacement: written,
        })],
    };
    let outcome = apply_selected_fixes(ws, &[fix], false)
        .map_err(|e| KeepRefused::Unverified(e.to_string()))?;
    match outcome.skipped.first() {
        Some(skipped) => Err(KeepRefused::Unverified(skipped.reason.clone())),
        None => Ok(outcome),
    }
}
