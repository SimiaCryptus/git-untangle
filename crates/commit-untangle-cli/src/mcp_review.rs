use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::process::Command;

use commit_untangle_core::review::{
    extract_selected_text, format_span, generate_uuid_v4, normalize_repo_path,
    normalize_review_session_name, now_epoch_ms, parse_review_note_payload, resolve_span_with_file,
    review_session_ref, serialize_review_note_payload, CodeSpan, ReviewComment, ReviewCommentSide,
    ReviewSessionNotePayload, DEFAULT_REVIEW_AUTHOR,
};
use commit_untangle_git::GitCliBackend;
use serde_json::{json, Value};

use crate::chat::truncate_utf8_bytes;
use crate::config::resolve_chat_defaults;
use crate::mcp_diff::{execute_diff_tool, mcp_diff_tool_schemas, DiffScope};
use crate::mcp_log::{
    cap_output, clamp_max_bytes, execute_git_tool, mcp_tool_schemas, run_git_readonly,
    tool_git_show_file, validate_non_flag, McpToolCallResult,
};
use crate::review::{
    discover_session_refs, load_all_review_data, load_session_payloads, locate_comment,
    recollect_review_session,
};

pub const MCP_REVIEW_SERVER_NAME: &str = "git-chat-review-mcp";
pub const MCP_AUTO_REVIEW_SERVER_NAME: &str = "git-chat-auto-review-mcp";
const EMPTY_TREE_OID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Scoped configuration for an automated `git chat review` MCP session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoReviewScope {
    pub session: String,
    pub target_oid: String,
    pub base_rev: String,
    pub diff: DiffScope,
    pub default_author: Option<String>,
    /// When true, reviews the total code tree at `target_oid` rather than a diff against `base_rev`.
    pub full_tree: bool,
}

/// Optional initial focus for a `git chat review` session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewChatScope {
    pub session: Option<String>,
    pub rev: Option<String>,
}

/// Returns true if an MCP tool mutates review notes in the repository.
pub fn is_review_mutation_tool(name: &str) -> bool {
    matches!(
        name,
        "review_start_session"
            | "review_add_comment"
            | "review_update_comment"
            | "review_delete_comment"
            | "review_recollect"
    )
}

/// Returns the MCP tool schemas exposed by `git chat review`.
pub fn mcp_review_tool_schemas() -> Vec<Value> {
    let mut tools = vec![
        json!({
            "name": "review_list_sessions",
            "description": "List all code review sessions stored under refs/notes/review/*.json along with their comment counts and annotated commit OIDs.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "review_list_comments",
            "description": "List code review comments across sessions or filtered by session, commit revision, file path, side, author, or text query. Quotes the related code lines by default (with optional surrounding context lines) and supports json, text, or markdown output.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "Optional review session name to filter by." },
                    "rev": { "type": "string", "description": "Optional commit revision (OID, branch, tag) to filter by." },
                    "path": { "type": "string", "description": "Optional repository-relative file path filter." },
                    "side": {
                        "type": "string",
                        "enum": ["modified", "original"],
                        "description": "Optional diff pane side filter."
                    },
                    "author": { "type": "string", "description": "Optional case-insensitive substring filter on comment author." },
                    "search": { "type": "string", "description": "Optional case-insensitive substring filter over comment body, path, or selectedText." },
                    "include_code": { "type": "boolean", "description": "Include line-numbered quoted code for each comment (default true)." },
                    "context_lines": { "type": "integer", "description": "Number of surrounding context lines before and after the commented span when quoting code (default 0, max 20)." },
                    "sort": {
                        "type": "string",
                        "enum": ["location", "created", "updated", "session", "commit"],
                        "description": "Sort order (default 'location')."
                    },
                    "format": {
                        "type": "string",
                        "enum": ["json", "text", "markdown"],
                        "description": "Output format: 'json' (default, includes codeQuote field), 'text', or 'markdown'."
                    },
                    "limit": { "type": "integer", "description": "Maximum comments to return (default 100, max 500)." }
                }
            }
        }),
        json!({
            "name": "review_get_rubric",
            "description": "Read the effective code review focus rubric configured via Git config (`untangle.reviewRubric`, `review.rubric`, etc.), XDG config, or environment variables.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "review_set_rubric",
            "description": "Set or clear the persistent code review focus rubric in Git config (`untangle.reviewRubric`) for local repository or global scope.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "rubric": { "type": "string", "description": "Multi-line review focus rubric text to store." },
                    "scope": {
                        "type": "string",
                        "enum": ["local", "global"],
                        "description": "Git config scope: 'local' (default) or 'global'."
                    },
                    "clear": { "type": "boolean", "description": "If true, unset `untangle.reviewRubric` in the chosen scope (default false)." }
                }
            }
        }),
        json!({
            "name": "review_start_session",
            "description": "Create or ensure a named code review session exists (refs/notes/review/<session>.json), initializing an empty note on the target commit (default HEAD) if new.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "Review session name (letters, digits, '-', '_', '.')." },
                    "rev": { "type": "string", "description": "Commit revision to initialize the session note on (default 'HEAD')." }
                },
                "required": ["session"]
            }
        }),
        json!({
            "name": "review_add_comment",
            "description": "Attach a new inline code review comment to a commit, file path, and line span. Automatically extracts selectedText from the commit blob.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "Review session name (defaults to the scoped session if set)." },
                    "rev": { "type": "string", "description": "Target commit revision (default: scoped rev or 'HEAD')." },
                    "path": { "type": "string", "description": "Repository-relative POSIX file path (e.g. 'src/main.rs')." },
                    "start_line": { "type": "integer", "description": "1-based inclusive starting line number." },
                    "end_line": { "type": "integer", "description": "1-based inclusive ending line number (defaults to start_line)." },
                    "start_column": { "type": "integer", "description": "Optional 1-based inclusive starting column (default 1)." },
                    "end_column": { "type": "integer", "description": "Optional 1-based ending column (defaults to end of end_line)." },
                    "side": {
                        "type": "string",
                        "enum": ["modified", "original"],
                        "description": "Diff pane side: 'modified' (default, after/right) or 'original' (before/left)."
                    },
                    "body": { "type": "string", "description": "Non-empty review comment body." },
                    "author": { "type": "string", "description": "Optional author display name (defaults to git user.name)." }
                },
                "required": ["path", "start_line", "body"]
            }
        }),
        json!({
            "name": "review_update_comment",
            "description": "Edit the body of an existing review comment by its comment_id (exact UUID or unique prefix).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "comment_id": { "type": "string", "description": "Comment UUID or unique prefix." },
                    "body": { "type": "string", "description": "Updated review comment body." },
                    "session": { "type": "string", "description": "Optional session name to narrow lookup." },
                    "rev": { "type": "string", "description": "Optional commit revision to narrow lookup." }
                },
                "required": ["comment_id", "body"]
            }
        }),
        json!({
            "name": "review_delete_comment",
            "description": "Delete an existing review comment by its comment_id (exact UUID or unique prefix).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "comment_id": { "type": "string", "description": "Comment UUID or unique prefix." },
                    "session": { "type": "string", "description": "Optional session name to narrow lookup." },
                    "rev": { "type": "string", "description": "Optional commit revision to narrow lookup." }
                },
                "required": ["comment_id"]
            }
        }),
        json!({
            "name": "review_recollect",
            "description": "Recollect a review session onto a target commit: either consolidate in-place (replacing/removing notes on other commits) or fork into a new session. Screens all comments for applicability to the target commit, automatically relocating shifted spans and dropping inapplicable ones.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": { "type": "string", "description": "Source review session name (defaults to the scoped session if set)." },
                    "target_rev": { "type": "string", "description": "Target commit revision to consolidate onto (default 'HEAD')." },
                    "fork_session": { "type": "string", "description": "Optional new session name to fork into instead of consolidating in-place." },
                    "dry_run": { "type": "boolean", "description": "If true, preview kept/relocated/dropped outcomes without modifying Git notes (default false)." }
                }
            }
        }),
    ];

    // Reuse read-only code & history inspection tools from mcp_log
    const REUSED_GIT_TOOLS: &[&str] = &[
        "git_show_commit",
        "git_diff_revisions",
        "git_show_file",
        "git_log",
        "git_blame",
        "git_list_refs",
    ];
    for schema in mcp_tool_schemas() {
        if let Some(name) = schema.get("name").and_then(Value::as_str) {
            if REUSED_GIT_TOOLS.contains(&name) {
                tools.push(schema);
            }
        }
    }

    tools
}

