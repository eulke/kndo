//! Built-in declarative `RulePack v2` registry, atomic `[detect]` evaluation,
//! and DAG `extends` composition engine.
//!
//! All built-in packs live under `crates/kndo-languages/data/packs/**/*.toml`,
//! are embedded at compile time via `build.rs` + `include_str!`, and follow strict
//! zero-language-coupling rules in the shared core crates.

use globset::{Glob, GlobMatcher};
use kndo_model::{
    DetectKeyword, DetectPredicates, DetectSpec, PackExtend, ProjectPath, RulePackV2, UnitSpec,
};
use smol_str::SmolStr;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

include!(concat!(env!("OUT_DIR"), "/builtin_packs.rs"));

/// One embedded built-in `RulePackV2` entry loaded from `data/packs/<category>/<id>.toml`.
#[derive(Debug, Clone)]
pub struct BuiltinPackEntry {
    pub category: SmolStr,
    pub id: SmolStr,
    pub rel_path: SmolStr,
    pub toml_source: &'static str,
    pub pack: RulePackV2,
}

/// Summary metadata for a built-in or local pack (used by `kndo packs` and `kndo-mcp`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PackSummary {
    pub id: SmolStr,
    pub category: SmolStr,
    pub rel_path: SmolStr,
    pub name: Option<SmolStr>,
    pub ecosystem: Option<SmolStr>,
    pub description: Option<SmolStr>,
    pub extends: Vec<SmolStr>,
    pub rule_count: usize,
}

/// Pure workspace snapshot used to evaluate `[pack.detect]` predicates.
#[derive(Debug, Default)]
pub struct DetectContext<'a> {
    pub paths: &'a [ProjectPath],
    pub units: &'a [UnitSpec],
    pub imports: &'a [SmolStr],
    pub markers: &'a [SmolStr],
}

/// A local or user-supplied `RulePackV2` (e.g. `.kndo/packs/*.toml`, `kndo.toml`, or `--pack`).
#[derive(Debug, Clone)]
pub struct LoadedLocalPack {
    pub path: Option<ProjectPath>,
    pub pack: RulePackV2,
    /// Whether `detect = None` activates this pack by default (`true` for local/kndo.toml packs).
    pub default_active: bool,
}

/// Output of workspace pack resolution (`resolve_workspace_packs`).
#[derive(Debug, Clone, Default)]
pub struct ResolvedPacks {
    pub active_packs: Vec<RulePackV2>,
    pub detected_ids: Vec<SmolStr>,
    pub local_ids: Vec<SmolStr>,
}

/// Detailed inspection payload for `kndo packs inspect <id>`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PackInspect {
    pub id: SmolStr,
    pub category: Option<SmolStr>,
    pub rel_path: Option<SmolStr>,
    pub source_kind: &'static str,
    pub pack: RulePackV2,
    pub extends_chain: Vec<SmolStr>,
    pub resolved_packs: Vec<RulePackV2>,
}

static REGISTRY: OnceLock<Vec<BuiltinPackEntry>> = OnceLock::new();

/// All embedded built-in `RulePackV2` entries in deterministic sorted order.
pub fn all_builtin_packs() -> &'static [BuiltinPackEntry] {
    REGISTRY.get_or_init(|| {
        let mut entries = Vec::with_capacity(BUILTIN_PACK_SOURCES.len());
        for &(rel_path, toml_source) in BUILTIN_PACK_SOURCES {
            let mut pack: RulePackV2 = toml::from_str(toml_source)
                .unwrap_or_else(|e| panic!("invalid built-in pack `{rel_path}.toml`: {e}"));
            let (category, stem) = match rel_path.split_once('/') {
                Some((cat, rest)) => {
                    let s = rest.rsplit('/').next().unwrap_or(rest);
                    (cat, s)
                }
                None => ("general", rel_path),
            };
            if pack.pack.id.is_empty() {
                pack.pack.id = SmolStr::new(stem);
            }
            let id = pack.pack.id.clone();
            entries.push(BuiltinPackEntry {
                category: SmolStr::new(category),
                id,
                rel_path: SmolStr::new(rel_path),
                toml_source,
                pack,
            });
        }
        entries
    })
}

/// Count declarative rules declared in a `RulePackV2`.
pub fn count_pack_rules(pack: &RulePackV2) -> usize {
    pack.files.len()
        + pack.configs.len()
        + pack.implied_deps.len()
        + pack.liveness.len()
        + pack.boundaries.len()
        + pack.metrics.len()
        + pack.patterns.len()
}

/// Return the full built-in `RulePackV2` catalog in deterministic order.
pub fn catalog() -> Vec<PackSummary> {
    all_builtin_packs()
        .iter()
        .map(|entry| PackSummary {
            id: entry.id.clone(),
            category: entry.category.clone(),
            rel_path: entry.rel_path.clone(),
            name: entry.pack.pack.name.clone(),
            ecosystem: entry.pack.pack.ecosystem.clone(),
            description: entry.pack.pack.description.clone(),
            extends: entry
                .pack
                .pack
                .extends
                .iter()
                .map(|e| SmolStr::new(e.target()))
                .collect(),
            rule_count: count_pack_rules(&entry.pack),
        })
        .collect()
}

