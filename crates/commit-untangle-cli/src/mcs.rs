use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::sync::Arc;

use anyhow::{bail, Result};
use clap::{Args, Parser, Subcommand};
use commit_untangle_core::mcs::{
    apply_proposal_body, format_deleted_files_script, format_replaced_files_script, lint_script,
    score_mdl_full, summarize_residual_patterns, LessonEntry, LessonOutcome, McsActionMode,
    McsIterationRecord, McsMetadata, McsMetric, McsProposal, McsRunReport, McsScript, McsShell,
    DEFAULT_ALLOWED_TOOLS, MCS_FORMAT_VERSION,
};
use commit_untangle_git::mcs_runner::{McsWorktreeEvaluator, ToolSandbox};
use commit_untangle_git::notes::EMPTY_TREE_OID;
use commit_untangle_git::{GitBackend, GitCliBackend, TargetSpec};
use commit_untangle_llm::prompts::{build_mcs_iteration_prompt, McsPromptContext};
use commit_untangle_llm::{
    generate_typed, ProviderModel, RecordingModel, ReplayModel, SemanticModel, UsageTracker,
};

use crate::config::resolve_mcs_defaults;
use crate::packaging::{render_completions_mcs, render_manpage_mcs, ShellKind};
use crate::{
    emit_cost_report, EXIT_INVARIANT_VIOLATION, EXIT_OK, EXIT_PRECONDITION, EXIT_USAGE_OR_CONFIG,
};

const CONFIRM_COMMIT_THRESHOLD: usize = 10;

/// Commit count selector for `-n / --max-count`: either a positive integer or `inf`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitCount {
    Count(usize),
    Infinite,
}

impl FromStr for CommitCount {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("inf") || trimmed.eq_ignore_ascii_case("infinity") {
            return Ok(Self::Infinite);
        }
        let n: usize = trimmed.parse().map_err(|_| {
            format!("invalid commit count '{s}' (expected a positive integer or 'inf')")
        })?;
        if n == 0 {
            return Err("commit count must be >= 1 (or 'inf')".to_owned());
        }
        Ok(Self::Count(n))
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "git-mcs",
    version,
    about = "Derive, verify, and manage Minimum Change Scripts stored in Git notes"
)]
pub struct McsCli {
    /// Run as if started in <REPO> instead of the current working directory
    #[arg(short = 'C', long = "repo", global = true)]
    pub repo: Option<PathBuf>,

    /// Git notes reference [default: refs/notes/mcs]
    #[arg(long = "notes-ref", global = true, value_name = "REF")]
    pub notes_ref: Option<String>,

    /// Append JSONL AI cost report to <PATH> instead of printing to stdout
    #[arg(long = "cost-report", global = true, value_name = "PATH")]
    pub cost_report: Option<PathBuf>,

    /// Generate shell completions (bash, zsh, fish, powershell) and exit
    #[arg(long = "generate-completions", value_name = "SHELL")]
    pub generate_completions: Option<String>,

    /// Generate roff manpage (git-mcs.1) to stdout and exit
    #[arg(long = "generate-manpage")]
    pub generate_manpage: bool,

    #[command(subcommand)]
    pub command: Option<McsCommand>,
}

#[derive(Debug, Subcommand)]
pub enum McsCommand {
    /// Derive, verify, and store a Minimum Change Script in Git notes (default)
    Derive(Box<McsDeriveArgs>),
    /// Display the stored MCS note for a revision
    Show(McsShowArgs),
    /// Re-execute and verify a stored MCS note against its recorded tip tree
    Verify(McsVerifyArgs),
    /// Execute a stored MCS script in the current working tree
    Apply(McsApplyArgs),
    /// List commits that have stored MCS notes
    List(McsListArgs),
    /// Explode commits with MCS notes into body + residual commits linked via `git replace`
    Split(McsSplitArgs),
    /// Remove the stored MCS note from a revision
    Rm(McsRmArgs),
}

#[derive(Debug, Args)]
pub struct McsDeriveArgs {
    /// Commit (default: HEAD) or range (A..B, A...B) to derive an MCS for
    #[arg(value_name = "REVISION_OR_RANGE")]
    pub target: Option<String>,

    /// Process the last N commits (or 'inf' for entire history)
    #[arg(short = 'n', long = "max-count", value_name = "N|inf")]
    pub max_count: Option<CommitCount>,

    /// Process all commits reachable from all branches
    #[arg(long = "all")]
    pub all: bool,

    /// Skip confirmation prompt when processing more than 10 commits
    #[arg(short = 'y', long = "yes")]
    pub yes: bool,

    /// List and validate existing MCS notes instead of computing new scripts
    #[arg(long = "verify")]
    pub verify: bool,

    /// Like --verify, but removes MCS notes that are invalid or fail compression criteria
    #[arg(long = "prune")]
    pub prune: bool,

    /// Explode commits with MCS notes into body + residual commits linked via `git replace`
    #[arg(long = "split")]
    pub split: bool,

    /// Explicit base revision (equivalent to <BASE>..<REVISION>)
    #[arg(long = "base", value_name = "REV")]
    pub base: Option<String>,

    /// Minimum raw byte savings required over the 0-length baseline script
    #[arg(long = "min-savings-bytes", value_name = "BYTES")]
    pub min_savings_bytes: Option<usize>,

    /// Minimum percent compression required over the 0-length baseline script (0..=100)
    #[arg(long = "min-compression-percent", value_name = "PERCENT")]
    pub min_compression_percent: Option<f64>,

    /// Provider-qualified LLM identifier (e.g. anthropic::claude-sonnet-4-5)
    #[arg(short = 'm', long = "model", value_name = "PROVIDER::ID")]
    pub model: Option<String>,

    /// Run deterministically without LLM calls (emits baseline residual MCS)
    #[arg(long = "no-llm")]
    pub no_llm: bool,

    /// Add a tool to the execution whitelist (repeatable)
    #[arg(long = "allow-tool", value_name = "TOOL")]
    pub allow_tool: Vec<String>,

    /// Comma-separated list of additional whitelisted tools
    #[arg(long = "tools", value_name = "CSV")]
    pub tools: Option<String>,

    /// Start from an empty tool whitelist before --allow-tool / --tools
    #[arg(long = "no-default-tools")]
    pub no_default_tools: bool,

    /// Target shell interpreter: bash | sh
    #[arg(long = "shell", value_name = "SHELL")]
    pub shell: Option<String>,

    /// MDL cost metric: bytes | lines
    #[arg(long = "metric", value_name = "METRIC")]
    pub metric: Option<String>,

    /// Maximum refinement iterations
    #[arg(long = "max-iterations", value_name = "N")]
    pub max_iterations: Option<usize>,

    /// Stop after N consecutive non-improving iterations
    #[arg(long = "max-stalls", value_name = "N")]
    pub max_stalls: Option<usize>,

    /// Per-iteration script execution timeout in seconds
    #[arg(long = "timeout", value_name = "SECS")]
    pub timeout: Option<u64>,

    /// Do not write the derived script to Git notes
    #[arg(long = "no-note")]
    pub no_note: bool,

    /// Also write the final executable script to <PATH>
    #[arg(short = 'o', long = "output", value_name = "PATH")]
    pub output: Option<PathBuf>,

    /// Overwrite an existing MCS note on the target commit
    #[arg(short = 'f', long = "force")]
    pub force: bool,

    /// Run the final script body twice and assert identical mid_tree
    #[arg(long = "check-determinism")]
    pub check_determinism: bool,

    /// Record LLM calls to a JSONL cassette file
    #[arg(long = "record-llm", value_name = "PATH")]
    pub record_llm: Option<PathBuf>,

    /// Replay LLM calls offline from a JSONL cassette file
    #[arg(long = "replay-llm", value_name = "PATH")]
    pub replay_llm: Option<PathBuf>,

    /// Print structured JSON run report to stdout
    #[arg(long = "json")]
    pub json_stdout: bool,

    /// Suppress non-essential status messages on stderr
    #[arg(short = 'q', long = "quiet")]
    pub quiet: bool,

    /// Optional repository pathspecs restricting the analyzed diff
    #[arg(last = true, value_name = "PATHSPECS")]
    pub pathspecs: Vec<String>,
}

#[derive(Debug, Args)]
pub struct McsShowArgs {
    /// Revision whose MCS note to display [default: HEAD]
    #[arg(value_name = "REV")]
    pub rev: Option<String>,

    /// Print only the script body (omitting header and residual)
    #[arg(long = "body-only")]
    pub body_only: bool,

    /// Print only the raw residual patch bytes
    #[arg(long = "residual-only")]
    pub residual_only: bool,

    /// Print summary metadata and compression statistics
    #[arg(long = "stats")]
    pub stats: bool,

    /// Print metadata as JSON (implies --stats)
    #[arg(long = "json")]
    pub json_stdout: bool,
}

#[derive(Debug, Args)]
pub struct McsVerifyArgs {
    /// Revision whose MCS note to verify [default: HEAD]
    #[arg(value_name = "REV")]
    pub rev: Option<String>,

    /// List and verify MCS notes across the last N commits (or 'inf' for entire history)
    #[arg(short = 'n', long = "max-count", value_name = "N|inf")]
    pub max_count: Option<CommitCount>,

    /// List and verify MCS notes across all commits reachable from all branches
    #[arg(long = "all")]
    pub all: bool,

    /// Remove MCS notes that are invalid or do not meet the compression criteria
    #[arg(long = "prune")]
    pub prune: bool,

    /// Minimum raw byte savings required when pruning (default: 1024)
    #[arg(long = "min-savings-bytes", value_name = "BYTES")]
    pub min_savings_bytes: Option<usize>,

    /// Minimum percent compression required when pruning (0..=100, default: 10.0)
    #[arg(long = "min-compression-percent", value_name = "PERCENT")]
    pub min_compression_percent: Option<f64>,

    /// Additional whitelisted tools required by the script
    #[arg(long = "allow-tool", value_name = "TOOL")]
    pub allow_tool: Vec<String>,

    /// Script execution timeout in seconds
    #[arg(long = "timeout", value_name = "SECS")]
    pub timeout: Option<u64>,

    /// Print verification result as JSON
    #[arg(long = "json")]
    pub json_stdout: bool,

    /// Suppress non-essential status messages on stderr
    #[arg(short = 'q', long = "quiet")]
    pub quiet: bool,

    /// Optional repository pathspecs restricting commit traversal
    #[arg(last = true, value_name = "PATHSPECS")]
    pub pathspecs: Vec<String>,
}

#[derive(Debug, Args)]
pub struct McsApplyArgs {
    /// Revision whose MCS note to apply [default: HEAD]
    #[arg(value_name = "REV")]
    pub rev: Option<String>,

    /// Execute only the script body, skipping the original commit's residual heredoc
    #[arg(long = "body-only")]
    pub body_only: bool,

    /// Additional whitelisted tools required by the script
    #[arg(long = "allow-tool", value_name = "TOOL")]
    pub allow_tool: Vec<String>,

    /// Allow applying into a working tree with uncommitted changes
    #[arg(long = "allow-dirty")]
    pub allow_dirty: bool,

    /// Print the script that would be executed without running it
    #[arg(long = "dry-run")]
    pub dry_run: bool,

    /// Script execution timeout in seconds
    #[arg(long = "timeout", value_name = "SECS")]
    pub timeout: Option<u64>,
}

#[derive(Debug, Args)]
pub struct McsListArgs {
    /// Print list as JSON array
    #[arg(long = "json")]
    pub json_stdout: bool,
}

#[derive(Debug, Args)]
pub struct McsSplitArgs {
    /// Revision whose MCS note to split into body + residual commits [default: HEAD]
    #[arg(value_name = "REV")]
    pub rev: Option<String>,

    /// Split commits across the last N commits (or 'inf' for entire history)
    #[arg(short = 'n', long = "max-count", value_name = "N|inf")]
    pub max_count: Option<CommitCount>,

    /// Split commits reachable from all branches
    #[arg(long = "all")]
    pub all: bool,

    /// Overwrite existing `git replace` refs if already present
    #[arg(short = 'f', long = "force")]
    pub force: bool,

    /// Compute body/residual trees without creating commits or `git replace` refs
    #[arg(long = "dry-run")]
    pub dry_run: bool,

    /// Additional whitelisted tools required by the script
    #[arg(long = "allow-tool", value_name = "TOOL")]
    pub allow_tool: Vec<String>,

    /// Script execution timeout in seconds
    #[arg(long = "timeout", value_name = "SECS")]
    pub timeout: Option<u64>,