/// Builds a concise, grounded initial context summary for `git chat review`.
pub fn build_review_initial_context(
    repo_dir: &Path,
    scope: &ReviewChatScope,
    max_bytes: usize,
) -> Result<(String, String, usize, bool), String> {
    let (backend, _) =
        GitCliBackend::discover(repo_dir).map_err(|e| format!("failed to open git repo: {e}"))?;
    let head_oid = backend.resolve_commit_oid("HEAD").ok();
    let sessions = discover_session_refs(&backend).unwrap_or_default();

    let mut buf = String::new();
    buf.push_str(&format!("Repository: {}\n", repo_dir.display()));
    if let Some(ref head) = head_oid {
        buf.push_str(&format!("HEAD: {}\n", &head[..head.len().min(12)]));
    }

    if let Some(ref target_rev) = scope.rev {
        if let Ok(resolved) = backend.resolve_commit_oid(target_rev) {
            buf.push_str(&format!(
                "Target revision: {} ({})\n",
                target_rev,
                &resolved[..resolved.len().min(12)]
            ));
        }
    }

    if let Some(ref session_raw) = scope.session {
        let session = normalize_review_session_name(session_raw)?;
        let ref_name = review_session_ref(&session)?;
        let payloads = load_session_payloads(&backend, &session, &ref_name).unwrap_or_default();
        let total_comments: usize = payloads.iter().map(|(_, p)| p.comments.len()).sum();
        buf.push_str(&format!(
            "\nFocused review session: `{session}` ({ref_name})\nCommits annotated: {}, total comments: {}\n",
            payloads.len(),
            total_comments
        ));
        if payloads.is_empty() {
            buf.push_str("(Session has no notes yet; you can start it and add comments.)\n");
        } else {
            for (oid, payload) in &payloads {
                let short = &oid[..oid.len().min(10)];
                buf.push_str(&format!(
                    "\n--- Commit {short} ({} comment(s)) ---\n",
                    payload.comments.len()
                ));
                for c in &payload.comments {
                    let span = format_span(c.start_line, c.start_column, c.end_line, c.end_column);
                    buf.push_str(&format!(
                        "- [{}] {}:{} ({}) by {}: {}\n",
                        &c.id[..c.id.len().min(8)],
                        c.path,
                        span,
                        c.side,
                        c.author,
                        c.body.replace('\n', " ")
                    ));
                }
            }
        }
    } else {
        buf.push_str(&format!(
            "\nDiscovered review sessions ({}):\n",
            sessions.len()
        ));
        if sessions.is_empty() {
            buf.push_str("  (none yet — use `review_start_session` and `review_add_comment` to perform a new review)\n");
        } else {
            for (name, ref_name) in &sessions {
                let payloads = load_session_payloads(&backend, name, ref_name).unwrap_or_default();
                let count: usize = payloads.iter().map(|(_, p)| p.comments.len()).sum();
                let commits: Vec<String> = payloads
                    .iter()
                    .map(|(oid, _)| oid[..oid.len().min(8)].to_owned())
                    .collect();
                buf.push_str(&format!(
                    "  - `{name}` ({count} comment(s) across {} commit(s): {})\n",
                    commits.len(),
                    commits.join(", ")
                ));
            }
        }
    }

    let total_bytes = buf.len();
    let (prefix, truncated) = truncate_utf8_bytes(&buf, max_bytes);
    let mut context_text = prefix.to_owned();
    if truncated {
        context_text.push_str(&format!(
            "\n[... truncated at {max_bytes} bytes; total {total_bytes} bytes — use review_list_comments to inspect more ...]"
        ));
    }

    let summary = match (&scope.session, &scope.rev) {
        (Some(s), Some(r)) => format!("Review `{s}` @ `{r}` ({total_bytes} bytes context)"),
        (Some(s), None) => format!("Review `{s}` ({total_bytes} bytes context)"),
        (None, Some(r)) => format!("Review on `{r}` ({} session(s))", sessions.len()),
        (None, None) => format!("{} review session(s) discovered", sessions.len()),
    };

    Ok((context_text, summary, total_bytes, truncated))
}

/// System prompt for `git chat review`.
pub fn build_review_system_prompt(scope: &ReviewChatScope) -> String {
    let focus = match (&scope.session, &scope.rev) {
        (Some(s), Some(r)) => format!("The current session focus is review `{s}` at commit `{r}`."),
        (Some(s), None) => format!("The current session focus is review `{s}`."),
        (None, Some(r)) => format!("The current session focus is commit `{r}`."),
        (None, None) => "No specific review session is pinned yet; inspect existing sessions or start a new one as requested.".to_owned(),
    };
    format!(
        "You are git-chat review, an interactive code review assistant connected to an MCP review & Git inspection server. \
         {focus} \
         You can:\n\
         1. **Perform a new review**: inspect commits and files (`git_show_commit`, `git_diff_revisions`, `git_show_file`, `git_blame`), \
         start a review session (`review_start_session`), and attach grounded inline comments (`review_add_comment`) with exact file paths and line numbers.\n\
         2. **Review and update an existing review**: list sessions and comments (`review_list_sessions`, `review_list_comments`), \
         verify whether comments still apply against the code, edit or remove comments (`review_update_comment`, `review_delete_comment`), \
         and consolidate in-place or fork a review onto a target commit (`review_recollect`).\n\
         3. **Chat about a review**: explain findings, group issues by severity or file, check git history/blame for context, and propose concrete fixes.\n\
         Always ground comments and answers in actual file contents and line numbers from tool results."
    )
}

