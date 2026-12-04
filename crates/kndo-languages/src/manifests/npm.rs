use kndo_model::{
    DepScope, DependencySpec, ManifestData, ManifestRole, PathAlias, ProjectPath, PublishedSurface,
    UnitKind, UnitSpec, WorkspaceDepPolicy,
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

    fn manifest_filenames(&self) -> &'static [&'static str] {
        &[
            "package.json",
            "tsconfig.json",
            "jsconfig.json",
            "pnpm-workspace.yaml",
        ]
    }

    fn claims(&self, path: &ProjectPath) -> bool {
        matches!(
            path.file_name(),
            "package.json" | "tsconfig.json" | "jsconfig.json" | "pnpm-workspace.yaml"
        )
    }

    fn parse(&self, path: &ProjectPath, content: &[u8]) -> ManifestData {
        match path.file_name() {
            "package.json" => parse_package_json(path, content),
            "tsconfig.json" | "jsconfig.json" => parse_tsconfig_json(path, content),
            "pnpm-workspace.yaml" => parse_pnpm_workspace(content),
            _ => ManifestData::default(),
        }
    }

    fn propose_remove_dep(
        &self,
        path: &ProjectPath,
        content: &[u8],
        dep_name: &str,
    ) -> Option<kndo_model::TextEdit> {
        if path.file_name() != "package.json" {
            return None;
        }
        let text = std::str::from_utf8(content).ok()?;
        remove_package_json_dep(path, text, dep_name)
    }

    fn validate_manifest(
        &self,
        path: &ProjectPath,
        content: &[u8],
    ) -> Option<Result<&'static str, String>> {
        if path.file_name() != "package.json" {
            return None;
        }
        Some(
            serde_json::from_slice::<Value>(content)
                .map(|_| "JSON valid")
                .map_err(|e| e.to_string()),
        )
    }
}