    /// Print split results as JSON
    #[arg(long = "json")]
    pub json_stdout: bool,

    /// Suppress non-essential status messages on stderr
    #[arg(short = 'q', long = "quiet")]
    pub quiet: bool,

    /// Optional repository pathspecs restricting commit traversal
    #[arg(last = true, value_name = "PATHSPECS")]
    pub pathspecs: Vec<String>,
}

#[derive(Debug, Args)]
pub struct McsRmArgs {
    /// Revision whose MCS note to remove [default: HEAD]
    #[arg(value_name = "REV")]
    pub rev: Option<String>,
}

/// Normalizes argv so `git mcs [OPTIONS] [TARGET]` defaults to `git mcs derive ...`.
fn normalize_mcs_argv(args: Vec<OsString>) -> Vec<OsString> {
    if args.len() <= 1 {
        return args;
    }
    const KNOWN: &[&str] = &[
        "derive",
        "show",
        "verify",
        "apply",
        "list",
        "split",
        "rm",
        "help",
        "-h",
        "--help",
        "-V",
        "--version",
        "--generate-completions",
        "--generate-manpage",
    ];

    // Walk past leading global flags (-C / --repo / --notes-ref / --cost-report) to inspect the first subcommand token.
    let mut idx = 1usize;
    while idx < args.len() {
        let s = args[idx].to_string_lossy();
        if s == "-C" || s == "--repo" || s == "--notes-ref" || s == "--cost-report" {
            idx += 2;
            continue;
        }
        if s.starts_with("--repo=")
            || s.starts_with("--notes-ref=")
            || s.starts_with("--cost-report=")
        {
            idx += 1;
            continue;
        }
        if KNOWN.contains(&s.as_ref()) {
            return args;
        }
        // Not a known subcommand: insert `derive` at `idx`.
        let mut out = Vec::with_capacity(args.len() + 1);
        out.extend_from_slice(&args[..idx]);
        out.push(OsString::from("derive"));
        out.extend_from_slice(&args[idx..]);
        return out;
    }
    args
}

pub fn entrypoint_mcs<I, T>(args: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let raw: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let normalized = normalize_mcs_argv(raw);

    let cli = match McsCli::try_parse_from(normalized) {
        Ok(c) => c,
        Err(e) => {
            let kind = e.kind();
            let _ = e.print();
            return match kind {
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                    EXIT_OK
                }
                _ => EXIT_USAGE_OR_CONFIG,
            };
        }
    };

    if let Some(ref shell_name) = cli.generate_completions {
        match ShellKind::parse(shell_name) {
            Ok(shell) => {
                let _ = std::io::stdout().write_all(render_completions_mcs(shell).as_bytes());
                return EXIT_OK;
            }
            Err(msg) => {
                eprintln!("error: {msg}");
                return EXIT_USAGE_OR_CONFIG;
            }
        }
    }
    if cli.generate_manpage {
        let _ = std::io::stdout().write_all(render_manpage_mcs().as_bytes());
        return EXIT_OK;
    }

    let repo_dir = cli.repo.unwrap_or_else(|| PathBuf::from("."));
    let defaults = match resolve_mcs_defaults(&repo_dir) {
        Ok(d) => d,
        Err(msg) => {
            eprintln!("error: {msg}");
            return EXIT_USAGE_OR_CONFIG;
        }
    };
    let notes_ref = cli.notes_ref.unwrap_or(defaults.notes_ref.clone());

    let (backend, _repo_info) = match GitCliBackend::discover(&repo_dir) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("error: {e}");
            return EXIT_PRECONDITION;
        }
    };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: failed to initialize runtime: {e}");
            return EXIT_PRECONDITION;
        }
    };

    let cmd = cli.command.unwrap_or_else(|| {
        McsCommand::Derive(Box::new(McsDeriveArgs {
            target: None,
            max_count: None,
            all: false,
            yes: false,
            verify: false,
            prune: false,
            split: false,
            base: None,
            min_savings_bytes: None,
            min_compression_percent: None,
            model: None,
            no_llm: false,
            allow_tool: Vec::new(),
            tools: None,
            no_default_tools: false,
            shell: None,
            metric: None,
            max_iterations: None,
            max_stalls: None,
            timeout: None,
            no_note: false,
            output: None,
            force: false,
            check_determinism: false,
            record_llm: None,
            replay_llm: None,
            json_stdout: false,
            quiet: false,
            pathspecs: Vec::new(),
        }))
    });

    match cmd {
        McsCommand::Derive(args) => rt.block_on(cmd_derive(
            &backend,
            &defaults,
            &notes_ref,
            *args,
            cli.cost_report.as_deref(),
        )),
        McsCommand::Show(args) => cmd_show(&backend, &notes_ref, args),
        McsCommand::Verify(args) => cmd_verify(&backend, &defaults, &notes_ref, args),
        McsCommand::Apply(args) => cmd_apply(&backend, &defaults, &notes_ref, args),
        McsCommand::List(args) => cmd_list(&backend, &notes_ref, args),
        McsCommand::Split(args) => cmd_split(&backend, &defaults, &notes_ref, args),
        McsCommand::Rm(args) => cmd_rm(&backend, &notes_ref, args),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct McsSavingsSummary {
    pub baseline_bytes: usize,
    pub total_bytes: usize,
    pub savings_bytes: usize,
    pub savings_percent: f64,
}

/// Evaluates whether a derived MCS script meaningfully improves upon the 0-length baseline script.
///
/// Always rejects empty scripts or scripts whose total byte size is not strictly smaller than the
/// baseline diff. When both `min_bytes` and `min_percent` are `Some`, satisfying **either**
/// threshold accepts the MCS. When only one threshold is `Some`, that threshold must be satisfied.
pub fn evaluate_mcs_savings(
    body: &str,
    baseline_bytes: usize,
    residual_bytes: usize,
    min_bytes: Option<usize>,
    min_percent: Option<f64>,
) -> std::result::Result<McsSavingsSummary, String> {
    let body_bytes = body.trim().len();
    let total_bytes = body_bytes.saturating_add(residual_bytes);
    let savings_bytes = baseline_bytes.saturating_sub(total_bytes);
    let savings_percent = if baseline_bytes == 0 {
        0.0
    } else {
        (savings_bytes as f64 / baseline_bytes as f64) * 100.0
    };

    if body_bytes == 0 || total_bytes >= baseline_bytes || savings_bytes == 0 {
        return Err(format!(
            "MCS script is not better than the 0-length baseline script (baseline={baseline_bytes}B, total={total_bytes}B, saved=0B)"
        ));
    }

    let meets = match (min_bytes, min_percent) {
        (Some(b), Some(p)) => savings_bytes >= b || savings_percent >= p,
        (Some(b), None) => savings_bytes >= b,
        (None, Some(p)) => savings_percent >= p,
        (None, None) => true,
    };

    if !meets {
        let req_desc = match (min_bytes, min_percent) {
            (Some(b), Some(p)) => format!(">= {b}B or >= {p:.1}%"),
            (Some(b), None) => format!(">= {b}B"),
            (None, Some(p)) => format!(">= {p:.1}%"),
            (None, None) => "> 0B".to_owned(),
        };
        return Err(format!(
            "MCS savings below threshold (baseline={baseline_bytes}B, total={total_bytes}B, saved={savings_bytes}B / {savings_percent:.1}%; requires {req_desc})"
        ));
    }

    Ok(McsSavingsSummary {
        baseline_bytes,
        total_bytes,
        savings_bytes,
        savings_percent,
    })
}

fn resolve_savings_thresholds(
    cli_bytes: Option<usize>,
    cli_percent: Option<f64>,
    defaults: &crate::config::McsDefaults,
) -> std::result::Result<(Option<usize>, Option<f64>), String> {
    if let Some(pct) = cli_percent {
        if !pct.is_finite() || !(0.0..=100.0).contains(&pct) {
            return Err(format!(
                "invalid --min-compression-percent `{pct}` (expected a number in 0..=100)"
            ));
        }
    }
    match (cli_bytes, cli_percent) {
        (Some(b), Some(p)) => Ok((Some(b), Some(p))),
        (Some(b), None) => Ok((Some(b), None)),
        (None, Some(p)) => Ok((None, Some(p))),
        (None, None) => Ok((
            Some(defaults.min_savings_bytes),
            Some(defaults.min_compression_percent),
        )),
    }
}

fn resolve_commit_list(
    backend: &GitCliBackend,
    target: Option<&str>,
    max_count: Option<CommitCount>,
    all: bool,
    pathspecs: &[String],
) -> std::result::Result<Vec<String>, i32> {
    let mut cmd_args: Vec<String> = vec!["rev-list".to_owned()];
    if let Some(CommitCount::Count(n)) = max_count {
        cmd_args.push(format!("--max-count={n}"));
    }
    if all {
        cmd_args.push("--branches".to_owned());
        cmd_args.push("HEAD".to_owned());
    } else {
        cmd_args.push(target.unwrap_or("HEAD").to_owned());
    }
    if !pathspecs.is_empty() {
        cmd_args.push("--".to_owned());
        cmd_args.extend(pathspecs.iter().cloned());
    }

    let out = Command::new("git")
        .current_dir(backend.root())
        .args(&cmd_args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output();

    match out {
        Ok(o) if o.status.success() => {
            let commits: Vec<String> = String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect();
            Ok(commits)
        }
        Ok(o) => {
            eprintln!(
                "error: failed to resolve commits (`git {}`): {}",
                cmd_args.join(" "),
                String::from_utf8_lossy(&o.stderr).trim()
            );
            Err(EXIT_USAGE_OR_CONFIG)
        }
        Err(e) => {
            eprintln!("error: failed to invoke git: {e}");
            Err(EXIT_PRECONDITION)
        }
    }
}

fn resolve_parent_or_empty_tree(backend: &GitCliBackend, commit_oid: &str) -> String {
    let out = Command::new("git")
        .current_dir(backend.root())
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{commit_oid}^"),
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let parent = String::from_utf8_lossy(&o.stdout).trim().to_owned();
            if parent.is_empty() {
                EMPTY_TREE_OID.to_owned()
            } else {
                parent
            }
        }
        _ => EMPTY_TREE_OID.to_owned(),
    }
}

fn confirm_batch_operation(count: usize, operation: &str) -> bool {
    let mut stderr = std::io::stderr();
    let _ = write!(
        stderr,
        "About to process {count} commits ({operation}). Continue? [y/N] "
    );
    let _ = stderr.flush();
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) | Err(_) => false,
        Ok(_) => matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes"),
    }
}

async fn cmd_derive(
    backend: &GitCliBackend,
    defaults: &crate::config::McsDefaults,
    notes_ref: &str,
    args: McsDeriveArgs,
    cost_report_path: Option<&Path>,
) -> i32 {
    let usage_tracker = Arc::new(UsageTracker::new());
    let mut json_embedded = false;
    let code = cmd_derive_inner(
        backend,
        defaults,
        notes_ref,
        args,
        &usage_tracker,
        cost_report_path,
        &mut json_embedded,
    )
    .await;
    if !json_embedded {
        emit_cost_report(&usage_tracker, "git-mcs", cost_report_path);
    }
    code
}

