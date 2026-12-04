use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Parser;
use commit_untangle_core::graph::MechanicalPlacement;
use commit_untangle_core::mcs::{McsMetric, McsShell, DEFAULT_NOTES_REF};

pub const DEFAULT_CHAT_MAX_BYTES: usize = 20_480;
pub const MIN_CHAT_MAX_BYTES: usize = 512;
pub const MAX_CHAT_MAX_BYTES: usize = 2_000_000;

pub const DEFAULT_MCS_MIN_SAVINGS_BYTES: usize = 1024;
pub const DEFAULT_MCS_MIN_COMPRESSION_PERCENT: f64 = 10.0;

#[derive(Debug, Clone)]
pub struct ChatDefaults {
    pub model: Option<String>,
    pub use_llm: Option<bool>,
    pub max_bytes: usize,
    pub commit_prompt: Option<String>,
    pub review_rubric: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EmitTarget {
    Branch,
    Replace,
    Json,
    Report,
    Patches,
    Viewer,
}

#[derive(Debug, Parser, Clone)]
#[command(
    name = "git-untangle",
    version,
    about = "Decompose a commit or commit range into an ordered DAG of atomic operations"
)]
pub struct CliArgs {
    /// Run as if started in <REPO> instead of the current working directory
    #[arg(short = 'C', long = "repo")]
    pub repo: Option<PathBuf>,

    /// Commit (default: HEAD) or commit range (A..B, A...B) to untangle
    #[arg(value_name = "REVISION_OR_RANGE")]
    pub target: Option<String>,

    /// Explicit base revision (equivalent to <BASE>..<REVISION>)
    #[arg(long = "base", value_name = "REV")]
    pub base: Option<String>,

    /// Process each commit in a range individually in chronological order without squashing before exploding
    #[arg(long = "per-commit")]
    pub per_commit: bool,

    /// Install `git replace` references (`refs/replace/<oid>`) for exploded commits
    #[arg(long = "replace")]
    pub replace: bool,

    /// Run strictly in deterministic mode without LLM calls
    #[arg(long = "no-llm")]
    pub no_llm: bool,

    /// Provider-qualified LLM identifier (e.g. anthropic::claude-sonnet-4-5)
    #[arg(short = 'm', long = "model", value_name = "PROVIDER::ID")]
    pub model: Option<String>,

    /// Shell command used to verify intermediate states build
    #[arg(long = "verify", value_name = "CMD")]
    pub verify: Option<String>,

    /// Per-build timeout in seconds
    #[arg(long = "verify-timeout", value_name = "SECS")]
    pub verify_timeout: Option<u64>,

    /// Maximum verification graph repair iterations
    #[arg(long = "max-retries", value_name = "N")]
    pub max_retries: Option<usize>,

    /// Comma-separated outputs: branch,replace,json,report,patches,viewer (or 'none')
    #[arg(long = "emit", value_name = "TARGETS")]
    pub emit: Option<String>,

    /// Explicit output branch name [default: untangle/<short-id>]
    #[arg(short = 'b', long = "branch", value_name = "NAME")]
    pub branch: Option<String>,

    /// Directory for JSON, Markdown report, patches, and HTML viewer
    #[arg(short = 'o', long = "output-dir", value_name = "DIR")]
    pub output_dir: Option<PathBuf>,

    /// Analyze and emit artifacts without writing Git commits or branches
    #[arg(long = "dry-run")]
    pub dry_run: bool,

    /// Placement of mechanical operations: first | last
    #[arg(long = "mechanical-placement", value_name = "POS")]
    pub mechanical_placement: Option<String>,

    /// Similarity threshold for deterministic clustering in (0.0, 2.0]
    #[arg(long = "similarity", value_name = "FLOAT")]
    pub similarity: Option<f64>,

    /// Minimum occurrences for bulk-replace promotion
    #[arg(long = "bulk-min", value_name = "N")]
    pub bulk_min: Option<usize>,

    /// Maximum items per deterministic cluster before recursive splitting
    #[arg(long = "max-cluster-size", value_name = "N")]
    pub max_cluster_size: Option<usize>,

    /// Maximum operations for LLM dependency reasoning
    #[arg(long = "max-llm-ops", value_name = "N")]
    pub max_llm_ops: Option<usize>,