/// Look up a built-in pack entry by ID or `category/id` relative path (case-insensitive).
pub fn entry_by_id(id: &str) -> Option<&'static BuiltinPackEntry> {
    let needle = id.trim().trim_end_matches(".toml").to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }
    all_builtin_packs().iter().find(|e| {
        e.id.as_str().eq_ignore_ascii_case(&needle)
            || e.rel_path.as_str().eq_ignore_ascii_case(&needle)
    })
}

/// Look up a built-in `RulePackV2` by ID or `category/id` relative path (case-insensitive).
pub fn by_id(id: &str) -> Option<RulePackV2> {
    entry_by_id(id).map(|e| e.pack.clone())
}

trait PackExtendExt {
    fn target(&self) -> &str;
    fn only_list(&self) -> &[SmolStr];
    fn disable_list(&self) -> &[SmolStr];
}

impl PackExtendExt for PackExtend {
    fn target(&self) -> &str {
        match self {
            PackExtend::Id(s) => s.as_str(),
            PackExtend::Filtered { target, .. } => target.as_str(),
        }
    }

    fn only_list(&self) -> &[SmolStr] {
        match self {
            PackExtend::Id(_) => &[],
            PackExtend::Filtered { only, .. } => only.as_slice(),
        }
    }

    fn disable_list(&self) -> &[SmolStr] {
        match self {
            PackExtend::Id(_) => &[],
            PackExtend::Filtered { disable, .. } => disable.as_slice(),
        }
    }
}

// ============================================================================
// Atomic `[detect]` Evaluation
// ============================================================================

/// Evaluate a pack's `[pack.detect]` specification against `DetectContext`.
///
/// - `detect = None` returns `default_when_none` (`false` for built-in packs,
///   `true` for local `.kndo/packs/*.toml` and `kndo.toml`).
/// - `detect = "always"` returns `true`.
/// - `detect = "from-extends"` returns `true` iff `extends` is non-empty and at
///   least one parent evaluates to `true` (cycle-protected).
/// - `detect = { ... }` evaluates logical AND across all non-empty predicate lists
///   (and `false` if all lists are empty).
pub fn eval_detect(
    pack: &RulePackV2,
    default_when_none: bool,
    ctx: &DetectContext<'_>,
    resolve_target: &dyn Fn(&str) -> Option<(RulePackV2, bool)>,
) -> bool {
    let mut active = HashSet::new();
    eval_detect_inner(pack, default_when_none, ctx, resolve_target, &mut active)
}

struct DetectTarget {
    pack: RulePackV2,
    default_when_none: bool,
    dir: String,
    canon_key: String,
}

fn eval_detect_with_dir(
    pack: &RulePackV2,
    default_when_none: bool,
    pack_dir: &str,
    canon_key: &str,
    ctx: &DetectContext<'_>,
    resolve_target: &dyn Fn(&str, &str) -> Option<DetectTarget>,
    active: &mut HashSet<String>,
) -> bool {
    match &pack.pack.detect {
        None => default_when_none,
        Some(DetectSpec::Keyword(DetectKeyword::Always)) => true,
        Some(DetectSpec::Keyword(DetectKeyword::FromExtends)) => {
            if pack.pack.extends.is_empty() {
                return false;
            }
            let key = if !canon_key.is_empty() {
                canon_key.to_string()
            } else {
                pack.pack.id.to_ascii_lowercase()
            };
            if !key.is_empty() && !active.insert(key.clone()) {
                return false;
            }
            let matched = pack.pack.extends.iter().any(|ext| {
                let Some(dt) = resolve_target(ext.target(), pack_dir) else {
                    return false;
                };
                if !dt.canon_key.is_empty() && active.contains(&dt.canon_key) {
                    return false;
                }
                eval_detect_with_dir(
                    &dt.pack,
                    dt.default_when_none,
                    &dt.dir,
                    &dt.canon_key,
                    ctx,
                    resolve_target,
                    active,
                )
            });
            if !key.is_empty() {
                active.remove(&key);
            }
            matched
        }
        Some(DetectSpec::Predicates(p)) => eval_predicates(p, ctx),
    }
}

