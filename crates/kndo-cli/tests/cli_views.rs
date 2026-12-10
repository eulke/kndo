#![cfg(test)]

use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_kndo")
}

fn normalized_words(text: &str) -> Vec<String> {
    surco_tty::strip_sgr(text)
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

fn create_sample_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    fs::write(
        root.join("package.json"),
        r#"{
  "name": "acme-web",
  "version": "1.0.0",
  "private": true,
  "dependencies": {
    "next": "14.0.0",
    "unused-pkg": "1.0.0"
  },
  "devDependencies": {
    "vitest": "2.0.0"
  }
}
"#,
    )
    .expect("write package.json");

    fs::create_dir_all(root.join("src/billing")).expect("mkdir billing");
    fs::create_dir_all(root.join("src/auth")).expect("mkdir auth");
    fs::create_dir_all(root.join("app")).expect("mkdir app");

    // Next.js App Router entry point
    fs::write(
        root.join("app/page.ts"),
        r#"import { computeInvoice } from "../src/billing/invoice";
import { requireAuth } from "../src/auth/middleware";

export default function Page(): number {
    requireAuth();
    return computeInvoice();
}
"#,
    )
    .expect("write app/page.ts");

    // 3-file import cycle with one type-only edge (pricing.ts -> invoice.ts)
    fs::write(
        root.join("src/billing/invoice.ts"),
        r#"import { computeTax } from "./tax";

export interface InvoiceLine {
    amount: number;
}

export function computeInvoice(): number {
    return computeTax(100);
}
"#,
    )
    .expect("write invoice.ts");

    fs::write(
        root.join("src/billing/tax.ts"),
        r#"import { basePrice } from "./pricing";

export function computeTax(v: number): number {
    return basePrice(v) + 1;
}
"#,
    )
    .expect("write tax.ts");

    fs::write(
        root.join("src/billing/pricing.ts"),
        r#"import { InvoiceLine } from "./invoice";

export function basePrice(v: number): number {
    const line: InvoiceLine = { amount: v };
    return line.amount;
}
"#,
    )
    .expect("write pricing.ts");

    // Auth chain + unused symbol for impact/trace/full/fix tests
    fs::write(
        root.join("src/auth/token.ts"),
        r#"export function verifyToken(): boolean {
    return true;
}

export function unusedLegacyHelper(): number {
    return 42;
}
"#,
    )
    .expect("write token.ts");

    fs::write(
        root.join("src/auth/middleware.ts"),
        r#"import { verifyToken } from "./token";

export function requireAuth(): boolean {
    return verifyToken();
}
"#,
    )
    .expect("write middleware.ts");

    // Secondary language file for multi-language `kndo health` bars
    fs::write(
        root.join("scripts_helper.py"),
        "def helper_unused():\n    return 1\n",
    )
    .expect("write scripts_helper.py");

    dir
}

fn run_kndo(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new(bin());
    cmd.current_dir(cwd).args(args);
    cmd.env_remove("NO_COLOR");
    cmd.env_remove("CLICOLOR_FORCE");
    cmd.env_remove("SURCO_LOOK");
    cmd.env_remove("SURCO_GLYPHS");
    cmd.env("TERM", "xterm-256color");
    cmd.env("LC_ALL", "en_US.UTF-8");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("execute kndo")
}

/// The cells after `label` on the first row of `page` that starts with it,
/// one space apart, however wide the columns are drawn.
fn cells(page: &str, label: &str) -> String {
    let row = page
        .lines()
        .map(str::trim_start)
        .find(|row| row.starts_with(label))
        .unwrap_or_else(|| panic!("no row starts with {label:?} in:\n{page}"));
    row[label.len()..]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn help_and_version_render_expected_surfaces() {
    let dir = create_sample_repo();

    // Top-level Unicode help
    let unicode = run_kndo(dir.path(), &["--help"], &[("LC_ALL", "en_US.UTF-8")]);
    assert!(unicode.status.success());
    let out = String::from_utf8_lossy(&unicode.stdout);
    assert!(out.contains("█▄▀ █▄ █ █▀▄ █▀█"), "missing wordmark: {out}");
    assert!(out.contains("diagnose"), "missing diagnose group: {out}");
    assert!(out.contains("clean"), "missing clean group: {out}");
    assert!(out.contains("explore"), "missing explore group: {out}");
    assert!(out.contains("--full"), "missing --full option: {out}");
    assert!(out.contains("--dig"), "missing --dig option: {out}");

    // Top-level --color never + ASCII env fallback
    let ascii = run_kndo(
        dir.path(),
        &["--color", "never", "--help"],
        &[("SURCO_GLYPHS", "ascii")],
    );
    assert!(ascii.status.success());
    let ascii_out = String::from_utf8_lossy(&ascii.stdout);
    assert!(
        ascii_out.contains("kndo") && ascii_out.contains(env!("CARGO_PKG_VERSION")),
        "missing ascii wordmark: {ascii_out}"
    );
    assert!(
        !ascii_out.contains('\x1b'),
        "unexpected ANSI escape: {ascii_out}"
    );
    assert!(
        ascii_out.is_ascii(),
        "expected pure ASCII output under SURCO_GLYPHS=ascii: {ascii_out}"
    );

    // Subcommand help stays Clap's subcommand help
    let sub_help = run_kndo(dir.path(), &["check", "--help"], &[]);
    assert!(sub_help.status.success());
    let sub_out = String::from_utf8_lossy(&sub_help.stdout);
    assert!(
        sub_out.contains("--fail-on") && sub_out.contains("--min-confidence"),
        "expected Clap subcommand options in `kndo check --help`: {sub_out}"
    );

    // --version
    let ver = run_kndo(dir.path(), &["--version"], &[]);
    assert!(ver.status.success());
    let ver_out = String::from_utf8_lossy(&ver.stdout);
    assert!(ver_out.contains("kndo") && ver_out.contains(env!("CARGO_PKG_VERSION")));
}

#[test]
fn check_depths_cycle_diagram_and_formats() {
    let dir = create_sample_repo();
    let root = dir.path();

    // Glance (default)
    let glance = run_kndo(
        root,
        &["check", ".", "--fail-on", "none"],
        &[("LC_ALL", "en_US.UTF-8")],
    );
    assert_eq!(glance.status.code(), Some(0));
    let glance_out = String::from_utf8_lossy(&glance.stdout);
    let glance_lines: Vec<&str> = glance_out.lines().collect();
    // A verdict first, then how much of the graph resolved.
    assert!(
        glance_lines[0].contains("finished") && glance_lines[0].contains("--fail-on none"),
        "{glance_out}"
    );
    assert!(glance_lines[1].contains("resolved"), "{glance_out}");
    // Safe fixes are summed up per check and closed by the command that shows them.
    assert!(
        glance_out.contains("fix now · 2 warnings have a safe fix"),
        "{glance_out}"
    );
    let tally = glance_lines
        .iter()
        .position(|l| l.contains("unused") && l.contains("remove code nothing uses"))
        .unwrap_or_else(|| panic!("missing unused tally row: {glance_out}"));
    assert!(
        glance_lines[tally].trim_end().ends_with("lines"),
        "{glance_out}"
    );
    assert_eq!(glance_lines[tally + 1].trim(), "kndo fix --dry-run");
    assert!(
        !glance_out.contains("unusedLegacyHelper"),
        "the summary names no finding it can fix: {glance_out}"
    );
    // Warnings without a safe fix are listed whole, two lines each.
    assert!(
        glance_out.contains("review · 4 warnings kndo has no safe fix for"),
        "{glance_out}"
    );
    assert!(
        glance_out.contains("acme-web › next · unused-dependency · probable · unsafe fix"),
        "{glance_out}"
    );
    assert!(glance_out.contains("kndo explore"), "{glance_out}");

    // --only lists every finding of the checks it names as two-line rows.
    let only = run_kndo(
        root,
        &["check", ".", "--only", "unused", "--fail-on", "none"],
        &[("LC_ALL", "en_US.UTF-8")],
    );
    let only_out = String::from_utf8_lossy(&only.stdout);
    let only_lines: Vec<&str> = only_out.lines().collect();
    assert!(only_lines[0].contains("2 unused"), "{only_out}");
    let helper = only_lines
        .iter()
        .position(|l| l.contains("`unusedLegacyHelper`"))
        .unwrap_or_else(|| panic!("missing unusedLegacyHelper row: {only_out}"));
    assert!(
        only_lines[helper + 1].contains("src/auth/token.ts:")
            && only_lines[helper + 1].contains(" · unused · certain · safe fix"),
        "second line holds place, check, confidence and fix: {only_out}"
    );
    assert!(
        only_out.contains("kndo check --only unused --full"),
        "{only_out}"
    );

    // --full (Problem + source snippet + ^^^ underline)
    let full = run_kndo(
        root,
        &["check", ".", "--full", "--fail-on", "none"],
        &[("LC_ALL", "en_US.UTF-8")],
    );
    assert_eq!(full.status.code(), Some(0));
    let full_out = String::from_utf8_lossy(&full.stdout);
    assert!(
        full_out.contains("-->"),
        "missing location pointer: {full_out}"
    );
    assert!(
        full_out.contains("^^^"),
        "missing fault underline: {full_out}"
    );
    assert!(
        full_out.contains("unusedLegacyHelper"),
        "missing symbol in snippet: {full_out}"
    );

    // --dig (graph & resolution + 16-char finding IDs)
    let dig = run_kndo(
        root,
        &["check", ".", "--dig", "--fail-on", "none"],
        &[("LC_ALL", "en_US.UTF-8")],
    );
    assert_eq!(dig.status.code(), Some(0));
    let dig_out = String::from_utf8_lossy(&dig.stdout);
    assert!(
        dig_out.contains("graph & resolution"),
        "missing graph & resolution: {dig_out}"
    );
    assert!(dig_out.contains("packs"), "missing packs row: {dig_out}");
    assert!(
        dig_out.contains("nextjs"),
        "missing active nextjs pack: {dig_out}"
    );
    assert!(
        dig_out.contains("kndo baseline"),
        "missing baseline next step: {dig_out}"
    );
    assert!(
        dig_out.contains("  resolved  ") && !dig_out.contains("decided"),
        "one name for resolution: {dig_out}"
    );

    // --only cycle and --only cyclic produce cycle Diagram view
    for flag in ["cycle", "cyclic"] {
        let cyc = run_kndo(
            root,
            &["check", ".", "--only", flag, "--fail-on", "none"],
            &[("LC_ALL", "en_US.UTF-8")],
        );
        assert_eq!(cyc.status.code(), Some(0));
        let cyc_out = String::from_utf8_lossy(&cyc.stdout);
        assert!(cyc_out.contains("import cycle"), "{cyc_out}");
        assert!(cyc_out.contains("edges"), "{cyc_out}");
        assert!(cyc_out.contains("type-only edge"), "{cyc_out}");
        assert!(cyc_out.contains("InvoiceLine"), "{cyc_out}");
    }

    // --format json preserves Report schema
    let json = run_kndo(
        root,
        &["check", ".", "--format", "json", "--fail-on", "none"],
        &[],
    );
    assert_eq!(json.status.code(), Some(0));
    let parsed: serde_json::Value =
        serde_json::from_slice(&json.stdout).expect("valid Report JSON");
    assert!(parsed.get("findings").and_then(|v| v.as_array()).is_some());
    assert!(parsed.get("suppressed").is_some());
    assert!(parsed.get("counts").is_some());
    assert!(parsed.get("health").is_some());

    // --format markdown
    let md = run_kndo(
        root,
        &["check", ".", "--format", "markdown", "--fail-on", "none"],
        &[],
    );
    assert_eq!(md.status.code(), Some(0));
    let md_out = String::from_utf8_lossy(&md.stdout);
    assert!(md_out.contains("# "), "expected markdown heading: {md_out}");

    // --format html
    let html = run_kndo(
        root,
        &["check", ".", "--format", "html", "--fail-on", "none"],
        &[],
    );
    assert_eq!(html.status.code(), Some(0));
    let html_out = String::from_utf8_lossy(&html.stdout);
    assert!(
        html_out.contains("<html") && html_out.contains("--s-ground"),
        "expected Surco HTML page: {html_out}"
    );
}

#[test]
fn check_verdict_follows_fail_on_and_full_opens_each_warning() {
    let dir = create_sample_repo();
    let root = dir.path();
    let first_line = |out: &std::process::Output| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .unwrap_or_default()
            .to_string()
    };

    let failed = run_kndo(root, &["check", ".", "--fail-on", "warning"], &[]);
    assert_eq!(failed.status.code(), Some(1));
    let verdict = first_line(&failed);
    assert!(
        verdict.contains("failed") && verdict.contains("reach --fail-on warning"),
        "{verdict}"
    );

    let below = run_kndo(root, &["check", ".", "--fail-on", "error"], &[]);
    assert_eq!(below.status.code(), Some(0));
    let verdict = first_line(&below);
    assert!(
        verdict.contains("finished") && verdict.contains("none reach --fail-on error"),
        "{verdict}"
    );

    // --full opens each warning: its source, who uses it, the fix, how to keep it, its id.
    let json = run_kndo(root, &["check", ".", "--format", "json"], &[]);
    let report: serde_json::Value = serde_json::from_slice(&json.stdout).expect("report json");
    let helper = report["findings"]
        .as_array()
        .and_then(|all| {
            all.iter()
                .find(|f| f["subject"]["name"] == "unusedLegacyHelper")
        })
        .expect("unusedLegacyHelper finding");
    let id = helper["id"].as_str().expect("finding id");
    let full = run_kndo(root, &["check", ".", "--full", "--fail-on", "none"], &[]);
    let full_out = String::from_utf8_lossy(&full.stdout);
    let fact = |label: &str| {
        full_out
            .lines()
            .find(|l| l.trim_start().starts_with(label))
            .unwrap_or_else(|| panic!("missing `{label}` fact: {full_out}"))
            .to_string()
    };
    assert!(
        fact("used by").contains("nothing in the graph"),
        "{full_out}"
    );
    assert!(
        full_out.lines().any(|l| l.trim_start().starts_with("fix ")
            && l.contains("remove unused function `unusedLegacyHelper` · lines 5 to 7 · −3")),
        "{full_out}"
    );
    assert!(
        full_out
            .lines()
            .any(|l| l.trim_start().starts_with("unsafe fix ")
                && l.contains("remove unused dependency `next`")),
        "an unsafe fix is labelled as one: {full_out}"
    );
    assert!(
        fact("keep it").contains("kndo-ignore: unused -- why it stays"),
        "{full_out}"
    );
    assert!(
        full_out
            .lines()
            .any(|l| l.trim_start().starts_with("id ") && l.trim_end().ends_with(id)),
        "missing id {id}: {full_out}"
    );
    assert!(full_out.contains("no fix"), "{full_out}");
}

