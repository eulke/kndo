//! Language-agnostic line coverage ingestion (`LCOV`, `GoCover`, `Cobertura XML`, `JaCoCo XML`)
//! and symbol-level `untested` / `crap` (Change Risk Anti-Patterns) checks.

use crate::liveness::Liveness;
use kndo_graph::CodeGraph;
use kndo_model::{
    Check, Confidence, DeclIdx, Finding, ProjectPath, ReachColors, Severity, Subject, SymbolId,
};
use std::collections::BTreeMap;

/// Default CRAP score threshold (`C^2 * (1 - cov)^3 + C >= 30.0`).
pub const DEFAULT_CRAP_THRESHOLD: f64 = 30.0;

/// Normalized line-hit map keyed by project-relative (or raw reported) path -> (1-based line -> hits).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoverageMap {
    files: BTreeMap<ProjectPath, BTreeMap<u32, u64>>,
}

impl CoverageMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    pub fn record_line(&mut self, path: impl Into<ProjectPath>, line: u32, hits: u64) {
        if line == 0 {
            return;
        }
        let entry = self.files.entry(path.into()).or_default();
        let slot = entry.entry(line).or_insert(0);
        *slot = slot.saturating_add(hits);
    }

    /// Merge another coverage report into this map (summing hits per line).
    pub fn merge(&mut self, other: Self) {
        for (path, lines) in other.files {
            let target = self.files.entry(path).or_default();
            for (line, hits) in lines {
                let slot = target.entry(line).or_insert(0);
                *slot = slot.saturating_add(hits);
            }
        }
    }

    /// Auto-detect and parse LCOV, GoCover, Cobertura XML, or JaCoCo XML.
    pub fn from_auto(text: &str) -> Self {
        let trimmed = text.trim_start();
        if trimmed.starts_with("mode:") {
            return Self::from_gocover(text);
        }
        if trimmed.starts_with("<?xml") || trimmed.starts_with('<') {
            if text.contains("<report") && text.contains("<sourcefile") {
                return Self::from_jacoco_xml(text);
            }
            if text.contains("<coverage") || text.contains("<class ") {
                return Self::from_cobertura_xml(text);
            }
        }
        Self::from_lcov(text)
    }

    /// Parse standard LCOV (`SF:<path>`, `DA:<line>,<hits>`, `end_of_record`).
    pub fn from_lcov(text: &str) -> Self {
        let mut map = Self::new();
        let mut current: Option<ProjectPath> = None;
        for raw in text.lines() {
            let line = raw.trim();
            if let Some(sf) = line.strip_prefix("SF:") {
                let p = sf.trim();
                current = (!p.is_empty()).then(|| ProjectPath::new(p));
            } else if line == "end_of_record" {
                current = None;
            } else if let Some(da) = line.strip_prefix("DA:")
                && let Some(ref path) = current
            {
                let mut parts = da.split(',');
                if let (Some(ln_s), Some(hits_s)) = (parts.next(), parts.next())
                    && let (Ok(ln), Ok(hits)) =
                        (ln_s.trim().parse::<u32>(), hits_s.trim().parse::<u64>())
                {
                    map.record_line(path.clone(), ln, hits);
                }
            }
        }
        map
    }

    /// Parse Go coverprofile (`mode: set|count|atomic` + `<file>:<sline>.<scol>,<eline>.<ecol> <stmts> <count>`).
    pub fn from_gocover(text: &str) -> Self {
        let mut map = Self::new();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with("mode:") {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (Some(loc), Some(_stmts), Some(count_s)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let Ok(count) = count_s.parse::<u64>() else {
                continue;
            };
            let Some((file_part, range_part)) = loc.rsplit_once(':') else {
                continue;
            };
            let Some((start_pos, end_pos)) = range_part.split_once(',') else {
                continue;
            };
            let Ok(start_line) = start_pos.split('.').next().unwrap_or("").parse::<u32>() else {
                continue;
            };
            let Ok(end_line) = end_pos.split('.').next().unwrap_or("").parse::<u32>() else {
                continue;
            };
            let path = ProjectPath::new(file_part);
            for ln in start_line..=end_line.max(start_line) {
                map.record_line(path.clone(), ln, count);
            }
        }
        map
    }

    /// Parse Cobertura XML (`<class filename="...">` with `<line number="..." hits="..."/>`).
    /// Works identically on both pretty-printed and single-line minified XML.
    pub fn from_cobertura_xml(text: &str) -> Self {
        let mut map = Self::new();
        let mut current: Option<ProjectPath> = None;
        for tag in iter_xml_tags(text) {
            if tag.starts_with("<class ") || tag.starts_with("<class\t") {
                if let Some(fname) = extract_xml_attr(tag, "filename") {
                    current = Some(ProjectPath::new(fname));
                }
            } else if tag.starts_with("</class") {
                current = None;
            } else if (tag.starts_with("<line ") || tag.starts_with("<line\t"))
                && let Some(ref path) = current
                && let Some(nr_s) = extract_xml_attr(tag, "number")
                && let Some(hits_s) = extract_xml_attr(tag, "hits")
                && let (Ok(nr), Ok(hits)) = (nr_s.parse::<u32>(), hits_s.parse::<u64>())
            {
                map.record_line(path.clone(), nr, hits);
            }
        }
        map
    }

    /// Parse JaCoCo XML (`<package name="...">` + `<sourcefile name="...">` + `<line nr="..." ci="..."/>`).
    /// Works identically on both pretty-printed and single-line minified XML.
    pub fn from_jacoco_xml(text: &str) -> Self {
        let mut map = Self::new();
        let mut current_pkg: Option<String> = None;
        let mut current_file: Option<ProjectPath> = None;
        for tag in iter_xml_tags(text) {
            if tag.starts_with("<package ") || tag.starts_with("<package\t") {
                if let Some(pkg) = extract_xml_attr(tag, "name") {
                    current_pkg = Some(pkg.to_string());
                }
            } else if tag.starts_with("</package") {
                current_pkg = None;
                current_file = None;
            } else if tag.starts_with("<sourcefile ") || tag.starts_with("<sourcefile\t") {
                if let Some(fname) = extract_xml_attr(tag, "name") {
                    let full = match &current_pkg {
                        Some(pkg) if !pkg.is_empty() => format!("{pkg}/{fname}"),
                        _ => fname.to_string(),
                    };
                    current_file = Some(ProjectPath::new(full));
                }
            } else if tag.starts_with("</sourcefile") {
                current_file = None;
            } else if (tag.starts_with("<line ") || tag.starts_with("<line\t"))
                && let Some(ref path) = current_file
                && let Some(nr_s) = extract_xml_attr(tag, "nr")
                && let Some(ci_s) = extract_xml_attr(tag, "ci")
                && let (Ok(nr), Ok(ci)) = (nr_s.parse::<u32>(), ci_s.parse::<u64>())
            {
                // `ci` = covered instructions on this line (`> 0` means line was executed).
                map.record_line(path.clone(), nr, ci);
            }
        }
        map
    }

    /// Look up line hits for a project file, supporting exact path match first and normalized
    /// suffix fallback (for absolute CI paths, Go module paths, or JaCoCo package-relative paths).
    pub fn lines_for(&self, project_path: &ProjectPath) -> Option<&BTreeMap<u32, u64>> {
        if let Some(exact) = self.files.get(project_path) {
            return Some(exact);
        }
        let target = project_path.as_str();
        let mut best: Option<(&BTreeMap<u32, u64>, usize)> = None;
        for (cov_path, lines) in &self.files {
            let c = cov_path.as_str();
            let suffix_match = (c.len() > target.len()
                && c.ends_with(target)
                && c.as_bytes()[c.len() - target.len() - 1] == b'/')
                || (target.len() > c.len()
                    && target.ends_with(c)
                    && target.as_bytes()[target.len() - c.len() - 1] == b'/');
            if suffix_match {
                let score = c.len().min(target.len());
                if best.is_none_or(|(_, best_score)| score > best_score) {
                    best = Some((lines, score));
                }
            }
        }
        best.map(|(lines, _)| lines)
    }

    /// Compute `(covered_lines, instrumented_lines)` for a 1-based inclusive line span.
    pub fn span_coverage(&self, path: &ProjectPath, start_line: u32, end_line: u32) -> (u32, u32) {
        let Some(lines) = self.lines_for(path) else {
            return (0, 0);
        };
        let mut instrumented = 0u32;
        let mut covered = 0u32;
        for (&ln, &hits) in lines.range(start_line..=end_line.max(start_line)) {
            let _ = ln;
            instrumented += 1;
            if hits > 0 {
                covered += 1;
            }
        }
        (covered, instrumented)
    }
}