fn eval_detect_inner(
    pack: &RulePackV2,
    default_when_none: bool,
    ctx: &DetectContext<'_>,
    resolve_target: &dyn Fn(&str) -> Option<(RulePackV2, bool)>,
    active: &mut HashSet<String>,
) -> bool {
    match &pack.pack.detect {
        None => default_when_none,
        Some(DetectSpec::Keyword(DetectKeyword::Always)) => true,
        Some(DetectSpec::Keyword(DetectKeyword::FromExtends)) => {
            if pack.pack.extends.is_empty() {
                return false;
            }
            let key = pack.pack.id.to_ascii_lowercase();
            if !key.is_empty() && !active.insert(key.clone()) {
                return false;
            }
            let matched = pack.pack.extends.iter().any(|ext| {
                let target = ext.target();
                let tkey = target.to_ascii_lowercase();
                if active.contains(&tkey) {
                    return false;
                }
                resolve_target(target).is_some_and(|(parent, parent_default)| {
                    eval_detect_inner(&parent, parent_default, ctx, resolve_target, active)
                })
            });
            if !key.is_empty() {
                active.remove(&key);
            }
            matched
        }
        Some(DetectSpec::Predicates(p)) => eval_predicates(p, ctx),
    }
}

fn eval_predicates(p: &DetectPredicates, ctx: &DetectContext<'_>) -> bool {
    if p.any_dependencies.is_empty()
        && p.all_dependencies.is_empty()
        && p.any_files.is_empty()
        && p.any_imports.is_empty()
        && p.any_markers.is_empty()
        && p.any_ecosystems.is_empty()
    {
        return false;
    }

    if !p.any_ecosystems.is_empty() {
        let ok = p.any_ecosystems.iter().any(|pat| {
            ctx.units
                .iter()
                .any(|u| wildcard_match_ci(pat.as_str(), u.ecosystem.as_str()))
        });
        if !ok {
            return false;
        }
    }

    if !p.any_dependencies.is_empty() {
        let ok = p
            .any_dependencies
            .iter()
            .any(|pat| unit_has_dep(ctx.units, pat.as_str()));
        if !ok {
            return false;
        }
    }

    if !p.all_dependencies.is_empty() {
        let ok = p
            .all_dependencies
            .iter()
            .all(|pat| unit_has_dep(ctx.units, pat.as_str()));
        if !ok {
            return false;
        }
    }

    if !p.any_files.is_empty() {
        let ok = p.any_files.iter().any(|pat| {
            compile_file_glob(pat.as_str()).is_some_and(|(matcher, match_filename)| {
                ctx.paths.iter().any(|path| {
                    matcher.is_match(path.as_str())
                        || (match_filename && matcher.is_match(path.file_name()))
                })
            })
        });
        if !ok {
            return false;
        }
    }

    if !p.any_imports.is_empty() {
        let ok = p.any_imports.iter().any(|pat| {
            ctx.imports
                .iter()
                .any(|imp| wildcard_match(pat.as_str(), imp.as_str()))
        });
        if !ok {
            return false;
        }
    }

    if !p.any_markers.is_empty() {
        let ok = p.any_markers.iter().any(|pat| {
            ctx.markers
                .iter()
                .any(|m| wildcard_match(pat.as_str(), m.as_str()))
        });
        if !ok {
            return false;
        }
    }

    true
}

fn unit_has_dep(units: &[UnitSpec], pat: &str) -> bool {
    units.iter().any(|u| {
        u.dependencies.iter().any(|d| {
            wildcard_match_ci(pat, d.name.as_str())
                || d.import_names
                    .iter()
                    .any(|alias| wildcard_match_ci(pat, alias.as_str()))
        })
    })
}

fn compile_file_glob(pattern: &str) -> Option<(GlobMatcher, bool)> {
    let matcher = Glob::new(pattern).ok()?.compile_matcher();
    let match_filename = !pattern.contains('/');
    Some((matcher, match_filename))
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let mut rest = text;
    if !parts[0].is_empty() {
        let Some(after) = rest.strip_prefix(parts[0]) else {
            return false;
        };
        rest = after;
    }
    for part in &parts[1..parts.len() - 1] {
        if part.is_empty() {
            continue;
        }
        let Some(pos) = rest.find(part) else {
            return false;
        };
        rest = &rest[pos + part.len()..];
    }
    let last = parts[parts.len() - 1];
    if !last.is_empty() {
        rest.ends_with(last)
    } else {
        true
    }
}

fn wildcard_match_ci(pattern: &str, text: &str) -> bool {
    wildcard_match(&pattern.to_ascii_lowercase(), &text.to_ascii_lowercase())
}

// ============================================================================
// Arbitrary DAG `extends` Composition & Resolution
// ============================================================================

/// Expand a list of `RulePackV2` packs (resolving `extends` against each other and
/// the built-in store) without external file-path references.
pub fn expand_v2_packs(packs: Vec<RulePackV2>) -> Result<Vec<RulePackV2>, String> {
    let locals: Vec<LoadedLocalPack> = packs
        .into_iter()
        .map(|pack| LoadedLocalPack {
            path: None,
            pack,
            default_active: true,
        })
        .collect();
    let empty_read = |_: &ProjectPath| None;
    let resolved = resolve_roots(&locals, &locals, &HashSet::new(), &empty_read)?;
    Ok(resolved)
}