    /// Record LLM requests and responses to a JSONL cassette file
    #[arg(long = "record-llm", value_name = "PATH")]
    pub record_llm: Option<PathBuf>,

    /// Replay LLM responses offline from a JSONL cassette file
    #[arg(long = "replay-llm", value_name = "PATH")]
    pub replay_llm: Option<PathBuf>,

    /// Append JSONL AI cost report to <PATH> instead of printing to stdout
    #[arg(long = "cost-report", value_name = "PATH")]
    pub cost_report: Option<PathBuf>,

    /// Print machine-readable JSON summary to stdout
    #[arg(long = "json")]
    pub json_stdout: bool,

    /// Generate shell completions (bash, zsh, fish, powershell) and exit
    #[arg(long = "generate-completions", value_name = "SHELL")]
    pub generate_completions: Option<String>,

    /// Generate roff manpage (git-untangle.1) to stdout and exit
    #[arg(long = "generate-manpage")]
    pub generate_manpage: bool,

    /// Suppress non-essential status messages on stderr
    #[arg(short = 'q', long = "quiet")]
    pub quiet: bool,

    /// Increase diagnostic verbosity (-v, -vv)
    #[arg(short = 'v', long = "verbose", action = clap::ArgAction::Count)]
    pub verbose: u8,

    /// Optional repository pathspecs restricting the analyzed diff
    #[arg(last = true, value_name = "PATHSPECS")]
    pub pathspecs: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedConfig {
    pub repo_dir: PathBuf,
    pub target_spec: String,
    pub base_override: Option<String>,
    pub per_commit: bool,
    pub pathspecs: Vec<String>,
    pub use_llm: bool,
    pub model: Option<String>,
    pub verify_command: Option<String>,
    pub verify_timeout_secs: u64,
    pub max_retries: usize,
    pub emit_targets: BTreeSet<EmitTarget>,
    pub branch_name: Option<String>,
    pub branch_prefix: String,
    pub output_dir: Option<PathBuf>,
    pub dry_run: bool,
    pub mechanical_placement: MechanicalPlacement,
    pub similarity_threshold: f64,
    pub bulk_min: usize,
    pub max_cluster_size: usize,
    pub max_llm_ops: usize,
    pub record_llm: Option<PathBuf>,
    pub replay_llm: Option<PathBuf>,
    pub cost_report: Option<PathBuf>,
    pub json_stdout: bool,
    pub quiet: bool,
    pub verbose: u8,
}

#[derive(Default, Debug)]
struct PartialConfig {
    use_llm: Option<bool>,
    model: Option<String>,
    verify_command: Option<String>,
    verify_timeout_secs: Option<u64>,
    max_retries: Option<usize>,
    emit: Option<String>,
    branch_prefix: Option<String>,
    mechanical_placement: Option<String>,
    similarity_threshold: Option<f64>,
    bulk_min: Option<usize>,
    max_cluster_size: Option<usize>,
    max_llm_ops: Option<usize>,
    chat_max_bytes: Option<usize>,
    commit_prompt: Option<String>,
    review_rubric: Option<String>,
}

impl PartialConfig {
    fn merge_lower_priority(&mut self, lower: Self) {
        if self.use_llm.is_none() {
            self.use_llm = lower.use_llm;
        }
        if self.model.is_none() {
            self.model = lower.model;
        }
        if self.verify_command.is_none() {
            self.verify_command = lower.verify_command;
        }
        if self.verify_timeout_secs.is_none() {
            self.verify_timeout_secs = lower.verify_timeout_secs;
        }
        if self.max_retries.is_none() {
            self.max_retries = lower.max_retries;
        }
        if self.emit.is_none() {
            self.emit = lower.emit;
        }
        if self.branch_prefix.is_none() {
            self.branch_prefix = lower.branch_prefix;
        }
        if self.mechanical_placement.is_none() {
            self.mechanical_placement = lower.mechanical_placement;
        }
        if self.similarity_threshold.is_none() {
            self.similarity_threshold = lower.similarity_threshold;
        }
        if self.bulk_min.is_none() {
            self.bulk_min = lower.bulk_min;
        }
        if self.max_cluster_size.is_none() {
            self.max_cluster_size = lower.max_cluster_size;
        }
        if self.max_llm_ops.is_none() {
            self.max_llm_ops = lower.max_llm_ops;
        }
        if self.chat_max_bytes.is_none() {
            self.chat_max_bytes = lower.chat_max_bytes;
        }
        if self.commit_prompt.is_none() {
            self.commit_prompt = lower.commit_prompt;
        }
        if self.review_rubric.is_none() {
            self.review_rubric = lower.review_rubric;
        }
    }
}

fn is_forbidden_credential_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("apikey")
        || lower.contains("api_key")
        || lower.contains("api-key")
        || lower.contains("secret")
        || lower.ends_with("token")
}

