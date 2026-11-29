use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

use crate::mcp_log::{
    cap_output, clamp_max_bytes, git_list_notes_schema, git_show_notes_schema, run_git_readonly,
    tool_git_blame, tool_git_file_history, tool_git_list_notes, tool_git_show_commit,
    tool_git_show_notes, validate_non_flag, McpToolCallResult,
};

pub const MCP_DIFF_SERVER_NAME: &str = "git-chat-diff-mcp";

/// Parsed parameters scoping a `git chat diff` MCP session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DiffScope {
    /// Human-readable original command (e.g. `git diff main..HEAD -- src/`).
    pub command_display: String,
    /// Whether `--cached` / `--staged` was requested.
    pub cached: bool,
    /// Whether `--merge-base` or a symmetric `A...B` range was requested.
    pub merge_base: bool,
    /// Revision or range arguments (0, 1, or 2 entries).
    pub revs: Vec<String>,
    /// Safe read-only diff behavior flags preserved across tool calls (e.g. `-w`, `-M`, `--histogram`).
    pub diff_flags: Vec<String>,
    /// Pathspecs restricting the diff (empty means whole repository).
    pub pathspecs: Vec<String>,
    /// True if the user explicitly passed a summary-only output flag (`--stat`, `--name-only`, etc.).
    pub user_requested_summary_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffSide {
    Rev(String),
    Index,
    Worktree,
}

impl DiffScope {
    /// Parses `git diff` arguments (excluding the leading `"diff"` subcommand) into a `DiffScope`.
    pub fn from_diff_args(repo_dir: &Path, diff_args: &[OsString]) -> Self {
        let mut scope = DiffScope::default();
        let display_parts: Vec<String> = diff_args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        scope.command_display = if display_parts.is_empty() {
            "git diff".to_owned()
        } else {
            format!("git diff {}", display_parts.join(" "))
        };

        let mut after_double_dash = false;
        let mut seen_range = false;
        let mut i = 0usize;

        while i < display_parts.len() {
            let arg = &display_parts[i];
            if after_double_dash {
                scope.pathspecs.push(arg.clone());
                i += 1;
                continue;
            }
            if arg == "--" {
                after_double_dash = true;
                i += 1;
                continue;
            }

            if arg.starts_with('-') {
                match arg.as_str() {
                    "--cached" | "--staged" => {
                        scope.cached = true;
                    }
                    "--merge-base" => {
                        scope.merge_base = true;
                    }
                    "--stat" | "--numstat" | "--shortstat" | "--name-only" | "--name-status"
                    | "--summary" | "--raw" | "--dirstat" => {
                        scope.user_requested_summary_only = true;
                    }
                    "-p" | "--patch" | "-u" | "--no-patch" | "-s" | "--color" | "--no-color"
                    | "--exit-code" | "--quiet" | "--check" | "--no-pager" => {
                        // Presentation/status-only flags: handled by individual tools.
                    }
                    "-w"
                    | "--ignore-all-space"
                    | "-b"
                    | "--ignore-space-change"
                    | "--ignore-space-at-eol"
                    | "--ignore-cr-at-eol"
                    | "--ignore-blank-lines"
                    | "-R"
                    | "--patience"
                    | "--histogram"
                    | "--minimal"
                    | "--myers"
                    | "--no-renames"
                    | "--find-copies-harder"
                    | "-W"
                    | "--function-context"
                    | "-M"
                    | "--find-renames"
                    | "-C"
                    | "--find-copies"
                    | "--ignore-submodules"
                    | "--no-ext-diff" => {
                        scope.diff_flags.push(arg.clone());
                    }
                    "--diff-filter" | "-U" | "--unified" | "--inter-hunk-context" => {
                        scope.diff_flags.push(arg.clone());
                        if let Some(val) = display_parts.get(i + 1) {
                            scope.diff_flags.push(val.clone());
                            i += 1;
                        }
                    }
                    other if other.starts_with("--stat=") || other.starts_with("--dirstat=") => {
                        scope.user_requested_summary_only = true;
                    }
                    other if other.starts_with("--color=") || other.starts_with("--word-diff") => {}
                    other
                        if other.starts_with("--find-renames=")
                            || other.starts_with("--find-copies=")
                            || other.starts_with("--diff-filter=")
                            || other.starts_with("--unified=")
                            || other.starts_with("--inter-hunk-context=")
                            || other.starts_with("--ignore-submodules=")
                            || other.starts_with("--relative=")
                            || other.starts_with("-M")
                            || other.starts_with("-C")
                            || other.starts_with("-U") =>
                    {
                        scope.diff_flags.push(arg.clone());
                    }
                    _ => {
                        // Unknown flag: ignore in internal tool invocations to avoid breaking
                        // read-only formatting commands.
                    }
                }
                i += 1;
                continue;
            }

            // Positional argument before `--`: determine whether it is a revision/range or pathspec.
            if !seen_range && scope.revs.len() < 2 {
                if arg.contains("...") {
                    scope.merge_base = true;
                    scope.revs.push(arg.clone());
                    seen_range = true;
                    i += 1;
                    continue;
                }
                if arg.contains("..") {
                    scope.revs.push(arg.clone());
                    seen_range = true;
                    i += 1;
                    continue;
                }
                if is_git_revision(repo_dir, arg) {
                    scope.revs.push(arg.clone());
                    i += 1;
                    continue;
                }
            }

            scope.pathspecs.push(arg.clone());
            i += 1;
        }

        scope
    }

