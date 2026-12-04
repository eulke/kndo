//! Language-agnostic evaluation of `RulePack` project knowledge (`[runtime]`, `[[implied_deps]]`,
//! `[[liveness]]`, `[[files]].effect`), declarative graph assertions
//! (`[[boundaries]]`, `[[metrics]]`, `[[patterns]]`), and Overrides (`[overrides]`).
//!
//! Zero scripting/Rhai execution and zero language/ecosystem/grammar literals.
//!
//! Note on `BoundaryRule::allow_only_imports_to`: when `from` is non-empty, intra-layer
//! imports whose target also matches `from` remain implicitly allowed alongside
//! `allow_only_imports_to`.

use globset::{Glob, GlobMatcher};
pub use kndo_graph::resolve::RuntimeOverlay;
use kndo_graph::{CodeGraph, GraphFile};
use kndo_model::{
    CallMatcher, Check, Confidence, DeclIdx, DependencySpec, FileId, FileRole, Finding,
    ImportResolution, MetricMeasure, MetricTarget, ProjectPath, Receiver, RefKind, Resolution,
    RulePack, Severity, Subject, Symbol, SymbolId, SymbolMatcher, SymbolRequirement, TypeExpr,
    UnitId,
};
use smol_str::SmolStr;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

/// Simple `*` wildcard matcher over arbitrary strings.
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let mut rest = text;
    if !parts[0].is_empty() {
        let Some(after) = rest.strip_prefix(parts[0]) else {
            return false;
        };
        rest = after;
    }
    for part in &parts[1..parts.len() - 1] {
        if part.is_empty() {
            continue;
        }
        let Some(pos) = rest.find(part) else {
            return false;
        };
        rest = &rest[pos + part.len()..];
    }
    let last = parts[parts.len() - 1];
    if !last.is_empty() {
        rest.ends_with(last)
    } else {
        true
    }
}

/// Case-insensitive `*` wildcard matcher over ASCII strings.
pub fn wildcard_match_ci(pattern: &str, text: &str) -> bool {
    wildcard_match(&pattern.to_ascii_lowercase(), &text.to_ascii_lowercase())
}

fn pkg_matches_pattern(pat: &str, pkg: &str, subpackage_sep: Option<char>) -> bool {
    if wildcard_match(pat, pkg) {
        return true;
    }
    if let Some(sep) = subpackage_sep
        && let Some(rest) = pkg.strip_prefix(pat)
        && rest.starts_with(sep)
    {
        return true;
    }
    false
}

#[derive(Debug, Clone)]
pub enum PathMatcher {
    Glob(GlobMatcher),
    Prefix(String),
}

impl PathMatcher {
    pub fn compile(pattern: &str) -> Option<Self> {
        if pattern.contains(['*', '?', '[', '{']) {
            Glob::new(pattern)
                .ok()
                .map(|g| Self::Glob(g.compile_matcher()))
        } else {
            let trimmed = pattern.trim_end_matches('/').to_string();
            Some(Self::Prefix(trimmed))
        }
    }

    pub fn matches(&self, path: &str) -> bool {
        match self {
            Self::Glob(m) => m.is_match(path),
            Self::Prefix(prefix) => {
                if prefix.is_empty() {
                    return true;
                }
                path == prefix
                    || (path.starts_with(prefix.as_str())
                        && path.as_bytes().get(prefix.len()) == Some(&b'/'))
            }
        }
    }
}

pub fn path_matches_pattern(pattern: &str, path: &str) -> bool {
    PathMatcher::compile(pattern).is_some_and(|m| m.matches(path))
}

#[inline]
pub fn ecosystem_matches_strict(pack_eco: Option<&str>, item_eco: Option<&str>) -> bool {
    pack_eco.is_none() || pack_eco == item_eco
}

#[inline]
pub fn ecosystem_matches_liveness(pack_eco: Option<&str>, item_eco: Option<&str>) -> bool {
    pack_eco.is_none() || item_eco.is_none_or(|e| Some(e) == pack_eco)
}

/// Aggregated `[overrides]` rules across all active `RulePack` packs.
#[derive(Debug, Clone, Default)]
pub struct OverrideSet {
    disabled_checks: HashSet<Check>,
    disabled_rules: HashSet<SmolStr>,
    severity_overrides: BTreeMap<SmolStr, Severity>,
    exempt_paths: Vec<(PathMatcher, Option<PathMatcher>)>,
    exempt_symbols: Vec<SmolStr>,
}

impl OverrideSet {
    pub fn from_packs(packs: &[RulePack]) -> Self {
        let mut out = Self::default();
        for p in packs {
            let ov = &p.overrides;
            out.disabled_checks
                .extend(ov.disable_checks.iter().copied());
            out.disabled_rules.extend(ov.disable_rules.iter().cloned());
            for (k, &v) in &ov.severity {
                out.severity_overrides.insert(k.clone(), v);
            }
            for pat in &ov.exempt_paths {
                let ps = pat.as_str();
                if let Some(m) = PathMatcher::compile(ps) {
                    let dir_base = ps
                        .trim_end_matches('/')
                        .strip_suffix("/**")
                        .and_then(PathMatcher::compile);
                    out.exempt_paths.push((m, dir_base));
                }
            }
            out.exempt_symbols.extend(ov.exempt_symbols.iter().cloned());
        }
        out
    }

    pub fn is_check_disabled(&self, check: Check) -> bool {
        self.disabled_checks.contains(&check)
    }

    pub fn is_rule_disabled(&self, rule_id: Option<&str>) -> bool {
        rule_id.is_some_and(|id| self.disabled_rules.contains(id))
    }

    pub fn apply_severity(&self, finding: &mut Finding) {
        if let Some(rid) = &finding.rule_id
            && let Some(&sev) = self.severity_overrides.get(rid.as_str())
        {
            finding.severity = sev;
            return;
        }
        if let Some(&sev) = self.severity_overrides.get(finding.check.as_str()) {
            finding.severity = sev;
        }
    }

    fn matches_dir_exempt(&self, dir: &str) -> bool {
        if dir.is_empty() {
            return self.exempt_paths.iter().any(|(m, _)| m.matches(""));
        }
        self.exempt_paths.iter().any(|(m, dir_base)| {
            m.matches(dir) || dir_base.as_ref().is_some_and(|b| b.matches(dir))
        })
    }

