//! Language-agnostic Block A `RulePackV2` execution in `kndo-graph`.
//!
//! Executes `[[configs]]` (JSON/JSONC, YAML, TOML, CSS `@rule`, and source imports/strings),
//! `[[files]]` role overrides (applied post-cache so disk cache stays pure), and `[workspace]`
//! hooks with zero language or ecosystem literals.

use crate::project::assign_unit;
use crate::resolve::ExtractedFile;
use crate::source::FileSource;
use globset::{Glob, GlobMatcher};
use kndo_model::{
    ConfigEmitKind, ConfigExtractorKind, DepScope, DependencySpec, FileRole, PathAlias,
    ProjectPath, RulePackV2, UnitSpec,
};
use smol_str::SmolStr;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Post-cache file role overrides collected from `[[configs]]` (`emit = "file-role"`)
/// and `[[files]]` (`role = ...`).
pub type FileRoleOverrides = HashMap<ProjectPath, FileRole>;

/// Collect all directory names excluded by active `RulePackV2` packs (`workspace.ignore_dirs`
/// and `runtime.ignore_dirs`).
pub fn collect_pack_ignore_dirs(packs: &[RulePackV2]) -> Vec<String> {
    let mut dirs = Vec::new();
    for p in packs {
        for d in &p.workspace.ignore_dirs {
            dirs.push(d.to_string());
        }
        for d in &p.runtime.ignore_dirs {
            dirs.push(d.to_string());
        }
    }
    dirs.sort();
    dirs.dedup();
    dirs
}

