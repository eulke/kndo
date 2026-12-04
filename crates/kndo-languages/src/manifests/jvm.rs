//! Shared JVM ecosystem manifest reader covering Maven (`pom.xml`) and Gradle
//! (`build.gradle`, `build.gradle.kts`, `settings.gradle`, `settings.gradle.kts`, `libs.versions.toml`).
//!
//! Shared cleanly by both `lang-java` and `lang-kotlin` with zero duplication.

use kndo_model::{
    ApiSurface, DepScope, DependencySpec, ManifestData, ManifestRole, ProjectPath, UnitKind,
    UnitSpec, WorkspaceDepPolicy,
};
use kndo_syntax::ManifestReader;
use smol_str::SmolStr;
use std::collections::{BTreeMap, HashMap, HashSet};

pub struct JvmManifestReader;

impl ManifestReader for JvmManifestReader {
    fn ecosystem(&self) -> &'static str {
        "jvm"
    }

    fn ignored_dirs(&self) -> &'static [&'static str] {
        &["build", "target", ".gradle", "out"]
    }

    fn manifest_filenames(&self) -> &'static [&'static str] {
        &[
            "pom.xml",
            "build.gradle",
            "build.gradle.kts",
            "settings.gradle",
            "settings.gradle.kts",
            "libs.versions.toml",
        ]
    }

    fn claims(&self, path: &ProjectPath) -> bool {
        matches!(
            path.file_name(),
            "pom.xml"
                | "build.gradle"
                | "build.gradle.kts"
                | "settings.gradle"
                | "settings.gradle.kts"
                | "libs.versions.toml"
        )
    }

    fn parse(&self, path: &ProjectPath, content: &[u8]) -> ManifestData {
        let Ok(text) = std::str::from_utf8(content) else {
            return ManifestData::default();
        };
        match path.file_name() {
            "pom.xml" => parse_pom_xml(path, text),
            "build.gradle" | "build.gradle.kts" => {
                parse_gradle_build(path, text, &VersionCatalog::default())
            }
            "settings.gradle" | "settings.gradle.kts" => parse_gradle_settings(path, text),
            "libs.versions.toml" => ManifestData::default(),
            _ => ManifestData::default(),
        }
    }

    fn parse_workspace(
        &self,
        all_paths: &[ProjectPath],
        read_file: &dyn Fn(&ProjectPath) -> Option<Vec<u8>>,
    ) -> ManifestData {
        let mut data = ManifestData::default();

        // 1. Parse all `libs.versions.toml` catalogs scoped per Gradle build root.
        let mut catalogs: Vec<(String, VersionCatalog)> = Vec::new();
        for path in all_paths {
            if path.file_name() == "libs.versions.toml"
                && let Some(bytes) = read_file(path)
                && let Ok(text) = std::str::from_utf8(&bytes)
            {
                let mut cat = VersionCatalog::default();
                cat.merge_toml(text);
                let p = path.as_str();
                let build_root = if p == "gradle/libs.versions.toml" {
                    String::new()
                } else if let Some(prefix) = p.strip_suffix("/gradle/libs.versions.toml") {
                    prefix.to_string()
                } else {
                    path.dir().to_string()
                };
                if let Some((_, existing)) = catalogs.iter_mut().find(|(r, _)| *r == build_root) {
                    existing.merge_toml(text);
                } else {
                    catalogs.push((build_root, cat));
                }
            }
        }
        catalogs.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
        let empty_catalog = VersionCatalog::default();
        let catalog_for = |path: &ProjectPath| -> &VersionCatalog {
            let p = path.as_str();
            catalogs
                .iter()
                .find(|(root, _)| root.is_empty() || p.starts_with(&format!("{root}/")))
                .map_or(&empty_catalog, |(_, cat)| cat)
        };

        // 2. Parse all `settings.gradle` / `settings.gradle.kts` (including custom `buildFileName`).
        let mut custom_build_files: Vec<ProjectPath> = Vec::new();
        for path in all_paths {
            if matches!(path.file_name(), "settings.gradle" | "settings.gradle.kts")
                && let Some(bytes) = read_file(path)
                && let Ok(text) = std::str::from_utf8(&bytes)
            {
                let md = parse_gradle_settings(path, text);
                data.launched_files.extend(md.launched_files);
                data.workspace_members.extend(md.workspace_members);
                if let Some(bf_pat) = extract_gradle_build_file_pattern(text) {
                    let settings_dir = path.dir();
                    for cand in all_paths {
                        let c_name = cand.file_name();
                        if c_name == "settings.gradle"
                            || c_name == "settings.gradle.kts"
                            || c_name == "build.gradle"
                            || c_name == "build.gradle.kts"
                        {
                            continue;
                        }
                        if !settings_dir.is_empty() && !cand.as_str().starts_with(settings_dir) {
                            continue;
                        }
                        let dir_path = ProjectPath::new(cand.dir());
                        let dir_name = dir_path.file_name();
                        let expected =
                            if bf_pat.contains("${name}") || bf_pat.contains("${project.name}") {
                                bf_pat
                                    .replace("${project.name}", dir_name)
                                    .replace("${name}", dir_name)
                            } else {
                                bf_pat.clone()
                            };
                        if !dir_name.is_empty() && c_name == expected {
                            custom_build_files.push(cand.clone());
                        }
                    }
                }
            }
        }

        // 3. Parse all `pom.xml` files with `<parent>` inheritance & `<properties>` interpolation.
        let mut poms: Vec<RawPom> = Vec::new();
        for path in all_paths {
            if path.file_name() == "pom.xml"
                && let Some(bytes) = read_file(path)
                && let Ok(text) = std::str::from_utf8(&bytes)
            {
                poms.push(parse_raw_pom(path, text));
            }
        }
        let mut pom_by_path: HashMap<String, usize> = HashMap::new();
        let mut pom_by_coord: HashMap<(String, String), usize> = HashMap::new();
        for (i, pom) in poms.iter().enumerate() {
            pom_by_path.insert(pom.path.as_str().to_string(), i);
            if !pom.own_group.is_empty() && !pom.artifact.is_empty() {
                pom_by_coord.insert((pom.own_group.clone(), pom.artifact.clone()), i);
            }
        }

        let mut pom_primary_dirs: HashSet<ProjectPath> = HashSet::new();
        for idx in 0..poms.len() {
            let md = materialize_pom(idx, &poms, &pom_by_path, &pom_by_coord);
            for u in &md.units {
                if u.role == ManifestRole::Primary {
                    pom_primary_dirs.insert(u.root_dir.clone());
                }
            }
            data.units.extend(md.units);
            data.workspace_members.extend(md.workspace_members);
        }

        // 4. Parse all Gradle build files (`build.gradle`, `build.gradle.kts`, and custom `buildFileName`).
        let mut gradle_paths: Vec<ProjectPath> = all_paths
            .iter()
            .filter(|p| matches!(p.file_name(), "build.gradle" | "build.gradle.kts"))
            .cloned()
            .collect();
        for cp in custom_build_files {
            if !gradle_paths.contains(&cp) {
                gradle_paths.push(cp);
            }
        }
        let mut roots_with_shared_deps: Vec<ProjectPath> = Vec::new();
        for path in gradle_paths {
            if let Some(bytes) = read_file(&path)
                && let Ok(text) = std::str::from_utf8(&bytes)
            {
                let cat = catalog_for(&path);
                let (mut md, has_shared) = parse_gradle_build_with_shared(&path, text, cat);
                for u in &mut md.units {
                    if pom_primary_dirs.contains(&u.root_dir) {
                        u.role = ManifestRole::Supplemental;
                    }
                    if has_shared {
                        roots_with_shared_deps.push(u.root_dir.clone());
                    }
                }
                data.units.extend(md.units);
                data.launched_files.extend(md.launched_files);
            }
        }
        if !roots_with_shared_deps.is_empty() {
            for u in &mut data.units {
                if u.ecosystem == "jvm"
                    && roots_with_shared_deps.iter().any(|r| {
                        u.root_dir == *r
                            || r.as_str().is_empty()
                            || u.root_dir
                                .as_str()
                                .strip_prefix(r.as_str())
                                .is_some_and(|rest| rest.starts_with('/'))
                    })
                {
                    u.dep_policy = WorkspaceDepPolicy::InheritRootDevDeps;
                }
            }
        }

        data
    }
}