#[test]
fn check_without_findings_is_two_lines() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    fs::write(
        root.join("package.json"),
        r#"{"name":"clean","version":"1.0.0","main":"index.ts"}"#,
    )
    .expect("write package.json");
    fs::write(
        root.join("index.ts"),
        "export function main(): number {\n  return 1;\n}\n",
    )
    .expect("write index.ts");

    let out = run_kndo(root, &["check", "."], &[]);
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(
        lines[0].contains("finished") && lines[0].contains("no findings reach --fail-on info"),
        "{text}"
    );
    assert!(
        lines[1].contains("% resolved · 1 file · 1 symbol"),
        "{text}"
    );
}

/// With no entry point, the line under the resolution says what the
/// findings then mean, in every page format. With one, the page has no
/// such line.
#[test]
fn check_says_when_it_finds_no_entry_point() {
    let said = "kndo found no entry point, so only code nothing refers to is reported unused";
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    fs::write(
        root.join("main.py"),
        "def helper():\n    return 2\n\nclass Thing:\n    def old(self):\n        return helper()\n\nif __name__ == \"__main__\":\n    print(Thing())\n",
    )
    .expect("write main.py");

    let out = run_kndo(root, &["check", ".", "--color", "never"], &[]);
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[1].contains("% resolved · 1 file"), "{text}");
    assert!(lines[2].contains(said), "{text}");
    for format in ["markdown", "html"] {
        let out = run_kndo(root, &["check", ".", "--format", format], &[]);
        let page = String::from_utf8_lossy(&out.stdout);
        assert!(page.contains(said), "{format}:\n{page}");
    }

    let rooted = create_sample_repo();
    let out = run_kndo(rooted.path(), &["check", ".", "--color", "never"], &[]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(!text.contains("no entry point"), "{text}");
}

#[test]
fn color_flags_and_no_color_env_are_honored() {
    let dir = create_sample_repo();
    let root = dir.path();

    // Piped stdout with --color auto -> no ANSI escapes
    let auto = run_kndo(
        root,
        &["check", ".", "--color", "auto", "--fail-on", "none"],
        &[],
    );
    assert!(!String::from_utf8_lossy(&auto.stdout).contains('\x1b'));

    // Piped stdout with --color always -> contains ANSI SGR escapes
    let always = run_kndo(
        root,
        &["check", ".", "--color", "always", "--fail-on", "none"],
        &[],
    );
    assert!(
        String::from_utf8_lossy(&always.stdout).contains("\x1b["),
        "expected ANSI escapes under --color always"
    );

    // --color never -> no ANSI escapes even if CLICOLOR_FORCE=1
    let never = run_kndo(
        root,
        &["check", ".", "--color", "never", "--fail-on", "none"],
        &[("CLICOLOR_FORCE", "1")],
    );
    let never_out = String::from_utf8_lossy(&never.stdout);
    let always_out = String::from_utf8_lossy(&always.stdout);
    assert!(!never_out.contains('\x1b'));
    assert_eq!(
        normalized_words(&always_out),
        normalized_words(&surco_tty::strip_sgr(&always_out)),
        "color escapes must never alter extracted facts"
    );
    assert!(
        never_out.contains("safe fixes"),
        "expected proper plural `safe fixes` in: {never_out}"
    );

    // NO_COLOR=1 -> no ANSI escapes under --color auto
    let no_color = run_kndo(
        root,
        &["check", ".", "--fail-on", "none"],
        &[("NO_COLOR", "1"), ("CLICOLOR_FORCE", "1")],
    );
    assert!(!String::from_utf8_lossy(&no_color.stdout).contains('\x1b'));

    // NO_COLOR="" with CLICOLOR_FORCE=1 -> empty NO_COLOR is ignored, color stays enabled
    let empty_no_color = run_kndo(
        root,
        &["check", ".", "--fail-on", "none"],
        &[("NO_COLOR", ""), ("CLICOLOR_FORCE", "1")],
    );
    assert!(
        String::from_utf8_lossy(&empty_no_color.stdout).contains("\x1b["),
        "expected ANSI escapes when NO_COLOR=\"\" and CLICOLOR_FORCE=1"
    );

    // NO_COLOR="0" with CLICOLOR_FORCE=1 -> any non-empty NO_COLOR suppresses ANSI escapes
    let zero_no_color = run_kndo(
        root,
        &["check", ".", "--fail-on", "none"],
        &[("NO_COLOR", "0"), ("CLICOLOR_FORCE", "1")],
    );
    assert!(
        !String::from_utf8_lossy(&zero_no_color.stdout).contains('\x1b'),
        "expected no ANSI escapes when NO_COLOR=\"0\""
    );
}

/// A project whose `Client` is used from two files, its own file, and a
/// test file.
fn create_usages_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    fs::create_dir_all(root.join("src")).expect("mkdir src");
    let files = [
        (
            "package.json",
            r#"{ "name": "links-demo", "version": "1.0.0", "devDependencies": { "vitest": "2.0.0" } }"#,
        ),
        (
            "src/client.ts",
            "export class Client {\n    send(): number {\n        return 1;\n    }\n}\n\n\
             export function makeClient(): Client {\n    return new Client();\n}\n",
        ),
        (
            "src/app.ts",
            "import { Client, makeClient } from \"./client\";\n\n\
             export function run(): number {\n    const a: Client = makeClient();\n    \
             const b: Client = new Client();\n    return a.send() + b.send();\n}\n\n\
             export function check(c: Client): number {\n    return c.send();\n}\n",
        ),
        (
            "src/admin.ts",
            "import { Client } from \"./client\";\n\n\
             export function audit(c: Client): number {\n    return c.send();\n}\n",
        ),
        (
            "src/client.test.ts",
            "import { Client } from \"./client\";\nimport { run } from \"./app\";\n\
             import { audit } from \"./admin\";\nimport { check } from \"./app\";\n\n\
             export function sends(): number {\n    const c = new Client();\n    \
             return c.send() + run() + audit(c) + check(c);\n}\n",
        ),
    ];
    for (path, text) in files {
        fs::write(root.join(path), text).expect("write fixture");
    }
    dir
}

