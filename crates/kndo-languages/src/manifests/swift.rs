//! Swift Package Manager manifest reader (`Package.swift`).

use kndo_model::{
    DepScope, DependencySpec, ManifestData, ManifestRole, ProjectPath, PublishedSurface, UnitKind,
    UnitSpec, WorkspaceDepPolicy,
};
use kndo_syntax::ManifestReader;
use smol_str::SmolStr;
use std::collections::BTreeMap;

pub struct SwiftManifestReader;

impl ManifestReader for SwiftManifestReader {
    fn ecosystem(&self) -> &'static str {
        "swift"
    }

    fn ignored_dirs(&self) -> &'static [&'static str] {
        &[".build", ".swiftpm", "DerivedData", "Pods", "Carthage"]
    }

    fn manifest_filenames(&self) -> &'static [&'static str] {
        &["Package.swift"]
    }

    fn claims(&self, path: &ProjectPath) -> bool {
        let name = path.file_name();
        name == "Package.swift" || (name.starts_with("Package@swift-") && name.ends_with(".swift"))
    }

    fn parse(&self, path: &ProjectPath, content: &[u8]) -> ManifestData {
        // Version-pinned manifests (`Package@swift-6.0.swift`) are valid SwiftPM entry files,
        // not dead code, without duplicating the targets already defined by `Package.swift`.
        if path.file_name().starts_with("Package@swift-") {
            let mut data = ManifestData::default();
            data.launched_files.push(path.clone());
            return data;
        }
        let Ok(text) = std::str::from_utf8(content) else {
            return ManifestData::default();
        };
        parse_package_swift(path, text)
    }
}

#[derive(Clone)]
struct SwiftPackageDecl {
    name: SmolStr,
    alt_names: Vec<SmolStr>,
    version: Option<SmolStr>,
    is_workspace_local: bool,
}

impl SwiftPackageDecl {
    fn matches_package(&self, query: &str) -> bool {
        self.name.eq_ignore_ascii_case(query)
            || self
                .alt_names
                .iter()
                .any(|alt| alt.eq_ignore_ascii_case(query))
    }

    fn base_import_names(&self) -> Vec<SmolStr> {
        let mut names = vec![self.name.clone()];
        let compact = self.name.replace(['-', '_'], "");
        if !compact.is_empty() && compact != self.name.as_str() {
            names.push(SmolStr::new(compact));
        }
        for alt in &self.alt_names {
            if !names.iter().any(|n| n == alt) {
                names.push(alt.clone());
            }
        }
        names
    }
}

