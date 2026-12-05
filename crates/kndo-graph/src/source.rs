use crate::GraphError;
use kndo_model::ProjectPath;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Abstract file provider so disk, git trees, and in-memory projects run through
/// the exact same pipeline.
pub trait FileSource: Send + Sync {
    /// Deterministically sorted list of all project-relative file paths.
    fn list_files(&self) -> Result<Vec<ProjectPath>, GraphError>;

    /// Deterministically sorted list of local zero-ceremony packs under `.kndo/packs/*.toml`.
    fn list_local_packs(&self) -> Result<Vec<ProjectPath>, GraphError> {
        let mut packs: Vec<ProjectPath> = self
            .list_files()?
            .into_iter()
            .filter(|p| is_direct_local_pack(p.as_str()))
            .collect();
        packs.sort();
        packs.dedup();
        Ok(packs)
    }

    /// Raw bytes of a single project-relative file.
    fn read_file(&self, path: &ProjectPath) -> Result<Vec<u8>, GraphError>;

    /// Optional on-disk root directory (used for cache location / config discovery).
    fn root_dir(&self) -> Option<&Path> {
        None
    }
}

fn is_direct_local_pack(p: &str) -> bool {
    let Some(rest) = p.strip_prefix(".kndo/packs/") else {
        return false;
    };
    !rest.is_empty() && !rest.contains('/') && rest.ends_with(".toml")
}

/// Universal VCS and tool metadata directories always skipped regardless of active languages.
const UNIVERSAL_IGNORED_DIRS: &[&str] = &[".git", ".hg", ".svn", ".kndo"];

/// Discover manifest files matched by `filenames` even when shielded by `.gitignore`
/// patterns (e.g. `**/package.json`), while still skipping VCS, `.kndoignore`, and
/// build/dependency directories (`skip_dirs`).
pub fn discover_gitignored_manifests(
    root: &Path,
    filenames: &[&str],
    skip_dirs: &[&str],
) -> Vec<ProjectPath> {
    if filenames.is_empty() {
        return Vec::new();
    }
    let skip_set: std::collections::HashSet<String> =
        skip_dirs.iter().map(|s| (*s).to_string()).collect();
    let mut out = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .follow_links(false)
        .require_git(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .add_custom_ignore_filename(".kndoignore")
        .max_filesize(Some(MAX_SOURCE_FILE_BYTES))
        .filter_entry(move |e| {
            if e.depth() == 0 {
                return true;
            }
            if e.file_type().is_some_and(|ft| ft.is_dir()) {
                let name = e.file_name().to_string_lossy();
                return !UNIVERSAL_IGNORED_DIRS.contains(&name.as_ref())
                    && !skip_set.contains(name.as_ref());
            }
            true
        })
        .build();

    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let fname = entry.file_name().to_string_lossy();
        if !filenames.contains(&fname.as_ref()) {
            continue;
        }
        if let Ok(rel) = entry.path().strip_prefix(root)
            && let Some(s) = rel.to_str()
        {
            out.push(ProjectPath::new(s));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Maximum file size scanned for AST extraction (2 MiB). Prevents giant minified bundles
/// or generated data dumps from stalling parsing.
pub const MAX_SOURCE_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Reads a directory tree from disk, respecting `.gitignore`, `.kndoignore`, and VCS ignores.
/// Ecosystem-specific build/dependency directories (`node_modules`, `target`, `vendor`, etc.)
/// are supplied dynamically by the active `Language` and `ManifestReader` registrations.
pub struct DiskSource {
    root: PathBuf,
}

impl DiskSource {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, GraphError> {
        let root = root.into();
        if !root.exists() {
            return Err(GraphError::Io {
                path: root.display().to_string(),
                source: std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "root path does not exist",
                ),
            });
        }
        Ok(Self { root })
    }
}

impl FileSource for DiskSource {
    fn list_files(&self) -> Result<Vec<ProjectPath>, GraphError> {
        let mut out = Vec::new();
        let walker = ignore::WalkBuilder::new(&self.root)
            .hidden(false)
            .follow_links(false)
            .require_git(false)
            .git_ignore(true)
            .git_global(false)
            .git_exclude(true)
            .add_custom_ignore_filename(".kndoignore")
            .max_filesize(Some(MAX_SOURCE_FILE_BYTES))
            .filter_entry(|e| {
                if e.depth() == 0 {
                    return true;
                }
                if e.file_type().is_some_and(|ft| ft.is_dir()) {
                    let name = e.file_name().to_string_lossy();
                    return !UNIVERSAL_IGNORED_DIRS.iter().any(|&d| d == name.as_ref());
                }
                true
            })
            .build();

        for entry in walker.flatten() {
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            if let Ok(rel) = entry.path().strip_prefix(&self.root)
                && let Some(s) = rel.to_str()
            {
                out.push(ProjectPath::new(s));
            }
        }
        out.sort();
        out.dedup();
        Ok(out)
    }

    fn read_file(&self, path: &ProjectPath) -> Result<Vec<u8>, GraphError> {
        if !path.is_safe_relative() {
            return Err(GraphError::Io {
                path: path.to_string(),
                source: std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "unsafe project-relative path",
                ),
            });
        }
        let full = self.root.join(path.as_str());
        std::fs::read(&full).map_err(|source| GraphError::Io {
            path: path.to_string(),
            source,
        })
    }

    fn list_local_packs(&self) -> Result<Vec<ProjectPath>, GraphError> {
        let dir = self.root.join(".kndo").join("packs");
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let entries = std::fs::read_dir(&dir).map_err(|source| GraphError::Io {
            path: ".kndo/packs".to_string(),
            source,
        })?;
        let mut packs = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && let Some(name) = entry.file_name().to_str()
                && name.ends_with(".toml")
            {
                packs.push(ProjectPath::new(format!(".kndo/packs/{name}")));
            }
        }
        packs.sort();
        packs.dedup();
        Ok(packs)
    }

    fn root_dir(&self) -> Option<&Path> {
        Some(&self.root)
    }
}

