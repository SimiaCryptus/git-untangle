use std::path::Path;
use std::process::Command;

use commit_untangle_git::tempdir::TempDir;
use serde_json::{json, Value};

use crate::config::resolve_chat_defaults;
use crate::mcp_diff::{execute_diff_tool, mcp_diff_tool_schemas, DiffScope};
use crate::mcp_log::{cap_output, clamp_max_bytes, tool_git_show_file, McpToolCallResult};

pub const MCP_COMMIT_SERVER_NAME: &str = "git-chat-commit-mcp";

/// Scoped configuration for a `git chat commit` MCP session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitScope {
    /// Diff scope representing the exact pending changes to be committed.
    pub diff: DiffScope,
    /// Baseline revision for reading pre-change repository files (e.g. `HEAD`, `HEAD~1`, or empty tree).
    pub baseline_rev: String,
    /// Additional `git commit` arguments to pass when executing the commit directly from MCP.
    pub commit_args: Vec<String>,
    /// When true, the `commit` tool validates and accepts the message without running `git commit`.
    pub dry_run: bool,
    /// When true, `commit` validates & returns the formatted message so the caller (`git chat commit`)
    /// can execute `git commit` with full inherited TTY/stdin/stdout/stderr.
    pub defer_execution: bool,
}

impl CommitScope {
    pub fn new(
        diff: DiffScope,
        baseline_rev: String,
        commit_args: Vec<String>,
        dry_run: bool,
        defer_execution: bool,
    ) -> Self {
        Self {
            diff,
            baseline_rev,
            commit_args,
            dry_run,
            defer_execution,
        }
    }
}

/// Formats a commit message from the `commit` MCP tool arguments.
///
/// Accepts `subject` + optional `body`, or a full `message` / `description` string.
pub fn format_commit_tool_message(args: &Value) -> Result<String, String> {
    let raw_subject = args
        .get("subject")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw_body = args
        .get("body")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let raw_full = args
        .get("message")
        .or_else(|| args.get("description"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(subj) = raw_subject {
        let subject = subj
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim()
            .trim_end_matches('.');
        if subject.is_empty() {
            return Err("commit `subject` must not be empty".to_owned());
        }
        // If `body` was omitted but `description`/`message` was provided alongside `subject`, use it as body.
        let body = if !raw_body.is_empty() {
            raw_body
        } else if let Some(desc) = args
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            desc
        } else {
            ""
        };
        return if body.is_empty() {
            Ok(format!("{subject}\n"))
        } else {
            Ok(format!("{subject}\n\n{body}\n"))
        };
    }

    if let Some(full) = raw_full {
        let mut lines = full.lines();
        let first = lines
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim()
            .trim_end_matches('.');
        if first.is_empty() {
            return Err("commit message must not be empty".to_owned());
        }
        let rest: Vec<&str> = lines.collect();
        let body = rest.join("\n");
        let body = body.trim();
        return if body.is_empty() {
            Ok(format!("{first}\n"))
        } else {
            Ok(format!("{first}\n\n{body}\n"))
        };
    }

    Err("missing required commit description (provide `subject` with optional `body`, or `description`/`message`)".to_owned())
}

/// Returns the MCP tool schemas exposed by the `git chat commit` server.
pub fn mcp_commit_tool_schemas() -> Vec<Value> {
    let mut tools: Vec<Value> = mcp_diff_tool_schemas()
        .into_iter()
        .filter(|t| {
            // Exclude `git_diff_commits` (not relevant for uncommitted staged/worktree changes).
            t.get("name").and_then(Value::as_str) != Some("git_diff_commits")
        })
        .collect();

    tools.push(json!({
        "name": "git_show_file",
        "description": "Read any repository file at a baseline revision (defaults to the commit's baseline revision, e.g. HEAD or HEAD~1), optionally sliced by line range. Useful for inspecting baseline callers, types, or surrounding code outside the changed files.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Repository-relative file path." },
                "rev": { "type": "string", "description": "Optional revision override (defaults to the commit's baseline revision)." },
                "start_line": { "type": "integer", "description": "1-based start line number (optional)." },
                "end_line": { "type": "integer", "description": "1-based end line number (optional)." },
                "max_bytes": { "type": "integer", "description": "Maximum output bytes (default 16384, max 65536)." }
            },
            "required": ["path"]
        }
    }));

    tools.push(json!({
        "name": "commit_get_prompt",
        "description": "Read the effective commit description prompt configured via Git config (`untangle.commitPrompt`, `chat.commitPrompt`), XDG config, or environment variables.",
        "inputSchema": {
            "type": "object",
            "properties": {}
        }
    }));

    tools.push(json!({
        "name": "commit",
        "description": "Finalize and create the Git commit with the given commit description once you have finished examining the changes.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "subject": {
                    "type": "string",
                    "description": "Concise imperative commit subject line (<= 72 characters, no trailing period)."
                },
                "body": {
                    "type": "string",
                    "description": "Optional commit description/body explaining what changed and why (omit or leave empty if the subject alone is self-explanatory)."
                },
                "description": {
                    "type": "string",
                    "description": "Optional full commit description (alternative to providing subject and body separately)."
                }
            },
            "required": ["subject"]
        }
    }));

    tools
}