/// Resolve all active `RulePackV2` packs for a workspace:
/// - Evaluates `[detect]` on `local_packs` (`default_active` for `.kndo/packs/*.toml` / `kndo.toml`)
/// - When `auto_packs` is true, evaluates `[detect]` on all built-in packs
/// - Excludes any pack IDs listed in `disable_packs`
/// - Expands arbitrary DAG `extends` (cycle protection, diamond dedup, `only`/`disable`, local path refs)
/// - Enforces child-overrides-parent precedence for named rule IDs and `workspace.subpackage_kinds`.
pub fn resolve_workspace_packs(
    local_packs: &[LoadedLocalPack],
    auto_packs: bool,
    disable_packs: &[String],
    ctx: &DetectContext<'_>,
    read_rel_file: &dyn Fn(&ProjectPath) -> Option<Vec<u8>>,
) -> Result<ResolvedPacks, String> {
    let disabled_set: HashSet<String> = disable_packs
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let local_by_id: HashMap<String, (String, &LoadedLocalPack)> = local_packs
        .iter()
        .enumerate()
        .filter(|(_, lp)| !lp.pack.pack.id.is_empty())
        .map(|(idx, lp)| {
            (
                lp.pack.pack.id.to_ascii_lowercase(),
                (canonical_local_key(lp, idx), lp),
            )
        })
        .collect();

    let local_by_path: HashMap<String, (String, &LoadedLocalPack)> = local_packs
        .iter()
        .enumerate()
        .filter_map(|(idx, lp)| {
            lp.path.as_ref().map(|p| {
                (
                    p.as_str().to_ascii_lowercase(),
                    (canonical_local_key(lp, idx), lp),
                )
            })
        })
        .collect();

    let resolve_for_detect = |target: &str, referrer_dir: &str| -> Option<DetectTarget> {
        let t_trimmed = target.trim();
        let key = t_trimmed.to_ascii_lowercase();
        if let Some((canon_key, lp)) = local_by_id.get(&key) {
            let dir = lp
                .path
                .as_ref()
                .map(|p| p.dir().to_string())
                .unwrap_or_default();
            return Some(DetectTarget {
                pack: lp.pack.clone(),
                default_when_none: lp.default_active,
                dir,
                canon_key: canon_key.clone(),
            });
        }
        if looks_like_path_ref(t_trimmed) {
            let norm = normalize_rel_path(referrer_dir, t_trimmed);
            let norm_low = norm.to_ascii_lowercase();
            if let Some((canon_key, lp)) = local_by_path.get(&norm_low) {
                let dir = lp
                    .path
                    .as_ref()
                    .map(|p| p.dir().to_string())
                    .unwrap_or_default();
                return Some(DetectTarget {
                    pack: lp.pack.clone(),
                    default_when_none: lp.default_active,
                    dir,
                    canon_key: canon_key.clone(),
                });
            }
            let proj_path = ProjectPath::new(&norm);
            if let Some(bytes) = read_rel_file(&proj_path)
                && let Ok(text) = std::str::from_utf8(&bytes)
                && let Ok(pack) = parse_pack_bytes(text, &norm)
            {
                return Some(DetectTarget {
                    pack,
                    default_when_none: true,
                    dir: proj_path.dir().to_string(),
                    canon_key: format!("file:{norm_low}"),
                });
            }
            if !t_trimmed.starts_with("./")
                && !t_trimmed.starts_with("../")
                && !t_trimmed.ends_with(".toml")
                && !t_trimmed.ends_with(".json")
                && let Some(entry) = entry_by_id(t_trimmed)
            {
                return Some(DetectTarget {
                    pack: entry.pack.clone(),
                    default_when_none: false,
                    dir: String::new(),
                    canon_key: format!("builtin:{}", entry.rel_path.to_ascii_lowercase()),
                });
            }
            return None;
        }
        entry_by_id(t_trimmed).map(|e| DetectTarget {
            pack: e.pack.clone(),
            default_when_none: false,
            dir: String::new(),
            canon_key: format!("builtin:{}", e.rel_path.to_ascii_lowercase()),
        })
    };

    let mut roots: Vec<LoadedLocalPack> = Vec::new();
    let mut local_ids: Vec<SmolStr> = Vec::new();
    let mut detected_ids: Vec<SmolStr> = Vec::new();
    let mut local_shadowed_ids: HashSet<String> = HashSet::new();

    for (idx, lp) in local_packs.iter().enumerate() {
        let id_low = lp.pack.pack.id.to_ascii_lowercase();
        if !id_low.is_empty() && disabled_set.contains(&id_low) {
            continue;
        }
        let lp_dir = lp
            .path
            .as_ref()
            .map(|p| p.dir().to_string())
            .unwrap_or_default();
        let lp_key = canonical_local_key(lp, idx);
        let mut active = HashSet::new();
        if eval_detect_with_dir(
            &lp.pack,
            lp.default_active,
            &lp_dir,
            &lp_key,
            ctx,
            &resolve_for_detect,
            &mut active,
        ) {
            if !id_low.is_empty() {
                local_shadowed_ids.insert(id_low);
                local_ids.push(lp.pack.pack.id.clone());
            }
            roots.push(lp.clone());
        }
    }

    if auto_packs {
        for entry in all_builtin_packs() {
            let id_low = entry.id.to_ascii_lowercase();
            let rel_low = entry.rel_path.to_ascii_lowercase();
            if disabled_set.contains(&id_low)
                || disabled_set.contains(&rel_low)
                || local_shadowed_ids.contains(&id_low)
            {
                continue;
            }
            let b_key = format!("builtin:{rel_low}");
            let mut active = HashSet::new();
            if eval_detect_with_dir(
                &entry.pack,
                false,
                "",
                &b_key,
                ctx,
                &resolve_for_detect,
                &mut active,
            ) {
                detected_ids.push(entry.id.clone());
                roots.push(LoadedLocalPack {
                    path: None,
                    pack: entry.pack.clone(),
                    default_active: false,
                });
            }
        }
    }

    let active_packs = resolve_roots(&roots, local_packs, &disabled_set, read_rel_file)?;
    Ok(ResolvedPacks {
        active_packs,
        detected_ids,
        local_ids,
    })
}

