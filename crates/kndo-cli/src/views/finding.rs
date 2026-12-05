//! A finding said the same way on every page: its two-line row, and what
//! kndo says about each check.
//!
//! `kndo check`, `kndo fix` and `kndo explore` list findings through
//! [`finding_row`] and word a check through the phrases here, so a check
//! reads the same on every page. A phrase about one check lives in one
//! function below.

use crate::views::finding_label;
use kndo::{
    Check, DeclIdx, Finding, FixSafety, LineDelta, PlannedFix, ProjectPath, Severity, Subject,
    SymbolId, Workspace, certain_enough_to_edit, used_importers,
};
use surco_core::figures;
use surco_core::width::{INDENT, cell_width};
use surco_core::{Glyphs, Line, Mark};
use surco_tokens::Tone;

/// How a finding's row is laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowLayout {
    /// Two lines on a page: what is wrong, then where it is, the check, how
    /// sure kndo is and the fix it planned; the finding's id too when
    /// `with_id`.
    Page { with_id: bool },
    /// One line `cells` wide in a list a reader moves through: the mark and
    /// what is wrong, then the file, the line and how sure kndo is. Where
    /// that does not fit, the finding's name stands for what is wrong.
    Listed { cells: usize },
}

/// A finding as a row. Every listing of findings uses it.
pub fn finding_row(f: &Finding, fix: Option<&PlannedFix>, layout: RowLayout) -> Vec<Line> {
    let with_id = match layout {
        RowLayout::Page { with_id } => with_id,
        RowLayout::Listed { cells } => return vec![list_row(f, cells)],
    };
    let said = indented_mark(f.severity).plain(f.message.as_str());
    let mut place = Line::new().plain(INDENT).plain(INDENT).plain(place_of(f));
    if let Some(owner) = owner_of(f) {
        place = place.push(Tone::Muted, format!(" › {owner}"));
    }
    place = append_facts(
        place,
        &finding_label(f),
        f.confidence.as_str(),
        fix.map(|planned| (planned.fix.safety, planned.lines)),
    );
    if with_id {
        place = place.push(Tone::Muted, format!(" · {}", f.id.as_str()));
    }
    vec![said, place]
}

/// [`RowLayout::Listed`]: the message when it fits beside the place, else the
/// name.
fn list_row(f: &Finding, cells: usize) -> Line {
    let line = f.lines.map(|l| format!(":{}", l.start)).unwrap_or_default();
    let short = match path_of(&f.subject) {
        Some(path) => format!("{}{line}", path.file_name()),
        None => place_of(f),
    };
    let said = severity_mark(f.severity).plain(f.message.as_str()).push(
        Tone::Muted,
        format!("  {short} · {}", f.confidence.as_str()),
    );
    match cell_width(&said.text()) <= cells {
        true => said,
        false => severity_mark(f.severity)
            .plain(name_of(f))
            .push(Tone::Muted, format!("  {short}")),
    }
}

/// `place` followed by what kndo knows about the finding (or findings) it
/// names: the check, how sure kndo is, and the fix planned, if any.
pub fn append_facts(
    place: Line,
    label: &str,
    confidence: &str,
    fix: Option<(FixSafety, LineDelta)>,
) -> Line {
    let place = place.push(Tone::Muted, format!(" · {label} · {confidence}"));
    match fix {
        Some((FixSafety::Safe, lines)) => {
            let place = place.push(Tone::Muted, " · ").push(Tone::Done, "safe fix");
            match signed_delta(lines) {
                delta if delta.is_empty() => place,
                delta => place.push(Tone::Muted, format!(" {delta}")),
            }
        }
        Some((FixSafety::Unsafe, _)) => place.push(Tone::Muted, " · unsafe fix"),
        None => place,
    }
}

/// A row's opening: an indent, then [`severity_mark`].
pub fn indented_mark(severity: Severity) -> Line {
    Line::new().plain(INDENT).then(severity_mark(severity))
}

/// The caution mark for a warning, the failed mark for an error, and the
/// same width blank for info.
pub fn severity_mark(severity: Severity) -> Line {
    let mark = match severity {
        Severity::Error => Mark::Failed,
        Severity::Warning => Mark::Caution,
        Severity::Info => return Line::new().plain("  "),
    };
    Line::new()
        .push(mark.tone(), Glyphs::Unicode.mark(mark).to_string())
        .plain(" ")
}

/// Where a finding is: `path:line`, a cycle's chain, or the unit it names.
pub fn place_of(f: &Finding) -> String {
    let line = f.lines.map(|l| format!(":{}", l.start)).unwrap_or_default();
    match &f.subject {
        Subject::Symbol { path, .. } | Subject::Import { path, .. } | Subject::File { path } => {
            format!("{path}{line}")
        }
        Subject::Cycle { files } => crate::views::format_cycle_chain(files),
        Subject::Dependency { unit, .. } => unit.to_string(),
        Subject::Unit { .. } | Subject::Dir { .. } | Subject::Repo => f.subject.render(),
    }
}