/// Initializes a new review session note on `target_oid`.
///
/// If `requested_session` is `None`, picks a fresh unused name `review-<short_oid>` (with `-2`, `-3`, ...
/// suffix if already present). Returns `(session_name, notes_ref)`.
pub fn init_new_review_session(
    repo_dir: &Path,
    requested_session: Option<&str>,
    target_oid: &str,
) -> Result<(String, String), String> {
    let backend = open_backend(repo_dir)?;
    let existing: BTreeSet<String> = discover_session_refs(&backend)
        .unwrap_or_default()
        .into_iter()
        .map(|(name, _)| name)
        .collect();

    let session = match requested_session.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => normalize_review_session_name(raw)?,
        None => {
            let short = &target_oid[..target_oid.len().min(7)];
            let base_name = format!("review-{short}");
            if !existing.contains(&base_name) {
                base_name
            } else {
                let mut idx = 2usize;
                loop {
                    let cand = format!("{base_name}-{idx}");
                    if !existing.contains(&cand) {
                        break cand;
                    }
                    idx += 1;
                }
            }
        }
    };

    let ref_name = review_session_ref(&session)?;
    if backend
        .read_note(&ref_name, target_oid)
        .map_err(|e| e.to_string())?
        .is_none()
    {
        let payload = ReviewSessionNotePayload::empty(&session, target_oid);
        let rendered = serialize_review_note_payload(&payload)?;
        backend
            .write_note(&ref_name, target_oid, rendered.as_bytes(), true)
            .map_err(|e| e.to_string())?;
    }

    Ok((session, ref_name))
}

/// Counts total comments currently stored in a review session.
pub fn count_review_session_comments(repo_dir: &Path, session: &str) -> usize {
    let Ok(backend) = open_backend(repo_dir) else {
        return 0;
    };
    let Ok(ref_name) = review_session_ref(session) else {
        return 0;
    };
    load_session_payloads(&backend, session, &ref_name)
        .unwrap_or_default()
        .iter()
        .map(|(_, p)| p.comments.len())
        .sum()
}

/// Returns the MCP tool schemas exposed by the automated `git chat review` server.
pub fn mcp_auto_review_tool_schemas(full_tree: bool) -> Vec<Value> {
    let mut tools: Vec<Value> = if full_tree {
        vec![
            json!({
                "name": "git_list_files",
                "description": "List files (with byte sizes) present in the reviewed commit tree, with optional directory prefix, substring pattern, and pagination.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Optional repository-relative directory or file path prefix." },
                        "pattern": { "type": "string", "description": "Optional case-insensitive substring filter on file paths." },
                        "limit": { "type": "integer", "description": "Maximum files to return (default 200, max 1000)." },
                        "skip": { "type": "integer", "description": "Number of matching files to skip for pagination (default 0)." },
                        "max_bytes": { "type": "integer", "description": "Maximum output bytes (default 16384, max 65536)." }
                    }
                }
            }),
            json!({
                "name": "git_grep_files",
                "description": "Search code across the reviewed commit tree (`git grep -n`) by literal string or extended regex, optionally restricted to a path.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Search string or regex pattern." },
                        "regex": { "type": "boolean", "description": "Treat `query` as an extended regex (-E) instead of a fixed literal string (-F) (default false)." },
                        "ignore_case": { "type": "boolean", "description": "Perform case-insensitive matching (default false)." },
                        "path": { "type": "string", "description": "Optional file or directory path filter." },
                        "max_bytes": { "type": "integer", "description": "Maximum output bytes (default 16384, max 65536)." }
                    },
                    "required": ["query"]
                }
            }),
        ]
    } else {
        mcp_diff_tool_schemas()
            .into_iter()
            .filter(|t| t.get("name").and_then(Value::as_str) != Some("git_diff_commits"))
            .collect()
    };

    tools.push(json!({
        "name": "git_show_file",
        "description": "Read any repository file at a given revision (defaults to the reviewed target commit; pass the base revision to read the old file), optionally sliced by line range.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Repository-relative file path." },
                "rev": { "type": "string", "description": "Optional revision override (defaults to the reviewed target commit)." },
                "start_line": { "type": "integer", "description": "1-based start line number (optional)." },
                "end_line": { "type": "integer", "description": "1-based end line number (optional)." },
                "max_bytes": { "type": "integer", "description": "Maximum output bytes (default 16384, max 65536)." }
            },
            "required": ["path"]
        }
    }));

    if full_tree {
        const FULL_TREE_GIT_TOOLS: &[&str] = &["git_show_commit", "git_file_history", "git_blame"];
        for schema in mcp_tool_schemas() {
            if let Some(name) = schema.get("name").and_then(Value::as_str) {
                if FULL_TREE_GIT_TOOLS.contains(&name) {
                    tools.push(schema);
                }
            }
        }
    }

    const REVIEW_COMMENT_TOOLS: &[&str] = &[
        "review_add_comment",
        "review_list_comments",
        "review_update_comment",
        "review_delete_comment",
        "review_get_rubric",
    ];
    for schema in mcp_review_tool_schemas() {
        if let Some(name) = schema.get("name").and_then(Value::as_str) {
            if REVIEW_COMMENT_TOOLS.contains(&name) {
                tools.push(schema);
            }
        }
    }

    tools
}

fn tool_git_list_files(
    repo_dir: &Path,
    scope: &AutoReviewScope,
    args: &Value,
) -> Result<String, String> {
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(200)
        .clamp(1, 1000) as usize;
    let skip = args.get("skip").and_then(Value::as_u64).unwrap_or(0) as usize;
    let max_bytes = clamp_max_bytes(args);
    let pattern = args
        .get("pattern")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let mut cmd = vec![
        "ls-tree".to_owned(),
        "-r".to_owned(),
        "--long".to_owned(),
        scope.target_oid.clone(),
    ];
    let req_path = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(p) = req_path {
        let validated = validate_non_flag("path", p)?;
        if !scope.diff.path_within_scope(&validated) {
            return Err(format!(
                "path `{validated}` is outside the review pathspecs ({})",
                scope.diff.pathspecs.join(", ")
            ));
        }
        cmd.push("--".to_owned());
        cmd.push(validated);
    } else if !scope.diff.pathspecs.is_empty() {
        cmd.push("--".to_owned());
        cmd.extend(scope.diff.pathspecs.iter().cloned());
    }

    let raw = run_git_readonly(repo_dir, &cmd)?;
    let mut rows: Vec<String> = Vec::new();
    for line in raw.lines() {
        let Some((meta, path)) = line.split_once('\t') else {
            continue;
        };
        if let Some(ref pat) = pattern {
            if !path.to_ascii_lowercase().contains(pat) {
                continue;
            }
        }
        let size = meta.split_whitespace().nth(3).unwrap_or("-");
        rows.push(format!("{size:>8}  {path}"));
    }

    let total = rows.len();
    if total == 0 {
        return Ok("(no matching files)".to_owned());
    }
    let slice: Vec<&str> = rows
        .iter()
        .skip(skip)
        .take(limit)
        .map(String::as_str)
        .collect();
    let mut out = format!(
        "Files in {} (showing {}..{} of {}):\n",
        &scope.target_oid[..scope.target_oid.len().min(10)],
        skip + 1,
        skip + slice.len(),
        total
    );
    for row in slice {
        out.push_str(row);
        out.push('\n');
    }
    Ok(cap_output(&out, max_bytes))
}