#[test]
fn used_by_groups_references_by_file_and_counts_tests_apart() {
    let dir = create_usages_repo();
    let root = dir.path();

    let page = run_kndo(root, &["used-by", "src/client.ts#Client"], &[]);
    assert!(page.status.success());
    let page = String::from_utf8_lossy(&page.stdout);
    let mut lines = page.lines();
    assert_eq!(
        lines.next(),
        Some("src/client.ts › Client · used by 8 references in 4 files")
    );
    assert_eq!(
        lines.next(),
        Some("  7 outside tests in 3 files · 1 in tests in 1 file")
    );
    // One group per referring file outside tests, largest first; the
    // node's own file is one line.
    let at = |line: &str| {
        page.lines()
            .position(|row| row == line)
            .unwrap_or_else(|| panic!("no line {line:?} in:\n{page}"))
    };
    assert!(at("src/app.ts · 4") < at("src/client.ts · 2, its own file"));
    assert!(at("src/client.ts · 2, its own file") < at("src/admin.ts · 1"));
    assert_eq!(cells(&page, "run"), "3 references first at :4");
    assert_eq!(cells(&page, "check"), "1 reference");
    assert!(!page.contains("makeClient"), "{page}");
    assert!(!page.contains("client.test.ts"), "{page}");
    assert!(
        page.ends_with("… 1 test file, 1 reference · --full lists every reference with its line\n"),
        "{page}"
    );

    // --full lists every group, tests last, with every reference's line.
    let full = run_kndo(root, &["used-by", "src/client.ts#Client", "--full"], &[]);
    let full = String::from_utf8_lossy(&full.stdout);
    assert_eq!(cells(&full, "run"), "3 references :4 :5 :5");
    assert_eq!(cells(&full, "makeClient"), "2 references :7 :8");
    assert_eq!(cells(&full, "sends"), "1 reference :7");
    assert!(!full.contains('…'), "{full}");

    // `uses` reads the other way; its lines are in its own file, so the
    // page names how many references go to each symbol.
    let uses = run_kndo(root, &["uses", "src/app.ts#run"], &[]);
    let uses = String::from_utf8_lossy(&uses.stdout);
    assert!(
        uses.starts_with("src/app.ts › run · refers 6 times to 3 symbols in 1 file\n"),
        "{uses}"
    );
    assert_eq!(cells(&uses, "Client.send"), "2 references");

    // A file is used by the files that import it.
    let file = run_kndo(root, &["used-by", "src/client.ts"], &[]);
    let file = String::from_utf8_lossy(&file.stdout);
    assert!(
        file.starts_with(
            "src/client.ts · imported by 3 files\n  2 files outside tests · 1 file in tests\n"
        ),
        "{file}"
    );
    assert!(
        file.ends_with("… 1 test file · --full lists every file\n"),
        "{file}"
    );

    // JSON keeps one edge per reference.
    let json = run_kndo(
        root,
        &["used-by", "src/client.ts#Client", "--format", "json"],
        &[],
    );
    let edges: serde_json::Value = serde_json::from_slice(&json.stdout).expect("edges JSON");
    assert_eq!(edges.as_array().map(Vec::len), Some(8));
    assert!(edges[0].get("from").is_some() && edges[0].get("line").is_some());
}

#[test]
fn find_names_each_match_and_who_refers_to_the_first() {
    let dir = create_usages_repo();
    let root = dir.path();

    let page = run_kndo(root, &["find", "send"], &[]);
    let page = String::from_utf8_lossy(&page.stdout);
    assert!(page.starts_with("2 symbols match `send`\n"), "{page}");
    assert_eq!(cells(&page, "method"), "Client.send src/client.ts:2");
    assert_eq!(cells(&page, "function"), "sends src/client.test.ts:6");
    assert_eq!(
        cells(&page, "kndo used-by src/client.ts#Client.send"),
        "who refers to the method"
    );

    // At the limit the page counts the first matches and offers more.
    let limited = run_kndo(
        root,
        &["find", "send", "--limit", "1", "--root", "src/.."],
        &[],
    );
    let limited = String::from_utf8_lossy(&limited.stdout);
    assert!(
        limited.starts_with("the first 1 symbol that matches `send`\n"),
        "{limited}"
    );
    assert!(
        limited.contains("kndo used-by src/client.ts#Client.send --root src/.."),
        "{limited}"
    );
    assert_eq!(
        cells(&limited, "kndo find send --root src/.. --limit 2"),
        "see past the first 1"
    );

    let none = run_kndo(root, &["find", "zzz"], &[]);
    assert!(none.status.success());
    let none = String::from_utf8_lossy(&none.stdout);
    assert_eq!(
        none,
        "nothing matches `zzz`\n  try part of the name; find matches any path or name that contains it\n"
    );
    let kind = run_kndo(root, &["find", "zzz", "--kind", "class"], &[]);
    let kind = String::from_utf8_lossy(&kind.stdout);
    assert!(kind.starts_with("no class matches `zzz`\n"), "{kind}");
    assert_eq!(cells(&kind, "kndo find zzz"), "look in every kind");
}

#[test]
fn health_cautions_only_where_it_shows_why() {
    let dir = TempDir::new().expect("tempdir");
    fs::write(
        dir.path().join("main.py"),
        "def run(job):\n    return job.start()\n",
    )
    .expect("write main.py");

    let unicode = run_kndo(dir.path(), &["health", "."], &[]);
    let page = String::from_utf8_lossy(&unicode.stdout);
    assert!(page.starts_with("▲ "), "{page}");
    assert_eq!(
        cells(&page, "┄ ambiguous"),
        "1 100.0% kndo could not pin them to one target"
    );
    assert_eq!(
        cells(&page, "Python"),
        format!("1 0.0% {} ▲ nothing in it resolved", "░".repeat(20))
    );

    // Without a UTF-8 locale the bars and marks are drawn in ASCII, not cut.
    let ascii = run_kndo(dir.path(), &["health", "."], &[("LC_ALL", "C")]);
    let page = String::from_utf8_lossy(&ascii.stdout);
    assert!(page.is_ascii(), "{page}");
    assert_eq!(
        cells(&page, "Python"),
        format!("1 0.0% {} ^ nothing in it resolved", "_".repeat(20))
    );
}

