//! Embeddable code-graph builder, cross-file resolver, and navigation queries.
//!
//! Reads exclusively through `FileSource` (disk, git tree, or memory), parses
//! in parallel via `kndo-syntax`, resolves imports and references across files
//! into `Resolution::{Project, External, Ambiguous}`, and exposes direct graph
//! queries (`find`, `describe`, `uses`, `used_by`, `trace`, `impact`).

pub mod cache;
pub mod config_extract;
pub mod graph;
pub mod project;
pub mod query;
pub mod resolve;
pub mod source;

pub use cache::{
    CacheConfig, CacheKey, CacheStats, CachedFile, DiskIrCache, IrCache, MemoryIrCache,
};
pub use graph::{CodeGraph, GraphFile, Nesting, ResolvedEdge};
pub use project::{BuiltGraphParts, GraphBuilder, GraphError, PackResolveInput, PackResolver};
pub use query::{EdgeView, ImpactResult, NodeDescription, NodeRef, SearchHit, Usage, Usages};
pub use source::{DiskSource, FileSource, GitSource, MemorySource};
