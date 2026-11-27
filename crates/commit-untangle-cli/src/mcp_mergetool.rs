use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};

use crate::chat::truncate_utf8_bytes;
use crate::mcp_log::McpToolCallResult;

pub const MCP_MERGETOOL_SERVER_NAME: &str = "git-chat-mergetool-mcp";
const DEFAULT_MAX_BYTES: usize = 16_384;
const MAX_MAX_BYTES: usize = 65_536;
const MIN_MAX_BYTES: usize = 512;

/// Returns the MCP tool schemas exposed by the merge-conflict resolution server.
pub fn mcp_mergetool_schemas() -> Vec<Value> {
    vec![
        json!({
            "name": "git_list_conflicts",
            "description": "List all currently unmerged/conflicted files with their porcelain conflict codes (UU, AA, DU, UD, etc.) and active merge/rebase/cherry-pick state.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "git_inspect_conflict",
            "description": "Inspect a conflicted file in the working tree with line numbers, conflict marker hunk locations, and available 3-way stages (base/ours/theirs).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Repository-relative path of the conflicted file." },
                    "start_line": { "type": "integer", "description": "Optional 1-based start line." },
                    "end_line": { "type": "integer", "description": "Optional 1-based end line." },
                    "max_bytes": { "type": "integer", "description": "Maximum output bytes (default 16384, max 65536)." }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "git_show_conflict_stage",
            "description": "Read the exact contents of a conflicted file at a specific merge stage: 'base' (:1:), 'ours' (:2:), 'theirs' (:3:), or 'working'.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Repository-relative path of the conflicted file." },
                    "stage": {
                        "type": "string",
                        "enum": ["base", "ours", "theirs", "working"],
                        "description": "Merge stage to inspect."
                    },
                    "start_line": { "type": "integer", "description": "Optional 1-based start line." },
                    "end_line": { "type": "integer", "description": "Optional 1-based end line." },
                    "max_bytes": { "type": "integer", "description": "Maximum output bytes (default 16384, max 65536)." }
                },
                "required": ["path", "stage"]
            }
        }),
        json!({
            "name": "git_conflict_diff",
            "description": "Compare merge stages for a conflicted file to see what each side changed relative to the common ancestor.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Repository-relative path of the conflicted file." },
                    "mode": {
                        "type": "string",
                        "enum": ["combined", "base_to_ours", "base_to_theirs", "ours_to_theirs"],
                        "description": "Diff mode (default: 'combined')."
                    },
                    "max_bytes": { "type": "integer", "description": "Maximum output bytes (default 16384, max 65536)." }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "git_resolve_file",
            "description": "Write the resolved content to a conflicted file in the working tree, verify no conflict markers remain, and stage it with `git add` (by default).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Repository-relative path of the file to resolve." },
                    "content": { "type": "string", "description": "Full resolved file contents to write." },
                    "stage": { "type": "boolean", "description": "Whether to stage the resolved file via `git add` (default true)." },
                    "allow_markers": { "type": "boolean", "description": "Allow writing content that still contains conflict marker strings (default false)." }
                },
                "required": ["path", "content"]
            }
        }),
        json!({
            "name": "git_choose_side",
            "description": "Resolve a conflicted file by taking 'ours', taking 'theirs', or deleting it ('delete'), and staging the result.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Repository-relative path of the conflicted file." },
                    "side": {
                        "type": "string",
                        "enum": ["ours", "theirs", "delete"],
                        "description": "Resolution strategy: 'ours', 'theirs', or 'delete'."
                    }
                },
                "required": ["path", "side"]
            }
        }),
        json!({
            "name": "git_mark_resolved",
            "description": "Verify a file has no leftover conflict markers and mark it resolved with `git add`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Repository-relative path of the resolved file." }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "git_merge_status",
            "description": "Show remaining unmerged conflicts, `git status --short --branch`, and the next step to finalize the merge/rebase/cherry-pick.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
    ]
}

fn run_git(repo_dir: &Path, args: &[String]) -> Result<String, String> {
    let output = Command::new("git")
        .current_dir(repo_dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .output()
        .map_err(|e| format!("failed to execute `git`: {e}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        let detail = if !stderr.trim().is_empty() {
            stderr.trim().to_owned()
        } else if !stdout.trim().is_empty() {
            stdout.trim().to_owned()
        } else {
            format!("git exited with status {}", output.status)
        };
        return Err(detail);
    }
    Ok(stdout)
}

fn clamp_max_bytes(args: &Value) -> usize {
    args.get("max_bytes")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(MIN_MAX_BYTES, MAX_MAX_BYTES))
        .unwrap_or(DEFAULT_MAX_BYTES)
}

