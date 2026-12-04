use std::ffi::OsString;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use commit_untangle_git::tempdir::TempDir;
use commit_untangle_llm::{
    ChatMessage, ChatModel, ChatRequest, ChatRole, LlmError, ProviderModel, RecordingModel,
    ReplayModel, ToolChatMessage, ToolChatRequest, ToolDefinition, UsageTracker,
};

use crate::config::{resolve_chat_defaults, MAX_CHAT_MAX_BYTES, MIN_CHAT_MAX_BYTES};
use crate::mcp_commit::{format_commit_tool_message, CommitScope};
use crate::mcp_diff::{mcp_diff_tool_schemas, DiffScope};
use crate::mcp_log::{McpLogClient, McpToolset};
use crate::mcp_mergetool::{build_conflict_summary, list_unmerged_files};
use crate::mcp_review::{count_review_session_comments, init_new_review_session, AutoReviewScope};
use crate::{emit_cost_report, write_stdout, EXIT_OK, EXIT_PRECONDITION, EXIT_USAGE_OR_CONFIG};

const MAX_MCP_TOOL_ROUNDS: usize = 12;
const MAX_COMMIT_MCP_TOOL_ROUNDS: usize = 32;
const MAX_REVIEW_MCP_TOOL_ROUNDS: usize = 32;
const MAX_COMMIT_NUDGES: usize = 2;
const EMPTY_TREE_OID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

#[derive(Debug, Clone)]
pub struct ChatInvocation {
    pub model: Option<String>,
    pub max_bytes: Option<usize>,
    pub prompt: Option<String>,
    pub commit_prompt: Option<String>,
    pub review_rubric: Option<String>,
    pub one_shot: bool,
    pub no_chat: bool,
    pub replay_llm: Option<PathBuf>,
    pub record_llm: Option<PathBuf>,
    pub cost_report: Option<PathBuf>,
    pub git_args: Vec<OsString>,
}

#[derive(Debug, Clone)]
pub struct CapturedGitOutput {
    pub command_display: String,
    pub exit_code: i32,
    pub context_text: String,
    pub total_bytes: usize,
    pub truncated: bool,
}

/// Parses leading `git-chat` options up to the first Git subcommand, leaving all subsequent
/// arguments untouched for `git`.
pub fn parse_chat_invocation(args: &[OsString]) -> Result<ChatInvocation, String> {
    let mut model = None;
    let mut max_bytes = None;
    let mut prompt = None;
    let mut commit_prompt = None;
    let mut review_rubric = None;
    let mut one_shot = false;
    let mut no_chat = false;
    let mut replay_llm = None;
    let mut record_llm = None;
    let mut cost_report = None;

    let mut i = 1usize; // skip argv[0]
    while i < args.len() {
        let cur = args[i].to_string_lossy();
        match cur.as_ref() {
            "-m" | "--model" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "missing value for --model".to_owned())?;
                model = Some(val.to_string_lossy().into_owned());
            }
            "--max-bytes" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "missing value for --max-bytes".to_owned())?;
                let parsed: usize =
                    val.to_string_lossy().trim().parse().map_err(|_| {
                        format!("invalid --max-bytes value: {}", val.to_string_lossy())
                    })?;
                max_bytes = Some(parsed.clamp(MIN_CHAT_MAX_BYTES, MAX_CHAT_MAX_BYTES));
            }
            "-p" | "--prompt" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "missing value for --prompt".to_owned())?;
                prompt = Some(val.to_string_lossy().into_owned());
            }
            "--commit-prompt" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "missing value for --commit-prompt".to_owned())?;
                commit_prompt = Some(val.to_string_lossy().into_owned());
            }
            "--review-rubric" | "--review-prompt" | "--rubric" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| format!("missing value for {cur}"))?;
                review_rubric = Some(val.to_string_lossy().into_owned());
            }
            "--one-shot" => {
                one_shot = true;
            }
            "--no-chat" | "--no-llm" => {
                no_chat = true;
            }
            "--replay-llm" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "missing value for --replay-llm".to_owned())?;
                replay_llm = Some(PathBuf::from(val));
            }
            "--record-llm" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "missing value for --record-llm".to_owned())?;
                record_llm = Some(PathBuf::from(val));
            }
            "--cost-report" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "missing value for --cost-report".to_owned())?;
                cost_report = Some(PathBuf::from(val));
            }
            "--" => {
                i += 1;
                break;
            }
            other if other.starts_with("--max-bytes=") => {
                let raw = other.trim_start_matches("--max-bytes=");
                let parsed: usize = raw
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid --max-bytes value: {raw}"))?;
                max_bytes = Some(parsed.clamp(MIN_CHAT_MAX_BYTES, MAX_CHAT_MAX_BYTES));
            }
            other if other.starts_with("--model=") => {
                model = Some(other.trim_start_matches("--model=").to_owned());
            }
            other if other.starts_with("--prompt=") => {
                prompt = Some(other.trim_start_matches("--prompt=").to_owned());
            }
            other if other.starts_with("--commit-prompt=") => {
                commit_prompt = Some(other.trim_start_matches("--commit-prompt=").to_owned());
            }
            other if other.starts_with("--review-rubric=") => {
                review_rubric = Some(other.trim_start_matches("--review-rubric=").to_owned());
            }
            other if other.starts_with("--review-prompt=") => {
                review_rubric = Some(other.trim_start_matches("--review-prompt=").to_owned());
            }
            other if other.starts_with("--rubric=") => {
                review_rubric = Some(other.trim_start_matches("--rubric=").to_owned());
            }
            other if other.starts_with("--replay-llm=") => {
                replay_llm = Some(PathBuf::from(other.trim_start_matches("--replay-llm=")));
            }
            other if other.starts_with("--record-llm=") => {
                record_llm = Some(PathBuf::from(other.trim_start_matches("--record-llm=")));
            }
            other if other.starts_with("--cost-report=") => {
                cost_report = Some(PathBuf::from(other.trim_start_matches("--cost-report=")));
            }
            _ => break,
        }
        i += 1;
    }

    Ok(ChatInvocation {
        model,
        max_bytes,
        prompt,
        commit_prompt,
        review_rubric,
        one_shot,
        no_chat,
        replay_llm,
        record_llm,
        cost_report,
        git_args: args[i..].to_vec(),
    })
}

/// Truncates `text` to at most `max_bytes` bytes on a valid UTF-8 character boundary.
pub fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

/// Runs `git <git_args...>`, echoes its direct stdout/stderr to the user, and returns a
/// byte-limited context snapshot for the chat session.
pub fn capture_git_command(
    git_args: &[OsString],
    max_bytes: usize,
) -> Result<CapturedGitOutput, String> {
    let output = Command::new("git")
        .args(git_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("failed to execute `git`: {e}"))?;

    let _ = io::stdout().write_all(&output.stdout);
    let _ = io::stdout().flush();
    let _ = io::stderr().write_all(&output.stderr);
    let _ = io::stderr().flush();

    let exit_code = output.status.code().unwrap_or(1);
    let stdout_str = String::from_utf8_lossy(&output.stdout);
    let stderr_str = String::from_utf8_lossy(&output.stderr);

    let mut combined = String::new();
    if !stdout_str.is_empty() {
        combined.push_str(&stdout_str);
    }
    if !stderr_str.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str("--- stderr ---\n");
        combined.push_str(&stderr_str);
    }

    let total_bytes = combined.len();
    let (prefix, truncated) = truncate_utf8_bytes(&combined, max_bytes);
    let mut context_text = prefix.to_owned();
    if truncated {
        context_text.push_str(&format!(
            "\n[... output truncated at {max_bytes} bytes; total {total_bytes} bytes ...]"
        ));
    }

    let cmd_parts: Vec<String> = git_args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();

    Ok(CapturedGitOutput {
        command_display: format!("git {}", cmd_parts.join(" ")),
        exit_code,
        context_text,
        total_bytes,
        truncated,
    })
}

pub fn build_initial_chat_messages(
    captured: &CapturedGitOutput,
    max_bytes: usize,
) -> Vec<ChatMessage> {
    let system = ChatMessage {
        role: ChatRole::System,
        content: format!(
            "You are git-chat, a concise interactive Git assistant. \
             The user just ran `{}` (exit code {}). \
             Answer questions directly and accurately based on the captured output below (self-limited to {} bytes). \
             If needed information was truncated or not present, say so clearly and suggest the exact git command to inspect it.",
            captured.command_display, captured.exit_code, max_bytes
        ),
    };

    let context = ChatMessage {
        role: ChatRole::User,
        content: format!(
            "Command executed: `{}` (exit {})\nCaptured output ({} bytes{}):\n```\n{}\n```",
            captured.command_display,
            captured.exit_code,
            captured.total_bytes,
            if captured.truncated {
                format!(", truncated to {max_bytes} bytes")
            } else {
                String::new()
            },
            captured.context_text
        ),
    };

    vec![system, context]
}

/// Keeps conversational history bounded within `max_history_bytes` while always preserving
/// the system prompt (`messages[0]`) and captured Git command context (`messages[1]`).
pub fn trim_chat_history(messages: &mut Vec<ChatMessage>, max_history_bytes: usize) {
    while messages.len() > 4 {
        let conv_bytes: usize = messages[2..].iter().map(|m| m.content.len()).sum();
        if conv_bytes <= max_history_bytes {
            break;
        }
        messages.remove(2);
    }
}

fn build_chat_model(
    inv: &ChatInvocation,
    default_model: Option<&str>,
    usage_tracker: &Arc<UsageTracker>,
) -> Result<Option<Box<dyn ChatModel>>, String> {
    if inv.no_chat {
        return Ok(None);
    }
    if let Some(ref replay_path) = inv.replay_llm {
        let replay = ReplayModel::from_jsonl_file(replay_path)
            .map_err(|e| format!("failed to load cassette '{}': {e}", replay_path.display()))?
            .with_usage_tracker(Arc::clone(usage_tracker));
        return if let Some(ref rec_path) = inv.record_llm {
            Ok(Some(Box::new(RecordingModel::new(replay, rec_path))))
        } else {
            Ok(Some(Box::new(replay)))
        };
    }

    let chosen = inv.model.as_deref().or(default_model);
    let Some(spec) = chosen else {
        return Ok(None);
    };
    let live = ProviderModel::from_env(spec)
        .map_err(|e| e.to_string())?
        .with_usage_tracker(Arc::clone(usage_tracker));
    if let Some(ref rec_path) = inv.record_llm {
        Ok(Some(Box::new(RecordingModel::new(live, rec_path))))
    } else {
        Ok(Some(Box::new(live)))
    }
}

