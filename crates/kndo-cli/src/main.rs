//! Thin CLI frontend over `kndo` — zero analysis or resolution logic lives here.

use clap::{Parser, Subcommand, ValueEnum};
use kndo::analyze::CheckOptions;
use kndo::{format, Check, Kndo};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "kndo", version, about = "Deterministic code graph & waste analysis")]
struct Cli {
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
        /// Optional comma-separated subset of checks (e.g. unused,cyclic,internal-only)
        #[arg(long)]
        only: Option<String>,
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
    let cmd = cli.command.unwrap_or(Command::Check {
        path: PathBuf::from("."),
        diff: None,
        staged: false,
        baseline: false,
        format: OutputFormat::Text,
        only: None,
    });

    match run(cmd) {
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

fn run(cmd: Command) -> Result<bool, String> {
    match cmd {
        Command::Check {
            path,
            diff,
            staged,
            baseline,
            format: fmt,
            only,
        } => {
            let opts = parse_check_options(only.as_deref())?;
            let ws = if staged {
                Kndo::from_staged(&path).map_err(|e| e.to_string())?
            } else {
                Kndo::open(&path).map_err(|e| e.to_string())?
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
            let ws = Kndo::open(&path).map_err(|e| e.to_string())?;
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
            let ws = Kndo::open(&path).map_err(|e| e.to_string())?;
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
            let ws = Kndo::open(&root).map_err(|e| e.to_string())?;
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
            let ws = Kndo::open(&root).map_err(|e| e.to_string())?;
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
            let ws = Kndo::open(&root).map_err(|e| e.to_string())?;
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
            let ws = Kndo::open(&root).map_err(|e| e.to_string())?;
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
            let ws = Kndo::open(&root).map_err(|e| e.to_string())?;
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
            let ws = Kndo::open(&root).map_err(|e| e.to_string())?;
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