#[derive(Default)]
struct VersionCatalog {
    versions: HashMap<String, String>,
    libraries: HashMap<String, (String, Option<String>)>,
    bundles: HashMap<String, Vec<String>>,
}

impl VersionCatalog {
    fn norm_key(raw: &str) -> String {
        raw.trim().replace(['-', '_'], ".").to_ascii_lowercase()
    }

    fn merge_toml(&mut self, text: &str) {
        let Ok(val) = toml::from_str::<toml::Value>(text) else {
            return;
        };
        if let Some(vers) = val.get("versions").and_then(|v| v.as_table()) {
            for (k, v) in vers {
                let ver_str = v
                    .as_str()
                    .or_else(|| v.get("strictly").and_then(|x| x.as_str()))
                    .or_else(|| v.get("require").and_then(|x| x.as_str()))
                    .or_else(|| v.get("prefer").and_then(|x| x.as_str()));
                if let Some(s) = ver_str {
                    self.versions.insert(Self::norm_key(k), s.to_string());
                }
            }
        }
        if let Some(libs) = val.get("libraries").and_then(|v| v.as_table()) {
            for (k, v) in libs {
                let norm = Self::norm_key(k);
                if let Some(s) = v.as_str() {
                    if let Some((g, rest)) = s.split_once(':') {
                        let (a, ver) = match rest.split_once(':') {
                            Some((a, ver)) => (a, Some(ver.to_string())),
                            None => (rest, None),
                        };
                        self.libraries.insert(norm, (format!("{g}:{a}"), ver));
                    }
                } else if let Some(tbl) = v.as_table() {
                    let coord = tbl
                        .get("module")
                        .and_then(|x| x.as_str())
                        .map(str::to_string)
                        .or_else(|| {
                            let g = tbl.get("group").and_then(|x| x.as_str())?;
                            let a = tbl.get("name").and_then(|x| x.as_str())?;
                            Some(format!("{g}:{a}"))
                        });
                    if let Some(coord) = coord {
                        let ver = tbl.get("version").and_then(|x| {
                            x.as_str().map(str::to_string).or_else(|| {
                                x.get("ref")
                                    .and_then(|r| r.as_str())
                                    .and_then(|r| self.versions.get(&Self::norm_key(r)).cloned())
                            })
                        });
                        self.libraries.insert(norm, (coord, ver));
                    }
                }
            }
        }
        if let Some(bundles) = val.get("bundles").and_then(|v| v.as_table()) {
            for (k, v) in bundles {
                if let Some(arr) = v.as_array() {
                    let items: Vec<String> = arr
                        .iter()
                        .filter_map(|x| x.as_str())
                        .map(Self::norm_key)
                        .collect();
                    if !items.is_empty() {
                        self.bundles.insert(Self::norm_key(k), items);
                    }
                }
            }
        }
    }
}

struct RawPom {
    path: ProjectPath,
    root_dir: ProjectPath,
    clean: String,
    own_group: String,
    artifact: String,
    own_version: String,
    parent: Option<(String, String, Option<String>, String)>,
    own_props: BTreeMap<String, String>,
    own_managed_deps: BTreeMap<(String, String), String>,
    modules: Vec<SmolStr>,
    packaging: Option<String>,
}