fn run_git_passthrough(git_args: &[OsString]) -> i32 {
    match Command::new("git")
        .args(git_args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
    {
        Ok(status) => status.code().unwrap_or(1),
        Err(e) => {
            eprintln!("error: failed to execute `git`: {e}");
            EXIT_PRECONDITION
        }
    }
}

pub fn run_chat_command(inv: ChatInvocation) -> i32 {
    let usage_tracker = Arc::new(UsageTracker::new());
    let subcmd_owned = inv
        .git_args
        .first()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_owned();
    let command_label = if subcmd_owned.is_empty() {
        "git-chat".to_owned()
    } else {
        format!("git-chat {subcmd_owned}")
    };

    let code = run_chat_command_inner(&inv, &usage_tracker);
    emit_cost_report(&usage_tracker, &command_label, inv.cost_report.as_deref());
    code
}

fn run_chat_command_inner(inv: &ChatInvocation, usage_tracker: &Arc<UsageTracker>) -> i32 {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let defaults = match resolve_chat_defaults(&cwd) {
        Ok(d) => d,
        Err(msg) => {
            eprintln!("error: {msg}");
            return EXIT_USAGE_OR_CONFIG;
        }
    };

    let max_bytes = inv.max_bytes.unwrap_or(defaults.max_bytes);

    // Bare `git chat [CHAT_OPTIONS]` with no subcommand: open general MCP Git-dispatch chat.
    if inv.git_args.is_empty() {
        return run_chat_general(
            inv,
            &cwd,
            defaults.model.as_deref(),
            max_bytes,
            usage_tracker,
        );
    }

    let subcmd = inv.git_args.first().and_then(|s| s.to_str()).unwrap_or("");

    if subcmd == "commit" {
        return run_chat_commit(
            inv,
            &cwd,
            defaults.model.as_deref(),
            defaults.commit_prompt.as_deref(),
            max_bytes,
            usage_tracker,
        );
    }

    if subcmd == "log" {
        return run_chat_log(
            inv,
            &cwd,
            defaults.model.as_deref(),
            max_bytes,
            usage_tracker,
        );
    }

    if subcmd == "diff" {
        return run_chat_diff(
            inv,
            &cwd,
            defaults.model.as_deref(),
            max_bytes,
            usage_tracker,
        );
    }

    if subcmd == "mergetool" {
        return run_chat_mergetool(
            inv,
            &cwd,
            defaults.model.as_deref(),
            max_bytes,
            usage_tracker,
        );
    }

    if subcmd == "review" {
        return run_chat_review(
            inv,
            &cwd,
            defaults.model.as_deref(),
            defaults.review_rubric.as_deref(),
            max_bytes,
            usage_tracker,
        );
    }

    let model_opt = match build_chat_model(inv, defaults.model.as_deref(), usage_tracker) {
        Ok(m) => m,
        Err(msg) => {
            eprintln!("error: {msg}");
            return EXIT_USAGE_OR_CONFIG;
        }
    };

    let Some(model) = model_opt else {
        if inv.prompt.is_some() {
            eprintln!(
                "error: --prompt requires an LLM model (set --model <provider::id> or `git config untangle.model ...`)"
            );
            return EXIT_USAGE_OR_CONFIG;
        }
        // No model configured or --no-chat requested: run git directly as a clean passthrough.
        return match capture_git_command(&inv.git_args, max_bytes) {
            Ok(cap) => cap.exit_code,
            Err(msg) => {
                eprintln!("error: {msg}");
                EXIT_PRECONDITION
            }
        };
    };

    let captured = match capture_git_command(&inv.git_args, max_bytes) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("error: {msg}");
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

    rt.block_on(run_chat_loop(model.as_ref(), captured, max_bytes, inv))
}

#[derive(Debug, Default)]
struct CommitFlagSummary {
    has_explicit_message: bool,
    all: bool,
    amend: bool,
    dry_run: bool,
    allow_empty: bool,
    pathspecs: Vec<String>,
}

fn inspect_commit_args(args: &[OsString]) -> CommitFlagSummary {
    let mut summary = CommitFlagSummary::default();
    let mut after_double_dash = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].to_string_lossy();
        if after_double_dash {
            summary.pathspecs.push(arg.into_owned());
            i += 1;
            continue;
        }
        match arg.as_ref() {
            "--" => {
                after_double_dash = true;
            }
            "-m" | "--message" | "-F" | "--file" | "-C" | "--reuse-message" | "-c"
            | "--reedit-message" | "-t" | "--template" | "--fixup" | "--squash" => {
                summary.has_explicit_message = true;
                i += 1; // skip value
            }
            "-h" | "--help" => {
                summary.has_explicit_message = true;
            }
            "-a" | "--all" => {
                summary.all = true;
            }
            "--amend" => {
                summary.amend = true;
            }
            "--dry-run" => {
                summary.dry_run = true;
            }
            "--allow-empty" => {
                summary.allow_empty = true;
            }
            other
                if other.starts_with("--message=")
                    || other.starts_with("--file=")
                    || other.starts_with("--reuse-message=")
                    || other.starts_with("--reedit-message=")
                    || other.starts_with("--template=")
                    || other.starts_with("--fixup=")
                    || other.starts_with("--squash=") =>
            {
                summary.has_explicit_message = true;
            }
            other if other.starts_with('-') && !other.starts_with("--") && other.len() > 2 => {
                // Combined short flags like `-am` or `-as`
                for ch in other[1..].chars() {
                    match ch {
                        'm' | 'F' | 'C' | 'c' | 't' => {
                            summary.has_explicit_message = true;
                        }
                        'a' => {
                            summary.all = true;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    summary
}

fn run_git_capture_text(repo_dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(repo_dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn run_git_capture_owned(repo_dir: &Path, args: &[String]) -> Result<String, String> {
    let out = Command::new("git")
        .current_dir(repo_dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .output()
        .map_err(|e| format!("failed to execute `git`: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {} failed: {}", args.join(" "), stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn strip_commit_prompt_arg(args: &[OsString]) -> Result<(Option<String>, Vec<OsString>), String> {
    let mut commit_prompt = None;
    let mut forwarded = Vec::with_capacity(args.len());
    let mut after_double_dash = false;
    let mut i = 0usize;
    while i < args.len() {
        let cur = args[i].to_string_lossy();
        if after_double_dash {
            forwarded.push(args[i].clone());
            i += 1;
            continue;
        }
        if cur == "--" {
            after_double_dash = true;
            forwarded.push(args[i].clone());
            i += 1;
            continue;
        }
        if cur == "--commit-prompt" {
            i += 1;
            let val = args
                .get(i)
                .ok_or_else(|| "missing value for --commit-prompt".to_owned())?;
            commit_prompt = Some(val.to_string_lossy().into_owned());
        } else if let Some(val) = cur.strip_prefix("--commit-prompt=") {
            commit_prompt = Some(val.to_owned());
        } else {
            forwarded.push(args[i].clone());
        }
        i += 1;
    }
    Ok((commit_prompt, forwarded))
}

enum CommitLoopError {
    Llm(LlmError),
    Other(String),
}

fn build_commit_mcp_system_prompt(tools: &[ToolDefinition], commit_prompt: Option<&str>) -> String {
    let tool_names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    let custom_section = commit_prompt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|p| {
            format!("\nAdditional commit description instructions (follow these closely):\n{p}\n")
        })
        .unwrap_or_default();
    format!(
        "You are git-chat commit, an automated Git commit assistant connected to a scoped MCP tool server.\n\
         You are initially given ONLY the list of changed files (`--name-status` and `--stat`), NOT the file patches.\n\
         Available MCP tools: {}.\n\
         Workflow:\n\
         1. Use the MCP tools to examine each changed file's patch (`git_diff_patch` with `path`) and, when helpful for understanding intent or context, inspect the baseline or new file contents (`git_diff_show_file` with `side: \"before\"` or `\"after\"`, or `git_show_file` for any baseline repository file).\n\
         2. Draft a clear, accurate, concise commit description:\n\
            - `subject`: imperative mood, <= 72 characters, no trailing period. Match the repository's existing commit style (e.g. Conventional Commits like `feat:`, `fix:`, `refactor:`, `chore:`, `docs:`, `test:` if recent commits use it).\n\
            - `body`: concise explanation of what changed and why (omit or leave empty if the change is trivial and self-explanatory from the subject alone). Wrap body lines around 72 characters.\n\
         {custom_section}\
         3. When you are ready, call the `commit` MCP tool with your commit `subject` and optional `body`. Do not just reply with plain text — you must call the `commit` tool to complete the commit.",
        tool_names.join(", ")
    )
}

#[allow(clippy::too_many_arguments)]
fn build_commit_mcp_initial_user_message(
    branch: &str,
    recent_subjects: &[String],
    amend_previous: Option<&str>,
    user_hint: Option<&str>,
    name_status: &str,
    diff_stat: &str,
    max_bytes: usize,
) -> String {
    let mut user = String::new();
    if !branch.trim().is_empty() {
        user.push_str(&format!("## Branch\n{}\n\n", branch.trim()));
    }
    if !recent_subjects.is_empty() {
        user.push_str("## Recent Commit Subjects (for style reference)\n");
        for s in recent_subjects.iter().take(10) {
            user.push_str(&format!("- {s}\n"));
        }
        user.push('\n');
    }
    if let Some(prev) = amend_previous {
        if !prev.trim().is_empty() {
            user.push_str("## Previous Commit Message Being Amended\n");
            user.push_str(prev.trim());
            user.push_str("\n\n");
        }
    }
    if let Some(hint) = user_hint {
        if !hint.trim().is_empty() {
            user.push_str("## User Guidance\n");
            user.push_str(hint.trim());
            user.push_str("\n\n");
        }
    }

    let mut file_list = String::new();
    if !name_status.trim().is_empty() {
        file_list.push_str("=== Changed files (--name-status) ===\n");
        file_list.push_str(name_status.trim());
        file_list.push('\n');
    }
    if !diff_stat.trim().is_empty() {
        if !file_list.is_empty() {
            file_list.push('\n');
        }
        file_list.push_str("=== Diffstat (--stat) ===\n");
        file_list.push_str(diff_stat.trim());
        file_list.push('\n');
    }

    if file_list.is_empty() {
        user.push_str("## File Change List\n(no file changes; empty commit)\n\n");
    } else {
        let total_list_bytes = file_list.len();
        let (list_prefix, list_truncated) = truncate_utf8_bytes(&file_list, max_bytes);
        user.push_str(&format!(
            "## File Change List ({} bytes{})\n```\n{}\n```\n\n",
            total_list_bytes,
            if list_truncated {
                format!(", truncated to {max_bytes} bytes — use `git_diff_stat` to inspect more")
            } else {
                String::new()
            },
            list_prefix.trim_end()
        ));
    }

    user.push_str(
        "Examine the changed files (and baseline code as needed) using the MCP tools, then call the `commit` MCP tool with your commit description when you are ready.",
    );
    user
}

async fn run_commit_mcp_loop(
    model: &dyn ChatModel,
    repo_dir: PathBuf,
    commit_scope: CommitScope,
    commit_prompt: Option<String>,
    initial_user_message: String,
    max_bytes: usize,
) -> Result<String, CommitLoopError> {
    let mut mcp = McpLogClient::connect_toolset(repo_dir, McpToolset::Commit(commit_scope))
        .await
        .map_err(|e| CommitLoopError::Other(format!("failed to start commit MCP server: {e}")))?;
    let tools = mcp
        .list_tools()
        .await
        .map_err(|e| CommitLoopError::Other(format!("failed to list MCP tools: {e}")))?;

    let system_prompt = build_commit_mcp_system_prompt(&tools, commit_prompt.as_deref());
    let mut messages = vec![
        ToolChatMessage::System {
            content: system_prompt,
        },
        ToolChatMessage::User {
            content: initial_user_message,
        },
    ];

    let history_budget = max_bytes.saturating_mul(4).max(65_536);
    let mut nudges = 0usize;

    for _round in 0..MAX_COMMIT_MCP_TOOL_ROUNDS {
        let resp = model
            .chat_with_tools(ToolChatRequest {
                messages: messages.clone(),
                tools: tools.clone(),
                temperature: 0.2,
            })
            .await
            .map_err(CommitLoopError::Llm)?;

        if resp.tool_calls.is_empty() {
            messages.push(ToolChatMessage::Assistant {
                content: resp.content,
                tool_calls: Vec::new(),
            });
            if nudges < MAX_COMMIT_NUDGES {
                nudges += 1;
                messages.push(ToolChatMessage::User {
                    content: "You have not called the `commit` MCP tool yet. Please call the `commit` tool with your `subject` and optional `body` to finalize the commit.".to_owned(),
                });
                continue;
            }
            return Err(CommitLoopError::Other(
                "LLM finished without calling the `commit` MCP tool".to_owned(),
            ));
        }

        let calls = resp.tool_calls.clone();
        messages.push(ToolChatMessage::Assistant {
            content: resp.content,
            tool_calls: calls.clone(),
        });

        let mut accepted_message: Option<String> = None;
        for call in calls {
            eprintln!("[mcp] calling {}({})", call.name, call.arguments);
            let res = match mcp.call_tool(&call.name, call.arguments.clone()).await {
                Ok(r) => r,
                Err(err) => crate::mcp_log::McpToolCallResult {
                    text: format!("MCP tool invocation error: {err}"),
                    is_error: true,
                },
            };
            if call.name == "commit" && !res.is_error {
                if let Ok(formatted) = format_commit_tool_message(&call.arguments) {
                    accepted_message = Some(formatted);
                }
            }
            messages.push(ToolChatMessage::ToolResult {
                tool_call_id: call.id,
                tool_name: call.name,
                content: res.text,
                is_error: res.is_error,
            });
        }

        if let Some(formatted) = accepted_message {
            return Ok(formatted);
        }

        trim_tool_chat_history(&mut messages, history_budget);
    }

    Err(CommitLoopError::Other(format!(
        "exceeded maximum MCP tool rounds ({MAX_COMMIT_MCP_TOOL_ROUNDS}) without calling `commit`"
    )))
}

fn run_chat_commit(
    inv: &ChatInvocation,
    cwd: &Path,
    default_model: Option<&str>,
    default_commit_prompt: Option<&str>,
    max_bytes: usize,
    usage_tracker: &Arc<UsageTracker>,
) -> i32 {
    let (subcmd_commit_prompt, commit_args) = match strip_commit_prompt_arg(&inv.git_args[1..]) {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("error: {msg}");
            return EXIT_USAGE_OR_CONFIG;
        }
    };
    let flags = inspect_commit_args(&commit_args);

    if inv.no_chat || flags.has_explicit_message {
        let mut passthrough = Vec::with_capacity(commit_args.len() + 1);
        passthrough.push(OsString::from("commit"));
        passthrough.extend(commit_args);
        return run_git_passthrough(&passthrough);
    }

    let effective_commit_prompt = subcmd_commit_prompt
        .or_else(|| inv.commit_prompt.clone())
        .or_else(|| default_commit_prompt.map(str::to_owned))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let model_opt = match build_chat_model(inv, default_model, usage_tracker) {
        Ok(m) => m,
        Err(msg) => {
            eprintln!("error: {msg}");
            return EXIT_USAGE_OR_CONFIG;
        }
    };
    let Some(model) = model_opt else {
        eprintln!(
            "error: `git chat commit` requires an LLM model to autogenerate a commit message \
             (set --model <provider::id>, `git config untangle.model ...`, or pass --no-chat / -m <msg>)"
        );
        return EXIT_USAGE_OR_CONFIG;
    };

    let has_head = run_git_capture_text(cwd, &["rev-parse", "--verify", "HEAD"]).is_some();
    let has_head_parent = run_git_capture_text(cwd, &["rev-parse", "--verify", "HEAD~1"]).is_some();

    let (cached, revs, baseline_rev) = if flags.amend {
        if !has_head {
            eprintln!("error: cannot use --amend on a repository with no commits");
            return EXIT_PRECONDITION;
        }
        let base = if has_head_parent {
            "HEAD~1".to_owned()
        } else {
            EMPTY_TREE_OID.to_owned()
        };
        (!flags.all, vec![base.clone()], base)
    } else if flags.all && has_head {
        (false, vec!["HEAD".to_owned()], "HEAD".to_owned())
    } else if has_head {
        (true, Vec::new(), "HEAD".to_owned())
    } else {
        (
            true,
            vec![EMPTY_TREE_OID.to_owned()],
            EMPTY_TREE_OID.to_owned(),
        )
    };

    let command_display = if flags.amend {
        if flags.all {
            "git commit --amend -a".to_owned()
        } else {
            "git commit --amend".to_owned()
        }
    } else if flags.all {
        "git commit -a".to_owned()
    } else {
        "git commit".to_owned()
    };

    let diff_scope = DiffScope {
        command_display,
        cached,
        merge_base: false,
        revs,
        diff_flags: Vec::new(),
        pathspecs: flags.pathspecs.clone(),
        user_requested_summary_only: false,
    };

    let mut name_status_args = diff_scope.diff_base_args();
    name_status_args.insert(1, "--name-status".to_owned());
    if let Err(msg) = diff_scope.append_scoped_path(&mut name_status_args, None) {
        eprintln!("error: {msg}");
        return EXIT_PRECONDITION;
    }

    let mut stat_args = diff_scope.diff_base_args();
    stat_args.insert(1, "--stat".to_owned());
    if let Err(msg) = diff_scope.append_scoped_path(&mut stat_args, None) {
        eprintln!("error: {msg}");
        return EXIT_PRECONDITION;
    }

    let name_status = match run_git_capture_owned(cwd, &name_status_args) {
        Ok(s) => s,
        Err(msg) => {
            eprintln!("error: {msg}");
            return EXIT_PRECONDITION;
        }
    };
    let diff_stat = match run_git_capture_owned(cwd, &stat_args) {
        Ok(s) => s,
        Err(msg) => {
            eprintln!("error: {msg}");
            return EXIT_PRECONDITION;
        }
    };

    if name_status.trim().is_empty() && !flags.allow_empty && !flags.amend {
        eprintln!(
            "error: nothing staged to commit (stage files with `git add` or pass `git chat commit -a`)"
        );
        return EXIT_PRECONDITION;
    }

    let branch =
        run_git_capture_text(cwd, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    let recent_subjects: Vec<String> =
        run_git_capture_text(cwd, &["log", "-n", "8", "--format=%s"])
            .map(|s| {
                s.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
    let amend_previous = if flags.amend {
        run_git_capture_text(cwd, &["log", "-1", "--format=%B", "HEAD"])
    } else {
        None
    };

    let initial_user_message = build_commit_mcp_initial_user_message(
        &branch,
        &recent_subjects,
        amend_previous.as_deref(),
        inv.prompt.as_deref(),
        &name_status,
        &diff_stat,
        max_bytes,
    );

    let commit_args_strings: Vec<String> = commit_args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let commit_scope = CommitScope::new(
        diff_scope,
        baseline_rev,
        commit_args_strings,
        flags.dry_run,
        true,
    );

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

    let formatted = match rt.block_on(run_commit_mcp_loop(
        model.as_ref(),
        cwd.to_path_buf(),
        commit_scope,
        effective_commit_prompt,
        initial_user_message,
        max_bytes,
    )) {
        Ok(msg) => msg,
        Err(CommitLoopError::Llm(err)) => {
            eprintln!("error: failed to generate commit message: {err}");
            if let Some(hint) = err.diagnostic_hint() {
                eprintln!("hint: {hint}");
            }
            return if err.is_fatal_config_or_auth() {
                EXIT_USAGE_OR_CONFIG
            } else {
                EXIT_PRECONDITION
            };
        }
        Err(CommitLoopError::Other(msg)) => {
            eprintln!("error: {msg}");
            return EXIT_PRECONDITION;
        }
    };

    if formatted.trim().is_empty() {
        eprintln!("error: LLM generated an empty commit message");
        return EXIT_PRECONDITION;
    }

    if flags.dry_run {
        let _ = write_stdout(&formatted);
        return EXIT_OK;
    }

    eprintln!("[git-chat] Generated commit message:\n{formatted}");

    let tmp_dir = match TempDir::new("git-chat-commit") {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: failed to create temporary directory: {e}");
            return EXIT_PRECONDITION;
        }
    };
    let msg_path = tmp_dir.path().join("COMMIT_MSG");
    if let Err(e) = std::fs::write(&msg_path, formatted.as_bytes()) {
        eprintln!("error: failed to write generated commit message: {e}");
        return EXIT_PRECONDITION;
    }

    let mut final_args: Vec<OsString> = Vec::with_capacity(commit_args.len() + 3);
    final_args.push(OsString::from("commit"));
    final_args.push(OsString::from("-F"));
    final_args.push(msg_path.into_os_string());
    final_args.extend(commit_args.iter().cloned());

    run_git_passthrough(&final_args)
}

fn run_chat_log(
    inv: &ChatInvocation,
    cwd: &Path,
    default_model: Option<&str>,
    max_bytes: usize,
    usage_tracker: &Arc<UsageTracker>,
) -> i32 {
    let model_opt = match build_chat_model(inv, default_model, usage_tracker) {
        Ok(m) => m,
        Err(msg) => {
            eprintln!("error: {msg}");
            return EXIT_USAGE_OR_CONFIG;
        }
    };

    let Some(model) = model_opt else {
        if inv.prompt.is_some() {
            eprintln!(
                "error: --prompt requires an LLM model (set --model <provider::id> or `git config untangle.model ...`)"
            );
            return EXIT_USAGE_OR_CONFIG;
        }
        return run_git_passthrough(&inv.git_args);
    };

    // For bare `git chat log`, show a concise recent 20-commit snapshot instead of dumping the
    // entire repository history; the MCP server gives the chat session full navigation & search.
    let initial_git_args: Vec<OsString> = if inv.git_args.len() == 1 {
        vec![
            OsString::from("log"),
            OsString::from("-n"),
            OsString::from("20"),
            OsString::from("--oneline"),
            OsString::from("--decorate"),
        ]
    } else {
        inv.git_args.clone()
    };

    let captured = match capture_git_command(&initial_git_args, max_bytes) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("error: {msg}");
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

    rt.block_on(run_mcp_log_chat_loop(
        model.as_ref(),
        cwd.to_path_buf(),
        captured,
        max_bytes,
        inv,
    ))
}

/// Captures a volume-limited overview of `git diff ...` scoped to `scope`, echoing the
/// overview to stdout/stderr and bounding the pre-fed context text to `max_bytes`.
pub fn capture_diff_overview(
    cwd: &Path,
    scope: &DiffScope,
    raw_git_args: &[OsString],
    max_bytes: usize,
) -> Result<CapturedGitOutput, String> {
    if scope.user_requested_summary_only {
        return capture_git_command(raw_git_args, max_bytes);
    }

    let mut stat_args = scope.diff_base_args();
    stat_args.insert(1, "--stat".to_owned());
    stat_args.insert(2, "--summary".to_owned());
    scope.append_scoped_path(&mut stat_args, None)?;

    let stat_output = Command::new("git")
        .current_dir(cwd)
        .args(&stat_args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("failed to execute `git`: {e}"))?;

    let _ = io::stdout().write_all(&stat_output.stdout);
    let _ = io::stdout().flush();
    let _ = io::stderr().write_all(&stat_output.stderr);
    let _ = io::stderr().flush();

    let exit_code = stat_output.status.code().unwrap_or(1);
    let stat_stdout = String::from_utf8_lossy(&stat_output.stdout);
    let stat_stderr = String::from_utf8_lossy(&stat_output.stderr);

    if !stat_output.status.success() {
        let mut combined = String::new();
        if !stat_stdout.is_empty() {
            combined.push_str(&stat_stdout);
        }
        if !stat_stderr.is_empty() {
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str("--- stderr ---\n");
            combined.push_str(&stat_stderr);
        }
        let total_bytes = combined.len();
        let (prefix, truncated) = truncate_utf8_bytes(&combined, max_bytes);
        let mut context_text = prefix.to_owned();
        if truncated {
            context_text.push_str(&format!(
                "\n[... output truncated at {max_bytes} bytes; total {total_bytes} bytes ...]"
            ));
        }
        return Ok(CapturedGitOutput {
            command_display: scope.command_display.clone(),
            exit_code,
            context_text,
            total_bytes,
            truncated,
        });
    }

    // Also capture the actual scoped diff patch (volume-limited to the remaining byte budget)
    // so small diffs are immediately available while large diffs remain strictly bounded.
    let mut patch_args = scope.diff_base_args();
    scope.append_scoped_path(&mut patch_args, None)?;
    let patch_text = Command::new("git")
        .current_dir(cwd)
        .args(&patch_args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();

    let mut combined = String::new();
    if !stat_stdout.trim().is_empty() {
        combined.push_str("=== Diff overview (--stat --summary) ===\n");
        combined.push_str(&stat_stdout);
        if !combined.ends_with('\n') {
            combined.push('\n');
        }
    }
    if !patch_text.trim().is_empty() {
        if !combined.is_empty() {
            combined.push_str("\n=== Diff patch ===\n");
        }
        combined.push_str(&patch_text);
    } else if combined.trim().is_empty() {
        combined.push_str("(no differences)\n");
    }

    let total_bytes = combined.len();
    let (prefix, truncated) = truncate_utf8_bytes(&combined, max_bytes);
    let mut context_text = prefix.to_owned();
    if truncated {
        context_text.push_str(&format!(
            "\n[... diff overview/patch truncated at {max_bytes} bytes; total {total_bytes} bytes — use MCP diff tools to inspect specific files/hunks ...]"
        ));
    }

    Ok(CapturedGitOutput {
        command_display: scope.command_display.clone(),
        exit_code,
        context_text,
        total_bytes,
        truncated,
    })
}

fn run_chat_diff(
    inv: &ChatInvocation,
    cwd: &Path,
    default_model: Option<&str>,
    max_bytes: usize,
    usage_tracker: &Arc<UsageTracker>,
) -> i32 {
    let model_opt = match build_chat_model(inv, default_model, usage_tracker) {
        Ok(m) => m,
        Err(msg) => {
            eprintln!("error: {msg}");
            return EXIT_USAGE_OR_CONFIG;
        }
    };

    let Some(model) = model_opt else {
        if inv.prompt.is_some() {
            eprintln!(
                "error: --prompt requires an LLM model (set --model <provider::id> or `git config untangle.model ...`)"
            );
            return EXIT_USAGE_OR_CONFIG;
        }
        return run_git_passthrough(&inv.git_args);
    };

    let scope = DiffScope::from_diff_args(cwd, &inv.git_args[1..]);
    let captured = match capture_diff_overview(cwd, &scope, &inv.git_args, max_bytes) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("error: {msg}");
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

    rt.block_on(run_mcp_diff_chat_loop(
        model.as_ref(),
        cwd.to_path_buf(),
        scope,
        captured,
        max_bytes,
        inv,
    ))
}

async fn run_mcp_diff_chat_loop(
    model: &dyn ChatModel,
    repo_dir: PathBuf,
    scope: DiffScope,
    captured: CapturedGitOutput,
    max_bytes: usize,
    inv: &ChatInvocation,
) -> i32 {
    let tools_preview = mcp_diff_tool_schemas();
    let tool_names: Vec<&str> = tools_preview
        .iter()
        .filter_map(|t| t.get("name").and_then(serde_json::Value::as_str))
        .collect();
    let scope_desc = scope.describe();
    let system_prompt = format!(
        "You are git-chat diff, an interactive Git diff review assistant connected to a scoped MCP tool server. \
         This session is scoped to `{}` ({}). \
         You have access to these read-only scoped diff and history MCP tools: {}. \
         Use these tools actively to inspect file-level stats and patches within the diff, search added/removed code (-S/-G), \
         read before/after file contents, list commits in the diff range, check blame or file history, and inspect Git notes \
         (e.g. `refs/notes/commits`, `refs/notes/mcs`, or other workflow metadata via `git_list_notes` and `git_show_notes`). \
         Ground your answers in actual tool results and cite file paths, line numbers, and commit hashes accurately.",
        captured.command_display,
        scope_desc,
        tool_names.join(", ")
    );
    let initial_context = format!(
        "Diff scope: {} (`{}`)\nInitial overview (exit {}, {} bytes{}):\n```\n{}\n```",
        scope_desc,
        captured.command_display,
        captured.exit_code,
        captured.total_bytes,
        if captured.truncated {
            format!(", truncated to {max_bytes} bytes")
        } else {
            String::new()
        },
        captured.context_text
    );
    let summary = format!(
        "`{}` ({}) — {} bytes captured (limit: {} bytes, truncated: {})",
        captured.command_display, scope_desc, captured.total_bytes, max_bytes, captured.truncated
    );

    run_mcp_chat_loop(
        model,
        repo_dir,
        McpToolset::Diff(scope),
        "git-chat diff",
        system_prompt,
        initial_context,
        summary,
        max_bytes,
        inv,
    )
    .await
}

pub fn build_initial_log_mcp_messages(
    captured: &CapturedGitOutput,
    max_bytes: usize,
    tools: &[ToolDefinition],
) -> Vec<ToolChatMessage> {
    let tool_names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    let system = ToolChatMessage::System {
        content: format!(
            "You are git-chat, an interactive Git revision-history assistant connected to an MCP tool server. \
             You have access to these read-only Git history MCP tools: {}. \
             Use these tools actively to navigate commit history, paginate logs, search messages or code changes (pickaxe -S/-G), \
             inspect commits and diffs, follow file histories across renames, view blame or files at past revisions, check branch/tag ancestry, \
             and inspect Git notes (including `refs/notes/commits`, `refs/notes/mcs`, and other workflow metadata via `git_list_notes` / `git_show_notes`). \
             Ground your answers in actual tool results and cite commit hashes and file paths accurately.",
            tool_names.join(", ")
        ),
    };

    let context = ToolChatMessage::User {
        content: format!(
            "Initial command executed: `{}` (exit {})\nCaptured output ({} bytes{}):\n```\n{}\n```",
            captured.command_display,
            captured.exit_code,
            captured.total_bytes,
            if captured.truncated {
                format!(", truncated to {max_bytes} bytes")
            } else {
                String::new()
            },
            captured.context_text
        ),
    };

    vec![system, context]
}

fn trim_tool_chat_history(messages: &mut Vec<ToolChatMessage>, max_history_bytes: usize) {
    while messages.len() > 6 {
        let conv_bytes: usize = messages[2..]
            .iter()
            .map(|m| match m {
                ToolChatMessage::System { content } | ToolChatMessage::User { content } => {
                    content.len()
                }
                ToolChatMessage::Assistant { content, .. } => content.len(),
                ToolChatMessage::ToolResult { content, .. } => content.len(),
            })
            .sum();
        if conv_bytes <= max_history_bytes {
            break;
        }
        messages.remove(2);
        // Never leave orphaned ToolResult messages immediately after the initial context.
        while matches!(messages.get(2), Some(ToolChatMessage::ToolResult { .. })) {
            messages.remove(2);
        }
    }
}

async fn run_tool_agent_turn(
    model: &dyn ChatModel,
    mcp: &mut McpLogClient,
    tools: &[ToolDefinition],
    messages: &mut Vec<ToolChatMessage>,
) -> Result<String, String> {
    for _round in 0..MAX_MCP_TOOL_ROUNDS {
        let resp = model
            .chat_with_tools(ToolChatRequest {
                messages: messages.clone(),
                tools: tools.to_vec(),
                temperature: 0.2,
            })
            .await
            .map_err(|e| format!("chat request failed: {e}"))?;

        if resp.tool_calls.is_empty() {
            messages.push(ToolChatMessage::Assistant {
                content: resp.content.clone(),
                tool_calls: Vec::new(),
            });
            return Ok(resp.content);
        }

        let calls = resp.tool_calls.clone();
        messages.push(ToolChatMessage::Assistant {
            content: resp.content,
            tool_calls: calls.clone(),
        });

        for call in calls {
            eprintln!("[mcp] calling {}({})", call.name, call.arguments);
            let res = match mcp.call_tool(&call.name, call.arguments).await {
                Ok(r) => r,
                Err(err) => crate::mcp_log::McpToolCallResult {
                    text: format!("MCP tool invocation error: {err}"),
                    is_error: true,
                },
            };
            messages.push(ToolChatMessage::ToolResult {
                tool_call_id: call.id,
                tool_name: call.name,
                content: res.text,
                is_error: res.is_error,
            });
        }
    }

    Err(format!(
        "exceeded maximum MCP tool rounds ({MAX_MCP_TOOL_ROUNDS}) without a final answer"
    ))
}

fn run_chat_general(
    inv: &ChatInvocation,
    cwd: &Path,
    default_model: Option<&str>,
    max_bytes: usize,
    usage_tracker: &Arc<UsageTracker>,
) -> i32 {
    if inv.no_chat {
        eprintln!(
            "error: `--no-chat` cannot be used with bare `git chat` without a git subcommand"
        );
        return EXIT_USAGE_OR_CONFIG;
    }

    let model_opt = match build_chat_model(inv, default_model, usage_tracker) {
        Ok(m) => m,
        Err(msg) => {
            eprintln!("error: {msg}");
            return EXIT_USAGE_OR_CONFIG;
        }
    };
    let Some(model) = model_opt else {
        eprintln!(
            "error: `git chat` requires an LLM model (set --model <provider::id> or `git config untangle.model ...`; pass `--help` for usage)"
        );
        return EXIT_USAGE_OR_CONFIG;
    };

    let status_snapshot = run_git_capture_text(cwd, &["status", "--short", "--branch"])
        .unwrap_or_else(|| format!("(working directory: {})", cwd.display()));
    let (prefix, truncated) = truncate_utf8_bytes(&status_snapshot, max_bytes);
    let initial_context = format!(
        "Repository working directory: {}\nInitial `git status --short --branch` ({} bytes{}):\n```\n{}\n```",
        cwd.display(),
        status_snapshot.len(),
        if truncated {
            format!(", truncated to {max_bytes} bytes")
        } else {
            String::new()
        },
        prefix
    );

    let system_prompt = "\
You are git-chat, a concise interactive Git assistant connected to an MCP Git-command dispatch server. \
Use the `git_run` MCP tool to execute Git commands directly (e.g. `[\"status\", \"-s\"]`, `[\"branch\", \"-a\"]`, \
`[\"diff\", \"--stat\"]`, `[\"switch\", \"-c\", \"...\"]`, `[\"stash\", \"list\"]`, `[\"add\", \"...\"]`, etc.) \
whenever the user asks to inspect, navigate, or operate on the repository. \
Always report exact command outcomes clearly and confirm before destructive operations like `reset --hard` or `push --force`."
        .to_owned();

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

    rt.block_on(run_mcp_chat_loop(
        model.as_ref(),
        cwd.to_path_buf(),
        McpToolset::GitDispatch,
        "git-chat",
        system_prompt,
        initial_context,
        format!("working directory `{}`", cwd.display()),
        max_bytes,
        inv,
    ))
}

fn run_chat_mergetool(
    inv: &ChatInvocation,
    cwd: &Path,
    default_model: Option<&str>,
    max_bytes: usize,
    usage_tracker: &Arc<UsageTracker>,
) -> i32 {
    let model_opt = match build_chat_model(inv, default_model, usage_tracker) {
        Ok(m) => m,
        Err(msg) => {
            eprintln!("error: {msg}");
            return EXIT_USAGE_OR_CONFIG;
        }
    };

    let Some(model) = model_opt else {
        if inv.prompt.is_some() {
            eprintln!(
                "error: --prompt requires an LLM model (set --model <provider::id> or `git config untangle.model ...`)"
            );
            return EXIT_USAGE_OR_CONFIG;
        }
        return run_git_passthrough(&inv.git_args);
    };

    let pathspecs: Vec<String> = inv.git_args[1..]
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| s != "--" && !s.starts_with('-'))
        .collect();

    let conflicts = match list_unmerged_files(cwd, &pathspecs) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("error: {msg}");
            return EXIT_PRECONDITION;
        }
    };

    if conflicts.is_empty() {
        let _ = write_stdout("No unmerged files to resolve.\n");
        return EXIT_OK;
    }

    let summary = build_conflict_summary(cwd, &pathspecs).unwrap_or_default();
    let _ = write_stdout(&summary);

    let system_prompt = "\
You are git-chat mergetool, an interactive Git merge-conflict resolution assistant connected to an MCP tool server. \
Use the MCP tools (`git_list_conflicts`, `git_inspect_conflict`, `git_show_conflict_stage`, `git_conflict_diff`, \
`git_resolve_file`, `git_choose_side`, `git_mark_resolved`, `git_merge_status`) to inspect both sides and the common ancestor (base), \
explain the conflicting intent clearly, and resolve and stage conflicted files cleanly without leaving conflict markers. \
After resolving conflicts, check `git_merge_status` and tell the user how to finalize (e.g. `git commit` or `git rebase --continue`)."
        .to_owned();

    let initial_context = format!(
        "Current merge conflict summary:\n```\n{}\n```",
        summary.trim()
    );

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

    rt.block_on(run_mcp_chat_loop(
        model.as_ref(),
        cwd.to_path_buf(),
        McpToolset::Mergetool,
        "git-chat mergetool",
        system_prompt,
        initial_context,
        format!("{} unmerged file(s)", conflicts.len()),
        max_bytes,
        inv,
    ))
}

#[derive(Debug, Default)]
struct ChatReviewArgs {
    session: Option<String>,
    base: Option<String>,
    rev: Option<String>,
    symmetric_merge_base: bool,
    full_tree: bool,
    author: Option<String>,
    rubric: Option<String>,
    prompt: Option<String>,
    pathspecs: Vec<String>,
    help: bool,
}

fn parse_chat_review_args(args: &[OsString]) -> Result<ChatReviewArgs, String> {
    let mut parsed = ChatReviewArgs::default();
    let mut positionals: Vec<String> = Vec::new();
    let mut after_double_dash = false;
    let mut i = 0usize;

    while i < args.len() {
        let cur = args[i].to_string_lossy();
        if after_double_dash {
            parsed.pathspecs.push(cur.into_owned());
            i += 1;
            continue;
        }
        match cur.as_ref() {
            "--" => {
                after_double_dash = true;
            }
            "-h" | "--help" => {
                parsed.help = true;
            }
            "--full" | "--tree" | "--all-files" | "--snapshot" => {
                parsed.full_tree = true;
            }
            "-s" | "--session" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "missing value for --session".to_owned())?;
                parsed.session = Some(val.to_string_lossy().into_owned());
            }
            "-r" | "--rev" | "--head" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| format!("missing value for {cur}"))?;
                parsed.rev = Some(val.to_string_lossy().into_owned());
            }
            "-b" | "--base" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "missing value for --base".to_owned())?;
                parsed.base = Some(val.to_string_lossy().into_owned());
            }
            "--author" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "missing value for --author".to_owned())?;
                parsed.author = Some(val.to_string_lossy().into_owned());
            }
            "--rubric" | "--review-rubric" | "--review-prompt" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| format!("missing value for {cur}"))?;
                parsed.rubric = Some(val.to_string_lossy().into_owned());
            }
            "-p" | "--prompt" => {
                i += 1;
                let val = args
                    .get(i)
                    .ok_or_else(|| "missing value for --prompt".to_owned())?;
                parsed.prompt = Some(val.to_string_lossy().into_owned());
            }
            other if other.starts_with("--session=") => {
                parsed.session = Some(other.trim_start_matches("--session=").to_owned());
            }
            other if other.starts_with("--rev=") => {
                parsed.rev = Some(other.trim_start_matches("--rev=").to_owned());
            }
            other if other.starts_with("--head=") => {
                parsed.rev = Some(other.trim_start_matches("--head=").to_owned());
            }
            other if other.starts_with("--base=") => {
                parsed.base = Some(other.trim_start_matches("--base=").to_owned());
            }
            other if other.starts_with("--author=") => {
                parsed.author = Some(other.trim_start_matches("--author=").to_owned());
            }
            other if other.starts_with("--rubric=") => {
                parsed.rubric = Some(other.trim_start_matches("--rubric=").to_owned());
            }
            other if other.starts_with("--review-rubric=") => {
                parsed.rubric = Some(other.trim_start_matches("--review-rubric=").to_owned());
            }
            other if other.starts_with("--review-prompt=") => {
                parsed.rubric = Some(other.trim_start_matches("--review-prompt=").to_owned());
            }
            other if other.starts_with("--prompt=") => {
                parsed.prompt = Some(other.trim_start_matches("--prompt=").to_owned());
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option `{other}` for `git chat review`"));
            }
            other => {
                positionals.push(other.to_owned());
            }
        }
        i += 1;
    }

    if positionals.len() == 1 {
        let arg = &positionals[0];
        if let Some((left, right)) = arg.split_once("...") {
            parsed.base = Some(if left.is_empty() {
                "HEAD".to_owned()
            } else {
                left.to_owned()
            });
            parsed.rev = Some(if right.is_empty() {
                "HEAD".to_owned()
            } else {
                right.to_owned()
            });
            parsed.symmetric_merge_base = true;
        } else if let Some((left, right)) = arg.split_once("..") {
            parsed.base = Some(if left.is_empty() {
                "HEAD".to_owned()
            } else {
                left.to_owned()
            });
            parsed.rev = Some(if right.is_empty() {
                "HEAD".to_owned()
            } else {
                right.to_owned()
            });
        } else if parsed.rev.is_none() {
            parsed.rev = Some(arg.clone());
        } else if parsed.base.is_none() {
            parsed.base = Some(arg.clone());
        } else {
            return Err(format!("unexpected positional argument `{arg}`"));
        }
    } else if positionals.len() == 2 {
        if parsed.base.is_none() && parsed.rev.is_none() {
            parsed.base = Some(positionals[0].clone());
            parsed.rev = Some(positionals[1].clone());
        } else {
            return Err("too many positional revision arguments for `git chat review`".to_owned());
        }
    } else if positionals.len() > 2 {
        return Err("too many positional revision arguments for `git chat review` (use `--` before pathspecs)".to_owned());
    }

    if parsed.full_tree && (parsed.base.is_some() || parsed.symmetric_merge_base) {
        return Err(
            "`--full` reviews the total code in a commit and cannot be combined with `--base` or a commit range"
                .to_owned(),
        );
    }

    Ok(parsed)
}

