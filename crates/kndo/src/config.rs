use kndo_model::{Check, RulePack};
use serde::{Deserialize, Serialize};

/// Declarative `kndo.toml` project configuration, loaded through `FileSource`
/// so CLI, MCP, git diffs, and embedded clients all honor the exact same config.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    #[serde(default)]
    pub checks: ChecksConfig,
    /// Named built-in framework rule packs (e.g. `["react", "spring", "fastapi"]`).
    #[serde(default)]
    pub presets: Vec<String>,
    #[serde(default)]
    pub rules: Vec<RulePack>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChecksConfig {
    #[serde(default)]
    pub disabled: Vec<Check>,
    /// Optional CRAP score threshold override for `Check::Crap` (default: 30.0).
    #[serde(default)]
    pub crap_threshold: Option<f64>,
}