    /// Base `git diff ...` arguments reflecting this scope (excluding pathspecs).
    pub fn diff_base_args(&self) -> Vec<String> {
        let mut cmd = vec!["diff".to_owned()];
        if self.cached {
            cmd.push("--cached".to_owned());
        }
        if self.merge_base && !self.revs.iter().any(|r| r.contains("...")) {
            cmd.push("--merge-base".to_owned());
        }
        cmd.extend(self.diff_flags.iter().cloned());
        cmd.extend(self.revs.iter().cloned());
        cmd
    }

    /// Appends scoped pathspec arguments, validating `requested_path` against `self.pathspecs`.
    pub fn append_scoped_path(
        &self,
        cmd: &mut Vec<String>,
        requested_path: Option<&str>,
    ) -> Result<(), String> {
        match requested_path.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw_path) => {
                let path = validate_non_flag("path", raw_path)?;
                if !self.path_within_scope(&path) {
                    return Err(format!(
                        "path `{path}` is outside the diff scope pathspecs ({})",
                        self.pathspecs.join(", ")
                    ));
                }
                cmd.push("--".to_owned());
                cmd.push(path);
            }
            None => {
                if !self.pathspecs.is_empty() {
                    cmd.push("--".to_owned());
                    cmd.extend(self.pathspecs.iter().cloned());
                }
            }
        }
        Ok(())
    }

    /// Checks whether `path` falls within `self.pathspecs` (always true if `self.pathspecs` is empty).
    pub fn path_within_scope(&self, path: &str) -> bool {
        if self.pathspecs.is_empty() {
            return true;
        }
        let norm_p = normalize_rel_path(path);
        for spec in &self.pathspecs {
            if spec == "." || spec == "./" {
                return true;
            }
            // Pathspec globs or git pathspec magic (`:(...)`) are delegated to Git.
            if spec.contains('*')
                || spec.contains('?')
                || spec.contains('[')
                || spec.starts_with(":(")
            {
                return true;
            }
            let norm_spec = normalize_rel_path(spec);
            if norm_p == norm_spec || norm_p.starts_with(&format!("{norm_spec}/")) {
                return true;
            }
        }
        false
    }

    /// Returns the commit range covered by this diff, when comparing revisions.
    pub fn commit_range(&self) -> Option<String> {
        if self.revs.is_empty() {
            return None;
        }
        if self.revs.len() == 1 {
            let r = &self.revs[0];
            if r.contains("...") {
                let (left, right) = r.split_once("...").unwrap_or(("", ""));
                let l = if left.is_empty() { "HEAD" } else { left };
                let ri = if right.is_empty() { "HEAD" } else { right };
                return Some(format!("{l}...{ri}"));
            }
            if r.contains("..") {
                let (left, right) = r.split_once("..").unwrap_or(("", ""));
                let l = if left.is_empty() { "HEAD" } else { left };
                let ri = if right.is_empty() { "HEAD" } else { right };
                return Some(format!("{l}..{ri}"));
            }
            if r == "HEAD" {
                return None;
            }
            return Some(format!("{r}..HEAD"));
        }
        let a = &self.revs[0];
        let b = &self.revs[1];
        if self.merge_base {
            Some(format!("{a}...{b}"))
        } else {
            Some(format!("{a}..{b}"))
        }
    }

    /// Returns the target/right-hand revision for default history, blame, and notes lookups.
    pub fn target_rev(&self) -> String {
        if self.revs.is_empty() {
            return "HEAD".to_owned();
        }
        if self.revs.len() == 1 {
            let r = &self.revs[0];
            if let Some((_, right)) = r.split_once("...") {
                return if right.is_empty() {
                    "HEAD".to_owned()
                } else {
                    right.to_owned()
                };
            }
            if let Some((_, right)) = r.split_once("..") {
                return if right.is_empty() {
                    "HEAD".to_owned()
                } else {
                    right.to_owned()
                };
            }
            return "HEAD".to_owned();
        }
        self.revs[1].clone()
    }

    /// Resolves the `(before, after)` sides of this diff for file inspection.
    pub fn before_and_after_sides(&self, repo_dir: &Path) -> Result<(DiffSide, DiffSide), String> {
        if self.revs.is_empty() {
            return if self.cached {
                Ok((DiffSide::Rev("HEAD".to_owned()), DiffSide::Index))
            } else {
                Ok((DiffSide::Index, DiffSide::Worktree))
            };
        }
        if self.revs.len() == 1 {
            let r = &self.revs[0];
            if let Some((left, right)) = r.split_once("...") {
                let l = if left.is_empty() { "HEAD" } else { left };
                let ri = if right.is_empty() { "HEAD" } else { right };
                let mb = run_git_readonly(
                    repo_dir,
                    &["merge-base".to_owned(), l.to_owned(), ri.to_owned()],
                )?
                .trim()
                .to_owned();
                return Ok((DiffSide::Rev(mb), DiffSide::Rev(ri.to_owned())));
            }
            if let Some((left, right)) = r.split_once("..") {
                let l = if left.is_empty() { "HEAD" } else { left };
                let ri = if right.is_empty() { "HEAD" } else { right };
                return Ok((DiffSide::Rev(l.to_owned()), DiffSide::Rev(ri.to_owned())));
            }
            return if self.cached {
                Ok((DiffSide::Rev(r.clone()), DiffSide::Index))
            } else {
                Ok((DiffSide::Rev(r.clone()), DiffSide::Worktree))
            };
        }
        let a = &self.revs[0];
        let b = &self.revs[1];
        if self.merge_base {
            let mb = run_git_readonly(repo_dir, &["merge-base".to_owned(), a.clone(), b.clone()])?
                .trim()
                .to_owned();
            Ok((DiffSide::Rev(mb), DiffSide::Rev(b.clone())))
        } else {
            Ok((DiffSide::Rev(a.clone()), DiffSide::Rev(b.clone())))
        }
    }

    /// Concise human-readable description of the diff scope for prompts and `/context`.
    pub fn describe(&self) -> String {
        let mode = if self.revs.is_empty() {
            if self.cached {
                "staged changes (HEAD vs index)".to_owned()
            } else {
                "unstaged working-tree changes (index vs worktree)".to_owned()
            }
        } else if self.revs.len() == 1 && !self.revs[0].contains("..") {
            if self.cached {
                format!("staged changes ({} vs index)", self.revs[0])
            } else {
                format!("working-tree changes ({} vs worktree)", self.revs[0])
            }
        } else {
            format!("revisions `{}`", self.revs.join(" "))
        };
        if self.pathspecs.is_empty() {
            mode
        } else {
            format!("{mode}, pathspecs: {}", self.pathspecs.join(", "))
        }
    }
}

