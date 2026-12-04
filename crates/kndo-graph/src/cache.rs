//! Deterministic per-file incremental IR cache.
//!
//! Caches pure per-file extraction results (`FileIR` + `line_starts`) keyed by:
//! - `CACHE_SCHEMA_VERSION`
//! - `Language::extraction_fingerprint(path)` (language id, `.scm` query hash, `SyntaxProfile`, version)
//! - normalized `ProjectPath`
//! - BLAKE3 digest of raw source bytes
//!
//! Invariant: a warm cache MUST always produce byte-identical analysis output to a cold or
//! `--no-cache` run. Any corrupt, truncated, or unreadable cache file gracefully degrades to
//! cache misses without ever failing or altering results.

use kndo_model::{FileIR, ProjectPath};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// Explicit format/model version bumped whenever `FileIR` or cache encoding changes.
pub const CACHE_SCHEMA_VERSION: u32 = 15;

const FILE_MAGIC: &[u8; 8] = b"KNDOIR01";
const HEADER_LEN: usize = 16; // 8 magic + 4 schema + 4 entry_count
const INDEX_ENTRY_LEN: usize = 44; // 32 key + 8 offset + 4 len
const CACHE_FILENAME: &str = "ir-v1.bin";

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Deterministic 256-bit cache key for one extracted file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CacheKey(pub [u8; 32]);

impl CacheKey {
    pub fn compute(extractor_fp: &[u8; 32], path: &ProjectPath, source_bytes: &[u8]) -> Self {
        let content_hash = blake3::hash(source_bytes);
        let mut h = blake3::Hasher::new();
        h.update(FILE_MAGIC);
        h.update(&CACHE_SCHEMA_VERSION.to_le_bytes());
        h.update(extractor_fp);
        let p = path.as_str();
        h.update(&(p.len() as u64).to_le_bytes());
        h.update(p.as_bytes());
        h.update(content_hash.as_bytes());
        Self(*h.finalize().as_bytes())
    }
}

/// Cached per-file extraction payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedFile {
    pub ir: FileIR,
    pub line_starts: Vec<u32>,
}

/// Non-serialized diagnostics describing cache effectiveness for a single graph build.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: usize,
    pub misses: usize,
}

/// One live entry reported back to `IrCache::finish` after parallel extraction completes.
pub struct CacheCommitEntry<'a> {
    pub key: CacheKey,
    pub hit: bool,
    pub ir: &'a FileIR,
    pub line_starts: &'a [u32],
}

/// Pluggable incremental IR cache backend (disk, memory, or custom external store).
pub trait IrCache: Send + Sync {
    /// Look up one extracted file by its deterministic content+extractor key.
    fn get(&self, key: &CacheKey) -> Option<CachedFile>;

    /// Persist or update the cache with all active entries from the completed build.
    fn finish(&self, entries: &[CacheCommitEntry<'_>], had_miss: bool);
}

/// Cache policy configured on `WorkspaceBuilder` / `GraphBuilder`.
#[derive(Clone, Default)]
pub enum CacheConfig {
    /// Use `<root>/.kndo/cache` automatically when backed by a disk directory; disabled otherwise.
    #[default]
    Default,
    /// Disable caching completely (forces fresh extraction of every file).
    Disabled,
    /// Store the disk cache inside an explicit directory.
    Disk(PathBuf),
    /// Use a caller-provided cache backend (e.g. shared `MemoryIrCache` across runs).
    Custom(Arc<dyn IrCache>),
}

impl std::fmt::Debug for CacheConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Default => f.write_str("CacheConfig::Default"),
            Self::Disabled => f.write_str("CacheConfig::Disabled"),
            Self::Disk(p) => f.debug_tuple("CacheConfig::Disk").field(p).finish(),
            Self::Custom(_) => f.write_str("CacheConfig::Custom(..)"),
        }
    }
}

