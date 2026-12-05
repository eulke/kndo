use kndo_model::{Span, Suppression, UnreadSpan};
use smol_str::SmolStr;
use tree_sitter::Node;

const GENERATED_NEEDLES: &[&str] = &[
    "@generated",
    "DO NOT EDIT",
    "Code generated",
    "AUTO-GENERATED",
    "automatically generated",
];

/// Scan the first 25 lines of a source file for standard code-generator banners.
pub fn is_generated_header(source: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(source) else {
        return false;
    };
    for line in text.lines().take(25) {
        let trimmed = line.trim();
        let is_comment = trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
            || trimmed.starts_with('#');
        if is_comment && GENERATED_NEEDLES.iter().any(|n| trimmed.contains(n)) {
            return true;
        }
    }
    false
}

/// Collect `kndo-ignore` suppression directives from comments.
///
/// Supports wildcard (`// kndo-ignore`, `// kndo-ignore: *`), single or comma-separated
/// categories/rule IDs (`// kndo-ignore: unused, internal-only, no-eval`), parenthesized lists
/// (`// kndo-ignore(unused, max-fan-out)`), block comments (`/* kndo-ignore: a, b */`), HTML
/// comments (`<!-- kndo-ignore: a, b -->`), and trailing `-- reason` explanations.
pub fn collect_suppressions(source: &[u8]) -> Vec<Suppression> {
    let Ok(text) = std::str::from_utf8(source) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut offset: usize = 0;
    for (idx, line) in text.split('\n').enumerate() {
        let line_no = (idx + 1) as u32;
        if let Some(pos) = line.find("kndo-ignore") {
            let rest = &line[pos + "kndo-ignore".len()..];
            let valid_delim = rest.is_empty()
                || rest.starts_with(|c: char| c == ':' || c == '(' || c.is_whitespace())
                || rest.starts_with("*/")
                || rest.starts_with("-->")
                || rest.starts_with("--");
            if valid_delim {
                let start = (offset + pos) as u32;
                let end = (offset + line.len()) as u32;
                let span = Span::new(start, end);
                let mut body = rest.trim_start();
                if let Some(i) = body.find("*/") {
                    body = &body[..i];
                }
                if let Some(i) = body.find("-->") {
                    body = &body[..i];
                }
                if body.starts_with("--") {
                    body = "";
                } else if let Some(i) = body.find(" --").or_else(|| body.find("\t--")) {
                    body = &body[..i];
                }
                body = body.trim();
                if let Some(after_colon) = body.strip_prefix(':') {
                    body = after_colon.trim_start();
                }
                if let Some(after_paren) = body.strip_prefix('(') {
                    body = match after_paren.find(')') {
                        Some(close) => &after_paren[..close],
                        None => after_paren,
                    };
                }

                let mut categories: Vec<SmolStr> = Vec::new();
                for chunk in body.split(',') {
                    let c = chunk.trim();
                    if c.is_empty() {
                        continue;
                    }
                    let tok = c
                        .split(|ch: char| ch.is_whitespace() || ch == '(' || ch == ')')
                        .next()
                        .unwrap_or("")
                        .trim();
                    if !tok.is_empty() {
                        categories.push(SmolStr::new(tok));
                    }
                    // Stop parsing after a non-comma separator (e.g. prose after the first token).
                    if tok.len() < c.len() {
                        break;
                    }
                }
                if categories.is_empty() {
                    categories.push(SmolStr::new_static("*"));
                }
                for cat in categories {
                    out.push(Suppression {
                        category: cat,
                        line: line_no,
                        span,
                    });
                }
            }
        }
        offset += line.len() + 1;
    }
    out
}

/// Collect every `ERROR` node in the syntax tree as an `UnreadSpan` with the raw
/// identifier tokens inside it so downstream dead-code checks never falsely accuse
/// names mentioned in unparsed code.
pub fn collect_unread(root: Node<'_>, source: &[u8]) -> Vec<UnreadSpan> {
    if !root.has_error() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if !node.has_error() && !node.is_error() && !node.is_missing() {
            continue;
        }
        if node.is_error() {
            let start = node.start_byte();
            let end = node.end_byte();
            if end > start {
                let names = extract_identifiers(&source[start..end]);
                out.push(UnreadSpan {
                    span: Span::new(start as u32, end as u32),
                    names,
                });
            }
            continue;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.has_error() || child.is_error() || child.is_missing() {
                stack.push(child);
            }
        }
    }
    out.sort_by_key(|u| (u.span.start, u.span.end));
    out
}

fn extract_identifiers(bytes: &[u8]) -> Vec<SmolStr> {
    let mut names = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            if let Ok(s) = std::str::from_utf8(&bytes[start..i]) {
                names.push(SmolStr::new(s));
            }
        } else {
            i += 1;
        }
    }
    names.sort();
    names.dedup();
    names
}

#[inline]
fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

#[inline]
fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

#[cfg(test)]
mod tests {
    use super::collect_suppressions;

    #[test]
    fn collect_suppressions_parses_single_comma_paren_block_and_reason() {
        let src = concat!(
            "// kndo-ignore\n",
            "// kndo-ignore: unused, internal-only, no-deprecated-calls -- legacy\n",
            "// kndo-ignore(unused, max-fan-out)\n",
            "/* kndo-ignore: unused, boundary*/\n",
            "// kndo-ignore: unused (not actually used, really)\n",
            "// kndo-ignored: not a directive\n",
        );
        let sups = collect_suppressions(src.as_bytes());
        let pairs: Vec<(u32, &str)> = sups.iter().map(|s| (s.line, s.category.as_str())).collect();
        assert_eq!(
            pairs,
            vec![
                (1, "*"),
                (2, "unused"),
                (2, "internal-only"),
                (2, "no-deprecated-calls"),
                (3, "unused"),
                (3, "max-fan-out"),
                (4, "unused"),
                (4, "boundary"),
                (5, "unused"),
            ]
        );
    }
}
