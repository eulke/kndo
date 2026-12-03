//! Shared JVM ecosystem manifest reader covering Maven (`pom.xml`) and Gradle
//! (`build.gradle`, `build.gradle.kts`, `settings.gradle`, `settings.gradle.kts`).
//!
//! Shared cleanly by both `lang-java` and `lang-kotlin` with zero duplication.

use kndo_model::{
    DepScope, DependencySpec, ManifestData, ManifestRole, ProjectPath, PublishedSurface, UnitKind,
    UnitSpec, WorkspaceDepPolicy,
};
use kndo_syntax::ManifestReader;
use smol_str::SmolStr;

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
        )
    }

    fn parse(&self, path: &ProjectPath, content: &[u8]) -> ManifestData {
        let Ok(text) = std::str::from_utf8(content) else {
            return ManifestData::default();
        };
        match path.file_name() {
            "pom.xml" => parse_pom_xml(path, text),
            "build.gradle" | "build.gradle.kts" => parse_gradle_build(path, text),
            "settings.gradle" | "settings.gradle.kts" => parse_gradle_settings(path, text),
            _ => ManifestData::default(),
        }
    }
}

fn parse_pom_xml(path: &ProjectPath, text: &str) -> ManifestData {
    let mut data = ManifestData::default();
    let root_dir = ProjectPath::new(path.dir());

    // Strip XML comments cleanly.
    let clean = strip_xml_comments(text);

    // Collect `<modules><module>...</module></modules>`.
    if let Some(mods_block) = extract_tag(&clean, "modules") {
        for m in extract_all_tags(mods_block, "module") {
            let trimmed = m.trim();
            if !trimmed.is_empty() {
                data.workspace_members.push(SmolStr::new(trimmed));
            }
        }
    }

    // Extract project's own `<artifactId>` (skipping `<parent>...</parent>` and `<dependencies>...</dependencies>`).
    let without_parent = remove_tag_blocks(&clean, "parent");
    let without_deps = remove_tag_blocks(&without_parent, "dependencies");
    let artifact = extract_tag(&without_deps, "artifactId")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if root_dir.as_str().is_empty() {
                "root"
            } else {
                root_dir.file_name()
            }
        });
    let group = extract_tag(&without_deps, "groupId")
        .or_else(|| extract_tag(&clean, "groupId"))
        .map(str::trim)
        .unwrap_or("");
    let unit_name = if group.is_empty() {
        SmolStr::new(artifact)
    } else {
        SmolStr::new(format!("{group}:{artifact}"))
    };

    // Parse `<dependencies>` block.
    let mut dependencies = Vec::new();
    if let Some(deps_block) = extract_tag(&clean, "dependencies") {
        for dep_xml in extract_all_tags(deps_block, "dependency") {
            let dep_g = extract_tag(dep_xml, "groupId").map(str::trim).unwrap_or("");
            let dep_a = extract_tag(dep_xml, "artifactId")
                .map(str::trim)
                .unwrap_or("");
            if dep_g.is_empty() && dep_a.is_empty() {
                continue;
            }
            let version = extract_tag(dep_xml, "version")
                .map(str::trim)
                .filter(|v| !v.is_empty() && !v.starts_with("${"))
                .map(SmolStr::new);
            let scope = match extract_tag(dep_xml, "scope").map(str::trim) {
                Some("test") => DepScope::Dev,
                Some("provided") => DepScope::Build,
                _ => DepScope::Runtime,
            };
            let coord = if dep_g.is_empty() {
                SmolStr::new(dep_a)
            } else {
                SmolStr::new(format!("{dep_g}:{dep_a}"))
            };
            let mut import_names = Vec::new();
            if !dep_g.is_empty() {
                import_names.push(SmolStr::new(dep_g));
            }
            dependencies.push(DependencySpec {
                name: coord,
                import_names,
                version,
                scope,
                is_workspace_local: !group.is_empty() && dep_g == group,
            });
        }
    }

    let packaging = extract_tag(&without_deps, "packaging").map(str::trim);
    if packaging != Some("pom") {
        let kind = classify_jvm_unit_kind(artifact, root_dir.as_str());
        data.units.push(UnitSpec {
            name: unit_name,
            ecosystem: SmolStr::new_static("jvm"),
            kind,
            root_dir,
            source_roots: Vec::new(),
            excludes: vec![SmolStr::new_static("target"), SmolStr::new_static("build")],
            entries: Vec::new(),
            published: kind == UnitKind::Library,
            published_surface: PublishedSurface::AllExports,
            subpackage_separator: Some('.'),
            module_path: (!group.is_empty()).then(|| SmolStr::new(group)),
            dependencies,
            tool_invocations: Vec::new(),
            friends: Vec::new(),
            role: ManifestRole::Primary,
            dep_policy: WorkspaceDepPolicy::StrictPerUnit,
        });
    }

    data
}