/// Single-file snapshotted disk cache (`<dir>/ir-v1.bin`).
///
/// Reads the whole cache file once with a single syscall, serves parallel `rayon` lookups
/// lock-free straight out of the loaded byte slice, copies unchanged hit payloads verbatim
/// without re-serializing, and commits updates via atomic temp-file + rename.
pub struct DiskIrCache {
    dir: PathBuf,
    file_path: PathBuf,
    loaded_from_disk: bool,
    blob: Vec<u8>,
    index: HashMap<[u8; 32], (usize, usize)>,
}

impl DiskIrCache {
    /// Open or initialize a disk cache in `dir`.
    /// Missing, incompatible, or corrupted files are ignored safely and replaced on commit.
    pub fn open(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        let file_path = dir.join(CACHE_FILENAME);
        let Ok(blob) = std::fs::read(&file_path) else {
            return Self::empty(dir, file_path);
        };
        let Some(index) = parse_index(&blob) else {
            return Self::empty(dir, file_path);
        };
        Self {
            dir,
            file_path,
            loaded_from_disk: true,
            blob,
            index,
        }
    }

    fn empty(dir: PathBuf, file_path: PathBuf) -> Self {
        Self {
            dir,
            file_path,
            loaded_from_disk: false,
            blob: Vec::new(),
            index: HashMap::new(),
        }
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }
}

impl IrCache for DiskIrCache {
    fn get(&self, key: &CacheKey) -> Option<CachedFile> {
        let &(off, len) = self.index.get(&key.0)?;
        let slice = self.blob.get(off..off.checked_add(len)?)?;
        postcard::from_bytes::<CachedFile>(slice).ok()
    }

    fn finish(&self, entries: &[CacheCommitEntry<'_>], had_miss: bool) {
        // Bound retained historical entries (helps branch switching / git diff without unbounded growth).
        let max_retained = entries.len().saturating_mul(2).max(256);

        // Fast path: 100% cache hit and on-disk snapshot is already healthy and within budget -> zero writes.
        if !had_miss && self.loaded_from_disk && self.index.len() <= max_retained {
            return;
        }

        // Encode only cache misses in parallel; hits reuse their existing bytes in `self.blob` zero-copy.
        enum Encoded<'a> {
            Borrowed(&'a [u8]),
            Owned(Vec<u8>),
        }
        impl<'a> Encoded<'a> {
            fn as_slice(&self) -> &[u8] {
                match self {
                    Self::Borrowed(s) => s,
                    Self::Owned(v) => v.as_slice(),
                }
            }
        }

        let encoded_active: Vec<([u8; 32], Encoded<'_>)> = entries
            .par_iter()
            .filter_map(|e| {
                if e.hit
                    && let Some(&(off, len)) = self.index.get(&e.key.0)
                    && let Some(slice) = self.blob.get(off..off + len)
                {
                    return Some((e.key.0, Encoded::Borrowed(slice)));
                }
                #[derive(Serialize)]
                struct BorrowedCachedFile<'a> {
                    ir: &'a FileIR,
                    line_starts: &'a [u32],
                }
                let payload = postcard::to_stdvec(&BorrowedCachedFile {
                    ir: e.ir,
                    line_starts: e.line_starts,
                })
                .ok()?;
                Some((e.key.0, Encoded::Owned(payload)))
            })
            .collect();

        // Merge active entries with bounded retained entries from the previous snapshot.
        let mut active_keys: HashSet<[u8; 32]> = HashSet::with_capacity(encoded_active.len());
        let mut records: Vec<([u8; 32], &[u8])> =
            Vec::with_capacity(max_retained.min(encoded_active.len() + self.index.len()));

        for (k, bytes) in &encoded_active {
            if active_keys.insert(*k) {
                records.push((*k, bytes.as_slice()));
            }
        }

        let extra_budget = max_retained.saturating_sub(records.len());
        if extra_budget > 0 && !self.index.is_empty() {
            let mut prev_keys: Vec<[u8; 32]> = self
                .index
                .keys()
                .copied()
                .filter(|k| !active_keys.contains(k))
                .collect();
            prev_keys.sort_unstable();
            for k in prev_keys.into_iter().take(extra_budget) {
                if let Some(&(off, len)) = self.index.get(&k)
                    && let Some(slice) = self.blob.get(off..off + len)
                {
                    records.push((k, slice));
                }
            }
        }

        records.sort_unstable_by_key(|a| a.0);

        let Some(entry_count) = u32::try_from(records.len()).ok() else {
            return;
        };
        let table_bytes = records.len() * INDEX_ENTRY_LEN;
        let payload_bytes: usize = records.iter().map(|(_, p)| p.len()).sum();
        let mut out = Vec::with_capacity(HEADER_LEN + table_bytes + payload_bytes);

        out.extend_from_slice(FILE_MAGIC);
        out.extend_from_slice(&CACHE_SCHEMA_VERSION.to_le_bytes());
        out.extend_from_slice(&entry_count.to_le_bytes());

        let mut cursor = (HEADER_LEN + table_bytes) as u64;
        for (k, payload) in &records {
            let Ok(len) = u32::try_from(payload.len()) else {
                return;
            };
            out.extend_from_slice(k);
            out.extend_from_slice(&cursor.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            cursor += u64::from(len);
        }
        for (_, payload) in &records {
            out.extend_from_slice(payload);
        }

        if std::fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = self.dir.join(format!(
            ".{CACHE_FILENAME}.tmp.{}.{seq}",
            std::process::id()
        ));
        if std::fs::write(&tmp_path, &out).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            return;
        }
        if std::fs::rename(&tmp_path, &self.file_path).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
        }
    }
}

