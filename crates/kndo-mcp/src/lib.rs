//! Thin MCP (Model Context Protocol) server over stdio connected to the exact
//! same `kndo::Workspace` API as `kndo-cli` and Rust library consumers.
//!
//! Automatically detects disk modifications via a fast stat-only fingerprint and
//! incrementally refreshes held workspaces (reusing `DiskIrCache`) so AI agents
//! always query live code without restarting the server.

use kndo::analyze::CheckOptions;
use kndo::{
    Check, Confidence, DiskSource, FileSource, FixOptions, Kndo, Workspace, format, rule_packs,
};
use serde_json::{Value, json};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const PROTOCOL_VERSION: &str = "2025-06-18";

struct HeldWorkspace {
    workspace: Workspace,
    fingerprint: u64,
}

#[derive(Default)]
pub struct McpServer {
    workspaces: BTreeMap<PathBuf, HeldWorkspace>,
}

impl McpServer {
    pub fn handle_line(&mut self, line: &str) -> Option<Value> {
        let Ok(msg) = serde_json::from_str::<Value>(line) else {
            return Some(err_resp(Value::Null, -32700, "parse error"));
        };
        let id = msg.get("id").cloned()?;
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);

        let res = match method {
            "initialize" => Ok(json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "kndo-mcp", "version": env!("CARGO_PKG_VERSION") }
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(tools_list()),
            "tools/call" => self.call_tool(&params),
            _ => Err((-32601, format!("method not found: {method}"))),
        };

