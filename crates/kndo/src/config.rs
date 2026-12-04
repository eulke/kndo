use kndo_model::RulePack;
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;
use std::path::Path;

const ALLOWED_KNDO_TOML_KEYS: &[&str] = &[
    "pack",
    "workspace",
    "runtime",
    "files",
    "configs",
    "implied_deps",
    "liveness",
    "boundaries",
    "metrics",
    "patterns",
    "overrides",
    "auto_packs",
    "disable_packs",
    "crap_threshold",
];

/// Declarative `kndo.toml` project configuration (`RulePack`), loaded through
/// `FileSource` so CLI, MCP, git diffs, and embedded clients all honor the exact same config.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectConfig {
    #[serde(flatten)]
    pub root: RulePack,
    /// Automatically enable built-in packs whose `[pack.detect]` matches this workspace
    /// (enabled by default; set `auto_packs = false` in `kndo.toml` to opt out).
    #[serde(default = "default_true")]
    pub auto_packs: bool,
    /// Specific auto-detected or `.kndo/packs/*.toml` pack IDs to disable.
    #[serde(default)]
    pub disable_packs: Vec<String>,
    /// Optional CRAP score threshold override for `Check::Crap` (default: 30.0).
    #[serde(default)]
    pub crap_threshold: Option<f64>,
}

fn default_true() -> bool {
    true
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            root: RulePack::default(),
            auto_packs: true,
            disable_packs: Vec::new(),
            crap_threshold: None,
        }
    }
}

/// Parse and strictly validate `kndo.toml`, rejecting unknown top-level keys.
pub fn parse_project_config(content: &str) -> Result<ProjectConfig, String> {
    let table: toml::Table = toml::from_str(content).map_err(|e| e.to_string())?;
    for key in table.keys() {
        if !ALLOWED_KNDO_TOML_KEYS.contains(&key.as_str()) {
            return Err(format!(
                "unknown key `{key}` in kndo.toml (allowed keys: {})",
                ALLOWED_KNDO_TOML_KEYS.join(", ")
            ));
        }
    }
    toml::from_str::<ProjectConfig>(content).map_err(|e| e.to_string())
}

/// Parse a standalone `RulePack` from TOML or JSON (chosen by extension or leading `{`),
/// defaulting an empty `[pack].id` to the filename stem of `path_hint`.
pub fn parse_rule_pack(content: &str, path_hint: &str) -> Result<RulePack, String> {
    let trimmed = content.trim_start();
    let mut pack: RulePack = if path_hint.ends_with(".json") || trimmed.starts_with('{') {
        serde_json::from_str(trimmed)
            .map_err(|e| format!("invalid JSON rule pack `{path_hint}`: {e}"))?
    } else {
        toml::from_str(trimmed).map_err(|e| format!("invalid TOML rule pack `{path_hint}`: {e}"))?
    };
    if pack.pack.id.is_empty()
        && let Some(stem) = Path::new(path_hint).file_stem().and_then(|s| s.to_str())
    {
        pack.pack.id = SmolStr::new(stem);
    }
    Ok(pack)
}
