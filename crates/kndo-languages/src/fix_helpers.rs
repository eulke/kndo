//! Shared deterministic text-edit helpers for language-specific autofix proposals.
//!
//! All helpers operate strictly on byte spans validated against `source` and preserve
//! surrounding indentation, comments, and formatting cleanly.

use kndo_model::{
    Check, FileOp, Fix, FixSafety, ProjectPath, Span, SymbolKind, TextEdit, Visibility,
};
use kndo_syntax::SymbolFixRequest;

/// Configuration describing a language's comment & attribute prefixes for clean deletion.
#[derive(Debug, Clone, Copy)]
pub struct DeleteStyle {
    /// Line prefixes of doc-comments / attributes that attach directly above a declaration
    /// (e.g. `&["///", "#["]` in Rust or `&["/**", "//", "@"]` in TS/Java).
    pub attached_line_prefixes: &'static [&'static str],
    /// Whether `/* ... */` block comments directly above a declaration should be deleted with it.
    pub block_comments: bool,
    /// Leading modifier keywords outside `symbol.span` on the same line (e.g. `&["export"]` in TS).
    pub leading_wrapper_keywords: &'static [&'static str],
}

/// Propose a deterministic deletion edit for an `Unused` symbol declaration.
pub fn propose_delete_symbol(req: &SymbolFixRequest<'_>, style: DeleteStyle) -> Option<Fix> {
    if req.finding.check != Check::Unused {
        return None;
    }
    let src = std::str::from_utf8(req.source).ok()?;
    let mut start = req.symbol.span.start as usize;
    let mut end = req.symbol.span.end as usize;
    if start >= end || end > src.len() || !src.is_char_boundary(start) || !src.is_char_boundary(end)
    {
        return None;
    }

    // Expand backward on the same line for wrapper keywords (e.g. `export ` in TS).
    let line_start = src[..start].rfind('\n').map_or(0, |i| i + 1);
    let prefix = src[line_start..start].trim();
    if !prefix.is_empty() {
        if style.leading_wrapper_keywords.contains(&prefix) {
            start = line_start;
        } else {
            // There is other code before this declaration on the same line (e.g. multi-decl
            // `let a = 1, b = 2;` or inline arrow): don't blindly delete the line!
            return None;
        }
    } else {
        start = line_start;
    }

    // Expand forward past optional trailing `;` or (for fields/enum variants) `,`.
    let after = &src[end..];
    if after.starts_with(';') {
        end += 1;
    } else if matches!(req.symbol.kind, SymbolKind::Field | SymbolKind::EnumVariant) {
        let ws_len = after
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();
        if after.as_bytes().get(ws_len) == Some(&b',') {
            end += ws_len + 1;
        }
    }

    // Check nothing else (non-whitespace / non-comment) trails on the closing line.
    let line_end_rel = src[end..].find('\n').unwrap_or(src.len() - end);
    let trailing = src[end..end + line_end_rel].trim();
    if !trailing.is_empty() && !trailing.starts_with("//") && !trailing.starts_with('#') {
        return None;
    }
    end += line_end_rel;
    if src[end..].starts_with('\n') {
        end += 1;
    }

    // Walk upward to include contiguous doc-comments / attributes attached to this declaration.
    start = expand_attached_above(src, start, style);

    // Collapse one extra blank line if both sides became blank.
    if start > 0 && src[..start].ends_with("\n\n") && src[end..].starts_with('\n') {
        end += 1;
    }

    let safety = if matches!(req.symbol.kind, SymbolKind::Field | SymbolKind::EnumVariant)
        || !req.symbol.markers.is_empty()
    {
        FixSafety::Unsafe
    } else {
        FixSafety::Safe
    };

    Some(Fix {
        finding_id: req.finding.id.clone(),
        check: req.finding.check,
        title: format!(
            "remove unused {} `{}`",
            req.symbol.kind.as_str(),
            req.symbol.name
        ),
        safety,
        ops: vec![FileOp::Edit(TextEdit {
            path: req.path.clone(),
            span: Span::new(start as u32, end as u32),
            replacement: String::new(),
        })],
    })
}

fn expand_attached_above(src: &str, mut start: usize, style: DeleteStyle) -> usize {
    loop {
        if start == 0 {
            break;
        }
        // `start` sits right after a `\n`. Find the preceding line.
        let prev_end = if src.as_bytes()[start - 1] == b'\n' {
            start - 1
        } else {
            break;
        };
        let prev_start = src[..prev_end].rfind('\n').map_or(0, |i| i + 1);
        let line = src[prev_start..prev_end].trim();
        if line.is_empty() {
            break;
        }
        // Block comment ending on the line directly above (`/* ... */`).
        if style.block_comments && line.ends_with("*/") {
            let mut blk_start = prev_start;
            let mut found_open = line.starts_with("/*");
            while !found_open && blk_start > 0 {
                let pe = blk_start - 1;
                let ps = src[..pe].rfind('\n').map_or(0, |i| i + 1);
                let l = src[ps..pe].trim();
                blk_start = ps;
                if l.starts_with("/*") {
                    found_open = true;
                    break;
                }
                if !l.starts_with('*') && !l.is_empty() {
                    break;
                }
            }
            if found_open {
                start = blk_start;
                continue;
            }
            break;
        }
        if style
            .attached_line_prefixes
            .iter()
            .any(|p| line.starts_with(p))
        {
            start = prev_start;
            continue;
        }
        break;
    }
    start
}