fn load_git_config_layer(repo_dir: &Path, scope_flag: &str) -> Result<PartialConfig, String> {
    let out = Command::new("git")
        .current_dir(repo_dir)
        .args([
            "config",
            scope_flag,
            "--null",
            "--get-regexp",
            r"^(untangle|chat|review)\.",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output();

    let Ok(output) = out else {
        return Ok(PartialConfig::default());
    };
    if !output.status.success() {
        return Ok(PartialConfig::default());
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut cfg = PartialConfig::default();
    for entry in text.split('\0') {
        if entry.is_empty() {
            continue;
        }
        let Some((raw_key, raw_val)) = entry.split_once('\n') else {
            continue;
        };
        let full_key = raw_key.trim();
        let val = raw_val.trim();

        if let Some(key) = full_key.strip_prefix("untangle.") {
            if is_forbidden_credential_key(key) {
                return Err(format!(
                    "refusing API credential in git config key `untangle.{key}`; store credentials in environment variables instead"
                ));
            }

            match key.to_ascii_lowercase().as_str() {
                "usellm" | "use-llm" | "use_llm" => {
                    cfg.use_llm = Some(parse_bool(val)?);
                }
                "model" => cfg.model = Some(val.to_owned()),
                "verifycommand" | "verify-command" | "verify_command" => {
                    cfg.verify_command = Some(val.to_owned());
                }
                "verifytimeout" | "verify-timeout" | "verify_timeout" => {
                    cfg.verify_timeout_secs = Some(
                        val.parse()
                            .map_err(|_| format!("invalid untangle.{key}: {val}"))?,
                    );
                }
                "maxretries" | "max-retries" | "max_retries" => {
                    cfg.max_retries = Some(
                        val.parse()
                            .map_err(|_| format!("invalid untangle.{key}: {val}"))?,
                    );
                }
                "emit" => cfg.emit = Some(val.to_owned()),
                "branchprefix" | "branch-prefix" | "branch_prefix" => {
                    cfg.branch_prefix = Some(val.to_owned());
                }
                "mechanicalplacement" | "mechanical-placement" | "mechanical_placement" => {
                    cfg.mechanical_placement = Some(val.to_owned());
                }
                "similaritythreshold"
                | "similarity-threshold"
                | "similarity_threshold"
                | "similarity" => {
                    cfg.similarity_threshold = Some(
                        val.parse()
                            .map_err(|_| format!("invalid untangle.{key}: {val}"))?,
                    );
                }
                "bulkmin" | "bulk-min" | "bulk_min" => {
                    cfg.bulk_min = Some(
                        val.parse()
                            .map_err(|_| format!("invalid untangle.{key}: {val}"))?,
                    );
                }
                "maxclustersize" | "max-cluster-size" | "max_cluster_size" => {
                    cfg.max_cluster_size = Some(
                        val.parse()
                            .map_err(|_| format!("invalid untangle.{key}: {val}"))?,
                    );
                }
                "maxllmops" | "max-llm-ops" | "max_llm_ops" => {
                    cfg.max_llm_ops = Some(
                        val.parse()
                            .map_err(|_| format!("invalid untangle.{key}: {val}"))?,
                    );
                }
                "chatmaxbytes" | "chat-max-bytes" | "chat_max_bytes" => {
                    cfg.chat_max_bytes = Some(
                        val.parse()
                            .map_err(|_| format!("invalid untangle.{key}: {val}"))?,
                    );
                }
                "commitprompt" | "commit-prompt" | "commit_prompt" => {
                    cfg.commit_prompt = Some(val.to_owned());
                }
                "reviewrubric"
                | "review-rubric"
                | "review_rubric"
                | "reviewprompt"
                | "review-prompt"
                | "review_prompt" => {
                    cfg.review_rubric = Some(val.to_owned());
                }
                _ => {}
            }
        } else if let Some(key) = full_key.strip_prefix("chat.") {
            match key.to_ascii_lowercase().as_str() {
                "commitprompt" | "commit-prompt" | "commit_prompt" => {
                    cfg.commit_prompt = Some(val.to_owned());
                }
                "reviewrubric"
                | "review-rubric"
                | "review_rubric"
                | "reviewprompt"
                | "review-prompt"
                | "review_prompt" => {
                    cfg.review_rubric = Some(val.to_owned());
                }
                _ => {}
            }
        } else if let Some(key) = full_key.strip_prefix("review.") {
            match key.to_ascii_lowercase().as_str() {
                "rubric"
                | "prompt"
                | "focusrubric"
                | "focus-rubric"
                | "focus_rubric" => {
                    cfg.review_rubric = Some(val.to_owned());
                }
                _ => {}
            }
        }
    }
    Ok(cfg)
}

fn xdg_config_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return Some(PathBuf::from(xdg).join("git-untangle").join("config.toml"));
        }
    }
    xdg_home::home_dir().map(|h| h.join(".config").join("git-untangle").join("config.toml"))
}