fn normalize_rel_path(p: &str) -> &str {
    let mut s = p.trim();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    s.trim_end_matches('/')
}

fn is_git_revision(repo_dir: &Path, candidate: &str) -> bool {
    if candidate.is_empty() || candidate.starts_with('-') {
        return false;
    }
    Command::new("git")
        .current_dir(repo_dir)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{candidate}^{{object}}"),
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Returns the MCP tool schemas exposed by the scoped `git chat diff` server.
pub fn mcp_diff_tool_schemas() -> Vec<Value> {
    vec![
        json!({
            "name": "git_diff_stat",
            "description": "Show the file-by-file --stat and --name-status summary for the scoped diff, optionally narrowed to a path within scope.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Optional file or directory path within the diff scope." },
                    "max_bytes": { "type": "integer", "description": "Maximum output bytes (default 16384, max 65536)." }
                }
            }
        }),
        json!({
            "name": "git_diff_patch",
            "description": "Inspect the unified diff patch for the scoped diff, optionally filtered to a specific file/directory within scope and configurable context lines.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Optional file or directory path within the diff scope." },
                    "context_lines": { "type": "integer", "description": "Number of unified context lines (-U<n>, default 3, max 50)." },
                    "max_bytes": { "type": "integer", "description": "Maximum output bytes (default 16384, max 65536)." }
                }
            }
        }),
        json!({
            "name": "git_diff_search",
            "description": "Search within the scoped diff for added/removed literal strings (-S pickaxe) or regex patterns (-G pickaxe).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query string or regex." },
                    "mode": {
                        "type": "string",
                        "enum": ["pickaxe_string", "pickaxe_regex"],
                        "description": "Search mode: 'pickaxe_string' (-S) or 'pickaxe_regex' (-G). Default: 'pickaxe_string'."
                    },
                    "path": { "type": "string", "description": "Optional file or directory path within the diff scope." },
                    "stat_only": { "type": "boolean", "description": "If true, return matching file names and --stat only (default false)." },
                    "max_bytes": { "type": "integer", "description": "Maximum output bytes (default 16384, max 65536)." }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "git_diff_show_file",
            "description": "Read a file from the 'after' (target/new) or 'before' (base/old) side of the scoped diff (supports commits, staged index, and working tree), optionally sliced by line range.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Repository-relative file path within the diff scope." },
                    "side": {
                        "type": "string",
                        "enum": ["after", "before"],
                        "description": "Which side of the diff to read: 'after' (default) or 'before'."
                    },
                    "rev": { "type": "string", "description": "Optional explicit revision override (e.g. 'HEAD~1') instead of 'before'/'after'." },
                    "start_line": { "type": "integer", "description": "1-based start line number (optional)." },
                    "end_line": { "type": "integer", "description": "1-based end line number (optional)." },
                    "max_bytes": { "type": "integer", "description": "Maximum output bytes (default 16384, max 65536)." }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "git_diff_commits",
            "description": "List commits covered by the diff's revision range (scoped to the diff's pathspecs), with pagination and optional Git notes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "description": "Maximum number of commits to return (default 20, max 200)." },
                    "skip": { "type": "integer", "description": "Number of commits to skip for pagination (default 0)." },
                    "author": { "type": "string", "description": "Filter commits by author name or email pattern." },
                    "grep": { "type": "string", "description": "Filter commits whose message matches this pattern." },
                    "path": { "type": "string", "description": "Optional file or directory path within the diff scope." },
                    "stat": { "type": "boolean", "description": "Include file diffstat for each commit." },
                    "include_notes": { "type": "boolean", "description": "Include Git notes from all refs/notes/* namespaces for each commit (default false)." },
                    "max_bytes": { "type": "integer", "description": "Maximum output bytes (default 16384, max 65536)." }
                }
            }
        }),
        json!({
            "name": "git_show_commit",
            "description": "Inspect a specific commit's full metadata, commit message, attached Git notes (all refs/notes/* by default), file stats, and optionally its unified diff.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "rev": { "type": "string", "description": "Commit hash, branch, tag, or revision expression (e.g. 'HEAD', 'HEAD~2', 'abc1234')." },
                    "stat_only": { "type": "boolean", "description": "If true, show only commit metadata and --stat without patch hunks." },
                    "path": { "type": "string", "description": "Restrict diff output to a specific file or directory path." },
                    "include_notes": { "type": "boolean", "description": "Include Git notes from all refs/notes/* namespaces (default true)." },
                    "max_bytes": { "type": "integer", "description": "Maximum output bytes (default 16384, max 65536)." }
                },
                "required": ["rev"]
            }
        }),
        json!({
            "name": "git_file_history",
            "description": "Follow the revision history of a file across renames (`git log --follow`), defaulting to the diff's target revision.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Repository-relative file path." },
                    "rev": { "type": "string", "description": "Starting revision (defaults to the diff's target revision)." },
                    "limit": { "type": "integer", "description": "Maximum commits to return (default 20, max 100)." },
                    "skip": { "type": "integer", "description": "Number of commits to skip for pagination (default 0)." },
                    "with_patch": { "type": "boolean", "description": "Include patch diffs for each commit (default false)." },
                    "max_bytes": { "type": "integer", "description": "Maximum output bytes (default 16384, max 65536)." }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "git_blame",
            "description": "Show line-by-line commit attribution (`git blame`) for a file, defaulting to the diff's target revision.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Repository-relative file path." },
                    "rev": { "type": "string", "description": "Revision to blame at (defaults to the diff's target revision)." },
                    "start_line": { "type": "integer", "description": "1-based start line number (optional)." },
                    "end_line": { "type": "integer", "description": "1-based end line number (optional)." },
                    "max_bytes": { "type": "integer", "description": "Maximum output bytes (default 16384, max 65536)." }
                },
                "required": ["path"]
            }
        }),
        git_list_notes_schema(true),
        git_show_notes_schema(false),
    ]
}