fn parse_gradle_build(path: &ProjectPath, text: &str) -> ManifestData {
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
    for raw_line in text.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let scope = if line.starts_with("testImplementation")
            || line.starts_with("testApi")
            || line.starts_with("testCompileOnly")
            || line.starts_with("testRuntimeOnly")
        {
            Some(DepScope::Dev)
        } else if line.starts_with("implementation")
            || line.starts_with("api")
            || line.starts_with("compileOnly")
            || line.starts_with("runtimeOnly")
        {
            Some(DepScope::Runtime)
        } else {
            None
        };
        let Some(scope) = scope else {
            continue;
        };

        // Check `project(":sub")` local dependency vs `"group:artifact:version"` string coordinate.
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
                    Some((a, v)) => (a, Some(SmolStr::new(v))),
                    None => (rest, None),
                };
                dependencies.push(DependencySpec {
                    name: SmolStr::new(format!("{group}:{artifact}")),
                    import_names: vec![SmolStr::new(group)],
                    version,
                    scope,
                    is_workspace_local: false,
                });
            }
        }
    }

    let kind = classify_jvm_unit_kind(name.as_str(), root_dir.as_str());
    data.units.push(UnitSpec {
        name,
        ecosystem: SmolStr::new_static("jvm"),
        kind,
        root_dir,
        source_roots: Vec::new(),
        excludes: vec![SmolStr::new_static("build"), SmolStr::new_static(".gradle")],
        entries: Vec::new(),
        published: kind == UnitKind::Library,
        published_surface: PublishedSurface::AllExports,
        subpackage_separator: Some('.'),
        module_path: None,
        dependencies,
        tool_invocations: Vec::new(),
        friends: Vec::new(),
        role: ManifestRole::Primary,
        dep_policy: WorkspaceDepPolicy::StrictPerUnit,
    });

    data
}

fn parse_gradle_settings(path: &ProjectPath, text: &str) -> ManifestData {
    let mut data = ManifestData::default();
    if path.file_name().ends_with(".kts") {
        data.launched_files.push(path.clone());
    }
    for raw_line in text.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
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
    }
    data
}

fn classify_jvm_unit_kind(artifact: &str, root_dir: &str) -> UnitKind {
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
        for len in (1..=parts.len()).rev().take(2) {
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

    // External Maven/Gradle package prefix (first 2-3 segments, e.g. `org.junit` / `com.google.common`).
    let pkg = clean.rsplit_once('.').map_or(clean, |(pkg, _)| pkg);
    ImportResolution::ExternalPackage(SmolStr::new(pkg))
}

fn infer_jvm_src_root(from_file: &ProjectPath) -> Option<ProjectPath> {
    let s = from_file.as_str();
    for marker in [
        "/src/main/java/",
        "/src/main/kotlin/",
        "/src/test/java/",
        "/src/test/kotlin/",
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
        "src/",
    ] {
        if s.starts_with(prefix) {
            return Some(ProjectPath::new(prefix.trim_end_matches('/')));
        }
    }
    None
}
