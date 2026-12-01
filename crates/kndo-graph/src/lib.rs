//! Embeddable code-graph builder, cross-file resolver, and navigation queries.
//!
//! Reads exclusively through `FileSource` (disk, git tree, or memory), parses
//! in parallel via `kndo-syntax`, resolves imports and references across files
//! into `Resolution::{Project, External, Ambiguous}`, and exposes direct graph
//! queries (`find`, `describe`, `uses`, `used_by`, `trace`, `impact`).

pub mod graph;
pub mod project;
pub mod query;
pub mod resolve;
pub mod source;

pub use graph::{CodeGraph, GraphFile, ResolvedEdge};
pub use project::{GraphBuilder, GraphError};
pub use query::{EdgeView, ImpactResult, NodeDescription, NodeRef, SearchHit};
pub use source::{DiskSource, FileSource, GitSource, MemorySource};