fn load_xdg_toml_layer() -> Result<PartialConfig, String> {
    let Some(path) = xdg_config_path() else {
        return Ok(PartialConfig::default());
    };
    if !path.is_file() {
        return Ok(PartialConfig::default());
    }
    let content = std::fs::read_to_string(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let doc = content
        .parse::<toml_edit::Document>()
        .map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;

    let mut cfg = PartialConfig::default();
    for (key, item) in doc.iter() {
        if is_forbidden_credential_key(key) {
            return Err(format!(
                "refusing API credential `{key}` in {}; store credentials in environment variables instead",
                path.display()
            ));
        }
        match key {
            "use_llm" => cfg.use_llm = item.as_bool(),
            "model" => cfg.model = item.as_str().map(str::to_owned),
            "verify_command" => cfg.verify_command = item.as_str().map(str::to_owned),
            "verify_timeout" => {
                cfg.verify_timeout_secs = item.as_integer().and_then(|v| u64::try_from(v).ok());
            }
            "max_retries" => {
                cfg.max_retries = item.as_integer().and_then(|v| usize::try_from(v).ok());
            }
            "emit" => cfg.emit = item.as_str().map(str::to_owned),
            "branch_prefix" => cfg.branch_prefix = item.as_str().map(str::to_owned),
            "mechanical_placement" => {
                cfg.mechanical_placement = item.as_str().map(str::to_owned);
            }
            "similarity_threshold" | "similarity" => {
                cfg.similarity_threshold = item
                    .as_float()
                    .or_else(|| item.as_integer().map(|i| i as f64));
            }
            "bulk_min" => {
                cfg.bulk_min = item.as_integer().and_then(|v| usize::try_from(v).ok());
            }
            "max_cluster_size" => {
                cfg.max_cluster_size = item.as_integer().and_then(|v| usize::try_from(v).ok());
            }
            "max_llm_ops" => {
                cfg.max_llm_ops = item.as_integer().and_then(|v| usize::try_from(v).ok());
            }
            "chat_max_bytes" => {
                cfg.chat_max_bytes = item.as_integer().and_then(|v| usize::try_from(v).ok());
            }
            "commit_prompt" => {
                cfg.commit_prompt = item.as_str().map(str::to_owned);
            }
            "review_rubric" | "review_prompt" => {
                cfg.review_rubric = item.as_str().map(str::to_owned);
            }
            _ => {}
        }
    }
    Ok(cfg)
}

fn parse_bool(val: &str) -> Result<bool, String> {
    match val.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        other => Err(format!("expected boolean value, got '{other}'")),
    }
}