fn parse_package_swift(path: &ProjectPath, text: &str) -> ManifestData {
    let mut data = ManifestData::default();
    data.launched_files.push(path.clone());
    let pkg_root = ProjectPath::new(path.dir());
    let clean = strip_swift_comments(text);

    // 1. Parse `.package(url: "...", ...)` / `.package(path: "...", ...)` declarations.
    let mut pkg_decls: Vec<SwiftPackageDecl> = Vec::new();
    for call_body in extract_dot_calls(&clean, ".package") {
        let explicit_name = extract_labeled_string(call_body, "name");
        let version = extract_labeled_string(call_body, "from")
            .or_else(|| extract_labeled_string(call_body, "exact"))
            .or_else(|| extract_labeled_string(call_body, "branch"))
            .or_else(|| extract_labeled_string(call_body, "revision"))
            .map(SmolStr::new);
        if let Some(url) = extract_labeled_string(call_body, "url") {
            let repo_name = url
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or(url)
                .trim_end_matches(".git");
            let name = explicit_name.unwrap_or(repo_name);
            if !name.is_empty() {
                let mut alt_names = Vec::new();
                if repo_name != name && !repo_name.is_empty() {
                    alt_names.push(SmolStr::new(repo_name));
                }
                pkg_decls.push(SwiftPackageDecl {
                    name: SmolStr::new(name),
                    alt_names,
                    version,
                    is_workspace_local: false,
                });
            }
        } else if let Some(local_path) = extract_labeled_string(call_body, "path") {
            let derived = local_path
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or(local_path);
            let name = explicit_name.unwrap_or(derived);
            if !name.is_empty() {
                let mut alt_names = Vec::new();
                if derived != name && !derived.is_empty() {
                    alt_names.push(SmolStr::new(derived));
                }
                pkg_decls.push(SwiftPackageDecl {
                    name: SmolStr::new(name),
                    alt_names,
                    version: None,
                    is_workspace_local: true,
                });
            }
        } else if let Some(pkg_id) = extract_labeled_string(call_body, "id") {
            let short_id = pkg_id.rsplit('.').next().unwrap_or(pkg_id);
            let name = explicit_name.unwrap_or(short_id);
            if !name.is_empty() {
                let mut alt_names = Vec::new();
                if pkg_id != name {
                    alt_names.push(SmolStr::new(pkg_id));
                }
                pkg_decls.push(SwiftPackageDecl {
                    name: SmolStr::new(name),
                    alt_names,
                    version,
                    is_workspace_local: false,
                });
            }
        }
    }

    // 2. Parse `.library(...)` product names to know which targets are published surface.
    let mut published_targets: Vec<String> = Vec::new();
    for call_body in extract_dot_calls(&clean, ".library") {
        if let Some(t_arr) = extract_labeled_bracket_list(call_body, "targets") {
            for s in extract_all_quoted_strings(t_arr) {
                published_targets.push(s.to_string());
            }
        }
    }

    // 3. Collect target declarations from `targets: [...]` and `contentsOf: [...]` arrays
    //    so nested `.target(name: "...")` entries inside `dependencies: [...]` are never mistaken
    //    for separate target declarations.
    let target_ctors = [
        (".target", TargetRole::Library),
        (".executableTarget", TargetRole::Executable),
        (".testTarget", TargetRole::Test),
        (".macro", TargetRole::Macro),
        (".plugin", TargetRole::Plugin),
        (".binaryTarget", TargetRole::Binary),
        (".systemLibrary", TargetRole::SystemLibrary),
    ];

    let mut raw_targets: Vec<(TargetRole, &str)> = Vec::new();
    for label in ["targets", "contentsOf"] {
        for arr in extract_all_labeled_bracket_lists(&clean, label) {
            for item in split_top_level_items(arr) {
                if let Some((ctor, body)) = parse_leading_dot_call(item)
                    && let Some(&(_, role)) = target_ctors.iter().find(|&&(c, _)| c == ctor)
                {
                    raw_targets.push((role, body));
                }
            }
        }
    }

    let mut pkg_used = vec![false; pkg_decls.len()];
    let mut first_primary_unit: Option<usize> = None;

    for (role, call_body) in raw_targets {
        let Some(tname) = extract_labeled_string(call_body, "name") else {
            continue;
        };
        let explicit_path = extract_labeled_string(call_body, "path");
        let rel_dir = match explicit_path {
            Some(p) => p.trim_start_matches("./").trim_end_matches('/').to_string(),
            None => match role {
                TargetRole::Test => format!("Tests/{tname}"),
                TargetRole::Plugin => format!("Plugins/{tname}"),
                _ => format!("Sources/{tname}"),
            },
        };
        let root_dir = if pkg_root.as_str().is_empty() {
            ProjectPath::new(&rel_dir)
        } else {
            pkg_root.join(&rel_dir)
        };

        let kind = classify_target_kind(role, tname, &rel_dir, pkg_root.as_str());
        let is_published = kind == UnitKind::Library
            && (published_targets.is_empty() || published_targets.iter().any(|p| p == tname));
        let dep_scope = match kind {
            UnitKind::Test | UnitKind::Bench => DepScope::Dev,
            _ => DepScope::Runtime,
        };

        let mut friends: Vec<SmolStr> = Vec::new();
        let mut target_deps: Vec<DependencySpec> = Vec::new();
        let mut pkg_products: BTreeMap<usize, Vec<SmolStr>> = BTreeMap::new();

        if let Some(dep_arr) = extract_labeled_bracket_list(call_body, "dependencies") {
            for item in split_top_level_items(dep_arr) {
                parse_target_dep_item(
                    item,
                    &pkg_decls,
                    dep_scope,
                    &mut pkg_used,
                    &mut pkg_products,
                    &mut target_deps,
                    &mut friends,
                );
            }
        }

        // Materialize per-package DependencySpecs (deduped) with product names in `import_names`.
        for (pkg_idx, prods) in pkg_products {
            let pkg = &pkg_decls[pkg_idx];
            if pkg.is_workspace_local {
                for prod in prods {
                    push_unique(&mut friends, prod.clone());
                    push_dep_unique(
                        &mut target_deps,
                        DependencySpec {
                            name: prod.clone(),
                            import_names: vec![prod],
                            version: None,
                            scope: dep_scope,
                            is_workspace_local: true,
                        },
                    );
                }
                continue;
            }
            let mut import_names = pkg.base_import_names();
            for prod in prods {
                push_unique(&mut import_names, prod);
            }
            push_dep_unique(
                &mut target_deps,
                DependencySpec {
                    name: pkg.name.clone(),
                    import_names,
                    version: pkg.version.clone(),
                    scope: dep_scope,
                    is_workspace_local: false,
                },
            );
        }

        let mut entries = Vec::new();
        if !matches!(kind, UnitKind::Library | UnitKind::Test) {
            entries.push(root_dir.join("main.swift"));
        }

        let unit_idx = data.units.len();
        if first_primary_unit.is_none() && !matches!(kind, UnitKind::Test | UnitKind::Bench) {
            first_primary_unit = Some(unit_idx);
        }

        data.units.push(UnitSpec {
            name: SmolStr::new(tname),
            ecosystem: SmolStr::new_static("swift"),
            kind,
            root_dir,
            source_roots: Vec::new(),
            excludes: vec![
                SmolStr::new_static(".build"),
                SmolStr::new_static(".swiftpm"),
            ],
            entries,
            published: is_published,
            published_surface: if is_published {
                PublishedSurface::AllExports
            } else {
                PublishedSurface::EntriesOnly
            },
            subpackage_separator: Some('.'),
            module_path: None,
            dependencies: target_deps,
            tool_invocations: Vec::new(),
            friends,
            role: ManifestRole::Primary,
            dep_policy: WorkspaceDepPolicy::StrictPerUnit,
        });
    }

    // Attach any top-level `.package(...)` not referenced by any target to the primary target
    // so unused package declarations are still surfaced.
    if let Some(primary_idx) = first_primary_unit.or((!data.units.is_empty()).then_some(0)) {
        for (pkg_idx, pkg) in pkg_decls.iter().enumerate() {
            if !pkg_used[pkg_idx] && !pkg.is_workspace_local {
                push_dep_unique(
                    &mut data.units[primary_idx].dependencies,
                    DependencySpec {
                        name: pkg.name.clone(),
                        import_names: pkg.base_import_names(),
                        version: pkg.version.clone(),
                        scope: DepScope::Runtime,
                        is_workspace_local: false,
                    },
                );
            }
        }
    }

    // Fallback: if Package.swift had no explicit targets parsed, create a root library unit.
    if data.units.is_empty() {
        let pkg_name = extract_labeled_string(&clean, "name").unwrap_or_else(|| {
            if pkg_root.as_str().is_empty() {
                "root"
            } else {
                pkg_root.file_name()
            }
        });
        let deps = pkg_decls
            .into_iter()
            .map(|p| DependencySpec {
                name: p.name.clone(),
                import_names: p.base_import_names(),
                version: p.version,
                scope: DepScope::Runtime,
                is_workspace_local: p.is_workspace_local,
            })
            .collect();
        data.units.push(UnitSpec {
            name: SmolStr::new(pkg_name),
            ecosystem: SmolStr::new_static("swift"),
            kind: UnitKind::Library,
            root_dir: pkg_root,
            source_roots: Vec::new(),
            excludes: vec![
                SmolStr::new_static(".build"),
                SmolStr::new_static(".swiftpm"),
            ],
            entries: Vec::new(),
            published: true,
            published_surface: PublishedSurface::AllExports,
            subpackage_separator: Some('.'),
            module_path: None,
            dependencies: deps,
            tool_invocations: Vec::new(),
            friends: Vec::new(),
            role: ManifestRole::Primary,
            dep_policy: WorkspaceDepPolicy::StrictPerUnit,
        });
    }

    data
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetRole {
    Library,
    Executable,
    Test,
    Macro,
    Plugin,
    Binary,
    SystemLibrary,
}

fn classify_target_kind(role: TargetRole, tname: &str, rel_dir: &str, pkg_root: &str) -> UnitKind {
    match role {
        TargetRole::Test => UnitKind::Test,
        TargetRole::Plugin => UnitKind::Tooling,
        TargetRole::Library
        | TargetRole::Macro
        | TargetRole::Binary
        | TargetRole::SystemLibrary => {
            if tname.ends_with("Benchmarks")
                || rel_dir == "Benchmarks"
                || rel_dir.starts_with("Benchmarks/")
            {
                UnitKind::Bench
            } else {
                UnitKind::Library
            }
        }
        TargetRole::Executable => {
            if tname.ends_with("Benchmarks")
                || tname.ends_with("Benchmark")
                || rel_dir == "Benchmarks"
                || rel_dir.starts_with("Benchmarks/")
                || pkg_root == "Benchmarks"
                || pkg_root.starts_with("Benchmarks/")
            {
                UnitKind::Bench
            } else if rel_dir.starts_with("Examples/") || pkg_root.starts_with("Examples") {
                UnitKind::Example
            } else if rel_dir.starts_with("Tools/") || pkg_root.starts_with("Tools") {
                UnitKind::Tooling
            } else {
                UnitKind::Executable
            }
        }
    }
}

fn parse_target_dep_item(
    item: &str,
    pkg_decls: &[SwiftPackageDecl],
    dep_scope: DepScope,
    pkg_used: &mut [bool],
    pkg_products: &mut BTreeMap<usize, Vec<SmolStr>>,
    target_deps: &mut Vec<DependencySpec>,
    friends: &mut Vec<SmolStr>,
) {
    let trimmed = item.trim();
    if let Some((ctor, body)) = parse_leading_dot_call(trimmed) {
        match ctor {
            ".product" => {
                let Some(prod_name) = extract_labeled_string(body, "name") else {
                    return;
                };
                if let Some(pkg_ref) = extract_labeled_string(body, "package")
                    && let Some(pkg_idx) = pkg_decls.iter().position(|p| p.matches_package(pkg_ref))
                {
                    pkg_used[pkg_idx] = true;
                    let list = pkg_products.entry(pkg_idx).or_default();
                    push_unique(list, SmolStr::new(prod_name));
                    return;
                }
                push_dep_unique(
                    target_deps,
                    DependencySpec {
                        name: SmolStr::new(prod_name),
                        import_names: vec![SmolStr::new(prod_name)],
                        version: None,
                        scope: dep_scope,
                        is_workspace_local: false,
                    },
                );
            }
            ".target" => {
                if let Some(t_name) = extract_labeled_string(body, "name") {
                    push_unique(friends, SmolStr::new(t_name));
                }
            }
            ".byName" => {
                if let Some(name) = extract_labeled_string(body, "name") {
                    record_byname_or_string_dep(
                        name,
                        pkg_decls,
                        dep_scope,
                        pkg_used,
                        pkg_products,
                        friends,
                    );
                }
            }
            _ => {}
        }
    } else if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"'))
        && !inner.is_empty()
    {
        record_byname_or_string_dep(inner, pkg_decls, dep_scope, pkg_used, pkg_products, friends);
    }
}

fn record_byname_or_string_dep(
    name: &str,
    pkg_decls: &[SwiftPackageDecl],
    _dep_scope: DepScope,
    pkg_used: &mut [bool],
    pkg_products: &mut BTreeMap<usize, Vec<SmolStr>>,
    friends: &mut Vec<SmolStr>,
) {
    if let Some(pkg_idx) = pkg_decls.iter().position(|p| p.matches_package(name)) {
        pkg_used[pkg_idx] = true;
        let list = pkg_products.entry(pkg_idx).or_default();
        push_unique(list, SmolStr::new(name));
    } else {
        push_unique(friends, SmolStr::new(name));
    }
}

fn push_unique(list: &mut Vec<SmolStr>, val: SmolStr) {
    if !list.iter().any(|x| x == &val) {
        list.push(val);
    }
}

fn push_dep_unique(deps: &mut Vec<DependencySpec>, spec: DependencySpec) {
    if let Some(existing) = deps.iter_mut().find(|d| d.name == spec.name) {
        for imp in spec.import_names {
            push_unique(&mut existing.import_names, imp);
        }
        if existing.version.is_none() {
            existing.version = spec.version;
        }
        return;
    }
    deps.push(spec);
}

fn parse_leading_dot_call(item: &str) -> Option<(&str, &str)> {
    let trimmed = item.trim();
    if !trimmed.starts_with('.') {
        return None;
    }
    let open = trimmed.find('(')?;
    let ctor = trimmed[..open].trim();
    if !ctor[1..]
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    let close = find_matching_delim(trimmed, open, b'(', b')')?;
    Some((ctor, &trimmed[open + 1..close]))
}

fn split_top_level_items(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut in_str = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b'[' => bracket_depth += 1,
                b']' => bracket_depth = bracket_depth.saturating_sub(1),
                b'{' => brace_depth += 1,
                b'}' => brace_depth = brace_depth.saturating_sub(1),
                b',' if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 => {
                    let piece = s[start..i].trim();
                    if !piece.is_empty() {
                        out.push(piece);
                    }
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn strip_swift_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut in_str = false;
    while i < bytes.len() {
        if in_str {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 1;
                let next = src[i..].chars().next().unwrap();
                out.push(next);
                i += next.len_utf8();
                continue;
            }
            if bytes[i] == b'"' {
                in_str = false;
            }
            i += ch.len_utf8();
            continue;
        }
        if bytes[i] == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
        } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn extract_dot_calls<'a>(src: &'a str, needle: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let bytes = src.as_bytes();
    let mut start = 0;
    while let Some(pos) = src[start..].find(needle) {
        let abs = start + pos;
        let after = abs + needle.len();
        // Ensure exact call name followed by optional whitespace and `(`.
        let mut cur = after;
        while cur < bytes.len() && bytes[cur].is_ascii_whitespace() {
            cur += 1;
        }
        if cur < bytes.len()
            && bytes[cur] == b'('
            && let Some(close) = find_matching_delim(src, cur, b'(', b')')
        {
            out.push(&src[cur + 1..close]);
            start = close + 1;
            continue;
        }
        start = after;
    }
    out
}

fn find_matching_delim(src: &str, open_pos: usize, open: u8, close: u8) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut i = open_pos;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
        } else if b == b'"' {
            in_str = true;
        } else if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn extract_labeled_string<'a>(body: &'a str, label: &str) -> Option<&'a str> {
    let pat = format!("{label}:");
    let mut pos = 0;
    let bytes = body.as_bytes();
    while let Some(idx) = body[pos..].find(&pat) {
        let abs = pos + idx;
        // Must be at word boundary (start, comma, whitespace, or `(`).
        if abs > 0 {
            let prev = bytes[abs - 1];
            if prev.is_ascii_alphanumeric() || prev == b'_' {
                pos = abs + pat.len();
                continue;
            }
        }
        let rest = body[abs + pat.len()..].trim_start();
        if let Some(after_q) = rest.strip_prefix('"')
            && let Some(end) = after_q.find('"')
        {
            return Some(&after_q[..end]);
        }
        pos = abs + pat.len();
    }
    None
}