/// Live production callables with 0% line coverage in the supplied coverage report.
pub fn untested(graph: &CodeGraph, liveness: &Liveness, coverage: &CoverageMap) -> Vec<Finding> {
    if coverage.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for f in &graph.files {
        if f.ir.role.is_test() || !liveness.file_colors(f.id).contains(ReachColors::PRODUCTION) {
            continue;
        }
        for (i, sym) in f.ir.symbols.iter().enumerate() {
            if !sym.kind.is_callable() || sym.body_lines < 5 {
                continue;
            }
            let sid = SymbolId::new(f.id, DeclIdx(i as u32));
            if liveness.is_exempt(sid)
                || !liveness
                    .symbol_colors(sid)
                    .contains(ReachColors::PRODUCTION)
            {
                continue;
            }
            let ls = f.line_span(sym.span);
            let (covered, instrumented) = coverage.span_coverage(&f.path, ls.start, ls.end);
            if instrumented > 0 && covered == 0 {
                let owner = graph
                    .symbol_owner(sid)
                    .map(|oid| graph.symbol(oid).name.clone());
                out.push(Finding::new(
                    Check::Untested,
                    Severity::Warning,
                    Confidence::Certain,
                    Subject::Symbol {
                        path: f.path.clone(),
                        owner,
                        name: sym.name.clone(),
                        nth: 0,
                    },
                    Some(ls),
                    format!(
                        "{} `{}` has 0% coverage (0/{instrumented} instrumented lines)",
                        sym.kind.as_str(),
                        sym.name
                    ),
                ));
            }
        }
    }
    out
}