/// What holds a finding's subject inside its place: a method's type, a
/// dependency's package.
pub fn owner_of(f: &Finding) -> Option<&str> {
    match &f.subject {
        Subject::Symbol {
            owner: Some(owner), ..
        } => Some(owner.as_str()),
        Subject::Dependency { package, .. } => Some(package.as_str()),
        _ => None,
    }
}

pub fn path_of(subject: &Subject) -> Option<&ProjectPath> {
    match subject {
        Subject::Symbol { path, .. } | Subject::Import { path, .. } | Subject::File { path } => {
            Some(path)
        }
        Subject::Cycle { .. }
        | Subject::Dependency { .. }
        | Subject::Unit { .. }
        | Subject::Dir { .. }
        | Subject::Repo => None,
    }
}

/// The severity every finding shares, if they share one.
pub fn shared_severity(findings: &[&Finding]) -> Option<Severity> {
    let first = findings.first()?.severity;
    findings
        .iter()
        .all(|f| f.severity == first)
        .then_some(first)
}

pub fn severity_noun(severity: Option<Severity>, count: usize) -> &'static str {
    match severity {
        Some(Severity::Error) => plural(count, "error", "errors"),
        Some(Severity::Warning) => plural(count, "warning", "warnings"),
        Some(Severity::Info) => plural(count, "info finding", "info findings"),
        None => plural(count, "finding", "findings"),
    }
}

pub fn plural(count: usize, one: &'static str, many: &'static str) -> &'static str {
    match count {
        1 => one,
        _ => many,
    }
}

/// Lines added and removed, signed: `+31 −31`, `−117`, or nothing.
pub fn signed_delta(delta: LineDelta) -> String {
    figures::signed_lines(delta.added as u64, delta.removed as u64, Glyphs::Unicode)
        .into_iter()
        .filter(|said| !said.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn changed_lines(delta: LineDelta) -> String {
    match signed_delta(delta) {
        said if said.is_empty() => said,
        said => format!("{said} lines"),
    }
}

/// Why kndo plans no fix for `f`, one of `findings`.
pub fn no_fix_reason(ws: &Workspace, findings: &[Finding], f: &Finding) -> String {
    if !certain_enough_to_edit(f) {
        return UNCERTAIN.to_string();
    }
    let importers = used_importers(ws, findings, f);
    if !importers.is_empty() {
        let names: Vec<String> = importers.iter().map(|p| format!("`{p}`")).collect();
        return format!(
            "remove the {} in {} first",
            plural(importers.len(), "import", "imports"),
            names.join(", ")
        );
    }
    if !f.depends_on.is_empty() {
        return "kndo fixes it only with what it depends on".to_string();
    }
    "kndo has no edit for this finding".to_string()
}

/// Why kndo plans no fix for a finding it is not certain enough to edit.
pub const UNCERTAIN: &str = "kndo edits only what it is certain about";

/// What a check's safe fixes do, said for the fix now tally.
pub fn fix_description(check: Check) -> &'static str {
    match check {
        Check::Unused => "remove code nothing uses",
        Check::InternalOnly => "make exported items private to their file",
        Check::PrivateTypeLeak => "make leaked private types public",
        Check::Cyclic => "turn type-only cycle edges into type imports",
        Check::UnusedDependency => "remove dependencies nothing imports",
        Check::TestOnly
        | Check::UndeclaredDependency
        | Check::UnresolvedImport
        | Check::VersionSkew
        | Check::Duplicate
        | Check::Untested
        | Check::Crap
        | Check::Boundary
        | Check::Metric
        | Check::Pattern => "apply the planned edit",
    }
}

/// What a fix for `check` does, said as the verb that opens its group of
/// fixes: `remove · 9 unused`.
pub fn fix_verb(check: Check) -> &'static str {
    match check {
        Check::Unused | Check::UnusedDependency => "remove",
        Check::InternalOnly => "make private",
        Check::PrivateTypeLeak => "make public",
        Check::Cyclic => "import as types",
        Check::TestOnly
        | Check::UndeclaredDependency
        | Check::UnresolvedImport
        | Check::VersionSkew
        | Check::Duplicate
        | Check::Untested
        | Check::Crap
        | Check::Boundary
        | Check::Metric
        | Check::Pattern => "edit",
    }
}

/// Where new findings sit, said from the fixes of `check` written in their
/// file, named by `names`, `count` of them.
pub fn new_findings_origin(check: Check, names: &str, count: usize) -> String {
    match check {
        Check::Unused | Check::UnusedDependency => format!(
            "in the file {names} {} removed from",
            plural(count, "was", "were")
        ),
        Check::InternalOnly
        | Check::PrivateTypeLeak
        | Check::Cyclic
        | Check::TestOnly
        | Check::UndeclaredDependency
        | Check::UnresolvedImport
        | Check::VersionSkew
        | Check::Duplicate
        | Check::Untested
        | Check::Crap
        | Check::Boundary
        | Check::Metric
        | Check::Pattern => format!("in the file kndo edited for {names}"),
    }
}

