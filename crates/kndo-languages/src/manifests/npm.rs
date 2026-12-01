use kndo_model::{
    DepScope, DependencySpec, ManifestData, PathAlias, ProjectPath, PublishedSurface, UnitKind,
    UnitSpec,
};
use kndo_syntax::ManifestReader;
use serde_json::Value;
use smol_str::SmolStr;

pub struct NpmManifestReader;

impl ManifestReader for NpmManifestReader {
    fn ecosystem(&self) -> &'static str {
        "npm"
    }

    fn ignored_dirs(&self) -> &'static [&'static str] {
        &[
            "node_modules",
            "dist",
            "build",
            ".next",
            ".nuxt",
            ".turbo",
            ".cache",
        ]
    }

    fn claims(&self, path: &ProjectPath) -> bool {
        matches!(
            path.file_name(),
            "package.json" | "tsconfig.json" | "jsconfig.json"
        )
    }

    fn parse(&self, path: &ProjectPath, content: &[u8]) -> ManifestData {
        match path.file_name() {
            "package.json" => parse_package_json(path, content),
            "tsconfig.json" | "jsconfig.json" => parse_tsconfig_json(path, content),
            _ => ManifestData::default(),
        }
    }
}

fn parse_package_json(path: &ProjectPath, content: &[u8]) -> ManifestData {
    let Ok(val) = serde_json::from_slice::<Value>(content) else {
        return ManifestData::default();
    };
    let mut data = ManifestData::default();
    let root_dir = ProjectPath::new(path.dir());

    let name = val
        .get("name")
        .and_then(Value::as_str)
        .map(SmolStr::new)
        .unwrap_or_else(|| {
            if root_dir.as_str().is_empty() {
                SmolStr::new_static("root")
            } else {
                SmolStr::new(root_dir.file_name())
            }
        });

    let private = val.get("private").and_then(Value::as_bool).unwrap_or(false);
    let mut entries: Vec<ProjectPath> = Vec::new();
    for field in ["main", "module", "types", "typings"] {
        if let Some(p) = val.get(field).and_then(Value::as_str) {
            entries.push(root_dir.join(p));
        }
    }
    if let Some(bin) = val.get("bin") {
        collect_string_paths(&root_dir, bin, &mut entries);
    }
    if let Some(exports) = val.get("exports") {
        collect_string_paths(&root_dir, exports, &mut entries);
    }
    // Map compiled build entrypoints (`dist/index.js`, `build/foo.mjs`) to their source-tree
    // counterparts (`src/index.ts`, `src/foo.ts`, ...) so built packages aren't left rootless.
    let mut mapped_src_entries: Vec<ProjectPath> = Vec::new();
    for e in &entries {
        let rel = if root_dir.as_str().is_empty() {
            e.as_str()
        } else {
            e.as_str()
                .strip_prefix(root_dir.as_str())
                .and_then(|r| r.strip_prefix('/'))
                .unwrap_or(e.as_str())
        };
        if let Some(after_dist) = rel
            .strip_prefix("dist/")
            .or_else(|| rel.strip_prefix("build/"))
            .or_else(|| rel.strip_prefix("lib/"))
        {
            let stem = after_dist
                .strip_suffix(".d.ts")
                .or_else(|| after_dist.strip_suffix(".d.mts"))
                .or_else(|| after_dist.strip_suffix(".d.cts"))
                .or_else(|| after_dist.strip_suffix(".mjs"))
                .or_else(|| after_dist.strip_suffix(".cjs"))
                .or_else(|| after_dist.strip_suffix(".js"))
                .unwrap_or(after_dist);
            for ext in ["ts", "tsx", "js", "jsx", "mts", "mjs"] {
                mapped_src_entries.push(root_dir.join(&format!("src/{stem}.{ext}")));
            }
        }
    }
    entries.extend(mapped_src_entries);
    entries.sort();
    entries.dedup();

    // Parse Node subpath imports (`"imports": { "#alias": "./src/..." }`) as path aliases.
    if let Some(imports_tbl) = val.get("imports").and_then(Value::as_object) {
        for (key, target_val) in imports_tbl {
            let mut targets = Vec::new();
            collect_string_paths(&root_dir, target_val, &mut targets);
            if !targets.is_empty() {
                data.path_aliases.push(PathAlias {
                    prefix: SmolStr::new(key.trim_end_matches('*')),
                    targets,
                });
            }
        }
    }

    let mut dependencies = Vec::new();
    for (field, scope) in [
        ("dependencies", DepScope::Runtime),
        ("peerDependencies", DepScope::Runtime),
        ("devDependencies", DepScope::Dev),
        ("optionalDependencies", DepScope::Optional),
    ] {
        if let Some(obj) = val.get(field).and_then(Value::as_object) {
            for (pkg, ver) in obj {
                let ver_str = ver.as_str().map(SmolStr::new);
                let is_workspace_local = ver_str
                    .as_deref()
                    .is_some_and(|v| v.starts_with("workspace:") || v.starts_with("file:"));
                let eff_scope = if pkg.starts_with("@types/") {
                    DepScope::Ambient
                } else {
                    scope
                };
                dependencies.push(DependencySpec {
                    name: SmolStr::new(pkg),
                    import_names: Vec::new(),
                    version: ver_str,
                    scope: eff_scope,
                    is_workspace_local,
                });
            }
        }
    }

    // Workspaces array or `{ packages: [...] }`.
    if let Some(ws) = val.get("workspaces") {
        let arr = ws
            .as_array()
            .or_else(|| ws.get("packages").and_then(Value::as_array));
        if let Some(items) = arr {
            for item in items {
                if let Some(s) = item.as_str() {
                    data.workspace_members.push(SmolStr::new(s));
                }
            }
        }
    }

    // Script file mentions (e.g. `"build": "node scripts/build.mjs"`).
    if let Some(scripts) = val.get("scripts").and_then(Value::as_object) {
        for cmd in scripts.values().filter_map(Value::as_str) {
            for tok in cmd.split_whitespace() {
                let clean = tok.trim_matches(|c| matches!(c, '\'' | '"' | ';'));
                if clean.ends_with(".ts")
                    || clean.ends_with(".js")
                    || clean.ends_with(".mjs")
                    || clean.ends_with(".cjs")
                {
                    data.launched_files.push(root_dir.join(clean));
                }
            }
        }
    }

    let kind = if val.get("bin").is_some() && val.get("main").is_none() && val.get("exports").is_none()
    {
        UnitKind::Executable
    } else {
        UnitKind::Library
    };

    let published_surface = if entries.is_empty() {
        PublishedSurface::AllExports
    } else {
        PublishedSurface::EntriesOnly
    };
    data.units.push(UnitSpec {
        name,
        ecosystem: SmolStr::new_static("npm"),
        kind,
        root_dir,
        source_roots: Vec::new(),
        excludes: vec![
            SmolStr::new_static("node_modules"),
            SmolStr::new_static("dist"),
            SmolStr::new_static("build"),
        ],
        entries,
        published: !private,
        published_surface,
        subpackage_separator: None,
        module_path: None,
        dependencies,
        friends: Vec::new(),
    });

    data
}