fn tool_git_grep_files(
    repo_dir: &Path,
    scope: &AutoReviewScope,
    args: &Value,
) -> Result<String, String> {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing required parameter `query`".to_owned())?;
    let use_regex = args.get("regex").and_then(Value::as_bool).unwrap_or(false);
    let ignore_case = args
        .get("ignore_case")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let max_bytes = clamp_max_bytes(args);

    let mut cmd = vec![
        "grep".to_owned(),
        "-n".to_owned(),
        "--no-color".to_owned(),
        if use_regex {
            "-E".to_owned()
        } else {
            "-F".to_owned()
        },
    ];
    if ignore_case {
        cmd.push("-i".to_owned());
    }
    cmd.push("-e".to_owned());
    cmd.push(query.to_owned());
    cmd.push(scope.target_oid.clone());

    let req_path = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(p) = req_path {
        let validated = validate_non_flag("path", p)?;
        if !scope.diff.path_within_scope(&validated) {
            return Err(format!(
                "path `{validated}` is outside the review pathspecs ({})",
                scope.diff.pathspecs.join(", ")
            ));
        }
        cmd.push("--".to_owned());
        cmd.push(validated);
    } else if !scope.diff.pathspecs.is_empty() {
        cmd.push("--".to_owned());
        cmd.extend(scope.diff.pathspecs.iter().cloned());
    }

    let output = Command::new("git")
        .current_dir(repo_dir)
        .args(&cmd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .output()
        .map_err(|e| format!("failed to execute git grep: {e}"))?;

    if output.status.code() == Some(1) && output.stdout.is_empty() {
        return Ok(format!("(no matches for `{query}`)"));
    }
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git grep failed: {}", stderr.trim()));
    }

    let prefix = format!("{}:", scope.target_oid);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut cleaned = String::new();
    for line in stdout.lines() {
        let stripped = line.strip_prefix(&prefix).unwrap_or(line);
        cleaned.push_str(stripped);
        cleaned.push('\n');
    }
    Ok(cap_output(&cleaned, max_bytes))
}

/// Executes a tool call for `McpToolset::AutoReview`.
pub fn execute_auto_review_tool(
    repo_dir: &Path,
    scope: &AutoReviewScope,
    name: &str,
    args: &Value,
) -> McpToolCallResult {
    let review_scope = ReviewChatScope {
        session: Some(scope.session.clone()),
        rev: Some(scope.target_oid.clone()),
    };

    let res = match name {
        "review_add_comment" => tool_add_comment_with_base(
            repo_dir,
            &review_scope,
            args,
            if scope.full_tree {
                None
            } else {
                Some(&scope.base_rev)
            },
            scope.default_author.as_deref(),
        ),
        "review_list_comments" => tool_list_comments(repo_dir, &review_scope, args),
        "review_update_comment" => tool_update_comment(repo_dir, &review_scope, args),
        "review_delete_comment" => tool_delete_comment(repo_dir, &review_scope, args),
        "review_get_rubric" => tool_get_rubric(repo_dir),
        "git_list_files" => tool_git_list_files(repo_dir, scope, args),
        "git_grep_files" => tool_git_grep_files(repo_dir, scope, args),
        "git_show_file" => {
            let mut merged = args.clone();
            if merged
                .get("rev")
                .and_then(Value::as_str)
                .map(|s| s.trim().is_empty())
                .unwrap_or(true)
            {
                if let Some(obj) = merged.as_object_mut() {
                    obj.insert("rev".to_owned(), Value::String(scope.target_oid.clone()));
                }
            }
            tool_git_show_file(repo_dir, &merged)
        }
        other if scope.full_tree => {
            if matches!(other, "git_show_commit" | "git_file_history" | "git_blame") {
                let mut merged = args.clone();
                if matches!(other, "git_file_history" | "git_blame")
                    && merged
                        .get("rev")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().is_empty())
                        .unwrap_or(true)
                {
                    if let Some(obj) = merged.as_object_mut() {
                        obj.insert("rev".to_owned(), Value::String(scope.target_oid.clone()));
                    }
                }
                return execute_git_tool(repo_dir, other, &merged);
            }
            Err(format!("unknown full-tree review MCP tool `{other}`"))
        }
        other => return execute_diff_tool(repo_dir, &scope.diff, other, args),
    };

    match res {
        Ok(text) => McpToolCallResult {
            text,
            is_error: false,
        },
        Err(msg) => McpToolCallResult {
            text: format!("error: {msg}"),
            is_error: true,
        },
    }
}

/// Executes a tool call for `McpToolset::Review`.
pub fn execute_review_tool(
    repo_dir: &Path,
    scope: &ReviewChatScope,
    name: &str,
    args: &Value,
) -> McpToolCallResult {
    let res = match name {
        "review_list_sessions" => tool_list_sessions(repo_dir),
        "review_list_comments" => tool_list_comments(repo_dir, scope, args),
        "review_get_rubric" => tool_get_rubric(repo_dir),
        "review_set_rubric" => tool_set_rubric(repo_dir, args),
        "review_start_session" => tool_start_session(repo_dir, scope, args),
        "review_add_comment" => tool_add_comment(repo_dir, scope, args),
        "review_update_comment" => tool_update_comment(repo_dir, scope, args),
        "review_delete_comment" => tool_delete_comment(repo_dir, scope, args),
        "review_recollect" => tool_recollect(repo_dir, scope, args),
        "git_show_commit" | "git_diff_revisions" | "git_show_file" | "git_log" | "git_blame"
        | "git_list_refs" => return execute_git_tool(repo_dir, name, args),
        other => Err(format!("unknown review MCP tool `{other}`")),
    };

    match res {
        Ok(text) => McpToolCallResult {
            text,
            is_error: false,
        },
        Err(msg) => McpToolCallResult {
            text: msg,
            is_error: true,
        },
    }
}

