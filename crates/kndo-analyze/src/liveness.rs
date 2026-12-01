use kndo_graph::CodeGraph;
use kndo_model::{
    DeclIdx, FileId, ImportShape, PublishedSurface, ReachColors, Resolution, Rule, RuleEffect,
    RulePack, RuleTrigger, SymbolId, UnitKind, Visibility,
};
use smol_str::SmolStr;
use std::collections::{HashSet, VecDeque};

/// Reachability colors (`PRODUCTION | TEST | TOOLING`) and exemptions for every
/// file and symbol in a `CodeGraph`, computed in a single deterministic flood.
#[derive(Debug, Clone)]
pub struct Liveness {
    file_colors: Vec<ReachColors>,
    symbol_colors: Vec<Vec<ReachColors>>,
    exempt: HashSet<SymbolId>,
    witnesses: HashSet<SymbolId>,
    test_roots: HashSet<SymbolId>,
    /// Names appearing in unresolved/ambiguous references or `ERROR` unread spans.
    /// Kept separate so dead-code analysis degrades cleanly to silence ONLY where
    /// syntax was genuinely ambiguous — never for `External` or discarded locals.
    ambiguous_names: HashSet<SmolStr>,
}

impl Liveness {
    pub fn file_colors(&self, file: FileId) -> ReachColors {
        self.file_colors[file.index()]
    }

    pub fn symbol_colors(&self, sym: SymbolId) -> ReachColors {
        self.symbol_colors[sym.file.index()][sym.index.index()]
    }

    pub fn is_file_alive(&self, file: FileId) -> bool {
        !self.file_colors(file).is_empty()
    }

    pub fn is_symbol_alive(&self, sym: SymbolId) -> bool {
        !self.symbol_colors(sym).is_empty()
    }

    pub fn is_exempt(&self, sym: SymbolId) -> bool {
        self.exempt.contains(&sym)
    }

    pub fn is_witness(&self, sym: SymbolId) -> bool {
        self.witnesses.contains(&sym)
    }

    pub fn is_test_root(&self, sym: SymbolId) -> bool {
        self.test_roots.contains(&sym)
    }

    pub fn is_ambiguous_name(&self, name: &str) -> bool {
        self.ambiguous_names.contains(name)
    }
}