fn cap_output(raw: &str, max_bytes: usize) -> String {
    let (prefix, truncated) = truncate_utf8_bytes(raw, max_bytes);
    if truncated {
        format!(
            "{prefix}\n[... truncated at {max_bytes} bytes; total {} bytes ...]",
            raw.len()
        )
    } else {
        raw.to_owned()
    }
}

fn validate_repo_relative_path(repo_dir: &Path, raw: &str) -> Result<(String, PathBuf), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("`path` must not be empty".to_owned());
    }
    if trimmed.starts_with('-') {
        return Err("`path` must not start with '-'".to_owned());
    }
    let rel = Path::new(trimmed);
    if rel.is_absolute() {
        return Err("`path` must be repository-relative, not absolute".to_owned());
    }
    for comp in rel.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("`path` must not escape the repository root".to_owned());
            }
            Component::Normal(seg) if seg == ".git" => {
                return Err("refusing to modify paths inside `.git`".to_owned());
            }
            _ => {}
        }
    }

    let toplevel = run_git(
        repo_dir,
        &["rev-parse".to_owned(), "--show-toplevel".to_owned()],
    )
    .map(|s| PathBuf::from(s.trim()))
    .unwrap_or_else(|_| repo_dir.to_path_buf());

    Ok((trimmed.to_owned(), toplevel.join(rel)))
}

fn find_conflict_marker_lines(content: &str) -> Vec<(usize, &'static str)> {
    let mut hits = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        if line.starts_with("<<<<<<<") {
            hits.push((idx + 1, "<<<<<<<"));
        } else if line.starts_with("|||||||") {
            hits.push((idx + 1, "|||||||"));
        } else if line == "=======" || line.starts_with("======= ") {
            hits.push((idx + 1, "======="));
        } else if line.starts_with(">>>>>>>") {
            hits.push((idx + 1, ">>>>>>>"));
        }
    }
    hits
}

fn slice_numbered_lines(
    content: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
) -> Result<String, String> {
    let s = start_line.unwrap_or(1).max(1);
    let e = end_line.unwrap_or(usize::MAX);
    if e < s {
        return Err("end_line must be >= start_line".to_owned());
    }
    let mut out = String::new();
    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        if line_no >= s && line_no <= e {
            out.push_str(&format!("{line_no}: {line}\n"));
        }
    }
    Ok(out)
}

/// Lists unmerged file paths in `repo_dir`, optionally filtered by `pathspecs`.
pub fn list_unmerged_files(repo_dir: &Path, pathspecs: &[String]) -> Result<Vec<String>, String> {
    let mut cmd = vec![
        "diff".to_owned(),
        "--name-only".to_owned(),
        "--diff-filter=U".to_owned(),
    ];
    if !pathspecs.is_empty() {
        cmd.push("--".to_owned());
        cmd.extend(pathspecs.iter().cloned());
    }
    let out = run_git(repo_dir, &cmd)?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect())
}

fn detect_operation_state(repo_dir: &Path) -> String {
    let git_dir = run_git(repo_dir, &["rev-parse".to_owned(), "--git-dir".to_owned()])
        .map(|s| {
            let p = PathBuf::from(s.trim());
            if p.is_absolute() {
                p
            } else {
                repo_dir.join(p)
            }
        })
        .unwrap_or_else(|_| repo_dir.join(".git"));

    if git_dir.join("MERGE_HEAD").exists() {
        "merge in progress (finalize with `git commit`)".to_owned()
    } else if git_dir.join("REBASE_HEAD").exists()
        || git_dir.join("rebase-merge").exists()
        || git_dir.join("rebase-apply").exists()
    {
        "rebase in progress (finalize with `git rebase --continue`)".to_owned()
    } else if git_dir.join("CHERRY_PICK_HEAD").exists() {
        "cherry-pick in progress (finalize with `git cherry-pick --continue`)".to_owned()
    } else if git_dir.join("REVERT_HEAD").exists() {
        "revert in progress (finalize with `git revert --continue`)".to_owned()
    } else {
        "no active merge/rebase operation".to_owned()
    }
}

/// Builds a human-readable summary of current merge conflicts for the initial `git chat mergetool` context.
pub fn build_conflict_summary(repo_dir: &Path, pathspecs: &[String]) -> Result<String, String> {
    let state = detect_operation_state(repo_dir);
    let conflicts = list_unmerged_files(repo_dir, pathspecs)?;
    let porcelain = run_git(
        repo_dir,
        &["status".to_owned(), "--porcelain=v1".to_owned()],
    )
    .unwrap_or_default();

    let mut out = format!(
        "Operation state: {state}\nUnmerged files ({}):\n",
        conflicts.len()
    );
    if conflicts.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for path in &conflicts {
            let code = porcelain
                .lines()
                .find(|l| l.len() >= 4 && l[3..].trim() == path.as_str())
                .map(|l| &l[..2])
                .unwrap_or("UU");
            out.push_str(&format!("  - [{code}] {path}\n"));
        }
    }
    Ok(out)
}

