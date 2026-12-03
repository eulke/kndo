use kndo_model::{
    DepScope, DependencySpec, ManifestData, ManifestRole, PathAlias, ProjectPath, PublishedSurface,
    UnitKind, UnitSpec, WorkspaceDepPolicy,
};
use kndo_syntax::ManifestReader;
use smol_str::SmolStr;

pub struct GoManifestReader;

impl ManifestReader for GoManifestReader {
    fn ecosystem(&self) -> &'static str {
        "go"
    }

    fn ignored_dirs(&self) -> &'static [&'static str] {
        &["vendor"]
    }

    fn manifest_filenames(&self) -> &'static [&'static str] {
        &["go.mod", "go.work"]
    }

    fn claims(&self, path: &ProjectPath) -> bool {
        matches!(path.file_name(), "go.mod" | "go.work")
    }

    fn parse(&self, path: &ProjectPath, content: &[u8]) -> ManifestData {
        let Ok(text) = std::str::from_utf8(content) else {
            return ManifestData::default();
        };
        match path.file_name() {
            "go.mod" => parse_go_mod(path, text),
            "go.work" => parse_go_work(text),
            _ => ManifestData::default(),
        }
    }
}

fn parse_go_mod(path: &ProjectPath, text: &str) -> ManifestData {
    let mut data = ManifestData::default();
    let root_dir = ProjectPath::new(path.dir());

    let mut module_path: Option<SmolStr> = None;
    let mut dependencies: Vec<DependencySpec> = Vec::new();
    let mut in_require = false;
    let mut in_replace = false;

    for raw_line in text.lines() {
        let is_indirect = raw_line
            .split_once("//")
            .is_some_and(|(_, comment)| comment.split_whitespace().any(|w| w == "indirect"));
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line == ")" {
            in_require = false;
            in_replace = false;
            continue;
        }
        if let Some(rest) = line.strip_prefix("module ") {
            module_path = Some(SmolStr::new(rest.trim().trim_matches('"')));
            continue;
        }
        if line.starts_with("require (") || line == "require(" {
            in_require = true;
            continue;
        }
        if line.starts_with("replace (") || line == "replace(" {
            in_replace = true;
            continue;
        }
        if let Some(rest) = line.strip_prefix("require ") {
            if let Some(dep) = parse_require_line(rest, is_indirect) {
                dependencies.push(dep);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("replace ") {
            if let Some(alias) = parse_replace_line(&root_dir, rest) {
                data.path_aliases.push(alias);
            }
            continue;
        }
        if in_require {
            if let Some(dep) = parse_require_line(line, is_indirect) {
                dependencies.push(dep);
            }
        } else if in_replace && let Some(alias) = parse_replace_line(&root_dir, line) {
            data.path_aliases.push(alias);
        }
    }

    if let Some(mp) = module_path {
        let name = mp.rsplit('/').next().unwrap_or(mp.as_str());
        data.units.push(UnitSpec {
            name: SmolStr::new(name),
            ecosystem: SmolStr::new_static("go"),
            kind: UnitKind::Library,
            root_dir,
            source_roots: Vec::new(),
            excludes: vec![SmolStr::new_static("vendor")],
            entries: Vec::new(),
            published: true,
            published_surface: PublishedSurface::AllExports,
            subpackage_separator: Some('/'),
            module_path: Some(mp),
            dependencies,
            tool_invocations: Vec::new(),
            friends: Vec::new(),
            role: ManifestRole::Primary,
            dep_policy: WorkspaceDepPolicy::StrictPerUnit,
        });
    }

    data
}

fn parse_require_line(line: &str, is_indirect: bool) -> Option<DependencySpec> {
    let mut parts = line.split_whitespace();
    let name = parts.next()?.trim_matches('"');
    let version = parts.next().map(SmolStr::new);
    if name.is_empty() {
        return None;
    }
    Some(DependencySpec {
        name: SmolStr::new(name),
        import_names: Vec::new(),
        version,
        scope: if is_indirect {
            DepScope::Ambient
        } else {
            DepScope::Runtime
        },
        is_workspace_local: false,
    })
}

fn parse_replace_line(root_dir: &ProjectPath, line: &str) -> Option<PathAlias> {
    let (lhs, rhs) = line.split_once("=>")?;
    let old_mod = lhs.split_whitespace().next()?.trim_matches('"');
    let new_target = rhs.split_whitespace().next()?.trim_matches('"');
    // Only local filesystem replacements become path aliases into the repo.
    if new_target.starts_with('.') || new_target.starts_with('/') {
        let resolved = root_dir.join(new_target);
        return Some(PathAlias {
            prefix: SmolStr::new(old_mod),
            targets: vec![resolved],
        });
    }
    None
}

fn parse_go_work(text: &str) -> ManifestData {
    let mut data = ManifestData::default();
    let mut in_use = false;
    for raw_line in text.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line == ")" {
            in_use = false;
            continue;
        }
        if line.starts_with("use (") || line == "use(" {
            in_use = true;
            continue;
        }
        if let Some(rest) = line.strip_prefix("use ") {
            let member = rest.trim().trim_matches('"');
            if !member.is_empty() {
                data.workspace_members.push(SmolStr::new(member));
            }
        } else if in_use {
            let member = line.trim_matches('"');
            if !member.is_empty() {
                data.workspace_members.push(SmolStr::new(member));
            }
        }
    }
    data
}