fn parse_raw_pom(path: &ProjectPath, text: &str) -> RawPom {
    let root_dir = ProjectPath::new(path.dir());
    let clean = strip_xml_comments(text);

    let mut modules = Vec::new();
    if let Some(mods_block) = extract_tag(&clean, "modules") {
        for m in extract_all_tags(mods_block, "module") {
            let trimmed = m.trim();
            if !trimmed.is_empty() {
                modules.push(SmolStr::new(trimmed));
            }
        }
    }

    let parent = extract_tag(&clean, "parent").map(|pb| {
        let pg = extract_tag(pb, "groupId")
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let pa = extract_tag(pb, "artifactId")
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let pv = extract_tag(pb, "version")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let rel = extract_tag(pb, "relativePath")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("../pom.xml")
            .to_string();
        (pg, pa, pv, rel)
    });

    let without_parent = remove_tag_blocks(&clean, "parent");
    let without_dep_mgmt = remove_tag_blocks(&without_parent, "dependencyManagement");
    let without_build = remove_tag_blocks(&without_dep_mgmt, "build");
    let without_deps = remove_tag_blocks(&without_build, "dependencies");

    let artifact = extract_tag(&without_deps, "artifactId")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if root_dir.as_str().is_empty() {
                "root"
            } else {
                root_dir.file_name()
            }
        })
        .to_string();
    let own_group = extract_tag(&without_deps, "groupId")
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let own_version = extract_tag(&without_deps, "version")
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let packaging = extract_tag(&without_deps, "packaging")
        .map(str::trim)
        .map(str::to_string);

    let mut own_props = BTreeMap::new();
    if let Some(props_block) = extract_tag(&clean, "properties") {
        parse_xml_kv_tags(props_block, &mut own_props);
    }

    let mut own_managed_deps = BTreeMap::new();
    for dm_block in extract_all_tags(&clean, "dependencyManagement") {
        for dep_xml in extract_all_tags(dm_block, "dependency") {
            let g = extract_tag(dep_xml, "groupId").map(str::trim).unwrap_or("");
            let a = extract_tag(dep_xml, "artifactId")
                .map(str::trim)
                .unwrap_or("");
            let v = extract_tag(dep_xml, "version").map(str::trim).unwrap_or("");
            if !g.is_empty() && !a.is_empty() && !v.is_empty() {
                own_managed_deps.insert((g.to_string(), a.to_string()), v.to_string());
            }
        }
    }

    RawPom {
        path: path.clone(),
        root_dir,
        clean,
        own_group,
        artifact,
        own_version,
        parent,
        own_props,
        own_managed_deps,
        modules,
        packaging,
    }
}

fn materialize_pom(
    idx: usize,
    poms: &[RawPom],
    pom_by_path: &HashMap<String, usize>,
    pom_by_coord: &HashMap<(String, String), usize>,
) -> ManifestData {
    let raw = &poms[idx];
    let mut chain: Vec<usize> = vec![idx];
    let mut cur_idx = idx;
    for _ in 0..8 {
        let Some((pg, pa, _pv, rel)) = &poms[cur_idx].parent else {
            break;
        };
        let norm_rel = normalize_pom_rel_path(poms[cur_idx].path.dir(), rel);
        let parent_idx = pom_by_path
            .get(&norm_rel)
            .copied()
            .or_else(|| pom_by_coord.get(&(pg.clone(), pa.clone())).copied());
        let Some(pidx) = parent_idx else {
            break;
        };
        if chain.contains(&pidx) {
            break;
        }
        chain.push(pidx);
        cur_idx = pidx;
    }

    let mut props: BTreeMap<String, String> = BTreeMap::new();
    let mut managed_deps: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut resolved_group = String::new();
    let mut resolved_version = String::new();
    for &cidx in chain.iter().rev() {
        let p = &poms[cidx];
        if !p.own_group.is_empty() {
            resolved_group = p.own_group.clone();
        } else if let Some((pg, _, _, _)) = &p.parent
            && !pg.is_empty()
        {
            resolved_group = pg.clone();
        }
        if !p.own_version.is_empty() {
            resolved_version = p.own_version.clone();
        } else if let Some((_, _, Some(pv), _)) = &p.parent
            && !pv.is_empty()
        {
            resolved_version = pv.clone();
        }
        for (k, v) in &p.own_props {
            props.insert(k.clone(), v.clone());
        }
        for (k, v) in &p.own_managed_deps {
            managed_deps.insert(k.clone(), v.clone());
        }
    }
    if resolved_group.is_empty()
        && let Some((pg, _, _, _)) = &raw.parent
    {
        resolved_group = pg.clone();
    }
    if resolved_version.is_empty()
        && let Some((_, _, Some(pv), _)) = &raw.parent
    {
        resolved_version = pv.clone();
    }

    if !resolved_group.is_empty() {
        props.insert("project.groupId".to_string(), resolved_group.clone());
        props.insert("pom.groupId".to_string(), resolved_group.clone());
    }
    props.insert("project.artifactId".to_string(), raw.artifact.clone());
    props.insert("pom.artifactId".to_string(), raw.artifact.clone());
    if !resolved_version.is_empty() {
        props.insert("project.version".to_string(), resolved_version.clone());
        props.insert("pom.version".to_string(), resolved_version.clone());
    }
    if let Some((pg, _, pv, _)) = &raw.parent {
        if !pg.is_empty() {
            props.insert("project.parent.groupId".to_string(), pg.clone());
        }
        if let Some(pver) = pv {
            props.insert("project.parent.version".to_string(), pver.clone());
        }
    }

    let group = interpolate_maven_props(&resolved_group, &props);
    let artifact = interpolate_maven_props(&raw.artifact, &props);
    let unit_name = if group.is_empty() {
        SmolStr::new(&artifact)
    } else {
        SmolStr::new(format!("{group}:{artifact}"))
    };

    // Strip `<dependencyManagement>` and `<build>` BEFORE extracting `<dependencies>`.
    let without_dep_mgmt = remove_tag_blocks(&raw.clean, "dependencyManagement");
    let stripped_for_deps = remove_tag_blocks(&without_dep_mgmt, "build");

    let mut dependencies = Vec::new();
    for deps_block in extract_all_tags(&stripped_for_deps, "dependencies") {
        for dep_xml in extract_all_tags(deps_block, "dependency") {
            let raw_g = extract_tag(dep_xml, "groupId").map(str::trim).unwrap_or("");
            let raw_a = extract_tag(dep_xml, "artifactId")
                .map(str::trim)
                .unwrap_or("");
            let dep_g = interpolate_maven_props(raw_g, &props);
            let dep_a = interpolate_maven_props(raw_a, &props);
            if dep_g.is_empty() && dep_a.is_empty() {
                continue;
            }
            let raw_v = extract_tag(dep_xml, "version").map(str::trim).unwrap_or("");
            let interp_v = if !raw_v.is_empty() {
                interpolate_maven_props(raw_v, &props)
            } else if let Some(mv) = managed_deps.get(&(dep_g.clone(), dep_a.clone())) {
                interpolate_maven_props(mv, &props)
            } else {
                String::new()
            };
            let version =
                (!interp_v.is_empty() && !interp_v.contains("${")).then(|| SmolStr::new(interp_v));
            let scope = match extract_tag(dep_xml, "scope").map(str::trim) {
                Some("test") => DepScope::Dev,
                Some("provided" | "runtime") => DepScope::Build,
                _ => DepScope::Runtime,
            };
            let coord = if dep_g.is_empty() {
                SmolStr::new(&dep_a)
            } else {
                SmolStr::new(format!("{dep_g}:{dep_a}"))
            };
            let scope = if is_ambient_jvm_coord(coord.as_str()) {
                DepScope::Ambient
            } else {
                scope
            };
            let import_names = jvm_import_names(&dep_g, &dep_a);
            dependencies.push(DependencySpec {
                name: coord,
                import_names,
                version,
                scope,
                is_workspace_local: !group.is_empty() && dep_g == group,
            });
        }
    }
    dedup_jvm_dependencies(&mut dependencies);

    let mut data = ManifestData {
        workspace_members: raw.modules.clone(),
        ..ManifestData::default()
    };
    if raw.packaging.as_deref() != Some("pom") {
        let kind = classify_jvm_unit_kind(&artifact, raw.root_dir.as_str());
        data.units.push(UnitSpec {
            name: unit_name,
            ecosystem: SmolStr::new_static("jvm"),
            kind,
            root_dir: raw.root_dir.clone(),
            source_roots: vec![raw.root_dir.join("src/main/resources")],
            excludes: vec![SmolStr::new_static("target"), SmolStr::new_static("build")],
            entries: Vec::new(),
            surface: if kind == UnitKind::Library {
                ApiSurface::AllExports
            } else {
                ApiSurface::Private
            },
            subpackage_separator: Some('.'),
            module_path: (!group.is_empty()).then(|| SmolStr::new(&group)),
            dependencies,
            tool_invocations: Vec::new(),
            friends: Vec::new(),
            role: ManifestRole::Primary,
            dep_policy: WorkspaceDepPolicy::StrictPerUnit,
        });
    }
    data
}

