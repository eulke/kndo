//! Thin CLI frontend over `kndo` — zero analysis or resolution logic lives here.

mod explore;
mod views;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use kndo::analyze::{Baseline, CheckOptions, CoverageMap};
use kndo::{
    CacheConfig, Check, Confidence, DiskSource, FindingId, Fix, FixOptions, FixOutcome, FixSafety,
    GitSource, Kndo, ProjectPath, RulePack, Severity, Workspace, format, rule_packs,
};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;
use surco_cli::interact::CrosstermHost;
use surco_cli::{ColorWhen, TerminalEnv, clap_styles};
use surco_core::{Depth, Doc};

use views::DocSurface;

fn cli_styles(color: ColorWhen) -> clap::builder::Styles {
    let env = TerminalEnv::detect();
    let look = env.look(env.is_stdout_tty(), None, color);
    clap_styles(look.paint)
}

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
    /// Expand output with source snippets, context, and fix rationale
    #[arg(long, global = true)]
    full: bool,
    /// Include raw traces, resolution stats, and stable finding IDs
    #[arg(long, global = true)]
    dig: bool,
    /// Color mode (`auto`, `always`, `never`)
    #[arg(long, value_enum, global = true, default_value_t = ColorWhen::Auto)]
    color: ColorWhen,
    /// Output format (`text`, `json`, `markdown`, `html`; `sarif` for `kndo check`)
    #[arg(long, value_enum, global = true, default_value_t = OutputFormat::Text)]
    format: OutputFormat,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum OutputFormat {
    Text,
    Json,
    Markdown,
    Html,
    Sarif,
}

