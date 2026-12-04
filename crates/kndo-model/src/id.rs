use serde::{Deserialize, Serialize};
use smol_str::SmolStr;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FileId(pub u32);

impl FileId {
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UnitId(pub u32);

impl UnitId {
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DeclIdx(pub u32);

impl DeclIdx {
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RefIdx(pub u32);

impl RefIdx {
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ImportIdx(pub u32);

impl ImportIdx {
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Unique identity of a symbol across the entire project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SymbolId {
    pub file: FileId,
    pub index: DeclIdx,
}

impl SymbolId {
    #[inline]
    pub const fn new(file: FileId, index: DeclIdx) -> Self {
        Self { file, index }
    }
}

/// Byte span `[start, end)` within a source file.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    #[inline]
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    #[inline]
    pub const fn contains(self, pos: u32) -> bool {
        pos >= self.start && pos < self.end
    }

    #[inline]
    pub const fn encloses(self, other: Span) -> bool {
        self.start <= other.start && other.end <= self.end
    }
}

/// 1-based inclusive line range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LineSpan {
    pub start: u32,
    pub end: u32,
}

impl LineSpan {
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }
}

/// Normalized forward-slash project-relative path (never leading `./` or `/`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProjectPath(SmolStr);

impl ProjectPath {
    pub fn new(raw: impl AsRef<str>) -> Self {
        normalize_rel_path(raw.as_ref())
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// Returns `true` if this path is non-empty and contains only safe relative segments
    /// (no `.`, `..`, empty segments, backslashes, or NUL bytes).
    pub fn is_safe_relative(&self) -> bool {
        let s = self.0.as_str();
        !s.is_empty()
            && !s.contains('\0')
            && !s.contains('\\')
            && s.split('/')
                .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
    }

    pub fn dir(&self) -> &str {
        self.0.rsplit_once('/').map_or("", |(d, _)| d)
    }

    pub fn file_name(&self) -> &str {
        self.0.rsplit_once('/').map_or(self.0.as_str(), |(_, f)| f)
    }

    pub fn extension(&self) -> Option<&str> {
        let name = self.file_name();
        let (_, ext) = name.rsplit_once('.')?;
        (!ext.is_empty()).then_some(ext)
    }

    pub fn join(&self, rel: &str) -> ProjectPath {
        let combined = if self.0.is_empty() {
            rel.to_string()
        } else {
            format!("{}/{rel}", self.0)
        };
        normalize_rel_path(&combined)
    }
}

impl fmt::Display for ProjectPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<&str> for ProjectPath {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}

impl From<String> for ProjectPath {
    fn from(s: String) -> Self {
        Self::new(s)
    }
}

/// Resolve `.` and `..` segments cleanly in a project-relative path.
///
/// Any `..` segment that escapes above the project root (or any path containing
/// NUL bytes) resolves to an empty `ProjectPath`.
pub fn normalize_rel_path(path: &str) -> ProjectPath {
    if path.contains('\0') {
        return ProjectPath(SmolStr::new_static(""));
    }
    let mut parts: Vec<&str> = Vec::new();
    let normalized = path.replace('\\', "/");
    for seg in normalized.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return ProjectPath(SmolStr::new_static(""));
                }
            }
            other => parts.push(other),
        }
    }
    ProjectPath(SmolStr::new(parts.join("/")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_path_normalizes_valid_and_rejects_escaping_traversal() {
        assert_eq!(ProjectPath::new("src/main.rs").as_str(), "src/main.rs");
        assert_eq!(ProjectPath::new("./src/main.rs").as_str(), "src/main.rs");
        assert_eq!(ProjectPath::new("/src/main.rs").as_str(), "src/main.rs");
        assert_eq!(ProjectPath::new("src\\main.rs").as_str(), "src/main.rs");
        assert_eq!(
            ProjectPath::new(".github/workflows/ci.yml").as_str(),
            ".github/workflows/ci.yml"
        );
        assert_eq!(ProjectPath::new("src/a/../b.rs").as_str(), "src/b.rs");
        assert_eq!(ProjectPath::new("src/../lib.rs").as_str(), "lib.rs");

        // Escaping `..` or NUL resolves to empty and is rejected by `is_safe_relative`.
        for unsafe_raw in [
            "../secret.txt",
            "src/../../secret.txt",
            "..\\secret.txt",
            "..",
            ".",
            "src/..",
            "a\0b",
        ] {
            let p = ProjectPath::new(unsafe_raw);
            assert_eq!(p.as_str(), "", "raw={unsafe_raw:?}");
            assert!(!p.is_safe_relative(), "raw={unsafe_raw:?}");
        }

        // Deserialized `..` path bypassing `ProjectPath::new` is also flagged unsafe.
        let de: serde::de::value::StrDeserializer<'_, serde::de::value::Error> =
            serde::de::IntoDeserializer::into_deserializer("../secret.txt");
        let deser = ProjectPath::deserialize(de).unwrap();
        assert!(!deser.is_safe_relative());
        assert!(ProjectPath::new("src/main.rs").is_safe_relative());
    }
}