fn extract_labeled_bracket_list<'a>(body: &'a str, label: &str) -> Option<&'a str> {
    let pat = format!("{label}:");
    let mut pos = 0;
    let bytes = body.as_bytes();
    while let Some(idx) = body[pos..].find(&pat) {
        let abs = pos + idx;
        if abs > 0 {
            let prev = bytes[abs - 1];
            if prev.is_ascii_alphanumeric() || prev == b'_' {
                pos = abs + pat.len();
                continue;
            }
        }
        let rest_start = abs + pat.len();
        let trimmed = body[rest_start..].trim_start();
        let offset = body.len() - trimmed.len();
        if body.as_bytes().get(offset) == Some(&b'[')
            && let Some(close) = find_matching_delim(body, offset, b'[', b']')
        {
            return Some(&body[offset + 1..close]);
        }
        pos = abs + pat.len();
    }
    None
}

fn extract_all_labeled_bracket_lists<'a>(body: &'a str, label: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let pat = format!("{label}:");
    let mut pos = 0;
    let bytes = body.as_bytes();
    while let Some(idx) = body[pos..].find(&pat) {
        let abs = pos + idx;
        if abs > 0 {
            let prev = bytes[abs - 1];
            if prev.is_ascii_alphanumeric() || prev == b'_' {
                pos = abs + pat.len();
                continue;
            }
        }
        let rest_start = abs + pat.len();
        let trimmed = body[rest_start..].trim_start();
        let offset = body.len() - trimmed.len();
        if body.as_bytes().get(offset) == Some(&b'[')
            && let Some(close) = find_matching_delim(body, offset, b'[', b']')
        {
            out.push(&body[offset + 1..close]);
            pos = close + 1;
            continue;
        }
        pos = abs + pat.len();
    }
    out
}

fn extract_all_quoted_strings(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(start) = rest.find('"') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('"') else {
            break;
        };
        out.push(&after[..end]);
        rest = &after[end + 1..];
    }
    out
}