/// Remove or replace a leading visibility keyword token (e.g. `export `, `pub `, `public `)
/// within the declaration header of `req.symbol`.
pub fn propose_replace_header_keyword(
    req: &SymbolFixRequest<'_>,
    keywords: &[&str],
    replacement: &str,
    title: String,
    safety: FixSafety,
) -> Option<Fix> {
    let src = std::str::from_utf8(req.source).ok()?;
    let decl_start = req.symbol.span.start as usize;
    let name_start = req.symbol.name_span.start as usize;
    let line_start = src[..decl_start].rfind('\n').map_or(0, |i| i + 1);
    let header_end = name_start.max(decl_start).min(src.len());
    if line_start >= header_end
        || !src.is_char_boundary(line_start)
        || !src.is_char_boundary(header_end)
    {
        return None;
    }
    let header = &src[line_start..header_end];

    for kw in keywords {
        if let Some(rel) = find_whole_token(header, kw) {
            let abs_start = line_start + rel;
            let mut abs_end = abs_start + kw.len();
            // Consume following single space if replacing with empty string.
            if replacement.is_empty() && src.as_bytes().get(abs_end) == Some(&b' ') {
                abs_end += 1;
            }
            let repl = if replacement.is_empty() || src.as_bytes().get(abs_end) == Some(&b' ') {
                replacement.to_string()
            } else {
                format!("{replacement} ")
            };
            return Some(Fix {
                finding_id: req.finding.id.clone(),
                check: req.finding.check,
                title,
                safety,
                ops: vec![FileOp::Edit(TextEdit {
                    path: req.path.clone(),
                    span: Span::new(abs_start as u32, abs_end as u32),
                    replacement: repl,
                })],
            });
        }
    }
    None
}

/// Insert a visibility keyword (e.g. `export `, `pub `, `internal `) directly before
/// the declaration start on its line.
pub fn propose_insert_visibility_prefix(
    req: &SymbolFixRequest<'_>,
    prefix_keyword: &str,
    title: String,
    safety: FixSafety,
) -> Option<Fix> {
    let src = std::str::from_utf8(req.source).ok()?;
    let decl_start = req.symbol.span.start as usize;
    if decl_start > src.len() || !src.is_char_boundary(decl_start) {
        return None;
    }
    // Don't double-insert if already present right before `decl_start`.
    let line_start = src[..decl_start].rfind('\n').map_or(0, |i| i + 1);
    let before = &src[line_start..decl_start];
    if find_whole_token(before, prefix_keyword.trim()).is_some()
        || src[decl_start..].starts_with(prefix_keyword)
    {
        return None;
    }
    Some(Fix {
        finding_id: req.finding.id.clone(),
        check: req.finding.check,
        title,
        safety,
        ops: vec![FileOp::Edit(TextEdit {
            path: req.path.clone(),
            span: Span::new(decl_start as u32, decl_start as u32),
            replacement: prefix_keyword.to_string(),
        })],
    })
}

/// Convenience helper for `Visibility::Exported` promotion (`private-type-leak`).
pub fn propose_promote_visibility(
    req: &SymbolFixRequest<'_>,
    private_keywords: &[&str],
    public_keyword: &str,
) -> Option<Fix> {
    if req.finding.check != Check::PrivateTypeLeak
        || req.target_visibility != Some(Visibility::Exported)
    {
        return None;
    }
    let title = format!(
        "promote leaked private type `{}` to public",
        req.symbol.name
    );
    if !private_keywords.is_empty()
        && let Some(fix) = propose_replace_header_keyword(
            req,
            private_keywords,
            public_keyword.trim(),
            title.clone(),
            FixSafety::Unsafe,
        )
    {
        return Some(fix);
    }
    if public_keyword.is_empty() {
        return None;
    }
    propose_insert_visibility_prefix(req, public_keyword, title, FixSafety::Unsafe)
}

/// Find `token` inside `haystack` bounded by non-identifier characters.
pub fn find_whole_token(haystack: &str, token: &str) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let tlen = token.len();
    let mut offset = 0;
    while let Some(rel) = haystack[offset..].find(token) {
        let pos = offset + rel;
        let before_ok = pos == 0 || !is_ident_byte(bytes[pos - 1]);
        let after_ok = pos + tlen >= bytes.len() || !is_ident_byte(bytes[pos + tlen]);
        if before_ok && after_ok {
            return Some(pos);
        }
        offset = pos + 1;
    }
    None
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// Helper to build a single-edit `TextEdit` removing a full line range `[start, end)`.
pub fn make_line_delete_edit(path: &ProjectPath, start: usize, end: usize) -> TextEdit {
    TextEdit {
        path: path.clone(),
        span: Span::new(start as u32, end as u32),
        replacement: String::new(),
    }
}
