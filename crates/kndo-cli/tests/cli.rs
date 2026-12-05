#![cfg(test)]

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempProject {
    path: PathBuf,
}

impl TempProject {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("kndo-cli-v2-{label}-{}-{id}", std::process::id()));
        if dir.exists() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        std::fs::create_dir_all(&dir).expect("create temp project dir");
        Self { path: dir }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, rel: &str, content: &str) {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }
        std::fs::write(full, content).expect("write fixture file");
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn kndo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_kndo")
}

#[test]
fn cli_sarif_baseline_diff_only_and_kndo_ignore() {
    let proj = TempProject::new("sarif");
    proj.write(
        "package.json",
        r#"{"name":"sarif-demo","private":true,"main":"src/index.ts"}"#,
    );
    proj.write(
        ".kndo/packs/arch.toml",
        r#"
[pack]
id = "arch"

[[boundaries]]
id = "no-ui-to-db"
severity = "error"
from = ["src/ui/**"]
forbid_imports_to = ["src/db/**"]

[[metrics]]
id = "max-fan-out"
severity = "warning"
target = "file"
measure = "fan-out"
max = 10

[[patterns]]
id = "no-legacy"
severity = "warning"
forbid_calls = ["legacyCall"]
"#,
    );
    proj.write(
        "src/index.ts",
        "import { renderView } from './ui/view';\nexport function main() { renderView(); }\n",
    );
    proj.write(
        "src/db/repo.ts",
        "export function queryDb() {}\nexport function legacyCall() {}\n",
    );
    proj.write(
        "src/ui/view.ts",
        "import { queryDb, legacyCall } from '../db/repo';\nexport function renderView() { queryDb(); legacyCall(); }\n// kndo-ignore: unused\nexport function suppressedDead() {}\n",
    );

    // 1. `kndo check --format sarif` with `kndo-ignore` + graph-assertion ruleId
    let sarif_out = Command::new(kndo_bin())
        .args([
            "check",
            "--no-cache",
            "--format",
            "sarif",
            "--fail-on",
            "none",
        ])
        .arg(proj.path())
        .output()
        .expect("run kndo check --format sarif");
    assert!(
        sarif_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&sarif_out.stderr)
    );
    let sarif: Value = serde_json::from_slice(&sarif_out.stdout).expect("valid sarif json");
    assert_eq!(sarif["version"], "2.1.0");
    assert_eq!(
        sarif["$schema"],
        "https://json.schemastore.org/sarif-2.1.0.json"
    );
    let run = &sarif["runs"][0];
    assert_eq!(run["tool"]["driver"]["name"], "kndo");
    assert_eq!(run["invocations"][0]["properties"]["suppressedCount"], 1);

    let rules = run["tool"]["driver"]["rules"].as_array().unwrap();
    assert!(
        rules.iter().any(|r| r["id"] == "boundary/no-ui-to-db"),
        "expected boundary/no-ui-to-db rule in driver.rules: {rules:?}"
    );
    assert!(
        rules.iter().any(|r| r["id"] == "pattern/no-legacy"),
        "expected pattern/no-legacy rule in driver.rules: {rules:?}"
    );

    let results = run["results"].as_array().unwrap();
    let boundary_res = results
        .iter()
        .find(|r| r["ruleId"] == "boundary/no-ui-to-db")
        .expect("boundary result");
    assert_eq!(boundary_res["level"], "error");
    assert!(
        boundary_res["fingerprints"]["kndo/v1"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert_eq!(
        boundary_res["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
        "src/ui/view.ts"
    );
    assert_eq!(boundary_res["properties"]["check"], "boundary");
    assert_eq!(boundary_res["properties"]["ruleId"], "no-ui-to-db");
    assert_eq!(boundary_res["properties"]["pack"], "arch");

    // 2. `--only boundary,metric,pattern` filters exclusively to graph-assertion checks
    let only_out = Command::new(kndo_bin())
        .args([
            "check",
            "--no-cache",
            "--only",
            "boundary,metric,pattern",
            "--format",
            "json",
            "--fail-on",
            "none",
        ])
        .arg(proj.path())
        .output()
        .expect("run kndo check --only boundary,metric,pattern");
    assert!(only_out.status.success());
    let only_report: Value = serde_json::from_slice(&only_out.stdout).unwrap();
    let only_findings = only_report["findings"].as_array().unwrap();
    assert!(!only_findings.is_empty());
    assert!(
        only_findings
            .iter()
            .all(|f| matches!(f["check"].as_str(), Some("boundary" | "metric" | "pattern")))
    );

    // 3. Baseline + new violation -> `--baseline --format sarif` emits `baselineState = "new"`
    let base_out = Command::new(kndo_bin())
        .arg("baseline")
        .arg(proj.path())
        .output()
        .expect("run kndo baseline");
    assert!(base_out.status.success());

    // Commit baseline state to git so we can also test `--diff HEAD` below.
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(proj.path())
            .env("GIT_AUTHOR_NAME", "kndo")
            .env("GIT_AUTHOR_EMAIL", "kndo@example.com")
            .env("GIT_COMMITTER_NAME", "kndo")
            .env("GIT_COMMITTER_EMAIL", "kndo@example.com")
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init", "-q"]);
    run_git(&["add", "."]);
    run_git(&["commit", "-q", "-m", "initial"]);

    // Add a new boundary violation after baseline + HEAD commit
    proj.write(
        "src/ui/extra.ts",
        "import { queryDb } from '../db/repo';\nexport function extraView() { queryDb(); }\n",
    );
    proj.write(
        "src/index.ts",
        "import { renderView } from './ui/view';\nimport { extraView } from './ui/extra';\nexport function main() { renderView(); extraView(); }\n",
    );

    let baseline_sarif_out = Command::new(kndo_bin())
        .args([
            "check",
            "--no-cache",
            "--baseline",
            "--format",
            "sarif",
            "--fail-on",
            "none",
        ])
        .arg(proj.path())
        .output()
        .expect("run kndo check --baseline --format sarif");
    assert!(baseline_sarif_out.status.success());
    let base_sarif: Value = serde_json::from_slice(&baseline_sarif_out.stdout).unwrap();
    let base_results = base_sarif["runs"][0]["results"].as_array().unwrap();
    assert!(
        base_results.iter().any(|r| {
            r["ruleId"] == "boundary/no-ui-to-db"
                && r["baselineState"] == "new"
                && r["locations"][0]["physicalLocation"]["artifactLocation"]["uri"]
                    == "src/ui/extra.ts"
        }),
        "expected new baselineState on src/ui/extra.ts: {base_results:?}"
    );

    let diff_sarif_out = Command::new(kndo_bin())
        .args([
            "check",
            "--no-cache",
            "--diff",
            "HEAD",
            "--format",
            "sarif",
            "--fail-on",
            "none",
        ])
        .arg(proj.path())
        .output()
        .expect("run kndo check --diff HEAD --format sarif");
    assert!(
        diff_sarif_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&diff_sarif_out.stderr)
    );
    let diff_sarif: Value = serde_json::from_slice(&diff_sarif_out.stdout).unwrap();
    let diff_results = diff_sarif["runs"][0]["results"].as_array().unwrap();
    assert!(
        diff_results.iter().any(|r| {
            r["ruleId"] == "boundary/no-ui-to-db"
                && r["baselineState"] == "new"
                && r["locations"][0]["physicalLocation"]["artifactLocation"]["uri"]
                    == "src/ui/extra.ts"
        }),
        "expected new baselineState in --diff HEAD --format sarif: {diff_results:?}"
    );
}

#[test]
fn cli_packs_list_inspect_pack_flag_and_init() {
    let proj = TempProject::new("packs");
    proj.write(
        "package.json",
        r#"{"name":"next-demo","private":true,"main":"src/index.ts","dependencies":{"react":"^19.0.0","next":"^15.0.0"}}"#,
    );
    proj.write(
        ".kndo/packs/team.toml",
        r#"
[pack]
id = "team"
description = "Team Next.js extensions"
ecosystem = "js"
extends = ["nextjs"]

[[patterns]]
id = "no-eval"
severity = "warning"
forbid_calls = ["eval"]
"#,
    );
    proj.write("src/index.ts", "export function main() {}\n");

    // 1. `kndo packs <dir>` (text + json)
    let packs_text = Command::new(kndo_bin())
        .arg("packs")
        .arg(proj.path())
        .output()
        .expect("run kndo packs <dir>");
    assert!(packs_text.status.success());
    let text_str = String::from_utf8_lossy(&packs_text.stdout);
    assert!(text_str.contains("team") && text_str.contains("local, active"));
    assert!(text_str.contains("nextjs") && text_str.contains("detected, active"));

    let packs_detected = Command::new(kndo_bin())
        .args(["packs", "--detected", "--format", "json"])
        .arg(proj.path())
        .output()
        .expect("run kndo packs --detected --format json");
    assert!(packs_detected.status.success());
    let det_json: Value = serde_json::from_slice(&packs_detected.stdout).unwrap();
    let det_arr = det_json.as_array().unwrap();
    assert!(
        det_arr
            .iter()
            .any(|p| p["id"] == "nextjs" && p["detected"] == true)
    );
    assert!(
        det_arr
            .iter()
            .any(|p| p["id"] == "react" && p["detected"] == true)
    );

    // 2. `kndo packs inspect nextjs` and `kndo packs inspect team`
    let inspect_next = Command::new(kndo_bin())
        .args(["packs", "inspect", "nextjs", "--path"])
        .arg(proj.path())
        .output()
        .expect("run kndo packs inspect nextjs");
    assert!(
        inspect_next.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&inspect_next.stderr)
    );
    let next_str = String::from_utf8_lossy(&inspect_next.stdout);
    assert!(next_str.contains("react -> nextjs"), "{next_str}");

    let inspect_team_json = Command::new(kndo_bin())
        .args(["packs", "inspect", "team", "--format", "json", "--path"])
        .arg(proj.path())
        .output()
        .expect("run kndo packs inspect team --format json");
    assert!(inspect_team_json.status.success());
    let team_json: Value = serde_json::from_slice(&inspect_team_json.stdout).unwrap();
    assert_eq!(team_json["source_kind"], "local");
    assert_eq!(
        team_json["extends_chain"],
        serde_json::json!(["react", "nextjs", "team"])
    );
    assert_eq!(team_json["summary"]["assertions"]["patterns"], 1);

    // 3. `--pack <FILE>` applies knowledge (`[workspace].ignore_dirs`) + assertion (`[[boundaries]]`)
    proj.write(
        "external-pack.toml",
        r#"
[pack]
id = "ext-pack"

[workspace]
ignore_dirs = ["ignored_gen"]

[[boundaries]]
id = "no-index-to-secret"
severity = "error"
from = ["src/index.ts"]
forbid_imports_to = ["src/secret/**"]
"#,
    );
    proj.write(
        "ignored_gen/dead_ignored.ts",
        "export const deadIgnored = 1;\n",
    );
    proj.write("src/secret/key.ts", "export const secretKey = 'x';\n");
    proj.write(
        "src/index.ts",
        "import { secretKey } from './secret/key';\nexport function main() { return secretKey; }\n",
    );

    let ext_out = Command::new(kndo_bin())
        .args([
            "check",
            "--no-cache",
            "--format",
            "json",
            "--fail-on",
            "none",
            "--pack",
        ])
        .arg(proj.path().join("external-pack.toml"))
        .arg(proj.path())
        .output()
        .expect("run kndo check --pack <file>");
    assert!(
        ext_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ext_out.stderr)
    );
    let ext_report: Value = serde_json::from_slice(&ext_out.stdout).unwrap();
    let ext_findings = ext_report["findings"].as_array().unwrap();
    assert!(
        !ext_findings
            .iter()
            .any(|f| f["subject"]["path"] == "ignored_gen/dead_ignored.ts"),
        "pack ignore_dirs via --pack must ignore ignored_gen/: {ext_findings:?}"
    );
    assert!(
        ext_findings
            .iter()
            .any(|f| f["check"] == "boundary" && f["rule_id"] == "no-index-to-secret"),
        "pack boundary via --pack must fire: {ext_findings:?}"
    );

    // `--pack <builtin_id>` also works, while removed v1 `--preset` is rejected
    let builtin_pack_out = Command::new(kndo_bin())
        .args([
            "check",
            "--no-cache",
            "--pack",
            "react",
            "--fail-on",
            "none",
        ])
        .arg(proj.path())
        .output()
        .expect("run kndo check --pack react");
    assert!(builtin_pack_out.status.success());

    let preset_out = Command::new(kndo_bin())
        .args(["check", "--preset", "react"])
        .arg(proj.path())
        .output()
        .expect("run removed --preset");
    assert!(!preset_out.status.success());

    // 4. `kndo init --dry-run` and `kndo init` emit valid RulePack `kndo.toml`
    let init_out = Command::new(kndo_bin())
        .args(["init", "--dry-run"])
        .arg(proj.path())
        .output()
        .expect("run kndo init --dry-run");
    assert!(init_out.status.success());
    let init_toml = String::from_utf8_lossy(&init_out.stdout);
    assert!(init_toml.contains("[pack]"));
    assert!(init_toml.contains("# extends ="));
    assert!(init_toml.contains("[overrides]"));
    assert!(init_toml.contains("# auto_packs = false"));
    assert!(!init_toml.contains("presets ="));
    assert!(!init_toml.contains("pack_files"));
    assert!(!init_toml.contains("auto_presets"));
    assert!(!init_toml.contains("[checks]"));
    assert!(
        kndo::parse_project_config(&init_toml).is_ok(),
        "kndo init output must validate as RulePack kndo.toml:\n{init_toml}"
    );
}