/// Executes a single scoped `git chat diff` MCP tool synchronously.
pub fn execute_diff_tool(
    repo_dir: &Path,
    scope: &DiffScope,
    name: &str,
    args: &Value,
) -> McpToolCallResult {
    let res = match name {
        "git_diff_stat" => tool_git_diff_stat(repo_dir, scope, args),
        "git_diff_patch" => tool_git_diff_patch(repo_dir, scope, args),
        "git_diff_search" => tool_git_diff_search(repo_dir, scope, args),
        "git_diff_show_file" => tool_git_diff_show_file(repo_dir, scope, args),
        "git_diff_commits" => tool_git_diff_commits(repo_dir, scope, args),
        "git_show_commit" => tool_git_show_commit(repo_dir, args),
        "git_file_history" => {
            let mut merged = args.clone();
            if merged
                .get("rev")
                .and_then(Value::as_str)
                .map(|s| s.trim().is_empty())
                .unwrap_or(true)
            {
                if let Some(obj) = merged.as_object_mut() {
                    obj.insert("rev".to_owned(), Value::String(scope.target_rev()));
                }
            }
            tool_git_file_history(repo_dir, &merged)
        }
        "git_blame" => {
            let mut merged = args.clone();
            if merged
                .get("rev")
                .and_then(Value::as_str)
                .map(|s| s.trim().is_empty())
                .unwrap_or(true)
            {
                if let Some(obj) = merged.as_object_mut() {
                    obj.insert("rev".to_owned(), Value::String(scope.target_rev()));
                }
            }
            tool_git_blame(repo_dir, &merged)
        }
        "git_list_notes" => {
            let default_range = scope.commit_range();
            tool_git_list_notes(repo_dir, args, default_range.as_deref())
        }
        "git_show_notes" => {
            let default_rev = scope.target_rev();
            tool_git_show_notes(repo_dir, args, Some(&default_rev))
        }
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

fn tool_git_diff_stat(repo_dir: &Path, scope: &DiffScope, args: &Value) -> Result<String, String> {
    let max_bytes = clamp_max_bytes(args);
    let req_path = args.get("path").and_then(Value::as_str);

    let mut stat_cmd = scope.diff_base_args();
    stat_cmd.insert(1, "--stat".to_owned());
    scope.append_scoped_path(&mut stat_cmd, req_path)?;
    let stat_out = run_git_readonly(repo_dir, &stat_cmd)?;

    let mut ns_cmd = scope.diff_base_args();
    ns_cmd.insert(1, "--name-status".to_owned());
    scope.append_scoped_path(&mut ns_cmd, req_path)?;
    let ns_out = run_git_readonly(repo_dir, &ns_cmd)?;

    if stat_out.trim().is_empty() && ns_out.trim().is_empty() {
        return Ok("(no differences in scope)".to_owned());
    }

    let mut combined = String::new();
    if !ns_out.trim().is_empty() {
        combined.push_str("=== Changed files (--name-status) ===\n");
        combined.push_str(&ns_out);
        if !combined.ends_with('\n') {
            combined.push('\n');
        }
    }
    if !stat_out.trim().is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str("=== Diffstat (--stat) ===\n");
        combined.push_str(&stat_out);
    }

    Ok(cap_output(&combined, max_bytes))
}

fn tool_git_diff_patch(repo_dir: &Path, scope: &DiffScope, args: &Value) -> Result<String, String> {
    let max_bytes = clamp_max_bytes(args);
    let req_path = args.get("path").and_then(Value::as_str);

    let mut cmd = scope.diff_base_args();
    if let Some(ctx) = args.get("context_lines").and_then(Value::as_u64) {
        let clamped = ctx.min(50);
        cmd.insert(1, format!("-U{clamped}"));
    }
    scope.append_scoped_path(&mut cmd, req_path)?;

    let out = run_git_readonly(repo_dir, &cmd)?;
    if out.trim().is_empty() {
        Ok("(no differences in scope)".to_owned())
    } else {
        Ok(cap_output(&out, max_bytes))
    }
}

fn tool_git_diff_search(
    repo_dir: &Path,
    scope: &DiffScope,
    args: &Value,
) -> Result<String, String> {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing required parameter `query`".to_owned())?;
    let mode = args
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("pickaxe_string");
    let stat_only = args
        .get("stat_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let max_bytes = clamp_max_bytes(args);
    let req_path = args.get("path").and_then(Value::as_str);

    let mut cmd = scope.diff_base_args();
    let pickaxe_flag = match mode {
        "pickaxe_string" => format!("-S{query}"),
        "pickaxe_regex" => format!("-G{query}"),
        other => {
            return Err(format!(
                "invalid search mode `{other}` (expected 'pickaxe_string' or 'pickaxe_regex')"
            ));
        }
    };
    cmd.insert(1, pickaxe_flag);
    if stat_only {
        cmd.insert(2, "--stat".to_owned());
        cmd.insert(3, "--name-status".to_owned());
    }
    scope.append_scoped_path(&mut cmd, req_path)?;

    let out = run_git_readonly(repo_dir, &cmd)?;
    if out.trim().is_empty() {
        Ok(format!(
            "(no changes in diff matched {mode} query `{query}`)"
        ))
    } else {
        Ok(cap_output(&out, max_bytes))
    }
}

fn tool_git_diff_show_file(
    repo_dir: &Path,
    scope: &DiffScope,
    args: &Value,
) -> Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required parameter `path`".to_owned())?;
    let path = validate_non_flag("path", raw_path)?;
    if !scope.path_within_scope(&path) {
        return Err(format!(
            "path `{path}` is outside the diff scope pathspecs ({})",
            scope.pathspecs.join(", ")
        ));
    }
    let max_bytes = clamp_max_bytes(args);

    let side = if let Some(explicit_rev) = args
        .get("rev")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        DiffSide::Rev(validate_non_flag("rev", explicit_rev)?)
    } else {
        let side_name = args.get("side").and_then(Value::as_str).unwrap_or("after");
        let (before, after) = scope.before_and_after_sides(repo_dir)?;
        match side_name {
            "before" => before,
            "after" => after,
            other => {
                return Err(format!(
                    "invalid `side` `{other}` (expected 'before' or 'after')"
                ));
            }
        }
    };

    let content = match side {
        DiffSide::Rev(rev) => {
            let spec = format!("{rev}:{path}");
            run_git_readonly(repo_dir, &["show".to_owned(), spec])?
        }
        DiffSide::Index => {
            let spec = format!(":{path}");
            run_git_readonly(repo_dir, &["show".to_owned(), spec])?
        }
        DiffSide::Worktree => {
            // Prevent directory traversal outside repo_dir.
            let rel = Path::new(&path);
            if rel.is_absolute()
                || rel
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return Err(format!("invalid repository-relative path `{path}`"));
            }
            let full = repo_dir.join(rel);
            let bytes = std::fs::read(&full)
                .map_err(|e| format!("failed to read working-tree file `{path}`: {e}"))?;
            String::from_utf8_lossy(&bytes).into_owned()
        }
    };

    let start_line = args
        .get("start_line")
        .and_then(Value::as_u64)
        .map(|n| n.max(1) as usize);
    let end_line = args
        .get("end_line")
        .and_then(Value::as_u64)
        .map(|n| n as usize);

    let sliced = if start_line.is_some() || end_line.is_some() {
        let s = start_line.unwrap_or(1);
        let e = end_line.unwrap_or(usize::MAX);
        if e < s {
            return Err("end_line must be >= start_line".to_owned());
        }
        let mut buf = String::new();
        for (idx, line) in content.lines().enumerate() {
            let line_no = idx + 1;
            if line_no >= s && line_no <= e {
                buf.push_str(&format!("{line_no}: {line}\n"));
            }
        }
        buf
    } else {
        content
    };

    Ok(cap_output(&sliced, max_bytes))
}