fn build_auto_review_mcp_system_prompt(
    session: &str,
    target_oid: &str,
    base_label: &str,
    full_tree: bool,
    tools: &[ToolDefinition],
    review_rubric: Option<&str>,
) -> String {
    let tool_names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    let short_target = &target_oid[..target_oid.len().min(12)];
    let rubric_section = review_rubric
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|r| {
            format!(
                "\nReview focus rubric (prioritize evaluating the code against these criteria):\n{r}\n"
            )
        })
        .unwrap_or_default();

    if full_tree {
        return format!(
            "You are git-chat review, an automated code review assistant connected to a scoped MCP review & Git inspection server.\n\
             You are creating a FULL-CODEBASE review session `{session}` for the total code at commit `{short_target}` (NOT a diff against a previous commit).\n\
             You are initially given ONLY the commit metadata and the repository file list (with byte sizes) at `{short_target}`, NOT the file contents.\n\
             Available MCP tools: {}.\n\
             Workflow:\n\
             1. Use the MCP tools to explore and inspect the codebase systematically:\n\
                - `git_list_files` (with optional `path`, `pattern`, `limit`, `skip`) to browse or filter files in the commit tree.\n\
                - `git_grep_files` (with `query`, optional `regex`, `ignore_case`, `path`) to search across the codebase for patterns, call sites, error handling, etc.\n\
                - `git_show_file` (with `path` and optional `start_line`/`end_line`) to read files at `{short_target}`.\n\
                - `git_blame`, `git_file_history`, and `git_show_commit` for historical context when needed.\n\
             2. For each concrete bug, correctness issue, edge case, security concern, architectural flaw, or substantive improvement you find, call `review_add_comment` with:\n\
                - `path`: repository-relative POSIX path\n\
                - `start_line` (and optional `end_line`): exact 1-based line numbers from the inspected file\n\
                - `side`: `\"modified\"` (the commit's code)\n\
                - `body`: concise, actionable, well-grounded review comment\n\
                (The `session` and `rev` parameters default automatically to `{session}` and `{short_target}`.)\n\
             {rubric_section}\
             3. Avoid noisy or purely stylistic nitpicks. Only attach comments grounded in actual file contents and line numbers you inspected via MCP tools.\n\
             4. When you have finished inspecting the codebase and adding all review comments, reply with a concise overall review summary (plain text with no tool calls).",
            tool_names.join(", ")
        );
    }

    format!(
        "You are git-chat review, an automated code review assistant connected to a scoped MCP review & Git inspection server.\n\
         You are creating review session `{session}` for commit `{short_target}` compared against `{base_label}`.\n\
         You are initially given ONLY the commit metadata and the list of changed files (`--name-status` and `--stat`), NOT the file patches.\n\
         Available MCP tools: {}.\n\
         Workflow:\n\
         1. Use the MCP tools to inspect changed files as needed:\n\
            - `git_diff_patch` (with `path`) to inspect the unified diff patch of any changed file.\n\
            - `git_diff_show_file` (with `path` and `side: \"before\"` or `\"after\"`, plus optional `start_line`/`end_line`) to read the old or new version of any file.\n\
            - `git_show_file` (with `path` and optional `rev`) to read any repository file (including unchanged baseline/target files) for surrounding context.\n\
            - `git_diff_search`, `git_blame`, `git_file_history`, and `git_show_commit` for deeper context.\n\
         2. For each concrete bug, correctness issue, edge case, security concern, or substantive improvement you find, call `review_add_comment` with:\n\
            - `path`: repository-relative POSIX path\n\
            - `start_line` (and optional `end_line`): exact 1-based line numbers from the inspected file\n\
            - `side`: `\"modified\"` (new file, default) or `\"original\"` (old/base file)\n\
            - `body`: concise, actionable, well-grounded review comment\n\
            (The `session` and `rev` parameters default automatically to `{session}` and `{short_target}`.)\n\
         {rubric_section}\
         3. Avoid noisy or purely stylistic nitpicks. Only attach comments grounded in actual file contents and line numbers you inspected via MCP tools.\n\
         4. When you have finished inspecting the changes and adding all review comments, reply with a concise overall review summary (plain text with no tool calls).",
        tool_names.join(", ")
    )
}

