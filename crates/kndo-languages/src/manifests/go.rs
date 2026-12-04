use kndo_model::{
    ApiSurface, DepScope, DependencySpec, ManifestData, ManifestRole, PathAlias, ProjectPath,
    UnitKind, UnitSpec, WorkspaceDepPolicy,
};
use kndo_syntax::ManifestReader;
use smol_str::SmolStr;
use std::collections::HashSet;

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

    fn parse_workspace(
        &self,
        all_paths: &[ProjectPath],
        read_file: &dyn Fn(&ProjectPath) -> Option<Vec<u8>>,
    ) -> ManifestData {
        let mut combined = ManifestData::default();
        let mut workspace_dirs: HashSet<String> = HashSet::new();
        let mut go_mod_paths: Vec<ProjectPath> = Vec::new();

        for path in all_paths {
            if !self.claims(path) {
                continue;
            }
            if path.file_name() == "go.work" {
                let Some(bytes) = read_file(path) else {
                    continue;
                };
                let work_md = self.parse(path, &bytes);
                let work_dir = path.dir();
                for member in &work_md.workspace_members {
                    let joined = if work_dir.is_empty() {
                        ProjectPath::new(member.as_str())
                    } else {
                        ProjectPath::new(work_dir).join(member.as_str())
                    };
                    workspace_dirs.insert(joined.as_str().to_string());
                }
                combined.workspace_members.extend(work_md.workspace_members);
            } else if path.file_name() == "go.mod" {
                go_mod_paths.push(path.clone());
            }
        }

        let mut workspace_modules: HashSet<SmolStr> = HashSet::new();
        let mut mod_results: Vec<(ManifestData, HashSet<SmolStr>)> = Vec::new();
        for path in go_mod_paths {
            let Some(bytes) = read_file(&path) else {
                continue;
            };
            let Ok(text) = std::str::from_utf8(&bytes) else {
                continue;
            };
            let local_replaces = collect_local_replace_modules(text);
            let md = parse_go_mod(&path, text);
            let in_work = workspace_dirs.is_empty() || workspace_dirs.contains(path.dir());
            if in_work {
                for u in &md.units {
                    if let Some(mp) = &u.module_path {
                        workspace_modules.insert(mp.clone());
                    }
                }
            }
            for lr in &local_replaces {
                workspace_modules.insert(lr.clone());
            }
            mod_results.push((md, local_replaces));
        }

        for (mut md, local_replaces) in mod_results {
            for unit in &mut md.units {
                for dep in &mut unit.dependencies {
                    if workspace_modules.contains(&dep.name) || local_replaces.contains(&dep.name) {
                        dep.is_workspace_local = true;
                    }
                }
            }
            combined.units.extend(md.units);
            combined.path_aliases.extend(md.path_aliases);
            combined.launched_files.extend(md.launched_files);
            combined.tool_invocations.extend(md.tool_invocations);
            combined.workspace_members.extend(md.workspace_members);
            combined.incomplete.extend(md.incomplete);
        }

        combined
    }
}

fn collect_local_replace_modules(text: &str) -> HashSet<SmolStr> {
    let mut out = HashSet::new();
    let mut in_replace = false;
    for raw_line in text.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line == ")" {
            in_replace = false;
            continue;
        }
        if line.starts_with("replace (") || line == "replace(" {
            in_replace = true;
            continue;
        }
        let body = if let Some(rest) = line.strip_prefix("replace ") {
            Some(rest)
        } else if in_replace {
            Some(line)
        } else {
            None
        };
        if let Some(b) = body
            && let Some((lhs, rhs)) = b.split_once("=>")
        {
            let old_mod = lhs
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches('"');
            let new_target = rhs
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches('"');
            if !old_mod.is_empty() && (new_target.starts_with('.') || new_target.starts_with('/')) {
                out.insert(SmolStr::new(old_mod));
            }
        }
    }
    out
}

fn go_unit_name(module_path: &str) -> &str {
    let trimmed = module_path.trim_end_matches('/');
    let last = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if let Some(after_v) = last.strip_prefix('v')
        && !after_v.is_empty()
        && after_v.bytes().all(|b| b.is_ascii_digit())
        && let Some((parent, _)) = trimmed.rsplit_once('/')
    {
        return parent.rsplit('/').next().unwrap_or(parent);
    }
    last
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
        let name = go_unit_name(mp.as_str());
        data.units.push(UnitSpec {
            name: SmolStr::new(name),
            ecosystem: SmolStr::new_static("go"),
            kind: UnitKind::Library,
            root_dir,
            source_roots: Vec::new(),
            excludes: vec![SmolStr::new_static("vendor")],
            entries: Vec::new(),
            surface: ApiSurface::AllExports,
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