/// What `kndo fix --cascade` would do with `count` new safe fixes, all of
/// `check` when it is `Some`.
pub fn cascade_hint(check: Option<Check>, count: usize) -> String {
    let (those, they) = match count {
        1 => ("that one".to_string(), "it"),
        n => (format!("those {n}"), "they"),
    };
    match check {
        Some(Check::Unused) => {
            let leave = plural(count, "leaves", "leave");
            format!("remove {those} and whatever {they} {leave} without a caller")
        }
        _ => format!(
            "write {those} and whatever {they} {}",
            plural(count, "leads to", "lead to")
        ),
    }
}

/// The name a finding is about: a symbol's name, a file's path, an import's
/// specifier, a package.
pub fn name_of(f: &Finding) -> String {
    match &f.subject {
        Subject::Symbol { name, .. } => name.to_string(),
        Subject::File { path } => path.to_string(),
        Subject::Import { specifier, .. } => specifier.to_string(),
        Subject::Dependency { package, .. } => package.to_string(),
        Subject::Cycle { .. } | Subject::Unit { .. } | Subject::Dir { .. } | Subject::Repo => {
            place_of(f)
        }
    }
}

/// What a finding is about, its kind before its name: method `push_commit`,
/// or the whole file. `ws` is the workspace the finding was raised in, which
/// still holds the symbol.
pub fn kind_and_name(ws: &Workspace, f: &Finding) -> String {
    let kind = match &f.subject {
        Subject::File { .. } => return "the whole file".to_string(),
        Subject::Symbol {
            path,
            owner,
            name,
            nth,
        } => symbol_of(ws, path, owner.as_deref(), name, *nth)
            .map(|sid| ws.graph().symbol(sid).kind.as_str())
            .unwrap_or("symbol"),
        Subject::Import { .. } => "import",
        Subject::Dependency { .. } => "dependency",
        Subject::Cycle { .. } | Subject::Unit { .. } | Subject::Dir { .. } | Subject::Repo => {
            return name_of(f);
        }
    };
    format!("{kind} `{}`", name_of(f))
}

/// The symbol a `Subject::Symbol` names: the `nth` declaration of `name`
/// under `owner` in `path`.
pub fn symbol_of(
    ws: &Workspace,
    path: &ProjectPath,
    owner: Option<&str>,
    name: &str,
    nth: u32,
) -> Option<SymbolId> {
    let graph = ws.graph();
    let file = graph.file_by_path(path)?;
    file.ir
        .symbols
        .iter()
        .enumerate()
        .filter(|(_, symbol)| symbol.name == name)
        .map(|(at, _)| SymbolId::new(file.id, DeclIdx(at as u32)))
        .filter(|sid| {
            graph
                .symbol_owner(*sid)
                .map(|o| graph.symbol(o).name.as_str())
                == owner
        })
        .nth(nth as usize)
}

/// What a check finds, said for the noted tally.
pub fn check_description(check: Check) -> &'static str {
    match check {
        Check::Unused => "code nothing uses",
        Check::InternalOnly => "exports only their own file uses",
        Check::TestOnly => "code that only tests call",
        Check::Cyclic => "import cycles between files",
        Check::UnusedDependency => "dependencies nothing imports",
        Check::UndeclaredDependency => "packages imported but not declared",
        Check::UnresolvedImport => "imports kndo could not resolve",
        Check::VersionSkew => "packages pinned at different versions",
        Check::Duplicate => "identical function bodies",
        Check::PrivateTypeLeak => "public signatures that expose private types",
        Check::Untested => "live code no test covers",
        Check::Crap => "complex code with little coverage",
        Check::Boundary => "imports across a forbidden boundary",
        Check::Metric => "graph metrics past their threshold",
        Check::Pattern => "code that breaks a pattern rule",
    }
}

/// The one cause a group of findings shares, said once for all of them.
pub fn cause_description(check: Check, name: &str) -> String {
    match check {
        Check::UnresolvedImport => format!("import `{name}` could not be resolved"),
        Check::UndeclaredDependency => format!("package `{name}` is imported but not declared"),
        Check::UnusedDependency => format!("package `{name}` is declared but nothing imports it"),
        Check::VersionSkew => format!("package `{name}` is pinned at different versions"),
        Check::Unused
        | Check::InternalOnly
        | Check::TestOnly
        | Check::Cyclic
        | Check::Duplicate
        | Check::PrivateTypeLeak
        | Check::Untested
        | Check::Crap
        | Check::Boundary
        | Check::Metric
        | Check::Pattern => format!("{} on `{name}`", check.as_str()),
    }
}
