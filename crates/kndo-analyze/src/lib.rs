//! Embeddable waste & health analyses built directly on `kndo_graph::CodeGraph`.
//!
//! Every analysis is exposed both as a standalone pure function (`compute_unused_code`, `cyclic`,
//! `internal_only`, `test_only`, `unused_dependencies`, `undeclared_dependencies`,
//! `unresolved_imports`, `version_skew`, `private_type_leak`, `duplicate`) AND
//! through the composable `run_checks` runner with `RulePack`, suppressions,
//! `Health`, and `Baseline`/`DiffReport`.

pub mod baseline;
pub mod checks;
pub mod coverage;
pub mod liveness;
pub mod packs;
pub mod runner;
pub mod unused_code;

pub use baseline::{Baseline, diff_baseline, diff_reports};
pub use checks::{
    cyclic, duplicate, internal_only, private_type_leak, test_only, undeclared_dependencies,
    unresolved_imports, unused_dependencies, version_skew,
};
pub use coverage::{CoverageMap, DEFAULT_CRAP_THRESHOLD, crap, untested};
pub use liveness::{Liveness, compute_liveness};
pub use runner::{CheckOptions, CustomCheck, compute_health, run_checks};
pub use unused_code::{UnusedCode, compute_unused_code};
