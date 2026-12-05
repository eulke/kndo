//! Python ecosystem manifest reader covering official PEP 518 / 621 / 735 `pyproject.toml`.

use kndo_model::{
    ApiSurface, DepScope, DependencySpec, ManifestData, ManifestRole, ProjectPath, UnitKind,
    UnitSpec, WorkspaceDepPolicy,
};
use kndo_syntax::ManifestReader;
use smol_str::SmolStr;
use std::collections::HashMap;

pub struct PythonManifestReader;

impl ManifestReader for PythonManifestReader {
    fn ecosystem(&self) -> &'static str {
        "python"
    }

    fn ignored_dirs(&self) -> &'static [&'static str] {
        &["__pycache__", ".venv", "venv", ".eggs", "build", "dist"]
    }

    fn manifest_filenames(&self) -> &'static [&'static str] {
        &["pyproject.toml"]
    }

    fn claims(&self, path: &ProjectPath) -> bool {
        path.file_name() == "pyproject.toml"
    }

    fn parse(&self, path: &ProjectPath, content: &[u8]) -> ManifestData {
        if path.file_name() != "pyproject.toml" {
            return ManifestData::default();
        }
        let Ok(text) = std::str::from_utf8(content) else {
            return ManifestData::default();
        };
        parse_pyproject(path, text)
    }

    fn parse_workspace(
        &self,
        all_paths: &[ProjectPath],
        read_file: &dyn Fn(&ProjectPath) -> Option<Vec<u8>>,
    ) -> ManifestData {
        let mut data = ManifestData::default();
        for path in all_paths {
            if !self.claims(path) {
                continue;
            }
            if let Some(bytes) = read_file(path) {
                let md = self.parse(path, &bytes);
                data.units.extend(md.units);
                data.path_aliases.extend(md.path_aliases);
                data.launched_files.extend(md.launched_files);
                data.tool_invocations.extend(md.tool_invocations);
                data.workspace_members.extend(md.workspace_members);
                data.incomplete.extend(md.incomplete);
            }
        }

        // Discover `**/__main__.py` entrypoints under each unit's root directory.
        let main_paths: Vec<&ProjectPath> = all_paths
            .iter()
            .filter(|p| p.file_name() == "__main__.py" && !is_non_prod_py_path(p))
            .collect();
        for unit in &mut data.units {
            let root = unit.root_dir.as_str();
            for mp in &main_paths {
                let mps = mp.as_str();
                let inside = root.is_empty()
                    || (mps.starts_with(root) && mps.as_bytes().get(root.len()) == Some(&b'/'));
                if inside && !unit.entries.contains(mp) {
                    unit.entries.push((*mp).clone());
                }
            }
        }

        data
    }

    fn propose_remove_dep(
        &self,
        path: &ProjectPath,
        content: &[u8],
        dep_name: &str,
    ) -> Option<kndo_model::TextEdit> {
        if path.file_name() != "pyproject.toml" {
            return None;
        }
        let text = std::str::from_utf8(content).ok()?;
        remove_pyproject_dep(path, text, dep_name)
    }

    fn validate_manifest(
        &self,
        path: &ProjectPath,
        content: &[u8],
    ) -> Option<Result<&'static str, String>> {
        if path.file_name() != "pyproject.toml" {
            return None;
        }
        let text = match std::str::from_utf8(content) {
            Ok(t) => t,
            Err(e) => return Some(Err(e.to_string())),
        };
        Some(
            toml::from_str::<toml::Value>(text)
                .map(|_| "TOML valid")
                .map_err(|e| e.to_string()),
        )
    }
}

fn is_non_prod_py_path(path: &ProjectPath) -> bool {
    path.as_str().split('/').any(|seg| {
        matches!(
            seg,
            "test" | "tests" | "docs" | "doc" | "examples" | "example"
        )
    })
}