fn parse_pom_xml(path: &ProjectPath, text: &str) -> ManifestData {
    let raw = parse_raw_pom(path, text);
    let mut pom_by_path = HashMap::new();
    let mut pom_by_coord = HashMap::new();
    pom_by_path.insert(raw.path.as_str().to_string(), 0);
    if !raw.own_group.is_empty() && !raw.artifact.is_empty() {
        pom_by_coord.insert((raw.own_group.clone(), raw.artifact.clone()), 0);
    }
    materialize_pom(0, &[raw], &pom_by_path, &pom_by_coord)
}

fn parse_xml_kv_tags(block: &str, out: &mut BTreeMap<String, String>) {
    let mut pos = 0usize;
    let bytes = block.as_bytes();
    while pos < bytes.len() {
        let Some(open_rel) = block[pos..].find('<') else {
            break;
        };
        let open = pos + open_rel;
        if block[open..].starts_with("</") || block[open..].starts_with("<?") {
            pos = open + 2;
            continue;
        }
        let Some(gt_rel) = block[open..].find('>') else {
            break;
        };
        let tag_raw = block[open + 1..open + gt_rel].trim();
        if tag_raw.ends_with('/') || tag_raw.is_empty() {
            pos = open + gt_rel + 1;
            continue;
        }
        let tag_name = tag_raw.split_whitespace().next().unwrap_or("");
        let val_start = open + gt_rel + 1;
        let close_pat = format!("</{tag_name}>");
        if let Some(close_rel) = block[val_start..].find(&close_pat) {
            let val = block[val_start..val_start + close_rel].trim();
            if !tag_name.is_empty() && !val.contains('<') {
                out.insert(tag_name.to_string(), val.to_string());
            }
            pos = val_start + close_rel + close_pat.len();
        } else {
            pos = val_start;
        }
    }
}

fn interpolate_maven_props(raw: &str, props: &BTreeMap<String, String>) -> String {
    let mut cur = raw.to_string();
    for _ in 0..4 {
        let mut next = String::with_capacity(cur.len());
        let mut i = 0;
        let mut changed = false;
        while let Some(rel) = cur[i..].find("${") {
            let start = i + rel;
            next.push_str(&cur[i..start]);
            if let Some(end_rel) = cur[start + 2..].find('}') {
                let key = &cur[start + 2..start + 2 + end_rel];
                if let Some(val) = props.get(key) {
                    next.push_str(val);
                    changed = true;
                } else {
                    next.push_str(&cur[start..start + 2 + end_rel + 1]);
                }
                i = start + 2 + end_rel + 1;
            } else {
                next.push_str(&cur[start..]);
                i = cur.len();
                break;
            }
        }
        next.push_str(&cur[i..]);
        cur = next;
        if !changed {
            break;
        }
    }
    cur
}

