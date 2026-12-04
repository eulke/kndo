use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let packs_dir = manifest_dir.join("data").join("packs");
    println!("cargo:rerun-if-changed=data/packs");

    let mut files = Vec::new();
    if packs_dir.is_dir() {
        collect_toml_files(&packs_dir, &packs_dir, &mut files);
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let dest = out_dir.join("builtin_packs.rs");

    let mut code = String::from("pub static BUILTIN_PACK_SOURCES: &[(&str, &str)] = &[\n");
    for (rel_key, abs_path) in files {
        println!("cargo:rerun-if-changed={}", abs_path.display());
        let rel_file = format!("/data/packs/{rel_key}.toml");
        code.push_str(&format!(
            "    ({rel_key:?}, include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), {rel_file:?}))),\n"
        ));
    }
    code.push_str("];\n");
    fs::write(&dest, code).expect("write builtin_packs.rs");
}

fn collect_toml_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            println!("cargo:rerun-if-changed={}", path.display());
            collect_toml_files(root, &path, out);
        } else if path.extension().is_some_and(|e| e == "toml")
            && let Ok(rel) = path.strip_prefix(root)
        {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if let Some(key) = rel_str.strip_suffix(".toml") {
                out.push((key.to_string(), path));
            }
        }
    }
}