/// Inspect a built-in or local pack by ID or relative path, expanding its `extends` DAG.
pub fn inspect_pack(
    id_or_path: &str,
    local_packs: &[LoadedLocalPack],
    read_rel_file: &dyn Fn(&ProjectPath) -> Option<Vec<u8>>,
) -> Result<PackInspect, String> {
    let needle = id_or_path.trim();
    let needle_low = needle.to_ascii_lowercase();

    let (root_lp, category, rel_path, source_kind) = if let Some(lp) = local_packs
        .iter()
        .find(|lp| lp.pack.pack.id.as_str().eq_ignore_ascii_case(needle))
    {
        (
            lp.clone(),
            Some(SmolStr::new_static("local")),
            lp.path.as_ref().map(|p| SmolStr::new(p.as_str())),
            "local",
        )
    } else if let Some(entry) = entry_by_id(needle) {
        (
            LoadedLocalPack {
                path: None,
                pack: entry.pack.clone(),
                default_active: false,
            },
            Some(entry.category.clone()),
            Some(entry.rel_path.clone()),
            "builtin",
        )
    } else if looks_like_path_ref(needle) {
        let norm = normalize_rel_path("", needle);
        let proj_path = ProjectPath::new(&norm);
        let bytes =
            read_rel_file(&proj_path).ok_or_else(|| format!("pack `{id_or_path}` not found"))?;
        let text =
            std::str::from_utf8(&bytes).map_err(|e| format!("invalid UTF-8 in `{norm}`: {e}"))?;
        let pack = parse_pack_bytes(text, &norm)?;
        (
            LoadedLocalPack {
                path: Some(proj_path),
                pack,
                default_active: true,
            },
            Some(SmolStr::new_static("file")),
            Some(SmolStr::new(&norm)),
            "file",
        )
    } else if let Some(lp) = local_packs.iter().find(|lp| {
        lp.path
            .as_ref()
            .is_some_and(|p| p.as_str().to_ascii_lowercase() == needle_low)
    }) {
        (
            lp.clone(),
            Some(SmolStr::new_static("local")),
            lp.path.as_ref().map(|p| SmolStr::new(p.as_str())),
            "local",
        )
    } else {
        return Err(format!("unknown rule pack `{id_or_path}`"));
    };

    let resolved_packs = resolve_roots(
        std::slice::from_ref(&root_lp),
        local_packs,
        &HashSet::new(),
        read_rel_file,
    )?;
    let extends_chain: Vec<SmolStr> = resolved_packs
        .iter()
        .filter(|p| !p.pack.id.is_empty())
        .map(|p| p.pack.id.clone())
        .collect();

    Ok(PackInspect {
        id: root_lp.pack.pack.id.clone(),
        category,
        rel_path,
        source_kind,
        pack: root_lp.pack,
        extends_chain,
        resolved_packs,
    })
}

struct DagEnv<'a> {
    local_by_id: HashMap<String, (String, &'a LoadedLocalPack)>,
    disabled_set: &'a HashSet<String>,
    read_rel_file: &'a dyn Fn(&ProjectPath) -> Option<Vec<u8>>,
    visited_unfiltered: HashSet<String>,
    visited_filtered: HashSet<(String, Vec<String>, Vec<String>)>,
    active: HashSet<String>,
}