fn open_backend(repo_dir: &Path) -> Result<GitCliBackend, String> {
    GitCliBackend::discover(repo_dir)
        .map(|(b, _)| b)
        .map_err(|e| format!("failed to open git repository: {e}"))
}

fn tool_list_sessions(repo_dir: &Path) -> Result<String, String> {
    let backend = open_backend(repo_dir)?;
    let sessions = discover_session_refs(&backend).map_err(|e| e.to_string())?;
    let mut rows = Vec::new();
    for (name, ref_name) in sessions {
        let payloads = load_session_payloads(&backend, &name, &ref_name).unwrap_or_default();
        let comment_count: usize = payloads.iter().map(|(_, p)| p.comments.len()).sum();
        let commits: Vec<String> = payloads.iter().map(|(oid, _)| oid.clone()).collect();
        rows.push(json!({
            "session": name,
            "ref": ref_name,
            "commitCount": commits.len(),
            "commentCount": comment_count,
            "commits": commits,
        }));
    }
    serde_json::to_string_pretty(&json!({ "sessions": rows }))
        .map_err(|e| format!("failed to serialize sessions: {e}"))
}

fn resolve_comment_code_quote(
    backend: &GitCliBackend,
    blob_cache: &mut HashMap<(String, String), Option<String>>,
    parent_cache: &mut HashMap<String, Option<String>>,
    c: &ReviewComment,
    context_lines: u32,
) -> Vec<(u32, String, bool)> {
    let target_oid = match c.side {
        ReviewCommentSide::Modified => Some(c.commit_oid.clone()),
        ReviewCommentSide::Original => parent_cache
            .entry(c.commit_oid.clone())
            .or_insert_with(|| backend.parent_commit_oid(&c.commit_oid).ok().flatten())
            .clone(),
    };

    if let Some(oid) = target_oid {
        let key = (oid.clone(), c.path.clone());
        let blob_opt = blob_cache
            .entry(key)
            .or_insert_with(|| backend.read_blob_at_commit(&oid, &c.path).ok().flatten());
        if let Some(ref content) = blob_opt {
            let lines: Vec<&str> = content.lines().collect();
            if !lines.is_empty() && c.start_line >= 1 {
                let start = c.start_line.saturating_sub(context_lines).max(1) as usize;
                let end = (c.end_line.max(c.start_line).saturating_add(context_lines) as usize)
                    .min(lines.len());
                if start <= end && start <= lines.len() {
                    let mut out = Vec::with_capacity(end - start + 1);
                    for (idx, line) in lines[start - 1..end].iter().enumerate() {
                        let line_no = (start + idx) as u32;
                        let in_span =
                            line_no >= c.start_line && line_no <= c.end_line.max(c.start_line);
                        out.push((line_no, (*line).to_owned(), in_span));
                    }
                    return out;
                }
            }
        }
    }

    if let Some(ref excerpt) = c.selected_text {
        return excerpt
            .lines()
            .enumerate()
            .map(|(idx, line)| {
                (
                    c.start_line.saturating_add(idx as u32),
                    line.to_owned(),
                    true,
                )
            })
            .collect();
    }

    Vec::new()
}

fn format_code_quote_block(lines: &[(u32, String, bool)], context_lines: u32) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let max_no = lines.last().map(|(n, _, _)| *n).unwrap_or(1);
    let width = max_no.to_string().len();
    let mut out = String::new();
    for (idx, (line_no, text, in_span)) in lines.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if context_lines > 0 {
            let marker = if *in_span { '>' } else { ' ' };
            out.push_str(&format!("{marker} {line_no:>width$} | {text}"));
        } else {
            out.push_str(&format!("{line_no:>width$} | {text}"));
        }
    }
    out
}

fn tool_get_rubric(repo_dir: &Path) -> Result<String, String> {
    let defaults = resolve_chat_defaults(repo_dir)?;
    serde_json::to_string_pretty(&json!({
        "rubric": defaults.review_rubric,
        "configured": defaults.review_rubric.is_some(),
        "configKeys": ["untangle.reviewRubric", "untangle.reviewPrompt", "review.rubric", "review.prompt"],
    }))
    .map_err(|e| format!("failed to serialize rubric: {e}"))
}

fn tool_set_rubric(repo_dir: &Path, args: &Value) -> Result<String, String> {
    let scope = args.get("scope").and_then(Value::as_str).unwrap_or("local");
    let scope_flag = match scope {
        "local" => "--local",
        "global" => "--global",
        other => {
            return Err(format!(
                "invalid scope `{other}` (expected 'local' or 'global')"
            ))
        }
    };
    let clear = args.get("clear").and_then(Value::as_bool).unwrap_or(false);

    if clear {
        let out = Command::new("git")
            .current_dir(repo_dir)
            .args(["config", scope_flag, "--unset-all", "untangle.reviewRubric"])
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .map_err(|e| format!("failed to execute git config: {e}"))?;
        if !out.status.success() && out.status.code() != Some(5) {
            return Err(format!(
                "git config unset failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        return serde_json::to_string_pretty(&json!({
            "cleared": true,
            "scope": scope,
            "key": "untangle.reviewRubric",
        }))
        .map_err(|e| format!("failed to serialize result: {e}"));
    }

    let rubric = args
        .get("rubric")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing required `rubric` string (or pass `clear: true`)".to_owned())?;

    let out = Command::new("git")
        .current_dir(repo_dir)
        .args([
            "config",
            scope_flag,
            "--replace-all",
            "untangle.reviewRubric",
            rubric,
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("failed to execute git config: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git config set failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    serde_json::to_string_pretty(&json!({
        "saved": true,
        "scope": scope,
        "key": "untangle.reviewRubric",
        "rubric": rubric,
    }))
    .map_err(|e| format!("failed to serialize result: {e}"))
}