/// Live production callables exceeding the CRAP risk threshold:
/// `CRAP(m) = C^2 * (1 - cov)^3 + C`.
pub fn crap(
    graph: &CodeGraph,
    liveness: &Liveness,
    coverage: &CoverageMap,
    threshold: f64,
) -> Vec<Finding> {
    if coverage.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for f in &graph.files {
        if f.ir.role.is_test() || !liveness.file_colors(f.id).contains(ReachColors::PRODUCTION) {
            continue;
        }
        for (i, sym) in f.ir.symbols.iter().enumerate() {
            if !sym.kind.is_callable() || sym.cyclomatic == 0 {
                continue;
            }
            let sid = SymbolId::new(f.id, DeclIdx(i as u32));
            if liveness.is_exempt(sid)
                || !liveness
                    .symbol_colors(sid)
                    .contains(ReachColors::PRODUCTION)
            {
                continue;
            }
            let ls = f.line_span(sym.span);
            let (covered, instrumented) = coverage.span_coverage(&f.path, ls.start, ls.end);
            if instrumented == 0 {
                continue;
            }
            let cov = f64::from(covered) / f64::from(instrumented);
            let c = f64::from(sym.cyclomatic);
            let score = c * c * (1.0 - cov).powi(3) + c;
            if score >= threshold {
                let owner = graph
                    .symbol_owner(sid)
                    .map(|oid| graph.symbol(oid).name.clone());
                let cov_pct = (cov * 100.0).round() as u32;
                out.push(Finding::new(
                    Check::Crap,
                    Severity::Warning,
                    Confidence::Certain,
                    Subject::Symbol {
                        path: f.path.clone(),
                        owner,
                        name: sym.name.clone(),
                        nth: 0,
                    },
                    Some(ls),
                    format!(
                        "{} `{}` has CRAP score {score:.1} >= {threshold:.1} (cyclomatic={}, coverage={cov_pct}% [{covered}/{instrumented}])",
                        sym.kind.as_str(),
                        sym.name,
                        sym.cyclomatic,
                    ),
                ));
            }
        }
    }
    out
}

fn iter_xml_tags(xml: &str) -> impl Iterator<Item = &str> {
    let mut rest = xml;
    std::iter::from_fn(move || {
        let start = rest.find('<')?;
        let slice = &rest[start..];
        let end = slice.find('>')?;
        rest = &slice[end + 1..];
        Some(&slice[..=end])
    })
}

fn extract_xml_attr<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    let needle = format!("{attr}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')?;
    Some(&tag[start..start + end])
}