fn resolve_roots(
    roots: &[LoadedLocalPack],
    all_locals: &[LoadedLocalPack],
    disabled_set: &HashSet<String>,
    read_rel_file: &dyn Fn(&ProjectPath) -> Option<Vec<u8>>,
) -> Result<Vec<RulePackV2>, String> {
    let mut local_by_id: HashMap<String, (String, &LoadedLocalPack)> = HashMap::new();
    for (idx, lp) in all_locals.iter().enumerate() {
        if !lp.pack.pack.id.is_empty() {
            let key = canonical_local_key(lp, idx);
            local_by_id.insert(lp.pack.pack.id.to_ascii_lowercase(), (key, lp));
        }
    }

    let mut env = DagEnv {
        local_by_id,
        disabled_set,
        read_rel_file,
        visited_unfiltered: HashSet::new(),
        visited_filtered: HashSet::new(),
        active: HashSet::new(),
    };

    let mut expanded = Vec::new();
    for (idx, root) in roots.iter().enumerate() {
        let key = canonical_local_key(root, idx);
        let dir = root
            .path
            .as_ref()
            .map(|p| p.dir().to_string())
            .unwrap_or_default();
        visit_node(root.pack.clone(), key, dir, &mut env, &mut expanded)?;
    }

    dedup_named_rules(&mut expanded);
    Ok(expanded)
}

fn canonical_local_key(lp: &LoadedLocalPack, idx: usize) -> String {
    if let Some(ref p) = lp.path {
        format!("file:{}", p.as_str().to_ascii_lowercase())
    } else if !lp.pack.pack.id.is_empty() {
        format!("local:{}", lp.pack.pack.id.to_ascii_lowercase())
    } else {
        format!("anon:{idx}")
    }
}

fn visit_node(
    mut pack: RulePackV2,
    key: String,
    pack_dir: String,
    env: &mut DagEnv<'_>,
    out: &mut Vec<RulePackV2>,
) -> Result<(), String> {
    if env.visited_unfiltered.contains(&key) || env.active.contains(&key) {
        return Ok(());
    }
    env.active.insert(key.clone());

    // Expand ancestors in an isolated DagEnv when this pack declares `[pack].only` or
    // `[pack].disable` so filtering `inherited` never taints `env.visited_unfiltered` for
    // unfiltered diamond siblings.
    let has_pack_filter = !pack.pack.only.is_empty() || !pack.pack.disable.is_empty();
    let mut sub_env_storage = has_pack_filter.then(|| DagEnv {
        local_by_id: env.local_by_id.clone(),
        disabled_set: env.disabled_set,
        read_rel_file: env.read_rel_file,
        visited_unfiltered: env.visited_unfiltered.clone(),
        visited_filtered: env.visited_filtered.clone(),
        active: env.active.clone(),
    });
    let ext_env: &mut DagEnv<'_> = sub_env_storage.as_mut().unwrap_or(env);

    let mut inherited: Vec<RulePackV2> = Vec::new();
    let extends = pack.pack.extends.clone();
    for ext in &extends {
        let target = ext.target();
        let target_low = target.trim().to_ascii_lowercase();
        if ext_env.disabled_set.contains(&target_low) {
            continue;
        }
        let Some((parent_pack, parent_key, parent_dir)) =
            resolve_target(target, &pack_dir, &pack.pack.id, ext_env)?
        else {
            continue;
        };
        if ext_env.active.contains(&parent_key) {
            continue;
        }

        let only = ext.only_list();
        let disable = ext.disable_list();
        if only.is_empty() && disable.is_empty() {
            if !ext_env.visited_unfiltered.contains(&parent_key) {
                visit_node(parent_pack, parent_key, parent_dir, ext_env, &mut inherited)?;
            }
        } else if !ext_env.visited_unfiltered.contains(&parent_key) {
            let mut norm_only: Vec<String> = only.iter().map(|s| s.to_string()).collect();
            norm_only.sort();
            let mut norm_disable: Vec<String> = disable.iter().map(|s| s.to_string()).collect();
            norm_disable.sort();
            let fkey = (parent_key.clone(), norm_only, norm_disable);
            if ext_env.visited_filtered.insert(fkey) {
                // Expand parent subtree in an isolated visited set so unfiltered visits later
                // can still emit unselected sections from the parent if another edge needs them.
                let mut sub_env = DagEnv {
                    local_by_id: ext_env.local_by_id.clone(),
                    disabled_set: ext_env.disabled_set,
                    read_rel_file: ext_env.read_rel_file,
                    visited_unfiltered: ext_env.visited_unfiltered.clone(),
                    visited_filtered: ext_env.visited_filtered.clone(),
                    active: ext_env.active.clone(),
                };
                let mut sub = Vec::new();
                visit_node(parent_pack, parent_key, parent_dir, &mut sub_env, &mut sub)?;
                for p in &mut sub {
                    apply_only_and_disable(p, only, disable);
                }
                inherited.extend(sub);
            }
        }
    }

    if !pack.pack.only.is_empty() {
        let only_list = pack.pack.only.clone();
        apply_only_and_disable(&mut pack, &only_list, &[]);
        for anc in &mut inherited {
            apply_only_and_disable(anc, &only_list, &[]);
        }
    }

    if !pack.pack.disable.is_empty() {
        let disable_list = pack.pack.disable.clone();
        for anc in &mut inherited {
            apply_only_and_disable(anc, &[], &disable_list);
        }
        for d in &disable_list {
            if !is_section_name(d.as_str()) && !pack.overrides.disable_rules.contains(d) {
                pack.overrides.disable_rules.push(d.clone());
            }
        }
    }

    out.extend(inherited);
    env.active.remove(&key);
    env.visited_unfiltered.insert(key);
    out.push(pack);
    Ok(())
}