fn tool_list_comments(
    repo_dir: &Path,
    scope: &ReviewChatScope,
    args: &Value,
) -> Result<String, String> {
    let backend = open_backend(repo_dir)?;
    let session_filter = args
        .get("session")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(scope.session.as_deref())
        .map(normalize_review_session_name)
        .transpose()?;

    let rev_oid = match args
        .get("rev")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(r) => Some(backend.resolve_commit_oid(r).map_err(|e| e.to_string())?),
        None => None,
    };

    let path_filter = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_repo_path)
        .transpose()?;

    let side_filter = match args.get("side").and_then(Value::as_str) {
        Some("original") => Some(ReviewCommentSide::Original),
        Some("modified") => Some(ReviewCommentSide::Modified),
        Some(other) => {
            return Err(format!(
                "invalid `side` `{other}` (expected 'original' or 'modified')"
            ))
        }
        None => None,
    };

    let author_q = args
        .get("author")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let search_q = args
        .get("search")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let include_code = args
        .get("include_code")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let context_lines = args
        .get("context_lines")
        .and_then(Value::as_u64)
        .map(|n| n.min(20) as u32)
        .unwrap_or(0);
    let sort_by = args
        .get("sort")
        .and_then(Value::as_str)
        .unwrap_or("location");
    let format = args.get("format").and_then(Value::as_str).unwrap_or("json");

    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1, 500))
        .unwrap_or(100);

    let data =
        load_all_review_data(&backend, session_filter.as_deref()).map_err(|e| e.to_string())?;
    let mut filtered: Vec<ReviewComment> = data
        .comments
        .into_iter()
        .filter(|c| {
            if let Some(ref oid) = rev_oid {
                if &c.commit_oid != oid {
                    return false;
                }
            }
            if let Some(ref p) = path_filter {
                if &c.path != p {
                    return false;
                }
            }
            if let Some(side) = side_filter {
                if c.side != side {
                    return false;
                }
            }
            if let Some(ref aq) = author_q {
                if !c.author.to_ascii_lowercase().contains(aq) {
                    return false;
                }
            }
            if let Some(ref q) = search_q {
                let hay = format!(
                    "{}\n{}\n{}",
                    c.path.to_ascii_lowercase(),
                    c.body.to_ascii_lowercase(),
                    c.selected_text
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                );
                if !hay.contains(q) {
                    return false;
                }
            }
            true
        })
        .collect();

    match sort_by {
        "created" => filtered.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.start_line.cmp(&b.start_line))
        }),
        "updated" => filtered.sort_by(|a, b| {
            b.updated_at
                .unwrap_or(b.created_at)
                .cmp(&a.updated_at.unwrap_or(a.created_at))
                .then_with(|| a.path.cmp(&b.path))
        }),
        "session" => filtered.sort_by(|a, b| {
            a.session
                .cmp(&b.session)
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.start_line.cmp(&b.start_line))
        }),
        "commit" => filtered.sort_by(|a, b| {
            a.commit_oid
                .cmp(&b.commit_oid)
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.start_line.cmp(&b.start_line))
        }),
        _ => filtered.sort_by(|a, b| {
            a.path
                .cmp(&b.path)
                .then_with(|| a.start_line.cmp(&b.start_line))
                .then_with(|| a.start_column.cmp(&b.start_column))
                .then_with(|| a.created_at.cmp(&b.created_at))
        }),
    }

    let total = filtered.len();
    let truncated = total > limit;
    filtered.truncate(limit);

    let mut blob_cache: HashMap<(String, String), Option<String>> = HashMap::new();
    let mut parent_cache: HashMap<String, Option<String>> = HashMap::new();

    match format {
        "text" | "markdown" => {
            if filtered.is_empty() {
                return Ok("No matching review comments.".to_owned());
            }
            let mut out = String::new();
            for (idx, c) in filtered.iter().enumerate() {
                if idx > 0 {
                    out.push('\n');
                }
                let short_id = &c.id[..c.id.len().min(8)];
                let short_oid = &c.commit_oid[..c.commit_oid.len().min(10)];
                let span = format_span(c.start_line, c.start_column, c.end_line, c.end_column);
                let quote = if include_code {
                    let lines = resolve_comment_code_quote(
                        &backend,
                        &mut blob_cache,
                        &mut parent_cache,
                        c,
                        context_lines,
                    );
                    format_code_quote_block(&lines, context_lines)
                } else {
                    String::new()
                };

                if format == "markdown" {
                    out.push_str(&format!(
                        "### `{}`:{} (`{}`, `{short_oid}`, `{}` [{short_id}]) — {}\n",
                        c.path, span, c.side, c.session, c.author
                    ));
                    if !quote.is_empty() {
                        out.push_str(&format!("\n```\n{quote}\n```\n"));
                    }
                    out.push_str(&format!("\n{}\n", c.body));
                } else {
                    out.push_str(&format!(
                        "[{short_id}] ({}) {short_oid} {}:{} ({}) — {}\n",
                        c.session, c.path, span, c.side, c.author
                    ));
                    if !quote.is_empty() {
                        for l in quote.lines() {
                            out.push_str(&format!("  {l}\n"));
                        }
                    }
                    for l in c.body.lines() {
                        out.push_str(&format!("  > {l}\n"));
                    }
                }
            }
            Ok(out)
        }
        "json" => {
            let distinct_commits: BTreeSet<&str> =
                filtered.iter().map(|c| c.commit_oid.as_str()).collect();
            let enriched: Vec<Value> = filtered
                .iter()
                .map(|c| {
                    let mut v = serde_json::to_value(c).unwrap_or_else(|_| json!({}));
                    if include_code {
                        let lines = resolve_comment_code_quote(
                            &backend,
                            &mut blob_cache,
                            &mut parent_cache,
                            c,
                            context_lines,
                        );
                        let quote = format_code_quote_block(&lines, context_lines);
                        if !quote.is_empty() {
                            if let Some(obj) = v.as_object_mut() {
                                obj.insert("codeQuote".to_owned(), Value::String(quote));
                            }
                        }
                    }
                    v
                })
                .collect();
            serde_json::to_string_pretty(&json!({
                "total": total,
                "returned": filtered.len(),
                "truncated": truncated,
                "commits": distinct_commits,
                "comments": enriched,
            }))
            .map_err(|e| format!("failed to serialize comments: {e}"))
        }
        other => Err(format!(
            "invalid `format` `{other}` (expected 'json', 'text', or 'markdown')"
        )),
    }
}

fn tool_start_session(
    repo_dir: &Path,
    scope: &ReviewChatScope,
    args: &Value,
) -> Result<String, String> {
    let backend = open_backend(repo_dir)?;
    let raw_session = args
        .get("session")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing required parameter `session`".to_owned())?;
    let session = normalize_review_session_name(raw_session)?;
    let ref_name = review_session_ref(&session)?;

    let rev = args
        .get("rev")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(scope.rev.as_deref())
        .unwrap_or("HEAD");
    let commit_oid = backend.resolve_commit_oid(rev).map_err(|e| e.to_string())?;

    let existing = backend
        .list_notes(&ref_name)
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    let created = if !existing {
        let payload = ReviewSessionNotePayload::empty(&session, &commit_oid);
        let rendered = serialize_review_note_payload(&payload)?;
        backend
            .write_note(&ref_name, &commit_oid, rendered.as_bytes(), true)
            .map_err(|e| e.to_string())?;
        true
    } else {
        false
    };

    serde_json::to_string_pretty(&json!({
        "session": session,
        "ref": ref_name,
        "commitOid": commit_oid,
        "created": created,
    }))
    .map_err(|e| format!("failed to serialize result: {e}"))
}

fn tool_add_comment(
    repo_dir: &Path,
    scope: &ReviewChatScope,
    args: &Value,
) -> Result<String, String> {
    tool_add_comment_with_base(repo_dir, scope, args, None, None)
}

