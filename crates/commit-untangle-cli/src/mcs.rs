use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Result};
use clap::{Args, Parser, Subcommand};
use commit_untangle_core::mcs::{
    apply_proposal_body, lint_script, score_mdl, summarize_residual_patterns, LessonEntry,
    LessonOutcome, McsActionMode, McsIterationRecord, McsMetadata, McsMetric, McsProposal,
    McsRunReport, McsScript, McsShell, DEFAULT_ALLOWED_TOOLS, MCS_FORMAT_VERSION,
};
use commit_untangle_git::mcs_runner::{McsWorktreeEvaluator, ToolSandbox};
use commit_untangle_git::{GitBackend, GitCliBackend, TargetSpec};
use commit_untangle_llm::prompts::{build_mcs_iteration_prompt, McsPromptContext};
use commit_untangle_llm::{
    generate_typed, ProviderModel, RecordingModel, ReplayModel, SemanticModel,
};

use crate::config::resolve_mcs_defaults;
use crate::packaging::{render_completions_mcs, render_manpage_mcs, ShellKind};
use crate::{EXIT_INVARIANT_VIOLATION, EXIT_OK, EXIT_PRECONDITION, EXIT_USAGE_OR_CONFIG};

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
    Derive(McsDeriveArgs),
    /// Display the stored MCS note for a revision
    Show(McsShowArgs),
    /// Re-execute and verify a stored MCS note against its recorded tip tree
    Verify(McsVerifyArgs),
    /// Execute a stored MCS script in the current working tree
    Apply(McsApplyArgs),
    /// List commits that have stored MCS notes
    List(McsListArgs),
    /// Remove the stored MCS note from a revision
    Rm(McsRmArgs),
}

#[derive(Debug, Args)]
pub struct McsDeriveArgs {
    /// Commit (default: HEAD) or range (A..B, A...B) to derive an MCS for
    #[arg(value_name = "REVISION_OR_RANGE")]
    pub target: Option<String>,

    /// Explicit base revision (equivalent to <BASE>..<REVISION>)
    #[arg(long = "base", value_name = "REV")]
    pub base: Option<String>,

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

    /// Additional whitelisted tools required by the script
    #[arg(long = "allow-tool", value_name = "TOOL")]
    pub allow_tool: Vec<String>,

    /// Script execution timeout in seconds
    #[arg(long = "timeout", value_name = "SECS")]
    pub timeout: Option<u64>,

    /// Print verification result as JSON
    #[arg(long = "json")]
    pub json_stdout: bool,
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
        "rm",
        "help",
        "-h",
        "--help",
        "-V",
        "--version",
        "--generate-completions",
        "--generate-manpage",
    ];

    // Walk past leading global flags (-C / --repo / --notes-ref) to inspect the first subcommand token.
    let mut idx = 1usize;
    while idx < args.len() {
        let s = args[idx].to_string_lossy();
        if s == "-C" || s == "--repo" || s == "--notes-ref" {
            idx += 2;
            continue;
        }
        if s.starts_with("--repo=") || s.starts_with("--notes-ref=") {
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
        McsCommand::Derive(McsDeriveArgs {
            target: None,
            base: None,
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
        })
    });

    match cmd {
        McsCommand::Derive(args) => rt.block_on(cmd_derive(&backend, &defaults, &notes_ref, args)),
        McsCommand::Show(args) => cmd_show(&backend, &notes_ref, args),
        McsCommand::Verify(args) => cmd_verify(&backend, &defaults, &notes_ref, args),
        McsCommand::Apply(args) => cmd_apply(&backend, &defaults, &notes_ref, args),
        McsCommand::List(args) => cmd_list(&backend, &notes_ref, args),
        McsCommand::Rm(args) => cmd_rm(&backend, &notes_ref, args),
    }
}