async fn cmd_derive_inner(
    backend: &GitCliBackend,
    defaults: &crate::config::McsDefaults,
    notes_ref: &str,
    args: McsDeriveArgs,
    usage_tracker: &Arc<UsageTracker>,
    cost_report_path: Option<&Path>,
    json_embedded: &mut bool,
) -> i32 {
    if args.split {
        return cmd_split(
            backend,
            defaults,
            notes_ref,
            McsSplitArgs {
                rev: args.target,
                max_count: args.max_count,
                all: args.all,
                force: args.force,
                dry_run: false,
                allow_tool: args.allow_tool,
                timeout: args.timeout,
                json_stdout: args.json_stdout,
                quiet: args.quiet,
                pathspecs: args.pathspecs,
            },
        );
    }

    if args.verify || args.prune {
        return cmd_verify(
            backend,
            defaults,
            notes_ref,
            McsVerifyArgs {
                rev: args.target,
                max_count: args.max_count,
                all: args.all,
                prune: args.prune,
                min_savings_bytes: args.min_savings_bytes,
                min_compression_percent: args.min_compression_percent,
                allow_tool: args.allow_tool,
                timeout: args.timeout,
                json_stdout: args.json_stdout,
                quiet: args.quiet,
                pathspecs: args.pathspecs,
            },
        );
    }

    let (min_savings_bytes, min_compression_percent) = match resolve_savings_thresholds(
        args.min_savings_bytes,
        args.min_compression_percent,
        defaults,
    ) {
        Ok(pair) => pair,
        Err(msg) => {
            eprintln!("error: {msg}");
            return EXIT_USAGE_OR_CONFIG;
        }
    };

    let shell = match args.shell {
        Some(ref s) => match s.parse::<McsShell>() {
            Ok(sh) => sh,
            Err(e) => {
                eprintln!("error: {e}");
                return EXIT_USAGE_OR_CONFIG;
            }
        },
        None => defaults.shell,
    };
    let metric = match args.metric {
        Some(ref m) => match m.parse::<McsMetric>() {
            Ok(mt) => mt,
            Err(e) => {
                eprintln!("error: {e}");
                return EXIT_USAGE_OR_CONFIG;
            }
        },
        None => defaults.metric,
    };

    let mut allow_tools = defaults.allow_tools.clone();
    for t in args.allow_tool {
        if !allow_tools.contains(&t) {
            allow_tools.push(t);
        }
    }
    if let Some(ref csv) = args.tools {
        for part in csv.split(',') {
            let t = part.trim();
            if !t.is_empty() && !allow_tools.iter().any(|x| x == t) {
                allow_tools.push(t.to_owned());
            }
        }
    }

    let model_name = args.model.or_else(|| defaults.model.clone());
    let semantic_model: Option<Box<dyn SemanticModel>> = if args.no_llm {
        None
    } else if let Some(ref replay_path) = args.replay_llm {
        match ReplayModel::from_jsonl_file(replay_path) {
            Ok(m) => Some(Box::new(
                m.with_usage_tracker(Arc::clone(usage_tracker)),
            )),
            Err(e) => {
                eprintln!("error: failed to load replay cassette: {e}");
                return EXIT_USAGE_OR_CONFIG;
            }
        }
    } else if let Some(ref spec) = model_name {
        match ProviderModel::from_env(spec) {
            Ok(provider) => {
                let provider = provider.with_usage_tracker(Arc::clone(usage_tracker));
                if let Some(ref rec_path) = args.record_llm {
                    Some(Box::new(RecordingModel::new(provider, rec_path)))
                } else {
                    Some(Box::new(provider))
                }
            }
            Err(e) => {
                eprintln!("error: {e}");
                return EXIT_USAGE_OR_CONFIG;
            }
        }
    } else {
        None
    };

    let opts = McsDeriveOptions {
        shell,
        metric,
        max_iterations: args.max_iterations.unwrap_or(defaults.max_iterations),
        max_stalls: args.max_stalls.unwrap_or(defaults.max_stalls),
        min_improvement: 1,
        timeout_secs: args.timeout.unwrap_or(defaults.timeout_secs),
        allow_tools,
        use_default_tools: !args.no_default_tools,
        model_name: if args.no_llm { None } else { model_name },
        notes_ref: if args.no_note {
            None
        } else {
            Some(notes_ref.to_owned())
        },
        check_determinism: args.check_determinism,
        quiet: args.quiet,
    };

    // Batch mode: `-n <N|inf>` or `--all`
    if args.max_count.is_some() || args.all {
        if args.base.is_some() {
            eprintln!("error: `--base` cannot be combined with `-n` or `--all`");
            return EXIT_USAGE_OR_CONFIG;
        }
        if args.output.is_some() {
            eprintln!("error: `--output` cannot be combined with batch mode (`-n` / `--all`)");
            return EXIT_USAGE_OR_CONFIG;
        }
        let commits = match resolve_commit_list(
            backend,
            args.target.as_deref(),
            args.max_count,
            args.all,
            &args.pathspecs,
        ) {
            Ok(c) => c,
            Err(code) => return code,
        };

        if commits.is_empty() {
            if !args.quiet {
                eprintln!("[git-mcs] No commits matched selection.");
            }
            if args.json_stdout {
                let _ = writeln!(std::io::stdout(), "[]");
            }
            return EXIT_OK;
        }

        if commits.len() > CONFIRM_COMMIT_THRESHOLD
            && !args.yes
            && !confirm_batch_operation(commits.len(), "MCS derivation")
        {
            eprintln!("Aborted.");
            return EXIT_PRECONDITION;
        }

        let mut stored = 0usize;
        let mut rejected = 0usize;
        let mut skipped = 0usize;
        let mut failed = 0usize;
        let mut json_results = Vec::with_capacity(commits.len());

        for oid in &commits {
            let short = &oid[..10.min(oid.len())];
            let subject = backend.commit_subject(oid).unwrap_or_default();

            if !args.no_note && !args.force {
                match backend.read_note(notes_ref, oid) {
                    Ok(Some(_)) => {
                        skipped += 1;
                        if !args.quiet {
                            eprintln!(
                                "[git-mcs] {short}: skipped (MCS note already exists; pass --force to overwrite) — {subject}"
                            );
                        }
                        json_results.push(serde_json::json!({
                            "commit": oid,
                            "subject": subject,
                            "status": "skipped",
                            "reason": "MCS note already exists",
                        }));
                        continue;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        failed += 1;
                        eprintln!("error: {short}: {e}");
                        json_results.push(serde_json::json!({
                            "commit": oid,
                            "subject": subject,
                            "status": "error",
                            "reason": e.to_string(),
                        }));
                        continue;
                    }
                }
            }

            let base = resolve_parent_or_empty_tree(backend, oid);
            match derive_mcs(
                backend,
                &base,
                oid,
                &args.pathspecs,
                semantic_model.as_deref(),
                &opts,
            )
            .await
            {
                Ok(out) => {
                    match evaluate_mcs_savings(
                        &out.script.body,
                        out.baseline_bytes,
                        out.script.residual_byte_len(),
                        min_savings_bytes,
                        min_compression_percent,
                    ) {
                        Ok(savings) => {
                            let rendered = out.script.render();
                            if !args.no_note {
                                if let Err(e) = backend.write_note(
                                    notes_ref,
                                    oid,
                                    rendered.as_slice(),
                                    args.force,
                                ) {
                                    failed += 1;
                                    eprintln!("error: {short}: failed to store MCS note: {e}");
                                    json_results.push(serde_json::json!({
                                        "commit": oid,
                                        "subject": subject,
                                        "status": "error",
                                        "reason": e.to_string(),
                                    }));
                                    continue;
                                }
                            }
                            stored += 1;
                            if !args.quiet {
                                eprintln!(
                                    "[git-mcs] {short}: stored (baseline={}B -> total={}B, saved={}B / {:.1}%) — {subject}",
                                    savings.baseline_bytes,
                                    savings.total_bytes,
                                    savings.savings_bytes,
                                    savings.savings_percent
                                );
                            }
                            json_results.push(serde_json::json!({
                                "commit": oid,
                                "subject": subject,
                                "status": "stored",
                                "accepted": true,
                                "report": out.report,
                            }));
                        }
                        Err(reason) => {
                            rejected += 1;
                            if !args.quiet {
                                eprintln!("[git-mcs] {short}: rejected ({reason}) — {subject}");
                            }
                            json_results.push(serde_json::json!({
                                "commit": oid,
                                "subject": subject,
                                "status": "rejected",
                                "accepted": false,
                                "reason": reason,
                                "report": out.report,
                            }));
                        }
                    }
                }
                Err(e) => {
                    failed += 1;
                    eprintln!("error: {short}: {e}");
                    json_results.push(serde_json::json!({
                        "commit": oid,
                        "subject": subject,
                        "status": "error",
                        "reason": e.to_string(),
                    }));
                }
            }
        }

        if !args.quiet {
            eprintln!(
                "[git-mcs] Processed {} commit(s): {} stored, {} rejected, {} skipped, {} error(s)",
                commits.len(),
                stored,
                rejected,
                skipped,
                failed
            );
        }
        if args.json_stdout {
            let _ = writeln!(
                std::io::stdout(),
                "{}",
                serde_json::to_string_pretty(&json_results).unwrap()
            );
        }
        return if failed > 0 {
            EXIT_INVARIANT_VIOLATION
        } else {
            EXIT_OK
        };
    }

    // Single target mode
    let target_spec = TargetSpec {
        spec: args.target.unwrap_or_else(|| "HEAD".to_owned()),
        base_override: args.base,
        pathspecs: args.pathspecs.clone(),
    };
    let target = match backend.resolve_target(&target_spec).await {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: {e}");
            return EXIT_PRECONDITION;
        }
    };

    if !args.no_note && !args.force {
        match backend.read_note(notes_ref, &target.tip) {
            Ok(Some(_)) => {
                eprintln!(
                    "error: MCS note already exists for {} in {notes_ref} (pass --force to overwrite)",
                    &target.tip[..10.min(target.tip.len())]
                );
                return EXIT_PRECONDITION;
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("error: {e}");
                return EXIT_PRECONDITION;
            }
        }
    }

    let out = match derive_mcs(
        backend,
        &target.base,
        &target.tip,
        &args.pathspecs,
        semantic_model.as_deref(),
        &opts,
    )
    .await
    {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {e}");
            return EXIT_INVARIANT_VIOLATION;
        }
    };

    if let Err(reason) = evaluate_mcs_savings(
        &out.script.body,
        out.baseline_bytes,
        out.script.residual_byte_len(),
        min_savings_bytes,
        min_compression_percent,
    ) {
        if !args.quiet {
            eprintln!("[git-mcs] {}: rejected ({reason})", target.short_id);
        }
        if args.json_stdout {
            let mut payload = serde_json::json!({
                "accepted": false,
                "rejection_reason": reason,
                "report": out.report,
            });
            if cost_report_path.is_none() {
                if let Some(report) = usage_tracker.build_report("git-mcs") {
                    if let (Some(obj), Ok(rep_val)) =
                        (payload.as_object_mut(), serde_json::to_value(&report))
                    {
                        obj.insert("cost_report".to_owned(), rep_val);
                        *json_embedded = true;
                    }
                }
            }
            let _ = writeln!(
                std::io::stdout(),
                "{}",
                serde_json::to_string_pretty(&payload).unwrap()
            );
        }
        return EXIT_PRECONDITION;
    }

    let rendered = out.script.render();

    if !args.no_note {
        if let Err(e) = backend.write_note(notes_ref, &target.tip, rendered.as_slice(), args.force)
        {
            eprintln!("error: failed to store MCS note: {e}");
            return EXIT_PRECONDITION;
        }
    }

    if let Some(ref out_path) = args.output {
        if let Err(e) = write_executable_file(out_path, rendered.as_slice()) {
            eprintln!("error: failed to write {}: {e}", out_path.display());
            return EXIT_PRECONDITION;
        }
    }

    if !args.quiet {
        eprintln!(
            "[git-mcs] {} ({}..{}): baseline={} -> body={} + residual={} = total={} ({:.1}%) [verified]",
            target.short_id,
            &target.base[..10.min(target.base.len())],
            &target.tip[..10.min(target.tip.len())],
            out.report.baseline_cost,
            out.report.final_body_cost,
            out.report.final_residual_cost,
            out.report.final_total_cost,
            out.report.compression_ratio * 100.0
        );
    }

    if args.json_stdout {
        let mut rendered_json = None;
        if cost_report_path.is_none() {
            if let Some(report) = usage_tracker.build_report("git-mcs") {
                if let Ok(mut val) = serde_json::to_value(&out.report) {
                    if let (Some(obj), Ok(rep_val)) =
                        (val.as_object_mut(), serde_json::to_value(&report))
                    {
                        obj.insert("cost_report".to_owned(), rep_val);
                        if let Ok(s) = serde_json::to_string_pretty(&val) {
                            rendered_json = Some(s);
                            *json_embedded = true;
                        }
                    }
                }
            }
        }
        let s = match rendered_json {
            Some(s) => Ok(s),
            None => serde_json::to_string_pretty(&out.report),
        };
        match s {
            Ok(s) => {
                let _ = std::io::stdout().write_all(s.as_bytes());
                let _ = std::io::stdout().write_all(b"\n");
            }
            Err(e) => {
                eprintln!("error: failed to serialize JSON report: {e}");
                return EXIT_INVARIANT_VIOLATION;
            }
        }
    } else if args.no_note && args.output.is_none() {
        let _ = std::io::stdout().write_all(rendered.as_slice());
    }

    EXIT_OK
}

fn resolve_single_commit(backend: &GitCliBackend, rev: Option<&str>) -> Result<String, i32> {
    let spec = rev.unwrap_or("HEAD");
    let out = Command::new("git")
        .current_dir(backend.root())
        .args(["rev-parse", "--verify", &format!("{spec}^{{commit}}")])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output();
    match out {
        Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).trim().to_owned()),
        Ok(o) => {
            eprintln!(
                "error: invalid revision `{spec}`: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            );
            Err(EXIT_USAGE_OR_CONFIG)
        }
        Err(e) => {
            eprintln!("error: failed to invoke git: {e}");
            Err(EXIT_PRECONDITION)
        }
    }
}

