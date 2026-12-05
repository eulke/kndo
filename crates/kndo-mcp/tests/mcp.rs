#![cfg(test)]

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
    assert_eq!(tools.len(), 12);
    let check_tool = tools.iter().find(|t| t["name"] == "check").unwrap();
    assert!(
        check_tool["inputSchema"]["properties"]
            .get("only")
            .is_some()
    );
    assert!(tools.iter().any(|t| t["name"] == "packs_inspect"));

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
    assert!(
        text.contains("unusedFn"),
        "expected unusedFn in MCP check output:\n{text}"
    );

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
    assert!(
        ub_text.contains("src/index.ts#main"),
        "expected caller in MCP used_by:\n{ub_text}"
    );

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

    // Verify `plan_fixes` previews without modifying disk, then `apply_fixes` cleans `brandNewLiveSymbol`.
    let plan = server
        .handle_line(
            &json!({
                "jsonrpc":"2.0","id":7,"method":"tools/call",
                "params":{"name":"plan_fixes","arguments":{"path":root}}
            })
            .to_string(),
        )
        .unwrap();
    let plan_text = plan["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        plan_text.contains("brandNewLiveSymbol") && plan_text.contains("dry-run"),
        "expected plan_fixes dry-run output:\n{plan_text}"
    );

    let apply = server
        .handle_line(
            &json!({
                "jsonrpc":"2.0","id":8,"method":"tools/call",
                "params":{"name":"apply_fixes","arguments":{"path":root}}
            })
            .to_string(),
        )
        .unwrap();
    let apply_text = apply["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        apply_text.contains("applied") && apply_text.contains("brandNewLiveSymbol"),
        "expected apply_fixes output:\n{apply_text}"
    );

    let after_check = server
        .handle_line(
            &json!({
                "jsonrpc":"2.0","id":9,"method":"tools/call",
                "params":{"name":"check","arguments":{"path":root}}
            })
            .to_string(),
        )
        .unwrap();
    let after_text = after_check["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(
        !after_text.contains("brandNewLiveSymbol"),
        "expected brandNewLiveSymbol to be gone after apply_fixes:\n{after_text}"
    );
}

#[test]
fn mcp_check_only_packs_inspect_and_local_pack_live_reload() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"name":"mcp-v2","private":true,"main":"src/index.ts","dependencies":{"react":"^19.0.0","next":"^15.0.0"}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join(".kndo/packs")).unwrap();
    std::fs::create_dir_all(dir.path().join("src/ui")).unwrap();
    std::fs::create_dir_all(dir.path().join("src/db")).unwrap();
    std::fs::write(
        dir.path().join(".kndo/packs/arch.toml"),
        r#"
[pack]
id = "arch"
description = "Architecture rules"

[[boundaries]]
id = "no-ui-to-db"
severity = "error"
from = ["src/ui/**"]
forbid_imports_to = ["src/db/**"]
"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/db/repo.ts"),
        "export function queryDb() {}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/ui/view.ts"),
        "import { queryDb } from '../db/repo';\nexport function renderView() { queryDb(); eval('1'); }\nexport function unusedHelper() {}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/index.ts"),
        "import { renderView } from './ui/view';\nexport function main() { renderView(); }\n",
    )
    .unwrap();

    let mut server = McpServer::default();
    let root = dir.path().to_str().unwrap();

    // 1. `check` with `only: "boundary,metric,pattern"` returns graph-assertion `rule_id` and skips `unused`.
    let check_only = server
        .handle_line(
            &json!({
                "jsonrpc":"2.0","id":10,"method":"tools/call",
                "params":{"name":"check","arguments":{"path":root,"only":"boundary,metric,pattern"}}
            })
            .to_string(),
        )
        .unwrap();
    let only_text = check_only["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        only_text.contains("boundary/no-ui-to-db"),
        "expected boundary/no-ui-to-db in check output:\n{only_text}"
    );
    assert!(
        !only_text.contains("unusedHelper"),
        "only=boundary,metric,pattern must not emit unusedHelper:\n{only_text}"
    );

    // 2. `packs` lists both built-in packs (`[detected]`) and `.kndo/packs/arch.toml` (`[local]`).
    let packs_resp = server
        .handle_line(
            &json!({
                "jsonrpc":"2.0","id":11,"method":"tools/call",
                "params":{"name":"packs","arguments":{"path":root}}
            })
            .to_string(),
        )
        .unwrap();
    let packs_text = packs_resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        packs_text.contains("arch") && packs_text.contains("[local]"),
        "expected local pack in MCP packs output:\n{packs_text}"
    );
    assert!(
        packs_text.contains("nextjs") && packs_text.contains("[detected]"),
        "expected detected nextjs in MCP packs output:\n{packs_text}"
    );

    // 3. `packs_inspect` inspects both built-in (`nextjs`) and local (`arch`) packs.
    let inspect_next = server
        .handle_line(
            &json!({
                "jsonrpc":"2.0","id":12,"method":"tools/call",
                "params":{"name":"packs_inspect","arguments":{"path":root,"id":"nextjs"}}
            })
            .to_string(),
        )
        .unwrap();
    let inspect_next_text = inspect_next["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(
        inspect_next_text.contains("extends_chain: react -> nextjs"),
        "expected DAG chain in packs_inspect nextjs:\n{inspect_next_text}"
    );

    let inspect_arch = server
        .handle_line(
            &json!({
                "jsonrpc":"2.0","id":13,"method":"tools/call",
                "params":{"name":"packs_inspect","arguments":{"path":root,"id":"arch"}}
            })
            .to_string(),
        )
        .unwrap();
    let inspect_arch_text = inspect_arch["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(
        inspect_arch_text.contains("origin=local")
            && inspect_arch_text.contains("[boundary arch:no-ui-to-db]"),
        "expected local pack boundary summary in packs_inspect arch:\n{inspect_arch_text}"
    );

    // 4. Edit `.kndo/packs/arch.toml` on disk and verify MCP live-reloads via `list_local_packs()`.
    std::fs::write(
        dir.path().join(".kndo/packs/arch.toml"),
        r#"
[pack]
id = "arch"
description = "Architecture rules"

[[boundaries]]
id = "no-ui-to-db"
severity = "error"
from = ["src/ui/**"]
forbid_imports_to = ["src/db/**"]

[[patterns]]
id = "no-eval"
severity = "warning"
forbid_calls = ["eval"]
"#,
    )
    .unwrap();

    let reloaded = server
        .handle_line(
            &json!({
                "jsonrpc":"2.0","id":14,"method":"tools/call",
                "params":{"name":"check","arguments":{"path":root,"only":"pattern"}}
            })
            .to_string(),
        )
        .unwrap();
    let reloaded_text = reloaded["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        reloaded_text.contains("pattern/no-eval"),
        "expected live-reloaded .kndo/packs/arch.toml pattern/no-eval finding:\n{reloaded_text}"
    );
}