        Some(match res {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, message)) => err_resp(id, code, &message),
        })
    }

    fn call_tool(&mut self, params: &Value) -> Result<Value, (i64, String)> {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let path = args.get("path").and_then(Value::as_str).unwrap_or(".");

        match name {
            "check" => {
                let check_options = match parse_only_checks(&args) {
                    Ok(opts) => opts,
                    Err(e) => return Ok(tool_text(e, true)),
                };
                let ws = match self.workspace_for(path) {
                    Ok(w) => w,
                    Err(e) => return Ok(tool_text(e, true)),
                };
                let mut report = ws.check(check_options);
                if let Some(mc) = args.get("min_confidence").and_then(Value::as_str) {
                    let conf = match mc.to_ascii_lowercase().as_str() {
                        "certain" => Some(Confidence::Certain),
                        "probable" => Some(Confidence::Probable),
                        "possible" => Some(Confidence::Possible),
                        _ => None,
                    };
                    if let Some(c) = conf {
                        kndo::filter_report_by_confidence(&mut report, c);
                    }
                }
                if let Some(since_ref) = args.get("since").and_then(Value::as_str)
                    && let Some(root) = ws.root_dir()
                {
                    match kndo::git_changed_files(root, since_ref) {
                        Ok(changed) => kndo::filter_report_by_paths(&mut report, &changed),
                        Err(e) => return Ok(tool_text(format!("error: {e}"), true)),
                    }
                }
                Ok(tool_text(format::render_report_compact(&report), false))
            }
            "plan_fixes" | "apply_fixes" => {
                let dry_run = name == "plan_fixes";
                let include_unsafe = args
                    .get("include_unsafe")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let cascade = args
                    .get("cascade")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let delete_files = args
                    .get("delete_files")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let check_options = match parse_only_checks(&args) {
                    Ok(opts) => opts,
                    Err(e) => return Ok(tool_text(e, true)),
                };
                let min_confidence = match args
                    .get("min_confidence")
                    .and_then(Value::as_str)
                    .map(str::to_ascii_lowercase)
                    .as_deref()
                {
                    Some("certain") => Confidence::Certain,
                    Some("probable") => Confidence::Probable,
                    _ => Confidence::Possible,
                };

                let ws = match self.workspace_for(path) {
                    Ok(w) => w,
                    Err(e) => return Ok(tool_text(e, true)),
                };
                let only_paths = if let Some(since_ref) = args.get("since").and_then(Value::as_str)
                    && let Some(root) = ws.root_dir()
                {
                    match kndo::git_changed_files(root, since_ref) {
                        Ok(changed) => Some(changed),
                        Err(e) => return Ok(tool_text(format!("error: {e}"), true)),
                    }
                } else {
                    None
                };
                let opts = FixOptions {
                    check_options,
                    min_confidence,
                    include_unsafe,
                    delete_files,
                    cascade,
                    max_iterations: 10,
                    only_paths,
                };
                match ws.apply_fixes(&opts, dry_run) {
                    Ok(outcome) => {
                        if !dry_run && !outcome.applied.is_empty() {
                            // Invalidate held workspace so the next query reloads fresh disk state.
                            let key = canonical_key(path);
                            self.workspaces.remove(&key);
                        }
                        Ok(tool_text(
                            format::render_fix_outcome_compact(&outcome),
                            false,
                        ))
                    }
                    Err(e) => Ok(tool_text(format!("error: {e}"), true)),
                }
            }
            "packs" => {
                let (detected_set, active_set, local_packs) = match self.workspace_for(path) {
                    Ok(ws) => {
                        let detected: HashSet<String> = ws
                            .detected_pack_ids()
                            .into_iter()
                            .map(|s| s.to_string())
                            .collect();
                        let active: HashSet<String> = ws
                            .active_packs()
                            .iter()
                            .filter(|p| !p.pack.id.is_empty())
                            .map(|p| p.pack.id.to_ascii_lowercase())
                            .collect();
                        (detected, active, ws.local_packs().to_vec())
                    }
                    Err(_) => (HashSet::new(), HashSet::new(), Vec::new()),
                };
                let text = format::render_pack_catalog_text(
                    &rule_packs::catalog(),
                    &local_packs,
                    &detected_set,
                    &active_set,
                    false,
                );
                Ok(tool_text(text, false))
            }
            "packs_inspect" => {
                let id = args.get("id").and_then(Value::as_str).unwrap_or("").trim();
                if id.is_empty() {
                    return Ok(tool_text(
                        "missing required parameter `id`".to_string(),
                        true,
                    ));
                }
                let ws = match self.workspace_for(path) {
                    Ok(w) => w,
                    Err(e) => return Ok(tool_text(e, true)),
                };
                match ws.inspect_pack(id) {
                    Ok(inspect) => Ok(tool_text(format::render_pack_inspect_text(&inspect), false)),
                    Err(e) => Ok(tool_text(format!("error: {e}"), true)),
                }
            }
            "health" => {
                let ws = match self.workspace_for(path) {
                    Ok(w) => w,
                    Err(e) => return Ok(tool_text(e, true)),
                };
                Ok(tool_text(
                    format::render_health_compact(&ws.health()),
                    false,
                ))
            }
            "find" => {
                let query = args.get("query").and_then(Value::as_str).unwrap_or("");
                let kind = args.get("kind").and_then(Value::as_str);
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
                let ws = match self.workspace_for(path) {
                    Ok(w) => w,
                    Err(e) => return Ok(tool_text(e, true)),
                };
                Ok(tool_text(
                    format::render_hits_compact(&ws.find(query, kind, limit)),
                    false,
                ))
            }
            "describe" => {
                let sel = args.get("selector").and_then(Value::as_str).unwrap_or("");
                let ws = match self.workspace_for(path) {
                    Ok(w) => w,
                    Err(e) => return Ok(tool_text(e, true)),
                };
                match ws.describe(sel) {
                    Some(d) => Ok(tool_text(format::render_description_compact(&d), false)),
                    None => Ok(tool_text(format!("not found: {sel}"), true)),
                }
            }
            "uses" => {
                let sel = args.get("selector").and_then(Value::as_str).unwrap_or("");
                let ws = match self.workspace_for(path) {
                    Ok(w) => w,
                    Err(e) => return Ok(tool_text(e, true)),
                };
                match ws.uses(sel) {
                    Some(e) => Ok(tool_text(format::render_edges_compact(&e), false)),
                    None => Ok(tool_text(format!("not found: {sel}"), true)),
                }
            }
            "used_by" => {
                let sel = args.get("selector").and_then(Value::as_str).unwrap_or("");
                let ws = match self.workspace_for(path) {
                    Ok(w) => w,
                    Err(e) => return Ok(tool_text(e, true)),
                };
                match ws.used_by(sel) {
                    Some(e) => Ok(tool_text(format::render_edges_compact(&e), false)),
                    None => Ok(tool_text(format!("not found: {sel}"), true)),
                }
            }
            "trace" => {
                let from = args.get("from").and_then(Value::as_str).unwrap_or("");
                let to = args.get("to").and_then(Value::as_str).unwrap_or("");
                let ws = match self.workspace_for(path) {
                    Ok(w) => w,
                    Err(e) => return Ok(tool_text(e, true)),
                };
                match ws.trace(from, to) {
                    Some(p) => Ok(tool_text(format!("{}\n", p.join(" -> ")), false)),
                    None => Ok(tool_text(format!("no path from {from} to {to}"), true)),
                }
            }
            "impact" => {
                let sel = args.get("selector").and_then(Value::as_str).unwrap_or("");
                let ws = match self.workspace_for(path) {
                    Ok(w) => w,
                    Err(e) => return Ok(tool_text(e, true)),
                };
                match ws.impact(sel) {
                    Some(r) => Ok(tool_text(format::render_impact_compact(&r), false)),
                    None => Ok(tool_text(format!("not found: {sel}"), true)),
                }
            }
            _ => Err((-32602, format!("unknown tool: {name}"))),
        }
    }

    fn workspace_for(&mut self, path: &str) -> Result<&Workspace, String> {
        let key = canonical_key(path);
        let fp = compute_disk_fingerprint(&key);
        let held = match self.workspaces.entry(key) {
            Entry::Occupied(held) if held.get().fingerprint == fp => held.into_mut(),
            entry => {
                let workspace = Kndo::open(entry.key()).map_err(|e| format!("error: {e}"))?;
                entry
                    .insert_entry(HeldWorkspace {
                        workspace,
                        fingerprint: fp,
                    })
                    .into_mut()
            }
        };
        Ok(&held.workspace)
    }
}