/// Apply `[workspace]` rules from active `RulePackV2` packs to discovered units and paths.
pub fn apply_workspace_hooks(
    all_paths: &[ProjectPath],
    source: &dyn FileSource,
    units: &mut [UnitSpec],
    launched_paths: &mut Vec<ProjectPath>,
    packs: &[RulePackV2],
) {
    for pack in packs {
        let ws = &pack.workspace;
        let eco = pack.pack.ecosystem.as_deref();

        // 1. Subpackage kind overrides.
        for rule in &ws.subpackage_kinds {
            if let Some(matcher) = compile_glob(rule.pattern.as_str()) {
                for u in units.iter_mut() {
                    if eco.is_some_and(|e| u.ecosystem.as_str() != e) {
                        continue;
                    }
                    if matcher.is_match(u.root_dir.as_str()) {
                        u.kind = rule.kind;
                    }
                }
            }
        }

        // 2. Workspace dependency policy (optionally scoped by workspace config member paths).
        let mut member_matchers: Vec<GlobMatcher> = Vec::new();
        if !ws.config_files.is_empty() && !ws.member_paths.is_empty() {
            let cfg_matchers: Vec<GlobMatcher> = ws
                .config_files
                .iter()
                .filter_map(|p| compile_glob(p.as_str()))
                .collect();
            for path in all_paths {
                if cfg_matchers.iter().any(|m| m.is_match(path.as_str()))
                    && let Ok(bytes) = source.read_file(path)
                {
                    let text = String::from_utf8_lossy(&bytes);
                    if let Some(val) = parse_by_extension(path, &text) {
                        for sel in &ws.member_paths {
                            for (_, member_glob) in eval_selector_str(&val, sel.as_str()) {
                                let norm = normalize_rel_path(path.dir(), &member_glob);
                                if let Some(m) = compile_glob(&norm) {
                                    member_matchers.push(m);
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(policy) = ws.dep_policy
            && (ws.member_paths.is_empty() || !member_matchers.is_empty())
        {
            for u in units.iter_mut() {
                if eco.is_some_and(|e| u.ecosystem.as_str() != e) {
                    continue;
                }
                if ws.member_paths.is_empty()
                    || u.root_dir.as_str().is_empty()
                    || member_matchers
                        .iter()
                        .any(|m| m.is_match(u.root_dir.as_str()))
                {
                    u.dep_policy = policy;
                }
            }
        }

        // 3. Entry globs -> launched_paths.
        if !ws.entry_globs.is_empty() {
            let matchers: Vec<GlobMatcher> = ws
                .entry_globs
                .iter()
                .filter_map(|g| compile_glob(g.as_str()))
                .collect();
            for path in all_paths {
                if matchers.iter().any(|m| m.is_match(path.as_str())) {
                    launched_paths.push(path.clone());
                }
            }
        }
    }
}

/// Phase 1: Execute non-source `[[configs]]` rules (`JsonPath`, `YamlPath`, `TomlPath`, `CssAtRule`, `LineList`)
/// before source file extraction.
pub fn apply_pre_extract_configs(
    all_paths: &[ProjectPath],
    source: &dyn FileSource,
    units: &mut [UnitSpec],
    path_aliases: &mut Vec<PathAlias>,
    launched_paths: &mut Vec<ProjectPath>,
    role_overrides: &mut FileRoleOverrides,
    packs: &[RulePackV2],
) {
    let existing_paths: HashSet<&ProjectPath> = all_paths.iter().collect();
    let disabled_rules: HashSet<&str> = packs
        .iter()
        .flat_map(|p| p.overrides.disable_rules.iter().map(|s| s.as_str()))
        .collect();
    for pack in packs {
        let eco = pack.pack.ecosystem.as_deref();
        for rule in &pack.configs {
            if rule
                .id
                .as_deref()
                .is_some_and(|id| disabled_rules.contains(id))
            {
                continue;
            }
            if matches!(rule.extractor, ConfigExtractorKind::SourceImportsAndStrings) {
                continue;
            }
            let file_matchers: Vec<GlobMatcher> = rule
                .files
                .iter()
                .filter_map(|f| compile_glob(f.as_str()))
                .collect();
            if file_matchers.is_empty() {
                continue;
            }
            for path in all_paths {
                if !file_matchers.iter().any(|m| m.is_match(path.as_str())) {
                    continue;
                }
                let Ok(bytes) = source.read_file(path) else {
                    continue;
                };
                let items = extract_config_items(rule, &bytes, None);
                emit_config_items(
                    rule,
                    path,
                    eco,
                    items,
                    &existing_paths,
                    all_paths,
                    units,
                    path_aliases,
                    launched_paths,
                    role_overrides,
                );
            }
        }
    }
}

/// Phase 2: Execute `SourceImportsAndStrings` `[[configs]]` rules and `[[files]]` role overrides
/// **after** `cache.finish(...)` so disk cache stays pure per-file.
#[allow(clippy::too_many_arguments)]
pub fn apply_post_cache_rules(
    all_paths: &[ProjectPath],
    source: &dyn FileSource,
    extracted: &mut [ExtractedFile],
    units: &mut [UnitSpec],
    path_aliases: &mut Vec<PathAlias>,
    launched_paths: &mut Vec<ProjectPath>,
    role_overrides: &mut FileRoleOverrides,
    packs: &[RulePackV2],
) {
    let existing_paths: HashSet<&ProjectPath> = all_paths.iter().collect();
    let disabled_rules: HashSet<&str> = packs
        .iter()
        .flat_map(|p| p.overrides.disable_rules.iter().map(|s| s.as_str()))
        .collect();
    let extracted_by_path: HashMap<ProjectPath, usize> = extracted
        .iter()
        .enumerate()
        .map(|(i, ef)| (ef.path.clone(), i))
        .collect();

    for pack in packs {
        let eco = pack.pack.ecosystem.as_deref();
        for rule in &pack.configs {
            if rule
                .id
                .as_deref()
                .is_some_and(|id| disabled_rules.contains(id))
            {
                continue;
            }
            if !matches!(rule.extractor, ConfigExtractorKind::SourceImportsAndStrings) {
                continue;
            }
            let file_matchers: Vec<GlobMatcher> = rule
                .files
                .iter()
                .filter_map(|f| compile_glob(f.as_str()))
                .collect();
            if file_matchers.is_empty() {
                continue;
            }
            for path in all_paths {
                if !file_matchers.iter().any(|m| m.is_match(path.as_str())) {
                    continue;
                }
                let Ok(bytes) = source.read_file(path) else {
                    continue;
                };
                let ef_ref = extracted_by_path.get(path).map(|&idx| &extracted[idx]);
                let items = extract_config_items(rule, &bytes, ef_ref);
                emit_config_items(
                    rule,
                    path,
                    eco,
                    items,
                    &existing_paths,
                    all_paths,
                    units,
                    path_aliases,
                    launched_paths,
                    role_overrides,
                );
            }
        }
    }

    // Apply `[[files]]` role rules + any `ConfigEmitKind::FileRole` overrides to `ExtractedFile`.
    for pack in packs {
        for frule in &pack.files {
            if frule
                .id
                .as_deref()
                .is_some_and(|id| disabled_rules.contains(id))
            {
                continue;
            }
            let Some(role) = frule.role else {
                continue;
            };
            let Some(matcher) = compile_glob(frule.pattern.as_str()) else {
                continue;
            };
            for ef in extracted.iter_mut() {
                if matcher.is_match(ef.path.as_str()) {
                    ef.ir.role = role;
                }
            }
        }
    }
    for ef in extracted.iter_mut() {
        if let Some(&role) = role_overrides.get(&ef.path) {
            ef.ir.role = role;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_config_items(
    rule: &kndo_model::ConfigRule,
    config_path: &ProjectPath,
    eco: Option<&str>,
    items: Vec<(Option<String>, String)>,
    existing_paths: &HashSet<&ProjectPath>,
    all_paths: &[ProjectPath],
    units: &mut [UnitSpec],
    path_aliases: &mut Vec<PathAlias>,
    launched_paths: &mut Vec<ProjectPath>,
    role_overrides: &mut FileRoleOverrides,
) {
    let items = if let Some(ref const_val) = rule.emit_value {
        if items.is_empty() {
            return;
        }
        vec![(None, const_val.to_string())]
    } else {
        items
    };
    let config_dir = config_path.dir();
    let mut alias_targets: BTreeMap<String, Vec<ProjectPath>> = BTreeMap::new();

    for (key_ctx, raw_val) in items {
        let mut val = raw_val;
        if let Some(strip) = &rule.strip_prefix
            && let Some(rest) = val.strip_prefix(strip.as_str())
        {
            val = rest.to_string();
        }
        if let Some(add) = &rule.add_prefix {
            val = format!("{}{}", add.as_str(), val);
        }
        if val.is_empty() {
            continue;
        }

        match rule.emit {
            ConfigEmitKind::ToolInvocation => {
                if let Some(uid) = assign_unit(config_path, eco, units)
                    .or_else(|| assign_unit(config_path, None, units))
                {
                    let u = &mut units[uid.0 as usize];
                    let tok = SmolStr::new(&val);
                    if !u.tool_invocations.contains(&tok) {
                        u.tool_invocations.push(tok);
                    }
                }
            }
            ConfigEmitKind::LaunchedFile => {
                for p in resolve_config_paths(config_dir, &val, existing_paths, all_paths) {
                    launched_paths.push(p);
                }
            }
            ConfigEmitKind::PathAlias => {
                let prefix = key_ctx
                    .or_else(|| rule.add_prefix.as_ref().map(|p| p.to_string()))
                    .unwrap_or_default();
                let cleaned = val.trim_end_matches('*').trim_end_matches('/');
                let norm = normalize_rel_path(config_dir, cleaned);
                let target_path = ProjectPath::new(norm);
                alias_targets.entry(prefix).or_default().push(target_path);
            }
            ConfigEmitKind::Dependency => {
                if let Some(uid) = assign_unit(config_path, eco, units)
                    .or_else(|| assign_unit(config_path, None, units))
                {
                    let u = &mut units[uid.0 as usize];
                    let dep_name = SmolStr::new(&val);
                    let import_names = if rule.normalize_import_separators {
                        let norm = val.to_ascii_lowercase().replace(['-', '.'], "_");
                        if norm != val {
                            vec![SmolStr::new(norm)]
                        } else {
                            Vec::new()
                        }
                    } else {
                        Vec::new()
                    };
                    if let Some(existing) = u.dependencies.iter_mut().find(|d| d.name == dep_name) {
                        for name in import_names {
                            if !existing.import_names.contains(&name) {
                                existing.import_names.push(name);
                            }
                        }
                    } else {
                        u.dependencies.push(DependencySpec {
                            name: dep_name,
                            import_names,
                            version: None,
                            scope: rule.scope.unwrap_or(DepScope::Runtime),
                            is_workspace_local: false,
                        });
                    }
                }
            }
            ConfigEmitKind::Entry => {
                let resolved = resolve_config_paths(config_dir, &val, existing_paths, all_paths);
                if let Some(uid) = assign_unit(config_path, eco, units)
                    .or_else(|| assign_unit(config_path, None, units))
                {
                    let u = &mut units[uid.0 as usize];
                    for p in resolved {
                        if !u.entries.contains(&p) {
                            u.entries.push(p);
                        }
                    }
                }
            }
            ConfigEmitKind::FileRole => {
                let role = rule.role.unwrap_or(FileRole::Tooling);
                for p in resolve_config_paths(config_dir, &val, existing_paths, all_paths) {
                    role_overrides.insert(p, role);
                }
            }
        }
    }

    for (prefix, targets) in alias_targets {
        if !prefix.is_empty() && !targets.is_empty() {
            path_aliases.push(PathAlias {
                prefix: SmolStr::new(prefix),
                targets,
            });
        }
    }
}

fn resolve_config_paths(
    base_dir: &str,
    raw: &str,
    existing_paths: &HashSet<&ProjectPath>,
    all_paths: &[ProjectPath],
) -> Vec<ProjectPath> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let norm = if let Some(abs) = trimmed.strip_prefix('/') {
        normalize_rel_path("", abs)
    } else {
        normalize_rel_path(base_dir, trimmed)
    };
    if norm.contains('*') || norm.contains('?') {
        if let Some(matcher) = compile_glob(&norm) {
            return all_paths
                .iter()
                .filter(|p| matcher.is_match(p.as_str()))
                .cloned()
                .collect();
        }
        return Vec::new();
    }
    let candidate = ProjectPath::new(norm);
    if existing_paths.contains(&candidate) {
        vec![candidate]
    } else {
        Vec::new()
    }
}

fn extract_config_items(
    rule: &kndo_model::ConfigRule,
    bytes: &[u8],
    extracted: Option<&ExtractedFile>,
) -> Vec<(Option<String>, String)> {
    let text = String::from_utf8_lossy(bytes);
    let match_containers = rule.emit_value.is_some();
    match rule.extractor {
        ConfigExtractorKind::JsonPath => {
            let Some(val) = parse_jsonc(&text) else {
                return Vec::new();
            };
            collect_path_selectors(&val, &rule.paths, match_containers)
        }
        ConfigExtractorKind::YamlPath => {
            let Some(val) = parse_yaml(&text) else {
                return Vec::new();
            };
            collect_path_selectors(&val, &rule.paths, match_containers)
        }
        ConfigExtractorKind::TomlPath => {
            let Some(val) = parse_toml(&text) else {
                return Vec::new();
            };
            collect_path_selectors(&val, &rule.paths, match_containers)
        }
        ConfigExtractorKind::CssAtRule => extract_css_at_rules(bytes, &rule.paths)
            .into_iter()
            .map(|s| (None, s))
            .collect(),
        ConfigExtractorKind::SourceImportsAndStrings => {
            extract_source_imports_and_strings(bytes, extracted, &rule.paths)
                .into_iter()
                .map(|s| (None, s))
                .collect()
        }
        ConfigExtractorKind::LineList => extract_line_list(bytes, &rule.paths)
            .into_iter()
            .map(|s| (None, s))
            .collect(),
    }
}

fn collect_path_selectors(
    val: &ConfigVal,
    paths: &[SmolStr],
    match_containers: bool,
) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    for sel in paths {
        out.extend(eval_selector_str_inner(val, sel.as_str(), match_containers));
    }
    out
}

fn parse_by_extension(path: &ProjectPath, text: &str) -> Option<ConfigVal> {
    match path.extension() {
        Some("json") | Some("jsonc") => parse_jsonc(text),
        Some("yaml") | Some("yml") => parse_yaml(text),
        Some("toml") => parse_toml(text),
        _ => None,
    }
}

// ============================================================================
// Unified Config Value & Generic Path Selector Evaluator
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConfigVal {
    Null,
    Scalar(String),
    Seq(Vec<ConfigVal>),
    Map(Vec<(String, ConfigVal)>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PathSeg {
    Key(String),
    Wildcard,
    Index(usize),
    Keys,
}

fn parse_selector(selector: &str) -> Vec<PathSeg> {
    let mut segs = Vec::new();
    let bytes = selector.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'.' {
            i += 1;
            continue;
        }
        if bytes[i] == b'[' {
            i += 1;
            if let Some(close_rel) = selector[i..].find(']') {
                let inner = selector[i..i + close_rel].trim();
                i += close_rel + 1;
                if inner == "*" {
                    segs.push(PathSeg::Wildcard);
                } else if (inner.starts_with('"') && inner.ends_with('"') && inner.len() >= 2)
                    || (inner.starts_with('\'') && inner.ends_with('\'') && inner.len() >= 2)
                {
                    segs.push(PathSeg::Key(inner[1..inner.len() - 1].to_string()));
                } else if let Ok(idx) = inner.parse::<usize>() {
                    segs.push(PathSeg::Index(idx));
                } else if !inner.is_empty() {
                    segs.push(PathSeg::Key(inner.to_string()));
                }
                continue;
            }
        }
        let start = i;
        while i < bytes.len() && bytes[i] != b'.' && bytes[i] != b'[' {
            i += 1;
        }
        let tok = &selector[start..i];
        if tok == "*" {
            segs.push(PathSeg::Wildcard);
        } else if tok == "@keys" {
            segs.push(PathSeg::Keys);
        } else if !tok.is_empty() {
            segs.push(PathSeg::Key(tok.to_string()));
        }
    }
    segs
}

fn eval_selector_str(val: &ConfigVal, selector: &str) -> Vec<(Option<String>, String)> {
    eval_selector_str_inner(val, selector, false)
}

fn eval_selector_str_inner(
    val: &ConfigVal,
    selector: &str,
    match_containers: bool,
) -> Vec<(Option<String>, String)> {
    let segs = parse_selector(selector);
    if segs.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    eval_selector(val, &segs, None, match_containers, &mut out);
    out
}

fn eval_selector(
    val: &ConfigVal,
    segs: &[PathSeg],
    key_ctx: Option<&str>,
    match_containers: bool,
    out: &mut Vec<(Option<String>, String)>,
) {
    let Some((head, rest)) = segs.split_first() else {
        match val {
            ConfigVal::Scalar(s) => {
                if !match_containers || (!s.trim().is_empty() && s != "false") {
                    out.push((key_ctx.map(str::to_string), s.clone()));
                }
            }
            ConfigVal::Seq(items) => {
                if match_containers {
                    if !items.is_empty() {
                        out.push((key_ctx.map(str::to_string), String::new()));
                    }
                } else {
                    for item in items {
                        if let ConfigVal::Scalar(s) = item {
                            out.push((key_ctx.map(str::to_string), s.clone()));
                        }
                    }
                }
            }
            ConfigVal::Map(entries) => {
                if match_containers && !entries.is_empty() {
                    out.push((key_ctx.map(str::to_string), String::new()));
                }
            }
            ConfigVal::Null => {}
        }
        return;
    };

    match head {
        PathSeg::Key(k) => {
            if let ConfigVal::Map(entries) = val {
                for (ek, ev) in entries {
                    if ek == k {
                        eval_selector(ev, rest, Some(ek.as_str()), match_containers, out);
                    }
                }
            }
        }
        PathSeg::Wildcard => match val {
            ConfigVal::Map(entries) => {
                for (ek, ev) in entries {
                    eval_selector(ev, rest, Some(ek.as_str()), match_containers, out);
                }
            }
            ConfigVal::Seq(items) => {
                for item in items {
                    eval_selector(item, rest, key_ctx, match_containers, out);
                }
            }
            ConfigVal::Null | ConfigVal::Scalar(_) => {}
        },
        PathSeg::Index(idx) => {
            if let ConfigVal::Seq(items) = val
                && let Some(item) = items.get(*idx)
            {
                eval_selector(item, rest, key_ctx, match_containers, out);
            }
        }
        PathSeg::Keys => {
            if let ConfigVal::Map(entries) = val {
                for (ek, _) in entries {
                    if rest.is_empty() {
                        out.push((Some(ek.clone()), ek.clone()));
                    } else {
                        eval_selector(
                            &ConfigVal::Scalar(ek.clone()),
                            rest,
                            Some(ek.as_str()),
                            match_containers,
                            out,
                        );
                    }
                }
            }
        }
    }
}

// ============================================================================
// 1. JSON / JSONC Extractor
// ============================================================================

fn strip_jsonc(input: &str) -> String {
    let input = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let bytes = input.as_bytes();
    let mut no_comments = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut in_str = false;

    while i < bytes.len() {
        if in_str {
            no_comments.push(bytes[i]);
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                no_comments.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                in_str = false;
            }
            i += 1;
        } else if bytes[i] == b'"' {
            in_str = true;
            no_comments.push(b'"');
            i += 1;
        } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    no_comments.push(b'\n');
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            no_comments.push(bytes[i]);
            i += 1;
        }
    }

    // Strip trailing commas before `]` or `}` outside strings.
    let mut cleaned = Vec::with_capacity(no_comments.len());
    let mut j = 0;
    in_str = false;
    while j < no_comments.len() {
        let b = no_comments[j];
        if in_str {
            cleaned.push(b);
            if b == b'\\' && j + 1 < no_comments.len() {
                cleaned.push(no_comments[j + 1]);
                j += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            j += 1;
        } else if b == b'"' {
            in_str = true;
            cleaned.push(b'"');
            j += 1;
        } else if b == b',' {
            let mut k = j + 1;
            while k < no_comments.len() && no_comments[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < no_comments.len() && (no_comments[k] == b']' || no_comments[k] == b'}') {
                j += 1;
                continue;
            }
            cleaned.push(b',');
            j += 1;
        } else {
            cleaned.push(b);
            j += 1;
        }
    }

    String::from_utf8(cleaned).unwrap_or_else(|_| input.to_string())
}

fn json_to_config_val(v: serde_json::Value) -> ConfigVal {
    match v {
        serde_json::Value::Null => ConfigVal::Null,
        serde_json::Value::Bool(b) => ConfigVal::Scalar(b.to_string()),
        serde_json::Value::Number(n) => ConfigVal::Scalar(n.to_string()),
        serde_json::Value::String(s) => ConfigVal::Scalar(s),
        serde_json::Value::Array(arr) => {
            ConfigVal::Seq(arr.into_iter().map(json_to_config_val).collect())
        }
        serde_json::Value::Object(obj) => ConfigVal::Map(
            obj.into_iter()
                .map(|(k, v)| (k, json_to_config_val(v)))
                .collect(),
        ),
    }
}

pub(crate) fn parse_jsonc(text: &str) -> Option<ConfigVal> {
    let cleaned = strip_jsonc(text);
    serde_json::from_str::<serde_json::Value>(&cleaned)
        .ok()
        .map(json_to_config_val)
}

// ============================================================================
// 2. TOML Extractor
// ============================================================================

fn toml_to_config_val(v: toml::Value) -> ConfigVal {
    match v {
        toml::Value::String(s) => ConfigVal::Scalar(s),
        toml::Value::Integer(i) => ConfigVal::Scalar(i.to_string()),
        toml::Value::Float(f) => ConfigVal::Scalar(f.to_string()),
        toml::Value::Boolean(b) => ConfigVal::Scalar(b.to_string()),
        toml::Value::Datetime(d) => ConfigVal::Scalar(d.to_string()),
        toml::Value::Array(arr) => {
            ConfigVal::Seq(arr.into_iter().map(toml_to_config_val).collect())
        }
        toml::Value::Table(tbl) => ConfigVal::Map(
            tbl.into_iter()
                .map(|(k, v)| (k, toml_to_config_val(v)))
                .collect(),
        ),
    }
}

pub(crate) fn parse_toml(text: &str) -> Option<ConfigVal> {
    toml::from_str::<toml::Value>(text)
        .ok()
        .map(toml_to_config_val)
}

// ============================================================================
// 3. Pure-Rust Indentation-Aware YAML Subset Parser
// ============================================================================

struct YamlLine<'a> {
    indent: usize,
    text: &'a str,
    raw_idx: usize,
}

pub(crate) fn parse_yaml(input: &str) -> Option<ConfigVal> {
    let raw_lines: Vec<&str> = input.lines().collect();
    let mut lines: Vec<YamlLine<'_>> = Vec::new();
    for (raw_idx, &raw) in raw_lines.iter().enumerate() {
        let stripped = strip_yaml_comment(raw);
        let trimmed_end = stripped.trim_end();
        if trimmed_end.trim().is_empty() {
            continue;
        }
        let indent = trimmed_end.bytes().take_while(|&b| b == b' ').count();
        let text = &trimmed_end[indent..];
        if indent == 0 && (text == "---" || text == "..." || text.starts_with("%YAML")) {
            continue;
        }
        lines.push(YamlLine {
            indent,
            text,
            raw_idx,
        });
    }
    if lines.is_empty() {
        return None;
    }
    let mut pos = 0;
    let min_indent = lines[0].indent;
    Some(parse_yaml_block(&lines, &raw_lines, &mut pos, min_indent))
}

fn strip_yaml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
        } else if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
        } else if b == b'\'' {
            in_single = true;
        } else if b == b'"' {
            in_double = true;
        } else if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn is_yaml_seq_item(text: &str) -> bool {
    text == "-" || text.starts_with("- ")
}

fn parse_yaml_block(
    lines: &[YamlLine<'_>],
    raw_lines: &[&str],
    pos: &mut usize,
    min_indent: usize,
) -> ConfigVal {
    if *pos >= lines.len() || lines[*pos].indent < min_indent {
        return ConfigVal::Null;
    }
    if is_yaml_seq_item(lines[*pos].text) {
        parse_yaml_seq(lines, raw_lines, pos, lines[*pos].indent)
    } else if split_yaml_mapping_kv(lines[*pos].text).is_some() {
        parse_yaml_map(lines, raw_lines, pos, lines[*pos].indent)
    } else if let Some(header) = parse_yaml_block_header(lines[*pos].text) {
        let hdr_indent = lines[*pos].indent;
        let header_raw_idx = lines[*pos].raw_idx;
        *pos += 1;
        parse_yaml_block_scalar(header, raw_lines, header_raw_idx, hdr_indent, lines, pos)
    } else {
        let val = parse_yaml_inline(lines[*pos].text);
        *pos += 1;
        val
    }
}

fn parse_yaml_seq(
    lines: &[YamlLine<'_>],
    raw_lines: &[&str],
    pos: &mut usize,
    seq_indent: usize,
) -> ConfigVal {
    let mut items = Vec::new();
    while *pos < lines.len() {
        let line = &lines[*pos];
        if line.indent < seq_indent || line.indent != seq_indent || !is_yaml_seq_item(line.text) {
            break;
        }
        let after_dash = line.text[1..].trim_start();
        let dash_offset = line.text.len() - after_dash.len();
        let item_col = seq_indent + dash_offset;
        *pos += 1;

        if after_dash.is_empty() {
            if *pos < lines.len() && lines[*pos].indent > seq_indent {
                let child_indent = lines[*pos].indent;
                items.push(parse_yaml_block(lines, raw_lines, pos, child_indent));
            } else {
                items.push(ConfigVal::Null);
            }
        } else if is_yaml_seq_item(after_dash) {
            // Nested sequence starting on the same line: `- - x`
            let mut sub_entries = vec![parse_yaml_inline(after_dash[1..].trim_start())];
            while *pos < lines.len()
                && lines[*pos].indent >= item_col
                && is_yaml_seq_item(lines[*pos].text)
            {
                let nested_indent = lines[*pos].indent;
                if let ConfigVal::Seq(more) = parse_yaml_seq(lines, raw_lines, pos, nested_indent) {
                    sub_entries.extend(more);
                }
            }
            items.push(ConfigVal::Seq(sub_entries));
        } else if let Some((k, rest)) = split_yaml_mapping_kv(after_dash) {
            let mut entries = Vec::new();
            let first_val = parse_yaml_mapping_value(
                lines, raw_lines, pos, item_col, rest, /* allow_same_indent_seq */ true,
            );
            entries.push((k, first_val));
            while *pos < lines.len()
                && lines[*pos].indent == item_col
                && !is_yaml_seq_item(lines[*pos].text)
                && split_yaml_mapping_kv(lines[*pos].text).is_some()
            {
                if let Some((nk, nrest)) = split_yaml_mapping_kv(lines[*pos].text) {
                    *pos += 1;
                    let nv = parse_yaml_mapping_value(lines, raw_lines, pos, item_col, nrest, true);
                    entries.push((nk, nv));
                } else {
                    break;
                }
            }
            items.push(ConfigVal::Map(entries));
        } else if let Some(header) = parse_yaml_block_header(after_dash) {
            let header_raw_idx = lines[*pos - 1].raw_idx;
            items.push(parse_yaml_block_scalar(
                header,
                raw_lines,
                header_raw_idx,
                seq_indent,
                lines,
                pos,
            ));
        } else {
            items.push(parse_yaml_inline(after_dash));
        }
    }
    ConfigVal::Seq(items)
}

fn parse_yaml_map(
    lines: &[YamlLine<'_>],
    raw_lines: &[&str],
    pos: &mut usize,
    map_indent: usize,
) -> ConfigVal {
    let mut entries = Vec::new();
    while *pos < lines.len() {
        let line = &lines[*pos];
        if line.indent < map_indent || line.indent != map_indent || is_yaml_seq_item(line.text) {
            break;
        }
        let Some((k, rest)) = split_yaml_mapping_kv(line.text) else {
            break;
        };
        *pos += 1;
        let val = parse_yaml_mapping_value(lines, raw_lines, pos, map_indent, rest, true);
        entries.push((k, val));
    }
    ConfigVal::Map(entries)
}

#[derive(Clone, Copy)]
struct YamlBlockHeader {
    folded: bool,
    explicit_indent: Option<usize>,
}

fn parse_yaml_block_header(s: &str) -> Option<YamlBlockHeader> {
    let trimmed = s.trim();
    let mut chars = trimmed.chars();
    let folded = match chars.next()? {
        '|' => false,
        '>' => true,
        _ => return None,
    };
    let mut chomp_seen = false;
    let mut explicit_indent = None;
    for c in chars {
        match c {
            '-' | '+' if !chomp_seen => chomp_seen = true,
            '1'..='9' if explicit_indent.is_none() => {
                explicit_indent = Some((c as u8 - b'0') as usize);
            }
            _ => return None,
        }
    }
    Some(YamlBlockHeader {
        folded,
        explicit_indent,
    })
}

fn parse_yaml_block_scalar(
    header: YamlBlockHeader,
    raw_lines: &[&str],
    header_raw_idx: usize,
    parent_indent: usize,
    lines: &[YamlLine<'_>],
    pos: &mut usize,
) -> ConfigVal {
    let mut buf: Vec<&str> = Vec::new();
    let mut scalar_indent: Option<usize> = header.explicit_indent.map(|n| parent_indent + n);
    let mut pending_blanks = 0usize;
    let mut raw_i = header_raw_idx + 1;
    while raw_i < raw_lines.len() {
        let raw = raw_lines[raw_i].trim_end();
        if raw.trim().is_empty() {
            if scalar_indent.is_some() {
                pending_blanks += 1;
            }
            raw_i += 1;
            continue;
        }
        let line_indent = raw.bytes().take_while(|&b| b == b' ').count();
        if line_indent <= parent_indent {
            break;
        }
        let base = *scalar_indent.get_or_insert(line_indent);
        if line_indent < base {
            break;
        }
        buf.extend(std::iter::repeat_n("", pending_blanks));
        pending_blanks = 0;
        buf.push(&raw[base..]);
        raw_i += 1;
    }
    while *pos < lines.len() && lines[*pos].raw_idx < raw_i {
        *pos += 1;
    }
    let sep = if header.folded { " " } else { "\n" };
    ConfigVal::Scalar(buf.join(sep))
}

fn parse_yaml_mapping_value(
    lines: &[YamlLine<'_>],
    raw_lines: &[&str],
    pos: &mut usize,
    parent_indent: usize,
    rest: &str,
    allow_same_indent_seq: bool,
) -> ConfigVal {
    let rest_trimmed = rest.trim();
    if let Some(header) = parse_yaml_block_header(rest_trimmed) {
        let header_raw_idx = lines[*pos - 1].raw_idx;
        return parse_yaml_block_scalar(
            header,
            raw_lines,
            header_raw_idx,
            parent_indent,
            lines,
            pos,
        );
    }
    if rest_trimmed.is_empty() {
        if *pos < lines.len() {
            let next = &lines[*pos];
            if next.indent > parent_indent
                || (allow_same_indent_seq
                    && next.indent == parent_indent
                    && is_yaml_seq_item(next.text))
            {
                let child_indent = next.indent;
                return parse_yaml_block(lines, raw_lines, pos, child_indent);
            }
        }
        return ConfigVal::Null;
    }
    parse_yaml_inline(rest_trimmed)
}

fn split_yaml_mapping_kv(text: &str) -> Option<(String, &str)> {
    let bytes = text.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
        } else if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
        } else if b == b'\'' {
            in_single = true;
        } else if b == b'"' {
            in_double = true;
        } else if b == b':' && (i + 1 == bytes.len() || bytes[i + 1].is_ascii_whitespace()) {
            let raw_key = text[..i].trim();
            let rest = &text[i + 1..];
            let key = unquote_yaml_scalar(raw_key);
            return Some((key, rest));
        }
        i += 1;
    }
    None
}

fn strip_yaml_tag_or_anchor(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if s.starts_with('&') || s.starts_with('!') {
            if let Some(ws) = s.find(char::is_whitespace) {
                s = &s[ws..];
                continue;
            }
            return "";
        }
        break;
    }
    s.trim()
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let s = strip_yaml_tag_or_anchor(raw);
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        unescape_double_quoted(&s[1..s.len() - 1])
    } else if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        s[1..s.len() - 1].replace("''", "'")
    } else {
        s.to_string()
    }
}

fn unescape_double_quoted(inner: &str) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_yaml_inline(raw: &str) -> ConfigVal {
    let s = strip_yaml_tag_or_anchor(raw);
    if s.is_empty() || s == "null" || s == "~" {
        return ConfigVal::Null;
    }
    if s.starts_with('[') && s.ends_with(']') {
        let inner = &s[1..s.len() - 1];
        let parts = split_yaml_flow_top(inner, b',');
        return ConfigVal::Seq(parts.into_iter().map(parse_yaml_inline).collect());
    }
    if s.starts_with('{') && s.ends_with('}') {
        let inner = &s[1..s.len() - 1];
        let parts = split_yaml_flow_top(inner, b',');
        let mut entries = Vec::new();
        for p in parts {
            if let Some((k, rest)) = split_yaml_mapping_kv(p) {
                entries.push((k, parse_yaml_inline(rest)));
            }
        }
        return ConfigVal::Map(entries);
    }
    ConfigVal::Scalar(unquote_yaml_scalar(s))
}

fn split_yaml_flow_top(inner: &str, delim: u8) -> Vec<&str> {
    let bytes = inner.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
        } else if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
        } else {
            match b {
                b'\'' => in_single = true,
                b'"' => in_double = true,
                b'[' | b'{' => depth += 1,
                b']' | b'}' => depth = depth.saturating_sub(1),
                c if c == delim && depth == 0 => {
                    let seg = inner[start..i].trim();
                    if !seg.is_empty() {
                        out.push(seg);
                    }
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    let tail = inner[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

// ============================================================================
// 4. Pure-Rust CSS `@rule` Scanner
// ============================================================================

pub(crate) fn extract_css_at_rules(bytes: &[u8], allowed_rules: &[SmolStr]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;

    while i < b.len() {
        if b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(b.len());
            continue;
        }
        if b[i] == b'"' || b[i] == b'\'' {
            i = skip_quoted(b, i);
            continue;
        }
        if b[i] == b'@' {
            let name_start = i + 1;
            let mut name_end = name_start;
            while name_end < b.len()
                && (b[name_end].is_ascii_alphanumeric()
                    || b[name_end] == b'-'
                    || b[name_end] == b'_')
            {
                name_end += 1;
            }
            if name_end > name_start {
                let rule_name = &text[name_start..name_end];
                let matches_rule = allowed_rules.is_empty()
                    || allowed_rules
                        .iter()
                        .any(|r| r.as_str().trim_start_matches('@') == rule_name);
                // Scan header up to `;` or `{` at paren_depth 0.
                let mut j = name_end;
                let mut paren_depth = 0usize;
                while j < b.len() {
                    if b[j] == b'/' && j + 1 < b.len() && b[j + 1] == b'*' {
                        j += 2;
                        while j + 1 < b.len() && !(b[j] == b'*' && b[j + 1] == b'/') {
                            j += 1;
                        }
                        j = (j + 2).min(b.len());
                        continue;
                    }
                    if b[j] == b'"' || b[j] == b'\'' {
                        j = skip_quoted(b, j);
                        continue;
                    }
                    if b[j] == b'(' {
                        paren_depth += 1;
                    } else if b[j] == b')' {
                        paren_depth = paren_depth.saturating_sub(1);
                    } else if paren_depth == 0 && (b[j] == b';' || b[j] == b'{') {
                        break;
                    }
                    j += 1;
                }
                if matches_rule {
                    extract_css_header_targets(&text[name_end..j], &mut out);
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn scan_quoted(b: &[u8], start: usize) -> (usize, usize) {
    let quote = b[start];
    let mut i = start + 1;
    while i < b.len() {
        if b[i] == b'\\' {
            i = (i + 2).min(b.len());
            continue;
        }
        if b[i] == quote {
            return (i, i + 1);
        }
        i += 1;
    }
    (b.len(), b.len())
}

fn skip_quoted(b: &[u8], start: usize) -> usize {
    scan_quoted(b, start).1
}

fn extract_css_header_targets(header: &str, out: &mut Vec<String>) {
    let b = header.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(b.len());
            continue;
        }
        if b[i] == b'"' || b[i] == b'\'' {
            let (content_end, end) = scan_quoted(b, i);
            let s = unescape_css_or_js_string(&header[i + 1..content_end]);
            if !s.is_empty() {
                out.push(s);
            }
            i = end;
            continue;
        }
        if b[i..].len() >= 4 && b[i..i + 4].eq_ignore_ascii_case(b"url(") {
            let mut j = i + 4;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < b.len() && (b[j] == b'"' || b[j] == b'\'') {
                let (content_end, end) = scan_quoted(b, j);
                let s = unescape_css_or_js_string(&header[j + 1..content_end]);
                if !s.is_empty() {
                    out.push(s);
                }
                j = end;
                while j < b.len() && b[j] != b')' {
                    j += 1;
                }
                i = (j + 1).min(b.len());
                continue;
            }
            let arg_start = j;
            while j < b.len() && b[j] != b')' {
                j += 1;
            }
            let s = header[arg_start..j].trim();
            if !s.is_empty() {
                out.push(s.to_string());
            }
            i = (j + 1).min(b.len());
            continue;
        }
        i += 1;
    }
}

// ============================================================================
// 5. Pure-Rust `SourceImportsAndStrings` Scanner
// ============================================================================

fn can_start_regex_literal(b: &[u8], slash_idx: usize) -> bool {
    let mut k = slash_idx;
    while k > 0 && b[k - 1].is_ascii_whitespace() {
        k -= 1;
    }
    if k == 0 {
        return true;
    }
    matches!(
        b[k - 1],
        b'=' | b'(' | b'[' | b',' | b':' | b';' | b'{' | b'}' | b'!' | b'&' | b'|' | b'?'
    )
}

fn skip_single_line_regex(b: &[u8], start: usize) -> Option<usize> {
    if start + 1 >= b.len() || b[start + 1] == b'/' || b[start + 1] == b'*' {
        return None;
    }
    let mut j = start + 1;
    let mut in_class = false;
    while j < b.len() && b[j] != b'\n' && b[j] != b'\r' {
        if b[j] == b'\\' {
            if j + 1 < b.len() && b[j + 1] != b'\n' && b[j + 1] != b'\r' {
                j += 2;
                continue;
            }
            return None;
        }
        if b[j] == b'[' {
            in_class = true;
        } else if b[j] == b']' {
            in_class = false;
        } else if !in_class && b[j] == b'/' {
            return Some(j + 1);
        }
        j += 1;
    }
    None
}

pub(crate) fn extract_source_imports_and_strings(
    bytes: &[u8],
    extracted: Option<&ExtractedFile>,
    filters: &[SmolStr],
) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut raw_tokens: Vec<String> = Vec::new();

    if let Some(ef) = extracted {
        for imp in &ef.ir.imports {
            let s = imp.specifier.as_str().trim();
            if !s.is_empty() && seen.insert(s.to_string()) {
                raw_tokens.push(s.to_string());
            }
        }
    }

    let text = String::from_utf8_lossy(bytes);
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
            i += 2;
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(b.len());
            continue;
        }
        if b[i] == b'/'
            && can_start_regex_literal(b, i)
            && let Some(end) = skip_single_line_regex(b, i)
        {
            i = end;
            continue;
        }
        if b[i] == b'"' || b[i] == b'\'' || b[i] == b'`' {
            let quote = b[i];
            let mut j = i + 1;
            let mut has_interp = false;
            let mut closed = false;
            while j < b.len() {
                if quote == b'\'' && (b[j] == b'\n' || b[j] == b'\r') {
                    break;
                }
                if b[j] == b'\\' {
                    j = (j + 2).min(b.len());
                    continue;
                }
                if quote == b'`' && b[j] == b'$' && j + 1 < b.len() && b[j + 1] == b'{' {
                    has_interp = true;
                }
                if b[j] == quote {
                    closed = true;
                    break;
                }
                j += 1;
            }
            if quote == b'\'' && !closed {
                i += 1;
                continue;
            }
            if closed && !has_interp {
                let inner = unescape_css_or_js_string(&text[i + 1..j]);
                let trimmed = inner.trim();
                if !trimmed.is_empty()
                    && !trimmed.starts_with("http://")
                    && !trimmed.starts_with("https://")
                    && seen.insert(trimmed.to_string())
                {
                    raw_tokens.push(trimmed.to_string());
                }
            }
            i = (j + 1).min(b.len());
            continue;
        }
        i += 1;
    }

    if filters.is_empty() {
        return raw_tokens;
    }

    let matchers: Vec<GlobMatcher> = filters
        .iter()
        .filter_map(|f| compile_glob(f.as_str()))
        .collect();
    raw_tokens
        .into_iter()
        .filter(|tok| matchers.iter().any(|m| m.is_match(tok)))
        .collect()
}

fn unescape_css_or_js_string(inner: &str) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('\'') => out.push('\''),
                Some('`') => out.push('`'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

// ============================================================================
// 6. Pure-Rust `LineList` Scanner
// ============================================================================

pub(crate) fn extract_line_list(bytes: &[u8], filters: &[SmolStr]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let matchers: Vec<GlobMatcher> = filters
        .iter()
        .filter_map(|f| compile_glob(f.as_str()))
        .collect();
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() || line.starts_with('-') {
            continue;
        }
        let mut end = line.len();
        for (idx, ch) in line.char_indices() {
            if ch.is_whitespace()
                || matches!(ch, '=' | '<' | '>' | '!' | '~' | '[' | ';' | ',')
                || (ch == '@' && idx > 0)
            {
                end = idx;
                break;
            }
        }
        let tok = line[..end].trim();
        if tok.is_empty() {
            continue;
        }
        if !matchers.is_empty() && !matchers.iter().any(|m| m.is_match(tok)) {
            continue;
        }
        out.push(tok.to_string());
    }
    out
}

// ============================================================================
// Path & Glob Helpers
// ============================================================================

fn compile_glob(pattern: &str) -> Option<GlobMatcher> {
    Glob::new(pattern).ok().map(|g| g.compile_matcher())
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