impl OutputFormat {
    fn as_doc_surface(self) -> Option<DocSurface> {
        match self {
            OutputFormat::Text => Some(DocSurface::Text),
            OutputFormat::Markdown => Some(DocSurface::Markdown),
            OutputFormat::Html => Some(DocSurface::Html),
            OutputFormat::Json | OutputFormat::Sarif => None,
        }
    }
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
        /// Built-in rule pack ID (e.g. `react`, `nextjs`) or `.toml`/`.json` file path (repeatable)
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
        /// Name every planned fix without modifying any files (`--full` adds the whole unified diff)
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
        /// Built-in rule pack ID (e.g. `react`, `nextjs`) or `.toml`/`.json` file path (repeatable)
        #[arg(long = "pack", value_name = "ID_OR_FILE")]
        packs: Vec<String>,
    },
    /// Generate a tailored `kndo.toml`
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
    /// List built-in rule packs and local `.kndo/packs/*.toml` packs, or inspect one pack
    #[command(args_conflicts_with_subcommands = true)]
    Packs {
        #[command(subcommand)]
        subcommand: Option<PacksSubcommand>,
        /// Project path to check for auto-detected and local packs (defaults to `.`)
        path: Option<PathBuf>,
        /// Show only packs auto-detected for this project
        #[arg(long)]
        detected: bool,
    },
    /// Project health & resolution accuracy summary
    Health {
        #[arg(default_value = ".")]
        path: PathBuf,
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
    },
    /// Describe one file or symbol (`path`, `path#name`, `path#Owner.name`)
    Describe {
        selector: String,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Direct outgoing dependencies of a file or symbol
    Uses {
        selector: String,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Direct incoming references to a file or symbol
    #[command(name = "used-by")]
    UsedBy {
        selector: String,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Shortest dependency path between two selectors
    Trace {
        from: String,
        to: String,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Transitive blast radius of changing/deleting a file or symbol
    Impact {
        selector: String,
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    /// Interactive full-screen code graph and findings browser
    Explore {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
}

struct RunCtx {
    no_cache: bool,
    depth: Depth,
    color: ColorWhen,
    format: OutputFormat,
}

#[derive(Subcommand)]
enum PacksSubcommand {
    /// Inspect one built-in or local rule pack (DAG inheritance chain and rules summary)
    Inspect {
        /// Built-in pack ID (e.g. `nextjs`), local pack ID, or relative pack file path
        id: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let (help_fmt, help_color) = scan_help_output_flags(&args);
    let clap_color = match help_color {
        ColorWhen::Auto => clap::ColorChoice::Auto,
        ColorWhen::Always => clap::ColorChoice::Always,
        ColorWhen::Never => clap::ColorChoice::Never,
    };
    let mut cmd_def = Cli::command()
        .styles(cli_styles(help_color))
        .color(clap_color);
    let matches = match cmd_def.try_get_matches_from_mut(&args) {
        Ok(m) => m,
        Err(err) => match err.kind() {
            clap::error::ErrorKind::DisplayHelp => {
                if is_top_level_help(&args) {
                    let res = match help_fmt {
                        OutputFormat::Json => {
                            let payload = serde_json::json!({
                                "name": "kndo",
                                "version": env!("CARGO_PKG_VERSION"),
                                "commands": [
                                    "check", "health", "baseline", "fix", "init", "packs",
                                    "explore", "find", "describe", "uses", "used-by", "trace",
                                    "impact"
                                ]
                            });
                            write_json(serde_json::to_string_pretty(&payload))
                        }
                        _ => emit_doc(
                            &views::help::help_doc(),
                            help_fmt,
                            help_color,
                            "kndo — help",
                        ),
                    };
                    return match res {
                        Ok(()) => ExitCode::SUCCESS,
                        Err(e) => {
                            write_stderr_error(&e);
                            ExitCode::from(2)
                        }
                    };
                }
                let _ = err.print();
                return ExitCode::SUCCESS;
            }
            clap::error::ErrorKind::DisplayVersion => {
                let _ = err.print();
                return ExitCode::SUCCESS;
            }
            _ => {
                let code = u8::try_from(err.exit_code()).unwrap_or(2);
                let _ = err.print();
                return ExitCode::from(code);
            }
        },
    };
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(err) => {
            let code = u8::try_from(err.exit_code()).unwrap_or(2);
            let _ = err.print();
            return ExitCode::from(code);
        }
    };

    let ctx = RunCtx {
        no_cache: cli.no_cache,
        depth: Depth::of(cli.full, cli.dig),
        color: cli.color,
        format: cli.format,
    };
    let cmd = cli.command.unwrap_or(Command::Check {
        path: PathBuf::from("."),
        diff: None,
        since: None,
        staged: false,
        baseline: false,
        only: None,
        min_confidence: ConfidenceArg::Possible,
        fail_on: FailOnArg::Info,
        coverage: Vec::new(),
        packs: Vec::new(),
        crap_threshold: None,
    });

    match run(cmd, &ctx) {
        Ok(should_fail) => {
            if should_fail {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(err) => {
            write_stderr_error(&err);
            ExitCode::from(2)
        }
    }
}

fn is_top_level_help(args: &[String]) -> bool {
    const SUBCOMMANDS: &[&str] = &[
        "check", "fix", "init", "packs", "health", "baseline", "explore", "find", "describe",
        "uses", "used-by", "trace", "impact",
    ];
    let mut skip_next = false;
    for arg in args.iter().skip(1) {
        if skip_next {
            skip_next = false;
            continue;
        }
        if matches!(arg.as_str(), "--color" | "--format") {
            skip_next = true;
            continue;
        }
        if arg == "-h" || arg == "--help" {
            return true;
        }
        if !arg.starts_with('-') && SUBCOMMANDS.contains(&arg.as_str()) {
            return false;
        }
    }
    true
}

fn scan_help_output_flags(args: &[String]) -> (OutputFormat, ColorWhen) {
    let mut fmt = OutputFormat::Text;
    let mut color = ColorWhen::Auto;
    let mut rest = args.iter().skip(1);
    while let Some(arg) = rest.next() {
        if let Some(val) = arg.strip_prefix("--format=") {
            if let Ok(parsed) = OutputFormat::from_str(val, true) {
                fmt = parsed;
            }
        } else if arg == "--format"
            && let Some(val) = rest.next()
            && let Ok(parsed) = OutputFormat::from_str(val, true)
        {
            fmt = parsed;
        } else if let Some(val) = arg.strip_prefix("--color=") {
            if let Ok(parsed) = ColorWhen::from_str(val, true) {
                color = parsed;
            }
        } else if arg == "--color"
            && let Some(val) = rest.next()
            && let Ok(parsed) = ColorWhen::from_str(val, true)
        {
            color = parsed;
        }
    }
    // Help has no SARIF form; `--format sarif --help` reads the text help.
    if fmt == OutputFormat::Sarif {
        fmt = OutputFormat::Text;
    }
    (fmt, color)
}

/// Write an error message to stderr, ignoring `BrokenPipe` or closed-PTY errors
/// so callers exit cleanly with `ExitCode::from(2)` instead of panicking.
fn write_stderr_error(err: &str) {
    let mut out = std::io::stderr().lock();
    let _ = writeln!(out, "kndo: {err}");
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

fn write_json(serialized: Result<String, serde_json::Error>) -> Result<(), String> {
    let text = serialized.map_err(|e| e.to_string())?;
    write_stdout_line(&text)
}

fn emit_doc(doc: &Doc, format: OutputFormat, color: ColorWhen, title: &str) -> Result<(), String> {
    if let Some(surface) = format.as_doc_surface() {
        let rendered = views::render_doc(doc, surface, color, title);
        write_stdout(&rendered)?;
    }
    Ok(())
}

fn open_workspace(path: &Path, no_cache: bool) -> Result<Workspace, String> {
    open_workspace_with_packs(path, no_cache, Vec::new())
}

fn open_workspace_with_packs(
    path: &Path,
    no_cache: bool,
    packs: Vec<RulePack>,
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
        .with_packs(packs)
        .build()
        .map_err(|e| e.to_string())
}

fn open_staged_with_packs(
    path: &Path,
    no_cache: bool,
    packs: Vec<RulePack>,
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
        .with_packs(packs)
        .build()
        .map_err(|e| e.to_string())
}

fn load_cli_packs(specs: &[String]) -> Result<Vec<RulePack>, String> {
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

fn run(cmd: Command, ctx: &RunCtx) -> Result<bool, String> {
    if ctx.format == OutputFormat::Sarif && !matches!(cmd, Command::Check { .. }) {
        return Err("`--format sarif` is only supported by `kndo check`".to_string());
    }
    match cmd {
        Command::Check {
            path,
            diff,
            since,
            staged,
            baseline,
            only,
            min_confidence,
            fail_on,
            coverage,
            packs,
            crap_threshold,
        } => {
            let t0 = Instant::now();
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
                open_staged_with_packs(&path, ctx.no_cache, cli_packs)?
            } else {
                open_workspace_with_packs(&path, ctx.no_cache, cli_packs)?
            };
            let min_conf = min_confidence.into_confidence();
            let min_conf_rank = kndo::confidence_rank(min_conf);
            let fail_sev = fail_on.into_severity();

            if let Some(base_ref) = diff {
                let mut d = ws.diff_git(&base_ref, opts).map_err(|e| e.to_string())?;
                d.added
                    .retain(|f| kndo::confidence_rank(f.confidence) >= min_conf_rank);
                match ctx.format {
                    OutputFormat::Json => write_json(serde_json::to_string_pretty(&d))?,
                    OutputFormat::Sarif => write_stdout_line(&format::render_diff_sarif(&d))?,
                    _ => {
                        let doc = views::check::diff_doc(
                            &ws,
                            &d,
                            &format!("diff {base_ref}"),
                            t0.elapsed(),
                            ctx.depth,
                        );
                        emit_doc(&doc, ctx.format, ctx.color, "kndo check --diff")?;
                    }
                }
                return Ok(kndo::should_fail_findings(&d.added, fail_sev));
            }
            if baseline {
                let mut d = ws.diff_baseline(opts).map_err(|e| e.to_string())?;
                d.added
                    .retain(|f| kndo::confidence_rank(f.confidence) >= min_conf_rank);
                match ctx.format {
                    OutputFormat::Json => write_json(serde_json::to_string_pretty(&d))?,
                    OutputFormat::Sarif => write_stdout_line(&format::render_diff_sarif(&d))?,
                    _ => {
                        let doc =
                            views::check::diff_doc(&ws, &d, "baseline", t0.elapsed(), ctx.depth);
                        emit_doc(&doc, ctx.format, ctx.color, "kndo check --baseline")?;
                    }
                }
                return Ok(kndo::should_fail_findings(&d.added, fail_sev));
            }

            let view_check_opts = clone_check_options(&opts);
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
            match ctx.format {
                OutputFormat::Json => write_json(serde_json::to_string_pretty(&report))?,
                OutputFormat::Sarif => write_stdout_line(&format::render_report_sarif(&report))?,
                _ => {
                    let rerun = check_rerun(CheckRerun {
                        path: &path,
                        only: parse_only(only.as_deref())?,
                        packs: &packs,
                        min_confidence: min_conf,
                        since: since.as_deref(),
                        staged,
                        coverage: &coverage,
                        crap_threshold,
                    });
                    let doc = views::check::check_doc(views::check::CheckViewCtx {
                        ws: &ws,
                        report: &report,
                        depth: ctx.depth,
                        elapsed: t0.elapsed(),
                        no_cache: ctx.no_cache,
                        min_confidence: min_conf,
                        fail_on: fail_sev,
                        check_options: &view_check_opts,
                        rerun: &rerun,
                    });
                    emit_doc(&doc, ctx.format, ctx.color, "kndo check")?;
                }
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
        } => {
            let t0 = Instant::now();
            let check_options = parse_check_options(only.as_deref())?;
            let cli_packs = load_cli_packs(&packs)?;
            let mut ws = open_workspace_with_packs(&path, ctx.no_cache, cli_packs)?;
            let only_paths = match since {
                Some(ref since_ref) => {
                    let root = ws.root_dir().ok_or_else(|| {
                        "--since requires a disk-backed git repository".to_string()
                    })?;
                    Some(kndo::git_changed_files(root, since_ref).map_err(|e| e.to_string())?)
                }
                None => None,
            };
            let plan_options = FixPlanOptions {
                check_options,
                min_confidence: min_confidence.into_confidence(),
                only_paths,
                include_unsafe,
                delete_files: !no_delete_files,
            };

            let rerun = fix_rerun(FixRerun {
                path: &path,
                only: parse_only(only.as_deref())?,
                packs: &packs,
                min_confidence: plan_options.min_confidence,
                since: since.as_deref(),
                include_unsafe,
                no_delete_files,
            });
            let page = ctx.format != OutputFormat::Json;

            let mut fix_round = plan_options.plan_round(&ws)?;
            let initial_report = fix_round.report.clone();
            let initial_triage = fix_round.triage(&ws);
            let gated_unsafe =
                views::fix::FixEntry::from_triage(&ws, &initial_report, &initial_triage, |fix| {
                    !plan_options.allows(fix)
                });
            let mut fixes: Vec<views::fix::FixEntry> = Vec::new();
            let mut host = interactive.then(|| CrosstermHost::detect().with_color(ctx.color));
            let mut outcome = FixOutcome::default();
            let mut user_skipped: Vec<(ProjectPath, String)> = Vec::new();
            // Whether `fix_round` was made from the project as it stands on disk.
            let mut fresh = true;
            for round in 1..=MAX_FIX_ROUNDS {
                let mut round_triage = None;
                if round > 1 {
                    ws = ws.reopen_after_edits().map_err(|e| e.to_string())?;
                    fix_round = plan_options.plan_round(&ws)?;
                    fresh = true;
                    if fix_round.eligible.is_empty() {
                        break;
                    }
                    if page {
                        round_triage = Some(fix_round.triage(&ws));
                    }
                }
                let mut quit_early = false;
                let mut unasked = Vec::new();
                let chosen = match host.as_mut() {
                    None => fix_round.eligible.clone(),
                    Some(host) => {
                        let proposals = views::fix::Proposal::from_fixes(
                            &ws,
                            &fix_round.report,
                            &fix_round.eligible,
                        )?;
                        let review = views::fix::review_fixes_interactively(
                            host,
                            &ws,
                            &fix_round.report.findings,
                            &proposals,
                        )?;
                        if review.cancelled && round == 1 {
                            emit_fix_cancelled(ctx)?;
                            return Ok(false);
                        }
                        if review.cancelled {
                            user_skipped.extend(
                                fix_round
                                    .eligible
                                    .iter()
                                    .map(|fix| (fix_path(fix), fix.title.clone())),
                            );
                            break;
                        }
                        user_skipped.extend(review.user_skipped);
                        quit_early = review.quit_early;
                        unasked = review.skipped;
                        review.chosen
                    }
                };
                let mut written = ws
                    .apply_selected_fixes(&fix_round.report.findings, &chosen, dry_run)
                    .map_err(|e| e.to_string())?;
                written.skipped.extend(unasked);
                if page {
                    let applied: HashSet<&FindingId> =
                        written.applied.iter().map(|fix| &fix.finding_id).collect();
                    let triage = round_triage.as_ref().unwrap_or(&initial_triage);
                    fixes.extend(views::fix::FixEntry::from_triage(
                        &ws,
                        &fix_round.report,
                        triage,
                        |fix| applied.contains(&fix.finding_id),
                    ));
                }
                fresh &= dry_run || written.applied.is_empty();
                let wrote = match round {
                    1 => {
                        outcome = written;
                        !outcome.applied.is_empty()
                    }
                    _ => outcome.merge_round(written, round),
                };
                if dry_run || !cascade || quit_early || !wrote {
                    break;
                }
            }

            if !page {
                write_json(serde_json::to_string_pretty(&outcome))?;
                return Ok(false);
            }
            let (syntax_guard, reanalysis) = match dry_run {
                true => (
                    views::fix::SyntaxGuardSummary::planned(&ws, &outcome.applied),
                    None,
                ),
                false => {
                    if !fresh {
                        ws = ws.reopen_after_edits().map_err(|e| e.to_string())?;
                        fix_round = plan_options.plan_round(&ws)?;
                    }
                    let reanalysis = views::fix::Reanalysis {
                        triage: fix_round.triage(&ws),
                        report: fix_round.report,
                    };
                    (
                        views::fix::SyntaxGuardSummary::written(&ws, &outcome.applied),
                        Some(reanalysis),
                    )
                }
            };
            let doc = views::fix::fix_doc(&views::fix::FixViewCtx {
                name: views::workspace_name(&ws),
                initial_report: &initial_report,
                initial_triage: &initial_triage,
                fixes: &fixes,
                gated_unsafe: &gated_unsafe,
                outcome: &outcome,
                syntax_guard: &syntax_guard,
                user_skipped: &user_skipped,
                reanalysis: reanalysis.as_ref(),
                cascade,
                in_git: ws
                    .root_dir()
                    .is_some_and(|root| root.ancestors().any(|dir| dir.join(".git").exists())),
                depth: ctx.depth,
                elapsed: t0.elapsed(),
                rerun: &rerun,
            });
            emit_doc(&doc, ctx.format, ctx.color, "kndo fix")?;
            Ok(false)
        }
        Command::Init {
            path,
            force,
            dry_run,
        } => {
            let target = path.join("kndo.toml");
            if !dry_run && path.exists() {
                ensure_safe_init_target(&path, &target, force)?;
            }
            let ws = open_workspace(&path, ctx.no_cache)?;
            let detected_ids = ws.detected_pack_ids();
            let detected: Vec<&str> = detected_ids.iter().map(|s| s.as_str()).collect();
            let toml_text = render_init_toml(&detected);

            if dry_run && ctx.format == OutputFormat::Text {
                write_stdout(&toml_text)?;
                return Ok(false);
            }
            if !dry_run {
                ensure_safe_init_target(&path, &target, force)?;
                std::fs::write(&target, &toml_text).map_err(|e| e.to_string())?;
            }

            match ctx.format {
                OutputFormat::Json => {
                    let payload = serde_json::json!({
                        "path": target.display().to_string(),
                        "dry_run": dry_run,
                        "detected_packs": detected,
                        "toml": toml_text,
                    });
                    write_json(serde_json::to_string_pretty(&payload))?;
                }
                _ => {
                    let doc = views::misc::init_doc(&detected, dry_run, ctx.depth);
                    emit_doc(&doc, ctx.format, ctx.color, "kndo init")?;
                }
            }
            Ok(false)
        }
        Command::Packs {
            subcommand,
            path,
            detected: only_detected,
        } => {
            if let Some(PacksSubcommand::Inspect {
                id,
                path: inspect_path,
            }) = subcommand
            {
                let ws = open_workspace(&inspect_path, ctx.no_cache)?;
                let inspect = ws.inspect_pack(&id)?;
                match ctx.format {
                    OutputFormat::Json => write_json(serde_json::to_string_pretty(
                        &format::render_pack_inspect_json(&inspect),
                    ))?,
                    _ => {
                        let doc = views::misc::pack_inspect_doc(&inspect, ctx.depth);
                        emit_doc(&doc, ctx.format, ctx.color, "kndo packs inspect")?;
                    }
                }
                return Ok(false);
            }

            let path = path.unwrap_or_else(|| PathBuf::from("."));
            let ws = open_workspace(&path, ctx.no_cache)?;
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
            let local_packs = ws.local_packs();
            let catalog = rule_packs::catalog();
            match ctx.format {
                OutputFormat::Json => {
                    let payload = format::render_pack_catalog_json(
                        &catalog,
                        local_packs,
                        &detected_set,
                        &active_set,
                        only_detected,
                    );
                    write_json(serde_json::to_string_pretty(&payload))?;
                }
                _ => {
                    let doc = views::misc::packs_doc(views::misc::PacksViewCtx {
                        catalog: &catalog,
                        local_packs,
                        detected: &detected_set,
                        active: &active_set,
                        only_detected,
                        depth: ctx.depth,
                    });
                    emit_doc(&doc, ctx.format, ctx.color, "kndo packs")?;
                }
            }
            Ok(false)
        }
        Command::Health { path } => {
            let ws = open_workspace(&path, ctx.no_cache)?;
            match (ctx.format, ctx.format.as_doc_surface()) {
                (OutputFormat::Json, _) => write_json(serde_json::to_string_pretty(&ws.health()))?,
                (_, None) => {}
                (_, Some(surface)) => {
                    let report = ws.check(CheckOptions::default());
                    let doc = views::health::health_doc(views::health::HealthViewCtx {
                        ws: &ws,
                        report: &report,
                        depth: ctx.depth,
                        rerun: &views::check::Rerun::new(&path),
                        glyphs: views::glyphs(surface, ctx.color),
                    });
                    emit_doc(&doc, ctx.format, ctx.color, "kndo health")?;
                }
            }
            Ok(false)
        }
        Command::Baseline { path } => {
            let ws = open_workspace(&path, ctx.no_cache)?;
            let saved = ws
                .save_baseline(CheckOptions::default())
                .map_err(|e| e.to_string())?;
            let count = std::fs::read(&saved)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Baseline>(&bytes).ok())
                .map_or(0, |b| b.ids.len());
            match ctx.format {
                OutputFormat::Json => {
                    let payload = serde_json::json!({
                        "path": saved.display().to_string(),
                        "findings": count,
                    });
                    write_json(serde_json::to_string_pretty(&payload))?;
                }
                _ => {
                    let doc = views::misc::baseline_doc(&saved, count);
                    emit_doc(&doc, ctx.format, ctx.color, "kndo baseline")?;
                }
            }
            Ok(false)
        }
        Command::Find {
            query,
            root,
            kind,
            limit,
        } => {
            let ws = open_workspace(&root, ctx.no_cache)?;
            let hits = ws.find(&query, kind.as_deref(), limit);
            match ctx.format {
                OutputFormat::Json => write_json(serde_json::to_string_pretty(&hits))?,
                _ => {
                    let doc = views::graph::find_doc(views::graph::FindViewCtx {
                        query: &query,
                        kind: kind.as_deref(),
                        limit,
                        hits: &hits,
                        rerun: &views::check::Rerun::new(&root),
                    });
                    emit_doc(&doc, ctx.format, ctx.color, "kndo find")?;
                }
            }
            Ok(false)
        }
        Command::Describe { selector, root } => {
            let ws = open_workspace(&root, ctx.no_cache)?;
            let desc = ws
                .describe(&selector)
                .ok_or_else(|| format!("not found: {selector}"))?;
            match ctx.format {
                OutputFormat::Json => write_json(serde_json::to_string_pretty(&desc))?,
                _ => {
                    let doc = views::graph::describe_doc(&desc);
                    emit_doc(&doc, ctx.format, ctx.color, "kndo describe")?;
                }
            }
            Ok(false)
        }
        Command::Uses { selector, root } => {
            let ws = open_workspace(&root, ctx.no_cache)?;
            let not_found = || format!("not found: {selector}");
            match ctx.format {
                OutputFormat::Json => {
                    let edges = ws.uses(&selector).ok_or_else(not_found)?;
                    write_json(serde_json::to_string_pretty(&edges))?;
                }
                _ => {
                    let usages = ws.usages_in(&selector).ok_or_else(not_found)?;
                    let doc = views::graph::usages_doc(
                        &usages,
                        views::graph::EdgeDirection::Uses,
                        ctx.depth,
                    );
                    emit_doc(&doc, ctx.format, ctx.color, "kndo uses")?;
                }
            }
            Ok(false)
        }
        Command::UsedBy { selector, root } => {
            let ws = open_workspace(&root, ctx.no_cache)?;
            let not_found = || format!("not found: {selector}");
            match ctx.format {
                OutputFormat::Json => {
                    let edges = ws.used_by(&selector).ok_or_else(not_found)?;
                    write_json(serde_json::to_string_pretty(&edges))?;
                }
                _ => {
                    let usages = ws.usages_of(&selector).ok_or_else(not_found)?;
                    let doc = views::graph::usages_doc(
                        &usages,
                        views::graph::EdgeDirection::UsedBy,
                        ctx.depth,
                    );
                    emit_doc(&doc, ctx.format, ctx.color, "kndo used-by")?;
                }
            }
            Ok(false)
        }
        Command::Trace { from, to, root } => {
            let ws = open_workspace(&root, ctx.no_cache)?;
            let path = ws
                .trace(&from, &to)
                .ok_or_else(|| format!("no path found from {from} to {to}"))?;
            match ctx.format {
                OutputFormat::Json => write_json(serde_json::to_string_pretty(&path))?,
                _ => {
                    let doc = views::graph::trace_doc(&ws, &from, &to, &path, ctx.depth);
                    emit_doc(&doc, ctx.format, ctx.color, "kndo trace")?;
                }
            }
            Ok(false)
        }
        Command::Impact { selector, root } => {
            let ws = open_workspace(&root, ctx.no_cache)?;
            let res = ws
                .impact(&selector)
                .ok_or_else(|| format!("not found: {selector}"))?;
            match ctx.format {
                OutputFormat::Json => write_json(serde_json::to_string_pretty(&res))?,
                _ => {
                    let doc = views::graph::impact_doc(&ws, &selector, &res, ctx.depth);
                    emit_doc(&doc, ctx.format, ctx.color, "kndo impact")?;
                }
            }
            Ok(false)
        }
        Command::Explore { path } => {
            if ctx.format == OutputFormat::Json {
                return Err(
                    "`kndo explore` is an interactive TUI and does not support `--format json`"
                        .to_string(),
                );
            }
            let ws = open_workspace(&path, ctx.no_cache)?;
            explore::run_explore(ws, ctx.color)?;
            Ok(false)
        }
    }
}

/// The most rounds `kndo fix --cascade` writes before it stops.
const MAX_FIX_ROUNDS: u32 = 10;

/// The flags that decide which fixes `kndo fix` plans.
struct FixPlanOptions {
    check_options: CheckOptions,
    min_confidence: Confidence,
    only_paths: Option<HashSet<ProjectPath>>,
    include_unsafe: bool,
    delete_files: bool,
}

/// One round of `kndo fix`: the findings it read, the fixes this run may
/// write, and the unsafe fixes it leaves out without `--unsafe`.
struct FixRound {
    report: kndo::Report,
    eligible: Vec<Fix>,
    gated_unsafe: Vec<Fix>,
}

impl FixPlanOptions {
    /// Whether this run may write `fix`: every safe fix, and unsafe ones
    /// only with `--unsafe`.
    fn allows(&self, fix: &Fix) -> bool {
        fix.safety == FixSafety::Safe || self.include_unsafe
    }

    fn plan_round(&self, ws: &Workspace) -> Result<FixRound, String> {
        let mut report = ws.check(clone_check_options(&self.check_options));
        kndo::filter_report_by_confidence(&mut report, self.min_confidence);
        if let Some(paths) = &self.only_paths {
            kndo::filter_report_by_paths(&mut report, paths);
        }
        let all_fixes = FixOptions {
            check_options: clone_check_options(&self.check_options),
            min_confidence: self.min_confidence,
            include_unsafe: true,
            delete_files: self.delete_files,
            cascade: false,
            max_iterations: 1,
            only_paths: self.only_paths.clone(),
        };
        let (eligible, gated_unsafe) = ws
            .plan_fixes_for_report(&report, &all_fixes)
            .map_err(|e| e.to_string())?
            .into_iter()
            .partition(|fix| self.allows(fix));
        Ok(FixRound {
            report,
            eligible,
            gated_unsafe,
        })
    }
}

impl FixRound {
    /// The findings of this round in their piles, with the lines each fix
    /// planned, written or not, would change. Read before anything is
    /// written, since it reads the files as they stand.
    fn triage(&self, ws: &Workspace) -> kndo::Triage {
        let fixes = self.eligible.iter().chain(&self.gated_unsafe).cloned();
        ws.triage(&self.report, fixes.collect())
    }
}

/// The file a fix edits first, which names it to the reader.
fn fix_path(fix: &Fix) -> ProjectPath {
    fix.ops
        .first()
        .map(|op| op.path().clone())
        .unwrap_or_else(|| ProjectPath::new(""))
}

fn emit_fix_cancelled(ctx: &RunCtx) -> Result<(), String> {
    match ctx.format {
        OutputFormat::Json => {
            let empty = FixOutcome {
                dry_run: true,
                iterations: 1,
                ..FixOutcome::default()
            };
            write_json(serde_json::to_string_pretty(&empty))
        }
        _ => {
            let doc = Doc::new().with(surco_core::components::Noted::new(
                surco_core::Mark::Caution,
                "cancelled interactive fix review; no files modified",
            ));
            emit_doc(&doc, ctx.format, ctx.color, "kndo fix")
        }
    }
}

fn clone_check_options(opts: &CheckOptions) -> CheckOptions {
    CheckOptions {
        checks: opts.checks.clone(),
        packs: opts.packs.clone(),
        custom_checks: Vec::new(),
        coverage: opts.coverage.clone(),
        crap_threshold: opts.crap_threshold,
    }
}

fn ensure_safe_init_target(root: &Path, target: &Path, force: bool) -> Result<(), String> {
    match std::fs::symlink_metadata(target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to write through symlink target `{}`",
                    target.display()
                ));
            }
            if !force {
                return Err(format!(
                    "{} already exists (pass `--force` to overwrite or `--dry-run` to preview)",
                    target.display()
                ));
            }
            if !meta.is_file() {
                return Err(format!(
                    "refusing to overwrite non-regular file `{}`",
                    target.display()
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("failed to inspect `{}`: {e}", target.display())),
    }

    let canon_root = std::fs::canonicalize(root)
        .map_err(|e| format!("failed to canonicalize `{}`: {e}", root.display()))?;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(root);
    let canon_parent = std::fs::canonicalize(parent)
        .map_err(|e| format!("failed to canonicalize `{}`: {e}", parent.display()))?;
    if !canon_parent.starts_with(&canon_root) {
        return Err(format!(
            "refusing to write `{}` outside workspace root `{}`",
            target.display(),
            canon_root.display()
        ));
    }
    Ok(())
}

fn render_init_toml(detected: &[&str]) -> String {
    let mut out = String::new();
    out.push_str("# kndo project configuration — generated by `kndo init`\n");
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
    match only {
        Some(_) => Ok(CheckOptions::only(parse_only(only)?)),
        None => Ok(CheckOptions::default()),
    }
}

/// The checks `--only` names, in the order typed (`cycle` reads as `cyclic`).
fn parse_only(only: Option<&str>) -> Result<Vec<Check>, String> {
    let Some(raw) = only else {
        return Ok(Vec::new());
    };
    let mut selected = Vec::new();
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let canonical = match part {
            "cycle" => "cyclic",
            other => other,
        };
        let check = Check::ALL
            .iter()
            .copied()
            .find(|c| c.as_str() == canonical)
            .ok_or_else(|| format!("unknown check `{part}`"))?;
        selected.push(check);
    }
    Ok(selected)
}

/// The `kndo fix` flags a page repeats in the commands it prints.
struct FixRerun<'a> {
    path: &'a std::path::Path,
    only: Vec<Check>,
    packs: &'a [String],
    min_confidence: Confidence,
    since: Option<&'a str>,
    include_unsafe: bool,
    no_delete_files: bool,
}

/// How to run `kndo fix` and `kndo check` again on what this fix run saw.
fn fix_rerun(flags: FixRerun<'_>) -> views::check::Rerun {
    let mut rerun = check_rerun(CheckRerun {
        path: flags.path,
        only: flags.only,
        packs: flags.packs,
        min_confidence: flags.min_confidence,
        since: flags.since,
        staged: false,
        coverage: &[],
        crap_threshold: None,
    });
    if flags.include_unsafe {
        rerun.fix_flags.push("--unsafe".to_string());
    }
    if flags.no_delete_files {
        rerun.fix_flags.push("--no-delete-files".to_string());
    }
    rerun
}

/// The `kndo check` flags a page repeats in the commands it prints.
struct CheckRerun<'a> {
    path: &'a std::path::Path,
    only: Vec<Check>,
    packs: &'a [String],
    min_confidence: Confidence,
    since: Option<&'a str>,
    staged: bool,
    coverage: &'a [PathBuf],
    crap_threshold: Option<f64>,
}

/// How to run `kndo check` and `kndo fix` again on what this run saw: the
/// flags that change which findings come back, and the subset `fix` takes.
fn check_rerun(flags: CheckRerun<'_>) -> views::check::Rerun {
    use views::check::shell_word;
    let mut shared: Vec<String> = flags
        .packs
        .iter()
        .map(|pack| format!("--pack {}", shell_word(pack)))
        .collect();
    if flags.min_confidence != Confidence::Possible {
        shared.push(format!(
            "--min-confidence {}",
            flags.min_confidence.as_str()
        ));
    }
    if let Some(since) = flags.since {
        shared.push(format!("--since {}", shell_word(since)));
    }
    let mut check_flags = shared.clone();
    if flags.staged {
        check_flags.push("--staged".to_string());
    }
    check_flags.extend(
        flags
            .coverage
            .iter()
            .map(|path| format!("--coverage {}", shell_word(&path.to_string_lossy()))),
    );
    if let Some(threshold) = flags.crap_threshold {
        check_flags.push(format!("--crap-threshold {threshold}"));
    }
    let mut rerun = views::check::Rerun::new(flags.path);
    rerun.only = flags.only;
    rerun.check_flags = check_flags;
    rerun.fix_flags = shared;
    rerun
}