pub fn compute_liveness(graph: &CodeGraph, rule_packs: &[RulePack]) -> Liveness {
    let n_files = graph.files.len();
    let mut file_colors = vec![ReachColors::empty(); n_files];
    let mut symbol_colors: Vec<Vec<ReachColors>> = graph
        .files
        .iter()
        .map(|f| vec![ReachColors::empty(); f.ir.symbols.len()])
        .collect();
    let mut exempt: HashSet<SymbolId> = HashSet::new();
    let mut witnesses: HashSet<SymbolId> = HashSet::new();
    let mut test_roots: HashSet<SymbolId> = HashSet::new();
    let mut ambiguous_names: HashSet<SmolStr> = HashSet::new();

    let all_rules: Vec<&Rule> = graph
        .language_rules
        .iter()
        .chain(rule_packs.iter().flat_map(|p| p.rules.iter()))
        .collect();

    let mut file_queue: VecDeque<(FileId, ReachColors)> = VecDeque::new();
    let mut sym_queue: VecDeque<(SymbolId, ReachColors)> = VecDeque::new();

    let mut seed_file = |fid: FileId, color: ReachColors| {
        let added = color - file_colors[fid.index()];
        if !added.is_empty() {
            file_colors[fid.index()] |= added;
            file_queue.push_back((fid, added));
        }
    };
    let mut seed_sym = |sid: SymbolId, color: ReachColors| {
        let added = color - symbol_colors[sid.file.index()][sid.index.index()];
        if !added.is_empty() {
            symbol_colors[sid.file.index()][sid.index.index()] |= added;
            sym_queue.push_back((sid, added));
        }
    };

    // --- 1. Seed file-level roots (unit entries, launched files, test/tooling files) ---
    let mut entry_files: HashSet<FileId> = HashSet::new();
    for unit in &graph.units {
        let color = match unit.kind {
            UnitKind::Test | UnitKind::Bench => ReachColors::TEST,
            UnitKind::Tooling | UnitKind::Example => ReachColors::TOOLING,
            UnitKind::Library | UnitKind::Executable => ReachColors::PRODUCTION,
        };
        for entry in &unit.entries {
            if let Some(&fid) = graph.path_to_file.get(entry) {
                entry_files.insert(fid);
                seed_file(fid, color);
            }
        }
    }
    for &fid in &graph.launched_files {
        entry_files.insert(fid);
        seed_file(fid, ReachColors::PRODUCTION);
    }

    for f in &graph.files {
        if f.ir.is_test_file {
            seed_file(f.id, ReachColors::TEST);
        }
        // Unit kind roots (e.g. every file in a Test or Tooling unit).
        if let Some(uid) = f.unit {
            match graph.units[uid.index()].kind {
                UnitKind::Test | UnitKind::Bench => seed_file(f.id, ReachColors::TEST),
                UnitKind::Tooling => seed_file(f.id, ReachColors::TOOLING),
                _ => {}
            }
        }
        // File-path declarative rules seed the matching file directly even if it has no symbols.
        for rule in &all_rules {
            if let RuleTrigger::FilePath(pat) = &rule.trigger
                && wildcard_match(pat.as_str(), f.path.as_str())
            {
                match rule.effect {
                    RuleEffect::ProductionRoot => seed_file(f.id, ReachColors::PRODUCTION),
                    RuleEffect::TestRoot => seed_file(f.id, ReachColors::TEST),
                    RuleEffect::ToolingRoot => seed_file(f.id, ReachColors::TOOLING),
                    RuleEffect::Witness | RuleEffect::Exempt => {}
                }
            }
        }
    }

    // --- 2. Seed symbol-level roots (entries, published API, markers, rules) ---
    for f in &graph.files {
        let is_entry_file = entry_files.contains(&f.id);

        for (i, sym) in f.ir.symbols.iter().enumerate() {
            let sid = SymbolId::new(f.id, DeclIdx(i as u32));

            // Exported symbols of an entry file or published unit surface are part of its public API.
            if sym.visibility == Visibility::Exported && !f.ir.is_test_file {
                let effective_exported = match graph.symbol_owner(sid) {
                    Some(owner) => graph.symbol(owner).visibility == Visibility::Exported,
                    None => true,
                };
                let surface_all = f.unit.is_some_and(|uid| {
                    let u = &graph.units[uid.index()];
                    u.published && u.published_surface == PublishedSurface::AllExports
                });
                if effective_exported && (is_entry_file || surface_all) {
                    seed_sym(sid, ReachColors::PRODUCTION);
                    seed_file(f.id, ReachColors::PRODUCTION);
                }
            }

            // Evaluate declarative rules (`language_rules` + user `rule_packs`).
            for rule in &all_rules {
                if rule_matches(graph, sid, rule) {
                    match rule.effect {
                        RuleEffect::ProductionRoot => {
                            seed_sym(sid, ReachColors::PRODUCTION);
                            seed_file(f.id, ReachColors::PRODUCTION);
                        }
                        RuleEffect::TestRoot => {
                            test_roots.insert(sid);
                            seed_sym(sid, ReachColors::TEST);
                            seed_file(f.id, ReachColors::TEST);
                        }
                        RuleEffect::ToolingRoot => {
                            seed_sym(sid, ReachColors::TOOLING);
                            seed_file(f.id, ReachColors::TOOLING);
                        }
                        RuleEffect::Witness => {
                            witnesses.insert(sid);
                        }
                        RuleEffect::Exempt => {
                            exempt.insert(sid);
                        }
                    }
                }
            }
        }
    }

    // --- 3. Propagate colors across real symbol & file edges until fixpoint ---
    while !file_queue.is_empty() || !sym_queue.is_empty() {
        while let Some((fid, color)) = file_queue.pop_front() {
            let f = graph.file(fid);
            // File-level top-level references (enclosing == None) keep their targets alive.
            for (r_idx, r) in f.ir.references.iter().enumerate() {
                if r.enclosing.is_none()
                    && let Resolution::Project(targets) = &f.ref_resolutions[r_idx]
                {
                    for &t in targets {
                        let added = color - symbol_colors[t.file.index()][t.index.index()];
                        if !added.is_empty() {
                            symbol_colors[t.file.index()][t.index.index()] |= added;
                            sym_queue.push_back((t, added));
                        }
                        let f_added = color - file_colors[t.file.index()];
                        if !f_added.is_empty() {
                            file_colors[t.file.index()] |= f_added;
                            file_queue.push_back((t.file, f_added));
                        }
                    }
                }
            }
            // Side-effect, re-export, mount, and barrel-file imports propagate file liveness directly.
            for (i, imp) in f.ir.imports.iter().enumerate() {
                let always_live_edge = matches!(
                    imp.shape,
                    ImportShape::SideEffect
                        | ImportShape::Reexport(_)
                        | ImportShape::ReexportAll
                        | ImportShape::Mount
                        | ImportShape::Include
                );
                if let kndo_model::ImportResolution::Files(targets) = &f.import_resolutions[i] {
                    for &t in targets {
                        let target_is_barrel = graph.file(t).ir.imports.iter().any(|ti| {
                            matches!(
                                ti.shape,
                                ImportShape::Reexport(_) | ImportShape::ReexportAll
                            )
                        });
                        if always_live_edge || target_is_barrel {
                            let added = color - file_colors[t.index()];
                            if !added.is_empty() {
                                file_colors[t.index()] |= added;
                                file_queue.push_back((t, added));
                            }
                        }
                    }
                }
            }
            // Test files root all top-level functions/tests declared inside them.
            if color.contains(ReachColors::TEST) && f.ir.is_test_file {
                for (i, slot) in symbol_colors[fid.index()].iter_mut().enumerate() {
                    let sid = SymbolId::new(fid, DeclIdx(i as u32));
                    let added = ReachColors::TEST - *slot;
                    if !added.is_empty() {
                        *slot |= added;
                        sym_queue.push_back((sid, added));
                    }
                }
            }
        }

        while let Some((sid, color)) = sym_queue.pop_front() {
            // A live symbol makes its file alive.
            let f_added = color - file_colors[sid.file.index()];
            if !f_added.is_empty() {
                file_colors[sid.file.index()] |= f_added;
                file_queue.push_back((sid.file, f_added));
            }
            // A live member keeps its owner type alive.
            if let Some(owner) = graph.symbol_owner(sid) {
                let o_added = color - symbol_colors[owner.file.index()][owner.index.index()];
                if !o_added.is_empty() {
                    symbol_colors[owner.file.index()][owner.index.index()] |= o_added;
                    sym_queue.push_back((owner, o_added));
                }
            }
            // Follow every real outgoing reference from this symbol!
            for edge in graph.outgoing_for(sid) {
                let t = edge.to_symbol;
                let added = color - symbol_colors[t.file.index()][t.index.index()];
                if !added.is_empty() {
                    symbol_colors[t.file.index()][t.index.index()] |= added;
                    sym_queue.push_back((t, added));
                }
                let tf_added = color - file_colors[t.file.index()];
                if !tf_added.is_empty() {
                    file_colors[t.file.index()] |= tf_added;
                    file_queue.push_back((t.file, tf_added));
                }
            }
            // If `sid` is a live type, check witnesses: members overriding a supertype member
            // (internal or external) stay alive with their owner!
            if let Some(members) = graph.type_members.get(&sid) {
                let has_ext_super = graph
                    .external_supertypes
                    .get(&sid)
                    .is_some_and(|v| !v.is_empty());
                for &mid in members {
                    let m_name = graph.symbol(mid).name.as_str();
                    let overrides_super = has_ext_super || supertype_has_member(graph, sid, m_name);
                    if overrides_super || witnesses.contains(&mid) {
                        witnesses.insert(mid);
                        let m_added = color - symbol_colors[mid.file.index()][mid.index.index()];
                        if !m_added.is_empty() {
                            symbol_colors[mid.file.index()][mid.index.index()] |= m_added;
                            sym_queue.push_back((mid, m_added));
                        }
                    }
                }
            }
        }
    }

    // --- 4. Collect ambiguous names & unread names ONLY from reachable files ---
    for f in &graph.files {
        if file_colors[f.id.index()].is_empty() {
            continue;
        }
        for u in &f.ir.unread {
            for name in &u.names {
                ambiguous_names.insert(name.clone());
            }
        }
        for (i, res) in f.ref_resolutions.iter().enumerate() {
            if res.is_ambiguous() {
                ambiguous_names.insert(f.ir.references[i].name.clone());
            }
        }
    }

    Liveness {
        file_colors,
        symbol_colors,
        exempt,
        witnesses,
        test_roots,
        ambiguous_names,
    }
}