#[test]
fn health_init_packs_baseline_and_navigation_commands() {
    let dir = create_sample_repo();
    let root = dir.path();

    // kndo health (text + json + markdown + html)
    let health_txt = run_kndo(root, &["health", "."], &[("LC_ALL", "en_US.UTF-8")]);
    assert!(health_txt.status.success());
    let h_out = String::from_utf8_lossy(&health_txt.stdout);
    assert!(
        h_out.starts_with("✓ acme-web · 100.0% resolved · 7 files · 10 symbols\n"),
        "{h_out}"
    );
    // The references table is the legend of the bar above it, each row led
    // by the glyph that draws its part.
    assert_eq!(cells(&h_out, "━ in the project"), "7 100.0% resolved");
    assert_eq!(cells(&h_out, "━ external"), "0 0.0% resolved");
    assert_eq!(
        cells(&h_out, "┄ ambiguous"),
        "0 0.0% kndo could not pin them to one target"
    );
    assert_eq!(cells(&h_out, "locals, not counted"), "3");
    assert_eq!(
        cells(&h_out, "TypeScript"),
        format!("6 100.0% {}", "█".repeat(20))
    );
    assert_eq!(
        cells(&h_out, "Python"),
        format!("1 100.0% {}", "█".repeat(20))
    );
    assert_eq!(cells(&h_out, "unused symbols"), "1 10 1 has a safe fix");
    assert_eq!(cells(&h_out, "unused files"), "1 7 1 has a safe fix");
    assert_eq!(cells(&h_out, "import cycles"), "1");
    assert_eq!(
        cells(&h_out, "kndo fix --dry-run --only unused"),
        "see the 2 removals as a diff"
    );
    assert_eq!(
        cells(&h_out, "kndo check"),
        "the 6 findings, by what they ask of you"
    );
    assert!(!h_out.contains("unparsed"), "{h_out}");
    let dig = run_kndo(root, &["health", ".", "--dig"], &[]);
    let dig_out = String::from_utf8_lossy(&dig.stdout);
    assert_eq!(
        cells(&dig_out, "unparsed, not counted"),
        "0 spans kndo could not parse"
    );

    let health_json = run_kndo(root, &["health", ".", "--format", "json"], &[]);
    assert!(health_json.status.success());
    let h_val: serde_json::Value =
        serde_json::from_slice(&health_json.stdout).expect("valid Health JSON");
    assert!(h_val.get("files").is_some());
    assert!(h_val.get("resolution").is_some());

    // kndo packs (must preserve unclipped `nextjs` for CI smoke check)
    let packs_txt = run_kndo(root, &["packs", "."], &[]);
    assert!(packs_txt.status.success());
    assert!(
        String::from_utf8_lossy(&packs_txt.stdout).contains("nextjs"),
        "expected unclipped `nextjs` in `kndo packs`"
    );

    let packs_det = run_kndo(root, &["packs", ".", "--detected"], &[]);
    assert!(packs_det.status.success());
    let det_out = String::from_utf8_lossy(&packs_det.stdout);
    assert!(
        det_out.contains("nextjs") && det_out.contains("vitest"),
        "{det_out}"
    );

    // kndo init --dry-run (raw TOML in text mode) and normal kndo init (Surco checklist)
    let init_dry = run_kndo(root, &["init", ".", "--dry-run"], &[]);
    assert!(init_dry.status.success());
    let dry_out = String::from_utf8_lossy(&init_dry.stdout);
    assert!(dry_out.contains("[pack]"), "{dry_out}");

    let init_write = run_kndo(root, &["init", "."], &[("LC_ALL", "en_US.UTF-8")]);
    assert!(init_write.status.success());
    let init_out = String::from_utf8_lossy(&init_write.stdout);
    assert!(init_out.contains("detected rule packs"), "{init_out}");
    assert!(init_out.contains("nextjs"), "{init_out}");
    assert!(root.join("kndo.toml").exists());

    // kndo baseline + kndo check --baseline
    let base = run_kndo(root, &["baseline", "."], &[]);
    assert!(base.status.success());
    assert!(root.join(".kndo/baseline.json").exists());

    let base_check = run_kndo(root, &["check", ".", "--baseline"], &[]);
    assert_eq!(base_check.status.code(), Some(0));

    // find / describe / uses / used-by / trace / impact
    let find_out = run_kndo(root, &["find", "verifyToken", "--root", "."], &[]);
    assert!(find_out.status.success());
    assert!(String::from_utf8_lossy(&find_out.stdout).contains("verifyToken"));

    // A place reads `path:line`, or `path:start-end` for a range.
    let desc_out = run_kndo(
        root,
        &["describe", "src/auth/token.ts#verifyToken", "--root", "."],
        &[],
    );
    assert!(desc_out.status.success());
    let desc_str = String::from_utf8_lossy(&desc_out.stdout);
    assert!(
        desc_str.contains("src/auth/token.ts:1-3 › verifyToken · function"),
        "{desc_str}"
    );
    let desc_file = run_kndo(root, &["describe", "src/auth/token.ts"], &[]);
    let desc_file = String::from_utf8_lossy(&desc_file.stdout);
    assert!(
        desc_file.contains("src/auth/token.ts · file · 8 lines"),
        "{desc_file}"
    );

    let uses_out = run_kndo(
        root,
        &["uses", "src/auth/middleware.ts#requireAuth", "--root", "."],
        &[],
    );
    assert!(uses_out.status.success());
    assert!(String::from_utf8_lossy(&uses_out.stdout).contains("verifyToken"));

    let used_by_out = run_kndo(
        root,
        &["used-by", "src/auth/token.ts#verifyToken", "--root", "."],
        &[],
    );
    assert!(used_by_out.status.success());
    assert!(String::from_utf8_lossy(&used_by_out.stdout).contains("requireAuth"));

    let trace_out = run_kndo(
        root,
        &["trace", "app/page.ts", "src/auth/token.ts", "--root", "."],
        &[],
    );
    assert!(trace_out.status.success());

    let impact_out = run_kndo(
        root,
        &["impact", "src/auth/token.ts#verifyToken", "--root", "."],
        &[("LC_ALL", "en_US.UTF-8")],
    );
    assert!(impact_out.status.success());
    let imp_str = String::from_utf8_lossy(&impact_out.stdout);
    assert!(
        imp_str.contains("src/auth/middleware.ts:4 › requireAuth (direct)"),
        "{imp_str}"
    );
    assert!(!imp_str.contains("· L"), "{imp_str}");

    // kndo fix --dry-run (does not modify disk)
    let before_token = fs::read_to_string(root.join("src/auth/token.ts")).expect("read token");
    let fix_dry = run_kndo(root, &["fix", ".", "--dry-run"], &[]);
    assert!(fix_dry.status.success());
    let fix_str = String::from_utf8_lossy(&fix_dry.stdout);
    assert!(
        fix_str.contains("acme-web · dry run · 2 safe fixes in 2 files · nothing written"),
        "{fix_str}"
    );
    assert!(fix_str.contains("remove · 2 unused · −5"), "{fix_str}");
    assert!(
        fix_str.contains("src/auth/token.ts:5  function `unusedLegacyHelper`"),
        "{fix_str}"
    );
    assert!(
        fix_str.contains("left out · 3 unsafe fixes: kndo writes them only with --unsafe"),
        "{fix_str}"
    );
    assert!(fix_str.contains("dependency `unused-pkg`"), "{fix_str}");
    assert!(fix_str.contains("kndo fix -i"), "{fix_str}");
    assert_eq!(
        fs::read_to_string(root.join("src/auth/token.ts")).expect("read token after"),
        before_token
    );

    // kndo fix --dry-run --format json preserves FixOutcome schema
    let fix_json = run_kndo(root, &["fix", ".", "--dry-run", "--format", "json"], &[]);
    assert!(fix_json.status.success());
    let fix_val: serde_json::Value =
        serde_json::from_slice(&fix_json.stdout).expect("valid FixOutcome JSON");
    assert_eq!(fix_val.get("dry_run").and_then(|v| v.as_bool()), Some(true));
    assert!(fix_val.get("applied").and_then(|v| v.as_array()).is_some());
    assert!(fix_val.get("skipped").and_then(|v| v.as_array()).is_some());

    // kndo init --format json & kndo baseline --format json
    let init_json = run_kndo(root, &["init", ".", "--dry-run", "--format", "json"], &[]);
    assert!(init_json.status.success());
    let init_val: serde_json::Value =
        serde_json::from_slice(&init_json.stdout).expect("valid init JSON");
    assert!(init_val.get("detected_packs").is_some());
    assert!(init_val.get("toml").is_some());

    let base_json = run_kndo(root, &["baseline", ".", "--format", "json"], &[]);
    assert!(base_json.status.success());
    let base_val: serde_json::Value =
        serde_json::from_slice(&base_json.stdout).expect("valid baseline JSON");
    assert!(base_val.get("findings").is_some());

    // Multi-format rendering for health, trace, impact
    for fmt in ["markdown", "html"] {
        let h = run_kndo(root, &["health", ".", "--format", fmt], &[]);
        assert!(h.status.success(), "health {fmt} failed");
        let t = run_kndo(
            root,
            &[
                "trace",
                "app/page.ts",
                "src/auth/token.ts",
                "--root",
                ".",
                "--format",
                fmt,
            ],
            &[],
        );
        assert!(t.status.success(), "trace {fmt} failed");
        let imp = run_kndo(
            root,
            &[
                "impact",
                "src/auth/token.ts#verifyToken",
                "--root",
                ".",
                "--format",
                fmt,
            ],
            &[],
        );
        assert!(imp.status.success(), "impact {fmt} failed");
    }

    // Bare `kndo` defaults to `check` and accepts global `--full` / `--format json`
    let bare_json = run_kndo(root, &["--format", "json", "--full"], &[]);
    assert_eq!(bare_json.status.code(), Some(1));
    let bare_val: serde_json::Value =
        serde_json::from_slice(&bare_json.stdout).expect("valid bare check JSON");
    assert!(bare_val.get("findings").is_some());
}

#[test]
fn baseline_diff_detects_new_findings_and_full_preserves_info_severity() {
    let dir = create_sample_repo();
    let root = dir.path();

    // Add an exported-but-only-used-internally function (`internal-only` -> Severity::Info)
    fs::write(
        root.join("src/auth/internal_mod.ts"),
        r#"export function onlyUsedInside(): number {
    return 7;
}

export function usedFromApp(): number {
    return onlyUsedInside() + 1;
}
"#,
    )
    .expect("write internal_mod.ts");

    fs::write(
        root.join("app/page.ts"),
        r#"import { computeInvoice } from "../src/billing/invoice";
import { requireAuth } from "../src/auth/middleware";
import { usedFromApp } from "../src/auth/internal_mod";

export default function Page(): number {
    requireAuth();
    return computeInvoice() + usedFromApp();
}
"#,
    )
    .expect("update app/page.ts");

    // Save baseline
    let base = run_kndo(root, &["baseline", "."], &[]);
    assert!(base.status.success());

    // Introduce a new unused function after baseline
    fs::write(
        root.join("src/auth/extra_unused.ts"),
        "export function addedAfterBaseline(): number { return 99; }\n",
    )
    .expect("write extra_unused.ts");

    let diff_out = run_kndo(
        root,
        &["check", ".", "--baseline", "--fail-on", "warning"],
        &[],
    );
    assert_eq!(diff_out.status.code(), Some(1));
    let diff_str = String::from_utf8_lossy(&diff_out.stdout);
    assert!(diff_str.contains("+1 added"), "{diff_str}");
    let diff_lines: Vec<&str> = diff_str.lines().collect();
    let added = diff_lines
        .iter()
        .position(|l| l.contains("file `src/auth/extra_unused.ts` is never imported"))
        .unwrap_or_else(|| panic!("missing added finding row: {diff_str}"));
    assert!(
        diff_lines[added + 1].trim() == "src/auth/extra_unused.ts · unused · certain",
        "an added finding reads as the same two-line row as in check: {diff_str}"
    );

    // `--full` keeps Info findings as rows rather than mislabeling them as `warning`
    let full = run_kndo(root, &["check", ".", "--full", "--fail-on", "none"], &[]);
    assert_eq!(full.status.code(), Some(0));
    let full_str = String::from_utf8_lossy(&full.stdout);
    assert!(full_str.contains("onlyUsedInside"), "{full_str}");
    assert!(
        !full_str
            .lines()
            .any(|l| l.contains("warning") && l.contains("onlyUsedInside")),
        "{full_str}"
    );
}

#[test]
fn surco_tui_surface_renders_kndo_screen() {
    let doc =
        surco_core::Doc::new().with(surco_core::components::Headline::done("kndo").fact("ready"));
    let screen = surco_core::components::Screen::new(surco_core::components::Region::new(doc));
    let sc = screen.cells(&surco_core::Cells::unicode(100), 24);
    let mut differ =
        surco_tui::FrameDiffer::new(surco_cli::Paint::Plain, surco_tokens::Theme::dark());
    let bytes = differ.diff(&sc.lines, 100, 24, None);
    assert!(!bytes.is_empty());
    assert!(sc.laid.main.shown > 0);
}

