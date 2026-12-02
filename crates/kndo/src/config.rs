use kndo_model::{Check, RulePack};
use serde::{Deserialize, Serialize};

/// Declarative `kndo.toml` project configuration, loaded through `FileSource`
/// so CLI, MCP, git diffs, and embedded clients all honor the exact same config.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    #[serde(default)]
    pub checks: ChecksConfig,
    /// Named built-in framework rule packs (e.g. `["react", "spring", "fastapi"]`).
    #[serde(default)]
    pub presets: Vec<String>,
    /// Automatically enable recommended built-in presets detected from manifests and imports
    /// (enabled by default; set `auto_presets = false` in `kndo.toml` to opt out).
    #[serde(default = "default_auto_presets")]
    pub auto_presets: bool,
    /// External `.toml` or `.json` `RulePack` files (local paths or installed package paths
    /// such as `node_modules/@acme/kndo-pack/kndo-pack.toml`).
    #[serde(default)]
    pub pack_files: Vec<String>,
    #[serde(default)]
    pub rules: Vec<RulePack>,
}

fn default_auto_presets() -> bool {
    true
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            checks: ChecksConfig::default(),
            presets: Vec::new(),
            auto_presets: default_auto_presets(),
            pack_files: Vec::new(),
            rules: Vec::new(),
        }
    }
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

/// Parse a standalone `RulePack` from TOML or JSON (chosen by extension or leading `{`).
pub fn parse_rule_pack(content: &str, path_hint: &str) -> Result<RulePack, String> {
    let trimmed = content.trim_start();
    if path_hint.ends_with(".json") || trimmed.starts_with('{') {
        serde_json::from_str::<RulePack>(trimmed)
            .map_err(|e| format!("invalid JSON rule pack `{path_hint}`: {e}"))
    } else {
        toml::from_str::<RulePack>(trimmed)
            .map_err(|e| format!("invalid TOML rule pack `{path_hint}`: {e}"))
    }
}
