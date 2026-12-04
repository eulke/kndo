//! Thin CLI frontend over `kndo` — zero analysis or resolution logic lives here.

use clap::{Parser, Subcommand, ValueEnum};
use kndo::analyze::{CheckOptions, CoverageMap};
use kndo::{
    CacheConfig, Check, Confidence, DiskSource, FixOptions, GitSource, Kndo, RulePackV2, Severity,
    Workspace, format, rule_packs,
};
use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "kndo",
    version,
    about = "Deterministic code graph & waste analysis"
)]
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
enum CheckOutputFormat {
    Text,
    Json,
    Sarif,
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
        #[arg(long, value_enum, default_value_t = CheckOutputFormat::Text)]
        format: CheckOutputFormat,
        /// Optional comma-separated subset of checks (`unused`, `internal-only`, `test-only`, `cyclic`, `unused-dependency`, `undeclared-dependency`, `unresolved-import`, `version-skew`, `private-type-leak`, `duplicate`, `untested`, `crap`, `boundary`, `metric`, `pattern`)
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
        /// Built-in RulePack v2 ID (e.g. `react`, `nextjs`) or `.toml`/`.json` file path (repeatable)
        #[arg(long = "pack", value_name = "ID_OR_FILE")]
        packs: Vec<String>,
        /// CRAP score threshold for `--coverage` runs (default: 30.0)
        #[arg(long)]
        crap_threshold: Option<f64>,
    },
    /// Deterministically fix safe (or opt-in `--unsafe`) findings with Tree-sitter syntax verification
    Fix {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Preview planned fixes and unified diff without modifying any files
        #[arg(long)]
        dry_run: bool,
        /// Include opt-in unsafe fixes (manifest dependency removal, fields/variants, Go renames, private-type promotion)
        #[arg(long = "unsafe")]
        include_unsafe: bool,
        /// Re-run analysis iteratively until fixed point to clean newly orphaned code/files
        #[arg(long)]
        cascade: bool,
        /// Do not delete completely unreachable files (only edit existing files)
        #[arg(long)]
        no_delete_files: bool,
        /// Confirm each fix interactively (`y`es / `n`o / `a`ll / `q`uit)
        #[arg(short = 'i', long)]
        interactive: bool,
        /// Restrict fixes to files modified since `<GIT_REF>` (+ dirty working tree)
        #[arg(long)]
        since: Option<String>,
        /// Optional comma-separated subset of checks (`unused`, `internal-only`, `test-only`, `cyclic`, `unused-dependency`, `undeclared-dependency`, `unresolved-import`, `version-skew`, `private-type-leak`, `duplicate`, `untested`, `crap`, `boundary`, `metric`, `pattern`)
        #[arg(long)]
        only: Option<String>,
        /// Minimum finding confidence to fix (`certain`, `probable`, `possible`)
        #[arg(long, value_enum, default_value_t = ConfidenceArg::Possible)]
        min_confidence: ConfidenceArg,
        /// Built-in RulePack v2 ID (e.g. `react`, `nextjs`) or `.toml`/`.json` file path (repeatable)
        #[arg(long = "pack", value_name = "ID_OR_FILE")]
        packs: Vec<String>,
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
    },
    /// Generate a tailored RulePack v2 `kndo.toml`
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
    /// List the built-in RulePack v2 store and local `.kndo/packs/*.toml` packs, or inspect one pack
    #[command(args_conflicts_with_subcommands = true)]
    Packs {
        #[command(subcommand)]
        subcommand: Option<PacksSubcommand>,
        /// Project path to check for auto-detected and local packs (defaults to `.`)
        path: Option<PathBuf>,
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

#[derive(Subcommand)]
enum PacksSubcommand {
    /// Inspect one built-in or local RulePack v2 (DAG inheritance chain and Block A/B/C summary)
    Inspect {
        /// Built-in pack ID (e.g. `nextjs`), local pack ID, or relative pack file path
        id: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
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
        format: CheckOutputFormat::Text,
        only: None,
        min_confidence: ConfidenceArg::Possible,
        fail_on: FailOnArg::Info,
        coverage: Vec::new(),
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

/// Write to stdout, treating `BrokenPipe` (e.g. `kndo packs | grep -q ...` or
/// `kndo check | head -n 5`) as a clean early exit instead of panicking.
fn write_stdout(s: &str) -> Result<(), String> {
    let mut out = std::io::stdout().lock();
    match out.write_all(s.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(e) => Err(format!("failed writing to stdout: {e}")),
    }
}

fn write_stdout_line(s: &str) -> Result<(), String> {
    let mut out = std::io::stdout().lock();
    match out
        .write_all(s.as_bytes())
        .and_then(|()| out.write_all(b"\n"))
        .and_then(|()| out.flush())
    {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(e) => Err(format!("failed writing to stdout: {e}")),
    }
}

fn open_workspace(path: &Path, no_cache: bool) -> Result<Workspace, String> {
    open_workspace_with_packs(path, no_cache, Vec::new())
}

fn open_workspace_with_packs(
    path: &Path,
    no_cache: bool,
    packs: Vec<RulePackV2>,
) -> Result<Workspace, String> {
    let src = DiskSource::new(path).map_err(|e| e.to_string())?;
    let cache = if no_cache {
        CacheConfig::Disabled
    } else {
        CacheConfig::Default
    };
    Kndo::builder()
        .source(src)
        .cache(cache)
        .with_rule_packs_v2(packs)
        .build()
        .map_err(|e| e.to_string())
}

fn open_staged_with_packs(
    path: &Path,
    no_cache: bool,
    packs: Vec<RulePackV2>,
) -> Result<Workspace, String> {
    let src = GitSource::staged(path);
    let cache = if no_cache {
        CacheConfig::Disabled
    } else {
        CacheConfig::Default
    };
    Kndo::builder()
        .source(src)
        .cache(cache)
        .with_rule_packs_v2(packs)
        .build()
        .map_err(|e| e.to_string())
}

fn load_cli_packs(specs: &[String]) -> Result<Vec<RulePackV2>, String> {
    let mut out = Vec::with_capacity(specs.len());
    for spec in specs {
        let trimmed = spec.trim();
        if Path::new(trimmed).is_file() {
            out.push(kndo::load_rule_pack(trimmed).map_err(|e| e.to_string())?);
        } else if let Some(pack) = rule_packs::by_id(trimmed) {
            out.push(pack);
        } else if trimmed.ends_with(".toml")
            || trimmed.ends_with(".json")
            || trimmed.starts_with("./")
            || trimmed.starts_with("../")
            || trimmed.contains('/')
        {
            out.push(kndo::load_rule_pack(trimmed).map_err(|e| e.to_string())?);
        } else {
            return Err(format!(
                "unknown rule pack `{trimmed}` (run `kndo packs` to list all {} built-in packs, or pass a `.toml`/`.json` file path)",
                rule_packs::all_builtin_packs().len()
            ));
        }
    }
    Ok(out)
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
            packs,
            crap_threshold,
        } => {
            let mut opts = parse_check_options(only.as_deref())?;
            if let Some(th) = crap_threshold {
                opts = opts.with_crap_threshold(th);
            }
            let cli_packs = load_cli_packs(&packs)?;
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
                open_staged_with_packs(&path, no_cache, cli_packs)?
            } else {
                open_workspace_with_packs(&path, no_cache, cli_packs)?
            };
            let min_conf = min_confidence.into_confidence();
            let min_conf_rank = kndo::confidence_rank(min_conf);
            let fail_sev = fail_on.into_severity();

            if let Some(base_ref) = diff {
                let mut d = ws.diff_git(&base_ref, opts).map_err(|e| e.to_string())?;
                d.added
                    .retain(|f| kndo::confidence_rank(f.confidence) >= min_conf_rank);
                match fmt {
                    CheckOutputFormat::Json => {
                        write_stdout_line(&serde_json::to_string_pretty(&d).unwrap())?;
                    }
                    CheckOutputFormat::Sarif => {
                        write_stdout_line(&format::render_diff_sarif(&d))?;
                    }
                    CheckOutputFormat::Text => write_stdout(&format::render_diff_compact(&d))?,
                }
                return Ok(kndo::should_fail_findings(&d.added, fail_sev));
            }
            if baseline {
                let mut d = ws.diff_baseline(opts).map_err(|e| e.to_string())?;
                d.added
                    .retain(|f| kndo::confidence_rank(f.confidence) >= min_conf_rank);
                match fmt {
                    CheckOutputFormat::Json => {
                        write_stdout_line(&serde_json::to_string_pretty(&d).unwrap())?;
                    }
                    CheckOutputFormat::Sarif => {
                        write_stdout_line(&format::render_diff_sarif(&d))?;
                    }
                    CheckOutputFormat::Text => write_stdout(&format::render_diff_compact(&d))?,
                }
                return Ok(kndo::should_fail_findings(&d.added, fail_sev));
            }
            let mut report = ws.check(opts);
            kndo::filter_report_by_confidence(&mut report, min_conf);
            if let Some(ref since_ref) = since {
                let root = ws
                    .root_dir()
                    .ok_or_else(|| "--since requires a disk-backed git repository".to_string())?;
                let changed =
                    kndo::git_changed_files(root, since_ref).map_err(|e| e.to_string())?;
                kndo::filter_report_by_paths(&mut report, &changed);
            }
            match fmt {
                CheckOutputFormat::Json => {
                    write_stdout_line(&serde_json::to_string_pretty(&report).unwrap())?;
                }
                CheckOutputFormat::Sarif => {
                    write_stdout_line(&format::render_report_sarif(&report))?;
                }
                CheckOutputFormat::Text => write_stdout(&format::render_report_compact(&report))?,
            }
            Ok(kndo::should_fail_findings(&report.findings, fail_sev))
        }
        Command::Fix {
            path,
            dry_run,
            include_unsafe,
            cascade,
            no_delete_files,
            interactive,
            since,
            only,
            min_confidence,
            packs,
            format: fmt,
        } => {
            let check_opts = parse_check_options(only.as_deref())?;
            let cli_packs = load_cli_packs(&packs)?;
            let ws = open_workspace_with_packs(&path, no_cache, cli_packs)?;
            let only_paths = if let Some(ref since_ref) = since {
                let root = ws
                    .root_dir()
                    .ok_or_else(|| "--since requires a disk-backed git repository".to_string())?;
                Some(kndo::git_changed_files(root, since_ref).map_err(|e| e.to_string())?)
            } else {
                None
            };
            let fix_opts = FixOptions {
                check_options: check_opts,
                min_confidence: min_confidence.into_confidence(),
                include_unsafe,
                delete_files: !no_delete_files,
                cascade,
                max_iterations: 10,
                only_paths,
            };

            let outcome = if interactive {
                let planned = ws.plan_fixes(&fix_opts).map_err(|e| e.to_string())?;
                let mut chosen = Vec::new();
                let mut accept_all = false;
                let stdin = std::io::stdin();
                let mut stdin_lines = stdin.lock().lines();
                let mut stdout = std::io::stdout();

                for (i, fix) in planned.iter().enumerate() {
                    if accept_all {
                        chosen.push(fix.clone());
                        continue;
                    }
                    let preview = ws.preview_single_fix(fix).unwrap_or_default();
                    let _ = writeln!(
                        stdout,
                        "\n[{}/{}] [{} {}] {}",
                        i + 1,
                        planned.len(),
                        fix.safety.as_str(),
                        fix.check.as_str(),
                        fix.title
                    );
                    if !preview.is_empty() {
                        let _ = write!(stdout, "{preview}");
                    }
                    let _ = write!(stdout, "Apply fix? [y]es / [n]o / [a]ll / [q]uit: ");
                    let _ = stdout.flush();
                    let answer = stdin_lines
                        .next()
                        .transpose()
                        .map_err(|e| e.to_string())?
                        .unwrap_or_default();
                    match answer.trim().to_ascii_lowercase().as_str() {
                        "y" | "yes" => chosen.push(fix.clone()),
                        "a" | "all" => {
                            accept_all = true;
                            chosen.push(fix.clone());
                        }
                        "q" | "quit" => break,
                        _ => {}
                    }
                }
                ws.apply_selected_fixes(&chosen, dry_run)
                    .map_err(|e| e.to_string())?
            } else {
                ws.apply_fixes(&fix_opts, dry_run)
                    .map_err(|e| e.to_string())?
            };

            match fmt {
                OutputFormat::Json => {
                    write_stdout_line(&serde_json::to_string_pretty(&outcome).unwrap())?;
                }
                OutputFormat::Text => write_stdout(&format::render_fix_outcome_compact(&outcome))?,
            }
            Ok(false)
        }
        Command::Init {
            path,
            force,
            dry_run,
        } => {
            let ws = open_workspace(&path, no_cache)?;
            let detected_ids = ws.detected_pack_ids();
            let detected: Vec<&str> = detected_ids.iter().map(|s| s.as_str()).collect();
            let toml_text = render_init_toml(&detected);
            let target = path.join("kndo.toml");
            if dry_run {
                write_stdout(&toml_text)?;
                return Ok(false);
            }
            if target.exists() && !force {
                return Err(format!(
                    "{} already exists (pass `--force` to overwrite or `--dry-run` to preview)",
                    target.display()
                ));
            }
            std::fs::write(&target, toml_text).map_err(|e| e.to_string())?;
            write_stdout_line(&format!(
                "wrote {} (detected packs: {})",
                target.display(),
                if detected.is_empty() {
                    "none".to_string()
                } else {
                    detected.join(", ")
                }
            ))?;
            Ok(false)
        }
        Command::Packs {
            subcommand,
            path,
            detected: only_detected,
            format: fmt,
        } => {
            if let Some(PacksSubcommand::Inspect {
                id,
                path: inspect_path,
                format: inspect_fmt,
            }) = subcommand
            {
                let ws = open_workspace(&inspect_path, no_cache)?;
                let inspect = ws.inspect_pack(&id)?;
                match inspect_fmt {
                    OutputFormat::Json => {
                        let payload = format::render_pack_inspect_json(&inspect);
                        write_stdout_line(&serde_json::to_string_pretty(&payload).unwrap())?;
                    }
                    OutputFormat::Text => {
                        write_stdout(&format::render_pack_inspect_text(&inspect))?;
                    }
                }
                return Ok(false);
            }

            let path = path.unwrap_or_else(|| PathBuf::from("."));
            let ws = open_workspace(&path, no_cache)?;
            let detected_set: HashSet<String> = ws
                .detected_pack_ids()
                .into_iter()
                .map(|s| s.to_string())
                .collect();
            let active_set: HashSet<String> = ws
                .active_packs()
                .iter()
                .filter(|p| !p.pack.id.is_empty())
                .map(|p| p.pack.id.to_ascii_lowercase())
                .collect();
            let local_packs = ws.local_packs().to_vec();
            let catalog = rule_packs::catalog();
            match fmt {
                OutputFormat::Json => {
                    let payload = format::render_pack_catalog_json(
                        &catalog,
                        &local_packs,
                        &detected_set,
                        &active_set,
                        only_detected,
                    );
                    write_stdout_line(&serde_json::to_string_pretty(&payload).unwrap())?;
                }
                OutputFormat::Text => {
                    let text = format::render_pack_catalog_text(
                        &catalog,
                        &local_packs,
                        &detected_set,
                        &active_set,
                        only_detected,
                    );
                    write_stdout(&text)?;
                }
            }
            Ok(false)
        }
        Command::Health { path, format: fmt } => {
            let ws = open_workspace(&path, no_cache)?;
            let health = ws.health();
            match fmt {
                OutputFormat::Json => {
                    write_stdout_line(&serde_json::to_string_pretty(&health).unwrap())?;
                }
                OutputFormat::Text => write_stdout(&format::render_health_compact(&health))?,
            }
            Ok(false)
        }
        Command::Baseline { path } => {
            let ws = open_workspace(&path, no_cache)?;
            let saved = ws
                .save_baseline(CheckOptions::default())
                .map_err(|e| e.to_string())?;
            write_stdout_line(&format!("saved baseline to {}", saved.display()))?;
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
                OutputFormat::Json => {
                    write_stdout_line(&serde_json::to_string_pretty(&hits).unwrap())?;
                }
                OutputFormat::Text => write_stdout(&format::render_hits_compact(&hits))?,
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
                OutputFormat::Json => {
                    write_stdout_line(&serde_json::to_string_pretty(&desc).unwrap())?;
                }
                OutputFormat::Text => write_stdout(&format::render_description_compact(&desc))?,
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
                    write_stdout_line(&serde_json::to_string_pretty(&edges).unwrap())?;
                }
                OutputFormat::Text => write_stdout(&format::render_edges_compact(&edges))?,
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
                    write_stdout_line(&serde_json::to_string_pretty(&edges).unwrap())?;
                }
                OutputFormat::Text => write_stdout(&format::render_edges_compact(&edges))?,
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
                OutputFormat::Json => {
                    write_stdout_line(&serde_json::to_string_pretty(&path).unwrap())?;
                }
                OutputFormat::Text => write_stdout_line(&path.join(" -> "))?,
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
                OutputFormat::Json => {
                    write_stdout_line(&serde_json::to_string_pretty(&res).unwrap())?;
                }
                OutputFormat::Text => write_stdout(&format::render_impact_compact(&res))?,
            }
            Ok(false)
        }
    }
}

fn render_init_toml(detected: &[&str]) -> String {
    let mut out = String::new();
    out.push_str("# kndo project configuration (RulePack v2) — generated by `kndo init`\n");
    out.push_str("# Run `kndo packs` to explore built-in packs, or drop custom rules in `.kndo/packs/*.toml`.\n\n");
    out.push_str(
        "# Built-in packs matching this project are auto-detected and enabled by default.\n",
    );
    out.push_str("# auto_packs = false\n");
    out.push_str("# disable_packs = []\n");
    out.push_str("# crap_threshold = 30.0\n\n");
    out.push_str("[pack]\n");
    if detected.is_empty() {
        out.push_str("# extends = [\"react\", \"vitest\"]\n\n");
    } else {
        let quoted: Vec<String> = detected.iter().map(|p| format!("\"{p}\"")).collect();
        out.push_str(&format!(
            "# Detected packs (auto-enabled): {}\n",
            detected.join(", ")
        ));
        out.push_str(&format!("# extends = [{}]\n\n", quoted.join(", ")));
    }
    out.push_str("[overrides]\n");
    out.push_str("# disable_checks = [\"version-skew\"]\n");
    out.push_str("# disable_rules = []\n");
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
