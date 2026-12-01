//! Thin CLI frontend over `kndo` — zero analysis or resolution logic lives here.

use clap::{Parser, Subcommand, ValueEnum};
use kndo::analyze::{CheckOptions, CoverageMap};
use kndo::{
    format, rule_packs, CacheConfig, Check, Confidence, DiskSource, GitSource, Kndo, Severity,
    Workspace,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "kndo", version, about = "Deterministic code graph & waste analysis")]
struct Cli {
    /// Bypass the incremental IR cache and re-extract every file from scratch
    #[arg(long, global = true)]
    no_cache: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum OutputFormat {
    Text,
    Json,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ConfidenceArg {
    Certain,
    Probable,
    Possible,
}

impl ConfidenceArg {
    fn into_confidence(self) -> Confidence {
        match self {
            ConfidenceArg::Certain => Confidence::Certain,
            ConfidenceArg::Probable => Confidence::Probable,
            ConfidenceArg::Possible => Confidence::Possible,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum FailOnArg {
    Error,
    Warning,
    Info,
    None,
}

impl FailOnArg {
    fn into_severity(self) -> Option<Severity> {
        match self {
            FailOnArg::Error => Some(Severity::Error),
            FailOnArg::Warning => Some(Severity::Warning),
            FailOnArg::Info => Some(Severity::Info),
            FailOnArg::None => None,
        }
    }
}

#[derive(Subcommand)]
enum Command {
    /// Analyze a project and report findings
    Check {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Full two-snapshot semantic diff against a git ref (`main`, `HEAD~1`, ...)
        #[arg(long)]
        diff: Option<String>,
        /// Fast PR/CI mode: keep only findings in files changed since `<GIT_REF>` (+ dirty tree)
        #[arg(long)]
        since: Option<String>,
        /// Analyze the git staged index instead of the working tree
        #[arg(long)]
        staged: bool,
        /// Compare against saved `.kndo/baseline.json`
        #[arg(long)]
        baseline: bool,
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
        /// Optional comma-separated subset of checks (e.g. unused,cyclic,duplicate,crap)
        #[arg(long)]
        only: Option<String>,
        /// Minimum finding confidence to report (`certain`, `probable`, `possible`)
        #[arg(long, value_enum, default_value_t = ConfidenceArg::Possible)]
        min_confidence: ConfidenceArg,
        /// Minimum severity that causes exit code 1 (`error`, `warning`, `info`, `none`)
        #[arg(long, value_enum, default_value_t = FailOnArg::Info)]
        fail_on: FailOnArg,
        /// Coverage report file(s) (LCOV, GoCover, Cobertura XML, or JaCoCo XML; auto-detected)
        #[arg(long = "coverage")]
        coverage: Vec<PathBuf>,
        /// Built-in framework rule pack preset(s) (e.g. react, nextjs, spring, fastapi, swiftui)
        #[arg(long = "preset")]
        presets: Vec<String>,
        /// External `.toml` or `.json` RulePack file(s)
        #[arg(long = "pack")]
        packs: Vec<PathBuf>,
        /// CRAP score threshold for `--coverage` runs (default: 30.0)
        #[arg(long)]
        crap_threshold: Option<f64>,
    },
    /// Generate a tailored `kndo.toml` with auto-detected framework presets
    Init {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Overwrite an existing `kndo.toml`
        #[arg(long)]
        force: bool,
        /// Print generated `kndo.toml` to stdout without writing to disk
        #[arg(long)]
        dry_run: bool,
    },
    /// List the built-in RulePack store and highlight packs auto-detected for this project
    Packs {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Show only packs auto-detected for this project
        #[arg(long)]
        detected: bool,
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
    },
    /// Project health & resolution accuracy summary
    Health {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
    },
    /// Save current findings as `.kndo/baseline.json`
    Baseline {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Search files and symbols by name
    Find {
        query: String,
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
    },
    /// Describe one file or symbol (`path`, `path#name`, `path#Owner.name`)
    Describe {
        selector: String,
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
    },
    /// Direct outgoing dependencies of a file or symbol
    Uses {
        selector: String,
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
    },
    /// Direct incoming references to a file or symbol
    #[command(name = "used-by")]
    UsedBy {
        selector: String,
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
    },
    /// Shortest dependency path between two selectors
    Trace {
        from: String,
        to: String,
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
    },
    /// Transitive blast radius of changing/deleting a file or symbol
    Impact {
        selector: String,
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let no_cache = cli.no_cache;
    let cmd = cli.command.unwrap_or(Command::Check {
        path: PathBuf::from("."),
        diff: None,
        since: None,
        staged: false,
        baseline: false,
        format: OutputFormat::Text,
        only: None,
        min_confidence: ConfidenceArg::Possible,
        fail_on: FailOnArg::Info,
        coverage: Vec::new(),
        presets: Vec::new(),
        packs: Vec::new(),
        crap_threshold: None,
    });

    match run(cmd, no_cache) {
        Ok(should_fail) => {
            if should_fail {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(err) => {
            eprintln!("kndo: {err}");
            ExitCode::from(2)
        }
    }
}

fn open_workspace(path: &Path, no_cache: bool) -> Result<Workspace, String> {
    let src = DiskSource::new(path).map_err(|e| e.to_string())?;
    let cache = if no_cache {
        CacheConfig::Disabled
    } else {
        CacheConfig::Default
    };
    Kndo::builder()
        .source(src)
        .cache(cache)
        .build()
        .map_err(|e| e.to_string())
}

fn open_staged(path: &Path, no_cache: bool) -> Result<Workspace, String> {
    let src = GitSource::staged(path);
    let cache = if no_cache {
        CacheConfig::Disabled
    } else {
        CacheConfig::Default
    };
    Kndo::builder()
        .source(src)
        .cache(cache)
        .build()
        .map_err(|e| e.to_string())
}

fn run(cmd: Command, no_cache: bool) -> Result<bool, String> {
    match cmd {
        Command::Check {
            path,
            diff,
            since,
            staged,
            baseline,
            format: fmt,
            only,
            min_confidence,
            fail_on,
            coverage,
            presets,
            packs,
            crap_threshold,
        } => {
            let mut opts = parse_check_options(only.as_deref())?;
            if let Some(th) = crap_threshold {
                opts = opts.with_crap_threshold(th);
            }
            for name in &presets {
                let pack = rule_packs::by_name(name).ok_or_else(|| {
                    format!(
                        "unknown preset `{name}` (run `kndo packs` to list all {} built-in packs)",
                        rule_packs::AVAILABLE.len()
                    )
                })?;
                opts = opts.with_rule_pack(pack);
            }
            for pack_path in &packs {
                let pack = kndo::load_rule_pack(pack_path).map_err(|e| e.to_string())?;
                opts = opts.with_rule_pack(pack);
            }
            if !coverage.is_empty() {
                let mut cov = CoverageMap::new();
                for cov_path in &coverage {
                    let text = std::fs::read_to_string(cov_path).map_err(|e| {
                        format!("failed to read coverage file {}: {e}", cov_path.display())
                    })?;
                    cov.merge(CoverageMap::from_auto(&text));
                }
                opts = opts.with_coverage(cov);
            }
            let ws = if staged {
                open_staged(&path, no_cache)?
            } else {
                open_workspace(&path, no_cache)?
            };
            let min_conf = min_confidence.into_confidence();
            let min_conf_rank = kndo::confidence_rank(min_conf);
            let fail_sev = fail_on.into_severity();

            if let Some(base_ref) = diff {
                let mut d = ws.diff_git(&base_ref, opts).map_err(|e| e.to_string())?;
                d.added
                    .retain(|f| kndo::confidence_rank(f.confidence) >= min_conf_rank);
                match fmt {
                    OutputFormat::Json => {
                        println!("{}", serde_json::to_string_pretty(&d).unwrap());
                    }
                    OutputFormat::Text => print!("{}", format::render_diff_compact(&d)),
                }
                return Ok(kndo::should_fail_findings(&d.added, fail_sev));
            }
            if baseline {
                let mut d = ws.diff_baseline(opts).map_err(|e| e.to_string())?;
                d.added
                    .retain(|f| kndo::confidence_rank(f.confidence) >= min_conf_rank);
                match fmt {
                    OutputFormat::Json => {
                        println!("{}", serde_json::to_string_pretty(&d).unwrap());
                    }
                    OutputFormat::Text => print!("{}", format::render_diff_compact(&d)),
                }
                return Ok(kndo::should_fail_findings(&d.added, fail_sev));
            }
            let mut report = ws.check(opts);
            kndo::filter_report_by_confidence(&mut report, min_conf);
            if let Some(ref since_ref) = since {
                let root = ws
                    .root_dir()
                    .ok_or_else(|| "--since requires a disk-backed git repository".to_string())?;
                let changed = kndo::git_changed_files(root, since_ref).map_err(|e| e.to_string())?;
                kndo::filter_report_by_paths(&mut report, &changed);
            }
            match fmt {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&report).unwrap());
                }
                OutputFormat::Text => print!("{}", format::render_report_compact(&report)),
            }
            Ok(kndo::should_fail_findings(&report.findings, fail_sev))
        }
        Command::Init {
            path,
            force,
            dry_run,
        } => {
            let ws = open_workspace(&path, no_cache)?;
            let detected = ws.detect_presets();
            let toml_text = render_init_toml(&detected);
            let target = path.join("kndo.toml");
            if dry_run {
                print!("{toml_text}");
                return Ok(false);
            }
            if target.exists() && !force {
                return Err(format!(
                    "{} already exists (pass `--force` to overwrite or `--dry-run` to preview)",
                    target.display()
                ));
            }
            std::fs::write(&target, toml_text).map_err(|e| e.to_string())?;
            println!(
                "wrote {} (detected presets: {})",
                target.display(),
                if detected.is_empty() {
                    "none".to_string()
                } else {
                    detected.join(", ")
                }
            );
            Ok(false)
        }
        Command::Packs {
            path,
            detected: only_detected,
            format: fmt,
        } => {
            let detected_set: HashSet<&str> = match open_workspace(&path, no_cache) {
                Ok(ws) => ws.detect_presets().into_iter().collect(),
                Err(_) => HashSet::new(),
            };
            let catalog: Vec<_> = rule_packs::catalog()
                .into_iter()
                .filter(|p| !only_detected || detected_set.contains(p.name.as_str()))
                .collect();
            match fmt {
                OutputFormat::Json => {
                    let payload: Vec<_> = catalog
                        .iter()
                        .map(|p| {
                            serde_json::json!({
                                "name": p.name,
                                "ecosystem": p.ecosystem,
                                "extends": p.extends,
                                "rules": p.rule_count,
                                "detected": detected_set.contains(p.name.as_str()),
                                "description": p.description,
                            })
                        })
                        .collect();
                    println!("{}", serde_json::to_string_pretty(&payload).unwrap());
                }
                OutputFormat::Text => {
                    if catalog.is_empty() {
                        println!("no matching packs");
                    } else {
                        for p in &catalog {
                            let tag = if detected_set.contains(p.name.as_str()) {
                                " [detected]"
                            } else {
                                ""
                            };
                            let ext = if p.extends.is_empty() {
                                String::new()
                            } else {
                                format!(" (extends: {})", p.extends.join(", "))
                            };
                            println!(
                                "{:<12} {:<8} {:>2} rules{}{} — {}",
                                p.name, p.ecosystem, p.rule_count, tag, ext, p.description
                            );
                        }
                    }
                }
            }
            Ok(false)
        }
        Command::Health { path, format: fmt } => {
            let ws = open_workspace(&path, no_cache)?;
            let health = ws.health();
            match fmt {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&health).unwrap());
                }
                OutputFormat::Text => print!("{}", format::render_health_compact(&health)),
            }
            Ok(false)
        }
        Command::Baseline { path } => {
            let ws = open_workspace(&path, no_cache)?;
            let saved = ws
                .save_baseline(CheckOptions::default())
                .map_err(|e| e.to_string())?;
            println!("saved baseline to {}", saved.display());
            Ok(false)
        }
        Command::Find {
            query,
            root,
            kind,
            limit,
            format: fmt,
        } => {
            let ws = open_workspace(&root, no_cache)?;
            let hits = ws.find(&query, kind.as_deref(), limit);
            match fmt {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&hits).unwrap()),
                OutputFormat::Text => print!("{}", format::render_hits_compact(&hits)),
            }
            Ok(false)
        }
        Command::Describe {
            selector,
            root,
            format: fmt,
        } => {
            let ws = open_workspace(&root, no_cache)?;
            let desc = ws
                .describe(&selector)
                .ok_or_else(|| format!("not found: {selector}"))?;
            match fmt {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&desc).unwrap()),
                OutputFormat::Text => print!("{}", format::render_description_compact(&desc)),
            }
            Ok(false)
        }
        Command::Uses {
            selector,
            root,
            format: fmt,
        } => {
            let ws = open_workspace(&root, no_cache)?;
            let edges = ws
                .uses(&selector)
                .ok_or_else(|| format!("not found: {selector}"))?;
            match fmt {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&edges).unwrap());
                }
                OutputFormat::Text => print!("{}", format::render_edges_compact(&edges)),
            }
            Ok(false)
        }
        Command::UsedBy {
            selector,
            root,
            format: fmt,
        } => {
            let ws = open_workspace(&root, no_cache)?;
            let edges = ws
                .used_by(&selector)
                .ok_or_else(|| format!("not found: {selector}"))?;
            match fmt {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&edges).unwrap());
                }
                OutputFormat::Text => print!("{}", format::render_edges_compact(&edges)),
            }
            Ok(false)
        }
        Command::Trace {
            from,
            to,
            root,
            format: fmt,
        } => {
            let ws = open_workspace(&root, no_cache)?;
            let path = ws
                .trace(&from, &to)
                .ok_or_else(|| format!("no path found from {from} to {to}"))?;
            match fmt {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&path).unwrap()),
                OutputFormat::Text => println!("{}", path.join(" -> ")),
            }
            Ok(false)
        }
        Command::Impact {
            selector,
            root,
            format: fmt,
        } => {
            let ws = open_workspace(&root, no_cache)?;
            let res = ws
                .impact(&selector)
                .ok_or_else(|| format!("not found: {selector}"))?;
            match fmt {
                OutputFormat::Json => println!("{}", serde_json::to_string_pretty(&res).unwrap()),
                OutputFormat::Text => print!("{}", format::render_impact_compact(&res)),
            }
            Ok(false)
        }
    }
}