/// Executes a tool from the merge-conflict MCP toolset.
pub fn execute_mergetool_tool(repo_dir: &Path, name: &str, args: &Value) -> McpToolCallResult {
    let res = match name {
        "git_list_conflicts" => build_conflict_summary(repo_dir, &[]),
        "git_inspect_conflict" => tool_inspect_conflict(repo_dir, args),
        "git_show_conflict_stage" => tool_show_conflict_stage(repo_dir, args),
        "git_conflict_diff" => tool_conflict_diff(repo_dir, args),
        "git_resolve_file" => tool_resolve_file(repo_dir, args),
        "git_choose_side" => tool_choose_side(repo_dir, args),
        "git_mark_resolved" => tool_mark_resolved(repo_dir, args),
        "git_merge_status" => tool_merge_status(repo_dir),
        other => Err(format!("unknown MCP tool `{other}`")),
    };

    match res {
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

fn tool_inspect_conflict(repo_dir: &Path, args: &Value) -> Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required parameter `path`".to_owned())?;
    let (rel, abs) = validate_repo_relative_path(repo_dir, raw_path)?;
    let max_bytes = clamp_max_bytes(args);

    let mut stage_info = Vec::new();
    for (num, label) in [(1, "base"), (2, "ours"), (3, "theirs")] {
        let ok = run_git(
            repo_dir,
            &[
                "cat-file".to_owned(),
                "-e".to_owned(),
                format!(":{num}:{rel}"),
            ],
        )
        .is_ok();
        stage_info.push(format!("{label}={}", if ok { "present" } else { "absent" }));
    }

    let content = fs::read_to_string(&abs)
        .map_err(|e| format!("could not read working-tree file `{rel}`: {e}"))?;
    let markers = find_conflict_marker_lines(&content);
    let start = args
        .get("start_line")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    let end = args
        .get("end_line")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    let numbered = slice_numbered_lines(&content, start, end)?;

    let mut out = format!("File: {rel}\nStages: {}\n", stage_info.join(", "));
    if markers.is_empty() {
        out.push_str("Conflict markers: none detected\n");
    } else {
        let marker_summary: Vec<String> = markers
            .iter()
            .take(40)
            .map(|(ln, m)| format!("L{ln}({m})"))
            .collect();
        out.push_str(&format!(
            "Conflict markers: {}\n",
            marker_summary.join(", ")
        ));
    }
    out.push_str("\n--- working tree ---\n");
    out.push_str(&numbered);
    Ok(cap_output(&out, max_bytes))
}

fn tool_show_conflict_stage(repo_dir: &Path, args: &Value) -> Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required parameter `path`".to_owned())?;
    let stage = args
        .get("stage")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required parameter `stage`".to_owned())?;
    let (rel, abs) = validate_repo_relative_path(repo_dir, raw_path)?;
    let max_bytes = clamp_max_bytes(args);

    let content = match stage {
        "base" => run_git(repo_dir, &["show".to_owned(), format!(":1:{rel}")])?,
        "ours" => run_git(repo_dir, &["show".to_owned(), format!(":2:{rel}")])?,
        "theirs" => run_git(repo_dir, &["show".to_owned(), format!(":3:{rel}")])?,
        "working" => fs::read_to_string(&abs)
            .map_err(|e| format!("could not read working-tree file `{rel}`: {e}"))?,
        other => {
            return Err(format!(
                "invalid stage `{other}` (expected 'base', 'ours', 'theirs', or 'working')"
            ));
        }
    };

    let start = args
        .get("start_line")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    let end = args
        .get("end_line")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    let body = if start.is_some() || end.is_some() {
        slice_numbered_lines(&content, start, end)?
    } else {
        content
    };
    Ok(cap_output(&body, max_bytes))
}

fn tool_conflict_diff(repo_dir: &Path, args: &Value) -> Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required parameter `path`".to_owned())?;
    let mode = args
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("combined");
    let (rel, _) = validate_repo_relative_path(repo_dir, raw_path)?;
    let max_bytes = clamp_max_bytes(args);

    let cmd = match mode {
        "combined" => vec!["diff".to_owned(), "--".to_owned(), rel],
        "base_to_ours" => vec!["diff".to_owned(), format!(":1:{rel}"), format!(":2:{rel}")],
        "base_to_theirs" => vec!["diff".to_owned(), format!(":1:{rel}"), format!(":3:{rel}")],
        "ours_to_theirs" => vec!["diff".to_owned(), format!(":2:{rel}"), format!(":3:{rel}")],
        other => {
            return Err(format!(
                "invalid mode `{other}` (expected 'combined', 'base_to_ours', 'base_to_theirs', or 'ours_to_theirs')"
            ));
        }
    };

    let out = run_git(repo_dir, &cmd)?;
    if out.trim().is_empty() {
        Ok("(no differences)".to_owned())
    } else {
        Ok(cap_output(&out, max_bytes))
    }
}