/// Executes a single `git chat commit` MCP tool synchronously.
pub fn execute_commit_tool(
    repo_dir: &Path,
    scope: &CommitScope,
    name: &str,
    args: &Value,
) -> McpToolCallResult {
    match name {
        "commit" => execute_commit_action(repo_dir, scope, args),
        "commit_get_prompt" => match resolve_chat_defaults(repo_dir) {
            Ok(defaults) => McpToolCallResult {
                text: serde_json::to_string_pretty(&json!({
                    "commitPrompt": defaults.commit_prompt,
                    "configured": defaults.commit_prompt.is_some(),
                    "configKeys": ["untangle.commitPrompt", "chat.commitPrompt"],
                }))
                .unwrap_or_else(|_| "{}".to_owned()),
                is_error: false,
            },
            Err(err) => McpToolCallResult {
                text: format!("error: {err}"),
                is_error: true,
            },
        },
        "git_show_file" => {
            let mut merged = args.clone();
            if merged
                .get("rev")
                .and_then(Value::as_str)
                .map(|s| s.trim().is_empty())
                .unwrap_or(true)
            {
                if let Some(obj) = merged.as_object_mut() {
                    obj.insert("rev".to_owned(), Value::String(scope.baseline_rev.clone()));
                }
            }
            match tool_git_show_file(repo_dir, &merged) {
                Ok(text) => McpToolCallResult {
                    text,
                    is_error: false,
                },
                Err(err) => McpToolCallResult {
                    text: format!("error: {err}"),
                    is_error: true,
                },
            }
        }
        other => execute_diff_tool(repo_dir, &scope.diff, other, args),
    }
}

fn execute_commit_action(repo_dir: &Path, scope: &CommitScope, args: &Value) -> McpToolCallResult {
    let formatted = match format_commit_tool_message(args) {
        Ok(m) => m,
        Err(err) => {
            return McpToolCallResult {
                text: format!("error: {err}"),
                is_error: true,
            };
        }
    };

    if scope.dry_run {
        return McpToolCallResult {
            text: format!("Dry run: commit message accepted.\n\n{formatted}"),
            is_error: false,
        };
    }

    if scope.defer_execution {
        return McpToolCallResult {
            text: format!("Commit message accepted.\n\n{formatted}"),
            is_error: false,
        };
    }

    // Standalone MCP server execution path: run `git commit -F <tmp> ...` directly.
    let tmp_dir = match TempDir::new("git-chat-commit-mcp") {
        Ok(d) => d,
        Err(e) => {
            return McpToolCallResult {
                text: format!("error: failed to create temporary directory: {e}"),
                is_error: true,
            };
        }
    };
    let msg_path = tmp_dir.path().join("COMMIT_MSG");
    if let Err(e) = std::fs::write(&msg_path, formatted.as_bytes()) {
        return McpToolCallResult {
            text: format!("error: failed to write commit message: {e}"),
            is_error: true,
        };
    }

    let mut cmd_args: Vec<String> = Vec::with_capacity(scope.commit_args.len() + 3);
    cmd_args.push("commit".to_owned());
    cmd_args.push("-F".to_owned());
    cmd_args.push(msg_path.to_string_lossy().into_owned());
    cmd_args.extend(scope.commit_args.iter().cloned());

    let max_bytes = clamp_max_bytes(args);
    match Command::new("git")
        .current_dir(repo_dir)
        .args(&cmd_args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .output()
    {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            let mut combined = String::new();
            if !stdout.is_empty() {
                combined.push_str(&stdout);
            }
            if !stderr.is_empty() {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&stderr);
            }
            if out.status.success() {
                McpToolCallResult {
                    text: cap_output(combined.trim(), max_bytes),
                    is_error: false,
                }
            } else {
                McpToolCallResult {
                    text: format!(
                        "error: git commit failed (exit {:?}): {}",
                        out.status.code(),
                        cap_output(combined.trim(), max_bytes)
                    ),
                    is_error: true,
                }
            }
        }
        Err(e) => McpToolCallResult {
            text: format!("error: failed to execute `git commit`: {e}"),
            is_error: true,
        },
    }
}
