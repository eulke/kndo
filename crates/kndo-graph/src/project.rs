use crate::graph::{compute_line_starts, CodeGraph};
use crate::resolve::{assemble_and_resolve, ExtractedFile};
use crate::source::FileSource;
use kndo_model::{
    FileId, ManifestIncomplete, PathAlias, ProjectPath, UnitId, UnitSpec,
};
use kndo_syntax::{extract_file, Language, ManifestReader, SyntaxError};
use rayon::prelude::*;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum GraphError {
    #[error("IO error reading {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("git error: {message}")]
    Git { message: String },
    #[error("syntax error: {0}")]
    Syntax(#[from] SyntaxError),
}

/// Builds a resolved `CodeGraph` from any `FileSource`, registered languages, and manifest readers.
pub struct GraphBuilder<'a> {
    source: &'a dyn FileSource,
    languages: Vec<Box<dyn Language>>,
    manifest_readers: Vec<Box<dyn ManifestReader>>,
}

impl<'a> GraphBuilder<'a> {
    pub fn new(
        source: &'a dyn FileSource,
        languages: Vec<Box<dyn Language>>,
        manifest_readers: Vec<Box<dyn ManifestReader>>,
    ) -> Self {
        Self {
            source,
            languages,
            manifest_readers,
        }
    }

    pub fn build(self) -> Result<CodeGraph, GraphError> {
        // Collect ecosystem/language-declared ignored directories dynamically.
        let mut ignored_dirs: Vec<&str> = Vec::new();
        for l in &self.languages {
            ignored_dirs.extend_from_slice(l.ignored_dirs());
        }
        for r in &self.manifest_readers {
            ignored_dirs.extend_from_slice(r.ignored_dirs());
        }
        ignored_dirs.sort_unstable();
        ignored_dirs.dedup();

        let all_paths: Vec<ProjectPath> = self
            .source
            .list_files()?
            .into_iter()
            .filter(|p| {
                !p.as_str()
                    .split('/')
                    .any(|seg| ignored_dirs.binary_search(&seg).is_ok())
            })
            .collect();

        // 1. Parse all claimed manifests deterministically.
        let mut units: Vec<UnitSpec> = Vec::new();
        let mut path_aliases: Vec<PathAlias> = Vec::new();
        let mut launched_paths: Vec<ProjectPath> = Vec::new();
        let mut manifest_incomplete: Vec<ManifestIncomplete> = Vec::new();

        for path in &all_paths {
            for reader in &self.manifest_readers {
                if reader.claims(path)
                    && let Ok(bytes) = self.source.read_file(path)
                {
                    let md = reader.parse(path, &bytes);
                    units.extend(md.units);
                    path_aliases.extend(md.path_aliases);
                    launched_paths.extend(md.launched_files);
                    manifest_incomplete.extend(md.incomplete);
                }
            }
        }
        units.sort_by(|a, b| (a.root_dir.as_str(), a.name.as_str()).cmp(&(b.root_dir.as_str(), b.name.as_str())));
        launched_paths.sort();
        launched_paths.dedup();

        // 2. Match source files to registered languages (deterministic order).
        let mut work: Vec<(FileId, ProjectPath, usize)> = Vec::new();
        for path in &all_paths {
            let Some(ext) = path.extension() else {
                continue;
            };
            if let Some(lang_idx) = self
                .languages
                .iter()
                .position(|l| l.extensions().contains(&ext))
            {
                let id = FileId(work.len() as u32);
                work.push((id, path.clone(), lang_idx));
            }
        }

        // 3. Extract every file in parallel (pure per-file work, zero cross-file state).
        let extracted_res: Result<Vec<ExtractedFile>, GraphError> = work
            .into_par_iter()
            .map(|(id, path, lang_idx)| {
                let bytes = self.source.read_file(&path)?;
                let lang = self.languages[lang_idx].as_ref();
                let ir = extract_file(lang, &path, &bytes)?;
                let line_starts = compute_line_starts(&bytes);
                let unit = assign_unit(&path, &units);
                Ok(ExtractedFile {
                    id,
                    path,
                    lang_idx,
                    unit,
                    ir,
                    line_starts,
                })
            })
            .collect();

        let mut extracted = extracted_res?;
        extracted.sort_by_key(|f| f.id);

        // 4. Assemble and resolve cross-file references into `CodeGraph`.
        Ok(assemble_and_resolve(
            extracted,
            &all_paths,
            &self.languages,
            units,
            &path_aliases,
            manifest_incomplete,
            &launched_paths,
        ))
    }
}

/// Assign a source file to the most specific unit whose `root_dir` contains it.
fn assign_unit(path: &ProjectPath, units: &[UnitSpec]) -> Option<UnitId> {
    let mut best: Option<(UnitId, usize)> = None;
    let p = path.as_str();
    for (idx, u) in units.iter().enumerate() {
        let root = u.root_dir.as_str();
        let inside = root.is_empty()
            || p == root
            || (p.starts_with(root) && p.as_bytes().get(root.len()) == Some(&b'/'));
        if !inside {
            continue;
        }
        let rel = if root.is_empty() {
            p
        } else {
            p.strip_prefix(root).unwrap_or(p).trim_start_matches('/')
        };
        let excluded = u
            .excludes
            .iter()
            .any(|ex| rel == ex.as_str() || rel.starts_with(&format!("{ex}/")));
        if excluded {
            continue;
        }
        let depth = root.len();
        if best.is_none_or(|(_, best_depth)| depth >= best_depth) {
            best = Some((UnitId(idx as u32), depth));
        }
    }
    best.map(|(id, _)| id)
}
