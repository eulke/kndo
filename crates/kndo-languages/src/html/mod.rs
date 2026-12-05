//! HTML language extractor (zero external parser dependency):
//! - Links `<script src="...">`, `<link rel="stylesheet" href="...">`, and local asset tags
//!   into the unified `CodeGraph`.
//! - Emits CSS class references from `class="..."` attributes so stylesheets linked via `<link>`
//!   resolve class usage cross-file.
//! - Extracts inline `<script>` (via `TypeScriptLanguage` when `lang-ts` is enabled) and
//!   inline `<style>` (via `CssLanguage` when `lang-css` is enabled).

use kndo_model::{
    FileIR, FileRole, Import, ImportResolution, ImportShape, ImportTiming, LanguageSemantics,
    LivenessRule, Marker, ProjectPath, Receiver, RefKind, Reference, RuleEffect, RuleTrigger, Span,
    Symbol, SymbolKind, TypeExpr, Visibility, VisibilityModel,
};
use kndo_syntax::unread::collect_suppressions;
use kndo_syntax::{Language, ResolveContext, SyntaxError, SyntaxProfile};
use smallvec::SmallVec;
use smol_str::SmolStr;
use tree_sitter::Node;

const HTML_EXTRACTOR_TAG: &[u8] = b"kndo-html-scanner-v8";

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

    fn name(&self) -> &'static str {
        "HTML"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["html", "htm"]
    }

    fn comment(&self) -> Option<kndo_syntax::Comment> {
        Some(kndo_syntax::Comment {
            opens: "<!--",
            closes: Some("-->"),
        })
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
            strict_signature_visibility: false,
            ..LanguageSemantics::default()
        }
    }

    fn extractor_version(&self) -> u32 {
        7
    }

    fn file_role(&self, path: &ProjectPath, source: &[u8]) -> FileRole {
        html_file_role(path, source)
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

        let matching_unit = ctx
            .units
            .iter()
            .filter(|u| {
                let r = u.root_dir.as_str();
                r.is_empty()
                    || from_file.as_str() == r
                    || (from_file.as_str().starts_with(r)
                        && from_file.as_str().as_bytes().get(r.len()) == Some(&b'/'))
            })
            .max_by_key(|u| u.root_dir.as_str().len());

        if let Some(stripped) = clean.strip_prefix('/') {
            // Root-relative `/...` paths in static/template/web apps resolve against the HTML
            // directory, generic web asset folders (`public/`, `static/`, `assets/`, `docs/`,
            // `resources/`), enclosing unit `root_dir` / `source_roots`, ancestor dirs, or repo root.
            const ROOT_SUBDIRS: &[&str] = &["public", "static", "assets", "docs", "resources"];
            let html_dir = from_file.dir();
            push_base(html_dir, stripped);
            for sub in ROOT_SUBDIRS {
                let b = if html_dir.is_empty() {
                    (*sub).to_string()
                } else {
                    format!("{html_dir}/{sub}")
                };
                push_base(&b, stripped);
            }

            if let Some(u) = matching_unit {
                let ur = u.root_dir.as_str();
                push_base(ur, stripped);
                for sub in ROOT_SUBDIRS {
                    let b = if ur.is_empty() {
                        (*sub).to_string()
                    } else {
                        format!("{ur}/{sub}")
                    };
                    push_base(&b, stripped);
                }
                for sr in &u.source_roots {
                    let sr_str = sr.as_str();
                    push_base(sr_str, stripped);
                    for sub in ["public", "static", "assets", "resources", "templates"] {
                        let b = if sr_str.is_empty() {
                            sub.to_string()
                        } else {
                            format!("{sr_str}/{sub}")
                        };
                        push_base(&b, stripped);
                    }
                }
            }

            let mut cur = html_dir;
            while !cur.is_empty() {
                push_base(cur, stripped);
                for sub in ROOT_SUBDIRS {
                    push_base(&format!("{cur}/{sub}"), stripped);
                }
                cur = cur.rsplit_once('/').map_or("", |(parent, _)| parent);
            }

            push_base("", stripped);
            for sub in ROOT_SUBDIRS {
                push_base(sub, stripped);
            }
        } else {
            let mut cur = from_file.dir();
            push_base(cur, clean);
            while !cur.is_empty() {
                cur = cur.rsplit_once('/').map_or("", |(parent, _)| parent);
                push_base(cur, clean);
            }
            if let Some(u) = matching_unit {
                let ur = u.root_dir.as_str();
                push_base(ur, clean);
                for sub in ["templates", "resources", "public", "static", "assets"] {
                    let b = if ur.is_empty() {
                        sub.to_string()
                    } else {
                        format!("{ur}/{sub}")
                    };
                    push_base(&b, clean);
                }
                for sr in &u.source_roots {
                    let sr_str = sr.as_str();
                    push_base(sr_str, clean);
                    for sub in ["templates", "public", "static", "assets", "resources"] {
                        let b = if sr_str.is_empty() {
                            sub.to_string()
                        } else {
                            format!("{sr_str}/{sub}")
                        };
                        push_base(&b, clean);
                    }
                }
            }
            push_base("", clean);
            for sub in ["templates", "resources", "public", "static", "assets"] {
                push_base(sub, clean);
            }
        }

        for cand in &candidates {
            if let Some(fid) = ctx.file_id(cand) {
                let mut v = SmallVec::new();
                v.push(fid);
                return ImportResolution::Files(v);
            }
            // Probe TS/JS/CSS/HTML extensions for extensionless module & template paths.
            for ext in ["ts", "tsx", "js", "jsx", "mjs", "css", "html", "htm"] {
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

        // If a `<link rel="stylesheet" href="...">` points to an unbuilt/compiled stylesheet
        // (e.g. `build/*-min.css`, `dist/*.css`) not present on disk, resolve against project
        // CSS files in the same unit so HTML class tokens resolve cleanly.
        if clean.ends_with(".css")
            && !clean.starts_with("/webjars/")
            && (clean.starts_with("dist/")
                || clean.contains("/dist/")
                || clean.starts_with("build/")
                || clean.contains("/build/")
                || clean.ends_with("-min.css"))
        {
            let search_root = matching_unit.map_or("", |u| u.root_dir.as_str());
            let unit_css = ctx.files_under_dir_with_ext(search_root, "css");
            if !unit_css.is_empty() {
                return ImportResolution::Files(SmallVec::from_vec(unit_css));
            }
        }

        ImportResolution::Unresolved
    }

    fn built_in_rules(&self) -> Vec<LivenessRule> {
        vec![LivenessRule {
            id: SmolStr::new_static("html:entry"),
            trigger: RuleTrigger::Marker(SmolStr::new_static("html:entry")),
            effect: RuleEffect::ProductionRoot,
            roles: Vec::new(),
        }]
    }
}

fn html_file_role(path: &ProjectPath, source: &[u8]) -> FileRole {
    let s = path.as_str();
    let has_seg = |seg: &str| s.starts_with(seg) || s.contains(&format!("/{seg}"));
    for seg in [
        "testdata/",
        "testData/",
        "fixtures/",
        "__fixtures__/",
        "__testfixtures__/",
        "goldens/",
        "golden/",
        "snapshots/",
        "__snapshots__/",
    ] {
        if has_seg(seg) {
            return FileRole::Fixture;
        }
    }
    for seg in ["tests/", "test/", "__tests__/"] {
        if has_seg(seg) {
            return FileRole::Test;
        }
    }
    for seg in ["examples/", "example/", "demos/", "demo/"] {
        if has_seg(seg) {
            return FileRole::Example;
        }
    }
    if has_html_generator_meta(source) {
        return FileRole::Generated;
    }
    if has_seg("docs/") && !s.starts_with("src/") && !s.contains("/src/") {
        return FileRole::Docs;
    }
    FileRole::Production
}

fn extract_html(path: &ProjectPath, source: &[u8]) -> FileIR {
    let mut ir = FileIR::empty("html");
    ir.role = html_file_role(path, source);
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
            "script" => {
                let mut found_src = false;
                if let Some((src_val, _)) = find_attr(&attrs, "src") {
                    found_src = true;
                    ir.imports.push(Import {
                        specifier: SmolStr::new(src_val),
                        shape: ImportShape::SideEffect,
                        timing: ImportTiming::Load,
                        span: tag_span,
                    });
                }
                for (k, v, _) in &attrs {
                    if k.rsplit_once(':').is_some_and(|(_, local)| local == "src")
                        && let Some(spec) = extract_template_url_expr(v)
                    {
                        found_src = true;
                        ir.imports.push(Import {
                            specifier: SmolStr::new(spec),
                            shape: ImportShape::SideEffect,
                            timing: ImportTiming::Load,
                            span: tag_span,
                        });
                    }
                }
                if !found_src && !self_closing {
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
                let is_stylesheet = rel.split_whitespace().any(|r| r == "stylesheet");
                if let Some((href, _)) = find_attr(&attrs, "href") {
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
                for (k, v, _) in &attrs {
                    if k.rsplit_once(':').is_some_and(|(_, local)| local == "href")
                        && let Some(spec) = extract_template_url_expr(v)
                    {
                        let link_css = is_stylesheet || spec.ends_with(".css");
                        if link_css {
                            has_style_or_script = true;
                        }
                        ir.imports.push(Import {
                            specifier: SmolStr::new(spec),
                            shape: if link_css {
                                ImportShape::Glob
                            } else {
                                ImportShape::SideEffect
                            },
                            timing: ImportTiming::Load,
                            span: tag_span,
                        });
                    }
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
                for (k, v, _) in &attrs {
                    if k.rsplit_once(':').is_some_and(|(_, local)| local == "src")
                        && let Some(spec) = extract_template_url_expr(v)
                    {
                        ir.imports.push(Import {
                            specifier: SmolStr::new(spec),
                            shape: ImportShape::SideEffect,
                            timing: ImportTiming::Load,
                            span: tag_span,
                        });
                    }
                }
            }
            _ => {}
        }

        // Generic template fragment includes (`~{...}`) and XML-namespaced dynamic class lists (`*:class`).
        for (k, v, val_offset) in &attrs {
            if let Some(tpl) = extract_fragment_template_expr(v) {
                ir.imports.push(Import {
                    specifier: SmolStr::new(tpl),
                    shape: ImportShape::Include,
                    timing: ImportTiming::Load,
                    span: tag_span,
                });
            }
            if k.rsplit_once(':')
                .is_some_and(|(_, local)| local == "class")
            {
                collect_dynamic_class_refs(v, *val_offset, &mut pending_class_refs);
            }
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

    if has_style_or_script && !ir.role.is_generated() {
        ir.references.extend(pending_class_refs);
    }

    if !ir.role.is_generated() {
        extract_go_template_member_refs(text, &mut ir);
    }

    ir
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

fn has_html_generator_meta(source: &[u8]) -> bool {
    if source.is_empty() {
        return false;
    }
    let limit = source.len().min(8192);
    let prefix = String::from_utf8_lossy(&source[..limit]);
    let bytes = prefix.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if prefix[i..].starts_with("<!--") {
            if let Some(end) = prefix[i + 4..].find("-->") {
                i = i + 4 + end + 3;
                continue;
            }
            break;
        }
        let name_start = i + 1;
        let mut p = name_start;
        while p < bytes.len() && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'-') {
            p += 1;
        }
        if p > name_start {
            let tag = &prefix[name_start..p];
            if tag.eq_ignore_ascii_case("meta")
                && let Some(tag_end) = find_tag_close(bytes, p)
            {
                let attrs = parse_html_attrs(&prefix[p..tag_end], p);
                if find_attr(&attrs, "name")
                    .is_some_and(|(v, _)| v.trim().eq_ignore_ascii_case("generator"))
                {
                    return true;
                }
                i = tag_end + 1;
                continue;
            } else if tag.eq_ignore_ascii_case("body") {
                break;
            }
        }
        i += 1;
    }
    false
}

fn extract_template_url_expr(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix("@{")
        .and_then(|s| s.strip_suffix('}'))
        .map(str::trim)?;
    if inner.is_empty() || inner.contains("${") || inner.contains("*{") {
        return None;
    }
    // Strip template URL parameter expressions: `@{/path(id=${x})}` -> `/path`.
    let path_only = inner.split('(').next().unwrap_or(inner).trim();
    if path_only.is_empty() || path_only.contains('{') {
        return None;
    }
    Some(path_only.to_string())
}

fn extract_fragment_template_expr(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix("~{")
        .and_then(|s| s.strip_suffix('}'))
        .map(str::trim)?;
    if inner.is_empty()
        || inner.starts_with("::")
        || inner.contains("${")
        || inner.contains("*{")
        || inner.contains("#{")
    {
        return None;
    }
    let tpl = inner
        .split("::")
        .next()
        .unwrap_or(inner)
        .split('(')
        .next()
        .unwrap_or(inner)
        .trim();
    if tpl.is_empty() || tpl == "_" || tpl.contains('{') {
        return None;
    }
    Some(tpl.to_string())
}

fn collect_dynamic_class_refs(raw: &str, val_offset: usize, out: &mut Vec<Reference>) {
    let is_valid_class_tok = |tok: &str| -> bool {
        !tok.is_empty()
            && !matches!(tok, "true" | "false" | "null")
            && tok
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            && tok
                .bytes()
                .any(|b| b.is_ascii_alphabetic() || b == b'-' || b == b'_')
    };

    if !raw.contains('{') && !raw.contains('\'') && !raw.contains('?') {
        let mut offset = 0usize;
        for tok in raw.split_whitespace() {
            if let Some(pos) = raw[offset..].find(tok) {
                let abs_start = (val_offset + offset + pos) as u32;
                let abs_end = abs_start + tok.len() as u32;
                offset += pos + tok.len();
                if is_valid_class_tok(tok) {
                    out.push(Reference {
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
        return;
    }

    // Extract single-quoted string literals inside ternary/conditional `*:class` expressions.
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\'' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b'\'' {
                end += 1;
            }
            if end < bytes.len() {
                let inner = &raw[start..end];
                let mut offset = 0usize;
                for tok in inner.split_whitespace() {
                    if let Some(pos) = inner[offset..].find(tok) {
                        let abs_start = (val_offset + start + offset + pos) as u32;
                        let abs_end = abs_start + tok.len() as u32;
                        offset += pos + tok.len();
                        if is_valid_class_tok(tok) {
                            out.push(Reference {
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
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
}

fn is_go_template_keyword(ident: &str) -> bool {
    matches!(
        ident,
        "if" | "else"
            | "end"
            | "range"
            | "with"
            | "define"
            | "template"
            | "block"
            | "eq"
            | "ne"
            | "lt"
            | "le"
            | "gt"
            | "ge"
            | "and"
            | "or"
            | "not"
            | "len"
            | "index"
            | "printf"
            | "print"
            | "println"
            | "html"
            | "urlquery"
            | "js"
            | "call"
            | "slice"
            | "nil"
            | "true"
            | "false"
    )
}

fn extract_go_template_member_refs(text: &str, ir: &mut FileIR) {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;

    while i + 1 < n {
        if !(bytes[i] == b'{' && bytes[i + 1] == b'{') {
            i += 1;
            continue;
        }
        let mut start = i + 2;
        if start < n && bytes[start] == b'-' {
            start += 1;
        }
        while start < n && bytes[start].is_ascii_whitespace() {
            start += 1;
        }
        // Template comments `{{/* ... */}}`
        if start + 1 < n && bytes[start] == b'/' && bytes[start + 1] == b'*' {
            if let Some(close_rel) = text[start + 2..].find("*/") {
                let after = start + 2 + close_rel + 2;
                if let Some(end_rel) = text[after..].find("}}") {
                    i = after + end_rel + 2;
                    continue;
                }
            }
            break;
        }

        // Find matching `}}` outside strings.
        let mut p = start;
        let mut end_block = None;
        while p + 1 < n {
            match bytes[p] {
                b'"' => {
                    p += 1;
                    while p < n && bytes[p] != b'"' {
                        if bytes[p] == b'\\' && p + 1 < n {
                            p += 2;
                        } else {
                            p += 1;
                        }
                    }
                    if p < n {
                        p += 1;
                    }
                }
                b'\'' => {
                    p += 1;
                    while p < n && bytes[p] != b'\'' {
                        if bytes[p] == b'\\' && p + 1 < n {
                            p += 2;
                        } else {
                            p += 1;
                        }
                    }
                    if p < n {
                        p += 1;
                    }
                }
                b'`' => {
                    p += 1;
                    while p < n && bytes[p] != b'`' {
                        p += 1;
                    }
                    if p < n {
                        p += 1;
                    }
                }
                b'-' if p + 2 < n && bytes[p + 1] == b'}' && bytes[p + 2] == b'}' => {
                    end_block = Some((p, p + 3));
                    break;
                }
                b'}' if bytes[p + 1] == b'}' => {
                    end_block = Some((p, p + 2));
                    break;
                }
                _ => p += 1,
            }
        }
        let Some((block_end, next_i)) = end_block else {
            break;
        };

        // Scan `.Method` and `.A.B` member chains inside `text[start..block_end]`.
        let mut k = start;
        while k < block_end {
            match bytes[k] {
                b'"' => {
                    k += 1;
                    while k < block_end && bytes[k] != b'"' {
                        if bytes[k] == b'\\' && k + 1 < block_end {
                            k += 2;
                        } else {
                            k += 1;
                        }
                    }
                    k += 1;
                    continue;
                }
                b'\'' => {
                    k += 1;
                    while k < block_end && bytes[k] != b'\'' {
                        if bytes[k] == b'\\' && k + 1 < block_end {
                            k += 2;
                        } else {
                            k += 1;
                        }
                    }
                    k += 1;
                    continue;
                }
                b'`' => {
                    k += 1;
                    while k < block_end && bytes[k] != b'`' {
                        k += 1;
                    }
                    k += 1;
                    continue;
                }
                b'.' => {
                    let prev_ok = k == start
                        || matches!(
                            bytes[k - 1],
                            b' ' | b'\t'
                                | b'\n'
                                | b'\r'
                                | b'('
                                | b'['
                                | b'|'
                                | b'='
                                | b','
                                | b':'
                                | b'$'
                        );
                    let next_is_ident = k + 1 < block_end
                        && (bytes[k + 1].is_ascii_alphabetic() || bytes[k + 1] == b'_');
                    if prev_ok && next_is_ident {
                        let mut prev_ref_idx: Option<kndo_model::RefIdx> = None;
                        let mut pos = k;
                        while pos < block_end && bytes[pos] == b'.' {
                            let seg_start = pos + 1;
                            if seg_start >= block_end
                                || !(bytes[seg_start].is_ascii_alphabetic()
                                    || bytes[seg_start] == b'_')
                            {
                                break;
                            }
                            let mut seg_end = seg_start + 1;
                            while seg_end < block_end
                                && (bytes[seg_end].is_ascii_alphanumeric()
                                    || bytes[seg_end] == b'_')
                            {
                                seg_end += 1;
                            }
                            let seg = &text[seg_start..seg_end];
                            if !is_go_template_keyword(seg) {
                                let receiver = match prev_ref_idx {
                                    Some(prev) => Receiver::ValueOf(prev),
                                    None => Receiver::Unknown,
                                };
                                let ref_idx = kndo_model::RefIdx(ir.references.len() as u32);
                                ir.references.push(Reference {
                                    name: SmolStr::new(seg),
                                    kind: RefKind::Member,
                                    enclosing: None,
                                    receiver,
                                    arity: None,
                                    local_target: None,
                                    via_import: None,
                                    span: Span::new(seg_start as u32, seg_end as u32),
                                });
                                prev_ref_idx = Some(ref_idx);
                            } else {
                                prev_ref_idx = None;
                            }
                            pos = seg_end;
                        }
                        k = pos;
                        continue;
                    }
                }
                _ => {}
            }
            k += 1;
        }

        i = next_i;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kndo_model::{FileId, UnitKind, UnitSpec};
    use kndo_syntax::extract_file;

    #[test]
    fn html_generator_meta_marks_generated() {
        let lang = HtmlLanguage::new();
        let src = br#"<!doctype html>
<html>
<head><meta name="generator" content="Javadoc/17"></head>
<body>hello</body>
</html>"#;
        assert_eq!(
            lang.file_role(&ProjectPath::new("docs/index.html"), src),
            FileRole::Generated
        );
        let ir = extract_file(&lang, &ProjectPath::new("docs/index.html"), src).unwrap();
        assert_eq!(ir.role, FileRole::Generated);
    }

    #[test]
    fn html_testdata_and_fixtures_classify_as_fixture_role() {
        let lang = HtmlLanguage::new();
        for p in [
            "modules/encode/testdata/home.html",
            "testData/sample.html",
            "fixtures/page.html",
            "src/__fixtures__/card.html",
            "goldens/out.html",
            "snapshots/page.html",
        ] {
            assert_eq!(
                lang.file_role(&ProjectPath::new(p), b"<html></html>"),
                FileRole::Fixture,
                "expected Fixture for {p}"
            );
        }
        assert_eq!(
            lang.file_role(&ProjectPath::new("tests/page.html"), b"<html></html>"),
            FileRole::Test
        );
        assert_eq!(
            lang.file_role(&ProjectPath::new("views/index.html"), b"<html></html>"),
            FileRole::Production
        );
    }

    #[test]
    fn html_go_template_and_namespaced_template_extraction_and_resolution() {
        let lang = HtmlLanguage::new();
        let go_tpl = br#"<html><body>
{{- if .IsDir}}
  {{ .RespHeader.Set "Cache-Control" "no-cache" }}
  {{/* .IgnoredComment */}}
  {{ .Cookie "clientname" }}
{{- end}}
</body></html>"#;
        let ir = extract_file(&lang, &ProjectPath::new("browse.html"), go_tpl).unwrap();
        let names: Vec<_> = ir.references.iter().map(|r| r.name.as_str()).collect();
        assert!(names.contains(&"IsDir"), "missing IsDir: {names:?}");
        assert!(
            names.contains(&"RespHeader"),
            "missing RespHeader: {names:?}"
        );
        assert!(names.contains(&"Set"), "missing Set: {names:?}");
        assert!(names.contains(&"Cookie"), "missing Cookie: {names:?}");
        assert!(
            !names.contains(&"IgnoredComment") && !names.contains(&"if") && !names.contains(&"end"),
            "unexpected comment/keyword ref: {names:?}"
        );
        let set_ref = ir.references.iter().find(|r| r.name == "Set").unwrap();
        assert!(matches!(set_ref.receiver, Receiver::ValueOf(_)));

        let tpl_doc = br#"<html tpl:replace="~{fragments/layout :: layout (~{::body},'home')}">
<head>
  <link rel="stylesheet" tpl:href="@{/vendor/bootstrap/bootstrap.min.css}"/>
  <link rel="stylesheet" tpl:href="@{/resources/css/app.css}"/>
</head>
<body>
  <img tpl:src="@{/resources/images/logo.png}"/>
  <a tpl:href="@{/owners/find}">Find</a>
  <div tpl:class="${active} ? 'btn-active' : 'btn-muted'"></div>
</body>
</html>"#;
        let tpl_ir = extract_file(
            &lang,
            &ProjectPath::new("app/res/templates/welcome.html"),
            tpl_doc,
        )
        .unwrap();
        let specs: Vec<_> = tpl_ir
            .imports
            .iter()
            .map(|i| (i.specifier.as_str(), &i.shape))
            .collect();
        assert!(
            specs
                .iter()
                .any(|(s, sh)| *s == "fragments/layout" && matches!(sh, ImportShape::Include)),
            "expected fragments/layout Include, got {specs:?}"
        );
        assert!(
            specs.iter().any(|(s, _)| *s == "/resources/css/app.css"),
            "expected /resources/css/app.css, got {specs:?}"
        );
        assert!(
            specs
                .iter()
                .any(|(s, _)| *s == "/vendor/bootstrap/bootstrap.min.css"),
            "expected /vendor/bootstrap/bootstrap.min.css extracted for downstream packs, got {specs:?}"
        );
        assert!(
            !specs.iter().any(|(s, _)| *s == "/owners/find"),
            "anchor href route must not be extracted as import: {specs:?}"
        );
        assert!(
            tpl_ir.references.iter().any(|r| r.name == "btn-active"),
            "expected *:class token btn-active: {:?}",
            tpl_ir.references
        );

        let css_path = ProjectPath::new("app/res/static/resources/css/app.css");
        let layout_path = ProjectPath::new("app/res/templates/fragments/layout.html");
        let root_css_path = ProjectPath::new("webroot/static/css/theme.css");
        let lookup = |p: &ProjectPath| -> Option<FileId> {
            if *p == css_path {
                Some(FileId(1))
            } else if *p == layout_path {
                Some(FileId(2))
            } else if *p == root_css_path {
                Some(FileId(3))
            } else {
                None
            }
        };
        let exists = |_p: &ProjectPath| false;
        let files = |_d: &str| -> Vec<FileId> { Vec::new() };
        let dir_exists = |_d: &str| false;
        let units = vec![UnitSpec {
            name: SmolStr::new_static("webapp"),
            ecosystem: SmolStr::new_static("jvm"),
            kind: UnitKind::Executable,
            root_dir: ProjectPath::new(""),
            source_roots: vec![ProjectPath::new("webroot")],
            excludes: Vec::new(),
            entries: Vec::new(),
            surface: kndo_model::ApiSurface::Private,
            subpackage_separator: None,
            module_path: None,
            dependencies: Vec::new(),
            tool_invocations: Vec::new(),
            friends: Vec::new(),
            role: Default::default(),
            dep_policy: Default::default(),
        }];
        let ctx = ResolveContext::new(&lookup, &exists, &files, &files, &dir_exists, &units, &[]);
        let from = ProjectPath::new("app/res/templates/welcome.html");
        assert!(matches!(
            lang.resolve_import("/resources/css/app.css", &from, &ctx),
            ImportResolution::Files(v) if v.as_slice() == [FileId(1)]
        ));
        assert!(matches!(
            lang.resolve_import("fragments/layout", &from, &ctx),
            ImportResolution::Files(v) if v.as_slice() == [FileId(2)]
        ));
        assert!(matches!(
            lang.resolve_import("/css/theme.css", &from, &ctx),
            ImportResolution::Files(v) if v.as_slice() == [FileId(3)]
        ));
        assert_eq!(
            lang.resolve_import("/vendor/bootstrap/bootstrap.min.css", &from, &ctx),
            ImportResolution::Unresolved
        );
    }
}
