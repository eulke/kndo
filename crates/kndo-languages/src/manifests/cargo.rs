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
        let mut has_lib = false;
        let mut has_bin = false;

        if let Some(lib) = doc.get("lib").and_then(Value::as_table) {
            has_lib = true;
            let p = lib.get("path").and_then(Value::as_str).unwrap_or("src/lib.rs");
            entries.push(root_dir.join(p));
        } else {
            entries.push(root_dir.join("src/lib.rs"));
        }

        if let Some(bins) = doc.get("bin").and_then(Value::as_array) {
            for bin in bins.iter().filter_map(Value::as_table) {
                has_bin = true;
                if let Some(p) = bin.get("path").and_then(Value::as_str) {
                    entries.push(root_dir.join(p));
                } else if let Some(name) = bin.get("name").and_then(Value::as_str) {
                    entries.push(root_dir.join(&format!("src/bin/{name}.rs")));
                }
            }
        } else {
            entries.push(root_dir.join("src/main.rs"));
        }

        if let Some(build_script) = pkg.get("build").and_then(Value::as_str) {
            data.launched_files.push(root_dir.join(build_script));
        } else {
            data.launched_files.push(root_dir.join("build.rs"));
        }

        let mut dependencies = Vec::new();
        for (section, scope) in [
            ("dependencies", DepScope::Runtime),
            ("dev-dependencies", DepScope::Dev),
            ("build-dependencies", DepScope::Build),
        ] {
            if let Some(tbl) = doc.get(section).and_then(Value::as_table) {
                for (key, val) in tbl {
                    let (version, is_local, pkg_override) = match val {
                        Value::String(v) => (Some(SmolStr::new(v)), false, None),
                        Value::Table(t) => {
                            let ver = t
                                .get("version")
                                .and_then(Value::as_str)
                                .map(SmolStr::new);
                            let local = t.contains_key("path")
                                || t.get("workspace").and_then(Value::as_bool) == Some(true);
                            let pkg_ovr = t.get("package").and_then(Value::as_str);
                            (ver, local, pkg_ovr)
                        }
                        _ => (None, false, None),
                    };
                    let canonical = pkg_override.unwrap_or(key.as_str());
                    let import_ident = key.replace('-', "_");
                    let mut import_names = Vec::new();
                    if import_ident != canonical {
                        import_names.push(SmolStr::new(import_ident));
                    }
                    dependencies.push(DependencySpec {
                        name: SmolStr::new(canonical),
                        import_names,
                        version,
                        scope,
                        is_workspace_local: is_local,
                    });
                }
            }
        }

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
            source_roots: Vec::new(),
            excludes: vec![SmolStr::new_static("target")],
            entries,
            published,
            published_surface: PublishedSurface::AllExports,
            subpackage_separator: None,
            module_path: Some(SmolStr::new(pkg_name.replace('-', "_"))),
            dependencies,
            friends: Vec::new(),
        });

        data
    }
}