#[test]
fn exit_codes_and_broken_pipe_across_formats() {
    let dir = create_sample_repo();
    let root = dir.path();

    // Exit code 1 when severity threshold breached
    let fail1 = run_kndo(root, &["check", ".", "--fail-on", "warning"], &[]);
    assert_eq!(fail1.status.code(), Some(1));

    // Exit code 2 on invalid check name / missing selector
    let fail2 = run_kndo(root, &["check", ".", "--only", "nonexistent-check"], &[]);
    assert_eq!(fail2.status.code(), Some(2));

    let missing_desc = run_kndo(
        root,
        &["describe", "does/not/exist.ts#nope", "--root", "."],
        &[],
    );
    assert_eq!(missing_desc.status.code(), Some(2));

    // BrokenPipe across text, json, markdown, html
    for fmt in ["text", "json", "markdown", "html"] {
        let mut child = Command::new(bin())
            .current_dir(root)
            .args(["packs", ".", "--format", fmt])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn kndo packs");

        let mut stdout = child.stdout.take().expect("stdout");
        let mut buf = [0u8; 1];
        let n = stdout.read(&mut buf).expect("read 1 byte");
        assert_eq!(n, 1, "format={fmt}");
        drop(stdout);

        let output = child.wait_with_output().expect("wait child");
        assert!(
            output.status.success(),
            "BrokenPipe failed for format={fmt}: {:?}, stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.stderr.is_empty(),
            "non-empty stderr on BrokenPipe for format={fmt}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn regression_cycle_full_and_safe_fix_gating() {
    // 1) Hard cycle (no type-only edges, 0 safe fixes) under --only cyclic --full and --only cycle --full
    let hard_dir = TempDir::new().expect("tempdir");
    let hard_root = hard_dir.path();
    fs::write(
        hard_root.join("package.json"),
        r#"{"name": "hard-cycle", "version": "1.0.0", "private": true}"#,
    )
    .expect("write package.json");
    fs::write(
        hard_root.join("index.ts"),
        "import { alpha } from \"./a\";\nexport function main(): number { return alpha(); }\n",
    )
    .expect("write index.ts");
    fs::write(
        hard_root.join("a.ts"),
        "import { beta } from \"./b\";\nexport function alpha(): number { return beta(); }\n",
    )
    .expect("write a.ts");
    fs::write(
        hard_root.join("b.ts"),
        "import { alpha } from \"./a\";\nexport function beta(): number { return alpha(); }\n",
    )
    .expect("write b.ts");

    for flag in ["cyclic", "cycle"] {
        let out = run_kndo(
            hard_root,
            &[
                "check",
                ".",
                "--only",
                flag,
                "--full",
                "--fail-on",
                "none",
                "--color",
                "never",
            ],
            &[],
        );
        assert_eq!(out.status.code(), Some(0));
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("import cycle"), "{text}");
        assert!(text.contains("edges"), "{text}");
        assert!(
            text.contains("-->") && text.contains("^^^"),
            "expected Problem source snippet in `--only {flag} --full`: {text}"
        );
        assert!(
            !text.contains("kndo check --only cyclic --full"),
            "must not self-recommend `--only cyclic --full` when already at Depth::Full: {text}"
        );
        assert!(
            text.contains("kndo check --only cyclic --dig"),
            "expected `--dig` next step when at Depth::Full: {text}"
        );
        assert!(
            !text.contains("safe fix: import type"),
            "hard cycle must not claim a safe fix: {text}"
        );
        assert!(
            !text.contains("kndo fix --only cyclic"),
            "hard cycle must not suggest `kndo fix --only cyclic`: {text}"
        );
    }

    // 2) Sample repo has a 3-file cycle (`invoice -> tax -> pricing -> invoice`) where `kndo fix`
    //    plans 0 fixes; verify UI does NOT promise `✓ safe fix: import type` or `kndo fix --only cyclic`.
    let sample = create_sample_repo();
    let sample_cyc = run_kndo(
        sample.path(),
        &[
            "check",
            ".",
            "--only",
            "cyclic",
            "--full",
            "--fail-on",
            "none",
            "--color",
            "never",
        ],
        &[],
    );
    assert_eq!(sample_cyc.status.code(), Some(0));
    let sample_text = String::from_utf8_lossy(&sample_cyc.stdout);
    assert!(sample_text.contains("-->") && sample_text.contains("^^^"));
    assert!(!sample_text.contains("kndo check --only cyclic --full"));
    assert!(!sample_text.contains("safe fix: import type"));
    assert!(!sample_text.contains("kndo fix --only cyclic"));

    // 3) Cycle where `kndo fix --only cyclic` DOES plan a Safe fix (`a.ts -> b.ts` type-only):
    //    verify UI shows `✓ safe fix: import type` and `kndo fix --only cyclic` consistently.
    let fixable_dir = TempDir::new().expect("tempdir");
    let fixable_root = fixable_dir.path();
    fs::write(
        fixable_root.join("package.json"),
        r#"{"name": "fixable-cycle", "version": "1.0.0", "private": true}"#,
    )
    .expect("write package.json");
    fs::write(
        fixable_root.join("index.ts"),
        "import { runA } from \"./a\";\nexport function main(): number { return runA(); }\n",
    )
    .expect("write index.ts");
    fs::write(
        fixable_root.join("a.ts"),
        "import { BType } from \"./b\";\nexport function runA(): number {\n  const x: BType = { n: 1 };\n  return x.n;\n}\n",
    )
    .expect("write a.ts");
    fs::write(
        fixable_root.join("b.ts"),
        "import { runA } from \"./a\";\nexport interface BType { n: number; }\nexport function runB(): number { return runA(); }\n",
    )
    .expect("write b.ts");

    let fixable_out = run_kndo(
        fixable_root,
        &[
            "check",
            ".",
            "--only",
            "cyclic",
            "--full",
            "--fail-on",
            "none",
            "--color",
            "never",
        ],
        &[],
    );
    assert_eq!(fixable_out.status.code(), Some(0));
    let fixable_text = String::from_utf8_lossy(&fixable_out.stdout);
    assert!(
        fixable_text.contains("✓ safe fix: import type"),
        "expected safe fix marker when kndo fix plans one: {fixable_text}"
    );
    assert!(
        fixable_text.contains("kndo fix --only cyclic"),
        "expected `kndo fix --only cyclic` next step: {fixable_text}"
    );
    assert!(!fixable_text.contains("kndo check --only cyclic --full"));
}

#[test]
fn regression_tab_and_wide_utf8_underline_alignment() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    fs::write(
        root.join("package.json"),
        r#"{"name": "tab-align", "version": "1.0.0", "private": true, "main": "index.ts"}"#,
    )
    .expect("write package.json");
    fs::write(
        root.join("index.ts"),
        "import { usedHelper } from \"./legacy\";\nexport function entry(): number { return usedHelper(); }\n",
    )
    .expect("write index.ts");
    fs::write(
        root.join("legacy.ts"),
        concat!(
            "export function usedHelper(): number { return 42; }\n",
            "\texport interface LegacyClaims {\n",
            "\t\tid: string;\n",
            "\t}\n",
            "\t/* 日本語 🚀 */ export function unusedTabEmoji(): number { return 1; }\n",
        ),
    )
    .expect("write legacy.ts");

    let out = run_kndo(
        root,
        &[
            "check",
            ".",
            "--full",
            "--fail-on",
            "none",
            "--color",
            "never",
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = text.lines().collect();

    // Check 1: `\texport interface LegacyClaims {` -> tab expanded to 4 spaces; carets directly under `LegacyClaims`
    let idx_legacy = lines
        .iter()
        .position(|l| l.contains("│ ") && l.contains("export interface LegacyClaims"))
        .unwrap_or_else(|| panic!("missing LegacyClaims source line in:\n{text}"));
    let src_legacy = lines[idx_legacy]
        .split_once("│ ")
        .expect("gutter in source line")
        .1;
    let caret_legacy = lines[idx_legacy + 1]
        .split_once("│ ")
        .expect("gutter in caret line")
        .1;
    let token_start = src_legacy
        .find("LegacyClaims")
        .expect("LegacyClaims in src");
    let caret_start = caret_legacy.find('^').expect("caret in caret_legacy");
    assert_eq!(
        caret_start, token_start,
        "tab-indented underline misaligned:\nsrc:   {src_legacy:?}\ncaret: {caret_legacy:?}"
    );
    assert_eq!(caret_legacy.trim(), "^^^^^^^^^^^^");

    // Check 2: `\t/* 日本語 🚀 */ export function unusedTabEmoji(): number { return 1; }`
    let idx_emoji = lines
        .iter()
        .position(|l| l.contains("│ ") && l.contains("unusedTabEmoji"))
        .unwrap_or_else(|| panic!("missing unusedTabEmoji source line in:\n{text}"));
    let src_emoji = lines[idx_emoji]
        .split_once("│ ")
        .expect("gutter in emoji source line")
        .1;
    let caret_emoji = lines[idx_emoji + 1]
        .split_once("│ ")
        .expect("gutter in emoji caret line")
        .1;
    let prefix_before_tok = &src_emoji[..src_emoji
        .find("unusedTabEmoji")
        .expect("unusedTabEmoji in src")];
    let expected_cols = surco_core::width::cell_width(prefix_before_tok);
    let actual_lead_spaces = caret_emoji.chars().take_while(|&c| c == ' ').count();
    assert_eq!(
        actual_lead_spaces, expected_cols,
        "tab + wide UTF-8 underline misaligned:\nsrc:   {src_emoji:?}\ncaret: {caret_emoji:?}"
    );
    assert_eq!(caret_emoji.trim(), "^".repeat("unusedTabEmoji".len()));
}

#[test]
fn regression_impact_diamond_graph_uses_level_order_bfs() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    fs::write(
        root.join("package.json"),
        r#"{"name": "diamond-bfs", "version": "1.0.0", "private": true}"#,
    )
    .expect("write package.json");
    fs::create_dir_all(root.join("src/auth")).expect("mkdir auth");
    fs::create_dir_all(root.join("src/api")).expect("mkdir api");
    fs::create_dir_all(root.join("app")).expect("mkdir app");

    fs::write(
        root.join("src/auth/token.ts"),
        "export function verifyToken(): boolean {\n    return true;\n}\n",
    )
    .expect("write token.ts");

    // Alphabetically earlier branch (3 hops to sharedLeaf)
    fs::write(
        root.join("src/api/alpha.ts"),
        "import { verifyToken } from \"../auth/token\";\nexport function alphaCaller(): boolean {\n    return verifyToken();\n}\n",
    )
    .expect("write alpha.ts");
    fs::write(
        root.join("src/api/beta.ts"),
        "import { alphaCaller } from \"./alpha\";\nexport function betaCaller(): boolean {\n    return alphaCaller();\n}\n",
    )
    .expect("write beta.ts");

    // Alphabetically later branch (2 hops to sharedLeaf)
    fs::write(
        root.join("src/api/zeta.ts"),
        "import { verifyToken } from \"../auth/token\";\nexport function zetaCaller(): boolean {\n    return verifyToken();\n}\n",
    )
    .expect("write zeta.ts");

    fs::write(
        root.join("src/api/shared.ts"),
        "import { betaCaller } from \"./beta\";\nimport { zetaCaller } from \"./zeta\";\nexport function sharedLeaf(): boolean {\n    return betaCaller() && zetaCaller();\n}\n",
    )
    .expect("write shared.ts");

    fs::write(
        root.join("app/page.ts"),
        "import { sharedLeaf } from \"../src/api/shared\";\nexport default function Page(): boolean {\n    return sharedLeaf();\n}\n",
    )
    .expect("write page.ts");

    // Symbol-level impact: sharedLeaf must be (hop 2) under zetaCaller, not (hop 3) under betaCaller
    let sym_out = run_kndo(
        root,
        &[
            "impact",
            "src/auth/token.ts#verifyToken",
            "--root",
            ".",
            "--color",
            "never",
        ],
        &[],
    );
    assert!(sym_out.status.success());
    let sym_text = String::from_utf8_lossy(&sym_out.stdout);
    assert!(
        sym_text.contains("sharedLeaf (hop 2)"),
        "expected sharedLeaf at (hop 2) via BFS:\n{sym_text}"
    );
    assert!(
        !sym_text.contains("sharedLeaf (hop 3)"),
        "sharedLeaf must not be mislabeled as (hop 3) via DFS:\n{sym_text}"
    );
    let pos_zeta = sym_text.find("zetaCaller").expect("zetaCaller");
    let pos_shared = sym_text.find("sharedLeaf (hop 2)").expect("sharedLeaf");
    assert!(
        pos_shared > pos_zeta,
        "expected sharedLeaf under zetaCaller:\n{sym_text}"
    );

    // File-level impact: src/api/shared.ts must be (hop 2) under src/api/zeta.ts
    let file_out = run_kndo(
        root,
        &[
            "impact",
            "src/auth/token.ts",
            "--root",
            ".",
            "--color",
            "never",
        ],
        &[],
    );
    assert!(file_out.status.success());
    let file_text = String::from_utf8_lossy(&file_out.stdout);
    assert!(
        file_text.contains("src/api/shared.ts (hop 2)"),
        "expected src/api/shared.ts at (hop 2) via BFS:\n{file_text}"
    );
    assert!(
        !file_text.contains("src/api/shared.ts (hop 3)"),
        "src/api/shared.ts must not be mislabeled as (hop 3) via DFS:\n{file_text}"
    );
}

#[test]
fn regression_bare_help_and_subcommand_help_color_never() {
    let dir = create_sample_repo();
    let root = dir.path();

    // Bare `kndo help` routes to Surco Wordmark help_doc()
    let bare_help = run_kndo(root, &["help"], &[("LC_ALL", "en_US.UTF-8")]);
    assert!(bare_help.status.success());
    let bare_out = String::from_utf8_lossy(&bare_help.stdout);
    assert!(
        bare_out.contains("█▄▀ █▄ █ █▀▄ █▀█"),
        "bare `kndo help` should render Surco Wordmark: {bare_out}"
    );
    assert!(bare_out.contains("diagnose"), "{bare_out}");

    // `kndo help check` stays on Clap's styled `check` subcommand help
    let help_sub = run_kndo(root, &["help", "check"], &[]);
    assert!(help_sub.status.success());
    let help_sub_out = String::from_utf8_lossy(&help_sub.stdout);
    assert!(
        help_sub_out.contains("--fail-on") && help_sub_out.contains("--min-confidence"),
        "`kndo help check` should show Clap check help: {help_sub_out}"
    );

    // `kndo check --help --color never` and `kndo --color never check --help` emit 0 ANSI escapes
    for args in [
        &["check", "--help", "--color", "never"][..],
        &["--color", "never", "check", "--help"][..],
    ] {
        let out = run_kndo(root, args, &[("CLICOLOR_FORCE", "1")]);
        assert!(out.status.success(), "args={args:?}");
        let s = String::from_utf8_lossy(&out.stdout);
        assert!(
            !s.contains('\x1b'),
            "unexpected ANSI escape for {args:?}: {s}"
        );
        assert!(
            s.contains("--fail-on"),
            "missing --fail-on for {args:?}: {s}"
        );
    }
}

#[test]
fn remaining_commands_support_markdown_and_html_formats() {
    let dir = create_sample_repo();
    let root = dir.path();

    let cases: &[(&[&str], &str, &str)] = &[
        (&["--help"], "**kndo**", "diagnose"),
        (&["init", ".", "--dry-run"], "# ", "nextjs"),
        (&["packs", "."], "# ", "nextjs"),
        (&["baseline", "."], "# ", "baseline saved"),
        (&["check", ".", "--baseline"], "# ", "baseline"),
        (&["find", "verifyToken", "--root", "."], "# ", "verifyToken"),
        (
            &["describe", "src/auth/token.ts#verifyToken", "--root", "."],
            "# ",
            "verifyToken",
        ),
        (
            &["uses", "src/auth/middleware.ts#requireAuth", "--root", "."],
            "# ",
            "verifyToken",
        ),
        (
            &["used-by", "src/auth/token.ts#verifyToken", "--root", "."],
            "# ",
            "requireAuth",
        ),
    ];

    for (base_args, md_marker, expected) in cases {
        let mut md_args: Vec<&str> = base_args.to_vec();
        md_args.extend(["--format", "markdown"]);
        let md = run_kndo(root, &md_args, &[]);
        assert!(
            md.status.success(),
            "markdown failed for {base_args:?}: status={:?} stderr={}",
            md.status,
            String::from_utf8_lossy(&md.stderr)
        );
        let md_out = String::from_utf8_lossy(&md.stdout);
        assert!(
            md_out.contains(md_marker),
            "expected markdown marker `{md_marker}` for {base_args:?}: {md_out}"
        );
        assert!(
            md_out.contains(expected),
            "missing `{expected}` in markdown for {base_args:?}: {md_out}"
        );

        let mut html_args: Vec<&str> = base_args.to_vec();
        html_args.extend(["--format", "html"]);
        let html = run_kndo(root, &html_args, &[]);
        assert!(
            html.status.success(),
            "html failed for {base_args:?}: status={:?} stderr={}",
            html.status,
            String::from_utf8_lossy(&html.stderr)
        );
        let html_out = String::from_utf8_lossy(&html.stdout);
        assert!(
            html_out.contains("<html") && html_out.contains("--s-ground"),
            "expected Surco HTML page for {base_args:?}: {html_out}"
        );
        assert!(
            html_out.contains(expected),
            "missing `{expected}` in html for {base_args:?}: {html_out}"
        );
    }
}

// Windows forbids `<` and `>` in file names, so the hostile file cannot exist there.
#[cfg(unix)]
#[test]
fn adversarial_xss_filenames_and_identifiers_escaped_in_html_and_markdown() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    fs::write(
        root.join("package.json"),
        r#"{"name": "xss-demo", "version": "1.0.0", "private": true, "main": "index.ts"}"#,
    )
    .expect("write package.json");
    fs::write(
        root.join("index.ts"),
        "export function main(): number { return 1; }\n",
    )
    .expect("write index.ts");

    // Hostile filename containing HTML/XSS payload (`/` omitted so Unix filename is valid).
    let hostile_name = "<script>alert(1)<img src=x onerror=alert(2)>.ts";
    fs::write(
        root.join(hostile_name),
        "export function xss_payload_unused(): string {\n  return \"</script><script>alert(3)</script>\";\n}\n",
    )
    .expect("write hostile ts");

    // The summary names no finding, so the listings that print paths carry the payload.
    for extra in [&["--only", "unused"][..], &["--full"][..]] {
        let mut html_args = vec![
            "check",
            ".",
            "--format",
            "html",
            "--color",
            "never",
            "--fail-on",
            "none",
        ];
        html_args.extend_from_slice(extra);
        let html = run_kndo(root, &html_args, &[]);
        assert_eq!(html.status.code(), Some(0));
        let html_out = String::from_utf8_lossy(&html.stdout);
        assert!(html_out.contains("<html") && html_out.contains("--s-ground"));
        assert!(
            !html_out.contains("<script>alert(") && !html_out.contains("<img src=x"),
            "raw HTML/XSS payload leaked in HTML output ({extra:?}): {html_out}"
        );
        assert!(
            html_out.contains("&lt;script&gt;alert(1)&lt;img src=x onerror=alert(2)&gt;"),
            "expected escaped hostile filename in HTML output ({extra:?}): {html_out}"
        );

        let mut md_args = vec![
            "check",
            ".",
            "--format",
            "markdown",
            "--color",
            "never",
            "--fail-on",
            "none",
        ];
        md_args.extend_from_slice(extra);
        let md = run_kndo(root, &md_args, &[]);
        assert_eq!(md.status.code(), Some(0));
        let md_out = String::from_utf8_lossy(&md.stdout);
        assert!(md_out.contains("# "), "expected markdown heading: {md_out}");
        assert!(
            md_out.contains("alert(1)"),
            "expected hostile filename fact preserved in markdown: {md_out}"
        );
    }
}

