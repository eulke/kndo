use kndo_model::{
    DepScope, DependencySpec, ManifestData, ProjectPath, PublishedSurface, UnitKind, UnitSpec,
};
use kndo_syntax::ManifestReader;
use smol_str::SmolStr;
use toml::Value;

pub struct CargoManifestReader;

impl ManifestReader for CargoManifestReader {
    fn ecosystem(&self) -> &'static str {
        "cargo"
    }

    fn ignored_dirs(&self) -> &'static [&'static str] {
        &["target"]
    }

    fn claims(&self, path: &ProjectPath) -> bool {
        path.file_name() == "Cargo.toml"
    }

    fn parse(&self, path: &ProjectPath, content: &[u8]) -> ManifestData {
        let Ok(text) = std::str::from_utf8(content) else {
            return ManifestData::default();
        };
        let Ok(doc) = toml::from_str::<Value>(text) else {
            return ManifestData::default();
        };
        let mut data = ManifestData::default();
        let root_dir = ProjectPath::new(path.dir());

        // Workspace members
        if let Some(members) = doc
            .get("workspace")
            .and_then(|w| w.get("members"))
            .and_then(Value::as_array)
        {
            for m in members.iter().filter_map(Value::as_str) {
                data.workspace_members.push(SmolStr::new(m));
            }
        }

        // Package unit
        let Some(pkg) = doc.get("package").and_then(Value::as_table) else {
            return data;
        };
        let Some(pkg_name) = pkg.get("name").and_then(Value::as_str) else {
            return data;
        };

        let published = match pkg.get("publish") {
            Some(Value::Boolean(b)) => *b,
            Some(Value::Array(arr)) => !arr.is_empty(),
            _ => true,
        };

        let mut entries: Vec<ProjectPath> = Vec::new();
        let mut source_roots: Vec<ProjectPath> = Vec::new();
        let mut push_source_root = |entry_path: &ProjectPath| {
            let dir = ProjectPath::new(entry_path.dir());
            if !source_roots.contains(&dir) {
                source_roots.push(dir);
            }
        };
        let mut has_lib = false;
        let mut has_bin = false;

        if let Some(lib) = doc.get("lib").and_then(Value::as_table) {
            has_lib = true;
            let p = lib.get("path").and_then(Value::as_str).unwrap_or("src/lib.rs");
            let ep = root_dir.join(p);
            push_source_root(&ep);
            entries.push(ep);
        } else {
            let ep = root_dir.join("src/lib.rs");
            push_source_root(&ep);
            entries.push(ep);
        }

        if let Some(bins) = doc.get("bin").and_then(Value::as_array) {
            for bin in bins.iter().filter_map(Value::as_table) {
                has_bin = true;
                if let Some(p) = bin.get("path").and_then(Value::as_str) {
                    let ep = root_dir.join(p);
                    push_source_root(&ep);
                    entries.push(ep);
                } else if let Some(name) = bin.get("name").and_then(Value::as_str) {
                    let ep = root_dir.join(&format!("src/bin/{name}.rs"));
                    push_source_root(&ep);
                    entries.push(ep);
                }
            }
        } else {
            let ep = root_dir.join("src/main.rs");
            push_source_root(&ep);
            entries.push(ep);
        }

        // Custom `[[test]]`, `[[bench]]`, `[[example]]` targets define their own `crate::`
        // root directories (e.g. `[[test]] path = "tests/tests.rs"`), without becoming
        // production entrypoints.
        for section in ["test", "bench", "example"] {
            if let Some(targets) = doc.get(section).and_then(Value::as_array) {
                for target in targets.iter().filter_map(Value::as_table) {
                    if let Some(p) = target.get("path").and_then(Value::as_str) {
                        let ep = root_dir.join(p);
                        push_source_root(&ep);
                    }
                }
            }
        }

        if let Some(build_script) = pkg.get("build").and_then(Value::as_str) {
            data.launched_files.push(root_dir.join(build_script));
        } else {
            data.launched_files.push(root_dir.join("build.rs"));
        }

        let mut dependencies = Vec::new();
        let mut collect_deps = |tbl: &toml::map::Map<String, Value>, base_scope: DepScope| {
            for (key, val) in tbl {
                let (version, is_local, pkg_override, is_optional) = match val {
                    Value::String(v) => (Some(SmolStr::new(v)), false, None, false),
                    Value::Table(t) => {
                        let ver = t
                            .get("version")
                            .and_then(Value::as_str)
                            .map(SmolStr::new);
                        let local = t.contains_key("path")
                            || t.get("workspace").and_then(Value::as_bool) == Some(true);
                        let pkg_ovr = t.get("package").and_then(Value::as_str);
                        let opt = t.get("optional").and_then(Value::as_bool) == Some(true);
                        (ver, local, pkg_ovr, opt)
                    }
                    _ => (None, false, None, false),
                };
                let canonical = pkg_override.unwrap_or(key.as_str());
                let import_ident = key.replace('-', "_");
                let mut import_names = Vec::new();
                if import_ident != canonical {
                    import_names.push(SmolStr::new(import_ident));
                }
                let scope = if is_optional {
                    DepScope::Optional
                } else {
                    base_scope
                };
                dependencies.push(DependencySpec {
                    name: SmolStr::new(canonical),
                    import_names,
                    version,
                    scope,
                    is_workspace_local: is_local,
                });
            }
        };

        for (section, scope) in [
            ("dependencies", DepScope::Runtime),
            ("dev-dependencies", DepScope::Dev),
            ("build-dependencies", DepScope::Build),
        ] {
            if let Some(tbl) = doc.get(section).and_then(Value::as_table) {
                collect_deps(tbl, scope);
            }
        }
        // Platform-gated `[target.'cfg(...)'.dependencies]` (e.g. Windows/Unix-only crates).
        if let Some(targets) = doc.get("target").and_then(Value::as_table) {
            for target_tbl in targets.values().filter_map(Value::as_table) {
                for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
                    if let Some(tbl) = target_tbl.get(section).and_then(Value::as_table) {
                        collect_deps(tbl, DepScope::Optional);
                    }
                }
            }
        }

        // Record feature-referenced dependencies (`[features] foo = ["dep:bar", "baz/feat"]`).
        let mut tool_invocations = Vec::new();
        if let Some(features) = doc.get("features").and_then(Value::as_table) {
            for arr in features.values().filter_map(Value::as_array) {
                for item in arr.iter().filter_map(Value::as_str) {
                    if let Some(dep_name) = item.strip_prefix("dep:") {
                        tool_invocations.push(SmolStr::new(dep_name));
                    } else if let Some((crate_name, _)) = item.split_once('/') {
                        let clean = crate_name.trim_end_matches('?');
                        if !clean.is_empty() {
                            tool_invocations.push(SmolStr::new(clean));
                        }
                    }
                }
            }
        }
        tool_invocations.sort();
        tool_invocations.dedup();

        let kind = if has_bin && !has_lib {
            UnitKind::Executable
        } else {
            UnitKind::Library
        };

        data.units.push(UnitSpec {
            name: SmolStr::new(pkg_name),
            ecosystem: SmolStr::new_static("cargo"),
            kind,
            root_dir,
            source_roots,
            excludes: vec![SmolStr::new_static("target")],
            entries,
            published,
            published_surface: PublishedSurface::AllExports,
            subpackage_separator: None,
            module_path: Some(SmolStr::new(pkg_name.replace('-', "_"))),
            dependencies,
            tool_invocations,
            friends: Vec::new(),
        });

        data
    }
}