async fn cmd_derive(
    backend: &GitCliBackend,
    defaults: &crate::config::McsDefaults,
    notes_ref: &str,
    args: McsDeriveArgs,
) -> i32 {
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
            Ok(m) => Some(Box::new(m)),
            Err(e) => {
                eprintln!("error: failed to load replay cassette: {e}");
                return EXIT_USAGE_OR_CONFIG;
            }
        }
    } else if let Some(ref spec) = model_name {
        match ProviderModel::from_env(spec) {
            Ok(provider) => {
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
        match serde_json::to_string_pretty(&out.report) {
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
        Ok(o) if o.status.success() => {
            Ok(String::from_utf8_lossy(&o.stdout).trim().to_owned())
        }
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
        let _ = stdout.write_all(parsed.residual.as_slice());
    } else {
        let _ = stdout.write_all(raw.as_slice());
    }

    EXIT_OK
}

fn cmd_verify(
    backend: &GitCliBackend,
    defaults: &crate::config::McsDefaults,
    notes_ref: &str,
    args: McsVerifyArgs,
) -> i32 {
    let oid = match resolve_single_commit(backend, args.rev.as_deref()) {
        Ok(o) => o,
        Err(code) => return code,
    };
    let (raw, parsed) = match load_parsed_note(backend, notes_ref, &oid) {
        Ok(pair) => pair,
        Err(code) => return code,
    };

    let mut extra_tools = defaults.allow_tools.clone();
    for t in parsed.metadata.tools.iter().chain(args.allow_tool.iter()) {
        if !DEFAULT_ALLOWED_TOOLS.contains(&t.as_str()) && !extra_tools.contains(t) {
            extra_tools.push(t.clone());
        }
    }

    let sandbox = match ToolSandbox::new(DEFAULT_ALLOWED_TOOLS, &extra_tools) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return EXIT_PRECONDITION;
        }
    };
    let evaluator = match McsWorktreeEvaluator::open(backend.root(), &parsed.metadata.base) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("error: {e}");
            return EXIT_PRECONDITION;
        }
    };

    let timeout = args.timeout.unwrap_or(defaults.timeout_secs);
    let ok = match evaluator.verify_full_script(
        raw.as_slice(),
        parsed.metadata.shell,
        &parsed.metadata.tip_tree,
        &sandbox,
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
        let _ = writeln!(std::io::stdout(), "{}", serde_json::to_string_pretty(&payload).unwrap());
    } else if ok {
        println!(
            "OK: MCS note for {} verified exact tree {}",
            &oid[..10.min(oid.len())],
            &parsed.metadata.tip_tree[..10.min(parsed.metadata.tip_tree.len())]
        );
    } else {
        eprintln!(
            "FAILED: MCS note for {} did not reproduce tree {}",
            &oid[..10.min(oid.len())],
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
    if !args.body_only && !extra_tools.iter().any(|t| t == "git") {
        extra_tools.push("git".to_owned());
    }

    let sandbox = match ToolSandbox::new(DEFAULT_ALLOWED_TOOLS, &extra_tools) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return EXIT_PRECONDITION;
        }
    };

    let shell_bin = sandbox.bin_path().join(parsed.metadata.shell.as_str());
    let mut child = match Command::new(&shell_bin)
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

    let baseline_residual = backend.binary_diff_trees(&base_tree, &tip_tree, pathspecs)?;
    let baseline_score = score_mdl("", baseline_residual.as_slice(), opts.metric);

    let default_tools: &[&str] = if opts.use_default_tools {
        DEFAULT_ALLOWED_TOOLS
    } else {
        &[]
    };
    let sandbox = ToolSandbox::new(default_tools, &opts.allow_tools)?;
    let evaluator = McsWorktreeEvaluator::open(backend.root(), base)?;

    let mut best_body = String::new();
    let mut best_residual = baseline_residual;
    let mut best_score = baseline_score;
    let mut lessons: Vec<LessonEntry> = Vec::new();
    let mut iterations: Vec<McsIterationRecord> = Vec::new();
    let mut stalls: usize = 0;

    if let Some(llm) = model {
        for iter in 1..=opts.max_iterations {
            if best_residual.is_empty() || stalls >= opts.max_stalls {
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
            let cand_score = score_mdl(&candidate_body, eval.residual.as_slice(), opts.metric);
            if cand_score.is_strictly_better_than(&best_score, opts.min_improvement) {
                let prev_total = best_score.total_cost;
                let delta = cand_score.total_cost as isize - prev_total as isize;
                best_body = candidate_body;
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
                    detail: format!("accepted ({prev_total} -> {}, delta {delta})", cand_score.total_cost),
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
        for i in 1..=6 {
            fs::write(
                root.join(format!("src/mod{i}.rs")),
                format!(
                    "pub fn call_{i}(c: &LegacyClient) -> usize {{\n    c.send_legacy({i})\n}}\n"
                ),
            )
            .unwrap();
        }
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "base"]);
        let base = git(root, &["rev-parse", "HEAD"]);

        for i in 1..=6 {
            let mut content = format!(
                "pub fn call_{i}(c: &HttpClient) -> usize {{\n    c.send_http({i})\n}}\n"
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
                "script": "find src -name '*.rs' -exec sed -i 's/LegacyClient/HttpClient/g' {} +",
                "hypothesis": "rename LegacyClient to HttpClient across src/*.rs"
            }),
            json!({
                "mode": "append",
                "script": "find src -name '*.rs' -exec sed -i 's/send_legacy/send_http/g' {} +",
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
        assert_eq!(replayed.report.final_total_cost, out.report.final_total_cost);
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
                "script": "find src -name '*.rs' -exec sed -i 's/NO_SUCH_TOKEN/X/g' {} +",
                "hypothesis": "wrong token pattern"
            }),
            // Iter 3: real fix that reduces MDL dramatically
            json!({
                "mode": "replace",
                "script": "find src -name '*.rs' -exec sed -i -e 's/LegacyClient/HttpClient/g' -e 's/send_legacy/send_http/g' {} +",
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
}