#[allow(clippy::too_many_arguments)]
fn build_full_tree_review_initial_user_message(
    session: &str,
    target_label: &str,
    target_oid: &str,
    commit_metadata: &str,
    review_rubric: Option<&str>,
    user_hint: Option<&str>,
    file_tree_listing: &str,
    total_files: usize,
    max_bytes: usize,
) -> String {
    let short_target = &target_oid[..target_oid.len().min(12)];
    let mut user = format!(
        "## Full-Codebase Review Target\n- Session: `{session}`\n- Target commit: `{target_label}` ({short_target})\n- Mode: total code in commit ({total_files} file(s))\n\n"
    );

    if !commit_metadata.trim().is_empty() {
        user.push_str("## Commit Metadata & Message\n```\n");
        user.push_str(commit_metadata.trim());
        user.push_str("\n```\n\n");
    }

    if let Some(rubric) = review_rubric {
        if !rubric.trim().is_empty() {
            user.push_str("## Review Focus Rubric\n");
            user.push_str(rubric.trim());
            user.push_str("\n\n");
        }
    }

    if let Some(hint) = user_hint {
        if !hint.trim().is_empty() {
            user.push_str("## Review Guidance\n");
            user.push_str(hint.trim());
            user.push_str("\n\n");
        }
    }

    if file_tree_listing.trim().is_empty() {
        user.push_str("## Commit File Tree\n(no files in scope at this commit)\n\n");
    } else {
        let total_list_bytes = file_tree_listing.len();
        let (list_prefix, list_truncated) = truncate_utf8_bytes(file_tree_listing, max_bytes);
        user.push_str(&format!(
            "## Commit File Tree ({total_files} file(s), {total_list_bytes} bytes{})\n```\n{}\n```\n\n",
            if list_truncated {
                format!(", truncated to {max_bytes} bytes — use `git_list_files` to browse more")
            } else {
                String::new()
            },
            list_prefix.trim_end()
        ));
    }

    user.push_str(
        "Explore and examine the total code in this commit using `git_list_files`, `git_grep_files`, and `git_show_file`, attach inline review comments via `review_add_comment`, and provide a concise final summary when done.",
    );
    user
}