fn load_parsed_note(
    backend: &GitCliBackend,
    notes_ref: &str,
    oid: &str,
) -> Result<(commit_untangle_core::bytes::RawBytes, McsScript), i32> {
    let raw = match backend.read_note(notes_ref, oid) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            eprintln!(
                "error: no MCS note found for {} in {notes_ref}",
                &oid[..10.min(oid.len())]
            );
            return Err(EXIT_PRECONDITION);
        }
        Err(e) => {
            eprintln!("error: {e}");
            return Err(EXIT_PRECONDITION);
        }
    };
    let parsed = match McsScript::parse(raw.as_slice()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return Err(EXIT_INVARIANT_VIOLATION);
        }
    };
    Ok((raw, parsed))
}

fn cmd_show(backend: &GitCliBackend, notes_ref: &str, args: McsShowArgs) -> i32 {
    let oid = match resolve_single_commit(backend, args.rev.as_deref()) {
        Ok(o) => o,
        Err(code) => return code,
    };
    let (raw, parsed) = match load_parsed_note(backend, notes_ref, &oid) {
        Ok(pair) => pair,
        Err(code) => return code,
    };

    let mut stdout = std::io::stdout();
    if args.json_stdout {
        match serde_json::to_string_pretty(&parsed.metadata) {
            Ok(s) => {
                let _ = stdout.write_all(s.as_bytes());
                let _ = stdout.write_all(b"\n");
            }
            Err(e) => {
                eprintln!("error: {e}");
                return EXIT_INVARIANT_VIOLATION;
            }
        }
    } else if args.stats {
        let m = &parsed.metadata;
        let _ = writeln!(
            stdout,
            "commit:   {}\nbase:     {}\nmetric:   {}\nbaseline: {}\nbody:     {}\nresidual: {}\ntotal:    {}\nratio:    {:.4}\ntools:    {}\nmodel:    {}",
            m.tip,
            m.base,
            m.metric,
            m.baseline_cost,
            m.body_cost,
            m.residual_cost,
            m.total_cost,
            m.ratio(),
            m.tools.join(","),
            m.model.as_deref().unwrap_or("(none)")
        );
    } else if args.body_only {
        if !parsed.body.is_empty() {
            let _ = stdout.write_all(parsed.body.as_bytes());
            if !parsed.body.ends_with('\n') {
                let _ = stdout.write_all(b"\n");
            }
        }
    } else if args.residual_only {
        if !parsed.deleted_files.is_empty() {
            let del = format_deleted_files_script(&parsed.deleted_files);
            let _ = stdout.write_all(del.as_bytes());
        }
        if !parsed.replaced_files.is_empty() {
            let rep = format_replaced_files_script(&parsed.replaced_files);
            let _ = stdout.write_all(rep.as_bytes());
        }
        let _ = stdout.write_all(parsed.residual.as_slice());
    } else {
        let _ = stdout.write_all(raw.as_slice());
    }

    EXIT_OK
}

fn verify_single_note_raw(
    backend: &GitCliBackend,
    defaults: &crate::config::McsDefaults,
    raw: &[u8],
    parsed: &McsScript,
    extra_cli_tools: &[String],
    timeout_secs: u64,
) -> std::result::Result<bool, String> {
    let mut extra_tools = defaults.allow_tools.clone();
    for t in parsed.metadata.tools.iter().chain(extra_cli_tools.iter()) {
        if !DEFAULT_ALLOWED_TOOLS.contains(&t.as_str()) && !extra_tools.contains(t) {
            extra_tools.push(t.clone());
        }
    }
    let sandbox =
        ToolSandbox::new(DEFAULT_ALLOWED_TOOLS, &extra_tools).map_err(|e| e.to_string())?;
    let evaluator = McsWorktreeEvaluator::open(backend.root(), &parsed.metadata.base)
        .map_err(|e| e.to_string())?;
    evaluator
        .verify_full_script(
            raw,
            parsed.metadata.shell,
            &parsed.metadata.tip_tree,
            &sandbox,
            timeout_secs,
        )
        .map_err(|e| e.to_string())
}

fn note_baseline_bytes(
    backend: &GitCliBackend,
    parsed: &McsScript,
) -> std::result::Result<usize, String> {
    let opt = backend
        .diff_trees_optimized(&parsed.metadata.base_tree, &parsed.metadata.tip_tree, &[])
        .map_err(|e| e.to_string())?;
    Ok(format_deleted_files_script(&opt.deleted_files)
        .len()
        .saturating_add(format_replaced_files_script(&opt.replaced_files).len())
        .saturating_add(opt.patch.len()))
}

fn cmd_verify(
    backend: &GitCliBackend,
    defaults: &crate::config::McsDefaults,
    notes_ref: &str,
    args: McsVerifyArgs,
) -> i32 {
    let timeout = args.timeout.unwrap_or(defaults.timeout_secs);
    let (min_savings_bytes, min_compression_percent) = if args.prune {
        match resolve_savings_thresholds(
            args.min_savings_bytes,
            args.min_compression_percent,
            defaults,
        ) {
            Ok(pair) => pair,
            Err(msg) => {
                eprintln!("error: {msg}");
                return EXIT_USAGE_OR_CONFIG;
            }
        }
    } else {
        (None, None)
    };

    // Batch verify / prune mode (`git mcs --verify -n 5`, `git mcs --prune --all`, etc.)
    if args.max_count.is_some() || args.all {
        let commits = match resolve_commit_list(
            backend,
            args.rev.as_deref(),
            args.max_count,
            args.all,
            &args.pathspecs,
        ) {
            Ok(c) => c,
            Err(code) => return code,
        };

        let mut ok_count = 0usize;
        let mut failed_count = 0usize;
        let mut pruned_count = 0usize;
        let mut missing_count = 0usize;
        let mut json_rows = Vec::with_capacity(commits.len());

        for oid in &commits {
            let short = &oid[..10.min(oid.len())];
            let subject = backend.commit_subject(oid).unwrap_or_default();

            let raw = match backend.read_note(notes_ref, oid) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    missing_count += 1;
                    if !args.json_stdout {
                        println!("{short}  NONE                           {subject}");
                    }
                    json_rows.push(serde_json::json!({
                        "commit": oid,
                        "subject": subject,
                        "status": "missing",
                        "verified": serde_json::Value::Null,
                        "pruned": false,
                    }));
                    continue;
                }
                Err(e) => {
                    failed_count += 1;
                    if !args.json_stdout {
                        println!("{short}  FAILED  (read error: {e})  {subject}");
                    }
                    json_rows.push(serde_json::json!({
                        "commit": oid,
                        "subject": subject,
                        "status": "failed",
                        "verified": false,
                        "pruned": false,
                        "error": e.to_string(),
                    }));
                    continue;
                }
            };

            let parsed = match McsScript::parse(raw.as_slice()) {
                Ok(s) => s,
                Err(e) => {
                    if args.prune {
                        match backend.remove_note(notes_ref, oid) {
                            Ok(_) => {
                                pruned_count += 1;
                                if !args.json_stdout {
                                    println!("{short}  PRUNED  (malformed note: {e})  {subject}");
                                }
                                json_rows.push(serde_json::json!({
                                    "commit": oid,
                                    "subject": subject,
                                    "status": "pruned",
                                    "verified": false,
                                    "pruned": true,
                                    "reason": format!("malformed note: {e}"),
                                }));
                            }
                            Err(rm_err) => {
                                failed_count += 1;
                                if !args.json_stdout {
                                    println!("{short}  FAILED  (prune error: {rm_err})  {subject}");
                                }
                                json_rows.push(serde_json::json!({
                                    "commit": oid,
                                    "subject": subject,
                                    "status": "failed",
                                    "verified": false,
                                    "pruned": false,
                                    "error": rm_err.to_string(),
                                }));
                            }
                        }
                    } else {
                        failed_count += 1;
                        if !args.json_stdout {
                            println!("{short}  FAILED  (malformed note: {e})  {subject}");
                        }
                        json_rows.push(serde_json::json!({
                            "commit": oid,
                            "subject": subject,
                            "status": "failed",
                            "verified": false,
                            "pruned": false,
                            "error": e.to_string(),
                        }));
                    }
                    continue;
                }
            };

            // When pruning, check compression criteria before spinning up a worktree.
            if args.prune {
                let savings_res =
                    note_baseline_bytes(backend, &parsed).and_then(|baseline_bytes| {
                        evaluate_mcs_savings(
                            &parsed.body,
                            baseline_bytes,
                            parsed.residual_byte_len(),
                            min_savings_bytes,
                            min_compression_percent,
                        )
                    });
                if let Err(reason) = savings_res {
                    match backend.remove_note(notes_ref, oid) {
                        Ok(_) => {
                            pruned_count += 1;
                            if !args.json_stdout {
                                println!("{short}  PRUNED  ({reason})  {subject}");
                            }
                            json_rows.push(serde_json::json!({
                                "commit": oid,
                                "subject": subject,
                                "status": "pruned",
                                "verified": serde_json::Value::Null,
                                "pruned": true,
                                "reason": reason,
                            }));
                        }
                        Err(rm_err) => {
                            failed_count += 1;
                            if !args.json_stdout {
                                println!("{short}  FAILED  (prune error: {rm_err})  {subject}");
                            }
                            json_rows.push(serde_json::json!({
                                "commit": oid,
                                "subject": subject,
                                "status": "failed",
                                "verified": false,
                                "pruned": false,
                                "error": rm_err.to_string(),
                            }));
                        }
                    }
                    continue;
                }
            }

            match verify_single_note_raw(
                backend,
                defaults,
                raw.as_slice(),
                &parsed,
                &args.allow_tool,
                timeout,
            ) {
                Ok(true) => {
                    ok_count += 1;
                    let m = &parsed.metadata;
                    if !args.json_stdout {
                        println!(
                            "{short}  OK      {:>7} -> {:<7} ({:>5.1}%)  {subject}",
                            m.baseline_cost,
                            m.total_cost,
                            m.ratio() * 100.0
                        );
                    }
                    json_rows.push(serde_json::json!({
                        "commit": oid,
                        "subject": subject,
                        "status": "ok",
                        "verified": true,
                        "pruned": false,
                        "baseline_cost": m.baseline_cost,
                        "total_cost": m.total_cost,
                        "ratio": m.ratio(),
                    }));
                }
                Ok(false) => {
                    let m = &parsed.metadata;
                    let reason = format!("did not reproduce tip tree {}", m.tip_tree);
                    if args.prune {
                        match backend.remove_note(notes_ref, oid) {
                            Ok(_) => {
                                pruned_count += 1;
                                if !args.json_stdout {
                                    println!("{short}  PRUNED  (tree mismatch)  {subject}");
                                }
                                json_rows.push(serde_json::json!({
                                    "commit": oid,
                                    "subject": subject,
                                    "status": "pruned",
                                    "verified": false,
                                    "pruned": true,
                                    "reason": reason,
                                }));
                            }
                            Err(rm_err) => {
                                failed_count += 1;
                                if !args.json_stdout {
                                    println!("{short}  FAILED  (prune error: {rm_err})  {subject}");
                                }
                                json_rows.push(serde_json::json!({
                                    "commit": oid,
                                    "subject": subject,
                                    "status": "failed",
                                    "verified": false,
                                    "pruned": false,
                                    "error": rm_err.to_string(),
                                }));
                            }
                        }
                    } else {
                        failed_count += 1;
                        if !args.json_stdout {
                            println!(
                                "{short}  FAILED  {:>7} -> {:<7} ({:>5.1}%)  {subject} (tree mismatch)",
                                m.baseline_cost,
                                m.total_cost,
                                m.ratio() * 100.0
                            );
                        }
                        json_rows.push(serde_json::json!({
                            "commit": oid,
                            "subject": subject,
                            "status": "failed",
                            "verified": false,
                            "pruned": false,
                            "error": reason,
                        }));
                    }
                }
                Err(e) => {
                    if args.prune {
                        match backend.remove_note(notes_ref, oid) {
                            Ok(_) => {
                                pruned_count += 1;
                                if !args.json_stdout {
                                    println!("{short}  PRUNED  ({e})  {subject}");
                                }
                                json_rows.push(serde_json::json!({
                                    "commit": oid,
                                    "subject": subject,
                                    "status": "pruned",
                                    "verified": false,
                                    "pruned": true,
                                    "reason": e,
                                }));
                            }
                            Err(rm_err) => {
                                failed_count += 1;
                                if !args.json_stdout {
                                    println!("{short}  FAILED  (prune error: {rm_err})  {subject}");
                                }
                                json_rows.push(serde_json::json!({
                                    "commit": oid,
                                    "subject": subject,
                                    "status": "failed",
                                    "verified": false,
                                    "pruned": false,
                                    "error": rm_err.to_string(),
                                }));
                            }
                        }
                    } else {
                        failed_count += 1;
                        if !args.json_stdout {
                            println!("{short}  FAILED  ({e})  {subject}");
                        }
                        json_rows.push(serde_json::json!({
                            "commit": oid,
                            "subject": subject,
                            "status": "failed",
                            "verified": false,
                            "pruned": false,
                            "error": e,
                        }));
                    }
                }
            }
        }

        if args.json_stdout {
            let _ = writeln!(
                std::io::stdout(),
                "{}",
                serde_json::to_string_pretty(&json_rows).unwrap()
            );
        } else if !args.quiet {
            if args.prune {
                eprintln!(
                    "[git-mcs] Pruned {} commit(s): {} kept, {} pruned, {} failed, {} without MCS note",
                    commits.len(),
                    ok_count,
                    pruned_count,
                    failed_count,
                    missing_count
                );
            } else {
                eprintln!(
                    "[git-mcs] Verified {} commit(s): {} ok, {} failed, {} without MCS note",
                    commits.len(),
                    ok_count,
                    failed_count,
                    missing_count
                );
            }
        }

        return if failed_count > 0 {
            EXIT_INVARIANT_VIOLATION
        } else {
            EXIT_OK
        };
    }

    // Single-commit verify / prune mode
    let oid = match resolve_single_commit(backend, args.rev.as_deref()) {
        Ok(o) => o,
        Err(code) => return code,
    };
    let short = &oid[..10.min(oid.len())];

    if args.prune {
        let raw = match backend.read_note(notes_ref, &oid) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                if args.json_stdout {
                    let payload = serde_json::json!({
                        "commit": oid,
                        "status": "missing",
                        "pruned": false,
                    });
                    let _ = writeln!(
                        std::io::stdout(),
                        "{}",
                        serde_json::to_string_pretty(&payload).unwrap()
                    );
                } else {
                    println!("NONE: no MCS note found for {short} in {notes_ref}");
                }
                return EXIT_OK;
            }
            Err(e) => {
                eprintln!("error: {e}");
                return EXIT_PRECONDITION;
            }
        };

        let prune_reason: Option<String> = match McsScript::parse(raw.as_slice()) {
            Err(e) => Some(format!("malformed note: {e}")),
            Ok(parsed) => {
                let savings_res =
                    note_baseline_bytes(backend, &parsed).and_then(|baseline_bytes| {
                        evaluate_mcs_savings(
                            &parsed.body,
                            baseline_bytes,
                            parsed.residual_byte_len(),
                            min_savings_bytes,
                            min_compression_percent,
                        )
                    });
                match savings_res {
                    Err(reason) => Some(reason),
                    Ok(_) => match verify_single_note_raw(
                        backend,
                        defaults,
                        raw.as_slice(),
                        &parsed,
                        &args.allow_tool,
                        timeout,
                    ) {
                        Ok(true) => None,
                        Ok(false) => Some(format!(
                            "did not reproduce tip tree {}",
                            parsed.metadata.tip_tree
                        )),
                        Err(e) => Some(e),
                    },
                }
            }
        };

        if let Some(reason) = prune_reason {
            if let Err(e) = backend.remove_note(notes_ref, &oid) {
                eprintln!("error: failed to prune MCS note for {short}: {e}");
                return EXIT_PRECONDITION;
            }
            if args.json_stdout {
                let payload = serde_json::json!({
                    "commit": oid,
                    "status": "pruned",
                    "pruned": true,
                    "reason": reason,
                });
                let _ = writeln!(
                    std::io::stdout(),
                    "{}",
                    serde_json::to_string_pretty(&payload).unwrap()
                );
            } else {
                println!("PRUNED: removed MCS note for {short} ({reason})");
            }
            return EXIT_OK;
        }

        if args.json_stdout {
            let payload = serde_json::json!({
                "commit": oid,
                "status": "ok",
                "verified": true,
                "pruned": false,
            });
            let _ = writeln!(
                std::io::stdout(),
                "{}",
                serde_json::to_string_pretty(&payload).unwrap()
            );
        } else {
            println!("OK: kept verified MCS note for {short}");
        }
        return EXIT_OK;
    }

    let (raw, parsed) = match load_parsed_note(backend, notes_ref, &oid) {
        Ok(pair) => pair,
        Err(code) => return code,
    };

    let ok = match verify_single_note_raw(
        backend,
        defaults,
        raw.as_slice(),
        &parsed,
        &args.allow_tool,
        timeout,
    ) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            return EXIT_INVARIANT_VIOLATION;
        }
    };

    if args.json_stdout {
        let payload = serde_json::json!({
            "commit": oid,
            "base": parsed.metadata.base,
            "tip_tree": parsed.metadata.tip_tree,
            "verified": ok,
        });
        let _ = writeln!(
            std::io::stdout(),
            "{}",
            serde_json::to_string_pretty(&payload).unwrap()
        );
    } else if ok {
        println!(
            "OK: MCS note for {short} verified exact tree {}",
            &parsed.metadata.tip_tree[..10.min(parsed.metadata.tip_tree.len())]
        );
    } else {
        eprintln!(
            "FAILED: MCS note for {short} did not reproduce tree {}",
            parsed.metadata.tip_tree
        );
    }

    if ok {
        EXIT_OK
    } else {
        EXIT_INVARIANT_VIOLATION
    }
}

