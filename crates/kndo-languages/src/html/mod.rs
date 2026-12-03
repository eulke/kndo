//! HTML language extractor (zero external parser dependency):
//! - Links `<script src="...">`, `<link rel="stylesheet" href="...">`, and local asset tags
//!   into the unified `CodeGraph`.
//! - Emits CSS class references from `class="..."` attributes so stylesheets linked via `<link>`
//!   resolve class usage cross-file.
//! - Extracts inline `<script>` (via `TypeScriptLanguage` when `lang-ts` is enabled) and
//!   inline `<style>` (via `CssLanguage` when `lang-css` is enabled).

use kndo_model::{
    FileIR, Import, ImportResolution, ImportShape, ImportTiming, LanguageSemantics, Marker,
    ProjectPath, Receiver, RefKind, Reference, Rule, RuleEffect, RuleTrigger, Span, Symbol,
    SymbolKind, TypeExpr, Visibility, VisibilityModel,
};
use kndo_syntax::unread::collect_suppressions;
use kndo_syntax::{Language, ResolveContext, SyntaxError, SyntaxProfile};
use smallvec::SmallVec;
use smol_str::SmolStr;
use tree_sitter::Node;

const HTML_EXTRACTOR_TAG: &[u8] = b"kndo-html-scanner-v6";

pub struct HtmlLanguage;

impl HtmlLanguage {
    pub fn new() -> Self {
        Self
    }
}

impl Default for HtmlLanguage {
    fn default() -> Self {
        Self::new()
    }
}

impl Language for HtmlLanguage {
    fn id(&self) -> &'static str {
        "html"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["html", "htm"]
    }

    fn query_source_hash(&self, _path: &ProjectPath) -> [u8; 32] {
        *blake3::hash(HTML_EXTRACTOR_TAG).as_bytes()
    }

    fn syntax_profile(&self) -> SyntaxProfile {
        SyntaxProfile::default()
    }

    fn semantics(&self) -> LanguageSemantics {
        LanguageSemantics {
            ecosystem: None,
            visibility_model: VisibilityModel::FlatGlobal,
            visibility_ladder: &[Visibility::Exported],
            ..LanguageSemantics::default()
        }
    }

    fn extractor_version(&self) -> u32 {
        3
    }

    fn is_test_file(&self, path: &ProjectPath) -> bool {
        is_html_test_file(path)
    }

    fn is_builtin_type(&self, name: &str) -> bool {
        crate::builtins::html().has_type(name)
    }

    fn is_builtin_value(&self, name: &str) -> bool {
        crate::builtins::html().has_value(name)
    }

    fn is_stdlib(&self, specifier: &str) -> bool {
        crate::builtins::html().has_stdlib(specifier)
    }

    fn namespace_for(&self, path: &ProjectPath, _source: &[u8], _root: Node<'_>) -> Vec<SmolStr> {
        path.as_str().split('/').map(SmolStr::new).collect()
    }

    fn symbol_visibility(
        &self,
        _path: &ProjectPath,
        _decl_node: Node<'_>,
        _name: &str,
        _source: &[u8],
    ) -> Visibility {
        Visibility::Exported
    }

    fn parse_type_expr(&self, _node: Node<'_>, _source: &[u8]) -> Option<TypeExpr> {
        None
    }

    fn extract_imports(&self, _root: Node<'_>, _source: &[u8]) -> Vec<Import> {
        Vec::new()
    }

    fn extract_custom(
        &self,
        path: &ProjectPath,
        source: &[u8],
    ) -> Option<Result<FileIR, SyntaxError>> {
        Some(Ok(extract_html(path, source)))
    }

    fn resolve_import(
        &self,
        specifier: &str,
        from_file: &ProjectPath,
        ctx: &ResolveContext<'_>,
    ) -> ImportResolution {
        let clean = specifier
            .trim()
            .split('?')
            .next()
            .unwrap_or("")
            .split('#')
            .next()
            .unwrap_or("")
            .trim();
        if clean.is_empty()
            || self.is_stdlib(clean)
            || clean.contains("{{")
            || clean.contains("{%")
            || clean.contains("${")
        {
            return ImportResolution::Stdlib;
        }

        let mut candidates: Vec<ProjectPath> = Vec::new();
        let mut push_cand = |p: ProjectPath| {
            if !candidates.contains(&p) {
                candidates.push(p);
            }
        };
        let mut push_base = |base: &str, rel: &str| {
            let p = if base.is_empty() {
                ProjectPath::new(rel)
            } else {
                ProjectPath::new(base).join(rel)
            };
            push_cand(p);
        };

        if let Some(stripped) = clean.strip_prefix('/') {
            // Root-relative `/...` paths in Vite / Express / Docsify / static sites resolve
            // against the HTML directory, its `public/`/`static/`/`assets/` siblings, the
            // enclosing workspace unit root, ancestor web-roots, or repository root.
            let html_dir = from_file.dir();
            push_base(html_dir, stripped);
            for sub in ["public", "static", "assets"] {
                let b = if html_dir.is_empty() {
                    sub.to_string()
                } else {
                    format!("{html_dir}/{sub}")
                };
                push_base(&b, stripped);
            }

            if let Some(unit) = ctx
                .units
                .iter()
                .filter(|u| {
                    let r = u.root_dir.as_str();
                    r.is_empty()
                        || from_file.as_str() == r
                        || (from_file.as_str().starts_with(r)
                            && from_file.as_str().as_bytes().get(r.len()) == Some(&b'/'))
                })
                .max_by_key(|u| u.root_dir.as_str().len())
            {
                let ur = unit.root_dir.as_str();
                push_base(ur, stripped);
                for sub in ["public", "static", "docs"] {
                    let b = if ur.is_empty() {
                        sub.to_string()
                    } else {
                        format!("{ur}/{sub}")
                    };
                    push_base(&b, stripped);
                }
            }

            let mut cur = html_dir;
            while !cur.is_empty() {
                push_base(cur, stripped);
                for sub in ["public", "static", "docs"] {
                    push_base(&format!("{cur}/{sub}"), stripped);
                }
                cur = cur.rsplit_once('/').map_or("", |(parent, _)| parent);
            }

            push_base("", stripped);
            for sub in ["public", "static", "docs"] {
                push_base(sub, stripped);
            }
        } else {
            let mut cur = from_file.dir();
            push_base(cur, clean);
            while !cur.is_empty() {
                cur = cur.rsplit_once('/').map_or("", |(parent, _)| parent);
                push_base(cur, clean);
            }
            push_base("", clean);
        }

        for cand in &candidates {
            if let Some(fid) = ctx.file_id(cand) {
                let mut v = SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
            // Probe TS/JS extensions for extensionless module paths.
            for ext in ["ts", "tsx", "js", "jsx", "mjs", "css"] {
                let with_ext = ProjectPath::new(format!("{}.{ext}", cand.as_str()));
                if let Some(fid) = ctx.file_id(&with_ext) {
                    let mut v = SmallVec::new();
                    v.push(fid);
                    return ImportResolution::Files(v);
                }
            }
            if ctx.file_exists(cand) {
                return ImportResolution::Asset;
            }
        }

        ImportResolution::Unresolved
    }

    fn built_in_rules(&self) -> Vec<Rule> {
        vec![Rule {
            id: SmolStr::new_static("html:entry"),
            trigger: RuleTrigger::Marker(SmolStr::new_static("html:entry")),
            effect: RuleEffect::ProductionRoot,
        }]
    }
}