fn normalize_pom_rel_path(base_dir: &str, rel: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if !base_dir.is_empty() {
        for seg in base_dir.split('/') {
            if !seg.is_empty() && seg != "." {
                parts.push(seg);
            }
        }
    }
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn is_ambient_jvm_coord(coord: &str) -> bool {
    coord == "org.jetbrains.kotlin:kotlin-stdlib"
        || coord.starts_with("org.jetbrains.kotlin:kotlin-stdlib-")
}

fn scope_priority(scope: DepScope) -> u8 {
    match scope {
        DepScope::Ambient => 5,
        DepScope::Runtime => 4,
        DepScope::Dev => 3,
        DepScope::Optional => 2,
        DepScope::Build => 1,
    }
}

fn dedup_jvm_dependencies(deps: &mut Vec<DependencySpec>) {
    let mut merged: Vec<DependencySpec> = Vec::with_capacity(deps.len());
    let mut index_by_key: HashMap<(SmolStr, bool), usize> = HashMap::new();
    for dep in deps.drain(..) {
        let key = (dep.name.clone(), dep.is_workspace_local);
        if let Some(&idx) = index_by_key.get(&key) {
            let ex = &mut merged[idx];
            if scope_priority(dep.scope) > scope_priority(ex.scope) {
                ex.scope = dep.scope;
            }
            if ex.version.is_none() && dep.version.is_some() {
                ex.version = dep.version;
            }
            for n in dep.import_names {
                if !ex.import_names.contains(&n) {
                    ex.import_names.push(n);
                }
            }
        } else {
            index_by_key.insert(key, merged.len());
            merged.push(dep);
        }
    }
    *deps = merged;
}

fn strip_jvm_artifact_suffixes(raw: &str) -> &str {
    let mut cur = raw;
    for _ in 0..2 {
        let next = cur
            .strip_suffix("-core")
            .or_else(|| cur.strip_suffix("-api"))
            .or_else(|| cur.strip_suffix("-jvm"))
            .or_else(|| cur.strip_suffix("-ktx"))
            .or_else(|| cur.strip_suffix("-android"))
            .or_else(|| cur.strip_suffix("-common"))
            .or_else(|| cur.strip_suffix("-junit5"));
        if let Some(s) = next
            && !s.is_empty()
        {
            cur = s;
        } else {
            break;
        }
    }
    cur
}

/// Pure Maven/Gradle coordinate-to-JVM-package-prefix mapping.
fn jvm_import_names(dep_g: &str, dep_a: &str) -> Vec<SmolStr> {
    let mut out = Vec::new();
    let mut push_unique = |s: String| {
        let sm = SmolStr::new(s);
        if !sm.is_empty() && !out.contains(&sm) {
            out.push(sm);
        }
    };
    if dep_g.is_empty() {
        return out;
    }
    push_unique(dep_g.to_string());
    if dep_g.contains('-') {
        push_unique(dep_g.replace('-', ""));
        push_unique(dep_g.replace('-', "."));
    }
    if dep_g == "junit" && dep_a == "junit" {
        push_unique("org.junit".to_string());
    }
    let clean_g = dep_g.replace('-', "");
    let a_stripped = strip_jvm_artifact_suffixes(dep_a);
    let g_parts: Vec<&str> = dep_g.split('.').collect();
    if let Some(&last) = g_parts.last() {
        for cand_a in [dep_a, a_stripped] {
            if let Some(after) = cand_a.strip_prefix(&format!("{last}-"))
                && !after.is_empty()
            {
                let suffix = after.replace('-', ".");
                push_unique(format!("{dep_g}.{suffix}"));
                if clean_g != dep_g {
                    push_unique(format!("{clean_g}.{suffix}"));
                }
                if g_parts.len() >= 3 {
                    push_unique(last.to_string());
                    push_unique(format!("{last}.{suffix}"));
                }
            } else if cand_a == last && g_parts.len() >= 3 {
                push_unique(last.to_string());
            }
        }
    }
    if g_parts.len() >= 3 {
        let prev = g_parts[g_parts.len() - 2];
        for cand_a in [dep_a, a_stripped] {
            if let Some(after) = cand_a.strip_prefix(&format!("{prev}-"))
                && !after.is_empty()
            {
                let parent_g = g_parts[..g_parts.len() - 1].join(".");
                push_unique(parent_g.clone());
                let suffix = after.replace('-', ".");
                push_unique(format!("{parent_g}.{suffix}"));
            }
        }
    }
    if !a_stripped.is_empty() {
        let a_dotted = a_stripped.replace('-', ".");
        push_unique(format!("{dep_g}.{a_dotted}"));
        if clean_g != dep_g {
            push_unique(format!("{clean_g}.{a_dotted}"));
        }
    }
    out
}

fn parse_gradle_build(path: &ProjectPath, text: &str, catalog: &VersionCatalog) -> ManifestData {
    parse_gradle_build_with_shared(path, text, catalog).0
}

fn parse_gradle_build_with_shared(
    path: &ProjectPath,
    text: &str,
    catalog: &VersionCatalog,
) -> (ManifestData, bool) {
    let mut data = ManifestData::default();
    if path.file_name().ends_with(".kts") {
        data.launched_files.push(path.clone());
    }
    let root_dir = ProjectPath::new(path.dir());
    let name = if root_dir.as_str().is_empty() {
        SmolStr::new_static("root")
    } else {
        SmolStr::new(root_dir.file_name())
    };

    let mut dependencies = Vec::new();
    let mut brace_depth = 0usize;
    let mut pending_scope: Option<(DepScope, usize)> = None;
    let mut test_source_set_depth: Option<usize> = None;
    let mut shared_child_block_depth: Option<usize> = None;
    let mut has_shared_deps = false;

    for raw_line in text.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }

        // Detect KMP / sourceSet dependency blocks: `commonMain.dependencies {`, `jvmTest.dependencies {`,
        // `jvmTest { dependencies { ... } }`, `val jvmTest by getting { dependencies { ... } }`,
        // `allprojects {`, `subprojects {`, `configure(...) {`, `dependencies {`.
        if let Some(before_brace) = line.strip_suffix('{').map(str::trim) {
            if shared_child_block_depth.is_none()
                && (before_brace == "allprojects"
                    || before_brace == "subprojects"
                    || before_brace.starts_with("configure("))
            {
                shared_child_block_depth = Some(brace_depth + 1);
            }
            if before_brace.ends_with("dependencies") || before_brace == "dependencies" {
                let is_test_deps =
                    is_gradle_test_source_set(before_brace) || test_source_set_depth.is_some();
                let bs = if is_test_deps {
                    DepScope::Dev
                } else {
                    DepScope::Runtime
                };
                pending_scope = Some((bs, brace_depth + 1));
            } else if test_source_set_depth.is_none() && is_gradle_test_source_set(before_brace) {
                test_source_set_depth = Some(brace_depth + 1);
            }
        }

        let current_block_scope = pending_scope.map(|(s, _)| s);
        let explicit_scope = parse_gradle_dependency_config_scope(line, current_block_scope);

        if let Some(raw_scope) = explicit_scope {
            let scope = if shared_child_block_depth.is_some() {
                has_shared_deps = true;
                match raw_scope {
                    DepScope::Runtime => DepScope::Ambient,
                    other => other,
                }
            } else {
                raw_scope
            };
            if let Some(after_bundles) = extract_gradle_accessor(line, "libs.bundles.") {
                let key = VersionCatalog::norm_key(after_bundles);
                if let Some(lib_keys) = catalog.bundles.get(&key) {
                    for lk in lib_keys {
                        if let Some((coord, ver)) = catalog.libraries.get(lk) {
                            push_gradle_coord_dep(&mut dependencies, coord, ver.as_deref(), scope);
                        }
                    }
                }
            } else if let Some(after_libs) = extract_gradle_accessor(line, "libs.") {
                let key = VersionCatalog::norm_key(after_libs);
                if let Some((coord, ver)) = catalog.libraries.get(&key) {
                    push_gradle_coord_dep(&mut dependencies, coord, ver.as_deref(), scope);
                }
            } else if let Some(after_proj) = extract_gradle_accessor(line, "projects.") {
                let kebab = camel_to_kebab(after_proj);
                dependencies.push(DependencySpec {
                    name: SmolStr::new(kebab),
                    import_names: Vec::new(),
                    version: None,
                    scope,
                    is_workspace_local: true,
                });
            } else {
                let is_local = line.contains("project(");
                if let Some(quoted) = first_quoted_string(line) {
                    if is_local {
                        let proj = quoted.trim_start_matches(':');
                        dependencies.push(DependencySpec {
                            name: SmolStr::new(proj),
                            import_names: Vec::new(),
                            version: None,
                            scope,
                            is_workspace_local: true,
                        });
                    } else if let Some((group, rest)) = quoted.split_once(':') {
                        let (artifact, version) = match rest.split_once(':') {
                            Some((a, v)) => (a, Some(v)),
                            None => (rest, None),
                        };
                        push_gradle_coord_dep(
                            &mut dependencies,
                            &format!("{group}:{artifact}"),
                            version,
                            scope,
                        );
                    }
                }
            }
        }

        for b in line.bytes() {
            match b {
                b'{' => brace_depth += 1,
                b'}' => {
                    if let Some((_, target_d)) = pending_scope
                        && brace_depth == target_d
                    {
                        pending_scope = None;
                    }
                    if let Some(target_d) = test_source_set_depth
                        && brace_depth == target_d
                    {
                        test_source_set_depth = None;
                    }
                    if let Some(target_d) = shared_child_block_depth
                        && brace_depth == target_d
                    {
                        shared_child_block_depth = None;
                    }
                    brace_depth = brace_depth.saturating_sub(1);
                }
                _ => {}
            }
        }
    }

    dedup_jvm_dependencies(&mut dependencies);
    let kind = classify_jvm_unit_kind(name.as_str(), root_dir.as_str());
    let source_roots = vec![root_dir.join("src/main/resources")];
    data.units.push(UnitSpec {
        name,
        ecosystem: SmolStr::new_static("jvm"),
        kind,
        root_dir,
        source_roots,
        excludes: vec![SmolStr::new_static("build"), SmolStr::new_static(".gradle")],
        entries: Vec::new(),
        surface: if kind == UnitKind::Library {
            ApiSurface::AllExports
        } else {
            ApiSurface::Private
        },
        subpackage_separator: Some('.'),
        module_path: None,
        dependencies,
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: if has_shared_deps {
            WorkspaceDepPolicy::InheritRootDevDeps
        } else {
            WorkspaceDepPolicy::StrictPerUnit
        },
    });

    (data, has_shared_deps)
}