/// Fast stat-only FNV-1a fingerprint over discovered project files and `.kndo/packs/*.toml` (`path`, `len`, `mtime`).
fn compute_disk_fingerprint(root: &Path) -> u64 {
    let Ok(src) = DiskSource::new(root) else {
        return 0;
    };
    let Ok(mut files) = src.list_files() else {
        return 0;
    };
    if let Ok(local_packs) = src.list_local_packs() {
        files.extend(local_packs);
    }
    let mut h: u64 = 0xcbf29ce484222325;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x100000001b3);
        }
    };
    for p in &files {
        mix(&mut h, p.as_str().as_bytes());
        mix(&mut h, &[0]);
        if let Ok(meta) = std::fs::metadata(root.join(p.as_str())) {
            mix(&mut h, &meta.len().to_le_bytes());
            if let Ok(mtime) = meta.modified()
                && let Ok(dur) = mtime.duration_since(UNIX_EPOCH)
            {
                mix(&mut h, &dur.as_secs().to_le_bytes());
                mix(&mut h, &dur.subsec_nanos().to_le_bytes());
            }
        }
    }
    h
}

pub fn serve(reader: impl BufRead, mut writer: impl Write) -> std::io::Result<()> {
    let mut server = McpServer::default();
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(resp) = server.handle_line(&line) {
            match writeln!(writer, "{resp}").and_then(|()| writer.flush()) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

fn parse_only_checks(args: &Value) -> Result<CheckOptions, String> {
    match args.get("only").and_then(Value::as_str) {
        Some(raw) => {
            let mut selected = Vec::new();
            for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let Some(c) = Check::ALL.iter().copied().find(|c| c.as_str() == part) else {
                    return Err(format!("unknown check `{part}`"));
                };
                selected.push(c);
            }
            Ok(CheckOptions::only(selected))
        }
        None => Ok(CheckOptions::default()),
    }
}

fn canonical_key(path: &str) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path))
}