fn render_init_toml(presets: &[&str]) -> String {
    let mut out = String::new();
    out.push_str("# kndo project configuration — generated by `kndo init`\n");
    out.push_str("# Run `kndo packs` to explore all built-in framework rule packs.\n\n");
    if presets.is_empty() {
        out.push_str("presets = []\n");
    } else {
        let quoted: Vec<String> = presets.iter().map(|p| format!("\"{p}\"")).collect();
        out.push_str(&format!("presets = [{}]\n", quoted.join(", ")));
    }
    out.push_str("# auto_presets = true\n");
    out.push_str("# pack_files = [\"./.kndo/custom-pack.toml\"]\n\n");
    out.push_str("[checks]\n");
    out.push_str("# disabled = [\"version-skew\"]\n");
    out.push_str("# crap_threshold = 30.0\n");
    out
}

fn parse_check_options(only: Option<&str>) -> Result<CheckOptions, String> {
    let Some(raw) = only else {
        return Ok(CheckOptions::default());
    };
    let mut selected = Vec::new();
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let check = Check::ALL
            .iter()
            .copied()
            .find(|c| c.as_str() == part)
            .ok_or_else(|| format!("unknown check `{part}`"))?;
        selected.push(check);
    }
    Ok(CheckOptions::only(selected))
}