    pub fn is_exempt(&self, graph: &CodeGraph, finding: &Finding) -> bool {
        if !self.exempt_paths.is_empty() {
            let path_hit = match &finding.subject {
                Subject::Cycle { files } => files
                    .iter()
                    .any(|p| self.exempt_paths.iter().any(|(m, _)| m.matches(p.as_str()))),
                Subject::Dir { path } => self.matches_dir_exempt(path.as_str()),
                Subject::Unit { unit } | Subject::Dependency { unit, .. } => graph
                    .units
                    .iter()
                    .any(|u| u.name == *unit && self.matches_dir_exempt(u.root_dir.as_str())),
                other => other
                    .path()
                    .is_some_and(|p| self.exempt_paths.iter().any(|(m, _)| m.matches(p.as_str()))),
            };
            if path_hit {
                return true;
            }
        }
        if !self.exempt_symbols.is_empty()
            && let Subject::Symbol {
                path, owner, name, ..
            } = &finding.subject
        {
            let qualified_owner = owner.as_ref().map(|o| format!("{o}.{name}"));
            let with_path = match owner {
                Some(o) => format!("{path}#{o}.{name}"),
                None => format!("{path}#{name}"),
            };
            for pat in &self.exempt_symbols {
                let ps = pat.as_str();
                if wildcard_match(ps, name.as_str())
                    || qualified_owner
                        .as_deref()
                        .is_some_and(|qo| wildcard_match(ps, qo))
                    || wildcard_match(ps, &with_path)
                {
                    return true;
                }
            }
        }
        false
    }
}

/// Precomputed per-unit implied dependencies from Project knowledge `[[implied_deps]]`.
#[derive(Debug, Clone, Default)]
pub struct ImpliedDepsIndex {
    unused_patterns: Vec<Vec<SmolStr>>,
    undeclared_patterns: Vec<Vec<SmolStr>>,
    import_verified_when_deps: Vec<Vec<(SmolStr, Vec<SmolStr>)>>,
}

impl ImpliedDepsIndex {
    pub fn from_packs(graph: &CodeGraph, packs: &[RulePack], overrides: &OverrideSet) -> Self {
        let n = graph.units.len();
        let mut unused_patterns = vec![Vec::new(); n];
        let mut undeclared_patterns = vec![Vec::new(); n];
        let mut import_verified_when_deps = vec![Vec::new(); n];

        for pack in packs {
            let pack_eco = pack.pack.ecosystem.as_deref();
            for rule in &pack.implied_deps {
                if overrides.is_rule_disabled(rule.id.as_deref()) {
                    continue;
                }
                if !rule.satisfies_unused && !rule.satisfies_undeclared {
                    continue;
                }
                let file_matcher = rule.when_file.as_deref().and_then(PathMatcher::compile);
                for (u_idx, unit) in graph.units.iter().enumerate() {
                    if let Some(eco) = pack_eco
                        && unit.ecosystem.as_str() != eco
                    {
                        continue;
                    }
                    let dep_ok = rule.when_dep.as_deref().is_none_or(|pat| {
                        unit.dependencies
                            .iter()
                            .any(|d| wildcard_match_ci(pat, d.name.as_str()))
                    });
                    if !dep_ok {
                        continue;
                    }
                    let file_ok = match (&rule.when_file, &file_matcher) {
                        (None, _) => true,
                        (Some(_), None) => false,
                        (Some(_), Some(m)) => {
                            let root = unit.root_dir.as_str();
                            graph.project_files.iter().any(|p| {
                                let ps = p.as_str();
                                let inside = root.is_empty()
                                    || ps == root
                                    || (ps.starts_with(root)
                                        && ps.as_bytes().get(root.len()) == Some(&b'/'));
                                if !inside {
                                    return false;
                                }
                                let rel = if root.is_empty() {
                                    ps
                                } else {
                                    ps.strip_prefix(root).unwrap_or(ps).trim_start_matches('/')
                                };
                                m.matches(ps) || m.matches(rel)
                            })
                        }
                    };
                    if !file_ok {
                        continue;
                    }
                    if rule.satisfies_unused {
                        unused_patterns[u_idx].extend(rule.implies.iter().cloned());
                    }
                    if rule.satisfies_undeclared {
                        undeclared_patterns[u_idx].extend(rule.implies.iter().cloned());
                        if let Some(ref when_dep) = rule.when_dep {
                            import_verified_when_deps[u_idx]
                                .push((when_dep.clone(), rule.implies.clone()));
                        }
                    }
                }
            }
        }
        Self {
            unused_patterns,
            undeclared_patterns,
            import_verified_when_deps,
        }
    }

    pub fn satisfies_unused(
        &self,
        u_idx: usize,
        dep: &DependencySpec,
        subpackage_sep: Option<char>,
    ) -> bool {
        let Some(pats) = self.unused_patterns.get(u_idx) else {
            return false;
        };
        pats.iter().any(|pat| {
            wildcard_match(pat.as_str(), dep.name.as_str())
                || dep.matches_import(pat.as_str(), subpackage_sep)
        })
    }

    /// Returns `true` when `dep.name` matches a `when_dep` + `satisfies_undeclared = true`
    /// rule AND at least one of that rule's `implies` patterns matches an actual import in
    /// `unit_imported` or `cross_unit_files`.
    pub fn satisfies_unused_via_imports(
        &self,
        declaring_u_idx: usize,
        import_u_idx: usize,
        dep: &DependencySpec,
        subpackage_sep: Option<char>,
        unit_imported: Option<&BTreeSet<SmolStr>>,
        cross_unit_files: Option<&BTreeSet<SmolStr>>,
    ) -> bool {
        let has_matching_import = |implies: &[SmolStr]| -> bool {
            implies.iter().any(|pat| {
                let p = pat.as_str();
                unit_imported.is_some_and(|set| {
                    set.iter()
                        .any(|imp| pkg_matches_pattern(p, imp.as_str(), subpackage_sep))
                }) || cross_unit_files.is_some_and(|set| {
                    set.iter()
                        .any(|imp| pkg_matches_pattern(p, imp.as_str(), subpackage_sep))
                })
            })
        };
        let check_rules = |rules: &[(SmolStr, Vec<SmolStr>)]| -> bool {
            rules.iter().any(|(when_pat, implies)| {
                wildcard_match_ci(when_pat.as_str(), dep.name.as_str())
                    && has_matching_import(implies)
            })
        };
        if self
            .import_verified_when_deps
            .get(declaring_u_idx)
            .is_some_and(|rules| check_rules(rules))
        {
            return true;
        }
        if import_u_idx != declaring_u_idx
            && self
                .import_verified_when_deps
                .get(import_u_idx)
                .is_some_and(|rules| check_rules(rules))
        {
            return true;
        }
        false
    }

