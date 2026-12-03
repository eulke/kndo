//! Swift Package Manager manifest reader (`Package.swift`).

use kndo_model::{
    DepScope, DependencySpec, ManifestData, ManifestRole, ProjectPath, PublishedSurface, UnitKind,
    UnitSpec, WorkspaceDepPolicy,
};
use kndo_syntax::ManifestReader;
use smol_str::SmolStr;

pub struct SwiftManifestReader;

impl ManifestReader for SwiftManifestReader {
    fn ecosystem(&self) -> &'static str {
        "swift"
    }

    fn ignored_dirs(&self) -> &'static [&'static str] {
        &[".build", ".swiftpm", "DerivedData", "Pods", "Carthage"]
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

fn parse_package_swift(path: &ProjectPath, text: &str) -> ManifestData {
    let mut data = ManifestData::default();
    data.launched_files.push(path.clone());
    let pkg_root = ProjectPath::new(path.dir());
    let clean = strip_swift_comments(text);

    // 1. Parse `.package(url: "...", ...)` / `.package(path: "...", ...)` dependencies.
    let mut pkg_deps: Vec<DependencySpec> = Vec::new();
    for call_body in extract_dot_calls(&clean, ".package") {
        let explicit_name = extract_labeled_string(call_body, "name");
        if let Some(url) = extract_labeled_string(call_body, "url") {
            let repo_name = url
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or(url)
                .trim_end_matches(".git");
            let name = explicit_name.unwrap_or(repo_name);
            if !name.is_empty() {
                let version = extract_labeled_string(call_body, "from")
                    .or_else(|| extract_labeled_string(call_body, "exact"))
                    .map(SmolStr::new);
                let mut import_names = vec![SmolStr::new(name)];
                let compact = name.replace(['-', '_'], "");
                if !compact.is_empty() && compact != name {
                    import_names.push(SmolStr::new(compact));
                }
                pkg_deps.push(DependencySpec {
                    name: SmolStr::new(name),
                    import_names,
                    version,
                    scope: DepScope::Runtime,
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
                pkg_deps.push(DependencySpec {
                    name: SmolStr::new(name),
                    import_names: vec![SmolStr::new(name)],
                    version: None,
                    scope: DepScope::Runtime,
                    is_workspace_local: true,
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

    // 3. Parse `.target(...)`, `.executableTarget(...)`, `.testTarget(...)`.
    let target_specs = [
        (".target", UnitKind::Library),
        (".executableTarget", UnitKind::Executable),
        (".testTarget", UnitKind::Test),
    ];
    for (ctor, kind) in target_specs {
        for call_body in extract_dot_calls(&clean, ctor) {
            let Some(tname) = extract_labeled_string(call_body, "name") else {
                continue;
            };
            let explicit_path = extract_labeled_string(call_body, "path");
            let rel_dir = match explicit_path {
                Some(p) => p.trim_start_matches("./").to_string(),
                None => match kind {
                    UnitKind::Test => format!("Tests/{tname}"),
                    _ => format!("Sources/{tname}"),
                },
            };
            let root_dir = if pkg_root.as_str().is_empty() {
                ProjectPath::new(rel_dir)
            } else {
                pkg_root.join(&rel_dir)
            };
            let is_published = kind == UnitKind::Library
                && (published_targets.is_empty() || published_targets.iter().any(|p| p == tname));

            let mut friends = Vec::new();
            if kind == UnitKind::Test
                && let Some(dep_arr) = extract_labeled_bracket_list(call_body, "dependencies")
            {
                for s in extract_all_quoted_strings(dep_arr) {
                    friends.push(SmolStr::new(s));
                }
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
                entries: Vec::new(),
                published: is_published,
                published_surface: if is_published {
                    PublishedSurface::AllExports
                } else {
                    PublishedSurface::EntriesOnly
                },
                subpackage_separator: Some('.'),
                module_path: None,
                dependencies: if kind == UnitKind::Test {
                    Vec::new()
                } else {
                    pkg_deps.clone()
                },
                tool_invocations: Vec::new(),
                friends,
                role: ManifestRole::Primary,
                dep_policy: WorkspaceDepPolicy::StrictPerUnit,
            });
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
            dependencies: pkg_deps,
            tool_invocations: Vec::new(),
            friends: Vec::new(),
            role: ManifestRole::Primary,
            dep_policy: WorkspaceDepPolicy::StrictPerUnit,
        });
    }

    data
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
    let idx = body.find(&pat)?;
    let rest_start = idx + pat.len();
    let trimmed = body[rest_start..].trim_start();
    let offset = body.len() - trimmed.len();
    if body.as_bytes().get(offset) == Some(&b'[')
        && let Some(close) = find_matching_delim(body, offset, b'[', b']')
    {
        return Some(&body[offset + 1..close]);
    }
    None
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