fn resolve_target(
    target: &str,
    referrer_dir: &str,
    child_id: &str,
    env: &DagEnv<'_>,
) -> Result<Option<(RulePackV2, String, String)>, String> {
    let t_trimmed = target.trim();
    let t_low = t_trimmed.to_ascii_lowercase();

    if let Some((lkey, lp)) = env.local_by_id.get(&t_low) {
        let dir = lp
            .path
            .as_ref()
            .map(|p| p.dir().to_string())
            .unwrap_or_default();
        return Ok(Some((lp.pack.clone(), lkey.clone(), dir)));
    }

    if looks_like_path_ref(t_trimmed) {
        let norm = normalize_rel_path(referrer_dir, t_trimmed);
        let proj_path = ProjectPath::new(&norm);
        if let Some(bytes) = (env.read_rel_file)(&proj_path) {
            let text = std::str::from_utf8(&bytes)
                .map_err(|e| format!("invalid UTF-8 in extended pack `{norm}`: {e}"))?;
            let pack = parse_pack_bytes(text, &norm)?;
            let key = format!("file:{}", norm.to_ascii_lowercase());
            let dir = proj_path.dir().to_string();
            return Ok(Some((pack, key, dir)));
        }
        // Also check built-in `category/id` if no explicit `./`, `../`, `.toml`, `.json` suffix
        if !t_trimmed.starts_with("./")
            && !t_trimmed.starts_with("../")
            && !t_trimmed.ends_with(".toml")
            && !t_trimmed.ends_with(".json")
            && let Some(entry) = entry_by_id(t_trimmed)
        {
            let key = format!("builtin:{}", entry.rel_path.to_ascii_lowercase());
            return Ok(Some((entry.pack.clone(), key, String::new())));
        }
        return Err(format!(
            "extended pack file `{t_trimmed}` (resolved to `{norm}`) referenced by `{child_id}` not found"
        ));
    }

    if let Some(entry) = entry_by_id(t_trimmed) {
        let key = format!("builtin:{}", entry.rel_path.to_ascii_lowercase());
        return Ok(Some((entry.pack.clone(), key, String::new())));
    }

    Err(format!(
        "unknown pack `{t_trimmed}` referenced in `extends` of `{child_id}`"
    ))
}

fn looks_like_path_ref(s: &str) -> bool {
    s.starts_with("./")
        || s.starts_with("../")
        || s.contains('/')
        || s.ends_with(".toml")
        || s.ends_with(".json")
}

fn parse_pack_bytes(text: &str, path_hint: &str) -> Result<RulePackV2, String> {
    let trimmed = text.trim_start();
    let mut pack: RulePackV2 = if path_hint.ends_with(".json") || trimmed.starts_with('{') {
        serde_json::from_str(trimmed)
            .map_err(|e| format!("invalid JSON RulePackV2 `{path_hint}`: {e}"))?
    } else {
        toml::from_str(trimmed)
            .map_err(|e| format!("invalid TOML RulePackV2 `{path_hint}`: {e}"))?
    };
    if pack.pack.id.is_empty()
        && let Some(stem) = Path::new(path_hint).file_stem().and_then(|s| s.to_str())
    {
        pack.pack.id = SmolStr::new(stem);
    }
    Ok(pack)
}