fn parse_emit_targets(raw: &str) -> Result<BTreeSet<EmitTarget>, String> {
    let mut set = BTreeSet::new();
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
        return Ok(set);
    }
    for part in trimmed.split(',') {
        match part.trim().to_ascii_lowercase().as_str() {
            "" => {}
            "none" => return Ok(BTreeSet::new()),
            "branch" => {
                set.insert(EmitTarget::Branch);
            }
            "replace" => {
                set.insert(EmitTarget::Replace);
            }
            "json" => {
                set.insert(EmitTarget::Json);
            }
            "report" => {
                set.insert(EmitTarget::Report);
            }
            "patches" | "patch" => {
                set.insert(EmitTarget::Patches);
            }
            "viewer" | "html" => {
                set.insert(EmitTarget::Viewer);
            }
            "all" => {
                set.extend([
                    EmitTarget::Branch,
                    EmitTarget::Replace,
                    EmitTarget::Json,
                    EmitTarget::Report,
                    EmitTarget::Patches,
                    EmitTarget::Viewer,
                ]);
            }
            other => {
                return Err(format!(
                    "unknown --emit target '{other}' (expected branch,replace,json,report,patches,viewer)"
                ));
            }
        }
    }
    Ok(set)
}

fn validate_branch_name(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.ends_with('/')
        || trimmed.ends_with(".lock")
        || trimmed.contains("..")
        || trimmed.contains("@{")
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
    {
        return Err(format!("invalid git branch name: '{name}'"));
    }
    Ok(())
}

