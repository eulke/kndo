//! Architectural guard: verifies that all language-agnostic shared crates
//! (`kndo-model`, `kndo-syntax`, `kndo-graph`, `kndo-analyze`) remain 100% blind
//! to specific languages, ecosystems, and Tree-sitter grammar node kinds.
#![cfg(test)]

use std::path::PathBuf;

const AGNOSTIC_CRATES: &[&str] = &["kndo-model", "kndo-syntax", "kndo-graph", "kndo-analyze"];

const NON_CLI_CRATES: &[&str] = &[
    "kndo-model",
    "kndo-syntax",
    "kndo-languages",
    "kndo-graph",
    "kndo-analyze",
    "kndo",
    "kndo-mcp",
];

const FORBIDDEN_UI_DEPS: &[&str] = &["surco", "ratatui", "crossterm", "kndo-cli", "kndo_cli"];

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

#[test]
fn non_cli_crates_have_zero_surco_or_tui_coupling() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let crates_dir = manifest_dir.parent().expect("crates dir");
    let mut violations = Vec::new();

    for crate_name in NON_CLI_CRATES {
        let crate_dir = crates_dir.join(crate_name);
        let cargo_toml = crate_dir.join("Cargo.toml");
        let toml_content = std::fs::read_to_string(&cargo_toml).expect("read Cargo.toml");
        for (line_idx, raw_line) in toml_content.lines().enumerate() {
            let line = strip_toml_comment(raw_line).to_ascii_lowercase();
            for &needle in FORBIDDEN_UI_DEPS {
                if line.contains(needle) {
                    violations.push(format!(
                        "{}:{}: forbidden UI/TUI dependency reference `{needle}`",
                        cargo_toml.display(),
                        line_idx + 1
                    ));
                }
            }
        }

        let self_guard = crates_dir.join("kndo/tests/architecture_guard.rs");
        for subdir in ["src", "tests", "benches", "examples"] {
            let dir = crate_dir.join(subdir);
            if !dir.is_dir() {
                continue;
            }
            visit_rs_files(&dir, &mut |path| {
                if path == self_guard {
                    return;
                }
                let content = std::fs::read_to_string(path).expect("read rs file");
                let stripped = strip_rust_comments_and_strings(&content);
                for (line_idx, raw_line) in stripped.lines().enumerate() {
                    let code = raw_line.to_ascii_lowercase();
                    for &needle in FORBIDDEN_UI_DEPS {
                        if code.contains(needle) {
                            violations.push(format!(
                                "{}:{}: forbidden UI/TUI reference `{needle}`",
                                path.display(),
                                line_idx + 1
                            ));
                        }
                    }
                }
            });
        }
    }

    assert!(
        violations.is_empty(),
        "Surco/TUI/CLI coupling leaked into non-CLI crates:\n{}",
        violations.join("\n")
    );
}

fn strip_rust_comments_and_strings(src: &str) -> String {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut out = Vec::with_capacity(len);
    let mut i = 0;

    while i < len {
        // Line comment `// ...`
        if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                out.push(b' ');
                i += 1;
            }
            continue;
        }
        // Nested block comment `/* ... */`
        if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            out.extend_from_slice(b"  ");
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                    depth += 1;
                    out.extend_from_slice(b"  ");
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    depth -= 1;
                    out.extend_from_slice(b"  ");
                    i += 2;
                } else {
                    out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                    i += 1;
                }
            }
            continue;
        }
        // Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
        let at_ident_start =
            i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if at_ident_start {
            let r_pos =
                if (bytes[i] == b'b' || bytes[i] == b'c') && i + 1 < len && bytes[i + 1] == b'r' {
                    Some(i + 1)
                } else if bytes[i] == b'r' {
                    Some(i)
                } else {
                    None
                };
            if let Some(rp) = r_pos {
                let mut j = rp + 1;
                while j < len && bytes[j] == b'#' {
                    j += 1;
                }
                if j < len && bytes[j] == b'"' {
                    let hashes = j - (rp + 1);
                    while i <= j {
                        out.push(b' ');
                        i += 1;
                    }
                    while i < len {
                        if bytes[i] == b'"'
                            && i + hashes < len
                            && bytes[i + 1..=i + hashes].iter().all(|&b| b == b'#')
                        {
                            out.resize(out.len() + hashes + 1, b' ');
                            i += hashes + 1;
                            break;
                        }
                        out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                        i += 1;
                    }
                    continue;
                }
            }
        }
        // Normal string literal `"..."`
        if bytes[i] == b'"' {
            out.push(b' ');
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    out.push(b' ');
                    out.push(if bytes[i + 1] == b'\n' { b'\n' } else { b' ' });
                    i += 2;
                } else if bytes[i] == b'"' {
                    out.push(b' ');
                    i += 1;
                    break;
                } else {
                    out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                    i += 1;
                }
            }
            continue;
        }
        // Single-byte or escaped char literal `'"'`, `'\''`, `'\\'`
        if bytes[i] == b'\'' {
            if i + 2 < len
                && bytes[i + 1] != b'\\'
                && bytes[i + 1] != b'\n'
                && bytes[i + 2] == b'\''
            {
                out.extend_from_slice(b"   ");
                i += 3;
                continue;
            }
            if i + 3 < len && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'' {
                out.extend_from_slice(b"    ");
                i += 4;
                continue;
            }
        }

        out.push(bytes[i]);
        i += 1;
    }

    String::from_utf8(out).expect("valid utf8 after stripping comments and strings")
}

fn strip_toml_comment(line: &str) -> &str {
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
        } else if bytes[i] == b'#' {
            return &line[..i];
        }
        i += 1;
    }
    line
}