fn normalize_rel_path(base_dir: &str, rel: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if !base_dir.is_empty() {
        for seg in base_dir.split('/') {
            if !seg.is_empty() && seg != "." {
                parts.push(seg);
            }
        }
    }
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

// ============================================================================
// Partial Reuse (`only` & `disable`) and Child-Overrides-Parent Dedup
// ============================================================================

fn normalize_section_token(s: &str) -> String {
    s.trim().to_ascii_lowercase().replace('-', "_")
}

fn is_section_name(s: &str) -> bool {
    matches!(
        normalize_section_token(s).as_str(),
        "workspace"
            | "runtime"
            | "files"
            | "configs"
            | "implied_deps"
            | "liveness"
            | "boundaries"
            | "metrics"
            | "patterns"
            | "overrides"
    )
}

fn apply_only_and_disable(pack: &mut RulePackV2, only: &[SmolStr], disable: &[SmolStr]) {
    if !only.is_empty() {
        let tokens: HashSet<String> = only.iter().map(|s| normalize_section_token(s)).collect();
        let raw_ids: HashSet<&str> = only.iter().map(|s| s.as_str()).collect();

        if !tokens.contains("workspace") {
            pack.workspace = Default::default();
        }
        if !tokens.contains("runtime") {
            pack.runtime = Default::default();
        }
        if !tokens.contains("overrides") {
            pack.overrides = Default::default();
        }
        if !tokens.contains("files") {
            pack.files
                .retain(|r| r.id.as_deref().is_some_and(|id| raw_ids.contains(id)));
        }
        if !tokens.contains("configs") {
            pack.configs
                .retain(|r| r.id.as_deref().is_some_and(|id| raw_ids.contains(id)));
        }
        if !tokens.contains("implied_deps") {
            pack.implied_deps
                .retain(|r| r.id.as_deref().is_some_and(|id| raw_ids.contains(id)));
        }
        if !tokens.contains("liveness") {
            pack.liveness.retain(|r| raw_ids.contains(r.id.as_str()));
        }
        if !tokens.contains("boundaries") {
            pack.boundaries.retain(|r| raw_ids.contains(r.id.as_str()));
        }
        if !tokens.contains("metrics") {
            pack.metrics.retain(|r| raw_ids.contains(r.id.as_str()));
        }
        if !tokens.contains("patterns") {
            pack.patterns.retain(|r| raw_ids.contains(r.id.as_str()));
        }
    }

    if !disable.is_empty() {
        let tokens: HashSet<String> = disable.iter().map(|s| normalize_section_token(s)).collect();
        let raw_ids: HashSet<&str> = disable.iter().map(|s| s.as_str()).collect();

        if tokens.contains("workspace") {
            pack.workspace = Default::default();
        }
        if tokens.contains("runtime") {
            pack.runtime = Default::default();
        }
        if tokens.contains("overrides") {
            pack.overrides = Default::default();
        }
        if tokens.contains("files") {
            pack.files.clear();
        } else {
            pack.files
                .retain(|r| !r.id.as_deref().is_some_and(|id| raw_ids.contains(id)));
        }
        if tokens.contains("configs") {
            pack.configs.clear();
        } else {
            pack.configs
                .retain(|r| !r.id.as_deref().is_some_and(|id| raw_ids.contains(id)));
        }
        if tokens.contains("implied_deps") {
            pack.implied_deps.clear();
        } else {
            pack.implied_deps
                .retain(|r| !r.id.as_deref().is_some_and(|id| raw_ids.contains(id)));
        }
        if tokens.contains("liveness") {
            pack.liveness.clear();
        } else {
            pack.liveness.retain(|r| !raw_ids.contains(r.id.as_str()));
        }
        if tokens.contains("boundaries") {
            pack.boundaries.clear();
        } else {
            pack.boundaries.retain(|r| !raw_ids.contains(r.id.as_str()));
        }
        if tokens.contains("metrics") {
            pack.metrics.clear();
        } else {
            pack.metrics.retain(|r| !raw_ids.contains(r.id.as_str()));
        }
        if tokens.contains("patterns") {
            pack.patterns.clear();
        } else {
            pack.patterns.retain(|r| !raw_ids.contains(r.id.as_str()));
        }
    }
}

/// Across an expanded post-order pack sequence (`parents` before `children`),
/// keep only the **last (child-most)** rule for any duplicate non-empty rule ID.
pub fn dedup_named_rules(packs: &mut [RulePackV2]) {
    dedup_list(packs, |p| &mut p.files, |r| r.id.as_deref());
    dedup_list(packs, |p| &mut p.configs, |r| r.id.as_deref());
    dedup_list(packs, |p| &mut p.implied_deps, |r| r.id.as_deref());
    dedup_list(packs, |p| &mut p.liveness, |r| Some(r.id.as_str()));
    dedup_list(packs, |p| &mut p.boundaries, |r| Some(r.id.as_str()));
    dedup_list(packs, |p| &mut p.metrics, |r| Some(r.id.as_str()));
    dedup_list(packs, |p| &mut p.patterns, |r| Some(r.id.as_str()));
    dedup_list(
        packs,
        |p| &mut p.workspace.subpackage_kinds,
        |r| Some(r.pattern.as_str()),
    );
}

fn dedup_list<T>(
    packs: &mut [RulePackV2],
    get_vec: fn(&mut RulePackV2) -> &mut Vec<T>,
    get_id: fn(&T) -> Option<&str>,
) {
    let mut last_pos: HashMap<String, (usize, usize)> = HashMap::new();
    for (p_idx, p) in packs.iter_mut().enumerate() {
        let vec = get_vec(p);
        for (r_idx, item) in vec.iter().enumerate() {
            if let Some(id) = get_id(item)
                && !id.is_empty()
            {
                last_pos.insert(id.to_string(), (p_idx, r_idx));
            }
        }
    }
    for (p_idx, p) in packs.iter_mut().enumerate() {
        let vec = get_vec(p);
        let mut r_idx = 0usize;
        vec.retain(|item| {
            let keep = match get_id(item) {
                Some(id) if !id.is_empty() => last_pos.get(id) == Some(&(p_idx, r_idx)),
                _ => true,
            };
            r_idx += 1;
            keep
        });
    }
}