/// Resolves layered defaults for `git-chat` (`untangle.model`, `untangle.chatMaxBytes`,
/// XDG `config.toml`, and `GIT_CHAT_MAX_BYTES`).
pub fn resolve_chat_defaults(repo_dir: &Path) -> Result<ChatDefaults, String> {
    let mut layered = PartialConfig::default();
    if repo_dir.is_dir() {
        layered.merge_lower_priority(load_git_config_layer(repo_dir, "--local")?);
        layered.merge_lower_priority(load_git_config_layer(repo_dir, "--global")?);
    }
    layered.merge_lower_priority(load_xdg_toml_layer()?);

    let env_max_bytes = std::env::var("GIT_CHAT_MAX_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok());

    let max_bytes = layered
        .chat_max_bytes
        .or(env_max_bytes)
        .unwrap_or(DEFAULT_CHAT_MAX_BYTES)
        .clamp(MIN_CHAT_MAX_BYTES, MAX_CHAT_MAX_BYTES);

    let env_commit_prompt = std::env::var("GIT_CHAT_COMMIT_PROMPT")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let env_review_rubric = std::env::var("GIT_CHAT_REVIEW_RUBRIC")
        .ok()
        .or_else(|| std::env::var("GIT_CHAT_REVIEW_PROMPT").ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let commit_prompt = layered
        .commit_prompt
        .filter(|s| !s.trim().is_empty())
        .or(env_commit_prompt);
    let review_rubric = layered
        .review_rubric
        .filter(|s| !s.trim().is_empty())
        .or(env_review_rubric);

    Ok(ChatDefaults {
        model: layered.model.filter(|s| !s.trim().is_empty()),
        use_llm: layered.use_llm,
        max_bytes,
        commit_prompt,
        review_rubric,
    })
}

/// Resolved layered defaults for `git-mcs` across `.git/config` (`mcs.*`), `~/.gitconfig`,
/// `$XDG_CONFIG_HOME/git-untangle/config.toml` (`[mcs]`), and built-in defaults.
#[derive(Debug, Clone)]
pub struct McsDefaults {
    pub model: Option<String>,
    pub notes_ref: String,
    pub allow_tools: Vec<String>,
    pub max_iterations: usize,
    pub max_stalls: usize,
    pub timeout_secs: u64,
    pub metric: McsMetric,
    pub shell: McsShell,
    pub min_savings_bytes: usize,
    pub min_compression_percent: f64,
}

#[derive(Default, Debug)]
struct PartialMcsConfig {
    model: Option<String>,
    notes_ref: Option<String>,
    allow_tools: Vec<String>,
    max_iterations: Option<usize>,
    max_stalls: Option<usize>,
    timeout_secs: Option<u64>,
    metric: Option<McsMetric>,
    shell: Option<McsShell>,
    min_savings_bytes: Option<usize>,
    min_compression_percent: Option<f64>,
}

impl PartialMcsConfig {
    fn merge_lower_priority(&mut self, lower: Self) {
        if self.model.is_none() {
            self.model = lower.model;
        }
        if self.notes_ref.is_none() {
            self.notes_ref = lower.notes_ref;
        }
        for tool in lower.allow_tools {
            if !self.allow_tools.contains(&tool) {
                self.allow_tools.push(tool);
            }
        }
        if self.max_iterations.is_none() {
            self.max_iterations = lower.max_iterations;
        }
        if self.max_stalls.is_none() {
            self.max_stalls = lower.max_stalls;
        }
        if self.timeout_secs.is_none() {
            self.timeout_secs = lower.timeout_secs;
        }
        if self.metric.is_none() {
            self.metric = lower.metric;
        }
        if self.shell.is_none() {
            self.shell = lower.shell;
        }
        if self.min_savings_bytes.is_none() {
            self.min_savings_bytes = lower.min_savings_bytes;
        }
        if self.min_compression_percent.is_none() {
            self.min_compression_percent = lower.min_compression_percent;
        }
    }
}

fn load_mcs_git_config_layer(
    repo_dir: &Path,
    scope_flag: &str,
) -> Result<PartialMcsConfig, String> {
    let out = Command::new("git")
        .current_dir(repo_dir)
        .args(["config", scope_flag, "--get-regexp", r"^mcs\."])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output();

    let Ok(output) = out else {
        return Ok(PartialMcsConfig::default());
    };
    if !output.status.success() {
        return Ok(PartialMcsConfig::default());
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut cfg = PartialMcsConfig::default();
    for line in text.lines() {
        let Some((raw_key, raw_val)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let key = raw_key
            .trim()
            .strip_prefix("mcs.")
            .unwrap_or(raw_key.trim());
        let val = raw_val.trim();

        if is_forbidden_credential_key(key) {
            return Err(format!(
                "refusing API credential in git config key `mcs.{key}`; store credentials in environment variables instead"
            ));
        }

        match key.to_ascii_lowercase().as_str() {
            "model" => cfg.model = Some(val.to_owned()),
            "notesref" | "notes-ref" | "notes_ref" => {
                if !val.is_empty() {
                    cfg.notes_ref = Some(val.to_owned());
                }
            }
            "allowtools" | "allow-tools" | "allow_tools" | "allowtool" => {
                for part in val.split(',') {
                    let t = part.trim();
                    if !t.is_empty() && !cfg.allow_tools.iter().any(|x| x == t) {
                        cfg.allow_tools.push(t.to_owned());
                    }
                }
            }
            "maxiterations" | "max-iterations" | "max_iterations" => {
                cfg.max_iterations = Some(
                    val.parse()
                        .map_err(|_| format!("invalid mcs.{key}: {val}"))?,
                );
            }
            "maxstalls" | "max-stalls" | "max_stalls" => {
                cfg.max_stalls = Some(
                    val.parse()
                        .map_err(|_| format!("invalid mcs.{key}: {val}"))?,
                );
            }
            "timeoutsecs" | "timeout-secs" | "timeout_secs" | "timeout" => {
                cfg.timeout_secs = Some(
                    val.parse()
                        .map_err(|_| format!("invalid mcs.{key}: {val}"))?,
                );
            }
            "metric" => {
                cfg.metric = Some(val.parse::<McsMetric>()?);
            }
            "shell" => {
                cfg.shell = Some(val.parse::<McsShell>()?);
            }
            "minsavingsbytes" | "min-savings-bytes" | "min_savings_bytes" => {
                cfg.min_savings_bytes = Some(
                    val.parse()
                        .map_err(|_| format!("invalid mcs.{key}: {val}"))?,
                );
            }
            "mincompressionpercent" | "min-compression-percent" | "min_compression_percent" => {
                let parsed: f64 = val
                    .parse()
                    .map_err(|_| format!("invalid mcs.{key}: {val}"))?;
                if !parsed.is_finite() || !(0.0..=100.0).contains(&parsed) {
                    return Err(format!(
                        "invalid mcs.{key}: {val} (expected a number in 0..=100)"
                    ));
                }
                cfg.min_compression_percent = Some(parsed);
            }
            _ => {}
        }
    }
    Ok(cfg)
}

fn load_mcs_xdg_toml_layer() -> Result<PartialMcsConfig, String> {
    let Some(path) = xdg_config_path() else {
        return Ok(PartialMcsConfig::default());
    };
    if !path.is_file() {
        return Ok(PartialMcsConfig::default());
    }
    let content = std::fs::read_to_string(&path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let doc = content
        .parse::<toml_edit::Document>()
        .map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;

    let mut cfg = PartialMcsConfig::default();
    if let Some(table) = doc.get("mcs").and_then(|i| i.as_table()) {
        for (key, item) in table.iter() {
            if is_forbidden_credential_key(key) {
                return Err(format!(
                    "refusing API credential `mcs.{key}` in {}; store credentials in environment variables instead",
                    path.display()
                ));
            }
            match key {
                "model" => cfg.model = item.as_str().map(str::to_owned),
                "notes_ref" => cfg.notes_ref = item.as_str().map(str::to_owned),
                "allow_tools" => {
                    if let Some(arr) = item.as_array() {
                        for elem in arr.iter() {
                            if let Some(s) = elem.as_str() {
                                let t = s.trim();
                                if !t.is_empty() && !cfg.allow_tools.iter().any(|x| x == t) {
                                    cfg.allow_tools.push(t.to_owned());
                                }
                            }
                        }
                    } else if let Some(s) = item.as_str() {
                        for part in s.split(',') {
                            let t = part.trim();
                            if !t.is_empty() && !cfg.allow_tools.iter().any(|x| x == t) {
                                cfg.allow_tools.push(t.to_owned());
                            }
                        }
                    }
                }
                "max_iterations" => {
                    cfg.max_iterations = item.as_integer().and_then(|v| usize::try_from(v).ok());
                }
                "max_stalls" => {
                    cfg.max_stalls = item.as_integer().and_then(|v| usize::try_from(v).ok());
                }
                "timeout_secs" | "timeout" => {
                    cfg.timeout_secs = item.as_integer().and_then(|v| u64::try_from(v).ok());
                }
                "metric" => {
                    if let Some(s) = item.as_str() {
                        cfg.metric = Some(s.parse::<McsMetric>()?);
                    }
                }
                "shell" => {
                    if let Some(s) = item.as_str() {
                        cfg.shell = Some(s.parse::<McsShell>()?);
                    }
                }
                "min_savings_bytes" => {
                    cfg.min_savings_bytes = item.as_integer().and_then(|v| usize::try_from(v).ok());
                }
                "min_compression_percent" => {
                    if let Some(v) = item
                        .as_float()
                        .or_else(|| item.as_integer().map(|i| i as f64))
                    {
                        if v.is_finite() && (0.0..=100.0).contains(&v) {
                            cfg.min_compression_percent = Some(v);
                        } else {
                            return Err(format!(
                                "invalid mcs.min_compression_percent: {v} (expected 0..=100)"
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(cfg)
}

/// Resolves layered defaults for `git-mcs`, falling back to `untangle.model` when `mcs.model`
/// is not explicitly configured.
pub fn resolve_mcs_defaults(repo_dir: &Path) -> Result<McsDefaults, String> {
    let mut layered = PartialMcsConfig::default();
    if repo_dir.is_dir() {
        layered.merge_lower_priority(load_mcs_git_config_layer(repo_dir, "--local")?);
        layered.merge_lower_priority(load_mcs_git_config_layer(repo_dir, "--global")?);
    }
    layered.merge_lower_priority(load_mcs_xdg_toml_layer()?);

    // Fallback to `untangle.model` if `mcs.model` is unset.
    if layered.model.is_none() {
        let mut untangle = PartialConfig::default();
        if repo_dir.is_dir() {
            untangle.merge_lower_priority(load_git_config_layer(repo_dir, "--local")?);
            untangle.merge_lower_priority(load_git_config_layer(repo_dir, "--global")?);
        }
        untangle.merge_lower_priority(load_xdg_toml_layer()?);
        layered.model = untangle.model;
    }

    Ok(McsDefaults {
        model: layered.model.filter(|s| !s.trim().is_empty()),
        notes_ref: layered
            .notes_ref
            .unwrap_or_else(|| DEFAULT_NOTES_REF.to_owned()),
        allow_tools: layered.allow_tools,
        max_iterations: layered.max_iterations.unwrap_or(8).clamp(1, 50),
        max_stalls: layered.max_stalls.unwrap_or(3).clamp(1, 20),
        timeout_secs: layered.timeout_secs.unwrap_or(30).clamp(1, 3600),
        metric: layered.metric.unwrap_or(McsMetric::Bytes),
        shell: layered.shell.unwrap_or(McsShell::Bash),
        min_savings_bytes: layered
            .min_savings_bytes
            .unwrap_or(DEFAULT_MCS_MIN_SAVINGS_BYTES),
        min_compression_percent: layered
            .min_compression_percent
            .unwrap_or(DEFAULT_MCS_MIN_COMPRESSION_PERCENT),
    })
}

/// Resolves the 5-layer configuration hierarchy:
/// CLI flags > local `.git/config` > global `~/.gitconfig` > XDG `config.toml` > defaults.
pub fn resolve_config(cli: CliArgs) -> Result<ResolvedConfig, String> {
    let repo_dir = cli.repo.unwrap_or_else(|| PathBuf::from("."));

    let mut layered = PartialConfig::default();
    if repo_dir.is_dir() {
        layered.merge_lower_priority(load_git_config_layer(&repo_dir, "--local")?);
        layered.merge_lower_priority(load_git_config_layer(&repo_dir, "--global")?);
    }
    layered.merge_lower_priority(load_xdg_toml_layer()?);

    let model = cli.model.or(layered.model).filter(|s| !s.trim().is_empty());
    let use_llm = if cli.no_llm {
        false
    } else if cli.replay_llm.is_some() || model.is_some() {
        layered.use_llm.unwrap_or(true)
    } else {
        layered.use_llm.unwrap_or(false)
    };

    let placement_raw = cli
        .mechanical_placement
        .or(layered.mechanical_placement)
        .unwrap_or_else(|| "first".to_owned());
    let mechanical_placement = match placement_raw.trim().to_ascii_lowercase().as_str() {
        "first" => MechanicalPlacement::First,
        "last" => MechanicalPlacement::Last,
        other => {
            return Err(format!(
                "--mechanical-placement must be 'first' or 'last', got '{other}'"
            ));
        }
    };

    let similarity_threshold = cli
        .similarity
        .or(layered.similarity_threshold)
        .unwrap_or(0.5);
    if !(similarity_threshold > 0.0 && similarity_threshold <= 2.0) {
        return Err(format!(
            "--similarity must be in (0.0, 2.0], got {similarity_threshold}"
        ));
    }

    let emit_raw = cli
        .emit
        .or(layered.emit)
        .unwrap_or_else(|| "branch,json,report,viewer".to_owned());
    let mut emit_targets = parse_emit_targets(&emit_raw)?;
    if cli.replace {
        emit_targets.insert(EmitTarget::Replace);
    }
    if cli.dry_run {
        emit_targets.remove(&EmitTarget::Branch);
        emit_targets.remove(&EmitTarget::Replace);
    }

    let branch_name = cli
        .branch
        .map(|b| b.trim().to_owned())
        .filter(|b| !b.is_empty());
    if let Some(ref b) = branch_name {
        validate_branch_name(b)?;
    }

    let branch_prefix = layered
        .branch_prefix
        .unwrap_or_else(|| "untangle/".to_owned());

    let verify_command = cli
        .verify
        .or(layered.verify_command)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    Ok(ResolvedConfig {
        repo_dir,
        target_spec: cli.target.unwrap_or_else(|| "HEAD".to_owned()),
        base_override: cli.base,
        per_commit: cli.per_commit,
        pathspecs: cli.pathspecs,
        use_llm,
        model,
        verify_command,
        verify_timeout_secs: cli
            .verify_timeout
            .or(layered.verify_timeout_secs)
            .unwrap_or(600)
            .clamp(10, 86_400),
        max_retries: cli
            .max_retries
            .or(layered.max_retries)
            .unwrap_or(10)
            .min(100),
        emit_targets,
        branch_name,
        branch_prefix,
        output_dir: cli.output_dir,
        dry_run: cli.dry_run,
        mechanical_placement,
        similarity_threshold,
        bulk_min: cli
            .bulk_min
            .or(layered.bulk_min)
            .unwrap_or(3)
            .clamp(2, 1000),
        max_cluster_size: cli
            .max_cluster_size
            .or(layered.max_cluster_size)
            .unwrap_or(40)
            .clamp(2, 1000),
        max_llm_ops: cli
            .max_llm_ops
            .or(layered.max_llm_ops)
            .unwrap_or(200)
            .min(2000),
        record_llm: cli.record_llm,
        replay_llm: cli.replay_llm,
        cost_report: cli.cost_report,
        json_stdout: cli.json_stdout,
        quiet: cli.quiet,
        verbose: cli.verbose,
    })
}
