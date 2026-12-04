//! Architectural guard: verifies that all language-agnostic shared crates
//! (`kndo-model`, `kndo-syntax`, `kndo-graph`, `kndo-analyze`) remain 100% blind
//! to specific languages, ecosystems, and Tree-sitter grammar node kinds.

use std::path::PathBuf;

const AGNOSTIC_CRATES: &[&str] = &["kndo-model", "kndo-syntax", "kndo-graph", "kndo-analyze"];

const FORBIDDEN_LITERALS: &[&str] = &[
    // Language & ecosystem names
    "\"go\"",
    "\"rust\"",
    "\"typescript\"",
    "\"javascript\"",
    "\"java\"",
    "\"kotlin\"",
    "\"python\"",
    "\"swift\"",
    "\"js\"",
    "\"css\"",
    "\"html\"",
    "\"jvm\"",
    "\"npm\"",
    "\"cargo\"",
    "\"maven\"",
    "\"gradle\"",
    "\"go:main\"",
    "\"rust:main\"",
    "\"@types/\"",
    // Ecosystem build directories
    "\"node_modules\"",
    "\"__pycache__\"",
    "\"vendor\"",
    "\"target\"",
    "\"dist\"",
    // Language-specific types / keywords
    "\"Promise\"",
    "\"Self\"",
    "\"this\"",
    "\"super\"",
    // Grammar-specific Tree-sitter node kinds
    "\"qualified_type\"",
    "\"generic_type\"",
    "\"pointer_type\"",
    "\"parenthesized_expression\"",
    "\"as_expression\"",
    "\"non_null_expression\"",
    "\"type_identifier\"",
    "\"package_identifier\"",
    "\"field_identifier\"",
    "\"property_identifier\"",
    "\"shorthand_property_identifier\"",
];

#[test]
fn shared_crates_contain_zero_language_or_grammar_coupling() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let crates_dir = manifest_dir.parent().expect("crates dir");
    let mut violations = Vec::new();

    for crate_name in AGNOSTIC_CRATES {
        let src_dir = crates_dir.join(crate_name).join("src");
        visit_rs_files(&src_dir, &mut |path| {
            let content = std::fs::read_to_string(path).expect("read rs file");
            for (line_idx, raw_line) in content.lines().enumerate() {
                let code = strip_line_comment(raw_line);
                for &needle in FORBIDDEN_LITERALS {
                    if code.contains(needle) {
                        violations.push(format!(
                            "{}:{}: forbidden language-specific literal {}",
                            path.display(),
                            line_idx + 1,
                            needle
                        ));
                    }
                }
            }
        });
    }

    assert!(
        violations.is_empty(),
        "Language/grammar coupling leaked into agnostic shared crates:\n{}",
        violations.join("\n")
    );
}

#[test]
fn workspace_cargo_tomls_do_not_depend_on_scripting_runtimes() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let crates_dir = manifest_dir.parent().expect("crates dir");
    let workspace_root = crates_dir.parent().expect("workspace root");

    let mut tomls = vec![workspace_root.join("Cargo.toml")];
    for entry in std::fs::read_dir(crates_dir).expect("read crates dir") {
        let entry = entry.expect("dir entry");
        let cargo_toml = entry.path().join("Cargo.toml");
        if cargo_toml.is_file() {
            tomls.push(cargo_toml);
        }
    }

    for path in tomls {
        let content = std::fs::read_to_string(&path).expect("read Cargo.toml");
        for (idx, line) in content.lines().enumerate() {
            let trimmed = line.split('#').next().unwrap_or("").trim();
            assert!(
                !trimmed.to_ascii_lowercase().contains("rhai"),
                "{}:{}: Scripting runtime dependency (`rhai`) is forbidden in declarative rule packs: {trimmed}",
                path.display(),
                idx + 1
            );
        }
    }
}

fn strip_line_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_str = false;
    let mut i = 0;
    while i < bytes.len() {
        if in_str {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                in_str = false;
            }
        } else if bytes[i] == b'"' {
            in_str = true;
        } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn visit_rs_files(dir: &std::path::Path, f: &mut dyn FnMut(&std::path::Path)) {
    for entry in std::fs::read_dir(dir).expect("read_dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            visit_rs_files(&path, f);
        } else if path.extension().is_some_and(|e| e == "rs") {
            f(&path);
        }
    }
}