#[test]
fn cli_pack_builtin_not_shadowed_by_directory() {
    let proj = TempProject::new("pack-dir-shadow");
    proj.write(
        "package.json",
        r#"{"name":"react-dir-demo","private":true,"main":"src/index.ts"}"#,
    );
    proj.write("src/index.ts", "export function main() {}\n");
    proj.write("react/placeholder.ts", "export const x = 1;\n");

    let out = Command::new(kndo_bin())
        .current_dir(proj.path())
        .args([
            "check",
            ".",
            "--no-cache",
            "--pack",
            "react",
            "--fail-on",
            "none",
        ])
        .output()
        .expect("run kndo check . --pack react with react/ directory");
    assert!(
        out.status.success(),
        "expected kndo check . --pack react to resolve built-in pack despite react/ dir; exit={:?}, stderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn cli_packs_propagates_kndo_toml_errors() {
    let empty_proj = TempProject::new("packs-no-config");
    empty_proj.write("src/index.ts", "export function main() {}\n");
    let no_cfg = Command::new(kndo_bin())
        .args(["packs", "--detected"])
        .arg(empty_proj.path())
        .output()
        .expect("run kndo packs --detected without kndo.toml");
    assert!(
        no_cfg.status.success(),
        "expected success when no kndo.toml exists; stderr={}",
        String::from_utf8_lossy(&no_cfg.stderr)
    );

    let valid_proj = TempProject::new("packs-valid-v2");
    valid_proj.write("src/index.ts", "export function main() {}\n");
    valid_proj.write(
        "kndo.toml",
        "[pack]\nextends = [\"react\"]\n\n[overrides]\ndisable_checks = []\n",
    );
    let valid_cfg = Command::new(kndo_bin())
        .args(["packs", "--detected"])
        .arg(valid_proj.path())
        .output()
        .expect("run kndo packs --detected with valid kndo.toml");
    assert!(
        valid_cfg.status.success(),
        "expected success with valid kndo.toml; stderr={}",
        String::from_utf8_lossy(&valid_cfg.stderr)
    );

    let unknown_key_proj = TempProject::new("packs-unknown-key");
    unknown_key_proj.write("src/index.ts", "export function main() {}\n");
    unknown_key_proj.write("kndo.toml", "presets = [\"react\"]\n");
    let unknown_key_out = Command::new(kndo_bin())
        .args(["packs", "--detected"])
        .arg(unknown_key_proj.path())
        .output()
        .expect("run kndo packs --detected with unknown key in kndo.toml");
    assert_eq!(
        unknown_key_out.status.code(),
        Some(2),
        "expected exit code 2 for unknown key in kndo.toml; stdout={}, stderr={}",
        String::from_utf8_lossy(&unknown_key_out.stdout),
        String::from_utf8_lossy(&unknown_key_out.stderr)
    );
    let unknown_key_stderr = String::from_utf8_lossy(&unknown_key_out.stderr);
    assert!(
        unknown_key_stderr.contains("kndo.toml") && unknown_key_stderr.contains("presets"),
        "expected actionable kndo.toml error in stderr, got: {unknown_key_stderr}"
    );

    let invalid_proj = TempProject::new("packs-invalid-toml");
    invalid_proj.write("src/index.ts", "export function main() {}\n");
    invalid_proj.write("kndo.toml", "[pack\nbroken = true\n");
    let invalid_out = Command::new(kndo_bin())
        .args(["packs", "--detected"])
        .arg(invalid_proj.path())
        .output()
        .expect("run kndo packs --detected with invalid syntax kndo.toml");
    assert_eq!(
        invalid_out.status.code(),
        Some(2),
        "expected exit code 2 for invalid kndo.toml syntax; stdout={}, stderr={}",
        String::from_utf8_lossy(&invalid_out.stdout),
        String::from_utf8_lossy(&invalid_out.stderr)
    );
    let invalid_stderr = String::from_utf8_lossy(&invalid_out.stderr);
    assert!(
        !invalid_stderr.trim().is_empty(),
        "expected non-empty error on stderr for invalid kndo.toml"
    );
}

#[test]
fn cli_zero_ceremony_pack_text_since_fail_on_and_ignore() {
    let proj = TempProject::new("zero-ceremony");
    proj.write(
        "package.json",
        r#"{"name":"zero-ceremony-demo","private":true,"main":"src/index.ts"}"#,
    );
    // Zero-ceremony `.kndo/packs/no-header.toml`: omits `[pack]` completely -> id = "no-header", active by default.
    proj.write(
        ".kndo/packs/no-header.toml",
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
    );
    proj.write(
        "external-inspect.toml",
        "[pack]\nid = \"ext-inspect\"\ndescription = \"External inspectable pack\"\n",
    );
    proj.write(
        "src/db/repo.ts",
        "/** @deprecated */\nexport function oldQuery() {}\nexport function newQuery() {}\n",
    );
    proj.write(
        "src/ui/view.ts",
        r#"// kndo-ignore: boundary
import { oldQuery, newQuery } from '../db/repo';

// kndo-ignore: max-params
export function okTwoParams(a: number, b: number) {
    // kndo-ignore: pattern
    oldQuery();
    return a + b;
}

export function activeView(x: number, y: number) {
    newQuery();
    oldQuery();
    return x + y;
}
"#,
    );
    proj.write(
        "src/index.ts",
        "import { okTwoParams, activeView } from './ui/view';\nexport function main() { return okTwoParams(1, 2) + activeView(3, 4); }\n",
    );

    // 1. `kndo packs --format json` (without `--detected`) includes `no-header` with source_kind = "local"
    let packs_json_out = Command::new(kndo_bin())
        .args(["packs", "--format", "json"])
        .arg(proj.path())
        .output()
        .expect("run kndo packs --format json");
    assert!(packs_json_out.status.success());
    let packs_json: Value = serde_json::from_slice(&packs_json_out.stdout).unwrap();
    let packs_arr = packs_json.as_array().unwrap();
    assert!(
        packs_arr
            .iter()
            .any(|p| p["id"] == "no-header" && p["origin"] == "local" && p["active"] == true),
        "zero-ceremony no-header.toml must appear active in `kndo packs --format json`: {packs_arr:?}"
    );

    // 2. `kndo packs inspect ./external-inspect.toml --path <dir>`
    let inspect_file = Command::new(kndo_bin())
        .args(["packs", "inspect", "./external-inspect.toml", "--path"])
        .arg(proj.path())
        .output()
        .expect("run kndo packs inspect ./external-inspect.toml");
    assert!(
        inspect_file.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&inspect_file.stderr)
    );
    let inspect_stdout = String::from_utf8_lossy(&inspect_file.stdout);
    assert!(
        inspect_stdout.contains("ext-inspect"),
        "expected ext-inspect in inspect output:\n{inspect_stdout}"
    );

    // 3. `kndo check --format text` includes graph-assertion findings + suppression counts, and `--fail-on error` exits 1?
    // First test `--fail-on warning` with unsuppressed `max-params` / `no-deprecated-calls`, and `--fail-on error` with unsuppressed boundary!
    let text_out = Command::new(kndo_bin())
        .args([
            "check",
            "--no-cache",
            "--only",
            "boundary,metric,pattern",
            "--format",
            "text",
            "--fail-on",
            "none",
        ])
        .arg(proj.path())
        .output()
        .expect("run kndo check --format text");
    assert!(text_out.status.success());
    let text_str = String::from_utf8_lossy(&text_out.stdout);
    assert!(
        text_str.contains("metric/max-params") && text_str.contains("pattern/no-deprecated-calls"),
        "expected graph-assertion rule_ids in `--format text` output:\n{text_str}"
    );
    assert!(
        text_str.contains("3 suppressed"),
        "expected 3 kndo-ignore suppressions (boundary, max-params, pattern) in text output:\n{text_str}"
    );

    // 4. Commit clean baseline to git, add a new file violating `no-ui-db` (Error), test `--since HEAD` and `--fail-on error` exit code 1!
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(proj.path())
            .env("GIT_AUTHOR_NAME", "kndo")
            .env("GIT_AUTHOR_EMAIL", "kndo@example.com")
            .env("GIT_COMMITTER_NAME", "kndo")
            .env("GIT_COMMITTER_EMAIL", "kndo@example.com")
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init", "-q"]);
    run_git(&["add", "."]);
    run_git(&["commit", "-q", "-m", "initial"]);

    proj.write(
        "src/ui/new_bad.ts",
        "import { newQuery } from '../db/repo';\nexport function badPanel() { newQuery(); }\n",
    );
    let since_fail = Command::new(kndo_bin())
        .args([
            "check",
            "--no-cache",
            "--since",
            "HEAD",
            "--only",
            "boundary,metric,pattern",
            "--format",
            "json",
            "--fail-on",
            "error",
        ])
        .arg(proj.path())
        .output()
        .expect("run kndo check --since HEAD --fail-on error");
    assert_eq!(
        since_fail.status.code(),
        Some(1),
        "expected exit code 1 on Error boundary finding; stdout={}, stderr={}",
        String::from_utf8_lossy(&since_fail.stdout),
        String::from_utf8_lossy(&since_fail.stderr)
    );
    let since_json: Value = serde_json::from_slice(&since_fail.stdout).unwrap();
    let since_findings = since_json["findings"].as_array().unwrap();
    assert!(
        since_findings
            .iter()
            .all(|f| f["subject"]["path"] == "src/ui/new_bad.ts"),
        "--since HEAD must restrict findings to changed src/ui/new_bad.ts: {since_findings:?}"
    );
    assert!(
        since_findings
            .iter()
            .any(|f| f["check"] == "boundary" && f["rule_id"] == "no-ui-db"),
        "expected boundary/no-ui-db in --since HEAD findings: {since_findings:?}"
    );
}