fn tool_git_diff_commits(
    repo_dir: &Path,
    scope: &DiffScope,
    args: &Value,
) -> Result<String, String> {
    let Some(range) = scope.commit_range() else {
        let head_info = run_git_readonly(
            repo_dir,
            &[
                "show".to_owned(),
                "-s".to_owned(),
                "--date=short".to_owned(),
                "--format=HEAD: %H | %ad | %an | %s".to_owned(),
                "HEAD".to_owned(),
            ],
        )
        .unwrap_or_else(|_| "(no HEAD commit)".to_owned());
        return Ok(format!(
            "This diff compares uncommitted changes ({}); there is no multi-commit revision range.\n{}",
            scope.describe(),
            head_info.trim()
        ));
    };

    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .clamp(1, 200);
    let skip = args.get("skip").and_then(Value::as_u64).unwrap_or(0);
    let include_notes = args
        .get("include_notes")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let max_bytes = clamp_max_bytes(args);
    let req_path = args.get("path").and_then(Value::as_str);

    let mut cmd = vec![
        "log".to_owned(),
        format!("--max-count={limit}"),
        format!("--skip={skip}"),
        "--date=short".to_owned(),
    ];
    if include_notes {
        cmd.push("--notes=*".to_owned());
        cmd.push("--format=%H | %ad | %an | %D | %s%+N".to_owned());
    } else {
        cmd.push("--format=%H | %ad | %an | %D | %s".to_owned());
    }

    if let Some(author) = args.get("author").and_then(Value::as_str) {
        if !author.trim().is_empty() {
            cmd.push(format!("--author={}", author.trim()));
        }
    }
    if let Some(grep) = args.get("grep").and_then(Value::as_str) {
        if !grep.trim().is_empty() {
            cmd.push("--regexp-ignore-case".to_owned());
            cmd.push(format!("--grep={}", grep.trim()));
        }
    }
    if args.get("stat").and_then(Value::as_bool) == Some(true) {
        cmd.push("--stat".to_owned());
    }
    cmd.push(range);
    scope.append_scoped_path(&mut cmd, req_path)?;

    let out = run_git_readonly(repo_dir, &cmd)?;
    if out.trim().is_empty() {
        Ok("(no commits in diff range)".to_owned())
    } else {
        Ok(cap_output(&out, max_bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_range_flags_and_pathspecs() {
        let dir = Path::new(".");
        let scope = DiffScope::from_diff_args(
            dir,
            &os(&[
                "-w",
                "--histogram",
                "main..HEAD",
                "--",
                "src/",
                "Cargo.toml",
            ]),
        );
        assert!(!scope.cached);
        assert!(!scope.merge_base);
        assert_eq!(scope.revs, vec!["main..HEAD"]);
        assert_eq!(scope.diff_flags, vec!["-w", "--histogram"]);
        assert_eq!(scope.pathspecs, vec!["src/", "Cargo.toml"]);
        assert_eq!(scope.commit_range().as_deref(), Some("main..HEAD"));
        assert_eq!(scope.target_rev(), "HEAD");
        assert!(scope.path_within_scope("src/lib.rs"));
        assert!(scope.path_within_scope("Cargo.toml"));
        assert!(!scope.path_within_scope("README.md"));
    }

    #[test]
    fn parses_cached_and_symmetric_range() {
        let dir = Path::new(".");
        let cached = DiffScope::from_diff_args(dir, &os(&["--staged", "--stat"]));
        assert!(cached.cached);
        assert!(cached.user_requested_summary_only);
        assert!(cached.revs.is_empty());
        assert_eq!(cached.commit_range(), None);

        let sym = DiffScope::from_diff_args(dir, &os(&["main...feature"]));
        assert!(sym.merge_base);
        assert_eq!(sym.revs, vec!["main...feature"]);
        assert_eq!(sym.commit_range().as_deref(), Some("main...feature"));
        assert_eq!(sym.target_rev(), "feature");
    }
}