#[allow(clippy::too_many_arguments)]
fn build_auto_review_initial_user_message(
    session: &str,
    target_label: &str,
    target_oid: &str,
    base_label: &str,
    commit_metadata: &str,
    review_rubric: Option<&str>,
    user_hint: Option<&str>,
    name_status: &str,
    diff_stat: &str,
    max_bytes: usize,
) -> String {
    let short_target = &target_oid[..target_oid.len().min(12)];
    let mut user = format!(
        "## Review Target\n- Session: `{session}`\n- Target commit: `{target_label}` ({short_target})\n- Base comparison: `{base_label}`\n\n"
    );

    if !commit_metadata.trim().is_empty() {
        user.push_str("## Commit Metadata & Message\n```\n");
        user.push_str(commit_metadata.trim());
        user.push_str("\n```\n\n");
    }

    if let Some(rubric) = review_rubric {
        if !rubric.trim().is_empty() {
            user.push_str("## Review Focus Rubric\n");
            user.push_str(rubric.trim());
            user.push_str("\n\n");
        }
    }

    if let Some(hint) = user_hint {
        if !hint.trim().is_empty() {
            user.push_str("## Review Guidance\n");
            user.push_str(hint.trim());
            user.push_str("\n\n");
        }
    }

    let mut file_list = String::new();
    if !name_status.trim().is_empty() {
        file_list.push_str("=== Changed files (--name-status) ===\n");
        file_list.push_str(name_status.trim());
        file_list.push('\n');
    }
    if !diff_stat.trim().is_empty() {
        if !file_list.is_empty() {
            file_list.push('\n');
        }
        file_list.push_str("=== Diffstat (--stat) ===\n");
        file_list.push_str(diff_stat.trim());
        file_list.push('\n');
    }

    if file_list.is_empty() {
        user.push_str("## File Change List\n(no file changes between base and target)\n\n");
    } else {
        let total_list_bytes = file_list.len();
        let (list_prefix, list_truncated) = truncate_utf8_bytes(&file_list, max_bytes);
        user.push_str(&format!(
            "## File Change List ({} bytes{})\n```\n{}\n```\n\n",
            total_list_bytes,
            if list_truncated {
                format!(", truncated to {max_bytes} bytes — use `git_diff_stat` to inspect more")
            } else {
                String::new()
            },
            list_prefix.trim_end()
        ));
    }

    user.push_str(
        "Examine the changed files (patches, old/new file versions, and any needed surrounding code) using the MCP tools, attach inline review comments via `review_add_comment`, and provide a concise final summary when done.",
    );
    user
}