    pub fn satisfies_undeclared(
        &self,
        u_idx: usize,
        pkg: &str,
        subpackage_sep: Option<char>,
    ) -> bool {
        let Some(pats) = self.undeclared_patterns.get(u_idx) else {
            return false;
        };
        pats.iter()
            .any(|pat| pkg_matches_pattern(pat.as_str(), pkg, subpackage_sep))
    }
}

fn compile_matchers(patterns: &[SmolStr]) -> Vec<PathMatcher> {
    patterns
        .iter()
        .filter_map(|p| PathMatcher::compile(p.as_str()))
        .collect()
}

fn file_matches_scope_and_roles(
    f: &GraphFile,
    pack_eco: Option<&str>,
    scope: &[PathMatcher],
    roles: &[FileRole],
) -> bool {
    if !ecosystem_matches_strict(pack_eco, f.semantics.ecosystem) {
        return false;
    }
    if !roles.is_empty() && !roles.contains(&f.ir.role) {
        return false;
    }
    if !scope.is_empty() && !scope.iter().any(|m| m.matches(f.path.as_str())) {
        return false;
    }
    true
}

fn pack_name_opt(pack: &RulePack) -> Option<SmolStr> {
    (!pack.pack.id.is_empty()).then(|| pack.pack.id.clone())
}

// ============================================================================
// Graph assertions — `[[boundaries]]`
// ============================================================================

pub fn evaluate_boundaries(
    graph: &CodeGraph,
    packs: &[RulePack],
    overrides: &OverrideSet,
) -> Vec<Finding> {
    let mut out = Vec::new();
    let unit_entries: Vec<HashSet<&ProjectPath>> = graph
        .units
        .iter()
        .map(|u| u.entries.iter().collect())
        .collect();

    for pack in packs {
        let pack_eco = pack.pack.ecosystem.as_deref();
        let pack_id = pack_name_opt(pack);

        for rule in &pack.boundaries {
            if overrides.is_rule_disabled(Some(rule.id.as_str())) {
                continue;
            }
            let from_matchers = compile_matchers(&rule.from);
            let forbid_matchers = compile_matchers(&rule.forbid_imports_to);
            let allow_matchers = compile_matchers(&rule.allow_only_imports_to);
            let mut seen_subjects: HashSet<Subject> = HashSet::new();

            for f in &graph.files {
                if !file_matches_scope_and_roles(f, pack_eco, &from_matchers, &rule.roles) {
                    continue;
                }
                for (imp, res) in f.ir.imports.iter().zip(&f.import_resolutions) {
                    let mut reasons: Vec<String> = Vec::new();
                    match res {
                        ImportResolution::Files(targets) => {
                            for &t in targets {
                                if t == f.id {
                                    continue;
                                }
                                let tf = graph.file(t);
                                let tp = tf.path.as_str();

                                if !forbid_matchers.is_empty()
                                    && forbid_matchers.iter().any(|m| m.matches(tp))
                                {
                                    reasons.push(format!("forbidden import target `{tp}`"));
                                }
                                if !allow_matchers.is_empty() {
                                    let allowed = allow_matchers.iter().any(|m| m.matches(tp))
                                        || (!from_matchers.is_empty()
                                            && from_matchers.iter().any(|m| m.matches(tp)));
                                    if !allowed {
                                        reasons.push(format!(
                                            "import target `{tp}` is outside allowed boundary"
                                        ));
                                    }
                                }
                                if rule.public_entries_only
                                    && tf.unit != f.unit
                                    && let Some(tuid) = tf.unit
                                    && !graph.units[tuid.index()].entries.is_empty()
                                    && !unit_entries[tuid.index()].contains(&tf.path)
                                {
                                    reasons.push(format!(
                                        "cross-unit import `{tp}` bypasses unit `{}` public entries",
                                        graph.units[tuid.index()].name
                                    ));
                                }
                            }
                        }
                        ImportResolution::ExternalPackage(pkg) => {
                            if rule.forbid_packages.iter().any(|pat| {
                                wildcard_match(pat.as_str(), pkg.as_str())
                                    || wildcard_match(pat.as_str(), imp.specifier.as_str())
                            }) {
                                reasons.push(format!("forbidden package `{pkg}`"));
                            }
                        }
                        ImportResolution::Stdlib => {
                            if rule
                                .forbid_packages
                                .iter()
                                .any(|pat| wildcard_match(pat.as_str(), imp.specifier.as_str()))
                            {
                                reasons.push(format!("forbidden package `{}`", imp.specifier));
                            }
                        }
                        ImportResolution::Asset | ImportResolution::Unresolved => {}
                    }

                    if reasons.is_empty() {
                        continue;
                    }
                    let subject = Subject::Import {
                        path: f.path.clone(),
                        specifier: imp.specifier.clone(),
                    };
                    if !seen_subjects.insert(subject.clone()) {
                        continue;
                    }
                    reasons.sort();
                    reasons.dedup();
                    let lines = (imp.span.start < imp.span.end).then(|| f.line_span(imp.span));
                    let msg = match &rule.description {
                        Some(desc) => format!("{desc} ({})", reasons.join("; ")),
                        None => format!("boundary `{}` violated: {}", rule.id, reasons.join("; ")),
                    };
                    out.push(Finding::for_rule(
                        Check::Boundary,
                        rule.id.clone(),
                        pack_id.clone(),
                        rule.severity,
                        Confidence::Certain,
                        subject,
                        lines,
                        msg,
                    ));
                }
            }
        }
    }
    out
}

