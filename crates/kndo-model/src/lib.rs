//! Pure data types shared across all kndo crates.
//!
//! Zero IO, zero Tree-sitter dependency — safe for downstream clients to depend
//! on directly when consuming graphs, queries, or analysis reports.

pub mod finding;
pub mod fix;
pub mod id;
pub mod ir;
pub mod manifest;
pub mod resolution;
pub mod semantics;

pub use finding::*;
pub use fix::*;
pub use id::*;
pub use ir::*;
pub use manifest::*;
pub use resolution::*;
pub use semantics::*;