#[allow(clippy::too_many_arguments)]
async fn run_auto_review_mcp_loop(
    model: &dyn ChatModel,
    repo_dir: PathBuf,
    review_scope: AutoReviewScope,
    base_label: String,
    review_rubric: Option<String>,
    initial_user_message: String,
    max_bytes: usize,
) -> Result<String, CommitLoopError> {
    let session = review_scope.session.clone();
    let target_oid = review_scope.target_oid.clone();
    let full_tree = review_scope.full_tree;
    let mut mcp = McpLogClient::connect_toolset(repo_dir, McpToolset::AutoReview(review_scope))
        .await
        .map_err(|e| CommitLoopError::Other(format!("failed to start review MCP server: {e}")))?;
    let tools = mcp
        .list_tools()
        .await
        .map_err(|e| CommitLoopError::Other(format!("failed to list MCP tools: {e}")))?;

    let system_prompt = build_auto_review_mcp_system_prompt(
        &session,
        &target_oid,
        &base_label,
        full_tree,
        &tools,
        review_rubric.as_deref(),
    );
    let mut messages = vec![
        ToolChatMessage::System {
            content: system_prompt,
        },
        ToolChatMessage::User {
            content: initial_user_message,
        },
    ];

    let history_budget = max_bytes.saturating_mul(4).max(65_536);

    for _round in 0..MAX_REVIEW_MCP_TOOL_ROUNDS {
        let resp = model
            .chat_with_tools(ToolChatRequest {
                messages: messages.clone(),
                tools: tools.clone(),
                temperature: 0.2,
            })
            .await
            .map_err(CommitLoopError::Llm)?;

        if resp.tool_calls.is_empty() {
            return Ok(resp.content);
        }

        let calls = resp.tool_calls.clone();
        messages.push(ToolChatMessage::Assistant {
            content: resp.content,
            tool_calls: calls.clone(),
        });

        for call in calls {
            eprintln!("[mcp] calling {}({})", call.name, call.arguments);
            let res = match mcp.call_tool(&call.name, call.arguments).await {
                Ok(r) => r,
                Err(err) => crate::mcp_log::McpToolCallResult {
                    text: format!("MCP tool invocation error: {err}"),
                    is_error: true,
                },
            };
            messages.push(ToolChatMessage::ToolResult {
                tool_call_id: call.id,
                tool_name: call.name,
                content: res.text,
                is_error: res.is_error,
            });
        }

        trim_tool_chat_history(&mut messages, history_budget);
    }

    Err(CommitLoopError::Other(format!(
        "exceeded maximum MCP tool rounds ({MAX_REVIEW_MCP_TOOL_ROUNDS}) during review"
    )))
}