// ============================================================================
// Graph assertions — `[[metrics]]`
// ============================================================================

pub fn evaluate_metrics(
    graph: &CodeGraph,
    packs: &[RulePack],
    overrides: &OverrideSet,
) -> Vec<Finding> {
    let mut out = Vec::new();
    for pack in packs {
        let pack_eco = pack.pack.ecosystem.as_deref();
        let pack_id = pack_name_opt(pack);

        for rule in &pack.metrics {
            if overrides.is_rule_disabled(Some(rule.id.as_str())) {
                continue;
            }
            let scope = compile_matchers(&rule.scope);
            match rule.target {
                MetricTarget::File => {
                    for f in &graph.files {
                        if !file_matches_scope_and_roles(f, pack_eco, &scope, &rule.roles) {
                            continue;
                        }
                        let Some(val) = measure_file(graph, f, rule.measure) else {
                            continue;
                        };
                        if val > rule.max {
                            let msg = format_metric_msg(
                                rule.description.as_deref(),
                                rule.id.as_str(),
                                rule.measure,
                                val,
                                rule.max,
                            );
                            out.push(Finding::for_rule(
                                Check::Metric,
                                rule.id.clone(),
                                pack_id.clone(),
                                rule.severity,
                                Confidence::Certain,
                                Subject::File {
                                    path: f.path.clone(),
                                },
                                None,
                                msg,
                            ));
                        }
                    }
                }
                MetricTarget::Symbol => {
                    for f in &graph.files {
                        if !file_matches_scope_and_roles(f, pack_eco, &scope, &rule.roles) {
                            continue;
                        }
                        let mut nth_counts: HashMap<(Option<SmolStr>, SmolStr), u32> =
                            HashMap::new();
                        for (i, sym) in f.ir.symbols.iter().enumerate() {
                            let sid = SymbolId::new(f.id, DeclIdx(i as u32));
                            let owner_name = graph
                                .symbol_owner(sid)
                                .map(|o| graph.symbol(o).name.clone());
                            let entry = nth_counts
                                .entry((owner_name.clone(), sym.name.clone()))
                                .or_insert(0);
                            let nth = *entry;
                            *entry += 1;

                            let Some(val) = measure_symbol(graph, sid, sym, rule.measure) else {
                                continue;
                            };
                            if val > rule.max {
                                let msg = format_metric_msg(
                                    rule.description.as_deref(),
                                    rule.id.as_str(),
                                    rule.measure,
                                    val,
                                    rule.max,
                                );
                                out.push(Finding::for_rule(
                                    Check::Metric,
                                    rule.id.clone(),
                                    pack_id.clone(),
                                    rule.severity,
                                    Confidence::Certain,
                                    Subject::Symbol {
                                        path: f.path.clone(),
                                        owner: owner_name,
                                        name: sym.name.clone(),
                                        nth,
                                    },
                                    Some(f.line_span(sym.span)),
                                    msg,
                                ));
                            }
                        }
                    }
                }
                MetricTarget::Dir => {
                    let mut by_dir: BTreeMap<String, Vec<FileId>> = BTreeMap::new();
                    for f in &graph.files {
                        if !file_matches_scope_and_roles(f, pack_eco, &scope, &rule.roles) {
                            continue;
                        }
                        by_dir
                            .entry(f.path.dir().to_string())
                            .or_default()
                            .push(f.id);
                    }
                    for (dir, fids) in by_dir {
                        let Some(val) = measure_dir(graph, &fids, rule.measure) else {
                            continue;
                        };
                        if val > rule.max {
                            let msg = format_metric_msg(
                                rule.description.as_deref(),
                                rule.id.as_str(),
                                rule.measure,
                                val,
                                rule.max,
                            );
                            out.push(Finding::for_rule(
                                Check::Metric,
                                rule.id.clone(),
                                pack_id.clone(),
                                rule.severity,
                                Confidence::Certain,
                                Subject::Dir {
                                    path: ProjectPath::new(dir),
                                },
                                None,
                                msg,
                            ));
                        }
                    }
                }
                MetricTarget::Unit => {
                    for (u_idx, unit) in graph.units.iter().enumerate() {
                        if let Some(eco) = pack_eco
                            && unit.ecosystem.as_str() != eco
                        {
                            continue;
                        }
                        if !scope.is_empty() {
                            let matched = scope.iter().any(|m| m.matches(unit.root_dir.as_str()))
                                || rule
                                    .scope
                                    .iter()
                                    .any(|pat| wildcard_match(pat.as_str(), unit.name.as_str()));
                            if !matched {
                                continue;
                            }
                        }
                        let uid = UnitId(u_idx as u32);
                        let unit_fids: Vec<FileId> = graph
                            .files
                            .iter()
                            .filter(|f| {
                                f.unit == Some(uid)
                                    && (rule.roles.is_empty() || rule.roles.contains(&f.ir.role))
                            })
                            .map(|f| f.id)
                            .collect();
                        let Some(val) = measure_unit(graph, uid, unit, &unit_fids, rule.measure)
                        else {
                            continue;
                        };
                        if val > rule.max {
                            let msg = format_metric_msg(
                                rule.description.as_deref(),
                                rule.id.as_str(),
                                rule.measure,
                                val,
                                rule.max,
                            );
                            out.push(Finding::for_rule(
                                Check::Metric,
                                rule.id.clone(),
                                pack_id.clone(),
                                rule.severity,
                                Confidence::Certain,
                                Subject::Unit {
                                    unit: unit.name.clone(),
                                },
                                None,
                                msg,
                            ));
                        }
                    }
                }
                MetricTarget::Repo => {
                    let Some(val) =
                        measure_repo(graph, pack_eco, &scope, &rule.roles, rule.measure)
                    else {
                        continue;
                    };
                    if val > rule.max {
                        let msg = format_metric_msg(
                            rule.description.as_deref(),
                            rule.id.as_str(),
                            rule.measure,
                            val,
                            rule.max,
                        );
                        out.push(Finding::for_rule(
                            Check::Metric,
                            rule.id.clone(),
                            pack_id.clone(),
                            rule.severity,
                            Confidence::Certain,
                            Subject::Repo,
                            None,
                            msg,
                        ));
                    }
                }
            }
        }
    }
    out
}