fn cmd_apply(
    backend: &GitCliBackend,
    defaults: &crate::config::McsDefaults,
    notes_ref: &str,
    args: McsApplyArgs,
) -> i32 {
    let oid = match resolve_single_commit(backend, args.rev.as_deref()) {
        Ok(o) => o,
        Err(code) => return code,
    };
    let (raw, parsed) = match load_parsed_note(backend, notes_ref, &oid) {
        Ok(pair) => pair,
        Err(code) => return code,
    };

    let payload: Vec<u8> = if args.body_only {
        let mut buf = Vec::new();
        buf.extend_from_slice(parsed.metadata.shell.shebang().as_bytes());
        buf.push(b'\n');
        buf.extend_from_slice(parsed.metadata.shell.preamble().as_bytes());
        buf.push(b'\n');
        buf.extend_from_slice(parsed.body.as_bytes());
        if !parsed.body.ends_with('\n') {
            buf.push(b'\n');
        }
        buf
    } else {
        raw.0
    };

    if args.dry_run {
        let _ = std::io::stdout().write_all(&payload);
        return EXIT_OK;
    }

    if !args.allow_dirty {
        let status = Command::new("git")
            .current_dir(backend.root())
            .args(["status", "--porcelain"])
            .env("GIT_TERMINAL_PROMPT", "0")
            .output();
        if let Ok(out) = status {
            if !out.stdout.is_empty() {
                eprintln!(
                    "error: working tree has uncommitted changes (pass --allow-dirty to apply anyway)"
                );
                return EXIT_PRECONDITION;
            }
        }
    }

    let mut extra_tools = defaults.allow_tools.clone();
    for t in parsed.metadata.tools.iter().chain(args.allow_tool.iter()) {
        if !DEFAULT_ALLOWED_TOOLS.contains(&t.as_str()) && !extra_tools.contains(t) {
            extra_tools.push(t.clone());
        }
    }
    if !args.body_only {
        for req_tool in ["git", "rm", "cat", "mkdir"] {
            if !extra_tools.iter().any(|t| t == req_tool) {
                extra_tools.push(req_tool.to_owned());
            }
        }
    }

    let sandbox = match ToolSandbox::new(DEFAULT_ALLOWED_TOOLS, &extra_tools) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return EXIT_PRECONDITION;
        }
    };

    let Some(shell_bin) = sandbox.resolve_tool(parsed.metadata.shell.as_str()) else {
        eprintln!(
            "error: shell `{}` is not available in sandbox PATH",
            parsed.metadata.shell.as_str()
        );
        return EXIT_PRECONDITION;
    };
    let mut child = match Command::new(shell_bin)
        .arg("-s")
        .current_dir(backend.root())
        .env("PATH", sandbox.bin_path())
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("TZ", "UTC")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: failed to execute MCS script: {e}");
            return EXIT_PRECONDITION;
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&payload);
    }

    match child.wait() {
        Ok(st) if st.success() => EXIT_OK,
        Ok(st) => {
            eprintln!(
                "error: MCS script exited with code {}",
                st.code().unwrap_or(-1)
            );
            EXIT_INVARIANT_VIOLATION
        }
        Err(e) => {
            eprintln!("error: failed waiting for MCS script: {e}");
            EXIT_PRECONDITION
        }
    }
}

fn cmd_list(backend: &GitCliBackend, notes_ref: &str, args: McsListArgs) -> i32 {
    let entries = match backend.list_notes(notes_ref) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("error: {e}");
            return EXIT_PRECONDITION;
        }
    };

    let mut rows = Vec::new();
    for entry in entries {
        let subject = backend
            .commit_subject(&entry.target_oid)
            .unwrap_or_default();
        let meta = backend
            .read_note(notes_ref, &entry.target_oid)
            .ok()
            .flatten()
            .and_then(|raw| McsScript::parse(raw.as_slice()).ok())
            .map(|s| s.metadata);
        rows.push((entry.target_oid, subject, meta));
    }

    if args.json_stdout {
        let json_rows: Vec<serde_json::Value> = rows
            .iter()
            .map(|(oid, subject, meta)| {
                serde_json::json!({
                    "commit": oid,
                    "subject": subject,
                    "metadata": meta,
                })
            })
            .collect();
        let _ = writeln!(
            std::io::stdout(),
            "{}",
            serde_json::to_string_pretty(&json_rows).unwrap()
        );
    } else {
        for (oid, subject, meta) in rows {
            let short = &oid[..10.min(oid.len())];
            if let Some(m) = meta {
                println!(
                    "{short}  {:>7} -> {:<7} ({:>5.1}%)  {subject}",
                    m.baseline_cost,
                    m.total_cost,
                    m.ratio() * 100.0
                );
            } else {
                println!("{short}  (unparseable note)          {subject}");
            }
        }
    }

    EXIT_OK
}

fn resolve_commit_list_no_replace(
    backend: &GitCliBackend,
    target: Option<&str>,
    max_count: Option<CommitCount>,
    all: bool,
    pathspecs: &[String],
) -> std::result::Result<Vec<String>, i32> {
    let mut cmd_args: Vec<String> = vec!["--no-replace-objects".to_owned(), "rev-list".to_owned()];
    if let Some(CommitCount::Count(n)) = max_count {
        cmd_args.push(format!("--max-count={n}"));
    }
    if all {
        cmd_args.push("--branches".to_owned());
        cmd_args.push("HEAD".to_owned());
    } else {
        cmd_args.push(target.unwrap_or("HEAD").to_owned());
    }
    if !pathspecs.is_empty() {
        cmd_args.push("--".to_owned());
        cmd_args.extend(pathspecs.iter().cloned());
    }

    let out = Command::new("git")
        .current_dir(backend.root())
        .args(&cmd_args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output();

    match out {
        Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect()),
        Ok(o) => {
            eprintln!(
                "error: failed to resolve commits (`git {}`): {}",
                cmd_args.join(" "),
                String::from_utf8_lossy(&o.stderr).trim()
            );
            Err(EXIT_USAGE_OR_CONFIG)
        }
        Err(e) => {
            eprintln!("error: failed to invoke git: {e}");
            Err(EXIT_PRECONDITION)
        }
    }
}

struct OrigCommitMeta {
    tree: String,
    parents: Vec<String>,
    author_name: String,
    author_email: String,
    author_date: String,
    committer_name: String,
    committer_email: String,
    committer_date: String,
    subject: String,
    body: String,
}