fn run_chat_review(
    inv: &ChatInvocation,
    cwd: &Path,
    default_model: Option<&str>,
    default_review_rubric: Option<&str>,
    max_bytes: usize,
    usage_tracker: &Arc<UsageTracker>,
) -> i32 {
    let parsed = match parse_chat_review_args(&inv.git_args[1..]) {
        Ok(p) => p,
        Err(msg) => {
            eprintln!("error: {msg}");
            return EXIT_USAGE_OR_CONFIG;
        }
    };

    if parsed.help {
        let _ = write_stdout(
            "git-chat review — create a new code review using an MCP-interactive LLM session\n\n\
             Usage:\n  \
               git chat [CHAT_OPTIONS] review [REVIEW_OPTIONS] [[BASE] TARGET | BASE..TARGET | BASE...TARGET] [-- <PATHSPECS>...]\n\n\
             Review Options:\n  \
               -s, --session <NAME>         Name for the new review session (default: auto-generated `review-<short-oid>`)\n  \
               -r, --rev, --head <R>        Target commit to review and annotate (default: HEAD)\n  \
               -b, --base <R>               Base commit to compare against (default: <TARGET>^1)\n      \
               --full, --tree               Review the total code in <TARGET> instead of a diff against a base commit\n      \
               --rubric, --review-rubric <TEXT>  Focus rubric directing what the review evaluates\n      \
                                            (overrides git config `untangle.reviewRubric` / `review.rubric`)\n  \
               -p, --prompt <TEXT>          Additional per-review guidance\n      \
               --author <NAME>              Author name for review comments (default: git user.name)\n\n\
             Defaults to reviewing HEAD against HEAD^1 (or total code at HEAD with --full). Warns if the\n\
             working tree is not clean since review annotations are attached to the committed revision.\n",
        );
        return EXIT_OK;
    }

    let effective_rubric = parsed
        .rubric
        .clone()
        .or_else(|| inv.review_rubric.clone())
        .or_else(|| default_review_rubric.map(str::to_owned))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let effective_hint = parsed.prompt.as_deref().or(inv.prompt.as_deref());

    let target_label = parsed.rev.clone().unwrap_or_else(|| "HEAD".to_owned());
    let target_oid = match run_git_capture_owned(
        cwd,
        &[
            "rev-parse".to_owned(),
            "--verify".to_owned(),
            format!("{target_label}^{{commit}}"),
        ],
    ) {
        Ok(s) => s.trim().to_owned(),
        Err(msg) => {
            eprintln!("error: failed to resolve target commit `{target_label}`: {msg}");
            return EXIT_PRECONDITION;
        }
    };

    let (base_oid, base_label) = if parsed.full_tree {
        (EMPTY_TREE_OID.to_owned(), "full tree".to_owned())
    } else if parsed.symmetric_merge_base {
        let left = parsed.base.as_deref().unwrap_or("HEAD");
        match run_git_capture_owned(
            cwd,
            &["merge-base".to_owned(), left.to_owned(), target_oid.clone()],
        ) {
            Ok(mb) => {
                let mb = mb.trim().to_owned();
                let short_mb = &mb[..mb.len().min(10)];
                (
                    mb.clone(),
                    format!("merge-base({left}, {target_label}) [{short_mb}]"),
                )
            }
            Err(msg) => {
                eprintln!(
                    "error: failed to compute merge-base for `{left}...{target_label}`: {msg}"
                );
                return EXIT_PRECONDITION;
            }
        }
    } else if let Some(ref base_expr) = parsed.base {
        if base_expr == EMPTY_TREE_OID {
            (EMPTY_TREE_OID.to_owned(), "empty tree".to_owned())
        } else {
            match run_git_capture_owned(
                cwd,
                &[
                    "rev-parse".to_owned(),
                    "--verify".to_owned(),
                    format!("{base_expr}^{{commit}}"),
                ],
            ) {
                Ok(oid) => (oid.trim().to_owned(), base_expr.clone()),
                Err(msg) => {
                    eprintln!("error: failed to resolve base revision `{base_expr}`: {msg}");
                    return EXIT_PRECONDITION;
                }
            }
        }
    } else {
        let default_parent = format!("{target_label}^1");
        match run_git_capture_owned(
            cwd,
            &[
                "rev-parse".to_owned(),
                "--verify".to_owned(),
                format!("{target_oid}^1^{{commit}}"),
            ],
        ) {
            Ok(oid) => (oid.trim().to_owned(), default_parent),
            Err(_) => (
                EMPTY_TREE_OID.to_owned(),
                "empty tree (root commit)".to_owned(),
            ),
        }
    };

    // Warn if the working tree is not clean, since review annotations attach to the committed revision.
    if let Some(porcelain) = run_git_capture_text(cwd, &["status", "--porcelain"]) {
        if !porcelain.trim().is_empty() {
            let short_target = &target_oid[..target_oid.len().min(12)];
            eprintln!(
                "warning: working tree is not clean; uncommitted changes will not be included in this review \
                 because review annotations are attached to commit {short_target}."
            );
        }
    }

    let diff_scope = DiffScope {
        command_display: format!("git diff {base_label} {target_label}"),
        cached: false,
        merge_base: false,
        revs: vec![base_oid.clone(), target_oid.clone()],
        diff_flags: Vec::new(),
        pathspecs: parsed.pathspecs.clone(),
        user_requested_summary_only: false,
    };

    let (name_status, diff_stat, tree_listing, total_tree_files) = if parsed.full_tree {
        let mut ls_args = vec![
            "ls-tree".to_owned(),
            "-r".to_owned(),
            "--long".to_owned(),
            target_oid.clone(),
        ];
        if !parsed.pathspecs.is_empty() {
            ls_args.push("--".to_owned());
            ls_args.extend(parsed.pathspecs.iter().cloned());
        }
        let raw_tree = match run_git_capture_owned(cwd, &ls_args) {
            Ok(s) => s,
            Err(msg) => {
                eprintln!("error: {msg}");
                return EXIT_PRECONDITION;
            }
        };
        let mut formatted = String::new();
        let mut count = 0usize;
        for line in raw_tree.lines() {
            let Some((meta, path)) = line.split_once('\t') else {
                continue;
            };
            let size = meta.split_whitespace().nth(3).unwrap_or("-");
            formatted.push_str(&format!("{size:>8}  {path}\n"));
            count += 1;
        }
        (String::new(), String::new(), formatted, count)
    } else {
        let mut name_status_args = diff_scope.diff_base_args();
        name_status_args.insert(1, "--name-status".to_owned());
        if let Err(msg) = diff_scope.append_scoped_path(&mut name_status_args, None) {
            eprintln!("error: {msg}");
            return EXIT_PRECONDITION;
        }

        let mut stat_args = diff_scope.diff_base_args();
        stat_args.insert(1, "--stat".to_owned());
        if let Err(msg) = diff_scope.append_scoped_path(&mut stat_args, None) {
            eprintln!("error: {msg}");
            return EXIT_PRECONDITION;
        }

        let ns = match run_git_capture_owned(cwd, &name_status_args) {
            Ok(s) => s,
            Err(msg) => {
                eprintln!("error: {msg}");
                return EXIT_PRECONDITION;
            }
        };
        let ds = match run_git_capture_owned(cwd, &stat_args) {
            Ok(s) => s,
            Err(msg) => {
                eprintln!("error: {msg}");
                return EXIT_PRECONDITION;
            }
        };
        (ns, ds, String::new(), 0)
    };

    let commit_metadata = run_git_capture_text(
        cwd,
        &[
            "show",
            "-s",
            "--date=iso-strict",
            "--format=commit: %H%nauthor: %an <%ae>%ndate: %ad%n%n%B",
            &target_oid,
        ],
    )
    .unwrap_or_default();

    if inv.no_chat {
        let preview_session = parsed
            .session
            .as_deref()
            .unwrap_or("(new auto-generated session)");
        let preview = if parsed.full_tree {
            build_full_tree_review_initial_user_message(
                preview_session,
                &target_label,
                &target_oid,
                &commit_metadata,
                effective_rubric.as_deref(),
                effective_hint,
                &tree_listing,
                total_tree_files,
                max_bytes,
            )
        } else {
            build_auto_review_initial_user_message(
                preview_session,
                &target_label,
                &target_oid,
                &base_label,
                &commit_metadata,
                effective_rubric.as_deref(),
                effective_hint,
                &name_status,
                &diff_stat,
                max_bytes,
            )
        };
        let _ = write_stdout(&format!("{preview}\n"));
        return EXIT_OK;
    }

    let model_opt = match build_chat_model(inv, default_model, usage_tracker) {
        Ok(m) => m,
        Err(msg) => {
            eprintln!("error: {msg}");
            return EXIT_USAGE_OR_CONFIG;
        }
    };
    let Some(model) = model_opt else {
        eprintln!(
            "error: `git chat review` requires an LLM model (set --model <provider::id> or `git config untangle.model ...`)"
        );
        return EXIT_USAGE_OR_CONFIG;
    };

    let (session, ref_name) =
        match init_new_review_session(cwd, parsed.session.as_deref(), &target_oid) {
            Ok(v) => v,
            Err(msg) => {
                eprintln!("error: failed to initialize review session: {msg}");
                return EXIT_PRECONDITION;
            }
        };

    let short_target = &target_oid[..target_oid.len().min(12)];
    if parsed.full_tree {
        eprintln!(
            "[git-chat review] Starting full-codebase review session `{session}` on {short_target} ({total_tree_files} file(s))..."
        );
    } else {
        eprintln!(
            "[git-chat review] Starting review session `{session}` on {short_target} (vs {base_label})..."
        );
    }

    let initial_user_message = if parsed.full_tree {
        build_full_tree_review_initial_user_message(
            &session,
            &target_label,
            &target_oid,
            &commit_metadata,
            effective_rubric.as_deref(),
            effective_hint,
            &tree_listing,
            total_tree_files,
            max_bytes,
        )
    } else {
        build_auto_review_initial_user_message(
            &session,
            &target_label,
            &target_oid,
            &base_label,
            &commit_metadata,
            effective_rubric.as_deref(),
            effective_hint,
            &name_status,
            &diff_stat,
            max_bytes,
        )
    };

    let auto_scope = AutoReviewScope {
        session: session.clone(),
        target_oid: target_oid.clone(),
        base_rev: base_oid,
        diff: diff_scope,
        default_author: parsed.author,
        full_tree: parsed.full_tree,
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

    let summary = match rt.block_on(run_auto_review_mcp_loop(
        model.as_ref(),
        cwd.to_path_buf(),
        auto_scope,
        base_label,
        effective_rubric,
        initial_user_message,
        max_bytes,
    )) {
        Ok(s) => s,
        Err(CommitLoopError::Llm(err)) => {
            eprintln!("error: review session failed: {err}");
            if let Some(hint) = err.diagnostic_hint() {
                eprintln!("hint: {hint}");
            }
            return if err.is_fatal_config_or_auth() {
                EXIT_USAGE_OR_CONFIG
            } else {
                EXIT_PRECONDITION
            };
        }
        Err(CommitLoopError::Other(msg)) => {
            eprintln!("error: {msg}");
            return EXIT_PRECONDITION;
        }
    };

    if !summary.trim().is_empty() {
        let _ = write_stdout(&format!("{}\n", summary.trim()));
    }

    let comment_count = count_review_session_comments(cwd, &session);
    eprintln!(
        "[git-chat review] Completed review session `{session}` on {short_target} ({comment_count} comment(s) stored in {ref_name})."
    );

    EXIT_OK
}

async fn run_mcp_log_chat_loop(
    model: &dyn ChatModel,
    repo_dir: PathBuf,
    captured: CapturedGitOutput,
    max_bytes: usize,
    inv: &ChatInvocation,
) -> i32 {
    let tools_preview = crate::mcp_log::mcp_tool_schemas();
    let tool_names: Vec<&str> = tools_preview
        .iter()
        .filter_map(|t| t.get("name").and_then(serde_json::Value::as_str))
        .collect();
    let system_prompt = format!(
        "You are git-chat, an interactive Git revision-history assistant connected to an MCP tool server. \
         You have access to these read-only Git history MCP tools: {}. \
         Use these tools actively to navigate commit history, paginate logs, search messages or code changes (pickaxe -S/-G), \
         inspect commits and diffs, follow file histories across renames, view blame or files at past revisions, check branch/tag ancestry, \
         and inspect Git notes (including `refs/notes/commits`, `refs/notes/mcs`, and other workflow metadata via `git_list_notes` / `git_show_notes`). \
         Ground your answers in actual tool results and cite commit hashes and file paths accurately.",
        tool_names.join(", ")
    );
    let initial_context = format!(
        "Initial command executed: `{}` (exit {})\nCaptured output ({} bytes{}):\n```\n{}\n```",
        captured.command_display,
        captured.exit_code,
        captured.total_bytes,
        if captured.truncated {
            format!(", truncated to {max_bytes} bytes")
        } else {
            String::new()
        },
        captured.context_text
    );
    let summary = format!(
        "`{}` — {} bytes captured (limit: {} bytes, truncated: {})",
        captured.command_display, captured.total_bytes, max_bytes, captured.truncated
    );

    run_mcp_chat_loop(
        model,
        repo_dir,
        McpToolset::Log,
        "git-chat log",
        system_prompt,
        initial_context,
        summary,
        max_bytes,
        inv,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_mcp_chat_loop(
    model: &dyn ChatModel,
    repo_dir: PathBuf,
    toolset: McpToolset,
    session_label: &str,
    system_prompt: String,
    initial_context: String,
    context_summary: String,
    max_bytes: usize,
    inv: &ChatInvocation,
) -> i32 {
    let server_name = toolset.server_name();
    let mut mcp = match McpLogClient::connect_toolset(repo_dir, toolset).await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: failed to start MCP server `{server_name}`: {e}");
            return EXIT_PRECONDITION;
        }
    };
    let tools = match mcp.list_tools().await {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: failed to list MCP tools: {e}");
            return EXIT_PRECONDITION;
        }
    };

    let mut messages = vec![
        ToolChatMessage::System {
            content: system_prompt,
        },
        ToolChatMessage::User {
            content: initial_context,
        },
    ];
    let interactive_tty = io::stdin().is_terminal() && io::stderr().is_terminal();

    if let Some(ref initial_q) = inv.prompt {
        messages.push(ToolChatMessage::User {
            content: initial_q.clone(),
        });
        match run_tool_agent_turn(model, &mut mcp, &tools, &mut messages).await {
            Ok(reply) => {
                let _ = write_stdout(&format!("{reply}\n"));
            }
            Err(e) => {
                eprintln!("error: {e}");
                return EXIT_PRECONDITION;
            }
        }
        if inv.one_shot || !interactive_tty {
            return EXIT_OK;
        }
    }

    let (srv_name, srv_ver) = mcp.server_info();
    eprintln!(
        "\n[{session_label}] MCP server `{srv_name}` v{srv_ver} connected ({} tool{}). \
         Type a request, use /tools or /tool <name> [json], or /quit to exit.",
        tools.len(),
        if tools.len() == 1 { "" } else { "s" }
    );

    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut line = String::new();

    loop {
        if interactive_tty {
            let _ = write!(io::stderr(), "{session_label}> ");
            let _ = io::stderr().flush();
        }
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                eprintln!("error reading stdin: {e}");
                break;
            }
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match trimmed {
            "/quit" | "/exit" | "quit" | "exit" => break,
            "/tools" => {
                for t in &tools {
                    eprintln!("  - {}: {}", t.name, t.description);
                }
                continue;
            }
            "/context" => {
                let (sn, sv) = mcp.server_info();
                eprintln!(
                    "[{session_label}] {context_summary}; MCP server: {sn} v{sv} ({} tools)",
                    tools.len()
                );
                continue;
            }
            _ => {}
        }

        if let Some(rest) = trimmed.strip_prefix("/tool ") {
            let rest = rest.trim();
            let (name, json_str) = match rest.split_once(char::is_whitespace) {
                Some((n, a)) => (n.trim(), a.trim()),
                None => (rest, "{}"),
            };
            let args_val: serde_json::Value = match serde_json::from_str(json_str) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("error: invalid JSON arguments for /tool {name}: {e}");
                    continue;
                }
            };
            match mcp.call_tool(name, args_val).await {
                Ok(res) => {
                    let _ = write_stdout(&format!("{}\n", res.text));
                }
                Err(e) => {
                    eprintln!("error: MCP tool call failed: {e}");
                }
            }
            continue;
        }

        messages.push(ToolChatMessage::User {
            content: trimmed.to_owned(),
        });
        trim_tool_chat_history(&mut messages, max_bytes.saturating_mul(2));

        match run_tool_agent_turn(model, &mut mcp, &tools, &mut messages).await {
            Ok(reply) => {
                let _ = write_stdout(&format!("{reply}\n"));
            }
            Err(e) => {
                eprintln!("error: {e}");
                return EXIT_PRECONDITION;
            }
        }
    }

    EXIT_OK
}