fn remove_pyproject_dep(
    path: &ProjectPath,
    text: &str,
    dep_name: &str,
) -> Option<kndo_model::TextEdit> {
    let target = normalize_pep503(dep_name);
    let mut in_dep_area = false;
    let mut offset = 0usize;
    for raw_line in text.split_inclusive('\n') {
        let start = offset;
        let end = offset + raw_line.len();
        offset = end;
        let trimmed = raw_line.trim();

        if trimmed.starts_with('[') && !trimmed.starts_with("[[") {
            let sec = trimmed
                .trim_start_matches('[')
                .split(']')
                .next()
                .unwrap_or("")
                .trim();
            in_dep_area = sec == "project"
                || sec == "project.optional-dependencies"
                || sec == "dependency-groups";
            continue;
        }
        if !in_dep_area || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // PEP 508 string entry on its own line (`"requests>=2.0",`).
        let uncomma = trimmed.trim_end_matches(',').trim();
        let matches_pep508 = ((uncomma.starts_with('"') && uncomma.ends_with('"'))
            || (uncomma.starts_with('\'') && uncomma.ends_with('\'')))
            && uncomma.len() >= 2
            && parse_pep508_dep(&uncomma[1..uncomma.len() - 1], DepScope::Runtime)
                .is_some_and(|d| normalize_pep503(d.name.as_str()) == target);

        if matches_pep508 {
            let mut candidate = String::with_capacity(text.len());
            candidate.push_str(&text[..start]);
            candidate.push_str(&text[end..]);
            if toml::from_str::<toml::Value>(&candidate).is_ok() {
                return Some(kndo_model::TextEdit {
                    path: path.clone(),
                    span: kndo_model::Span::new(start as u32, end as u32),
                    replacement: String::new(),
                });
            }
        }
    }
    None
}

fn parse_pyproject(path: &ProjectPath, text: &str) -> ManifestData {
    let mut data = ManifestData::default();
    let Ok(val) = toml::from_str::<toml::Value>(text) else {
        return data;
    };
    let root_dir = ProjectPath::new(path.dir());

    let mut name: Option<String> = None;
    let mut dependencies: Vec<DependencySpec> = Vec::new();
    let mut dep_index: HashMap<String, usize> = HashMap::new();
    let mut tool_invocations: Vec<SmolStr> = Vec::new();
    let mut entries: Vec<ProjectPath> = Vec::new();
    let source_roots: Vec<ProjectPath> = Vec::new();
    let mut published = val.get("build-system").is_some();

    // `[build-system].requires` packages are build/tooling invocations.
    if let Some(reqs) = val
        .get("build-system")
        .and_then(|v| v.get("requires"))
        .and_then(|v| v.as_array())
    {
        for item in reqs {
            if let Some(spec) = item.as_str()
                && let Some(dep) = parse_pep508_dep(spec, DepScope::Build)
                && !tool_invocations.contains(&dep.name)
            {
                tool_invocations.push(dep.name);
            }
        }
    }

    // `[tool.<name>]` sections configure external tools (pytest, ruff, mypy, coverage, ...).
    if let Some(tools) = val.get("tool").and_then(|v| v.as_table()) {
        for tool_name in tools.keys() {
            let t = SmolStr::new(tool_name);
            if !tool_invocations.contains(&t) {
                tool_invocations.push(t);
            }
        }
    }

    // PEP 621 `[project]`
    if let Some(proj) = val.get("project").and_then(|v| v.as_table()) {
        if let Some(n) = proj.get("name").and_then(|v| v.as_str()) {
            name = Some(n.to_string());
        }
        if let Some(deps) = proj.get("dependencies").and_then(|v| v.as_array()) {
            for item in deps {
                if let Some(spec) = item.as_str()
                    && let Some(dep) = parse_pep508_dep(spec, DepScope::Runtime)
                {
                    push_python_dep_dedup(&mut dependencies, &mut dep_index, dep);
                }
            }
        }
        if let Some(opt_deps) = proj.get("optional-dependencies").and_then(|v| v.as_table()) {
            for (group, arr) in opt_deps {
                let scope = if is_dev_group(group) {
                    DepScope::Dev
                } else {
                    DepScope::Optional
                };
                if let Some(items) = arr.as_array() {
                    for item in items {
                        if let Some(spec) = item.as_str()
                            && let Some(dep) = parse_pep508_dep(spec, scope)
                        {
                            push_python_dep_dedup(&mut dependencies, &mut dep_index, dep);
                        }
                    }
                }
            }
        }
        // `[project.scripts]` and `[project.gui-scripts]`: `cmd = "pkg.mod:func"`
        for sec in ["scripts", "gui-scripts"] {
            if let Some(tbl) = proj.get(sec).and_then(|v| v.as_table()) {
                for (_, target) in tbl {
                    if let Some(t) = target.as_str()
                        && let Some(ep) = entrypoint_to_path(&root_dir, t)
                    {
                        entries.push(ep);
                    }
                }
            }
        }
    }

    // Dependency groups (PEP 735 `[dependency-groups]`)
    if let Some(groups) = val.get("dependency-groups").and_then(|v| v.as_table()) {
        for (gname, arr) in groups {
            let scope = if is_dev_group(gname) {
                DepScope::Dev
            } else {
                DepScope::Optional
            };
            if let Some(items) = arr.as_array() {
                for item in items {
                    if let Some(spec) = item.as_str()
                        && let Some(dep) = parse_pep508_dep(spec, scope)
                    {
                        push_python_dep_dedup(&mut dependencies, &mut dep_index, dep);
                    }
                }
            }
        }
    }

    // Private classifier check
    if let Some(classifiers) = val
        .get("project")
        .and_then(|v| v.get("classifiers"))
        .and_then(|v| v.as_array())
        && classifiers
            .iter()
            .any(|c| c.as_str().is_some_and(|s| s.starts_with("Private ::")))
    {
        published = false;
    }

    let unit_name = name.unwrap_or_else(|| {
        if root_dir.as_str().is_empty() {
            "root".to_string()
        } else {
            root_dir.file_name().to_string()
        }
    });

    let kind = if published {
        UnitKind::Library
    } else if !entries.is_empty() {
        UnitKind::Executable
    } else {
        UnitKind::Library
    };

    data.units.push(UnitSpec {
        name: SmolStr::new(unit_name),
        ecosystem: SmolStr::new_static("python"),
        kind,
        root_dir,
        source_roots,
        excludes: vec![
            SmolStr::new_static("__pycache__"),
            SmolStr::new_static(".venv"),
            SmolStr::new_static("venv"),
            SmolStr::new_static("build"),
            SmolStr::new_static("dist"),
        ],
        entries,
        surface: if published {
            ApiSurface::AllExports
        } else {
            ApiSurface::Private
        },
        subpackage_separator: Some('.'),
        module_path: None,
        dependencies,
        tool_invocations,
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });

    data
}

