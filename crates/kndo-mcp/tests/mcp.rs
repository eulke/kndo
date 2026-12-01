use kndo_mcp::McpServer;
use serde_json::json;

#[test]
fn mcp_initialize_list_and_query_hold_same_workspace() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"name":"mcp-demo","private":true,"main":"src/index.ts"}"#,
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/index.ts"),
        "import { greet } from './greet';\nexport function main() { greet(); }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/greet.ts"),
        "export function greet() {}\nexport function unusedFn() {}\n",
    )
    .unwrap();

    let mut server = McpServer::default();
    let init = server
        .handle_line(&json!({"jsonrpc":"2.0","id":1,"method":"initialize"}).to_string())
        .unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "kndo-mcp");

    let list = server
        .handle_line(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}).to_string())
        .unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert!(tools.len() >= 8);

    let root = dir.path().to_str().unwrap();
    let check = server
        .handle_line(
            &json!({
                "jsonrpc":"2.0","id":3,"method":"tools/call",
                "params":{"name":"check","arguments":{"path":root}}
            })
            .to_string(),
        )
        .unwrap();
    let text = check["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("unusedFn"), "expected unusedFn in MCP check output:\n{text}");

    let used_by = server
        .handle_line(
            &json!({
                "jsonrpc":"2.0","id":4,"method":"tools/call",
                "params":{"name":"used_by","arguments":{"path":root,"selector":"src/greet.ts#greet"}}
            })
            .to_string(),
        )
        .unwrap();
    let ub_text = used_by["result"]["content"][0]["text"].as_str().unwrap();
    assert!(ub_text.contains("src/index.ts#main"), "expected caller in MCP used_by:\n{ub_text}");

    // Modify disk file and verify live incremental reload picks up the new symbol immediately.
    std::fs::write(
        dir.path().join("src/greet.ts"),
        "export function greet() {}\nexport function brandNewLiveSymbol() {}\n",
    )
    .unwrap();
    let find_live = server
        .handle_line(
            &json!({
                "jsonrpc":"2.0","id":5,"method":"tools/call",
                "params":{"name":"find","arguments":{"path":root,"query":"brandNewLiveSymbol"}}
            })
            .to_string(),
        )
        .unwrap();
    let live_text = find_live["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        live_text.contains("brandNewLiveSymbol"),
        "expected MCP live-reload to pick up newly written symbol:\n{live_text}"
    );

    // Verify `packs` tool lists built-in RulePack store entries.
    let packs = server
        .handle_line(
            &json!({
                "jsonrpc":"2.0","id":6,"method":"tools/call",
                "params":{"name":"packs","arguments":{"path":root}}
            })
            .to_string(),
        )
        .unwrap();
    let packs_text = packs["result"]["content"][0]["text"].as_str().unwrap();
    assert!(packs_text.contains("nextjs") && packs_text.contains("fastapi"));
}