#[test]
fn mcp_graph_assertions_deprecated_zero_ceremony_and_kndo_ignore() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"name":"mcp-zero-ceremony","private":true,"main":"src/index.ts"}"#,
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join(".kndo/packs")).unwrap();
    std::fs::create_dir_all(dir.path().join("src/ui")).unwrap();
    std::fs::create_dir_all(dir.path().join("src/db")).unwrap();

    // Zero-ceremony pack omitting `[pack]` header entirely -> id = "no-header", active by default.
    std::fs::write(
        dir.path().join(".kndo/packs/no-header.toml"),
        r#"
[[boundaries]]
id = "no-ui-db"
severity = "error"
from = ["src/ui/**"]
forbid_imports_to = ["src/db/**"]

[[metrics]]
id = "max-params"
severity = "warning"
target = "symbol"
measure = "param-count"
max = 1

[[patterns]]
id = "no-deprecated-calls"
severity = "warning"
forbid_calls = [{ marker = "deprecated" }]
"#,
    )
    .unwrap();

    std::fs::write(
        dir.path().join("src/db/repo.ts"),
        "/** @deprecated */\nexport function legacyDb() {}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/ui/view.ts"),
        r#"// kndo-ignore: boundary
import { legacyDb } from '../db/repo';

// kndo-ignore: metric
export function suppressedMetric(a: number, b: number) {
    // kndo-ignore: no-deprecated-calls
    legacyDb();
    return a + b;
}

export function activeMetricsAndDeprecated(a: number, b: number) {
    legacyDb();
    return a + b;
}
"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/index.ts"),
        "import { suppressedMetric, activeMetricsAndDeprecated } from './ui/view';\nexport function main() { return suppressedMetric(1, 2) + activeMetricsAndDeprecated(3, 4); }\n",
    )
    .unwrap();

    let mut server = McpServer::default();
    let root = dir.path().to_str().unwrap();

    let packs_resp = server
        .handle_line(
            &json!({
                "jsonrpc":"2.0","id":20,"method":"tools/call",
                "params":{"name":"packs","arguments":{"path":root}}
            })
            .to_string(),
        )
        .unwrap();
    let packs_text = packs_resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        packs_text.contains("no-header") && packs_text.contains("[local]"),
        "expected zero-ceremony no-header pack in MCP packs:\n{packs_text}"
    );

    let check_resp = server
        .handle_line(
            &json!({
                "jsonrpc":"2.0","id":21,"method":"tools/call",
                "params":{"name":"check","arguments":{"path":root,"only":"boundary,metric,pattern"}}
            })
            .to_string(),
        )
        .unwrap();
    let check_text = check_resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        check_text.contains("3 suppressed"),
        "expected 3 kndo-ignore suppressions (boundary, metric, no-deprecated-calls):\n{check_text}"
    );
    assert!(
        check_text.contains("metric/max-params")
            && check_text.contains("pattern/no-deprecated-calls")
            && check_text.contains("activeMetricsAndDeprecated"),
        "expected active metric/max-params & pattern/no-deprecated-calls on activeMetricsAndDeprecated:\n{check_text}"
    );
    assert!(
        !check_text.contains("suppressedMetric"),
        "suppressedMetric must be suppressed by kndo-ignore:\n{check_text}"
    );
    assert!(
        !check_text.contains("boundary/no-ui-db"),
        "boundary/no-ui-db must be suppressed by `kndo-ignore: boundary`:\n{check_text}"
    );
}