#[test]
fn color_always_and_never_honored_across_all_doc_commands() {
    let dir = create_sample_repo();
    let root = dir.path();

    let deterministic_commands: &[&[&str]] = &[
        &["--help"],
        &["health", "."],
        &["init", "."],
        &["packs", "."],
        &["baseline", "."],
        &["find", "verifyToken", "--root", "."],
        &["describe", "src/auth/token.ts#verifyToken", "--root", "."],
        &["uses", "src/auth/middleware.ts#requireAuth", "--root", "."],
        &["used-by", "src/auth/token.ts#verifyToken", "--root", "."],
        &["trace", "app/page.ts", "src/auth/token.ts", "--root", "."],
        &["impact", "src/auth/token.ts#verifyToken", "--root", "."],
    ];

    for base_args in deterministic_commands {
        if base_args.first() == Some(&"init") {
            let _ = fs::remove_file(root.join("kndo.toml"));
        }
        let mut always_args: Vec<&str> = base_args.to_vec();
        always_args.extend(["--color", "always"]);
        let always = run_kndo(root, &always_args, &[("LC_ALL", "en_US.UTF-8")]);
        assert!(
            always.status.success(),
            "--color always failed for {base_args:?}: {}",
            String::from_utf8_lossy(&always.stderr)
        );
        let always_out = String::from_utf8_lossy(&always.stdout);
        assert!(
            always_out.contains("\x1b["),
            "expected ANSI escapes under --color always for {base_args:?}: {always_out}"
        );

        if base_args.first() == Some(&"init") {
            let _ = fs::remove_file(root.join("kndo.toml"));
        }
        let mut never_args: Vec<&str> = base_args.to_vec();
        never_args.extend(["--color", "never"]);
        let never = run_kndo(
            root,
            &never_args,
            &[("CLICOLOR_FORCE", "1"), ("LC_ALL", "en_US.UTF-8")],
        );
        assert!(
            never.status.success(),
            "--color never failed for {base_args:?}: {}",
            String::from_utf8_lossy(&never.stderr)
        );
        let never_out = String::from_utf8_lossy(&never.stdout);
        assert!(
            !never_out.contains('\x1b'),
            "unexpected ANSI escape under --color never for {base_args:?}: {never_out}"
        );
        assert_eq!(
            normalized_words(&never_out),
            normalized_words(&surco_tty::strip_sgr(&always_out)),
            "color mode altered extracted facts for {base_args:?}"
        );
    }

    // `fix --dry-run` embeds elapsed ms, so verify ANSI toggling + SGR-stripped fact parity directly
    let fix_always = run_kndo(
        root,
        &["fix", ".", "--dry-run", "--color", "always"],
        &[("LC_ALL", "en_US.UTF-8")],
    );
    assert!(fix_always.status.success());
    let fix_always_out = String::from_utf8_lossy(&fix_always.stdout);
    assert!(
        fix_always_out.contains("\x1b["),
        "expected ANSI escapes under `fix --dry-run --color always`: {fix_always_out}"
    );
    assert_eq!(
        normalized_words(&fix_always_out),
        normalized_words(&surco_tty::strip_sgr(&fix_always_out))
    );

    let fix_never = run_kndo(
        root,
        &["fix", ".", "--dry-run", "--color", "never"],
        &[("CLICOLOR_FORCE", "1"), ("LC_ALL", "en_US.UTF-8")],
    );
    assert!(fix_never.status.success());
    let fix_never_out = String::from_utf8_lossy(&fix_never.stdout);
    assert!(!fix_never_out.contains('\x1b'));
    assert!(fix_never_out.contains("dry run"), "{fix_never_out}");
    assert!(fix_never_out.contains("nothing written"), "{fix_never_out}");
}