fn is_gradle_test_source_set(before_brace: &str) -> bool {
    before_brace
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|tok| tok == "test" || (tok.len() > 4 && tok.ends_with("Test")))
}

fn parse_gradle_dependency_config_scope(
    line: &str,
    current_block_scope: Option<DepScope>,
) -> Option<DepScope> {
    let cfg_len = line
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    if cfg_len == 0 {
        return None;
    }
    let cfg = &line[..cfg_len];
    let rest = line[cfg_len..].trim_start();
    if !(rest.starts_with('(')
        || rest.starts_with('"')
        || rest.starts_with('\'')
        || rest.starts_with("project(")
        || rest.starts_with("libs."))
    {
        return None;
    }
    let is_dep_cfg = matches!(
        cfg,
        "implementation"
            | "api"
            | "compileOnly"
            | "compileOnlyApi"
            | "runtimeOnly"
            | "compile"
            | "runtime"
            | "testCompile"
            | "testRuntime"
            | "annotationProcessor"
            | "ksp"
            | "kapt"
    ) || cfg.ends_with("Implementation")
        || cfg.ends_with("Api")
        || cfg.ends_with("CompileOnly")
        || cfg.ends_with("CompileOnlyApi")
        || cfg.ends_with("RuntimeOnly")
        || cfg.ends_with("AnnotationProcessor")
        || cfg.starts_with("ksp")
        || cfg.starts_with("kapt");
    if !is_dep_cfg {
        return None;
    }
    let is_build_cfg = matches!(
        cfg,
        "runtimeOnly"
            | "runtime"
            | "testRuntimeOnly"
            | "testRuntime"
            | "annotationProcessor"
            | "ksp"
            | "kapt"
    ) || cfg.ends_with("RuntimeOnly")
        || cfg.ends_with("AnnotationProcessor")
        || cfg.starts_with("ksp")
        || cfg.starts_with("kapt");
    if is_build_cfg {
        return Some(DepScope::Build);
    }
    let is_test = cfg.starts_with("test")
        || cfg.contains("Test")
        || current_block_scope == Some(DepScope::Dev);
    Some(if is_test {
        DepScope::Dev
    } else {
        DepScope::Runtime
    })
}

fn push_gradle_coord_dep(
    deps: &mut Vec<DependencySpec>,
    coord: &str,
    version: Option<&str>,
    scope: DepScope,
) {
    let Some((group, artifact)) = coord.split_once(':') else {
        return;
    };
    let import_names = jvm_import_names(group, artifact);
    let final_scope = if is_ambient_jvm_coord(coord) {
        DepScope::Ambient
    } else {
        scope
    };
    deps.push(DependencySpec {
        name: SmolStr::new(coord),
        import_names,
        version: version.map(SmolStr::new),
        scope: final_scope,
        is_workspace_local: false,
    });
}

