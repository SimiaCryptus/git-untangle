use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

use crate::chat::truncate_utf8_bytes;
use crate::mcp_log::McpToolCallResult;

pub const MCP_GIT_SERVER_NAME: &str = "git-chat-dispatch-mcp";
const DEFAULT_MAX_BYTES: usize = 16_384;
const MAX_MAX_BYTES: usize = 65_536;
const MIN_MAX_BYTES: usize = 512;

/// Returns the MCP tool schema for the general `git chat` command-dispatch server.
pub fn mcp_git_tool_schemas() -> Vec<Value> {
    vec![json!({
        "name": "git_run",
        "description": "Execute a Git command in the current repository (e.g. ['status', '-s'], ['branch', '-a'], ['diff', '--stat'], ['switch', '-c', 'feat/x'], ['add', 'file.rs'], ['stash', 'list']). Arguments are passed directly to `git` without shell interpolation.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "args": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Arguments passed directly to `git` (excluding the leading `git`). Example: [\"status\", \"--short\", \"--branch\"]."
                },
                "max_bytes": {
                    "type": "integer",
                    "description": "Maximum combined output bytes to return (default 16384, max 65536)."
                }
            },
            "required": ["args"]
        }
    })]
}

/// Executes a tool from the general Git-dispatch MCP toolset.
pub fn execute_git_dispatch_tool(repo_dir: &Path, name: &str, args: &Value) -> McpToolCallResult {
    match name {
        "git_run" => match tool_git_run(repo_dir, args) {
            Ok((text, is_error)) => McpToolCallResult { text, is_error },
            Err(err) => McpToolCallResult {
                text: format!("error: {err}"),
                is_error: true,
            },
        },
        other => McpToolCallResult {
            text: format!("error: unknown MCP tool `{other}`"),
            is_error: true,
        },
    }
}

fn tool_git_run(repo_dir: &Path, args: &Value) -> Result<(String, bool), String> {
    let arr = args
        .get("args")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing required array parameter `args`".to_owned())?;
    if arr.is_empty() {
        return Err("`args` must contain at least one git subcommand or flag".to_owned());
    }

    let mut git_args = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| "every element of `args` must be a string".to_owned())?;
        git_args.push(s.to_owned());
    }

    // Prevent recursive invocation of `git chat`.
    if git_args.first().map(String::as_str) == Some("chat") {
        return Err("refusing recursive `git chat` invocation inside `git_run`".to_owned());
    }

    let max_bytes = args
        .get("max_bytes")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(MIN_MAX_BYTES, MAX_MAX_BYTES))
        .unwrap_or(DEFAULT_MAX_BYTES);

    let output = Command::new("git")
        .current_dir(repo_dir)
        .args(&git_args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .output()
        .map_err(|e| format!("failed to execute `git`: {e}"))?;

    let exit_code = output.status.code().unwrap_or(1);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    let mut combined = format!("$ git {}\nexit_code: {exit_code}\n", git_args.join(" "));
    if !stdout.is_empty() {
        combined.push_str(&stdout);
        if !combined.ends_with('\n') {
            combined.push('\n');
        }
    }
    if !stderr.is_empty() {
        combined.push_str("--- stderr ---\n");
        combined.push_str(&stderr);
        if !combined.ends_with('\n') {
            combined.push('\n');
        }
    }
    if stdout.is_empty() && stderr.is_empty() {
        combined.push_str("(no output)\n");
    }

    let (prefix, truncated) = truncate_utf8_bytes(&combined, max_bytes);
    let text = if truncated {
        format!(
            "{prefix}\n[... output truncated at {max_bytes} bytes; total {} bytes ...]",
            combined.len()
        )
    } else {
        combined
    };

    Ok((text, !output.status.success()))
}