fn measure_file(graph: &CodeGraph, f: &GraphFile, measure: MetricMeasure) -> Option<u64> {
    match measure {
        MetricMeasure::FanOut => {
            let unique: HashSet<FileId> = graph.file_imports[f.id.index()]
                .iter()
                .map(|&(t, _)| t)
                .collect();
            Some(unique.len() as u64)
        }
        MetricMeasure::FanIn => Some(graph.file_imported_by[f.id.index()].len() as u64),
        MetricMeasure::BlastRadius => {
            let mut visited: HashSet<FileId> = HashSet::new();
            let mut q = VecDeque::new();
            q.push_back(f.id);
            while let Some(cur) = q.pop_front() {
                for &imp in &graph.file_imported_by[cur.index()] {
                    if imp != f.id && visited.insert(imp) {
                        q.push_back(imp);
                    }
                }
            }
            Some(visited.len() as u64)
        }
        MetricMeasure::Cyclomatic => Some(
            f.ir.symbols
                .iter()
                .map(|s| u64::from(s.cyclomatic))
                .sum::<u64>(),
        ),
        MetricMeasure::Count => Some(f.ir.symbols.len() as u64),
        MetricMeasure::ParamCount | MetricMeasure::UnitDeps | MetricMeasure::FileCount => None,
    }
}

fn measure_symbol(
    graph: &CodeGraph,
    sid: SymbolId,
    sym: &Symbol,
    measure: MetricMeasure,
) -> Option<u64> {
    match measure {
        MetricMeasure::Cyclomatic => {
            (sym.kind.is_callable() || sym.cyclomatic > 0).then_some(u64::from(sym.cyclomatic))
        }
        MetricMeasure::ParamCount => sym.kind.is_callable().then_some(sym.params.len() as u64),
        MetricMeasure::FanOut => {
            let unique: HashSet<SymbolId> = graph
                .outgoing_for(sid)
                .iter()
                .map(|e| e.to_symbol)
                .collect();
            Some(unique.len() as u64)
        }
        MetricMeasure::FanIn => Some(graph.incoming_for(sid).len() as u64),
        MetricMeasure::BlastRadius => {
            let mut visited: HashSet<SymbolId> = HashSet::new();
            let mut q = VecDeque::new();
            q.push_back(sid);
            while let Some(cur) = q.pop_front() {
                for edge in graph.incoming_for(cur) {
                    if let Some(fs) = edge.from_symbol
                        && fs != sid
                        && visited.insert(fs)
                    {
                        q.push_back(fs);
                    }
                }
            }
            Some(visited.len() as u64)
        }
        MetricMeasure::UnitDeps | MetricMeasure::FileCount | MetricMeasure::Count => None,
    }
}

fn measure_dir(graph: &CodeGraph, fids: &[FileId], measure: MetricMeasure) -> Option<u64> {
    let dir_set: HashSet<FileId> = fids.iter().copied().collect();
    match measure {
        MetricMeasure::FileCount | MetricMeasure::Count => Some(fids.len() as u64),
        MetricMeasure::FanOut => {
            let mut targets: HashSet<FileId> = HashSet::new();
            for &fid in fids {
                for &(t, _) in &graph.file_imports[fid.index()] {
                    if !dir_set.contains(&t) {
                        targets.insert(t);
                    }
                }
            }
            Some(targets.len() as u64)
        }
        MetricMeasure::FanIn => {
            let mut callers: HashSet<FileId> = HashSet::new();
            for &fid in fids {
                for &imp in &graph.file_imported_by[fid.index()] {
                    if !dir_set.contains(&imp) {
                        callers.insert(imp);
                    }
                }
            }
            Some(callers.len() as u64)
        }
        MetricMeasure::BlastRadius => {
            let mut visited: HashSet<FileId> = HashSet::new();
            let mut q: VecDeque<FileId> = fids.iter().copied().collect();
            while let Some(cur) = q.pop_front() {
                for &imp in &graph.file_imported_by[cur.index()] {
                    if !dir_set.contains(&imp) && visited.insert(imp) {
                        q.push_back(imp);
                    }
                }
            }
            Some(visited.len() as u64)
        }
        MetricMeasure::Cyclomatic => Some(
            fids.iter()
                .map(|&fid| {
                    graph
                        .file(fid)
                        .ir
                        .symbols
                        .iter()
                        .map(|s| u64::from(s.cyclomatic))
                        .sum::<u64>()
                })
                .sum(),
        ),
        MetricMeasure::ParamCount | MetricMeasure::UnitDeps => None,
    }
}

fn measure_unit(
    graph: &CodeGraph,
    uid: UnitId,
    unit: &kndo_model::UnitSpec,
    unit_fids: &[FileId],
    measure: MetricMeasure,
) -> Option<u64> {
    match measure {
        MetricMeasure::UnitDeps => Some(unit.dependencies.len() as u64),
        MetricMeasure::FileCount | MetricMeasure::Count => Some(unit_fids.len() as u64),
        MetricMeasure::FanOut => {
            let mut targets: HashSet<FileId> = HashSet::new();
            for &fid in unit_fids {
                for &(t, _) in &graph.file_imports[fid.index()] {
                    if graph.file(t).unit != Some(uid) {
                        targets.insert(t);
                    }
                }
            }
            Some(targets.len() as u64)
        }
        MetricMeasure::FanIn => {
            let mut callers: HashSet<FileId> = HashSet::new();
            for &fid in unit_fids {
                for &imp in &graph.file_imported_by[fid.index()] {
                    if graph.file(imp).unit != Some(uid) {
                        callers.insert(imp);
                    }
                }
            }
            Some(callers.len() as u64)
        }
        MetricMeasure::BlastRadius => {
            let unit_set: HashSet<FileId> = unit_fids.iter().copied().collect();
            let mut visited: HashSet<FileId> = HashSet::new();
            let mut q: VecDeque<FileId> = unit_fids.iter().copied().collect();
            while let Some(cur) = q.pop_front() {
                for &imp in &graph.file_imported_by[cur.index()] {
                    if !unit_set.contains(&imp) && visited.insert(imp) {
                        q.push_back(imp);
                    }
                }
            }
            Some(visited.len() as u64)
        }
        MetricMeasure::Cyclomatic => Some(
            unit_fids
                .iter()
                .map(|&fid| {
                    graph
                        .file(fid)
                        .ir
                        .symbols
                        .iter()
                        .map(|s| u64::from(s.cyclomatic))
                        .sum::<u64>()
                })
                .sum(),
        ),
        MetricMeasure::ParamCount => None,
    }
}

