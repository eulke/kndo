//! Python ecosystem manifest reader covering `pyproject.toml` (PEP 621 / Poetry / Hatch / uv),
//! `requirements*.txt`, and `setup.cfg`.

use kndo_model::{
    DepScope, DependencySpec, ManifestData, ManifestRole, ProjectPath, PublishedSurface, UnitKind,
    UnitSpec, WorkspaceDepPolicy,
};
use kndo_syntax::ManifestReader;
use smol_str::SmolStr;

pub struct PythonManifestReader;

impl ManifestReader for PythonManifestReader {
    fn ecosystem(&self) -> &'static str {
        "python"
    }

    fn ignored_dirs(&self) -> &'static [&'static str] {
        &[
            "__pycache__",
            ".venv",
            "venv",
            ".tox",
            ".mypy_cache",
            ".pytest_cache",
            ".ruff_cache",
            ".eggs",
            "build",
            "dist",
        ]
    }

    fn manifest_filenames(&self) -> &'static [&'static str] {
        &["pyproject.toml", "setup.cfg", "requirements.txt"]
    }

    fn claims(&self, path: &ProjectPath) -> bool {
        let name = path.file_name();
        name == "pyproject.toml"
            || name == "setup.cfg"
            || (name.starts_with("requirements") && name.ends_with(".txt"))
    }

    fn parse(&self, path: &ProjectPath, content: &[u8]) -> ManifestData {
        let Ok(text) = std::str::from_utf8(content) else {
            return ManifestData::default();
        };
        let name = path.file_name();
        if name == "pyproject.toml" {
            parse_pyproject(path, text)
        } else if name == "setup.cfg" {
            parse_setup_cfg(path, text)
        } else {
            parse_requirements_txt(path, text)
        }
    }

    fn propose_remove_dep(
        &self,
        path: &ProjectPath,
        content: &[u8],
        dep_name: &str,
    ) -> Option<kndo_model::TextEdit> {
        let text = std::str::from_utf8(content).ok()?;
        let name = path.file_name();
        if name == "pyproject.toml" {
            remove_pyproject_dep(path, text, dep_name)
        } else if name.starts_with("requirements") && name.ends_with(".txt") {
            remove_requirements_dep(path, text, dep_name)
        } else {
            None
        }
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

fn remove_requirements_dep(
    path: &ProjectPath,
    text: &str,
    dep_name: &str,
) -> Option<kndo_model::TextEdit> {
    let target = dep_name.to_ascii_lowercase().replace('-', "_");
    let mut offset = 0usize;
    for raw_line in text.split_inclusive('\n') {
        let start = offset;
        let end = offset + raw_line.len();
        offset = end;
        let clean = raw_line.split('#').next().unwrap_or("").trim();
        if let Some(dep) = parse_pep508_dep(clean, DepScope::Runtime)
            && dep.name.to_ascii_lowercase().replace('-', "_") == target
        {
            return Some(kndo_model::TextEdit {
                path: path.clone(),
                span: kndo_model::Span::new(start as u32, end as u32),
                replacement: String::new(),
            });
        }
    }
    None
}

fn remove_pyproject_dep(
    path: &ProjectPath,
    text: &str,
    dep_name: &str,
) -> Option<kndo_model::TextEdit> {
    let target = dep_name.to_ascii_lowercase().replace('-', "_");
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
                || sec == "dependency-groups"
                || sec.starts_with("tool.poetry.") && sec.ends_with("dependencies");
            continue;
        }
        if !in_dep_area || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // Case 1: PEP 508 string entry on its own line (`"requests>=2.0",`).
        let uncomma = trimmed.trim_end_matches(',').trim();
        let matches_pep508 = ((uncomma.starts_with('"') && uncomma.ends_with('"'))
            || (uncomma.starts_with('\'') && uncomma.ends_with('\'')))
            && uncomma.len() >= 2
            && parse_pep508_dep(&uncomma[1..uncomma.len() - 1], DepScope::Runtime)
                .is_some_and(|d| d.name.to_ascii_lowercase().replace('-', "_") == target);
        // Case 2: Poetry key (`requests = "^2.0"`).
        let matches_poetry = trimmed.split_once('=').is_some_and(|(lhs, _)| {
            lhs.trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_ascii_lowercase()
                .replace('-', "_")
                == target
        });

        if matches_pep508 || matches_poetry {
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
    let mut tool_invocations: Vec<SmolStr> = Vec::new();
    let mut entries: Vec<ProjectPath> = Vec::new();
    let mut source_roots: Vec<ProjectPath> = Vec::new();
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
                    dependencies.push(dep);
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
                            dependencies.push(dep);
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

    // Poetry `[tool.poetry]`
    if let Some(poetry) = val
        .get("tool")
        .and_then(|v| v.get("poetry"))
        .and_then(|v| v.as_table())
    {
        if name.is_none()
            && let Some(n) = poetry.get("name").and_then(|v| v.as_str())
        {
            name = Some(n.to_string());
        }
        if let Some(deps) = poetry.get("dependencies").and_then(|v| v.as_table()) {
            for (pkg, v) in deps {
                if pkg.eq_ignore_ascii_case("python") {
                    continue;
                }
                let version = v
                    .as_str()
                    .or_else(|| v.get("version").and_then(|s| s.as_str()))
                    .map(SmolStr::new);
                dependencies.push(make_python_dep(pkg, version, DepScope::Runtime));
            }
        }
        if let Some(groups) = poetry.get("group").and_then(|v| v.as_table()) {
            for (gname, gtbl) in groups {
                let scope = if is_dev_group(gname) {
                    DepScope::Dev
                } else {
                    DepScope::Optional
                };
                if let Some(deps) = gtbl.get("dependencies").and_then(|v| v.as_table()) {
                    for (pkg, v) in deps {
                        let version = v
                            .as_str()
                            .or_else(|| v.get("version").and_then(|s| s.as_str()))
                            .map(SmolStr::new);
                        dependencies.push(make_python_dep(pkg, version, scope));
                    }
                }
            }
        }
    }

    // Hatch source roots: `[tool.hatch.build.targets.wheel] packages = ["src/flask"]`
    if let Some(pkgs) = val
        .get("tool")
        .and_then(|v| v.get("hatch"))
        .and_then(|v| v.get("build"))
        .and_then(|v| v.get("targets"))
        .and_then(|v| v.get("wheel"))
        .and_then(|v| v.get("packages"))
        .and_then(|v| v.as_array())
    {
        for p in pkgs {
            if let Some(s) = p.as_str() {
                let parent = ProjectPath::new(s).dir().to_string();
                let sr = if parent.is_empty() {
                    root_dir.clone()
                } else {
                    root_dir.join(&parent)
                };
                if !source_roots.contains(&sr) {
                    source_roots.push(sr);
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
                        dependencies.push(dep);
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
        published,
        published_surface: if published {
            PublishedSurface::AllExports
        } else {
            PublishedSurface::EntriesOnly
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

fn parse_requirements_txt(path: &ProjectPath, text: &str) -> ManifestData {
    let mut data = ManifestData::default();
    let root_dir = ProjectPath::new(path.dir());
    let scope = if path.file_name().contains("dev") || path.file_name().contains("test") {
        DepScope::Dev
    } else {
        DepScope::Runtime
    };

    let mut dependencies = Vec::new();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() || line.starts_with('-') {
            continue;
        }
        if let Some(dep) = parse_pep508_dep(line, scope) {
            dependencies.push(dep);
        }
    }

    if !dependencies.is_empty() {
        let unit_name = if root_dir.as_str().is_empty() {
            SmolStr::new(path.file_name())
        } else {
            SmolStr::new(format!("{}:{}", root_dir.file_name(), path.file_name()))
        };
        data.units.push(UnitSpec {
            name: unit_name,
            ecosystem: SmolStr::new_static("python"),
            kind: UnitKind::Executable,
            root_dir,
            source_roots: Vec::new(),
            excludes: Vec::new(),
            entries: Vec::new(),
            published: false,
            published_surface: PublishedSurface::EntriesOnly,
            subpackage_separator: Some('.'),
            module_path: None,
            dependencies,
            tool_invocations: Vec::new(),
            friends: Vec::new(),
            role: ManifestRole::Supplemental,
            dep_policy: WorkspaceDepPolicy::StrictPerUnit,
        });
    }
    data
}

fn parse_setup_cfg(path: &ProjectPath, text: &str) -> ManifestData {
    let mut data = ManifestData::default();
    let root_dir = ProjectPath::new(path.dir());
    let mut in_install_requires = false;
    let mut name: Option<String> = None;
    let mut dependencies = Vec::new();
    let mut tool_invocations: Vec<SmolStr> = Vec::new();

    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_install_requires = false;
            let section = trimmed[1..trimmed.len() - 1].trim();
            let tool = if let Some(rest) = section.strip_prefix("tool:") {
                rest.split(':').next().unwrap_or("")
            } else {
                section.split(':').next().unwrap_or("")
            };
            if !tool.is_empty()
                && !matches!(
                    tool,
                    "metadata" | "options" | "options.extras_require" | "options.packages.find"
                )
            {
                let t = SmolStr::new(tool);
                if !tool_invocations.contains(&t) {
                    tool_invocations.push(t);
                }
            }
            continue;
        }
        if !raw.starts_with(' ') && !raw.starts_with('\t') {
            in_install_requires = false;
            if let Some((k, v)) = trimmed.split_once('=') {
                let key = k.trim();
                let val = v.trim();
                if key == "name" && name.is_none() && !val.is_empty() {
                    name = Some(val.to_string());
                } else if key == "install_requires" {
                    in_install_requires = true;
                    if !val.is_empty()
                        && let Some(dep) = parse_pep508_dep(val, DepScope::Runtime)
                    {
                        dependencies.push(dep);
                    }
                }
            }
        } else if in_install_requires
            && let Some(dep) = parse_pep508_dep(trimmed, DepScope::Runtime)
        {
            dependencies.push(dep);
        }
    }

    if name.is_some() || !dependencies.is_empty() {
        let unit_name = name.unwrap_or_else(|| {
            if root_dir.as_str().is_empty() {
                "root".to_string()
            } else {
                root_dir.file_name().to_string()
            }
        });
        data.units.push(UnitSpec {
            name: SmolStr::new(unit_name),
            ecosystem: SmolStr::new_static("python"),
            kind: UnitKind::Library,
            root_dir,
            source_roots: Vec::new(),
            excludes: Vec::new(),
            entries: Vec::new(),
            published: true,
            published_surface: PublishedSurface::AllExports,
            subpackage_separator: Some('.'),
            module_path: None,
            dependencies,
            tool_invocations,
            friends: Vec::new(),
            role: ManifestRole::Primary,
            dep_policy: WorkspaceDepPolicy::StrictPerUnit,
        });
    } else {
        for tool in tool_invocations {
            data.tool_invocations.push((root_dir.clone(), tool));
        }
    }
    data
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
    let mut import_names = vec![SmolStr::new(&normalized)];
    if let Some(alias) = pypi_import_alias(&normalized) {
        let a = SmolStr::new_static(alias);
        if !import_names.contains(&a) {
            import_names.push(a);
        }
    }
    DependencySpec {
        name: SmolStr::new(pkg),
        import_names,
        version,
        scope,
        is_workspace_local: false,
    }
}

fn pypi_import_alias(pkg_normalized: &str) -> Option<&'static str> {
    match pkg_normalized {
        "pyyaml" => Some("yaml"),
        "pillow" => Some("PIL"),
        "scikit_learn" => Some("sklearn"),
        "beautifulsoup4" => Some("bs4"),
        "python_dateutil" => Some("dateutil"),
        "attrs" => Some("attr"),
        "pyjwt" => Some("jwt"),
        "psycopg2_binary" => Some("psycopg2"),
        "opencv_python" | "opencv_python_headless" => Some("cv2"),
        "python_dotenv" => Some("dotenv"),
        "pycryptodome" | "pycryptodomex" => Some("Crypto"),
        "protobuf" => Some("google"),
        "pyopenssl" => Some("OpenSSL"),
        "msgpack_python" => Some("msgpack"),
        "typing_extensions" => Some("typing_extensions"),
        "python_multipart" => Some("multipart"),
        "pygithub" => Some("github"),
        "gitpython" => Some("git"),
        "python_slugify" => Some("slugify"),
        "strawberry_graphql" => Some("strawberry"),
        "pydantic_ai" => Some("pydantic_ai"),
        _ if pkg_normalized.starts_with("pydantic_ai_") => Some("pydantic_ai"),
        _ if pkg_normalized.starts_with("opentelemetry_") => Some("opentelemetry"),
        _ => None,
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
