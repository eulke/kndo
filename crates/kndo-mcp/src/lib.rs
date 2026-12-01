//! Thin MCP (Model Context Protocol) server over stdio connected to the exact
//! same `kndo::Workspace` API as `kndo-cli` and Rust library consumers.

use kndo::analyze::CheckOptions;
use kndo::{format, Kndo, Workspace};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;

const PROTOCOL_VERSION: &str = "2025-06-18";

#[derive(Default)]
pub struct McpServer {
    workspaces: BTreeMap<PathBuf, Workspace>,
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
        let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
        let path = args.get("path").and_then(Value::as_str).unwrap_or(".");

        match name {
            "check" => {
                // Always refresh the held workspace on explicit `check`.
                let key = canonical_key(path);
                let ws = match Kndo::open(&key) {
                    Ok(ws) => ws,
                    Err(e) => return Ok(tool_text(format!("error: {e}"), true)),
                };
                let text = format::render_report_compact(&ws.check(CheckOptions::default()));
                self.workspaces.insert(key, ws);
                Ok(tool_text(text, false))
            }
            "health" => {
                let ws = match self.workspace_for(path) {
                    Ok(w) => w,
                    Err(e) => return Ok(tool_text(e, true)),
                };
                Ok(tool_text(format::render_health_compact(&ws.health()), false))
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
        if !self.workspaces.contains_key(&key) {
            let ws = Kndo::open(&key).map_err(|e| format!("error: {e}"))?;
            self.workspaces.insert(key.clone(), ws);
        }
        Ok(&self.workspaces[&key])
    }
}

pub fn serve(reader: impl BufRead, mut writer: impl Write) -> std::io::Result<()> {
    let mut server = McpServer::default();
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(resp) = server.handle_line(&line) {
            writeln!(writer, "{resp}")?;
            writer.flush()?;
        }
    }
    Ok(())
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
            { "name": "check", "description": "Analyze project and refresh cached graph", "inputSchema": { "type": "object", "properties": { "path": { "type": "string" } } } },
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
