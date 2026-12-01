use crate::graph::CodeGraph;
use kndo_model::{DeclIdx, FileId, LineSpan, ProjectPath, SymbolId, SymbolKind, Visibility};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum NodeRef {
    File(FileId),
    Symbol(SymbolId),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub selector: String,
    pub kind: String,
    pub path: ProjectPath,
    pub lines: Option<LineSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeView {
    pub from: String,
    pub to: String,
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeDescription {
    pub selector: String,
    pub kind: String,
    pub visibility: Option<Visibility>,
    pub lines: Option<LineSpan>,
    pub uses_count: usize,
    pub used_by_count: usize,
    pub members: Vec<String>,
    pub supertypes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImpactResult {
    pub root: String,
    pub affected_symbols: Vec<String>,
    pub affected_files: Vec<ProjectPath>,
}

impl CodeGraph {
    /// Resolve a selector string: `path`, `path#name`, or `path#Owner.name`.
    pub fn resolve_selector(&self, selector: &str) -> Option<NodeRef> {
        if let Some((path_str, sym_part)) = selector.split_once('#') {
            let f = self.file_by_path(&ProjectPath::new(path_str))?;
            let (want_owner, want_name) = match sym_part.split_once('.') {
                Some((o, n)) => (Some(o), n),
                None => (None, sym_part),
            };
            for (i, sym) in f.ir.symbols.iter().enumerate() {
                if sym.name != want_name {
                    continue;
                }
                let sid = SymbolId::new(f.id, DeclIdx(i as u32));
                let actual_owner = self.symbol_owner(sid).map(|o| self.symbol(o).name.as_str());
                if want_owner.is_none() || actual_owner == want_owner {
                    return Some(NodeRef::Symbol(sid));
                }
            }
            None
        } else {
            self.file_by_path(&ProjectPath::new(selector))
                .map(|f| NodeRef::File(f.id))
        }
    }

    /// Search files and symbols by name (`exact > prefix > substring`).
    pub fn find(&self, query: &str, kind_filter: Option<&str>, limit: usize) -> Vec<SearchHit> {
        let q_lower = query.to_ascii_lowercase();
        let mut ranked: Vec<(u8, String, SearchHit)> = Vec::new();

        if kind_filter.is_none() || kind_filter == Some("file") {
            for f in &self.files {
                let p = f.path.as_str();
                if let Some(rank) = match_rank(p, &q_lower) {
                    ranked.push((
                        rank,
                        p.to_string(),
                        SearchHit {
                            selector: p.to_string(),
                            kind: "file".to_string(),
                            path: f.path.clone(),
                            lines: None,
                        },
                    ));
                }
            }
        }

        if kind_filter != Some("file") {
            for (sid, sym) in self.all_symbols() {
                if let Some(kf) = kind_filter
                    && sym.kind.as_str() != kf
                {
                    continue;
                }
                if let Some(rank) = match_rank(sym.name.as_str(), &q_lower) {
                    let sel = self.format_symbol(sid);
                    ranked.push((
                        rank,
                        sel.clone(),
                        SearchHit {
                            selector: sel,
                            kind: sym.kind.as_str().to_string(),
                            path: self.file(sid.file).path.clone(),
                            lines: Some(self.symbol_line_span(sid)),
                        },
                    ));
                }
            }
        }

        ranked.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        ranked.into_iter().take(limit).map(|(_, _, h)| h).collect()
    }

    /// Full structural description of one file or symbol.
    pub fn describe(&self, selector: &str) -> Option<NodeDescription> {
        match self.resolve_selector(selector)? {
            NodeRef::File(fid) => {
                let f = self.file(fid);
                let members: Vec<String> = f
                    .ir
                    .symbols
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.owner.is_none())
                    .map(|(i, _)| self.format_symbol(SymbolId::new(fid, DeclIdx(i as u32))))
                    .collect();
                Some(NodeDescription {
                    selector: f.path.to_string(),
                    kind: "file".to_string(),
                    visibility: None,
                    lines: Some(LineSpan::new(1, f.ir.line_count)),
                    uses_count: self.file_imports[fid.index()].len(),
                    used_by_count: self.file_imported_by[fid.index()].len(),
                    members,
                    supertypes: Vec::new(),
                })
            }
            NodeRef::Symbol(sid) => {
                let sym = self.symbol(sid);
                let members: Vec<String> = self
                    .type_members
                    .get(&sid)
                    .map(|ms| ms.iter().map(|&m| self.format_symbol(m)).collect())
                    .unwrap_or_default();
                let supertypes: Vec<String> = self
                    .supertypes
                    .get(&sid)
                    .map(|ss| ss.iter().map(|&s| self.format_symbol(s)).collect())
                    .unwrap_or_default();
                Some(NodeDescription {
                    selector: self.format_symbol(sid),
                    kind: sym.kind.as_str().to_string(),
                    visibility: Some(sym.visibility),
                    lines: Some(self.symbol_line_span(sid)),
                    uses_count: self.outgoing_for(sid).len(),
                    used_by_count: self.incoming_for(sid).len(),
                    members,
                    supertypes,
                })
            }
        }
    }

    /// Direct outgoing dependencies (imports for a file; resolved references for a symbol).
    pub fn uses(&self, selector: &str) -> Option<Vec<EdgeView>> {
        match self.resolve_selector(selector)? {
            NodeRef::File(fid) => {
                let from = self.file(fid).path.to_string();
                let out = self.file_imports[fid.index()]
                    .iter()
                    .map(|&(t, _)| EdgeView {
                        from: from.clone(),
                        to: self.file(t).path.to_string(),
                        line: 1,
                    })
                    .collect();
                Some(out)
            }
            NodeRef::Symbol(sid) => {
                let from = self.format_symbol(sid);
                let f = self.file(sid.file);
                let out = self
                    .outgoing_for(sid)
                    .iter()
                    .map(|e| EdgeView {
                        from: from.clone(),
                        to: self.format_symbol(e.to_symbol),
                        line: f.line_of(e.span.start),
                    })
                    .collect();
                Some(out)
            }
        }
    }

    /// Direct incoming references (importers for a file; callers/users for a symbol).
    pub fn used_by(&self, selector: &str) -> Option<Vec<EdgeView>> {
        match self.resolve_selector(selector)? {
            NodeRef::File(fid) => {
                let to = self.file(fid).path.to_string();
                let out = self.file_imported_by[fid.index()]
                    .iter()
                    .map(|&imp_fid| EdgeView {
                        from: self.file(imp_fid).path.to_string(),
                        to: to.clone(),
                        line: 1,
                    })
                    .collect();
                Some(out)
            }
            NodeRef::Symbol(sid) => {
                let to = self.format_symbol(sid);
                let out = self
                    .incoming_for(sid)
                    .iter()
                    .map(|e| {
                        let ff = self.file(e.from_file);
                        let from = match e.from_symbol {
                            Some(fs) => self.format_symbol(fs),
                            None => ff.path.to_string(),
                        };
                        EdgeView {
                            from,
                            to: to.clone(),
                            line: ff.line_of(e.span.start),
                        }
                    })
                    .collect();
                Some(out)
            }
        }
    }

    /// Shortest dependency path from `from_sel` to `to_sel` via BFS over real edges.
    pub fn trace(&self, from_sel: &str, to_sel: &str) -> Option<Vec<String>> {
        let start = self.resolve_selector(from_sel)?;
        let goal = self.resolve_selector(to_sel)?;
        if start == goal {
            return Some(vec![self.render_node(start)]);
        }

        let mut queue = VecDeque::new();
        let mut prev: HashMap<NodeRef, NodeRef> = HashMap::new();
        queue.push_back(start);

        while let Some(cur) = queue.pop_front() {
            let nexts: Vec<NodeRef> = match cur {
                NodeRef::File(fid) => self.file_imports[fid.index()]
                    .iter()
                    .map(|&(t, _)| NodeRef::File(t))
                    .collect(),
                NodeRef::Symbol(sid) => self
                    .outgoing_for(sid)
                    .iter()
                    .map(|e| NodeRef::Symbol(e.to_symbol))
                    .collect(),
            };
            for nxt in nexts {
                if nxt == start || prev.contains_key(&nxt) {
                    continue;
                }
                prev.insert(nxt, cur);
                if nxt == goal {
                    let mut path = vec![self.render_node(goal)];
                    let mut p = goal;
                    while let Some(&parent) = prev.get(&p) {
                        path.push(self.render_node(parent));
                        p = parent;
                    }
                    path.reverse();
                    return Some(path);
                }
                queue.push_back(nxt);
            }
        }
        None
    }

    /// Transitive blast radius: every symbol and file that transitively depends on `selector`.
    pub fn impact(&self, selector: &str) -> Option<ImpactResult> {
        let root = self.resolve_selector(selector)?;
        let mut affected_syms: BTreeSet<SymbolId> = BTreeSet::new();
        let mut affected_files: BTreeSet<FileId> = BTreeSet::new();

        match root {
            NodeRef::File(fid) => {
                let mut q = VecDeque::new();
                q.push_back(fid);
                while let Some(cur) = q.pop_front() {
                    for &imp in &self.file_imported_by[cur.index()] {
                        if imp != fid && affected_files.insert(imp) {
                            q.push_back(imp);
                        }
                    }
                }
            }
            NodeRef::Symbol(sid) => {
                let mut q = VecDeque::new();
                q.push_back(sid);
                while let Some(cur) = q.pop_front() {
                    for edge in self.incoming_for(cur) {
                        affected_files.insert(edge.from_file);
                        if let Some(fs) = edge.from_symbol
                            && fs != sid
                            && affected_syms.insert(fs)
                        {
                            q.push_back(fs);
                        }
                    }
                }
            }
        }

        Some(ImpactResult {
            root: self.render_node(root),
            affected_symbols: affected_syms
                .into_iter()
                .map(|s| self.format_symbol(s))
                .collect(),
            affected_files: affected_files
                .into_iter()
                .map(|f| self.file(f).path.clone())
                .collect(),
        })
    }

    fn render_node(&self, node: NodeRef) -> String {
        match node {
            NodeRef::File(f) => self.file(f).path.to_string(),
            NodeRef::Symbol(s) => self.format_symbol(s),
        }
    }
}

fn match_rank(haystack: &str, needle_lower: &str) -> Option<u8> {
    let h = haystack.to_ascii_lowercase();
    if h == needle_lower {
        Some(0)
    } else if h.starts_with(needle_lower) {
        Some(1)
    } else if h.contains(needle_lower) {
        Some(2)
    } else {
        None
    }
}

/// Keep `SymbolKind` referenced cleanly for callers filtering kinds.
pub const ALL_SYMBOL_KINDS: &[SymbolKind] = &[
    SymbolKind::Function,
    SymbolKind::Method,
    SymbolKind::Constructor,
    SymbolKind::Type,
    SymbolKind::Interface,
    SymbolKind::Field,
    SymbolKind::Constant,
    SymbolKind::Variable,
    SymbolKind::EnumVariant,
    SymbolKind::Module,
];
