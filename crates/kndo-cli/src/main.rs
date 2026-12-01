//! Thin CLI frontend over `kndo` — zero analysis or resolution logic lives here.

use clap::{Parser, Subcommand, ValueEnum};
use kndo::analyze::{CheckOptions, CoverageMap};
use kndo::{format, rule_packs, CacheConfig, Check, DiskSource, GitSource, Kndo, Workspace};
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

#[derive(Subcommand)]
enum Command {
    /// Analyze a project and report findings
    Check {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        diff: Option<String>,
        #[arg(long)]
        staged: bool,
        #[arg(long)]
        baseline: bool,
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
        /// Optional comma-separated subset of checks (e.g. unused,cyclic,duplicate,crap)
        #[arg(long)]
        only: Option<String>,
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
        staged: false,
        baseline: false,
        format: OutputFormat::Text,
        only: None,
        coverage: Vec::new(),
        presets: Vec::new(),
        packs: Vec::new(),
        crap_threshold: None,
    });

    match run(cmd, no_cache) {
        Ok(has_findings) => {
            if has_findings {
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
            staged,
            baseline,
            format: fmt,
            only,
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
                        "unknown preset `{name}` (available: {})",
                        rule_packs::AVAILABLE.join(", ")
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
                    let text = std::fs::read_to_string(cov_path)
                        .map_err(|e| format!("failed to read coverage file {}: {e}", cov_path.display()))?;
                    cov.merge(CoverageMap::from_auto(&text));
                }
                opts = opts.with_coverage(cov);
            }
            let ws = if staged {
                open_staged(&path, no_cache)?
            } else {
                open_workspace(&path, no_cache)?
            };
            if let Some(base_ref) = diff {
                let d = ws.diff_git(&base_ref, opts).map_err(|e| e.to_string())?;
                match fmt {
                    OutputFormat::Json => {
                        println!("{}", serde_json::to_string_pretty(&d).unwrap());
                    }
                    OutputFormat::Text => print!("{}", format::render_diff_compact(&d)),
                }
                return Ok(!d.added.is_empty());
            }
            if baseline {
                let d = ws.diff_baseline(opts).map_err(|e| e.to_string())?;
                match fmt {
                    OutputFormat::Json => {
                        println!("{}", serde_json::to_string_pretty(&d).unwrap());
                    }
                    OutputFormat::Text => print!("{}", format::render_diff_compact(&d)),
                }
                return Ok(!d.added.is_empty());
            }
            let report = ws.check(opts);
            match fmt {
                OutputFormat::Json => {
                    println!("{}", serde_json::to_string_pretty(&report).unwrap());
                }
                OutputFormat::Text => print!("{}", format::render_report_compact(&report)),
            }
            Ok(!report.findings.is_empty())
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