fn tool_add_comment_with_base(
    repo_dir: &Path,
    scope: &ReviewChatScope,
    args: &Value,
    base_rev_override: Option<&str>,
    default_author: Option<&str>,
) -> Result<String, String> {
    let backend = open_backend(repo_dir)?;
    let raw_session = args
        .get("session")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(scope.session.as_deref())
        .ok_or_else(|| {
            "missing `session` parameter (specify a review session name or start one first)"
                .to_owned()
        })?;
    let session = normalize_review_session_name(raw_session)?;
    let ref_name = review_session_ref(&session)?;

    let rev = args
        .get("rev")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(scope.rev.as_deref())
        .unwrap_or("HEAD");
    let commit_oid = backend.resolve_commit_oid(rev).map_err(|e| e.to_string())?;

    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required parameter `path`".to_owned())?;
    let path = normalize_repo_path(raw_path)?;

    let body = args
        .get("body")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing or empty `body`".to_owned())?
        .to_owned();

    let start_line = args
        .get("start_line")
        .and_then(Value::as_u64)
        .ok_or_else(|| "missing required integer `start_line`".to_owned())?
        .max(1) as u32;
    let end_line = args
        .get("end_line")
        .and_then(Value::as_u64)
        .map(|n| (n as u32).max(start_line))
        .unwrap_or(start_line);
    let start_column = args
        .get("start_column")
        .and_then(Value::as_u64)
        .map(|n| (n as u32).max(1))
        .unwrap_or(1);
    let (end_column, end_col_explicit) = match args.get("end_column").and_then(Value::as_u64) {
        Some(n) => ((n as u32).max(1), true),
        None => (1, false),
    };

    let side = match args.get("side").and_then(Value::as_str) {
        Some("original") => ReviewCommentSide::Original,
        _ => ReviewCommentSide::Modified,
    };

    let blob_commit = match side {
        ReviewCommentSide::Modified => Some(commit_oid.clone()),
        ReviewCommentSide::Original => match base_rev_override {
            Some(base) if base == EMPTY_TREE_OID => None,
            Some(base) => Some(
                backend
                    .resolve_commit_oid(base)
                    .map_err(|e| e.to_string())?,
            ),
            None => backend
                .parent_commit_oid(&commit_oid)
                .map_err(|e| e.to_string())?,
        },
    };
    let file_content = match blob_commit {
        Some(ref oid) => backend
            .read_blob_at_commit(oid, &path)
            .map_err(|e| e.to_string())?,
        None => None,
    };

    let span = resolve_span_with_file(
        CodeSpan {
            start_line,
            start_column,
            end_line,
            end_column,
            end_col_explicit,
        },
        file_content.as_deref(),
    );
    let selected_text = file_content
        .as_deref()
        .and_then(|src| extract_selected_text(src, &span));

    let author = match args
        .get("author")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(default_author)
    {
        Some(a) => a.to_owned(),
        None => backend
            .get_config("user.name")
            .ok()
            .flatten()
            .unwrap_or_else(|| DEFAULT_REVIEW_AUTHOR.to_owned()),
    };

    let comment = ReviewComment {
        id: generate_uuid_v4(),
        session: session.clone(),
        commit_oid: commit_oid.clone(),
        path,
        start_line: span.start_line,
        start_column: span.start_column,
        end_line: span.end_line,
        end_column: span.end_column,
        side,
        selected_text,
        body,
        author,
        created_at: now_epoch_ms(),
        updated_at: None,
    };

    let mut payload = match backend
        .read_note(&ref_name, &commit_oid)
        .map_err(|e| e.to_string())?
    {
        Some(raw) => {
            let text = String::from_utf8_lossy(raw.as_slice());
            parse_review_note_payload(&text, &session, &commit_oid)
                .unwrap_or_else(|_| ReviewSessionNotePayload::empty(&session, &commit_oid))
        }
        None => ReviewSessionNotePayload::empty(&session, &commit_oid),
    };
    payload.comments.push(comment.clone());

    let rendered = serialize_review_note_payload(&payload)?;
    backend
        .write_note(&ref_name, &commit_oid, rendered.as_bytes(), true)
        .map_err(|e| e.to_string())?;

    serde_json::to_string_pretty(&comment).map_err(|e| format!("failed to serialize comment: {e}"))
}

fn tool_update_comment(
    repo_dir: &Path,
    scope: &ReviewChatScope,
    args: &Value,
) -> Result<String, String> {
    let backend = open_backend(repo_dir)?;
    let comment_id = args
        .get("comment_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required parameter `comment_id`".to_owned())?;
    let body = args
        .get("body")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing or empty `body`".to_owned())?
        .to_owned();
    let session = args
        .get("session")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(scope.session.as_deref());
    let rev = args
        .get("rev")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut loc = locate_comment(&backend, comment_id, session, rev).map_err(|e| e.to_string())?;
    let comment = &mut loc.payload.comments[loc.index];
    comment.body = body;
    comment.updated_at = Some(now_epoch_ms());
    let updated = comment.clone();

    let rendered = serialize_review_note_payload(&loc.payload)?;
    backend
        .write_note(&loc.ref_name, &loc.commit_oid, rendered.as_bytes(), true)
        .map_err(|e| e.to_string())?;

    serde_json::to_string_pretty(&updated).map_err(|e| format!("failed to serialize comment: {e}"))
}

fn tool_delete_comment(
    repo_dir: &Path,
    scope: &ReviewChatScope,
    args: &Value,
) -> Result<String, String> {
    let backend = open_backend(repo_dir)?;
    let comment_id = args
        .get("comment_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required parameter `comment_id`".to_owned())?;
    let session = args
        .get("session")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(scope.session.as_deref());
    let rev = args
        .get("rev")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut loc = locate_comment(&backend, comment_id, session, rev).map_err(|e| e.to_string())?;
    let removed = loc.payload.comments.remove(loc.index);
    let rendered = serialize_review_note_payload(&loc.payload)?;
    backend
        .write_note(&loc.ref_name, &loc.commit_oid, rendered.as_bytes(), true)
        .map_err(|e| e.to_string())?;

    serde_json::to_string_pretty(&json!({
        "deleted": true,
        "comment": removed,
        "remainingInCommit": loc.payload.comments.len(),
    }))
    .map_err(|e| format!("failed to serialize result: {e}"))
}