fn tool_resolve_file(repo_dir: &Path, args: &Value) -> Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required parameter `path`".to_owned())?;
    let content = args
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required parameter `content`".to_owned())?;
    let stage = args.get("stage").and_then(Value::as_bool).unwrap_or(true);
    let allow_markers = args
        .get("allow_markers")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let (rel, abs) = validate_repo_relative_path(repo_dir, raw_path)?;
    if !allow_markers {
        let markers = find_conflict_marker_lines(content);
        if !markers.is_empty() {
            return Err(format!(
                "refusing to write `{rel}` because conflict markers remain at line {} (pass allow_markers: true to override)",
                markers[0].0
            ));
        }
    }

    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create parent directory for `{rel}`: {e}"))?;
    }
    fs::write(&abs, content.as_bytes())
        .map_err(|e| format!("failed to write resolved file `{rel}`: {e}"))?;

    if stage {
        run_git(repo_dir, &["add".to_owned(), "--".to_owned(), rel.clone()])?;
    }

    let remaining = list_unmerged_files(repo_dir, &[]).unwrap_or_default();
    Ok(format!(
        "Resolved `{rel}` ({} bytes written{}). Remaining unmerged files: {}.",
        content.len(),
        if stage { ", staged with git add" } else { "" },
        remaining.len()
    ))
}

fn tool_choose_side(repo_dir: &Path, args: &Value) -> Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required parameter `path`".to_owned())?;
    let side = args
        .get("side")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required parameter `side`".to_owned())?;
    let (rel, _) = validate_repo_relative_path(repo_dir, raw_path)?;

    match side {
        "ours" => {
            run_git(
                repo_dir,
                &[
                    "checkout".to_owned(),
                    "--ours".to_owned(),
                    "--".to_owned(),
                    rel.clone(),
                ],
            )?;
            run_git(repo_dir, &["add".to_owned(), "--".to_owned(), rel.clone()])?;
        }
        "theirs" => {
            run_git(
                repo_dir,
                &[
                    "checkout".to_owned(),
                    "--theirs".to_owned(),
                    "--".to_owned(),
                    rel.clone(),
                ],
            )?;
            run_git(repo_dir, &["add".to_owned(), "--".to_owned(), rel.clone()])?;
        }
        "delete" => {
            run_git(
                repo_dir,
                &[
                    "rm".to_owned(),
                    "-f".to_owned(),
                    "--".to_owned(),
                    rel.clone(),
                ],
            )?;
        }
        other => {
            return Err(format!(
                "invalid side `{other}` (expected 'ours', 'theirs', or 'delete')"
            ));
        }
    }

    let remaining = list_unmerged_files(repo_dir, &[]).unwrap_or_default();
    Ok(format!(
        "Resolved `{rel}` using `{side}` and staged. Remaining unmerged files: {}.",
        remaining.len()
    ))
}

fn tool_mark_resolved(repo_dir: &Path, args: &Value) -> Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required parameter `path`".to_owned())?;
    let (rel, abs) = validate_repo_relative_path(repo_dir, raw_path)?;

    if abs.exists() {
        if let Ok(content) = fs::read_to_string(&abs) {
            let markers = find_conflict_marker_lines(&content);
            if !markers.is_empty() {
                return Err(format!(
                    "cannot mark `{rel}` resolved: conflict markers still present at line {}",
                    markers[0].0
                ));
            }
        }
    }

    run_git(repo_dir, &["add".to_owned(), "--".to_owned(), rel.clone()])?;
    let remaining = list_unmerged_files(repo_dir, &[]).unwrap_or_default();
    Ok(format!(
        "Staged `{rel}` as resolved. Remaining unmerged files: {}.",
        remaining.len()
    ))
}

fn tool_merge_status(repo_dir: &Path) -> Result<String, String> {
    let summary = build_conflict_summary(repo_dir, &[])?;
    let status = run_git(
        repo_dir,
        &[
            "status".to_owned(),
            "--short".to_owned(),
            "--branch".to_owned(),
        ],
    )
    .unwrap_or_default();
    Ok(format!(
        "{summary}\n--- git status --short --branch ---\n{status}"
    ))
}