fn supertype_has_member(graph: &CodeGraph, type_id: SymbolId, name: &str) -> bool {
    let mut stack: Vec<SymbolId> = graph.supertypes.get(&type_id).cloned().unwrap_or_default();
    let mut seen = HashSet::new();
    while let Some(sup) = stack.pop() {
        if !seen.insert(sup) {
            continue;
        }
        if let Some(ms) = graph.type_members.get(&sup)
            && ms.iter().any(|&m| graph.symbol(m).name == name)
        {
            return true;
        }
        if let Some(nexts) = graph.supertypes.get(&sup) {
            stack.extend(nexts.iter().copied());
        }
    }
    false
}

fn rule_matches(graph: &CodeGraph, sid: SymbolId, rule: &Rule) -> bool {
    let f = graph.file(sid.file);
    let sym = graph.symbol(sid);
    match &rule.trigger {
        RuleTrigger::Marker(pat) => sym
            .markers
            .iter()
            .any(|m| wildcard_match(pat.as_str(), m.name.as_str())),
        RuleTrigger::Name {
            pattern,
            test_files_only,
        } => {
            if *test_files_only && !f.ir.is_test_file {
                return false;
            }
            let top_level_only = matches!(
                rule.effect,
                RuleEffect::ProductionRoot | RuleEffect::TestRoot | RuleEffect::ToolingRoot
            );
            if top_level_only && (sym.owner.is_some() || sym.owner_type.is_some()) {
                return false;
            }
            wildcard_match(pattern.as_str(), sym.name.as_str())
        }
        RuleTrigger::InheritsFrom { base, member } => {
            if let Some(m_pat) = member
                && !wildcard_match(m_pat.as_str(), sym.name.as_str())
            {
                return false;
            }
            let type_id = graph.symbol_owner(sid).unwrap_or(sid);
            if let Some(exts) = graph.external_supertypes.get(&type_id)
                && exts
                    .iter()
                    .any(|e| wildcard_match(base.as_str(), e.as_str()))
            {
                return true;
            }
            if let Some(sups) = graph.supertypes.get(&type_id)
                && sups
                    .iter()
                    .any(|&s| wildcard_match(base.as_str(), graph.symbol(s).name.as_str()))
            {
                return true;
            }
            false
        }
        RuleTrigger::FilePath(pat) => {
            if !wildcard_match(pat.as_str(), f.path.as_str()) {
                return false;
            }
            // FilePath rules seed top-level exported symbols (or exempt/witness any symbol).
            let is_root = matches!(
                rule.effect,
                RuleEffect::ProductionRoot | RuleEffect::TestRoot | RuleEffect::ToolingRoot
            );
            if is_root {
                sym.visibility == Visibility::Exported
                    && sym.owner.is_none()
                    && sym.owner_type.is_none()
            } else {
                true
            }
        }
    }
}

/// Simple `*` wildcard matcher.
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