fn read_original_commit_meta(
    backend: &GitCliBackend,
    oid: &str,
) -> std::result::Result<OrigCommitMeta, String> {
    let out = Command::new("git")
        .current_dir(backend.root())
        .args([
            "--no-replace-objects",
            "show",
            "-s",
            "--format=%T%x00%P%x00%an%x00%ae%x00%aI%x00%cn%x00%ce%x00%cI%x00%s%x00%b",
            oid,
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("failed to run git show: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let parts: Vec<&str> = text.split('\0').collect();
    if parts.len() < 10 {
        return Err(format!("unexpected commit metadata format for {oid}"));
    }
    Ok(OrigCommitMeta {
        tree: parts[0].trim().to_owned(),
        parents: parts[1]
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        author_name: parts[2].to_owned(),
        author_email: parts[3].to_owned(),
        author_date: parts[4].to_owned(),
        committer_name: parts[5].to_owned(),
        committer_email: parts[6].to_owned(),
        committer_date: parts[7].to_owned(),
        subject: parts[8].trim_end_matches('\n').to_owned(),
        body: parts[9].trim().to_owned(),
    })
}

fn create_commit_tree(
    backend: &GitCliBackend,
    tree_oid: &str,
    parents: &[String],
    meta: &OrigCommitMeta,
    message: &str,
) -> std::result::Result<String, String> {
    let mut cmd_args = vec![
        "--no-replace-objects".to_owned(),
        "commit-tree".to_owned(),
        tree_oid.to_owned(),
    ];
    for p in parents {
        cmd_args.push("-p".to_owned());
        cmd_args.push(p.clone());
    }
    cmd_args.push("-F".to_owned());
    cmd_args.push("-".to_owned());

    let mut child = Command::new("git")
        .current_dir(backend.root())
        .args(&cmd_args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", &meta.author_name)
        .env("GIT_AUTHOR_EMAIL", &meta.author_email)
        .env("GIT_AUTHOR_DATE", &meta.author_date)
        .env("GIT_COMMITTER_NAME", &meta.committer_name)
        .env("GIT_COMMITTER_EMAIL", &meta.committer_email)
        .env("GIT_COMMITTER_DATE", &meta.committer_date)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn git commit-tree: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(message.as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for git commit-tree: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn has_replace_ref(backend: &GitCliBackend, oid: &str) -> bool {
    Command::new("git")
        .current_dir(backend.root())
        .args([
            "--no-replace-objects",
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/replace/{oid}"),
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn install_replace_ref(
    backend: &GitCliBackend,
    original_oid: &str,
    replacement_oid: &str,
    force: bool,
) -> std::result::Result<(), String> {
    let mut args = vec!["replace"];
    if force {
        args.push("-f");
    }
    args.push(original_oid);
    args.push(replacement_oid);
    let out = Command::new("git")
        .current_dir(backend.root())
        .args(&args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("failed to run git replace: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    Ok(())
}

fn cmd_split(
    backend: &GitCliBackend,
    defaults: &crate::config::McsDefaults,
    notes_ref: &str,
    args: McsSplitArgs,
) -> i32 {
    let batch_mode = args.max_count.is_some() || args.all;
    let commits = if batch_mode {
        match resolve_commit_list_no_replace(
            backend,
            args.rev.as_deref(),
            args.max_count,
            args.all,
            &args.pathspecs,
        ) {
            Ok(c) => c,
            Err(code) => return code,
        }
    } else {
        let spec = args.rev.as_deref().unwrap_or("HEAD");
        let out = Command::new("git")
            .current_dir(backend.root())
            .args([
                "--no-replace-objects",
                "rev-parse",
                "--verify",
                &format!("{spec}^{{commit}}"),
            ])
            .env("GIT_TERMINAL_PROMPT", "0")
            .output();
        match out {
            Ok(o) if o.status.success() => {
                vec![String::from_utf8_lossy(&o.stdout).trim().to_owned()]
            }
            Ok(o) => {
                eprintln!(
                    "error: invalid revision `{spec}`: {}",
                    String::from_utf8_lossy(&o.stderr).trim()
                );
                return EXIT_USAGE_OR_CONFIG;
            }
            Err(e) => {
                eprintln!("error: failed to invoke git: {e}");
                return EXIT_PRECONDITION;
            }
        }
    };

    let timeout = args.timeout.unwrap_or(defaults.timeout_secs);
    let mut split_count = 0usize;
    let mut skipped_count = 0usize;
    let mut missing_count = 0usize;
    let mut failed_count = 0usize;
    let mut json_rows = Vec::with_capacity(commits.len());

    for oid in &commits {
        let short = &oid[..10.min(oid.len())];
        let orig_meta = match read_original_commit_meta(backend, oid) {
            Ok(m) => m,
            Err(e) => {
                failed_count += 1;
                eprintln!("error: {short}: {e}");
                json_rows.push(serde_json::json!({
                    "commit": oid,
                    "status": "error",
                    "error": e,
                }));
                continue;
            }
        };

        if !args.force && has_replace_ref(backend, oid) {
            skipped_count += 1;
            if !args.json_stdout {
                println!(
                    "{short}  SKIPPED  (replace ref already exists; pass --force)  {}",
                    orig_meta.subject
                );
            }
            json_rows.push(serde_json::json!({
                "commit": oid,
                "subject": orig_meta.subject,
                "status": "skipped",
                "reason": "replace ref already exists",
            }));
            continue;
        }

        let raw = match backend.read_note(notes_ref, oid) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                missing_count += 1;
                if !batch_mode {
                    eprintln!("error: no MCS note found for {short} in {notes_ref}");
                    return EXIT_PRECONDITION;
                }
                if !args.json_stdout {
                    println!(
                        "{short}  NONE                                         {}",
                        orig_meta.subject
                    );
                }
                json_rows.push(serde_json::json!({
                    "commit": oid,
                    "subject": orig_meta.subject,
                    "status": "missing",
                }));
                continue;
            }
            Err(e) => {
                failed_count += 1;
                eprintln!("error: {short}: {e}");
                json_rows.push(serde_json::json!({
                    "commit": oid,
                    "subject": orig_meta.subject,
                    "status": "error",
                    "error": e.to_string(),
                }));
                continue;
            }
        };

        let parsed = match McsScript::parse(raw.as_slice()) {
            Ok(s) => s,
            Err(e) => {
                failed_count += 1;
                eprintln!("error: {short}: malformed MCS note: {e}");
                json_rows.push(serde_json::json!({
                    "commit": oid,
                    "subject": orig_meta.subject,
                    "status": "error",
                    "error": format!("malformed MCS note: {e}"),
                }));
                continue;
            }
        };

        if parsed.body.trim().is_empty() {
            skipped_count += 1;
            if !args.json_stdout {
                println!(
                    "{short}  SKIPPED  (empty MCS body)                    {}",
                    orig_meta.subject
                );
            }
            json_rows.push(serde_json::json!({
                "commit": oid,
                "subject": orig_meta.subject,
                "status": "skipped",
                "reason": "empty MCS body",
            }));
            continue;
        }

        if orig_meta.tree != parsed.metadata.tip_tree {
            failed_count += 1;
            let msg = format!(
                "commit tree {} does not match MCS tip-tree {}",
                orig_meta.tree, parsed.metadata.tip_tree
            );
            eprintln!("error: {short}: {msg}");
            json_rows.push(serde_json::json!({
                "commit": oid,
                "subject": orig_meta.subject,
                "status": "error",
                "error": msg,
            }));
            continue;
        }

        let mut extra_tools = defaults.allow_tools.clone();
        for t in parsed.metadata.tools.iter().chain(args.allow_tool.iter()) {
            if !DEFAULT_ALLOWED_TOOLS.contains(&t.as_str()) && !extra_tools.contains(t) {
                extra_tools.push(t.clone());
            }
        }
        let sandbox = match ToolSandbox::new(DEFAULT_ALLOWED_TOOLS, &extra_tools) {
            Ok(s) => s,
            Err(e) => {
                failed_count += 1;
                eprintln!("error: {short}: {e}");
                json_rows.push(serde_json::json!({
                    "commit": oid,
                    "subject": orig_meta.subject,
                    "status": "error",
                    "error": e.to_string(),
                }));
                continue;
            }
        };
        let evaluator = match McsWorktreeEvaluator::open(backend.root(), &parsed.metadata.base) {
            Ok(ev) => ev,
            Err(e) => {
                failed_count += 1;
                eprintln!("error: {short}: {e}");
                json_rows.push(serde_json::json!({
                    "commit": oid,
                    "subject": orig_meta.subject,
                    "status": "error",
                    "error": e.to_string(),
                }));
                continue;
            }
        };

        let eval = match evaluator.evaluate_body(
            parsed.metadata.shell,
            &parsed.body,
            &parsed.metadata.tip_tree,
            &sandbox,
            timeout,
        ) {
            Ok(r) => r,
            Err(e) => {
                failed_count += 1;
                eprintln!("error: {short}: {e}");
                json_rows.push(serde_json::json!({
                    "commit": oid,
                    "subject": orig_meta.subject,
                    "status": "error",
                    "error": e.to_string(),
                }));
                continue;
            }
        };

        let Some(mid_tree) = eval
            .mid_tree
            .filter(|_| eval.success && eval.roundtrip_verified)
        else {
            failed_count += 1;
            let detail = eval
                .verify_error
                .unwrap_or_else(|| format!("MCS body failed: {}", eval.stderr_tail));
            eprintln!("error: {short}: {detail}");
            json_rows.push(serde_json::json!({
                "commit": oid,
                "subject": orig_meta.subject,
                "status": "error",
                "error": detail,
            }));
            continue;
        };

        if mid_tree == orig_meta.tree {
            skipped_count += 1;
            if !args.json_stdout {
                println!(
                    "{short}  SKIPPED  (zero residual; nothing to split)    {}",
                    orig_meta.subject
                );
            }
            json_rows.push(serde_json::json!({
                "commit": oid,
                "subject": orig_meta.subject,
                "status": "skipped",
                "reason": "zero residual; body already reproduces tip tree",
            }));
            continue;
        }
        if mid_tree == parsed.metadata.base_tree {
            skipped_count += 1;
            if !args.json_stdout {
                println!(
                    "{short}  SKIPPED  (MCS body produced no tree change)   {}",
                    orig_meta.subject
                );
            }
            json_rows.push(serde_json::json!({
                "commit": oid,
                "subject": orig_meta.subject,
                "status": "skipped",
                "reason": "MCS body produced no tree change",
            }));
            continue;
        }

        if args.dry_run {
            split_count += 1;
            if !args.json_stdout {
                println!(
                    "{short}  DRY-RUN  mid-tree={} -> tip-tree={}  {}",
                    &mid_tree[..10.min(mid_tree.len())],
                    &orig_meta.tree[..10.min(orig_meta.tree.len())],
                    orig_meta.subject
                );
            }
            json_rows.push(serde_json::json!({
                "commit": oid,
                "subject": orig_meta.subject,
                "status": "dry_run",
                "mid_tree": mid_tree,
                "tip_tree": orig_meta.tree,
            }));
            continue;
        }

        let mut body_msg = format!("{} [mcs:body]\n", orig_meta.subject);
        if !orig_meta.body.is_empty() {
            body_msg.push('\n');
            body_msg.push_str(&orig_meta.body);
            body_msg.push('\n');
        }
        body_msg.push_str(&format!(
            "\nMCS-Split: body\nMCS-Original-Commit: {oid}\nMCS-Body:\n"
        ));
        for line in parsed.body.lines() {
            body_msg.push_str("  ");
            body_msg.push_str(line);
            body_msg.push('\n');
        }

        let body_commit_oid = match create_commit_tree(
            backend,
            &mid_tree,
            &orig_meta.parents,
            &orig_meta,
            &body_msg,
        ) {
            Ok(id) => id,
            Err(e) => {
                failed_count += 1;
                eprintln!("error: {short}: failed creating mcs:body commit: {e}");
                json_rows.push(serde_json::json!({
                    "commit": oid,
                    "subject": orig_meta.subject,
                    "status": "error",
                    "error": e,
                }));
                continue;
            }
        };

        let mut residual_msg = format!("{} [mcs:residual]\n", orig_meta.subject);
        if !orig_meta.body.is_empty() {
            residual_msg.push('\n');
            residual_msg.push_str(&orig_meta.body);
            residual_msg.push('\n');
        }
        residual_msg.push_str(&format!(
            "\nMCS-Split: residual\nMCS-Original-Commit: {oid}\nMCS-Body-Commit: {body_commit_oid}\n"
        ));

        let residual_commit_oid = match create_commit_tree(
            backend,
            &orig_meta.tree,
            std::slice::from_ref(&body_commit_oid),
            &orig_meta,
            &residual_msg,
        ) {
            Ok(id) => id,
            Err(e) => {
                failed_count += 1;
                eprintln!("error: {short}: failed creating mcs:residual commit: {e}");
                json_rows.push(serde_json::json!({
                    "commit": oid,
                    "subject": orig_meta.subject,
                    "status": "error",
                    "error": e,
                }));
                continue;
            }
        };

        if let Err(e) = install_replace_ref(backend, oid, &residual_commit_oid, args.force) {
            failed_count += 1;
            eprintln!("error: {short}: failed installing git replace ref: {e}");
            json_rows.push(serde_json::json!({
                "commit": oid,
                "subject": orig_meta.subject,
                "status": "error",
                "error": e,
            }));
            continue;
        }

        split_count += 1;
        if !args.json_stdout {
            println!(
                "{short}  SPLIT    body={} -> residual={}  {}",
                &body_commit_oid[..10.min(body_commit_oid.len())],
                &residual_commit_oid[..10.min(residual_commit_oid.len())],
                orig_meta.subject
            );
        }
        json_rows.push(serde_json::json!({
            "commit": oid,
            "subject": orig_meta.subject,
            "status": "split",
            "replace_ref": format!("refs/replace/{oid}"),
            "body_commit": body_commit_oid,
            "residual_commit": residual_commit_oid,
            "mid_tree": mid_tree,
            "tip_tree": orig_meta.tree,
        }));
    }

    if args.json_stdout {
        let payload = if batch_mode {
            serde_json::Value::Array(json_rows)
        } else {
            json_rows
                .into_iter()
                .next()
                .unwrap_or(serde_json::Value::Null)
        };
        let _ = writeln!(
            std::io::stdout(),
            "{}",
            serde_json::to_string_pretty(&payload).unwrap()
        );
    } else if !args.quiet && batch_mode {
        eprintln!(
            "[git-mcs] Split {} commit(s): {} split, {} skipped, {} without MCS note, {} error(s)",
            commits.len(),
            split_count,
            skipped_count,
            missing_count,
            failed_count
        );
    }

    if failed_count > 0 {
        EXIT_INVARIANT_VIOLATION
    } else {
        EXIT_OK
    }
}

fn cmd_rm(backend: &GitCliBackend, notes_ref: &str, args: McsRmArgs) -> i32 {
    let oid = match resolve_single_commit(backend, args.rev.as_deref()) {
        Ok(o) => o,
        Err(code) => return code,
    };
    match backend.remove_note(notes_ref, &oid) {
        Ok(true) => {
            println!(
                "Removed MCS note from {} ({notes_ref})",
                &oid[..10.min(oid.len())]
            );
            EXIT_OK
        }
        Ok(false) => {
            eprintln!(
                "error: no MCS note found for {} in {notes_ref}",
                &oid[..10.min(oid.len())]
            );
            EXIT_PRECONDITION
        }
        Err(e) => {
            eprintln!("error: {e}");
            EXIT_PRECONDITION
        }
    }
}

fn write_executable_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct McsDeriveOptions {
    pub shell: McsShell,
    pub metric: McsMetric,
    pub max_iterations: usize,
    pub max_stalls: usize,
    pub min_improvement: usize,
    pub timeout_secs: u64,
    pub allow_tools: Vec<String>,
    pub use_default_tools: bool,
    pub model_name: Option<String>,
    pub notes_ref: Option<String>,
    pub check_determinism: bool,
    pub quiet: bool,
}

impl Default for McsDeriveOptions {
    fn default() -> Self {
        Self {
            shell: McsShell::Bash,
            metric: McsMetric::Bytes,
            max_iterations: 8,
            max_stalls: 3,
            min_improvement: 1,
            timeout_secs: 30,
            allow_tools: Vec::new(),
            use_default_tools: true,
            model_name: None,
            notes_ref: None,
            check_determinism: false,
            quiet: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct McsDeriveOutput {
    pub script: McsScript,
    pub report: McsRunReport,
    pub lessons: Vec<LessonEntry>,
    pub baseline_bytes: usize,
}

/// Runs the iterative MCS derivation and verification loop between `base` and `tip`.
///
/// When `model` is `None` (`--no-llm`), produces a verified baseline MCS (empty body + exact
/// binary-safe residual heredoc). When `model` is `Some`, iteratively asks the LLM to `replace`
/// or `append` to the script body, accepting only candidates that pass linting, syntax checks,
/// sandboxed execution, exact residual round-trip verification, and strict MDL improvement.
pub async fn derive_mcs(
    backend: &GitCliBackend,
    base: &str,
    tip: &str,
    pathspecs: &[String],
    model: Option<&dyn SemanticModel>,
    opts: &McsDeriveOptions,
) -> Result<McsDeriveOutput> {
    let base_tree = backend.resolve_tree_oid(base)?;
    let tip_tree = backend.resolve_tree_oid(tip)?;

    let baseline_opt = backend.diff_trees_optimized(&base_tree, &tip_tree, pathspecs)?;
    let baseline_bytes = format_deleted_files_script(&baseline_opt.deleted_files)
        .len()
        .saturating_add(format_replaced_files_script(&baseline_opt.replaced_files).len())
        .saturating_add(baseline_opt.patch.len());
    let baseline_score = score_mdl_full(
        "",
        &baseline_opt.deleted_files,
        &baseline_opt.replaced_files,
        baseline_opt.patch.as_slice(),
        opts.metric,
    );

    let default_tools: &[&str] = if opts.use_default_tools {
        DEFAULT_ALLOWED_TOOLS
    } else {
        &[]
    };
    let sandbox = ToolSandbox::new(default_tools, &opts.allow_tools)?;
    let evaluator = McsWorktreeEvaluator::open(backend.root(), base)?;

    let mut best_body = String::new();
    let mut best_deleted_files = baseline_opt.deleted_files;
    let mut best_replaced_files = baseline_opt.replaced_files;
    let mut best_residual = baseline_opt.patch;
    let mut best_score = baseline_score;
    let mut lessons: Vec<LessonEntry> = Vec::new();
    let mut iterations: Vec<McsIterationRecord> = Vec::new();
    let mut stalls: usize = 0;

    if let Some(llm) = model {
        for iter in 1..=opts.max_iterations {
            if (best_residual.is_empty()
                && best_deleted_files.is_empty()
                && best_replaced_files.is_empty())
                || stalls >= opts.max_stalls
            {
                break;
            }

            let (residual_stat, pattern_hints) =
                summarize_residual_patterns(best_residual.as_slice());
            let prompt_ctx = McsPromptContext {
                iteration: iter,
                max_iterations: opts.max_iterations,
                shell: opts.shell,
                metric: opts.metric,
                available_tools: sandbox.available_tools(),
                sed_flavor_hint: sandbox.sed_flavor().as_hint(),
                baseline_cost: baseline_score.total_cost,
                current_score: best_score,
                current_body: &best_body,
                residual_bytes: best_residual.as_slice(),
                residual_stat: if residual_stat.is_empty() {
                    None
                } else {
                    Some(residual_stat.as_str())
                },
                pattern_hints: &pattern_hints,
                lessons: &lessons,
            };
            let req = build_mcs_iteration_prompt(&prompt_ctx);

            let proposal: McsProposal = match generate_typed(llm, req).await {
                Ok(p) => p,
                Err(err) if err.is_fatal_config_or_auth() => {
                    return Err(err.into());
                }
                Err(err) => {
                    let msg = format!("LLM response error: {err}");
                    lessons.push(LessonEntry {
                        iteration: iter,
                        mode: McsActionMode::Replace,
                        hypothesis: "invalid LLM response".to_owned(),
                        outcome: LessonOutcome::RejectedLint {
                            reason: msg.clone(),
                        },
                    });
                    iterations.push(McsIterationRecord {
                        iteration: iter,
                        mode: McsActionMode::Replace,
                        hypothesis: "invalid LLM response".to_owned(),
                        accepted: false,
                        body_cost: None,
                        residual_cost: None,
                        total_cost: None,
                        detail: msg,
                    });
                    stalls += 1;
                    continue;
                }
            };

            if proposal.mode == McsActionMode::Done {
                iterations.push(McsIterationRecord {
                    iteration: iter,
                    mode: McsActionMode::Done,
                    hypothesis: proposal.hypothesis.clone(),
                    accepted: true,
                    body_cost: Some(best_score.body_cost),
                    residual_cost: Some(best_score.residual_cost),
                    total_cost: Some(best_score.total_cost),
                    detail: "model signalled done".to_owned(),
                });
                break;
            }

            let candidate_body = apply_proposal_body(&best_body, &proposal).unwrap_or_default();

            // 1. Static lint + shell syntax check
            if let Err(reason) = lint_script(&candidate_body, sandbox.available_tools())
                .and_then(|()| evaluator.syntax_check(opts.shell, &candidate_body, &sandbox))
            {
                lessons.push(LessonEntry {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis.clone(),
                    outcome: LessonOutcome::RejectedLint {
                        reason: reason.clone(),
                    },
                });
                iterations.push(McsIterationRecord {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis,
                    accepted: false,
                    body_cost: None,
                    residual_cost: None,
                    total_cost: None,
                    detail: format!("lint/syntax failed: {reason}"),
                });
                stalls += 1;
                continue;
            }

            // 2. Sandboxed execution & residual computation
            let eval = evaluator.evaluate_body(
                opts.shell,
                &candidate_body,
                &tip_tree,
                &sandbox,
                opts.timeout_secs,
            )?;

            if !eval.success {
                let stderr_tail = eval.stderr_tail.clone();
                lessons.push(LessonEntry {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis.clone(),
                    outcome: LessonOutcome::RejectedRuntime {
                        exit_code: eval.exit_code,
                        timed_out: eval.timed_out,
                        stderr_tail: stderr_tail.clone(),
                    },
                });
                iterations.push(McsIterationRecord {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis,
                    accepted: false,
                    body_cost: None,
                    residual_cost: None,
                    total_cost: None,
                    detail: format!(
                        "runtime failed (exit={:?}, timed_out={}): {}",
                        eval.exit_code,
                        eval.timed_out,
                        stderr_tail.lines().next().unwrap_or("")
                    ),
                });
                stalls += 1;
                continue;
            }

            if !eval.roundtrip_verified {
                let reason = eval
                    .verify_error
                    .unwrap_or_else(|| "round-trip verification failed".to_owned());
                lessons.push(LessonEntry {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis.clone(),
                    outcome: LessonOutcome::RejectedVerify {
                        reason: reason.clone(),
                    },
                });
                iterations.push(McsIterationRecord {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis,
                    accepted: false,
                    body_cost: None,
                    residual_cost: None,
                    total_cost: None,
                    detail: reason,
                });
                stalls += 1;
                continue;
            }

            // 3. MDL comparison
            let cand_score = score_mdl_full(
                &candidate_body,
                &eval.deleted_files,
                &eval.replaced_files,
                eval.residual.as_slice(),
                opts.metric,
            );
            if cand_score.is_strictly_better_than(&best_score, opts.min_improvement) {
                let prev_total = best_score.total_cost;
                let delta = cand_score.total_cost as isize - prev_total as isize;
                best_body = candidate_body;
                best_deleted_files = eval.deleted_files;
                best_replaced_files = eval.replaced_files;
                best_residual = eval.residual;
                best_score = cand_score;
                stalls = 0;

                lessons.push(LessonEntry {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis.clone(),
                    outcome: LessonOutcome::Accepted {
                        prev_total,
                        new_total: cand_score.total_cost,
                        body_cost: cand_score.body_cost,
                        residual_cost: cand_score.residual_cost,
                        delta,
                    },
                });
                iterations.push(McsIterationRecord {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis,
                    accepted: true,
                    body_cost: Some(cand_score.body_cost),
                    residual_cost: Some(cand_score.residual_cost),
                    total_cost: Some(cand_score.total_cost),
                    detail: format!(
                        "accepted ({prev_total} -> {}, delta {delta})",
                        cand_score.total_cost
                    ),
                });
            } else {
                let note = if eval.residual.as_slice() == best_residual.as_slice() {
                    "script had no effect on the residual".to_owned()
                } else if cand_score.residual_cost > best_score.residual_cost {
                    format!(
                        "residual grew from {} to {} (script over-matched or introduced unintended diffs)",
                        best_score.residual_cost, cand_score.residual_cost
                    )
                } else {
                    format!(
                        "body cost ({}) outweighed residual savings ({} -> {})",
                        cand_score.body_cost, best_score.residual_cost, cand_score.residual_cost
                    )
                };

                lessons.push(LessonEntry {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis.clone(),
                    outcome: LessonOutcome::RejectedNoImprovement {
                        best_total: best_score.total_cost,
                        candidate_total: cand_score.total_cost,
                        body_cost: cand_score.body_cost,
                        residual_cost: cand_score.residual_cost,
                        note: note.clone(),
                    },
                });
                iterations.push(McsIterationRecord {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis,
                    accepted: false,
                    body_cost: Some(cand_score.body_cost),
                    residual_cost: Some(cand_score.residual_cost),
                    total_cost: Some(cand_score.total_cost),
                    detail: format!("rejected: {note}"),
                });
                stalls += 1;
            }
        }
    }

    if opts.check_determinism && !best_body.is_empty() {
        let first = evaluator.evaluate_body(
            opts.shell,
            &best_body,
            &tip_tree,
            &sandbox,
            opts.timeout_secs,
        )?;
        let second = evaluator.evaluate_body(
            opts.shell,
            &best_body,
            &tip_tree,
            &sandbox,
            opts.timeout_secs,
        )?;
        if first.mid_tree != second.mid_tree {
            bail!(
                "non-deterministic MCS body detected: run 1 produced {:?}, run 2 produced {:?}",
                first.mid_tree,
                second.mid_tree
            );
        }
    }

    let script = McsScript {
        metadata: McsMetadata {
            version: MCS_FORMAT_VERSION,
            shell: opts.shell,
            base: base.to_owned(),
            tip: tip.to_owned(),
            base_tree: base_tree.clone(),
            tip_tree: tip_tree.clone(),
            metric: opts.metric,
            baseline_cost: baseline_score.total_cost,
            body_cost: best_score.body_cost,
            residual_cost: best_score.residual_cost,
            total_cost: best_score.total_cost,
            tools: referenced_tools(&best_body, sandbox.available_tools()),
            model: opts.model_name.clone(),
        },
        body: best_body,
        deleted_files: best_deleted_files,
        replaced_files: best_replaced_files,
        residual: best_residual,
    };

    let rendered = script.render();
    let verified = evaluator.verify_full_script(
        rendered.as_slice(),
        opts.shell,
        &tip_tree,
        &sandbox,
        opts.timeout_secs,
    )?;
    if !verified {
        bail!("final clean-room verification of rendered MCS script failed to match tip tree {tip_tree}");
    }

    let report = McsRunReport {
        base: base.to_owned(),
        tip: tip.to_owned(),
        base_tree,
        tip_tree,
        notes_ref: opts.notes_ref.clone(),
        metric: opts.metric,
        baseline_cost: baseline_score.total_cost,
        final_body_cost: best_score.body_cost,
        final_residual_cost: best_score.residual_cost,
        final_total_cost: best_score.total_cost,
        compression_ratio: best_score.ratio_against(baseline_score.total_cost),
        verified,
        iterations,
    };

    Ok(McsDeriveOutput {
        script,
        report,
        lessons,
        baseline_bytes,
    })
}

fn referenced_tools(body: &str, available_tools: &[String]) -> Vec<String> {
    if body.trim().is_empty() {
        return Vec::new();
    }
    let tokens: std::collections::BTreeSet<&str> = body
        .split(|c: char| c.is_whitespace() || matches!(c, '|' | ';' | '&' | '(' | ')' | '\'' | '"'))
        .filter(|t| !t.is_empty())
        .collect();
    available_tools
        .iter()
        .filter(|t| tokens.contains(t.as_str()))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use commit_untangle_git::tempdir::TempDir;
    use commit_untangle_llm::{MockModel, RecordingModel, ReplayModel};
    use serde_json::json;

    use super::*;

    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git invocation");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn setup_bulk_rename_repo() -> (TempDir, GitCliBackend, String, String) {
        let dir = TempDir::new("git-mcs-derive-test").unwrap();
        let root = dir.path();
        git(root, &["init", "-q"]);
        git(root, &["config", "user.name", "Test"]);
        git(root, &["config", "user.email", "test@example.com"]);

        fs::create_dir_all(root.join("src")).unwrap();
        let unchanged_tail = "// Unchanged module implementation details\n\
             pub fn helper_a() -> usize { 1 }\n\
             pub fn helper_b() -> usize { 2 }\n\
             pub fn helper_c() -> usize { 3 }\n\
             pub fn helper_d() -> usize { 4 }\n";
        for i in 1..=6 {
            fs::write(
                root.join(format!("src/mod{i}.rs")),
                format!(
                    "pub fn call_{i}(c: &LegacyClient) -> usize {{\n    c.send_legacy({i})\n}}\n{unchanged_tail}"
                ),
            )
            .unwrap();
        }
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "base"]);
        let base = git(root, &["rev-parse", "HEAD"]);

        for i in 1..=6 {
            let mut content = format!(
                "pub fn call_{i}(c: &HttpClient) -> usize {{\n    c.send_http({i})\n}}\n{unchanged_tail}"
            );
            if i == 1 {
                content.push_str("// manual note\n");
            }
            fs::write(root.join(format!("src/mod{i}.rs")), content).unwrap();
        }
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "rename client and method"]);
        let tip = git(root, &["rev-parse", "HEAD"]);

        let (backend, _) = GitCliBackend::discover(root).unwrap();
        (dir, backend, base, tip)
    }

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime")
            .block_on(fut)
    }

    #[test]
    fn iterative_replace_append_done_and_cassette_replay() {
        block_on(async {
            let (_dir, backend, base, tip) = setup_bulk_rename_repo();
            let cassette_dir = TempDir::new("git-mcs-cassette").unwrap();
            let cassette_path = cassette_dir.path().join("mcs.jsonl");

            let mock = MockModel::with_responses(vec![
                json!({
                    "mode": "replace",
                    "script": "find src -name '*.rs' -exec sh -c 'for f do sed \"s/LegacyClient/HttpClient/g\" \"$f\" > \"$f.tmp\" && mv \"$f.tmp\" \"$f\"; done' _ {} +",
                    "hypothesis": "rename LegacyClient to HttpClient across src/*.rs"
                }),
                json!({
                    "mode": "append",
                    "script": "find src -name '*.rs' -exec sh -c 'for f do sed \"s/send_legacy/send_http/g\" \"$f\" > \"$f.tmp\" && mv \"$f.tmp\" \"$f\"; done' _ {} +",
                    "hypothesis": "rename send_legacy to send_http across src/*.rs"
                }),
                json!({
                    "mode": "done",
                    "script": "",
                    "hypothesis": "only single manual comment remains in residual"
                }),
            ]);
            let recording = RecordingModel::new(mock, &cassette_path);

            let opts = McsDeriveOptions {
                max_iterations: 6,
                max_stalls: 3,
                check_determinism: true,
                ..Default::default()
            };

            let out = derive_mcs(&backend, &base, &tip, &[], Some(&recording), &opts)
                .await
                .expect("derive_mcs should succeed");

            assert!(out.report.verified);
            assert!(
                out.report.final_total_cost < out.report.baseline_cost,
                "expected MDL reduction: {} < {}",
                out.report.final_total_cost,
                out.report.baseline_cost
            );
            assert_eq!(out.report.iterations.len(), 3);
            assert!(out.report.iterations.iter().all(|it| it.accepted));
            assert!(out.script.body.contains("LegacyClient"));
            assert!(out.script.body.contains("send_legacy"));

            // Replay the exact same run offline from the recorded JSONL cassette
            let replay = ReplayModel::from_jsonl_file(&cassette_path).unwrap();
            let replayed = derive_mcs(&backend, &base, &tip, &[], Some(&replay), &opts)
                .await
                .expect("replay derive_mcs should succeed");
            assert_eq!(replayed.script, out.script);
            assert_eq!(
                replayed.report.final_total_cost,
                out.report.final_total_cost
            );
        });
    }

    #[test]
    fn recovers_from_runtime_error_and_mdl_regression_via_lessons_log() {
        block_on(async {
            let (_dir, backend, base, tip) = setup_bulk_rename_repo();

            let mock = MockModel::with_responses(vec![
                // Iter 1: runtime failure (non-zero exit)
                json!({
                    "mode": "replace",
                    "script": "false",
                    "hypothesis": "bad command that exits 1"
                }),
                // Iter 2: no-op script that increases total cost (body > 0, residual unchanged)
                json!({
                    "mode": "replace",
                    "script": "find src -name '*.rs' -exec sh -c 'for f do sed \"s/NO_SUCH_TOKEN/X/g\" \"$f\" > \"$f.tmp\" && mv \"$f.tmp\" \"$f\"; done' _ {} +",
                    "hypothesis": "wrong token pattern"
                }),
                // Iter 3: real fix that reduces MDL dramatically
                json!({
                    "mode": "replace",
                    "script": "find src -name '*.rs' -exec sh -c 'for f do sed -e \"s/LegacyClient/HttpClient/g\" -e \"s/send_legacy/send_http/g\" \"$f\" > \"$f.tmp\" && mv \"$f.tmp\" \"$f\"; done' _ {} +",
                    "hypothesis": "rename both symbols in one pass"
                }),
                json!({
                    "mode": "done",
                    "script": "",
                    "hypothesis": "done"
                }),
            ]);

            let opts = McsDeriveOptions {
                max_iterations: 6,
                max_stalls: 3,
                ..Default::default()
            };

            let out = derive_mcs(&backend, &base, &tip, &[], Some(&mock), &opts)
                .await
                .expect("derive_mcs should recover");

            assert!(out.report.verified);
            assert_eq!(out.lessons.len(), 3);
            assert!(matches!(
                out.lessons[0].outcome,
                LessonOutcome::RejectedRuntime { .. }
            ));
            assert!(matches!(
                out.lessons[1].outcome,
                LessonOutcome::RejectedNoImprovement { .. }
            ));
            assert!(matches!(
                out.lessons[2].outcome,
                LessonOutcome::Accepted { .. }
            ));
            assert!(out.report.final_total_cost < out.report.baseline_cost);
        });
    }

    #[test]
    fn stops_early_after_max_stalls() {
        block_on(async {
            let (_dir, backend, base, tip) = setup_bulk_rename_repo();

            let mock = MockModel::with_responses(vec![
                json!({ "mode": "replace", "script": "true", "hypothesis": "noop 1" }),
                json!({ "mode": "replace", "script": "true", "hypothesis": "noop 2" }),
                json!({ "mode": "replace", "script": "true", "hypothesis": "should not be called" }),
            ]);

            let opts = McsDeriveOptions {
                max_iterations: 5,
                max_stalls: 2,
                ..Default::default()
            };

            let out = derive_mcs(&backend, &base, &tip, &[], Some(&mock), &opts)
                .await
                .expect("derive_mcs should stop cleanly after max_stalls");

            assert!(out.report.verified);
            assert_eq!(out.report.iterations.len(), 2);
            assert_eq!(out.report.final_total_cost, out.report.baseline_cost);
            assert!(out.script.body.is_empty());
        });
    }

    #[test]
    fn parses_commit_count_and_evaluates_savings_thresholds() {
        assert_eq!("5".parse::<CommitCount>().unwrap(), CommitCount::Count(5));
        assert_eq!("inf".parse::<CommitCount>().unwrap(), CommitCount::Infinite);
        assert_eq!("INF".parse::<CommitCount>().unwrap(), CommitCount::Infinite);
        assert!("0".parse::<CommitCount>().is_err());
        assert!("abc".parse::<CommitCount>().is_err());

        // 0-length script is always rejected
        assert!(evaluate_mcs_savings("", 1000, 1000, Some(64), Some(10.0)).is_err());
        // No savings is always rejected
        assert!(evaluate_mcs_savings("true", 100, 100, Some(1), Some(1.0)).is_err());

        // Default either-or (1024B or 10%):
        // Small commit saving 40B out of 100B (40% >= 10%) -> accepted
        assert!(evaluate_mcs_savings("sed ...", 100, 53, Some(1024), Some(10.0)).is_ok());
        // Large commit saving 2000B out of 100000B (2% < 10%, but 2000B >= 1024B) -> accepted
        assert!(evaluate_mcs_savings("sed ...", 100_000, 97_993, Some(1024), Some(10.0)).is_ok());
        // Moderate savings failing both (500B < 1024B and 5% < 10%) -> rejected
        assert!(evaluate_mcs_savings("sed ...", 10_000, 9_493, Some(1024), Some(10.0)).is_err());

        // Bytes-only override: 40B saved (40%) rejected when min_bytes=100
        assert!(evaluate_mcs_savings("sed ...", 100, 53, Some(100), None).is_err());
        assert!(evaluate_mcs_savings("sed ...", 200, 53, Some(100), None).is_ok());

        // Percent-only override: 200B saved (2%) rejected when min_percent=10.0
        assert!(evaluate_mcs_savings("sed ...", 10_000, 9_793, None, Some(10.0)).is_err());
        assert!(evaluate_mcs_savings("sed ...", 1_000, 800, None, Some(10.0)).is_ok());
    }
}