fn is_html_test_file(path: &ProjectPath) -> bool {
    let s = path.as_str();
    for dir in [
        "tests/",
        "test/",
        "goldens/",
        "golden/",
        "fixtures/",
        "testdata/",
        "snapshots/",
        "__snapshots__/",
    ] {
        if s.starts_with(dir) || s.contains(&format!("/{dir}")) {
            return true;
        }
    }
    false
}

fn extract_html(path: &ProjectPath, source: &[u8]) -> FileIR {
    let mut ir = FileIR::empty("html");
    ir.is_test_file = is_html_test_file(path);
    ir.namespace = path.as_str().split('/').map(SmolStr::new).collect();
    ir.suppressions = collect_suppressions(source);
    ir.line_count = source.iter().filter(|&&b| b == b'\n').count() as u32 + 1;

    // Root entry HTML pages (`index.html`, etc.) act as production entry documents that
    // propagate liveness to their linked `<script src>` and `<link rel="stylesheet">` targets.
    if path.file_name().eq_ignore_ascii_case("index.html") {
        let doc_span = Span::new(0, (source.len() as u32).min(1));
        ir.symbols.push(Symbol {
            name: SmolStr::new(path.file_name()),
            kind: SymbolKind::Module,
            visibility: Visibility::Exported,
            owner: None,
            owner_type: None,
            exported_as: None,
            additional_exports: Vec::new(),
            span: doc_span,
            name_span: doc_span,
            declared_type: None,
            params: Vec::new(),
            return_type: None,
            type_params: Vec::new(),
            init_ref: None,
            markers: vec![Marker {
                name: SmolStr::new_static("html:entry"),
                args: None,
                span: doc_span,
            }],
            body_lines: ir.line_count,
            body_fingerprint: None,
            cyclomatic: 0,
            is_static: false,
        });
    }

    let Ok(text) = std::str::from_utf8(source) else {
        return ir;
    };
    let bytes = text.as_bytes();
    let mut pending_class_refs: Vec<Reference> = Vec::new();
    let mut has_style_or_script = false;
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        // Skip HTML comments `<!-- ... -->`
        if text[i..].starts_with("<!--") {
            if let Some(end) = text[i + 4..].find("-->") {
                i = i + 4 + end + 3;
                continue;
            }
            break;
        }
        // Skip doctype / closing tags
        if i + 1 >= bytes.len()
            || bytes[i + 1] == b'/'
            || bytes[i + 1] == b'!'
            || bytes[i + 1] == b'?'
        {
            i += 1;
            continue;
        }

        let tag_start = i;
        let name_start = i + 1;
        let mut p = name_start;
        while p < bytes.len()
            && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'-' || bytes[p] == b':')
        {
            p += 1;
        }
        if p == name_start {
            i += 1;
            continue;
        }
        let tag_name = text[name_start..p].to_ascii_lowercase();

        // Find end of opening tag `>`, respecting quoted attribute values.
        let Some(tag_end) = find_tag_close(bytes, p) else {
            break;
        };
        let attrs_raw = &text[p..tag_end];
        let attrs = parse_html_attrs(attrs_raw, p);
        let tag_span = Span::new(tag_start as u32, (tag_end + 1) as u32);
        let self_closing = tag_end > p && bytes[tag_end - 1] == b'/';

        match tag_name.as_str() {
            "meta" => {
                if let Some((name_val, _)) = find_attr(&attrs, "name")
                    && name_val.eq_ignore_ascii_case("generator")
                    && let Some((content_val, _)) = find_attr(&attrs, "content")
                    && is_doc_generator_name(content_val)
                {
                    ir.is_generated = true;
                }
            }
            "a" => {
                if let Some((href, _)) = find_attr(&attrs, "href")
                    && is_generated_doc_url(href)
                {
                    ir.is_generated = true;
                }
            }
            "script" => {
                if let Some((src_val, _)) = find_attr(&attrs, "src") {
                    if is_jazzy_asset_path(src_val) {
                        ir.is_generated = true;
                    }
                    ir.imports.push(Import {
                        specifier: SmolStr::new(src_val),
                        shape: ImportShape::SideEffect,
                        timing: ImportTiming::Load,
                        span: tag_span,
                    });
                } else if !self_closing {
                    // Inline `<script>...</script>`: extract embedded JS/TS imports & refs if enabled.
                    let content_start = tag_end + 1;
                    if let Some(close_rel) = find_closing_tag_ci(&text[content_start..], "script") {
                        #[cfg(feature = "lang-ts")]
                        {
                            let inline = &text[content_start..content_start + close_rel];
                            merge_embedded_script(path, inline, content_start as u32, &mut ir);
                        }
                        i = content_start + close_rel;
                        continue;
                    }
                }
            }
            "link" => {
                let rel = find_attr(&attrs, "rel")
                    .map(|(v, _)| v.to_ascii_lowercase())
                    .unwrap_or_default();
                if let Some((href, _)) = find_attr(&attrs, "href") {
                    if is_jazzy_asset_path(href) {
                        ir.is_generated = true;
                    }
                    let is_stylesheet = rel.split_whitespace().any(|r| r == "stylesheet");
                    if is_stylesheet {
                        has_style_or_script = true;
                    }
                    let shape = if is_stylesheet {
                        ImportShape::Glob
                    } else {
                        ImportShape::SideEffect
                    };
                    ir.imports.push(Import {
                        specifier: SmolStr::new(href),
                        shape,
                        timing: ImportTiming::Load,
                        span: tag_span,
                    });
                }
            }
            "style" if !self_closing => {
                has_style_or_script = true;
                let content_start = tag_end + 1;
                if let Some(close_rel) = find_closing_tag_ci(&text[content_start..], "style") {
                    #[cfg(feature = "lang-css")]
                    {
                        let inline = &text[content_start..content_start + close_rel];
                        merge_embedded_style(path, inline, content_start as u32, &mut ir);
                    }
                    i = content_start + close_rel;
                    continue;
                }
            }
            "img" | "source" | "video" | "audio" | "iframe" => {
                if let Some((src_val, _)) = find_attr(&attrs, "src") {
                    ir.imports.push(Import {
                        specifier: SmolStr::new(src_val),
                        shape: ImportShape::SideEffect,
                        timing: ImportTiming::Load,
                        span: tag_span,
                    });
                }
            }
            _ => {}
        }

        // Collect CSS class references from `class="btn primary"`; only emit when the HTML
        // document links a stylesheet or script (avoids flooding headless doc fragments).
        if let Some((class_val, val_offset)) = find_attr(&attrs, "class") {
            let mut offset = 0usize;
            for tok in class_val.split_whitespace() {
                if let Some(pos) = class_val[offset..].find(tok) {
                    let abs_start = (val_offset + offset + pos) as u32;
                    let abs_end = abs_start + tok.len() as u32;
                    offset += pos + tok.len();
                    pending_class_refs.push(Reference {
                        name: SmolStr::new(tok),
                        kind: RefKind::Bare,
                        enclosing: None,
                        receiver: Receiver::None,
                        arity: None,
                        local_target: None,
                        via_import: None,
                        span: Span::new(abs_start, abs_end),
                    });
                }
            }
        }

        i = tag_end + 1;
    }

    if has_style_or_script && !ir.is_generated {
        ir.references.extend(pending_class_refs);
    }

    ir
}