fn collect_string_paths(root_dir: &ProjectPath, val: &Value, out: &mut Vec<ProjectPath>) {
    match val {
        Value::String(s) if !s.contains('*') && !s.ends_with(".json") => {
            out.push(root_dir.join(s));
        }
        Value::Object(map) => {
            for v in map.values() {
                collect_string_paths(root_dir, v, out);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_string_paths(root_dir, v, out);
            }
        }
        _ => {}
    }
}

fn parse_tsconfig_json(path: &ProjectPath, content: &[u8]) -> ManifestData {
    let Ok(raw) = std::str::from_utf8(content) else {
        return ManifestData::default();
    };
    let stripped = strip_jsonc(raw);
    let Ok(val) = serde_json::from_str::<Value>(&stripped) else {
        return ManifestData::default();
    };
    let mut data = ManifestData::default();
    let root_dir = ProjectPath::new(path.dir());
    let Some(opts) = val.get("compilerOptions").and_then(Value::as_object) else {
        return data;
    };
    let base = opts
        .get("baseUrl")
        .and_then(Value::as_str)
        .map(|b| root_dir.join(b))
        .unwrap_or_else(|| root_dir.clone());

    if let Some(paths) = opts.get("paths").and_then(Value::as_object) {
        for (pattern, targets) in paths {
            let Some(arr) = targets.as_array() else {
                continue;
            };
            let resolved: Vec<ProjectPath> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(|t| {
                    let clean = t.trim_end_matches('*').trim_end_matches('/');
                    if clean.is_empty() {
                        base.clone()
                    } else {
                        base.join(clean)
                    }
                })
                .collect();
            if !resolved.is_empty() {
                data.path_aliases.push(PathAlias {
                    prefix: SmolStr::new(pattern),
                    targets: resolved,
                });
            }
        }
    }

    data
}

/// Minimal JSONC comment & trailing-comma stripper for `tsconfig.json`.
fn strip_jsonc(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            out.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i] as char);
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            out.push(b as char);
            i += 1;
        }
    }
    // Remove trailing commas before `}` or `]`.
    let mut clean = String::with_capacity(out.len());
    let chars: Vec<char> = out.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        if ch == ',' {
            let next_non_ws = chars[idx + 1..].iter().find(|c| !c.is_whitespace());
            if matches!(next_non_ws, Some('}' | ']')) {
                continue;
            }
        }
        clean.push(ch);
    }
    clean
}