#[test]
fn json_backwards_compatibility_across_remaining_subcommands() {
    let dir = create_sample_repo();
    let root = dir.path();

    // `packs --format json`
    let packs_out = run_kndo(root, &["packs", ".", "--format", "json"], &[]);
    assert!(packs_out.status.success());
    let packs_val: serde_json::Value =
        serde_json::from_slice(&packs_out.stdout).expect("valid packs JSON");
    let packs_arr = packs_val.as_array().expect("packs JSON array");
    assert!(!packs_arr.is_empty());
    let nextjs = packs_arr
        .iter()
        .find(|p| p.get("id").and_then(|v| v.as_str()) == Some("nextjs"))
        .expect("nextjs in packs JSON");
    assert_eq!(nextjs.get("detected").and_then(|v| v.as_bool()), Some(true));
    assert!(nextjs.get("ecosystem").is_some());
    assert!(nextjs.get("extends").and_then(|v| v.as_array()).is_some());
    assert!(nextjs.get("rules").and_then(|v| v.as_u64()).is_some());
    assert!(nextjs.get("description").and_then(|v| v.as_str()).is_some());

    // `find --format json`
    let find_out = run_kndo(
        root,
        &["find", "verifyToken", "--root", ".", "--format", "json"],
        &[],
    );
    assert!(find_out.status.success());
    let find_val: serde_json::Value =
        serde_json::from_slice(&find_out.stdout).expect("valid find JSON");
    let find_arr = find_val.as_array().expect("find JSON array");
    let hit = find_arr
        .iter()
        .find(|h| {
            h.get("selector").and_then(|v| v.as_str()) == Some("src/auth/token.ts#verifyToken")
        })
        .expect("verifyToken hit");
    assert!(hit.get("kind").is_some());
    assert!(hit.get("path").is_some());
    assert!(hit.get("lines").is_some());

    // `describe --format json`
    let desc_out = run_kndo(
        root,
        &[
            "describe",
            "src/auth/token.ts#verifyToken",
            "--root",
            ".",
            "--format",
            "json",
        ],
        &[],
    );
    assert!(desc_out.status.success());
    let desc_val: serde_json::Value =
        serde_json::from_slice(&desc_out.stdout).expect("valid describe JSON");
    assert_eq!(
        desc_val.get("selector").and_then(|v| v.as_str()),
        Some("src/auth/token.ts#verifyToken")
    );
    assert!(desc_val.get("kind").is_some());
    assert!(desc_val.get("visibility").is_some());
    assert!(desc_val.get("lines").is_some());
    assert!(desc_val.get("uses_count").is_some());
    assert!(desc_val.get("used_by_count").is_some());
    assert!(desc_val.get("members").and_then(|v| v.as_array()).is_some());
    assert!(
        desc_val
            .get("supertypes")
            .and_then(|v| v.as_array())
            .is_some()
    );

    // `uses --format json`
    let uses_out = run_kndo(
        root,
        &[
            "uses",
            "src/auth/middleware.ts#requireAuth",
            "--root",
            ".",
            "--format",
            "json",
        ],
        &[],
    );
    assert!(uses_out.status.success());
    let uses_val: serde_json::Value =
        serde_json::from_slice(&uses_out.stdout).expect("valid uses JSON");
    let uses_arr = uses_val.as_array().expect("uses JSON array");
    assert!(uses_arr.iter().any(|e| {
        e.get("to").and_then(|v| v.as_str()) == Some("src/auth/token.ts#verifyToken")
            && e.get("from").is_some()
            && e.get("line").is_some()
    }));

    // `used-by --format json`
    let used_by_out = run_kndo(
        root,
        &[
            "used-by",
            "src/auth/token.ts#verifyToken",
            "--root",
            ".",
            "--format",
            "json",
        ],
        &[],
    );
    assert!(used_by_out.status.success());
    let used_by_val: serde_json::Value =
        serde_json::from_slice(&used_by_out.stdout).expect("valid used-by JSON");
    let used_by_arr = used_by_val.as_array().expect("used-by JSON array");
    assert!(used_by_arr.iter().any(|e| {
        e.get("from").and_then(|v| v.as_str()) == Some("src/auth/middleware.ts#requireAuth")
            && e.get("to").is_some()
            && e.get("line").is_some()
    }));

    // `trace --format json`
    let trace_out = run_kndo(
        root,
        &[
            "trace",
            "app/page.ts",
            "src/auth/token.ts",
            "--root",
            ".",
            "--format",
            "json",
        ],
        &[],
    );
    assert!(trace_out.status.success());
    let trace_val: serde_json::Value =
        serde_json::from_slice(&trace_out.stdout).expect("valid trace JSON");
    let trace_arr = trace_val.as_array().expect("trace JSON array");
    assert_eq!(
        trace_arr.first().and_then(|v| v.as_str()),
        Some("app/page.ts")
    );
    assert_eq!(
        trace_arr.last().and_then(|v| v.as_str()),
        Some("src/auth/token.ts")
    );

    // `impact --format json`
    let impact_out = run_kndo(
        root,
        &[
            "impact",
            "src/auth/token.ts#verifyToken",
            "--root",
            ".",
            "--format",
            "json",
        ],
        &[],
    );
    assert!(impact_out.status.success());
    let impact_val: serde_json::Value =
        serde_json::from_slice(&impact_out.stdout).expect("valid impact JSON");
    assert_eq!(
        impact_val.get("root").and_then(|v| v.as_str()),
        Some("src/auth/token.ts#verifyToken")
    );
    assert!(
        impact_val
            .get("affected_symbols")
            .and_then(|v| v.as_array())
            .is_some_and(|a| a
                .iter()
                .any(|s| s.as_str() == Some("src/auth/middleware.ts#requireAuth")))
    );
    assert!(
        impact_val
            .get("affected_files")
            .and_then(|v| v.as_array())
            .is_some()
    );

    // `check --baseline --format json`
    let base = run_kndo(root, &["baseline", "."], &[]);
    assert!(base.status.success());
    let base_check = run_kndo(root, &["check", ".", "--baseline", "--format", "json"], &[]);
    assert_eq!(base_check.status.code(), Some(0));
    let diff_val: serde_json::Value =
        serde_json::from_slice(&base_check.stdout).expect("valid check --baseline JSON");
    assert!(diff_val.get("added").and_then(|v| v.as_array()).is_some());
    assert!(diff_val.get("fixed").and_then(|v| v.as_array()).is_some());
    assert!(
        diff_val
            .get("unchanged")
            .and_then(|v| v.as_u64())
            .is_some_and(|n| n > 0)
    );
}

#[test]
fn packs_full_shows_unclipped_inheritance_at_80_columns() {
    let dir = create_sample_repo();
    let root = dir.path();

    let out = run_kndo(
        root,
        &["packs", ".", "--full", "--color", "never"],
        &[("COLUMNS", "80")],
    );
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    for expected in [
        "(extends: react)",
        "(extends: vue)",
        "(extends: pydantic)",
        "(extends: tokio)",
    ] {
        assert!(
            text.contains(expected),
            "expected unclipped `{expected}` at COLUMNS=80:\n{text}"
        );
    }
    assert!(
        !text.contains("(extends:..."),
        "inheritance chain must not be truncated at COLUMNS=80:\n{text}"
    );

    // Markdown and HTML also preserve full inheritance chains under --full
    for fmt in ["markdown", "html"] {
        let fmt_out = run_kndo(root, &["packs", ".", "--full", "--format", fmt], &[]);
        assert!(fmt_out.status.success(), "packs --full --format {fmt}");
        let rendered = String::from_utf8_lossy(&fmt_out.stdout);
        for expected in [
            "(extends: react)",
            "(extends: vue)",
            "(extends: pydantic)",
            "(extends: tokio)",
        ] {
            assert!(
                rendered.contains(expected),
                "expected `{expected}` in {fmt} output:\n{rendered}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn init_force_rejects_symlink_target_without_overwriting_outside_file() {
    use std::os::unix::fs::symlink;

    let outer = TempDir::new().expect("tempdir");
    let ws = outer.path().join("ws");
    let outside = outer.path().join("outside");
    fs::create_dir_all(&ws).expect("mkdir ws");
    fs::create_dir_all(&outside).expect("mkdir outside");
    fs::write(
        ws.join("package.json"),
        r#"{"name": "symlink-init", "version": "1.0.0", "private": true}"#,
    )
    .expect("write package.json");
    fs::write(
        ws.join("index.ts"),
        "export function main(): number { return 1; }\n",
    )
    .expect("write index.ts");

    let secret = outside.join("secret.toml");
    fs::write(&secret, "keep = true\n").expect("write secret.toml");
    let target_link = ws.join("kndo.toml");
    symlink(&secret, &target_link).expect("create valid symlink");

    let out = run_kndo(&ws, &["init", ".", "--force"], &[]);
    assert!(
        !out.status.success(),
        "`kndo init --force` must reject symlink target; status={:?}, stdout={}, stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("symlink"),
        "expected error mentioning symlink, got: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(&secret).expect("read secret.toml"),
        "keep = true\n",
        "outside file must remain untouched"
    );

    // Also verify dangling symlinks are rejected even without `--force`.
    fs::remove_file(&target_link).expect("remove valid symlink");
    let dangling = outside.join("dangling.toml");
    symlink(&dangling, &target_link).expect("create dangling symlink");

    let out_dangling = run_kndo(&ws, &["init", "."], &[]);
    assert!(
        !out_dangling.status.success(),
        "`kndo init` must reject dangling symlink target"
    );
    let stderr_dangling = String::from_utf8_lossy(&out_dangling.stderr);
    assert!(
        stderr_dangling.contains("symlink"),
        "expected error mentioning symlink for dangling link, got: {stderr_dangling}"
    );
    assert!(
        !dangling.exists(),
        "dangling symlink target must not be created"
    );

    // Replacing the symlink with a regular file allows `--force` to overwrite normally.
    fs::remove_file(&target_link).expect("remove dangling symlink");
    fs::write(&target_link, "# old config\n").expect("write regular kndo.toml");
    let out_regular = run_kndo(&ws, &["init", ".", "--force"], &[]);
    assert!(
        out_regular.status.success(),
        "`kndo init --force` should overwrite regular file: {}",
        String::from_utf8_lossy(&out_regular.stderr)
    );
    let written = fs::read_to_string(&target_link).expect("read overwritten kndo.toml");
    assert!(written.contains("kndo project configuration"), "{written}");
}

#[test]
fn adversarial_raw_ansi_escapes_stripped_in_markdown_and_html() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    fs::write(
        root.join("package.json"),
        r#"{"name": "ansi-esc-demo", "version": "1.0.0", "private": true, "main": "index.ts"}"#,
    )
    .expect("write package.json");
    fs::write(
        root.join("index.ts"),
        "import { usedOk } from \"./ansi_leak\";\nexport function main(): string { return usedOk(); }\n",
    )
    .expect("write index.ts");
    fs::write(
        root.join("ansi_leak.ts"),
        concat!(
            "export function usedOk(): string { return \"ok\"; }\n",
            "export function unusedAnsiPayload(s: string = \"\x1b]8;;javascript:alert(1)\x07click\x1b]8;;\x07\x1b[31mred\x1b[0m\"): string {\n",
            "  return s;\n",
            "}\n",
        ),
    )
    .expect("write ansi_leak.ts");

    let md = run_kndo(
        root,
        &[
            "--no-cache",
            "check",
            ".",
            "--full",
            "--format",
            "markdown",
            "--color",
            "never",
        ],
        &[],
    );
    assert_eq!(
        md.status.code(),
        Some(1),
        "expected exit 1 for unusedAnsiPayload finding; stderr={}",
        String::from_utf8_lossy(&md.stderr)
    );
    assert!(
        !md.stdout.contains(&0x1bu8),
        "raw ESC (0x1b) leaked into markdown output: {:?}",
        String::from_utf8_lossy(&md.stdout)
    );
    assert!(
        !md.stdout.contains(&0x07u8),
        "raw BEL (0x07) leaked into markdown output: {:?}",
        String::from_utf8_lossy(&md.stdout)
    );
    let md_out = String::from_utf8_lossy(&md.stdout);
    assert!(
        md_out.contains("unusedAnsiPayload"),
        "missing finding symbol in markdown: {md_out}"
    );

    let html = run_kndo(
        root,
        &[
            "--no-cache",
            "check",
            ".",
            "--full",
            "--format",
            "html",
            "--color",
            "never",
        ],
        &[],
    );
    assert_eq!(html.status.code(), Some(1));
    assert!(
        !html.stdout.contains(&0x1bu8),
        "raw ESC (0x1b) leaked into html output"
    );
    assert!(
        !html.stdout.contains(&0x07u8),
        "raw BEL (0x07) leaked into html output"
    );
}

/// A project where `deadCaller` is the only caller of `onlyForDead`, so both
/// are unused.
fn create_chained_unused_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    fs::write(
        root.join("package.json"),
        r#"{
  "name": "leaves-demo",
  "version": "1.0.0",
  "private": true,
  "main": "src/main.ts"
}
"#,
    )
    .expect("write package.json");
    fs::create_dir_all(root.join("src")).expect("mkdir src");
    fs::write(
        root.join("src/main.ts"),
        r#"import { used } from "./lib";

export function run(): number {
  return used();
}
"#,
    )
    .expect("write main.ts");
    fs::write(
        root.join("src/lib.ts"),
        r#"export function used(): number {
  return 1;
}

export function deadCaller(): number {
  return onlyForDead();
}

function onlyForDead(): number {
  return 2;
}
"#,
    )
    .expect("write lib.ts");
    dir
}