fn parse_index(blob: &[u8]) -> Option<HashMap<[u8; 32], (usize, usize)>> {
    if blob.len() < HEADER_LEN {
        return None;
    }
    if &blob[..8] != FILE_MAGIC {
        return None;
    }
    let schema = u32::from_le_bytes(blob[8..12].try_into().ok()?);
    if schema != CACHE_SCHEMA_VERSION {
        return None;
    }
    let count = u32::from_le_bytes(blob[12..16].try_into().ok()?) as usize;
    let table_end = HEADER_LEN.checked_add(count.checked_mul(INDEX_ENTRY_LEN)?)?;
    if table_end > blob.len() {
        return None;
    }

    let mut index = HashMap::with_capacity(count);
    let mut pos = HEADER_LEN;
    for _ in 0..count {
        let mut key = [0u8; 32];
        key.copy_from_slice(&blob[pos..pos + 32]);
        let off = u64::from_le_bytes(blob[pos + 32..pos + 40].try_into().ok()?) as usize;
        let len = u32::from_le_bytes(blob[pos + 40..pos + 44].try_into().ok()?) as usize;
        let end = off.checked_add(len)?;
        if off < table_end || end > blob.len() {
            return None;
        }
        index.insert(key, (off, len));
        pos += INDEX_ENTRY_LEN;
    }
    Some(index)
}

/// Pure in-memory IR cache for embedders, editors, MCP servers, and tests.
#[derive(Default)]
pub struct MemoryIrCache {
    entries: RwLock<HashMap<[u8; 32], CachedFile>>,
}

impl MemoryIrCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.read().map(|g| g.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl IrCache for MemoryIrCache {
    fn get(&self, key: &CacheKey) -> Option<CachedFile> {
        self.entries.read().ok()?.get(&key.0).cloned()
    }

    fn finish(&self, entries: &[CacheCommitEntry<'_>], had_miss: bool) {
        if !had_miss {
            return;
        }
        if let Ok(mut guard) = self.entries.write() {
            for e in entries {
                if !e.hit {
                    guard.insert(
                        e.key.0,
                        CachedFile {
                            ir: e.ir.clone(),
                            line_starts: e.line_starts.to_vec(),
                        },
                    );
                }
            }
        }
    }
}