fn measure_repo(
    graph: &CodeGraph,
    pack_eco: Option<&str>,
    scope: &[PathMatcher],
    roles: &[FileRole],
    measure: MetricMeasure,
) -> Option<u64> {
    match measure {
        MetricMeasure::FileCount | MetricMeasure::Count => {
            if pack_eco.is_none() && scope.is_empty() && roles.is_empty() {
                Some(graph.project_files.len() as u64)
            } else {
                Some(
                    graph
                        .files
                        .iter()
                        .filter(|f| file_matches_scope_and_roles(f, pack_eco, scope, roles))
                        .count() as u64,
                )
            }
        }
        MetricMeasure::UnitDeps => Some(
            graph
                .units
                .iter()
                .filter(|u| {
                    pack_eco.is_none_or(|e| u.ecosystem.as_str() == e)
                        && (scope.is_empty()
                            || scope.iter().any(|m| m.matches(u.root_dir.as_str())))
                })
                .map(|u| u.dependencies.len() as u64)
                .sum(),
        ),
        MetricMeasure::Cyclomatic => Some(
            graph
                .files
                .iter()
                .filter(|f| file_matches_scope_and_roles(f, pack_eco, scope, roles))
                .map(|f| {
                    f.ir.symbols
                        .iter()
                        .map(|s| u64::from(s.cyclomatic))
                        .sum::<u64>()
                })
                .sum(),
        ),
        MetricMeasure::FanOut
        | MetricMeasure::FanIn
        | MetricMeasure::BlastRadius
        | MetricMeasure::ParamCount => None,
    }
}

fn format_metric_msg(
    desc: Option<&str>,
    rule_id: &str,
    measure: MetricMeasure,
    val: u64,
    max: u64,
) -> String {
    let measure_name = match measure {
        MetricMeasure::FanOut => "fan-out",
        MetricMeasure::FanIn => "fan-in",
        MetricMeasure::BlastRadius => "blast-radius",
        MetricMeasure::Cyclomatic => "cyclomatic",
        MetricMeasure::ParamCount => "param-count",
        MetricMeasure::UnitDeps => "unit-deps",
        MetricMeasure::FileCount => "file-count",
        MetricMeasure::Count => "count",
    };
    match desc {
        Some(d) => format!("{d} ({measure_name} = {val}, max {max})"),
        None => format!("metric `{rule_id}` exceeded: {measure_name} {val} > {max}"),
    }
}

// ============================================================================
// Graph assertions — `[[patterns]]`
// ============================================================================