fn remove_package_json_dep(
    path: &ProjectPath,
    text: &str,
    dep_name: &str,
) -> Option<kndo_model::TextEdit> {
    let needle = format!("\"{dep_name}\"");
    let mut in_dep_section = false;
    let mut brace_depth: i32 = 0;
    let mut prev_non_empty: Option<(usize, usize)> = None;

    let mut offset = 0usize;
    for raw_line in text.split_inclusive('\n') {
        let line_start = offset;
        let line_end = offset + raw_line.len();
        offset = line_end;
        let trimmed = raw_line.trim();

        if !in_dep_section {
            if (trimmed.starts_with("\"dependencies\"")
                || trimmed.starts_with("\"devDependencies\"")
                || trimmed.starts_with("\"peerDependencies\"")
                || trimmed.starts_with("\"optionalDependencies\""))
                && trimmed.contains('{')
            {
                in_dep_section = true;
                brace_depth = 1;
                prev_non_empty = None;
            }
            continue;
        }

        // Check if this line declares `dep_name`.
        if brace_depth == 1
            && let Some(rest) = trimmed.strip_prefix(&needle)
            && rest.trim_start().starts_with(':')
        {
            let has_trailing_comma = trimmed.ends_with(',');
            let (edit_start, edit_end, replacement) = if !has_trailing_comma
                && let Some((p_start, p_end)) = prev_non_empty
                && let Some(comma_rel) = text[p_start..p_end].rfind(',')
            {
                let comma_abs = p_start + comma_rel;
                (comma_abs, line_end, "\n".to_string())
            } else {
                (line_start, line_end, String::new())
            };

            let mut candidate = String::with_capacity(text.len());
            candidate.push_str(&text[..edit_start]);
            candidate.push_str(&replacement);
            candidate.push_str(&text[edit_end..]);
            if serde_json::from_str::<Value>(&candidate).is_ok() {
                return Some(kndo_model::TextEdit {
                    path: path.clone(),
                    span: kndo_model::Span::new(edit_start as u32, edit_end as u32),
                    replacement,
                });
            }
            return None;
        }

        for b in trimmed.bytes() {
            match b {
                b'{' => brace_depth += 1,
                b'}' => brace_depth -= 1,
                _ => {}
            }
        }
        if brace_depth <= 0 {
            in_dep_section = false;
            prev_non_empty = None;
        } else if !trimmed.is_empty() {
            prev_non_empty = Some((line_start, line_end));
        }
    }
    None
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
    let mut raw_entries: Vec<ProjectPath> = Vec::new();
    let pkg_name_explicit = val
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());

    // Collect root entrypoint `.` from `exports` first so root imports (`import ... from 'vite'`)
    // never get shadowed alphabetically by subpath exports (`./client` -> `client.d.ts`).
    if let Some(exports) = val.get("exports") {
        if let Some(obj) = exports.as_object() {
            let is_subpath_map = obj.keys().any(|k| k.starts_with('.'));
            if is_subpath_map {
                if let Some(dot_val) = obj.get(".") {
                    collect_condition_paths(&root_dir, dot_val, &mut raw_entries);
                }
            } else {
                collect_condition_paths(&root_dir, exports, &mut raw_entries);
            }
        } else {
            collect_condition_paths(&root_dir, exports, &mut raw_entries);
        }
    }
    for field in ["main", "module", "types", "typings"] {
        if let Some(p) = val.get(field).and_then(Value::as_str) {
            raw_entries.push(root_dir.join(p));
        }
    }
    if let Some(exports) = val.get("exports")
        && let Some(obj) = exports.as_object()
        && obj.keys().any(|k| k.starts_with('.'))
    {
        for (sub_key, sub_val) in obj {
            if sub_key != "." {
                collect_condition_paths(&root_dir, sub_val, &mut raw_entries);
            }
        }
    }
    if let Some(bin) = val.get("bin") {
        collect_condition_paths(&root_dir, bin, &mut raw_entries);
    }

    // Preserve insertion order while deduplicating, and expand compiled `dist/`/`build/`/`lib/`
    // (or root `./index.js`) targets to their `src/` counterparts right alongside them.
    let mut entries: Vec<ProjectPath> = Vec::with_capacity(raw_entries.len());
    for e in raw_entries {
        push_unique_path(&mut entries, e.clone());
        for mapped in map_compiled_entry_to_src(&root_dir, &e) {
            push_unique_path(&mut entries, mapped);
        }
    }

    // Emit `PathAlias` rules for `exports` subpaths of named workspace packages (`zod/v4/core`,
    // `zod/v4/locales/*`, `vite/module-runner`, ...) prioritizing custom source conditions
    // (`@zod/source`, `source`, `development`, ...) over compiled `dist/` targets.
    if let Some(pkg) = pkg_name_explicit
        && let Some(exports) = val.get("exports")
    {
        if let Some(obj) = exports.as_object() {
            let is_subpath_map = obj.keys().any(|k| k.starts_with('.'));
            if is_subpath_map {
                for (sub_key, sub_val) in obj {
                    if sub_val.is_null() || sub_key == "./package.json" {
                        continue;
                    }
                    let prefix = if sub_key == "." {
                        pkg.to_string()
                    } else if let Some(rest) = sub_key.strip_prefix("./") {
                        format!("{pkg}/{rest}")
                    } else {
                        continue;
                    };
                    let targets =
                        collect_export_alias_targets(&root_dir, sub_val, sub_key.contains('*'));
                    if !targets.is_empty() {
                        data.path_aliases.push(PathAlias {
                            prefix: SmolStr::new(prefix),
                            targets,
                        });
                    }
                }
            } else {
                let targets = collect_export_alias_targets(&root_dir, exports, false);
                if !targets.is_empty() {
                    data.path_aliases.push(PathAlias {
                        prefix: SmolStr::new(pkg),
                        targets,
                    });
                }
            }
        } else {
            let targets = collect_export_alias_targets(&root_dir, exports, false);
            if !targets.is_empty() {
                data.path_aliases.push(PathAlias {
                    prefix: SmolStr::new(pkg),
                    targets,
                });
            }
        }
    }

    // Parse Node subpath imports (`"imports": { "#alias": "./src/...", "#types/*": "./types/*" }`).
    if let Some(imports_tbl) = val.get("imports").and_then(Value::as_object) {
        for (key, target_val) in imports_tbl {
            let targets = collect_export_alias_targets(&root_dir, target_val, key.contains('*'));
            if !targets.is_empty() {
                data.path_aliases.push(PathAlias {
                    prefix: SmolStr::new(key),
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

    // Script file mentions (e.g. `"build": "node scripts/build.mjs"`) and invoked CLI tools.
    let mut tool_invocations: Vec<SmolStr> = Vec::new();
    let mut push_tool = |name: &str| {
        if name.is_empty() {
            return;
        }
        let s = SmolStr::new(name);
        if !tool_invocations.contains(&s) {
            tool_invocations.push(s);
        }
    };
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
            for bin in extract_script_tools(cmd) {
                push_tool(&bin);
                for mapped in npm_cli_to_packages(&bin) {
                    push_tool(mapped);
                }
            }
        }
    }
    // Top-level tool configuration blocks in `package.json`.
    for (key, pkg) in [
        ("eslintConfig", "eslint"),
        ("prettier", "prettier"),
        ("babel", "@babel/core"),
        ("postcss", "postcss"),
        ("lint-staged", "lint-staged"),
        ("husky", "husky"),
        ("simple-git-hooks", "simple-git-hooks"),
        ("browserslist", "browserslist"),
        ("jest", "jest"),
        ("stylelint", "stylelint"),
        ("commitlint", "@commitlint/cli"),
        ("ava", "ava"),
        ("nyc", "nyc"),
        ("c8", "c8"),
    ] {
        if val.get(key).is_some() {
            push_tool(pkg);
        }
    }

    let kind =
        if val.get("bin").is_some() && val.get("main").is_none() && val.get("exports").is_none() {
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
        tool_invocations,
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::InheritRootDevDeps,
    });

    data
}

fn push_unique_path(out: &mut Vec<ProjectPath>, path: ProjectPath) {
    if !out.contains(&path) {
        out.push(path);
    }
}

fn is_source_condition(key: &str) -> bool {
    key == "source" || key == "development" || key.ends_with("/source") || key.ends_with(":source")
}

fn condition_rank(key: &str) -> u8 {
    if is_source_condition(key) {
        0
    } else if matches!(key, "import" | "module" | "default") {
        1
    } else if matches!(key, "require" | "node" | "browser") {
        2
    } else if matches!(key, "types" | "typings") {
        3
    } else {
        4
    }
}

fn collect_condition_paths(root_dir: &ProjectPath, val: &Value, out: &mut Vec<ProjectPath>) {
    match val {
        Value::String(s) if !s.contains('*') && !s.ends_with(".json") => {
            out.push(root_dir.join(s));
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by_key(|k| (condition_rank(k.as_str()), k.as_str()));
            for k in keys {
                if let Some(v) = map.get(k) {
                    collect_condition_paths(root_dir, v, out);
                }
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_condition_paths(root_dir, v, out);
            }
        }
        _ => {}
    }
}

fn collect_wildcard_condition_paths(
    root_dir: &ProjectPath,
    val: &Value,
    out: &mut Vec<ProjectPath>,
) {
    match val {
        Value::String(s) => {
            let clean = s.trim_end_matches('*').trim_end_matches('/');
            let p = if clean.is_empty() || clean == "." {
                root_dir.clone()
            } else {
                root_dir.join(clean)
            };
            push_unique_path(out, p);
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by_key(|k| (condition_rank(k.as_str()), k.as_str()));
            for k in keys {
                if let Some(v) = map.get(k) {
                    collect_wildcard_condition_paths(root_dir, v, out);
                }
            }
        }
        Value::Array(arr) => {
            for v in arr {
                collect_wildcard_condition_paths(root_dir, v, out);
            }
        }
        _ => {}
    }
}

fn collect_export_alias_targets(
    root_dir: &ProjectPath,
    val: &Value,
    is_wildcard: bool,
) -> Vec<ProjectPath> {
    if is_wildcard {
        let mut out = Vec::new();
        collect_wildcard_condition_paths(root_dir, val, &mut out);
        return out;
    }
    let mut raw = Vec::new();
    collect_condition_paths(root_dir, val, &mut raw);
    let mut out = Vec::with_capacity(raw.len());
    for p in raw {
        push_unique_path(&mut out, p.clone());
        for mapped in map_compiled_entry_to_src(root_dir, &p) {
            push_unique_path(&mut out, mapped);
        }
    }
    out
}

fn map_compiled_entry_to_src(root_dir: &ProjectPath, e: &ProjectPath) -> Vec<ProjectPath> {
    let rel = if root_dir.as_str().is_empty() {
        e.as_str()
    } else {
        e.as_str()
            .strip_prefix(root_dir.as_str())
            .and_then(|r| r.strip_prefix('/'))
            .unwrap_or(e.as_str())
    };
    let mut mapped = Vec::new();
    let candidate_rel = rel
        .strip_prefix("dist/")
        .or_else(|| rel.strip_prefix("build/"))
        .or_else(|| rel.strip_prefix("lib/"));
    if let Some(after_dist) = candidate_rel {
        let stem = strip_js_dts_ext(after_dist);
        for ext in ["ts", "tsx", "js", "jsx", "mts", "mjs"] {
            mapped.push(root_dir.join(&format!("src/{stem}.{ext}")));
        }
    } else if !rel.starts_with("src/")
        && (rel.ends_with(".js")
            || rel.ends_with(".mjs")
            || rel.ends_with(".cjs")
            || rel.ends_with(".d.ts")
            || rel.ends_with(".d.mts")
            || rel.ends_with(".d.cts"))
    {
        let stem = strip_js_dts_ext(rel);
        for ext in ["ts", "tsx", "mts", "cts"] {
            mapped.push(root_dir.join(&format!("src/{stem}.{ext}")));
        }
    }
    mapped
}

fn strip_js_dts_ext(s: &str) -> &str {
    s.strip_suffix(".d.ts")
        .or_else(|| s.strip_suffix(".d.mts"))
        .or_else(|| s.strip_suffix(".d.cts"))
        .or_else(|| s.strip_suffix(".mjs"))
        .or_else(|| s.strip_suffix(".cjs"))
        .or_else(|| s.strip_suffix(".js"))
        .unwrap_or(s)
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

    // Record non-relative `extends` packages (e.g. `"@tsconfig/node20/tsconfig.json"`).
    if let Some(ext) = val.get("extends") {
        let mut specs: Vec<&str> = Vec::new();
        if let Some(s) = ext.as_str() {
            specs.push(s);
        } else if let Some(arr) = ext.as_array() {
            specs.extend(arr.iter().filter_map(Value::as_str));
        }
        for spec in specs {
            if let Some(pkg) = npm_package_from_specifier(spec) {
                data.tool_invocations
                    .push((root_dir.clone(), SmolStr::new(pkg)));
            }
        }
    }

    let Some(opts) = val.get("compilerOptions").and_then(Value::as_object) else {
        return data;
    };
    if let Some(types) = opts.get("types").and_then(Value::as_array) {
        for t in types.iter().filter_map(Value::as_str) {
            if !t.is_empty() {
                data.tool_invocations
                    .push((root_dir.clone(), SmolStr::new(t)));
            }
        }
    }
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

fn parse_pnpm_workspace(content: &[u8]) -> ManifestData {
    let mut data = ManifestData::default();
    let Ok(text) = std::str::from_utf8(content) else {
        return data;
    };
    let mut in_packages = false;
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("");
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !line.starts_with(' ') && !line.starts_with('\t') {
            in_packages = trimmed == "packages:";
            continue;
        }
        if in_packages && let Some(item) = trimmed.strip_prefix('-') {
            let clean = item.trim().trim_matches(|c| c == '\'' || c == '"');
            if !clean.is_empty() && !clean.starts_with('!') {
                data.workspace_members.push(SmolStr::new(clean));
            }
        }
    }
    data
}

fn npm_package_from_specifier(spec: &str) -> Option<&str> {
    if spec.starts_with('.') || spec.starts_with('/') || spec.is_empty() {
        return None;
    }
    if let Some(rest) = spec.strip_prefix('@') {
        let (scope, after) = rest.split_once('/')?;
        let pkg = after.split('/').next()?;
        let len = 1 + scope.len() + 1 + pkg.len();
        Some(&spec[..len])
    } else {
        spec.split('/').next()
    }
}

/// Extract CLI executable names invoked in a `package.json#scripts` command string.
fn extract_script_tools(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let normalized = cmd
        .replace("&&", "\n")
        .replace("||", "\n")
        .replace([';', '|'], "\n");
    for segment in normalized.lines() {
        let mut tokens = segment.split_whitespace().peekable();
        while let Some(raw) = tokens.next() {
            let tok = raw.trim_matches(|c| matches!(c, '\'' | '"' | '(' | ')'));
            if tok.is_empty() || tok.contains('=') || tok.starts_with('-') {
                continue;
            }
            // Skip shell wrappers / package-manager runners and inspect the delegated binary.
            if matches!(
                tok,
                "env"
                    | "cross-env"
                    | "npx"
                    | "pnpx"
                    | "bunx"
                    | "exec"
                    | "time"
                    | "sh"
                    | "bash"
                    | "node"
            ) {
                if tok == "cross-env" {
                    out.push("cross-env".to_string());
                }
                continue;
            }
            if matches!(tok, "pnpm" | "npm" | "yarn" | "bun") {
                if let Some(&next) = tokens.peek() {
                    if matches!(next, "exec" | "dlx" | "x") {
                        tokens.next();
                        continue;
                    }
                    if matches!(next, "run" | "run-script" | "-r" | "--filter" | "-F" | "-C") {
                        // Invoking another workspace script, not an external CLI binary.
                        break;
                    }
                }
                break;
            }
            if tok.contains('/') || tok.contains('\\') {
                // Path-based invocation like `./scripts/foo.mjs` or `node_modules/.bin/tsc`
                if let Some(bin) = tok.rsplit(['/', '\\']).next()
                    && !bin.contains('.')
                {
                    out.push(bin.to_string());
                }
            } else {
                out.push(tok.to_string());
            }
            break;
        }
    }
    out
}

fn npm_cli_to_packages(bin: &str) -> &'static [&'static str] {
    match bin {
        "tsc" | "tsserver" => &["typescript"],
        "biome" => &["@biomejs/biome"],
        "playwright" => &["@playwright/test", "playwright"],
        "changeset" => &["@changesets/cli"],
        "attw" => &["@arethetypeswrong/cli"],
        "commitlint" => &["@commitlint/cli"],
        "run-p" | "run-s" | "npm-run-all" => &["npm-run-all", "npm-run-all2"],
        "storybook" | "sb" => &["storybook", "@storybook/cli"],
        "babel" => &["@babel/cli", "@babel/core"],
        "postcss" => &["postcss-cli", "postcss"],
        "ng" => &["@angular/cli"],
        "nest" => &["@nestjs/cli"],
        "prisma" => &["prisma"],
        "svelte-check" => &["svelte-check"],
        "svelte-kit" => &["@sveltejs/kit"],
        "vue-tsc" => &["vue-tsc"],
        "nuxt" | "nuxi" => &["nuxt", "nuxi"],
        "next" => &["next"],
        "astro" => &["astro"],
        "turbo" => &["turbo"],
        "nx" => &["nx"],
        "lerna" => &["lerna"],
        "cypress" => &["cypress"],
        "esbuild" => &["esbuild"],
        "rollup" => &["rollup"],
        "webpack" => &["webpack", "webpack-cli"],
        _ => &[],
    }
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