fn tool_recollect(
    repo_dir: &Path,
    scope: &ReviewChatScope,
    args: &Value,
) -> Result<String, String> {
    let backend = open_backend(repo_dir)?;
    let raw_session = args
        .get("session")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(scope.session.as_deref())
        .ok_or_else(|| "missing `session` parameter to recollect".to_owned())?;
    let target_rev = args
        .get("target_rev")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("HEAD");
    let fork_session = args
        .get("fork_session")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let dry_run = args
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let report = recollect_review_session(&backend, raw_session, target_rev, fork_session, dry_run)
        .map_err(|e| e.to_string())?;

    serde_json::to_string_pretty(&report).map_err(|e| format!("failed to serialize report: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use commit_untangle_git::tempdir::TempDir;
    use std::fs;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .output()
            .expect("git command should run");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[test]
    fn mcp_review_end_to_end_and_recollect_fork_and_inplace() {
        let tmp = TempDir::new("mcp-review-e2e").unwrap();
        let dir = tmp.path();
        git(dir, &["init", "-b", "main"]);
        git(dir, &["config", "user.name", "Tester"]);
        git(dir, &["config", "user.email", "tester@example.com"]);
        fs::write(
            dir.join("app.rs"),
            "fn main() {\n    let keep_me = 1;\n    let drop_me = 2;\n}\n",
        )
        .unwrap();
        git(dir, &["add", "app.rs"]);
        git(dir, &["commit", "-m", "initial commit"]);
        let c1 = git(dir, &["rev-parse", "HEAD"]);

        let scope = ReviewChatScope {
            session: Some("audit".to_owned()),
            rev: Some(c1.clone()),
        };

        // Start session & add 2 comments on c1
        let start = execute_review_tool(
            dir,
            &scope,
            "review_start_session",
            &json!({ "session": "audit", "rev": c1 }),
        );
        assert!(!start.is_error, "{}", start.text);

        let add1 = execute_review_tool(
            dir,
            &scope,
            "review_add_comment",
            &json!({
                "path": "app.rs",
                "start_line": 2,
                "end_line": 2,
                "body": "Rename keep_me to something descriptive."
            }),
        );
        assert!(!add1.is_error, "{}", add1.text);
        let c1_json: Value = serde_json::from_str(&add1.text).unwrap();
        let id1 = c1_json["id"].as_str().unwrap().to_owned();

        let add2 = execute_review_tool(
            dir,
            &scope,
            "review_add_comment",
            &json!({
                "path": "app.rs",
                "start_line": 3,
                "end_line": 3,
                "body": "drop_me looks unused."
            }),
        );
        assert!(!add2.is_error, "{}", add2.text);

        // Update comment 1
        let upd = execute_review_tool(
            dir,
            &scope,
            "review_update_comment",
            &json!({
                "comment_id": id1,
                "body": "Rename keep_me to initial_count."
            }),
        );
        assert!(!upd.is_error, "{}", upd.text);

        // Create commit c2 where keep_me shifts down 2 lines and drop_me is removed
        fs::write(
            dir.join("app.rs"),
            "// banner 1\n// banner 2\nfn main() {\n    let keep_me = 1;\n}\n",
        )
        .unwrap();
        git(dir, &["add", "app.rs"]);
        git(dir, &["commit", "-m", "refactor app.rs"]);
        let c2 = git(dir, &["rev-parse", "HEAD"]);

        // 1. Fork recollection onto c2
        let fork_res = execute_review_tool(
            dir,
            &scope,
            "review_recollect",
            &json!({
                "session": "audit",
                "target_rev": c2,
                "fork_session": "audit-c2"
            }),
        );
        assert!(!fork_res.is_error, "{}", fork_res.text);
        let fork_report: Value = serde_json::from_str(&fork_res.text).unwrap();
        assert_eq!(fork_report["forked"], true);
        assert_eq!(fork_report["keptCount"], 1);
        assert_eq!(fork_report["relocatedCount"], 1);
        assert_eq!(fork_report["droppedCount"], 1);

        // Original session `audit` still has 2 comments on c1
        let orig_list = execute_review_tool(
            dir,
            &scope,
            "review_list_comments",
            &json!({ "session": "audit" }),
        );
        let orig_val: Value = serde_json::from_str(&orig_list.text).unwrap();
        assert_eq!(orig_val["total"], 2);

        // Forked session `audit-c2` has 1 comment on c2 at line 4
        let fork_list = execute_review_tool(
            dir,
            &scope,
            "review_list_comments",
            &json!({ "session": "audit-c2" }),
        );
        let fork_val: Value = serde_json::from_str(&fork_list.text).unwrap();
        assert_eq!(fork_val["total"], 1);
        assert_eq!(fork_val["comments"][0]["commitOid"], c2);
        assert_eq!(fork_val["comments"][0]["startLine"], 4);

        // 2. In-place consolidation of `audit` onto c2 removes note on c1
        let inplace_res = execute_review_tool(
            dir,
            &scope,
            "review_recollect",
            &json!({
                "session": "audit",
                "target_rev": c2
            }),
        );
        assert!(!inplace_res.is_error, "{}", inplace_res.text);
        let inplace_report: Value = serde_json::from_str(&inplace_res.text).unwrap();
        assert_eq!(inplace_report["forked"], false);
        assert_eq!(inplace_report["keptCount"], 1);
        assert_eq!(inplace_report["droppedCount"], 1);
        assert_eq!(inplace_report["removedNoteCommits"][0], c1);

        let after_list = execute_review_tool(
            dir,
            &scope,
            "review_list_comments",
            &json!({ "session": "audit" }),
        );
        let after_val: Value = serde_json::from_str(&after_list.text).unwrap();
        assert_eq!(after_val["total"], 1);
        assert_eq!(after_val["comments"][0]["commitOid"], c2);
        assert!(
            after_val["comments"][0]["codeQuote"]
                .as_str()
                .unwrap_or("")
                .contains("4 |     let keep_me = 1;"),
            "review_list_comments must include line-numbered codeQuote by default: {}",
            after_list.text
        );

        // Markdown format with context lines
        let md_list = execute_review_tool(
            dir,
            &scope,
            "review_list_comments",
            &json!({
                "session": "audit",
                "format": "markdown",
                "context_lines": 1
            }),
        );
        assert!(!md_list.is_error, "{}", md_list.text);
        assert!(md_list.text.contains("3 | fn main() {"));
        assert!(md_list.text.contains("> 4 |     let keep_me = 1;"));

        // review_set_rubric + review_get_rubric + clear
        let set_r = execute_review_tool(
            dir,
            &scope,
            "review_set_rubric",
            &json!({ "rubric": "Check bounds.\nCheck panics.", "scope": "local" }),
        );
        assert!(!set_r.is_error, "{}", set_r.text);

        let get_r = execute_review_tool(dir, &scope, "review_get_rubric", &json!({}));
        assert!(!get_r.is_error, "{}", get_r.text);
        let get_val: Value = serde_json::from_str(&get_r.text).unwrap();
        assert_eq!(get_val["configured"], true);
        assert_eq!(get_val["rubric"], "Check bounds.\nCheck panics.");

        let clr_r = execute_review_tool(
            dir,
            &scope,
            "review_set_rubric",
            &json!({ "clear": true, "scope": "local" }),
        );
        assert!(!clr_r.is_error, "{}", clr_r.text);
    }
}