pub fn evaluate_patterns(
    graph: &CodeGraph,
    packs: &[RulePack],
    overrides: &OverrideSet,
) -> Vec<Finding> {
    let mut out = Vec::new();
    for pack in packs {
        let pack_eco = pack.pack.ecosystem.as_deref();
        let pack_id = pack_name_opt(pack);

        for rule in &pack.patterns {
            if overrides.is_rule_disabled(Some(rule.id.as_str())) {
                continue;
            }
            let scope = compile_matchers(&rule.scope);

            // 1. `forbid_calls`
            if !rule.forbid_calls.is_empty() {
                for f in &graph.files {
                    if !file_matches_scope_and_roles(f, pack_eco, &scope, &rule.roles) {
                        continue;
                    }
                    let mut violation_nth_counts: HashMap<(Option<SmolStr>, SmolStr), u32> =
                        HashMap::new();
                    let mut emitted_file_level = false;

                    for (r_idx, r) in f.ir.references.iter().enumerate() {
                        if !matches!(r.kind, RefKind::Call | RefKind::Construct) {
                            continue;
                        }
                        let matched_desc = rule
                            .forbid_calls
                            .iter()
                            .find_map(|cm| call_matcher_matches(graph, f, r_idx, r, cm));
                        let Some(reason) = matched_desc else {
                            continue;
                        };
                        let lines = Some(f.line_span(r.span));
                        let subject = if let Some(enc) = r.enclosing {
                            let enc_sid = SymbolId::new(f.id, enc);
                            let enc_sym = &f.ir.symbols[enc.index()];
                            let owner_name = graph
                                .symbol_owner(enc_sid)
                                .map(|o| graph.symbol(o).name.clone());
                            let entry = violation_nth_counts
                                .entry((owner_name.clone(), enc_sym.name.clone()))
                                .or_insert(0);
                            let nth = *entry;
                            *entry += 1;
                            Subject::Symbol {
                                path: f.path.clone(),
                                owner: owner_name,
                                name: enc_sym.name.clone(),
                                nth,
                            }
                        } else {
                            if emitted_file_level {
                                continue;
                            }
                            emitted_file_level = true;
                            Subject::File {
                                path: f.path.clone(),
                            }
                        };
                        let msg = match &rule.description {
                            Some(d) => format!("{d} ({reason})"),
                            None => format!("pattern `{}` matched: {reason}", rule.id),
                        };
                        out.push(Finding::for_rule(
                            Check::Pattern,
                            rule.id.clone(),
                            pack_id.clone(),
                            rule.severity,
                            Confidence::Certain,
                            subject,
                            lines,
                            msg,
                        ));
                    }
                }
            }

            // 2. `match_symbol` / `require` / `max_name_len`
            let pure_symbol_match = rule.match_symbol.is_some()
                && rule.require.is_none()
                && rule.max_name_len.is_none()
                && rule.forbid_calls.is_empty()
                && rule.forbid_extensions.is_empty();
            if rule.match_symbol.is_some() || rule.require.is_some() || rule.max_name_len.is_some()
            {
                for f in &graph.files {
                    if !file_matches_scope_and_roles(f, pack_eco, &scope, &rule.roles) {
                        continue;
                    }
                    let mut nth_counts: HashMap<(Option<SmolStr>, SmolStr), u32> = HashMap::new();
                    for (i, sym) in f.ir.symbols.iter().enumerate() {
                        let sid = SymbolId::new(f.id, DeclIdx(i as u32));
                        let owner_name = graph
                            .symbol_owner(sid)
                            .map(|o| graph.symbol(o).name.clone());
                        let entry = nth_counts
                            .entry((owner_name.clone(), sym.name.clone()))
                            .or_insert(0);
                        let nth = *entry;
                        *entry += 1;

                        if let Some(ref matcher) = rule.match_symbol
                            && !symbol_matches(graph, sid, sym, matcher)
                        {
                            continue;
                        }
                        let mut violations: Vec<String> = Vec::new();
                        if let Some(ref req) = rule.require {
                            check_symbol_requirement(sym, req, &mut violations);
                        }
                        if let Some(max_len) = rule.max_name_len {
                            let len = sym.name.chars().count();
                            if len > max_len {
                                violations.push(format!(
                                    "symbol name `{}` length {len} exceeds max {max_len}",
                                    sym.name
                                ));
                            }
                        }
                        if pure_symbol_match {
                            violations.push(format!(
                                "{} `{}` matched rule `{}`",
                                sym.kind.as_str(),
                                sym.name,
                                rule.id
                            ));
                        }
                        if violations.is_empty() {
                            continue;
                        }
                        let msg = match &rule.description {
                            Some(d) => format!("{d} ({})", violations.join("; ")),
                            None => violations.join("; "),
                        };
                        out.push(Finding::for_rule(
                            Check::Pattern,
                            rule.id.clone(),
                            pack_id.clone(),
                            rule.severity,
                            Confidence::Certain,
                            Subject::Symbol {
                                path: f.path.clone(),
                                owner: owner_name,
                                name: sym.name.clone(),
                                nth,
                            },
                            Some(f.line_span(sym.span)),
                            msg,
                        ));
                    }
                }
            }

            // 3. `forbid_extensions` (iterates full `project_files`, including non-source files)
            if !rule.forbid_extensions.is_empty() {
                let norm_exts: Vec<String> = rule
                    .forbid_extensions
                    .iter()
                    .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
                    .filter(|e| !e.is_empty())
                    .collect();
                if !norm_exts.is_empty() {
                    let eco_present = pack_eco.is_none_or(|eco| {
                        graph.units.iter().any(|u| u.ecosystem.as_str() == eco)
                            || graph
                                .files
                                .iter()
                                .any(|gf| gf.semantics.ecosystem == Some(eco))
                    });
                    if eco_present {
                        for path in &graph.project_files {
                            if !scope.is_empty() && !scope.iter().any(|m| m.matches(path.as_str()))
                            {
                                continue;
                            }
                            if let Some(gf) = graph.file_by_path(path) {
                                if !ecosystem_matches_strict(pack_eco, gf.semantics.ecosystem) {
                                    continue;
                                }
                                if !rule.roles.is_empty() && !rule.roles.contains(&gf.ir.role) {
                                    continue;
                                }
                            } else {
                                if !rule.roles.is_empty() {
                                    continue;
                                }
                                if let Some(eco) = pack_eco {
                                    let unit_eco = best_unit_for_path(graph, path)
                                        .map(|u| u.ecosystem.as_str());
                                    if unit_eco.is_some_and(|ue| ue != eco) {
                                        continue;
                                    }
                                }
                            }
                            let Some(ext) = path.extension() else {
                                continue;
                            };
                            if norm_exts.iter().any(|fe| ext.eq_ignore_ascii_case(fe)) {
                                let msg = match &rule.description {
                                    Some(d) => format!("{d} (`{path}`)"),
                                    None => {
                                        format!("file `{path}` uses forbidden extension `.{ext}`")
                                    }
                                };
                                out.push(Finding::for_rule(
                                    Check::Pattern,
                                    rule.id.clone(),
                                    pack_id.clone(),
                                    rule.severity,
                                    Confidence::Certain,
                                    Subject::File { path: path.clone() },
                                    None,
                                    msg,
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

fn best_unit_for_path<'a>(
    graph: &'a CodeGraph,
    path: &ProjectPath,
) -> Option<&'a kndo_model::UnitSpec> {
    let p = path.as_str();
    let mut best: Option<(usize, &kndo_model::UnitSpec)> = None;
    for u in &graph.units {
        let root = u.root_dir.as_str();
        let inside = root.is_empty()
            || p == root
            || (p.starts_with(root) && p.as_bytes().get(root.len()) == Some(&b'/'));
        if !inside {
            continue;
        }
        if best.is_none_or(|(len, _)| root.len() >= len) {
            best = Some((root.len(), u));
        }
    }
    best.map(|(_, u)| u)
}

fn call_matcher_matches(
    graph: &CodeGraph,
    f: &GraphFile,
    r_idx: usize,
    r: &kndo_model::Reference,
    cm: &CallMatcher,
) -> Option<String> {
    match cm {
        CallMatcher::Name(pat) => {
            let ps = pat.as_str();
            if ps.contains('.') || ps.contains("::") {
                match &r.receiver {
                    Receiver::Unbound(q) => {
                        let dot = format!("{q}.{}", r.name);
                        let col = format!("{q}::{}", r.name);
                        if wildcard_match(ps, &dot) || wildcard_match(ps, &col) {
                            return Some(format!("call `{dot}` matches `{ps}`"));
                        }
                    }
                    Receiver::Type(ty) => {
                        let dot = format!("{}.{}", ty.name, r.name);
                        if wildcard_match(ps, &dot) {
                            return Some(format!("call `{dot}` matches `{ps}`"));
                        }
                        let col = format!("{}::{}", ty.name, r.name);
                        if wildcard_match(ps, &col) {
                            return Some(format!("call `{col}` matches `{ps}`"));
                        }
                        if let Some(q) = &ty.qualifier {
                            let qdot = format!("{q}.{}.{}", ty.name, r.name);
                            if wildcard_match(ps, &qdot) {
                                return Some(format!("call `{qdot}` matches `{ps}`"));
                            }
                            let qcol = format!("{q}::{}::{}", ty.name, r.name);
                            if wildcard_match(ps, &qcol) {
                                return Some(format!("call `{qcol}` matches `{ps}`"));
                            }
                        }
                    }
                    Receiver::Namespace(imp_idx) => {
                        if let Some(imp) = f.ir.imports.get(imp_idx.index()) {
                            let dot = format!("{}.{}", imp.specifier, r.name);
                            let col = format!("{}::{}", imp.specifier, r.name);
                            if wildcard_match(ps, &dot) || wildcard_match(ps, &col) {
                                return Some(format!("call `{dot}` matches `{ps}`"));
                            }
                        }
                    }
                    _ => {}
                }
                if let Resolution::Project(targets) = &f.ref_resolutions[r_idx] {
                    for &t in targets {
                        if let Some(o) = graph.symbol_owner(t) {
                            let oname = &graph.symbol(o).name;
                            let tname = &graph.symbol(t).name;
                            let dot = format!("{oname}.{tname}");
                            let col = format!("{oname}::{tname}");
                            if wildcard_match(ps, &dot) || wildcard_match(ps, &col) {
                                return Some(format!("call `{dot}` matches `{ps}`"));
                            }
                        }
                    }
                }
            } else {
                if wildcard_match(ps, r.name.as_str()) {
                    return Some(format!("call `{}` matches `{ps}`", r.name));
                }
                if let Resolution::Project(targets) = &f.ref_resolutions[r_idx] {
                    for &t in targets {
                        let tname = graph.symbol(t).name.as_str();
                        if wildcard_match(ps, tname) {
                            return Some(format!("call `{tname}` matches `{ps}`"));
                        }
                    }
                }
            }
            None
        }
        CallMatcher::Marked { marker } => {
            if let Resolution::Project(targets) = &f.ref_resolutions[r_idx] {
                for &t in targets {
                    if symbol_or_owner_has_marker(graph, t, marker.as_str()) {
                        return Some(format!(
                            "call to `{}` carrying marker `{marker}`",
                            graph.symbol(t).name
                        ));
                    }
                }
            }
            None
        }
    }
}

fn symbol_or_owner_has_marker(graph: &CodeGraph, sid: SymbolId, marker_pat: &str) -> bool {
    let mut cur = Some(sid);
    let mut seen = HashSet::new();
    while let Some(id) = cur {
        if !seen.insert(id) {
            break;
        }
        if graph
            .symbol(id)
            .markers
            .iter()
            .any(|m| wildcard_match(marker_pat, m.name.as_str()))
        {
            return true;
        }
        cur = graph.symbol_owner(id);
    }
    false
}

pub fn symbol_inherits_from(graph: &CodeGraph, sid: SymbolId, base_pat: &str) -> bool {
    let type_id = if graph.symbol(sid).kind.is_type_like() {
        sid
    } else {
        graph.symbol_owner(sid).unwrap_or(sid)
    };
    let mut stack = vec![type_id];
    let mut seen = HashSet::new();
    while let Some(cur) = stack.pop() {
        if !seen.insert(cur) {
            continue;
        }
        if cur != type_id && wildcard_match(base_pat, graph.symbol(cur).name.as_str()) {
            return true;
        }
        if let Some(exts) = graph.external_supertypes.get(&cur)
            && exts.iter().any(|e| wildcard_match(base_pat, e.as_str()))
        {
            return true;
        }
        if let Some(sups) = graph.supertypes.get(&cur) {
            for &sup in sups {
                if wildcard_match(base_pat, graph.symbol(sup).name.as_str()) {
                    return true;
                }
                stack.push(sup);
            }
        }
    }
    false
}

fn symbol_matches(graph: &CodeGraph, sid: SymbolId, sym: &Symbol, matcher: &SymbolMatcher) -> bool {
    if let Some(kind) = matcher.kind
        && sym.kind != kind
    {
        return false;
    }
    if let Some(ref name_pat) = matcher.name
        && !wildcard_match(name_pat.as_str(), sym.name.as_str())
    {
        return false;
    }
    if let Some(ref marker_pat) = matcher.marker
        && !sym
            .markers
            .iter()
            .any(|m| wildcard_match(marker_pat.as_str(), m.name.as_str()))
    {
        return false;
    }
    if let Some(vis) = matcher.visibility
        && sym.visibility != vis
    {
        return false;
    }
    if let Some(ref base) = matcher.inherits_from
        && !symbol_inherits_from(graph, sid, base.as_str())
    {
        return false;
    }
    true
}

fn check_symbol_requirement(sym: &Symbol, req: &SymbolRequirement, violations: &mut Vec<String>) {
    if let Some(min_vis) = req.visibility
        && sym.visibility < min_vis
    {
        violations.push(format!(
            "{} `{}` requires visibility >= `{}`, found `{}`",
            sym.kind.as_str(),
            sym.name,
            min_vis.as_str(),
            sym.visibility.as_str()
        ));
    }
    if let Some(max_params) = req.max_params
        && sym.params.len() > max_params
    {
        violations.push(format!(
            "{} `{}` has {} params (max {max_params})",
            sym.kind.as_str(),
            sym.name,
            sym.params.len()
        ));
    }
    if let Some(ref marker_pat) = req.marker
        && !sym
            .markers
            .iter()
            .any(|m| wildcard_match(marker_pat.as_str(), m.name.as_str()))
    {
        violations.push(format!(
            "{} `{}` is missing required marker `{marker_pat}`",
            sym.kind.as_str(),
            sym.name
        ));
    }
    if let Some(ref ret_pat) = req.return_type {
        let ok = sym
            .return_type
            .as_ref()
            .is_some_and(|rt| type_expr_matches(rt, ret_pat.as_str()));
        if !ok {
            violations.push(format!(
                "{} `{}` requires return type matching `{ret_pat}`",
                sym.kind.as_str(),
                sym.name
            ));
        }
    }
}

fn type_expr_matches(ty: &TypeExpr, pat: &str) -> bool {
    if wildcard_match(pat, ty.name.as_str()) {
        return true;
    }
    if let Some(ref q) = ty.qualifier {
        let dot = format!("{q}.{}", ty.name);
        let col = format!("{q}::{}", ty.name);
        if wildcard_match(pat, &dot) || wildcard_match(pat, &col) {
            return true;
        }
    }
    false
}