async fn run_chat_loop(
    model: &dyn ChatModel,
    captured: CapturedGitOutput,
    max_bytes: usize,
    inv: &ChatInvocation,
) -> i32 {
    let mut messages = build_initial_chat_messages(&captured, max_bytes);
    let interactive_tty = io::stdin().is_terminal() && io::stderr().is_terminal();

    if let Some(ref initial_q) = inv.prompt {
        messages.push(ChatMessage {
            role: ChatRole::User,
            content: initial_q.clone(),
        });
        match model
            .chat(ChatRequest {
                messages: messages.clone(),
                temperature: 0.2,
            })
            .await
        {
            Ok(reply) => {
                let _ = write_stdout(&format!("{reply}\n"));
                messages.push(ChatMessage {
                    role: ChatRole::Assistant,
                    content: reply,
                });
            }
            Err(e) => {
                eprintln!("error: chat request failed: {e}");
                return EXIT_PRECONDITION;
            }
        }
        if inv.one_shot || !interactive_tty {
            return EXIT_OK;
        }
    }

    eprintln!(
        "\n[git-chat] Context: {} bytes from `{}` (limit: {} bytes{}). Ask a question, or type /quit to exit.",
        captured.total_bytes,
        captured.command_display,
        max_bytes,
        if captured.truncated { ", truncated" } else { "" }
    );

    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut line = String::new();

    loop {
        if interactive_tty {
            let _ = write!(io::stderr(), "git-chat> ");
            let _ = io::stderr().flush();
        }
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break, // EOF
            Ok(_) => {}
            Err(e) => {
                eprintln!("error reading stdin: {e}");
                break;
            }
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match trimmed {
            "/quit" | "/exit" | "quit" | "exit" => break,
            "/context" => {
                eprintln!(
                    "[git-chat] `{}` — {} bytes captured (limit: {} bytes, truncated: {})",
                    captured.command_display, captured.total_bytes, max_bytes, captured.truncated
                );
                continue;
            }
            _ => {}
        }

        messages.push(ChatMessage {
            role: ChatRole::User,
            content: trimmed.to_owned(),
        });
        trim_chat_history(&mut messages, max_bytes);

        match model
            .chat(ChatRequest {
                messages: messages.clone(),
                temperature: 0.2,
            })
            .await
        {
            Ok(reply) => {
                let _ = write_stdout(&format!("{reply}\n"));
                messages.push(ChatMessage {
                    role: ChatRole::Assistant,
                    content: reply,
                });
            }
            Err(e) => {
                eprintln!("error: chat request failed: {e}");
                return EXIT_PRECONDITION;
            }
        }
    }

    EXIT_OK
}