fn is_doc_generator_name(content: &str) -> bool {
    let lower = content.to_ascii_lowercase();
    [
        "jazzy",
        "doxygen",
        "docc",
        "sphinx",
        "typedoc",
        "mkdocs",
        "javadoc",
        "rustdoc",
        "hugo",
        "jekyll",
        "docusaurus",
        "vitepress",
        "vuepress",
        "gitbook",
        "pdoc",
        "yard",
        "rdoc",
        "exdoc",
        "haddock",
        "godoc",
    ]
    .iter()
    .any(|g| lower.contains(g))
}

fn is_jazzy_asset_path(raw: &str) -> bool {
    let clean = raw
        .trim()
        .split('?')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    clean == "jazzy.css"
        || clean == "jazzy.js"
        || clean == "jazzy.search.js"
        || clean.ends_with("/jazzy.css")
        || clean.ends_with("/jazzy.js")
        || clean.ends_with("/jazzy.search.js")
}

fn is_generated_doc_url(href: &str) -> bool {
    let lower = href.to_ascii_lowercase();
    lower.contains("github.com/realm/jazzy")
}

#[cfg(feature = "lang-ts")]
fn merge_embedded_script(path: &ProjectPath, inline: &str, base_offset: u32, ir: &mut FileIR) {
    if inline.trim().is_empty() {
        return;
    }
    static TS_LANG: std::sync::OnceLock<crate::ts::TypeScriptLanguage> = std::sync::OnceLock::new();
    let ts = TS_LANG.get_or_init(crate::ts::TypeScriptLanguage::new);
    let virtual_path = ProjectPath::new(format!("{}.inline.ts", path.as_str()));
    if let Ok(sub) = kndo_syntax::extract_file(ts, &virtual_path, inline.as_bytes()) {
        for mut imp in sub.imports {
            imp.span = Span::new(imp.span.start + base_offset, imp.span.end + base_offset);
            ir.imports.push(imp);
        }
        ir.locals_discarded += sub.locals_discarded;
    }
}

