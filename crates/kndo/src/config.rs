use kndo_model::{Check, RulePack};
use serde::{Deserialize, Serialize};

/// Declarative `kndo.toml` project configuration, loaded through `FileSource`
/// so CLI, MCP, git diffs, and embedded clients all honor the exact same config.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    #[serde(default)]
    pub checks: ChecksConfig,
    #[serde(default)]
    pub rules: Vec<RulePack>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChecksConfig {
    #[serde(default)]
    pub disabled: Vec<Check>,
}