/// A project whose `main.ts` imports `stale.ts` but uses nothing from it:
/// the unused file goes, and the import that named it stays behind.
fn create_unused_file_still_imported_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    fs::write(
        root.join("package.json"),
        r#"{
  "name": "leaves-demo",
  "version": "1.0.0",
  "private": true,
  "main": "src/main.ts"
}
"#,
    )
    .expect("write package.json");
    fs::create_dir_all(root.join("src")).expect("mkdir src");
    fs::write(
        root.join("src/main.ts"),
        r#"import { used } from "./lib";
import { stale } from "./stale";

export function run(): number {
  return used();
}
"#,
    )
    .expect("write main.ts");
    fs::write(
        root.join("src/lib.ts"),
        "export function used(): number {\n  return 1;\n}\n\n\
         export function forStale(): number {\n  return 2;\n}\n",
    )
    .expect("write lib.ts");
    fs::write(
        root.join("src/stale.ts"),
        "import { forStale } from \"./lib\";\n\n\
         export function stale(): number {\n  return forStale();\n}\n",
    )
    .expect("write stale.ts");
    dir
}

#[test]
fn fix_keeps_an_unused_file_that_used_code_imports() {
    let dir = create_unused_file_still_imported_repo();
    let root = dir.path();

    let dry = run_kndo(root, &["fix", ".", "--dry-run", "--color", "never"], &[]);
    assert!(dry.status.success());
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    assert!(
        !dry_out.contains("what is left"),
        "a dry run writes nothing, so nothing is left: {dry_out}"
    );
    assert!(dry_out.contains("no fix to write"), "{dry_out}");

    // Deleting the file would break the import in `src/main.ts`, and
    // `forStale` goes only with the file that uses it.
    let written = run_kndo(root, &["fix", ".", "--color", "never"], &[]);
    assert!(written.status.success());
    let out = String::from_utf8_lossy(&written.stdout);
    assert!(root.join("src/stale.ts").exists());
    let lib = fs::read_to_string(root.join("src/lib.ts")).expect("read lib.ts");
    assert!(lib.contains("forStale"), "{lib}");
    assert!(
        out.contains("leaves-demo · finished · nothing to fix"),
        "{out}"
    );
    assert!(
        out.contains("what is left · 2 findings: 2 warnings"),
        "{out}"
    );
    assert!(out.contains("the 2 unused are as they were"), "{out}");

    let full = run_kndo(
        root,
        &[
            "check",
            ".",
            "--full",
            "--fail-on",
            "none",
            "--color",
            "never",
        ],
        &[],
    );
    let full_out = String::from_utf8_lossy(&full.stdout);
    assert!(
        full_out.contains("file `src/stale.ts` is imported by `src/main.ts`, which uses"),
        "{full_out}"
    );
    assert!(
        full_out
            .lines()
            .any(|l| l.trim_start().starts_with("no fix")
                && l.contains("remove the import in `src/main.ts` first")),
        "{full_out}"
    );
    assert!(
        full_out
            .lines()
            .any(|l| l.trim_start().starts_with("no fix")
                && l.contains("kndo fixes it only with what it depends on")),
        "{full_out}"
    );
}

/// `helper` is used only by unused code, but an import in used code names
/// it: removing it would break that import, so it keeps its code and says
/// why, while the unused code that used it goes.
#[test]
fn fix_keeps_an_unused_symbol_that_an_import_still_names() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    fs::write(
        root.join("package.json"),
        "{\"name\": \"names-demo\", \"private\": true, \"main\": \"src/main.ts\"}\n",
    )
    .expect("write package.json");
    fs::create_dir_all(root.join("src")).expect("mkdir src");
    for (path, text) in [
        (
            "src/main.ts",
            "import { a } from \"./a\";\nimport { other } from \"./h\";\n\n\
             export function run(): number {\n  return a() + other();\n}\n",
        ),
        (
            "src/h.ts",
            "export function helper(): number {\n  return 2;\n}\n\n\
             export function other(): number {\n  return 3;\n}\n",
        ),
        (
            "src/a.ts",
            "import { helper } from \"./h\";\n\n\
             export function a(): number {\n  return 1;\n}\n\n\
             function old(): number {\n  return helper();\n}\n",
        ),
    ] {
        fs::write(root.join(path), text).expect("write source");
    }

    let full = run_kndo(
        root,
        &[
            "check",
            ".",
            "--full",
            "--fail-on",
            "none",
            "--color",
            "never",
        ],
        &[],
    );
    let full_out = String::from_utf8_lossy(&full.stdout);
    assert!(
        full_out
            .lines()
            .any(|l| l.trim_start().starts_with("no fix")
                && l.contains("remove the import in `src/a.ts` first")),
        "{full_out}"
    );

    let written = run_kndo(root, &["fix", ".", "--color", "never"], &[]);
    assert!(written.status.success());
    let h = fs::read_to_string(root.join("src/h.ts")).expect("read h.ts");
    assert!(h.contains("function helper"), "{h}");
    let a = fs::read_to_string(root.join("src/a.ts")).expect("read a.ts");
    assert!(!a.contains("function old"), "{a}");
}

#[test]
fn fix_write_removes_an_unused_chain_in_one_round() {
    let dir = create_chained_unused_repo();
    let root = dir.path();

    let written = run_kndo(root, &["fix", ".", "--color", "never"], &[]);
    assert!(written.status.success());
    let out = String::from_utf8_lossy(&written.stdout);
    let lib = fs::read_to_string(root.join("src/lib.ts")).expect("read lib.ts");
    assert!(!lib.contains("deadCaller"), "{lib}");
    assert!(!lib.contains("onlyForDead"), "{lib}");

    assert!(
        out.contains("leaves-demo · finished · 2 fixes written in 1 file"),
        "{out}"
    );
    assert!(
        out.contains("both edits parsed again with 0 syntax errors"),
        "{out}"
    );
    assert!(out.contains("what is left · no findings"), "{out}");
}

/// A fix whose code a removal in the same run takes goes with it: the dry
/// run names it under its own heading, and nothing calls it skipped.
#[test]
fn fix_dry_run_names_the_fixes_removed_with_the_code_they_sit_in() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"nested-demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("write Cargo.toml");
    fs::create_dir_all(root.join("src")).expect("mkdir src");
    fs::write(
        root.join("src/main.rs"),
        "mod extra;\n\nfn main() {\n    println!(\"{}\", 1);\n}\n",
    )
    .expect("write main.rs");
    fs::write(
        root.join("src/extra.rs"),
        "pub(crate) mod events {\n    pub(crate) struct Thing;\n\n    impl Thing {\n        \
         pub(crate) fn make() -> Self {\n            Self\n        }\n    }\n}\n",
    )
    .expect("write extra.rs");

    let dry = run_kndo(root, &["fix", ".", "--dry-run", "--color", "never"], &[]);
    let out = String::from_utf8_lossy(&dry.stdout);
    assert!(
        out.contains("removed with the code they sit in · 2 fixes"),
        "{out}"
    );
    assert!(out.contains("`Thing` `make`"), "{out}");
    assert!(!out.contains("skipped"), "{out}");
}