#[cfg(feature = "lang-css")]
fn merge_embedded_style(path: &ProjectPath, inline: &str, base_offset: u32, ir: &mut FileIR) {
    if inline.trim().is_empty() {
        return;
    }
    static CSS_LANG: std::sync::OnceLock<crate::css::CssLanguage> = std::sync::OnceLock::new();
    let css = CSS_LANG.get_or_init(crate::css::CssLanguage::new);
    let virtual_path = ProjectPath::new(format!("{}.inline.css", path.as_str()));
    if let Ok(sub) = kndo_syntax::extract_file(css, &virtual_path, inline.as_bytes()) {
        for mut imp in sub.imports {
            imp.span = Span::new(imp.span.start + base_offset, imp.span.end + base_offset);
            ir.imports.push(imp);
        }
        for mut r in sub.references {
            r.span = Span::new(r.span.start + base_offset, r.span.end + base_offset);
            r.local_target = None;
            r.enclosing = None;
            r.via_import = None;
            ir.references.push(r);
        }
    }
}

fn find_tag_close(bytes: &[u8], mut i: usize) -> Option<usize> {
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i),
            None => {}
        }
        i += 1;
    }
    None
}

fn find_closing_tag_ci(rest: &str, tag: &str) -> Option<usize> {
    let needle = format!("</{tag}");
    let lower = rest.to_ascii_lowercase();
    lower.find(&needle)
}

fn parse_html_attrs(raw: &str, base_offset: usize) -> Vec<(String, String, usize)> {
    let bytes = raw.as_bytes();
    let mut attrs = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if i == key_start {
            i += 1;
            continue;
        }
        let key = raw[key_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            attrs.push((key, String::new(), base_offset + key_start));
            continue;
        }
        i += 1; // skip `=`
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            let val = raw[val_start..i].to_string();
            attrs.push((key, val, base_offset + val_start));
            if i < bytes.len() {
                i += 1;
            }
        } else {
            let val_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
                i += 1;
            }
            let val = raw[val_start..i].to_string();
            attrs.push((key, val, base_offset + val_start));
        }
    }
    attrs
}

fn find_attr<'a>(attrs: &'a [(String, String, usize)], name: &str) -> Option<(&'a str, usize)> {
    attrs
        .iter()
        .find(|(k, _, _)| k == name)
        .map(|(_, v, off)| (v.as_str(), *off))
}