/// Pure in-memory file source (zero disk IO — ideal for tests, editors, servers, and embedding).
#[derive(Debug, Default, Clone)]
pub struct MemorySource {
    files: BTreeMap<ProjectPath, Vec<u8>>,
}

impl MemorySource {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_file(mut self, path: impl Into<ProjectPath>, content: impl Into<Vec<u8>>) -> Self {
        self.files.insert(path.into(), content.into());
        self
    }

    pub fn insert(&mut self, path: impl Into<ProjectPath>, content: impl Into<Vec<u8>>) {
        self.files.insert(path.into(), content.into());
    }

    pub fn from_entries<P, B>(entries: impl IntoIterator<Item = (P, B)>) -> Self
    where
        P: Into<ProjectPath>,
        B: Into<Vec<u8>>,
    {
        let mut src = Self::new();
        for (p, b) in entries {
            src.insert(p, b);
        }
        src
    }
}

impl FileSource for MemorySource {
    fn list_files(&self) -> Result<Vec<ProjectPath>, GraphError> {
        Ok(self.files.keys().cloned().collect())
    }

    fn read_file(&self, path: &ProjectPath) -> Result<Vec<u8>, GraphError> {
        self.files.get(path).cloned().ok_or_else(|| GraphError::Io {
            path: path.to_string(),
            source: std::io::Error::new(std::io::ErrorKind::NotFound, "not in MemorySource"),
        })
    }
}

/// Reads a git commit/tree (`HEAD`, `main`, etc.) or the staged index directly via git plumbing.
///
/// Unlike `git archive`, this respects `.gitignore` semantics without being distorted
/// by `.gitattributes` `export-ignore` entries.
pub struct GitSource {
    repo_root: PathBuf,
    tree_ref: String,
    staged: bool,
}

impl GitSource {
    pub fn tree(repo_root: impl Into<PathBuf>, tree_ref: impl Into<String>) -> Self {
        Self {
            repo_root: repo_root.into(),
            tree_ref: tree_ref.into(),
            staged: false,
        }
    }

    pub fn staged(repo_root: impl Into<PathBuf>) -> Self {
        Self {
            repo_root: repo_root.into(),
            tree_ref: String::new(),
            staged: true,
        }
    }
}

impl FileSource for GitSource {
    fn list_files(&self) -> Result<Vec<ProjectPath>, GraphError> {
        let output = if self.staged {
            Command::new("git")
                .current_dir(&self.repo_root)
                .args(["ls-files", "-z"])
                .output()
        } else {
            Command::new("git")
                .current_dir(&self.repo_root)
                .args(["ls-tree", "-r", "--name-only", "-z", &self.tree_ref])
                .output()
        }
        .map_err(|source| GraphError::Git {
            message: format!("failed to run git: {source}"),
        })?;

        if !output.status.success() {
            return Err(GraphError::Git {
                message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }

        let mut files: Vec<ProjectPath> = output
            .stdout
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .filter_map(|s| std::str::from_utf8(s).ok())
            .filter(|p| {
                !p.split('/')
                    .any(|seg| UNIVERSAL_IGNORED_DIRS.contains(&seg))
            })
            .map(ProjectPath::new)
            .collect();
        files.sort();
        files.dedup();
        Ok(files)
    }

    fn list_local_packs(&self) -> Result<Vec<ProjectPath>, GraphError> {
        let output = if self.staged {
            Command::new("git")
                .current_dir(&self.repo_root)
                .args(["ls-files", "-z", "--", ".kndo/packs"])
                .output()
        } else {
            Command::new("git")
                .current_dir(&self.repo_root)
                .args([
                    "ls-tree",
                    "-r",
                    "--name-only",
                    "-z",
                    &self.tree_ref,
                    "--",
                    ".kndo/packs/",
                ])
                .output()
        }
        .map_err(|source| GraphError::Git {
            message: format!("failed to run git: {source}"),
        })?;

        if !output.status.success() {
            return Err(GraphError::Git {
                message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }

        let mut packs: Vec<ProjectPath> = output
            .stdout
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .filter_map(|s| std::str::from_utf8(s).ok())
            .filter(|p| is_direct_local_pack(p))
            .map(ProjectPath::new)
            .collect();
        packs.sort();
        packs.dedup();
        Ok(packs)
    }

    fn read_file(&self, path: &ProjectPath) -> Result<Vec<u8>, GraphError> {
        let spec = if self.staged {
            format!(":{}", path.as_str())
        } else {
            format!("{}:{}", self.tree_ref, path.as_str())
        };
        let output = Command::new("git")
            .current_dir(&self.repo_root)
            .args(["show", &spec])
            .output()
            .map_err(|source| GraphError::Git {
                message: format!("failed to run git show {spec}: {source}"),
            })?;
        if !output.status.success() {
            return Err(GraphError::Git {
                message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(output.stdout)
    }

    fn root_dir(&self) -> Option<&Path> {
        Some(&self.repo_root)
    }
}
