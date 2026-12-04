//! Embeddable waste & health analyses built directly on `kndo_graph::CodeGraph`.
//!
//! Every analysis is exposed both as a standalone pure function (`unused`, `cyclic`,
//! `internal_only`, `test_only`, `unused_dependencies`, `undeclared_dependencies`,
//! `unresolved_imports`, `version_skew`, `private_type_leak`, `duplicate`,
//! `duplicate_with_liveness`) AND through the composable `run_checks` runner with
//! `RulePackV2`, suppressions, `Health`, and `Baseline`/`DiffReport`.

pub mod baseline;
pub mod checks;
pub mod coverage;
pub mod liveness;
pub mod rules_v2;
pub mod runner;

pub use baseline::{Baseline, diff_baseline, diff_reports};
pub use checks::{
    cyclic, duplicate, duplicate_with_liveness, internal_only, private_type_leak, test_only,
    test_only_with_packs, undeclared_dependencies, undeclared_dependencies_with_packs,
    unresolved_imports, unresolved_imports_with_packs, unused, unused_dependencies,
    unused_dependencies_with_packs, unused_with_packs, version_skew,
};
pub use coverage::{CoverageMap, DEFAULT_CRAP_THRESHOLD, crap, untested};
pub use liveness::{Liveness, compute_liveness};
pub use runner::{CheckOptions, CustomCheck, compute_health, run_checks};