fn normalize_pep503(pkg: &str) -> String {
    pkg.to_ascii_lowercase().replace(['-', '.'], "_")
}

fn scope_priority(scope: DepScope) -> u8 {
    match scope {
        DepScope::Runtime => 4,
        DepScope::Optional => 3,
        DepScope::Dev => 2,
        DepScope::Build => 1,
        DepScope::Ambient => 0,
    }
}

fn push_python_dep_dedup(
    deps: &mut Vec<DependencySpec>,
    index: &mut HashMap<String, usize>,
    dep: DependencySpec,
) {
    let key = normalize_pep503(dep.name.as_str());
    if let Some(&idx) = index.get(&key) {
        let existing = &mut deps[idx];
        if existing.scope != DepScope::Ambient
            && dep.scope != DepScope::Ambient
            && scope_priority(dep.scope) > scope_priority(existing.scope)
        {
            existing.scope = dep.scope;
        }
        if existing.version.is_none() {
            existing.version = dep.version;
        }
        return;
    }
    index.insert(key, deps.len());
    deps.push(dep);
}

/// Parse a PEP 508 requirement string (e.g. `"werkzeug[watchdog]>=3.1.0; python_version>='3.9'"`).
fn parse_pep508_dep(spec: &str, scope: DepScope) -> Option<DependencySpec> {
    let before_marker = spec.split(';').next().unwrap_or("").trim();
    if before_marker.is_empty() {
        return None;
    }
    let name_end = before_marker
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_' && c != '.')
        .unwrap_or(before_marker.len());
    let pkg = before_marker[..name_end].trim();
    if pkg.is_empty() {
        return None;
    }
    let rest = before_marker[name_end..].trim();
    let version = rest
        .trim_start_matches(|c: char| {
            c == '[' || c == ']' || c.is_ascii_alphanumeric() || c == ',' || c == '-' || c == '_'
        })
        .trim();
    let version = (!version.is_empty()).then(|| SmolStr::new(version));
    Some(make_python_dep(pkg, version, scope))
}

fn make_python_dep(pkg: &str, version: Option<SmolStr>, scope: DepScope) -> DependencySpec {
    let lower = pkg.to_ascii_lowercase();
    let normalized = lower.replace(['-', '.'], "_");
    let eff_scope = if lower.starts_with("types-") || lower.ends_with("-stubs") {
        DepScope::Ambient
    } else {
        scope
    };
    DependencySpec {
        name: SmolStr::new(pkg),
        import_names: vec![SmolStr::new(&normalized)],
        version,
        scope: eff_scope,
        is_workspace_local: false,
    }
}

fn is_dev_group(group: &str) -> bool {
    let g = group.to_ascii_lowercase();
    g.contains("dev")
        || g.contains("test")
        || g.contains("lint")
        || g.contains("doc")
        || g.contains("type")
        || g == "typing"
}

fn entrypoint_to_path(root_dir: &ProjectPath, target: &str) -> Option<ProjectPath> {
    let module = target.split(':').next()?.trim();
    if module.is_empty() {
        return None;
    }
    let rel = format!("{}.py", module.replace('.', "/"));
    Some(if root_dir.as_str().is_empty() {
        ProjectPath::new(rel)
    } else {
        root_dir.join(&rel)
    })
}
