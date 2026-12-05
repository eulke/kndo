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

/// One direct reference to or from a node, named by the file and symbol at
/// its far end: what refers, for [`CodeGraph::usages_of`], or what is
/// referred to, for [`CodeGraph::usages_in`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    /// The file at the far end.
    pub file: ProjectPath,
    /// The symbol at the far end, as `name` or `Owner.name`; `None` for the
    /// file itself, as when one file imports another.
    pub symbol: Option<String>,
    /// The line the reference is written on; `None` for an import of a
    /// whole file.
    pub line: Option<u32>,
    /// Whether the file at the far end is a test file.
    pub in_test: bool,
}

impl Usage {
    /// The far end as a selector: `path`, or `path#name`.
    pub fn selector(&self) -> String {
        match &self.symbol {
            Some(symbol) => format!("{}#{symbol}", self.file),
            None => self.file.to_string(),
        }
    }
}

/// Every direct reference to or from one node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usages {
    /// The node, as a selector.
    pub node: String,
    /// The file the node is in.
    pub file: ProjectPath,
    pub usages: Vec<Usage>,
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
                let members: Vec<String> =
                    f.ir.symbols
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
        let usages = self.usages_in(selector)?;
        let edges = usages.usages.iter().map(|usage| EdgeView {
            from: usages.node.clone(),
            to: usage.selector(),
            line: usage.line.unwrap_or(1),
        });
        Some(edges.collect())
    }

    /// Direct incoming references (importers for a file; callers/users for a symbol).
    pub fn used_by(&self, selector: &str) -> Option<Vec<EdgeView>> {
        let usages = self.usages_of(selector)?;
        let edges = usages.usages.iter().map(|usage| EdgeView {
            from: usage.selector(),
            to: usages.node.clone(),
            line: usage.line.unwrap_or(1),
        });
        Some(edges.collect())
    }

    /// What the node `selector` names refers to directly, in the order
    /// [`CodeGraph::uses`] lists it: the files a file imports, or the
    /// symbols a symbol's references resolved to.
    pub fn usages_in(&self, selector: &str) -> Option<Usages> {
        let usages = match self.resolve_selector(selector)? {
            NodeRef::File(fid) => Usages {
                node: self.file(fid).path.to_string(),
                file: self.file(fid).path.clone(),
                usages: self.file_imports[fid.index()]
                    .iter()
                    .map(|&(to, _)| self.file_usage(to))
                    .collect(),
            },
            NodeRef::Symbol(sid) => {
                let f = self.file(sid.file);
                Usages {
                    node: self.format_symbol(sid),
                    file: f.path.clone(),
                    usages: self
                        .outgoing_for(sid)
                        .iter()
                        .map(|e| Usage {
                            line: Some(f.line_of(e.span.start)),
                            ..self.symbol_usage(e.to_symbol)
                        })
                        .collect(),
                }
            }
        };
        Some(usages)
    }

    /// What refers directly to the node `selector` names, in the order
    /// [`CodeGraph::used_by`] lists it: the files that import a file, or
    /// the symbols (or top-level code) whose references resolved to a symbol.
    pub fn usages_of(&self, selector: &str) -> Option<Usages> {
        let usages = match self.resolve_selector(selector)? {
            NodeRef::File(fid) => Usages {
                node: self.file(fid).path.to_string(),
                file: self.file(fid).path.clone(),
                usages: self.file_imported_by[fid.index()]
                    .iter()
                    .map(|&from| self.file_usage(from))
                    .collect(),
            },
            NodeRef::Symbol(sid) => Usages {
                node: self.format_symbol(sid),
                file: self.file(sid.file).path.clone(),
                usages: self
                    .incoming_for(sid)
                    .iter()
                    .map(|e| {
                        let line = Some(self.file(e.from_file).line_of(e.span.start));
                        match e.from_symbol {
                            Some(from) => Usage {
                                line,
                                ..self.symbol_usage(from)
                            },
                            None => Usage {
                                line,
                                ..self.file_usage(e.from_file)
                            },
                        }
                    })
                    .collect(),
            },
        };
        Some(usages)
    }

    /// A usage whose far end is the file `fid` itself.
    fn file_usage(&self, fid: FileId) -> Usage {
        let f = self.file(fid);
        Usage {
            file: f.path.clone(),
            symbol: None,
            line: None,
            in_test: f.ir.role.is_test(),
        }
    }

    /// A usage whose far end is the symbol `sid`.
    fn symbol_usage(&self, sid: SymbolId) -> Usage {
        Usage {
            symbol: Some(self.symbol_name(sid)),
            ..self.file_usage(sid.file)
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