fn tool_text(text: String, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

fn err_resp(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tools_list() -> Value {
    json!({
        "tools": [
            { "name": "check", "description": "Analyze project (auto-reloads on disk edits; supports only, min_confidence, and since git ref)", "inputSchema": { "type": "object", "properties": { "path": { "type": "string" }, "only": { "type": "string" }, "min_confidence": { "type": "string", "enum": ["certain", "probable", "possible"] }, "since": { "type": "string" } } } },
            { "name": "plan_fixes", "description": "Preview deterministic autofixes and unified diff without modifying files", "inputSchema": { "type": "object", "properties": { "path": { "type": "string" }, "include_unsafe": { "type": "boolean" }, "delete_files": { "type": "boolean" }, "only": { "type": "string" }, "since": { "type": "string" }, "min_confidence": { "type": "string", "enum": ["certain", "probable", "possible"] } } } },
            { "name": "apply_fixes", "description": "Apply deterministic autofixes with Tree-sitter syntax verification and optional cascade", "inputSchema": { "type": "object", "properties": { "path": { "type": "string" }, "include_unsafe": { "type": "boolean" }, "cascade": { "type": "boolean" }, "delete_files": { "type": "boolean" }, "only": { "type": "string" }, "since": { "type": "string" }, "min_confidence": { "type": "string", "enum": ["certain", "probable", "possible"] } } } },
            { "name": "packs", "description": "List built-in rule pack catalog and local .kndo/packs/*.toml packs with detected/active status", "inputSchema": { "type": "object", "properties": { "path": { "type": "string" } } } },
            { "name": "packs_inspect", "description": "Inspect a built-in or local rule pack (DAG inheritance chain, origin, and rules summary)", "inputSchema": { "type": "object", "properties": { "path": { "type": "string" }, "id": { "type": "string" } }, "required": ["id"] } },
            { "name": "health", "description": "Project health and resolution accuracy summary", "inputSchema": { "type": "object", "properties": { "path": { "type": "string" } } } },
            { "name": "find", "description": "Search files and symbols by name", "inputSchema": { "type": "object", "properties": { "path": { "type": "string" }, "query": { "type": "string" }, "kind": { "type": "string" }, "limit": { "type": "integer" } }, "required": ["query"] } },
            { "name": "describe", "description": "Describe one file or symbol", "inputSchema": { "type": "object", "properties": { "path": { "type": "string" }, "selector": { "type": "string" } }, "required": ["selector"] } },
            { "name": "uses", "description": "Direct outgoing dependencies of a file or symbol", "inputSchema": { "type": "object", "properties": { "path": { "type": "string" }, "selector": { "type": "string" } }, "required": ["selector"] } },
            { "name": "used_by", "description": "Direct incoming references to a file or symbol", "inputSchema": { "type": "object", "properties": { "path": { "type": "string" }, "selector": { "type": "string" } }, "required": ["selector"] } },
            { "name": "trace", "description": "Shortest dependency path between two selectors", "inputSchema": { "type": "object", "properties": { "path": { "type": "string" }, "from": { "type": "string" }, "to": { "type": "string" } }, "required": ["from", "to"] } },
            { "name": "impact", "description": "Transitive blast radius of changing or deleting a node", "inputSchema": { "type": "object", "properties": { "path": { "type": "string" }, "selector": { "type": "string" } }, "required": ["selector"] } }
        ]
    })
}