fn extract_gradle_accessor<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let pos = line.find(prefix)?;
    if pos > 0 {
        let prev = line.as_bytes()[pos - 1];
        if prev.is_ascii_alphanumeric() || prev == b'_' {
            return None;
        }
    }
    let rest = &line[pos + prefix.len()..];
    let len = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'.' || *b == b'_' || *b == b'-')
        .count();
    let tok = &rest[..len];
    let tok = tok.strip_suffix(".get").unwrap_or(tok);
    (!tok.is_empty()).then_some(tok)
}

fn camel_to_kebab(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
        } else if ch == '.' {
            out.push('-');
        } else {
            out.push(ch);
        }
    }
    out
}

fn extract_gradle_build_file_pattern(text: &str) -> Option<String> {
    for raw_line in text.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.contains("buildFileName")
            && line.contains('=')
            && let Some(q) = first_quoted_string(line.split_once('=').map_or(line, |(_, r)| r))
            && !q.is_empty()
        {
            return Some(q.to_string());
        }
    }
    None
}

fn parse_gradle_settings(path: &ProjectPath, text: &str) -> ManifestData {
    let mut data = ManifestData::default();
    if path.file_name().ends_with(".kts") {
        data.launched_files.push(path.clone());
    }
    let mut in_projects_block = false;
    let mut projects_depth = 0usize;
    for raw_line in text.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("include") {
            let mut rest = line;
            while let Some((q, after)) = next_quoted_string(rest) {
                let clean = q.trim_start_matches(':').replace(':', "/");
                if !clean.is_empty() {
                    data.workspace_members.push(SmolStr::new(clean));
                }
                rest = after;
            }
        }
        if line.starts_with("projects") && line.contains('{') {
            in_projects_block = true;
            projects_depth = 1;
            continue;
        }
        if in_projects_block {
            if line.starts_with('+') || line.contains("include(") {
                let mut rest = line;
                while let Some((q, after)) = next_quoted_string(rest) {
                    let clean = q.trim_start_matches(':').replace(':', "/");
                    if !clean.is_empty() {
                        data.workspace_members.push(SmolStr::new(clean));
                    }
                    rest = after;
                }
            }
            for b in line.bytes() {
                match b {
                    b'{' => projects_depth += 1,
                    b'}' => {
                        projects_depth = projects_depth.saturating_sub(1);
                        if projects_depth == 0 {
                            in_projects_block = false;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    data
}

fn classify_jvm_unit_kind(artifact: &str, root_dir: &str) -> UnitKind {
    for seg in root_dir.split('/').filter(|s| !s.is_empty()) {
        let lower = seg.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "docs" | "documentation-website" | "website" | "buildsrc" | "build-logic"
        ) {
            return UnitKind::Tooling;
        }
        if matches!(
            lower.as_str(),
            "samples" | "sample" | "examples" | "example"
        ) {
            return UnitKind::Example;
        }
    }
    for candidate in [artifact, root_dir.rsplit('/').next().unwrap_or(root_dir)] {
        let lower = candidate.to_ascii_lowercase();
        if lower == "test"
            || lower == "tests"
            || lower == "testlib"
            || lower == "testing"
            || lower.ends_with("-tests")
            || lower.ends_with("-test")
            || lower.ends_with("-testlib")
            || lower.ends_with("-testing")
            || lower.ends_with("_tests")
            || lower.ends_with("_test")
        {
            return UnitKind::Test;
        }
        if lower == "bench"
            || lower == "benchmark"
            || lower == "benchmarks"
            || lower.ends_with("-bench")
            || lower.ends_with("-benchmark")
            || lower.ends_with("-benchmarks")
        {
            return UnitKind::Bench;
        }
    }
    UnitKind::Library
}

fn strip_xml_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start + 4..].find("-->") {
            rest = &rest[start + 4 + end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn extract_tag<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let s = xml.find(&open)? + open.len();
    let e = xml[s..].find(&close)?;
    Some(&xml[s..s + e])
}

fn extract_all_tags<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(s) = rest.find(&open) {
        let body = &rest[s + open.len()..];
        let Some(e) = body.find(&close) else {
            break;
        };
        out.push(&body[..e]);
        rest = &body[e + close.len()..];
    }
    out
}

fn remove_tag_blocks(xml: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(s) = rest.find(&open) {
        out.push_str(&rest[..s]);
        if let Some(e) = rest[s + open.len()..].find(&close) {
            rest = &rest[s + open.len() + e + close.len()..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn first_quoted_string(s: &str) -> Option<&str> {
    next_quoted_string(s).map(|(q, _)| q)
}

fn next_quoted_string(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'"' || b == b'\'' {
            let quote = b;
            let rest = &s[i + 1..];
            if let Some(end) = rest.as_bytes().iter().position(|&c| c == quote) {
                return Some((&rest[..end], &rest[end + 1..]));
            }
        }
    }
    None
}

/// Shared JVM import resolver used by both Java and Kotlin so Kotlin<->Java
/// cross-language imports resolve seamlessly across standard Maven/Gradle source roots.
pub fn resolve_jvm_import(
    specifier: &str,
    from_file: &ProjectPath,
    ctx: &kndo_syntax::ResolveContext<'_>,
    is_stdlib: impl Fn(&str) -> bool,
) -> kndo_model::ImportResolution {
    use kndo_model::ImportResolution;
    use smallvec::SmallVec;

    let clean = specifier.trim().trim_end_matches(".*");
    if clean.is_empty() {
        return ImportResolution::Unresolved;
    }

    // Standard JDK / Kotlin stdlib prefixes (from the unified BuiltinCatalog)
    if is_stdlib(clean) {
        return ImportResolution::Stdlib;
    }

    let is_wildcard = specifier.ends_with(".*");
    let rel_path = clean.replace('.', "/");

    // Collect candidate JVM source roots that actually exist in the project:
    // the importing file's inferred root first, plus existing standard source directories.
    let mut seen_roots = std::collections::HashSet::new();
    let mut roots: Vec<ProjectPath> = Vec::new();
    let mut push_root = |r: ProjectPath| {
        if (r.as_str().is_empty() || ctx.dir_exists(r.as_str())) && seen_roots.insert(r.clone()) {
            roots.push(r);
        }
    };
    if let Some(inferred) = infer_jvm_src_root(from_file) {
        push_root(inferred);
    }
    const STD_SUBS: &[&str] = &[
        "src/main/java",
        "src/main/kotlin",
        "src/test/java",
        "src/test/kotlin",
        "src/commonMain/kotlin",
        "src/commonMain/java",
        "src/commonTest/kotlin",
        "src/commonTest/java",
        "src/jvmMain/kotlin",
        "src/jvmMain/java",
        "src/jvmTest/kotlin",
        "src/jvmTest/java",
        "src/androidMain/kotlin",
        "src/androidUnitTest/kotlin",
        "src/nativeMain/kotlin",
        "src/iosMain/kotlin",
        "src/appleMain/kotlin",
        "src/jsMain/kotlin",
        "src/linuxMain/kotlin",
        "src/mingwMain/kotlin",
        "src/webMain/kotlin",
        "commonMain/src",
        "jvm/src",
        "common/src",
        "android/src",
        "js/src",
        "src",
        "",
    ];
    for unit in ctx.units {
        if unit.ecosystem != "jvm" {
            continue;
        }
        for sub in STD_SUBS {
            let r = if sub.is_empty() {
                unit.root_dir.clone()
            } else {
                unit.root_dir.join(sub)
            };
            push_root(r);
        }
    }
    for sub in STD_SUBS {
        push_root(ProjectPath::new(*sub));
    }

    if is_wildcard {
        let mut hits: SmallVec<[kndo_model::FileId; 1]> = SmallVec::new();
        for root in &roots {
            let dir = if root.as_str().is_empty() {
                rel_path.clone()
            } else {
                format!("{}/{rel_path}", root.as_str())
            };
            for fid in ctx.files_in_dir(&dir) {
                if !hits.contains(&fid) {
                    hits.push(fid);
                }
            }
        }
        if !hits.is_empty() {
            return ImportResolution::Files(hits);
        }
    } else {
        // Probe `com/foo/Bar.java`, `com/foo/Bar.kt`, and (for static/nested member imports
        // like `com.foo.Bar.BAZ`) parent `com/foo/Bar.java`, plus all files in package dir `com/foo`
        // (for Kotlin top-level functions declared in any `.kt` file of package `com.foo`!).
        let parts: Vec<&str> = clean.split('.').collect();
        for len in (1..=parts.len()).rev() {
            let sub = parts[..len].join("/");
            for root in &roots {
                for ext in ["java", "kt", "kts"] {
                    let cand = root.join(&format!("{sub}.{ext}"));
                    if let Some(fid) = ctx.file_id(&cand) {
                        let mut v = SmallVec::new();
                        v.push(fid);
                        return ImportResolution::Files(v);
                    }
                }
            }
        }
        // Kotlin top-level function/val import: `import com.foo.bar` -> files in dir `com/foo`.
        if parts.len() >= 2 {
            let pkg_dir = parts[..parts.len() - 1].join("/");
            let mut hits: SmallVec<[kndo_model::FileId; 1]> = SmallVec::new();
            for root in &roots {
                let dir = if root.as_str().is_empty() {
                    pkg_dir.clone()
                } else {
                    format!("{}/{pkg_dir}", root.as_str())
                };
                for fid in ctx.files_in_dir(&dir) {
                    if !hits.contains(&fid) {
                        hits.push(fid);
                    }
                }
            }
            if !hits.is_empty() {
                return ImportResolution::Files(hits);
            }
        }
    }

    // External Maven/Gradle package prefix (preserving wildcard package prefixes and stripping
    // trailing Capitalized class/object/enum segments for static & nested imports).
    let pkg = if is_wildcard {
        clean.to_string()
    } else {
        let parts: Vec<&str> = clean.split('.').collect();
        if let Some(upper_idx) = parts
            .iter()
            .position(|p| p.chars().next().is_some_and(|c| c.is_ascii_uppercase()))
            && upper_idx > 0
        {
            parts[..upper_idx].join(".")
        } else {
            clean
                .rsplit_once('.')
                .map_or(clean, |(pkg, _)| pkg)
                .to_string()
        }
    };
    ImportResolution::ExternalPackage(SmolStr::new(pkg))
}

fn infer_jvm_src_root(from_file: &ProjectPath) -> Option<ProjectPath> {
    let s = from_file.as_str();
    for marker in [
        "/src/main/java/",
        "/src/main/kotlin/",
        "/src/test/java/",
        "/src/test/kotlin/",
        "/src/commonMain/kotlin/",
        "/src/commonMain/java/",
        "/src/commonTest/kotlin/",
        "/src/jvmMain/kotlin/",
        "/src/jvmMain/java/",
        "/src/jvmTest/kotlin/",
        "/src/androidMain/kotlin/",
        "/src/nativeMain/kotlin/",
        "/src/iosMain/kotlin/",
        "/src/appleMain/kotlin/",
        "/src/jsMain/kotlin/",
        "/src/linuxMain/kotlin/",
        "/src/mingwMain/kotlin/",
        "/src/webMain/kotlin/",
        "/commonMain/src/",
        "/jvm/src/",
        "/common/src/",
        "/android/src/",
        "/js/src/",
        "/src/",
    ] {
        if let Some(pos) = s.find(marker) {
            let root = &s[..pos + marker.len() - 1];
            return Some(ProjectPath::new(root));
        }
    }
    for prefix in [
        "src/main/java/",
        "src/main/kotlin/",
        "src/test/java/",
        "src/test/kotlin/",
        "src/commonMain/kotlin/",
        "src/commonMain/java/",
        "src/commonTest/kotlin/",
        "src/jvmMain/kotlin/",
        "src/jvmMain/java/",
        "src/jvmTest/kotlin/",
        "src/androidMain/kotlin/",
        "src/nativeMain/kotlin/",
        "src/iosMain/kotlin/",
        "src/appleMain/kotlin/",
        "src/jsMain/kotlin/",
        "src/linuxMain/kotlin/",
        "src/mingwMain/kotlin/",
        "src/webMain/kotlin/",
        "commonMain/src/",
        "jvm/src/",
        "common/src/",
        "android/src/",
        "js/src/",
        "src/",
    ] {
        if s.starts_with(prefix) {
            return Some(ProjectPath::new(prefix.trim_end_matches('/')));
        }
    }
    None
}
