use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::PathBuf;

use anyhow::{bail, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use commit_untangle_core::review::{
    extract_selected_text, format_span, generate_uuid_v4, normalize_repo_path,
    normalize_review_session_name, now_epoch_ms, parse_review_note_payload, parse_span,
    resolve_span_with_file, review_session_ref, screen_comment_for_target,
    serialize_review_note_payload, session_name_from_ref, truncate_selected_text,
    validate_review_note_payload, CodeSpan, RecollectCommentStatus, RecollectReviewReport,
    ReviewComment, ReviewCommentSide, ReviewData, ReviewSessionNotePayload, ReviewSessionSummary,
    DEFAULT_REVIEW_AUTHOR, REVIEW_NOTES_REF_PREFIX,
};
use commit_untangle_git::GitCliBackend;
use serde::Serialize;

use crate::packaging::{render_completions_review, render_manpage_review, ShellKind};
use crate::{EXIT_OK, EXIT_PRECONDITION, EXIT_USAGE_OR_CONFIG};

const ACTIVE_SESSION_CONFIG_KEY: &str = "review.activeSession";

#[derive(Debug, Parser)]
#[command(
    name = "git-review",
    version,
    about = "Manage code review sessions and inline comments stored in Git notes (refs/notes/review/<name>.json)"
)]
pub struct ReviewCli {
    /// Run as if started in <REPO> instead of the current working directory
    #[arg(short = 'C', long = "repo", global = true)]
    pub repo: Option<PathBuf>,

    /// Generate shell completions (bash, zsh, fish, powershell) and exit
    #[arg(long = "generate-completions", value_name = "SHELL")]
    pub generate_completions: Option<String>,

    /// Generate roff manpage (git-review.1) to stdout and exit
    #[arg(long = "generate-manpage")]
    pub generate_manpage: bool,

    #[command(subcommand)]
    pub command: Option<ReviewCommand>,
}

#[derive(Debug, Subcommand)]
pub enum ReviewCommand {
    /// Start or resume a named review session (initializes refs/notes/review/<name>.json on HEAD)
    Start(ReviewStartArgs),
    /// Switch the active review session
    #[command(visible_alias = "switch")]
    Use(ReviewUseArgs),
    /// End the active review session without deleting any notes
    #[command(visible_alias = "stop")]
    End(ReviewEndArgs),
    /// Show the active review session and discovered sessions
    Status(ReviewStatusArgs),
    /// List all discovered review sessions under refs/notes/review/*.json
    Sessions(ReviewSessionsArgs),
    /// Delete a review session's Git notes ref (refs/notes/review/<name>.json)
    #[command(visible_alias = "delete-session")]
    Drop(ReviewDropArgs),
    /// Attach a review comment to a commit, file path, and code span
    #[command(visible_alias = "comment")]
    Add(ReviewAddArgs),
    /// Edit an existing review comment's body (updates updatedAt)
    #[command(visible_alias = "update")]
    Edit(ReviewEditArgs),
    /// Remove a review comment while preserving the session note
    #[command(visible_aliases = ["delete", "del"])]
    Rm(ReviewRmArgs),
    /// List review comments across sessions or filtered by session/commit/path
    #[command(visible_alias = "ls")]
    List(ReviewListArgs),
    /// Display review comments (or raw note JSON) attached to a commit
    Show(ReviewShowArgs),
    /// Validate review notes against the code-review JSON schema
    #[command(visible_alias = "validate")]
    Verify(ReviewVerifyArgs),
    /// Recollect a review session onto a target commit (in-place consolidation or fork), screening comments for applicability
    #[command(visible_alias = "consolidate")]
    Recollect(ReviewRecollectArgs),
}

#[derive(Debug, Args)]
pub struct ReviewStartArgs {
    /// Review session name (normalized to refs/notes/review/<name>.json)
    pub session: String,

    /// Commit to initialize the empty session note on [default: HEAD]
    #[arg(short = 'r', long = "rev", default_value = "HEAD")]
    pub rev: String,

    /// Do not set this session as active in local git config
    #[arg(long = "no-activate")]
    pub no_activate: bool,

    /// Emit JSON output
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ReviewUseArgs {
    /// Review session name to activate
    pub session: String,

    /// Emit JSON output
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ReviewEndArgs {
    /// Emit JSON output
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ReviewStatusArgs {
    /// Emit JSON output
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ReviewSessionsArgs {
    /// Emit JSON output
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ReviewDropArgs {
    /// Review session name to delete
    pub session: String,

    /// Emit JSON output
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ReviewAddArgs {
    /// Review session name (defaults to active session in review.activeSession)
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,

    /// Target commit revision [default: HEAD]
    #[arg(short = 'r', long = "rev", default_value = "HEAD")]
    pub rev: String,

    /// Repository-relative POSIX file path (e.g. src/config.ts)
    #[arg(short = 'p', long = "path")]
    pub path: String,

    /// Code span (e.g. 12, 12-14, 12:5-14:22, L12:5–L14:22)
    #[arg(short = 'l', long = "span", visible_alias = "lines")]
    pub span: Option<String>,

    /// 1-based inclusive starting line number
    #[arg(long = "start-line")]
    pub start_line: Option<u32>,

    /// 1-based inclusive starting column number
    #[arg(long = "start-col")]
    pub start_col: Option<u32>,

    /// 1-based inclusive ending line number
    #[arg(long = "end-line")]
    pub end_line: Option<u32>,

    /// 1-based inclusive ending column number
    #[arg(long = "end-col")]
    pub end_col: Option<u32>,

    /// Diff pane side: original or modified [default: modified]
    #[arg(long = "side", default_value = "modified")]
    pub side: ReviewCommentSide,

    /// Comment body (pass '-' to read from stdin)
    #[arg(short = 'm', long = "message", visible_alias = "body")]
    pub message: String,

    /// Author display name (defaults to git user.name or "GitScope User")
    #[arg(long = "author")]
    pub author: Option<String>,

    /// Explicit selected code excerpt (capped at 400 characters)
    #[arg(long = "selected-text")]
    pub selected_text: Option<String>,

    /// Skip automatic extraction of selectedText from the commit blob
    #[arg(long = "no-selected-text")]
    pub no_selected_text: bool,

    /// Emit JSON output
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ReviewEditArgs {
    /// Comment ID (exact UUID or unique prefix)
    pub id: String,

    /// Review session name (defaults to active session if set, else searches all sessions)
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,

    /// Optional commit revision to narrow search
    #[arg(short = 'r', long = "rev")]
    pub rev: Option<String>,

    /// New comment body (pass '-' to read from stdin)
    #[arg(short = 'm', long = "message", visible_alias = "body")]
    pub message: String,

    /// Emit JSON output
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ReviewRmArgs {
    /// Comment ID (exact UUID or unique prefix)
    pub id: String,

    /// Review session name (defaults to active session if set, else searches all sessions)
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,

    /// Optional commit revision to narrow search
    #[arg(short = 'r', long = "rev")]
    pub rev: Option<String>,

    /// Emit JSON output
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReviewListFormat {
    /// Human- and agent-readable multi-line output with quoted code (default)
    Text,
    /// Structured Markdown with fenced code blocks
    #[value(alias = "md")]
    Markdown,
    /// Single-line compact summary per comment (no code quote)
    #[value(alias = "oneline")]
    Compact,
    /// JSON output (same as --json)
    Json,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReviewGroupBy {
    /// Flat list (default)
    None,
    /// Group comments by repository-relative file path
    File,
    /// Group comments by commit OID
    Commit,
    /// Group comments by review session name
    Session,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReviewSortBy {
    /// Sort by file path, start line, start column, then creation time (default)
    Location,
    /// Sort by creation timestamp (oldest first)
    Created,
    /// Sort by last update timestamp (most recently updated first)
    Updated,
    /// Sort by review session, then file path and line
    Session,
    /// Sort by commit OID, then file path and line
    Commit,
}

#[derive(Debug, Args)]
pub struct ReviewListArgs {
    /// Filter to a specific review session
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,

    /// Show comments from all sessions even if a review session is active
    #[arg(long = "all")]
    pub all: bool,

    /// Filter to a specific commit revision
    #[arg(short = 'r', long = "rev")]
    pub rev: Option<String>,

    /// When --rev is set, also include parent commit's 'modified' comments (diff-pane behavior)
    #[arg(long = "include-parent")]
    pub include_parent: bool,

    /// Filter to a specific repository-relative file path
    #[arg(short = 'p', long = "path")]
    pub path: Option<String>,

    /// Filter by diff pane side (original or modified)
    #[arg(long = "side")]
    pub side: Option<ReviewCommentSide>,

    /// Filter by author name (case-insensitive substring match)
    #[arg(long = "author")]
    pub author: Option<String>,

    /// Filter comments matching text in body, path, or quoted code (case-insensitive substring)
    #[arg(short = 'g', long = "grep", value_name = "QUERY")]
    pub grep: Option<String>,

    /// Limit the maximum number of comments displayed
    #[arg(short = 'n', long = "limit")]
    pub limit: Option<usize>,

    /// Output format (text, markdown/md, compact/oneline, json)
    #[arg(short = 'f', long = "format", value_enum, default_value_t = ReviewListFormat::Text)]
    pub format: ReviewListFormat,

    /// Shorthand for --format compact (single-line summary without quoted code)
    #[arg(long = "oneline")]
    pub oneline: bool,

    /// Number of surrounding context lines before and after the commented span when quoting code
    #[arg(short = 'U', long = "context", default_value_t = 0)]
    pub context: u32,

    /// Do not quote the related code lines (code is quoted by default in text/markdown formats)
    #[arg(long = "no-code", visible_alias = "no-quote")]
    pub no_code: bool,

    /// Group output by file, commit, or session
    #[arg(long = "group-by", value_enum, default_value_t = ReviewGroupBy::None)]
    pub group_by: ReviewGroupBy,

    /// Sort comments by location, created, updated, session, or commit
    #[arg(long = "sort", value_enum, default_value_t = ReviewSortBy::Location)]
    pub sort: ReviewSortBy,

    /// Show full comment UUIDs and commit hashes instead of abbreviated prefixes
    #[arg(long = "full-ids")]
    pub full_ids: bool,

    /// Omit author names from text/markdown output
    #[arg(long = "no-author")]
    pub no_author: bool,

    /// Emit JSON output (alias for --format json)
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ReviewShowArgs {
    /// Commit revision to inspect [default: HEAD]
    #[arg(default_value = "HEAD")]
    pub rev: String,

    /// Filter to a specific review session
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,

    /// Show comments from all sessions even if a review session is active
    #[arg(long = "all")]
    pub all: bool,

    /// Filter to a specific repository-relative file path
    #[arg(short = 'p', long = "path")]
    pub path: Option<String>,

    /// Filter by diff pane side (original or modified)
    #[arg(long = "side")]
    pub side: Option<ReviewCommentSide>,

    /// Also include parent commit's 'modified' comments
    #[arg(long = "include-parent")]
    pub include_parent: bool,

    /// Print raw JSON note payload(s) as stored in Git notes
    #[arg(long = "raw")]
    pub raw: bool,

    /// Emit JSON output
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ReviewVerifyArgs {
    /// Validate only a specific review session (default: all sessions)
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,

    /// Emit JSON output
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ReviewRecollectArgs {
    /// Source review session name (defaults to active session in review.activeSession)
    pub session: Option<String>,

    /// Target commit revision to consolidate the review onto [default: HEAD]
    #[arg(short = 'r', long = "rev", default_value = "HEAD")]
    pub rev: String,

    /// Fork into a new review session name instead of consolidating in-place
    #[arg(short = 'f', long = "fork", value_name = "NEW_SESSION")]
    pub fork: Option<String>,

    /// Preview which comments would be kept, relocated, or dropped without writing notes
    #[arg(long = "dry-run")]
    pub dry_run: bool,

    /// Emit JSON output
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(Serialize)]
struct StartOutput {
    session: String,
    #[serde(rename = "refName")]
    ref_name: String,
    #[serde(rename = "commitOid")]
    commit_oid: String,
    active: bool,
    created: bool,
}

#[derive(Serialize)]
struct StatusOutput {
    #[serde(rename = "activeSession")]
    active_session: Option<String>,
    sessions: Vec<ReviewSessionSummary>,
}

#[derive(Serialize)]
struct VerifyNoteResult {
    session: String,
    #[serde(rename = "refName")]
    ref_name: String,
    #[serde(rename = "commitOid")]
    commit_oid: String,
    valid: bool,
    errors: Vec<String>,
}

#[derive(Serialize)]
struct VerifyReport {
    valid: bool,
    #[serde(rename = "notesChecked")]
    notes_checked: usize,
    #[serde(rename = "errorCount")]
    error_count: usize,
    results: Vec<VerifyNoteResult>,
}

/// Entry point for the `git-review` binary.
pub fn entrypoint_review<I, T>(args: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let collected: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let cli = match ReviewCli::try_parse_from(collected) {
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
                print!("{}", render_completions_review(shell));
                return EXIT_OK;
            }
            Err(msg) => {
                eprintln!("error: {msg}");
                return EXIT_USAGE_OR_CONFIG;
            }
        }
    }
    if cli.generate_manpage {
        print!("{}", render_manpage_review());
        return EXIT_OK;
    }

    let start_dir = match cli.repo {
        Some(ref p) => p.clone(),
        None => match std::env::current_dir() {
            Ok(d) => d,
            Err(e) => {
                eprintln!("error: failed to read current directory: {e}");
                return EXIT_PRECONDITION;
            }
        },
    };

    let (backend, _) = match GitCliBackend::discover(start_dir) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("error: {e}");
            return EXIT_PRECONDITION;
        }
    };

    let result = match cli.command {
        Some(ReviewCommand::Start(args)) => cmd_start(&backend, args),
        Some(ReviewCommand::Use(args)) => cmd_use(&backend, args),
        Some(ReviewCommand::End(args)) => cmd_end(&backend, args),
        Some(ReviewCommand::Status(args)) => cmd_status(&backend, args),
        Some(ReviewCommand::Sessions(args)) => cmd_sessions(&backend, args),
        Some(ReviewCommand::Drop(args)) => cmd_drop(&backend, args),
        Some(ReviewCommand::Add(args)) => cmd_add(&backend, args),
        Some(ReviewCommand::Edit(args)) => cmd_edit(&backend, args),
        Some(ReviewCommand::Rm(args)) => cmd_rm(&backend, args),
        Some(ReviewCommand::List(args)) => cmd_list(&backend, args),
        Some(ReviewCommand::Show(args)) => cmd_show(&backend, args),
        Some(ReviewCommand::Verify(args)) => cmd_verify(&backend, args),
        Some(ReviewCommand::Recollect(args)) => cmd_recollect(&backend, args),
        None => cmd_status(&backend, ReviewStatusArgs { json: false }),
    };

    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            EXIT_PRECONDITION
        }
    }
}

fn active_session(backend: &GitCliBackend) -> Result<Option<String>> {
    let raw = backend.get_config(ACTIVE_SESSION_CONFIG_KEY)?;
    match raw {
        Some(s) => match normalize_review_session_name(&s) {
            Ok(norm) => Ok(Some(norm)),
            Err(_) => Ok(None),
        },
        None => Ok(None),
    }
}

pub(crate) fn discover_session_refs(backend: &GitCliBackend) -> Result<Vec<(String, String)>> {
    let refs = backend.list_refs_with_prefix(REVIEW_NOTES_REF_PREFIX)?;
    let mut sessions = Vec::new();
    for r in refs {
        if let Some(name) = session_name_from_ref(&r) {
            sessions.push((name, r));
        }
    }
    Ok(sessions)
}

pub(crate) fn load_session_payloads(
    backend: &GitCliBackend,
    session: &str,
    ref_name: &str,
) -> Result<Vec<(String, ReviewSessionNotePayload)>> {
    let entries = backend.list_notes(ref_name)?;
    let mut payloads = Vec::new();
    for entry in entries {
        if let Some(raw) = backend.read_note(ref_name, &entry.target_oid)? {
            let text = String::from_utf8_lossy(raw.as_slice());
            if let Ok(payload) = parse_review_note_payload(&text, session, &entry.target_oid) {
                payloads.push((entry.target_oid, payload));
            }
        }
    }
    Ok(payloads)
}

pub(crate) fn load_all_review_data(
    backend: &GitCliBackend,
    session_filter: Option<&str>,
) -> Result<ReviewData> {
    let discovered = discover_session_refs(backend)?;
    let mut sessions = Vec::new();
    let mut comments = Vec::new();

    for (name, ref_name) in discovered {
        if let Some(filter) = session_filter {
            if name != filter {
                continue;
            }
        }
        let payloads = load_session_payloads(backend, &name, &ref_name)?;
        let commit_count = payloads.len();
        let mut comment_count = 0usize;
        for (_, payload) in payloads {
            comment_count += payload.comments.len();
            comments.extend(payload.comments);
        }
        sessions.push(ReviewSessionSummary {
            session: name,
            ref_name,
            commit_count,
            comment_count,
        });
    }

    Ok(ReviewData { sessions, comments })
}

fn read_message_arg(raw: &str) -> Result<String> {
    let text = if raw == "-" {
        let mut buf = String::new();
        io::stdin().read_to_string(&mut buf)?;
        buf
    } else {
        raw.to_owned()
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        bail!("comment body cannot be empty");
    }
    Ok(trimmed.to_owned())
}

fn resolve_cli_span(args: &ReviewAddArgs) -> Result<CodeSpan> {
    let mut span = if let Some(ref raw_span) = args.span {
        parse_span(raw_span).map_err(|e| anyhow::anyhow!(e))?
    } else if let Some(sl) = args.start_line {
        if sl < 1 {
            bail!("--start-line must be >= 1");
        }
        let el = args.end_line.unwrap_or(sl);
        if el < sl {
            bail!("--end-line ({el}) must be >= --start-line ({sl})");
        }
        let sc = args.start_col.unwrap_or(1);
        if sc < 1 {
            bail!("--start-col must be >= 1");
        }
        let (ec, explicit) = match args.end_col {
            Some(c) if c >= 1 => (c, true),
            Some(_) => bail!("--end-col must be >= 1"),
            None => (1, false),
        };
        CodeSpan {
            start_line: sl,
            start_column: sc,
            end_line: el,
            end_column: ec,
            end_col_explicit: explicit,
        }
    } else {
        bail!("a code span is required: pass --span <SPAN> (e.g. 12-14 or 12:5-14:22) or --start-line <N>");
    };

    if let Some(sl) = args.start_line {
        if sl < 1 {
            bail!("--start-line must be >= 1");
        }
        span.start_line = sl;
        if span.end_line < sl {
            span.end_line = sl;
        }
    }
    if let Some(sc) = args.start_col {
        if sc < 1 {
            bail!("--start-col must be >= 1");
        }
        span.start_column = sc;
    }
    if let Some(el) = args.end_line {
        if el < span.start_line {
            bail!(
                "--end-line ({el}) must be >= start line ({})",
                span.start_line
            );
        }
        span.end_line = el;
    }
    if let Some(ec) = args.end_col {
        if ec < 1 {
            bail!("--end-col must be >= 1");
        }
        span.end_column = ec;
        span.end_col_explicit = true;
    }

    Ok(span)
}

fn cmd_start(backend: &GitCliBackend, args: ReviewStartArgs) -> Result<i32> {
    let session = normalize_review_session_name(&args.session).map_err(|e| anyhow::anyhow!(e))?;
    let ref_name = review_session_ref(&session).map_err(|e| anyhow::anyhow!(e))?;
    let commit_oid = backend.resolve_commit_oid(&args.rev)?;

    let existing = backend.read_note(&ref_name, &commit_oid)?;
    let created = if existing.is_none() {
        let payload = ReviewSessionNotePayload::empty(&session, &commit_oid);
        let rendered = serialize_review_note_payload(&payload).map_err(|e| anyhow::anyhow!(e))?;
        backend.write_note(&ref_name, &commit_oid, rendered.as_bytes(), true)?;
        true
    } else {
        false
    };

    let active = if !args.no_activate {
        backend.set_local_config(ACTIVE_SESSION_CONFIG_KEY, &session)?;
        true
    } else {
        active_session(backend)?.as_deref() == Some(session.as_str())
    };

    if args.json {
        let out = StartOutput {
            session,
            ref_name,
            commit_oid,
            active,
            created,
        };
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        let verb = if created { "Started" } else { "Resumed" };
        println!(
            "{verb} review session '{session}' ({ref_name}) at {}",
            &commit_oid[..commit_oid.len().min(12)]
        );
        if active {
            println!("Active review session: {session}");
        }
    }
    Ok(EXIT_OK)
}

fn cmd_use(backend: &GitCliBackend, args: ReviewUseArgs) -> Result<i32> {
    let session = normalize_review_session_name(&args.session).map_err(|e| anyhow::anyhow!(e))?;
    let ref_name = review_session_ref(&session).map_err(|e| anyhow::anyhow!(e))?;
    let discovered = discover_session_refs(backend)?;
    if !discovered.iter().any(|(name, _)| name == &session) {
        bail!("review session '{session}' does not exist (run `git review start {session}` to create it)");
    }
    backend.set_local_config(ACTIVE_SESSION_CONFIG_KEY, &session)?;

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "activeSession": session,
                "refName": ref_name,
            }))?
        );
    } else {
        println!("Switched active review session to '{session}' ({ref_name})");
    }
    Ok(EXIT_OK)
}

fn cmd_end(backend: &GitCliBackend, args: ReviewEndArgs) -> Result<i32> {
    let previous = active_session(backend)?;
    let _ = backend.unset_local_config(ACTIVE_SESSION_CONFIG_KEY)?;

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "endedSession": previous,
                "activeSession": serde_json::Value::Null,
            }))?
        );
    } else if let Some(prev) = previous {
        println!("Ended active review session '{prev}' (notes preserved).");
    } else {
        println!("No active review session.");
    }
    Ok(EXIT_OK)
}

fn cmd_status(backend: &GitCliBackend, args: ReviewStatusArgs) -> Result<i32> {
    let active = active_session(backend)?;
    let data = load_all_review_data(backend, None)?;

    if args.json {
        let out = StatusOutput {
            active_session: active,
            sessions: data.sessions,
        };
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        match &active {
            Some(s) => println!("Active review session: {s}"),
            None => println!("Active review session: (none)"),
        }
        if data.sessions.is_empty() {
            println!("No review sessions found under {REVIEW_NOTES_REF_PREFIX}*.json");
        } else {
            println!("\nSessions:");
            for s in &data.sessions {
                let marker = if active.as_deref() == Some(s.session.as_str()) {
                    "*"
                } else {
                    " "
                };
                println!(
                    "  {marker} {}  ({} comment(s) across {} commit(s))  [{}]",
                    s.session, s.comment_count, s.commit_count, s.ref_name
                );
            }
        }
    }
    Ok(EXIT_OK)
}

fn cmd_sessions(backend: &GitCliBackend, args: ReviewSessionsArgs) -> Result<i32> {
    let active = active_session(backend)?;
    let data = load_all_review_data(backend, None)?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&data.sessions)?);
    } else if data.sessions.is_empty() {
        println!("No review sessions found under {REVIEW_NOTES_REF_PREFIX}*.json");
    } else {
        for s in &data.sessions {
            let marker = if active.as_deref() == Some(s.session.as_str()) {
                "*"
            } else {
                " "
            };
            println!(
                "{marker} {:<24} {:>4} comment(s)  {:>3} commit(s)  {}",
                s.session, s.comment_count, s.commit_count, s.ref_name
            );
        }
    }
    Ok(EXIT_OK)
}

fn cmd_drop(backend: &GitCliBackend, args: ReviewDropArgs) -> Result<i32> {
    let session = normalize_review_session_name(&args.session).map_err(|e| anyhow::anyhow!(e))?;
    let ref_name = review_session_ref(&session).map_err(|e| anyhow::anyhow!(e))?;
    let deleted = backend.delete_ref(&ref_name)?;
    if !deleted {
        bail!("review session '{session}' not found ({ref_name})");
    }
    if active_session(backend)?.as_deref() == Some(session.as_str()) {
        let _ = backend.unset_local_config(ACTIVE_SESSION_CONFIG_KEY)?;
    }

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "deleted": true,
                "session": session,
                "refName": ref_name,
            }))?
        );
    } else {
        println!("Deleted review session '{session}' ({ref_name})");
    }
    Ok(EXIT_OK)
}

fn cmd_add(backend: &GitCliBackend, args: ReviewAddArgs) -> Result<i32> {
    let session_raw = match args.session {
        Some(ref s) => s.clone(),
        None => match active_session(backend)? {
            Some(s) => s,
            None => bail!(
                "no review session specified and no active session set (pass -s <SESSION> or run `git review start <SESSION>`)"
            ),
        },
    };
    let session = normalize_review_session_name(&session_raw).map_err(|e| anyhow::anyhow!(e))?;
    let ref_name = review_session_ref(&session).map_err(|e| anyhow::anyhow!(e))?;
    let commit_oid = backend.resolve_commit_oid(&args.rev)?;
    let path = normalize_repo_path(&args.path).map_err(|e| anyhow::anyhow!(e))?;
    let body = read_message_arg(&args.message)?;
    let parsed_span = resolve_cli_span(&args)?;

    // Look up the blob at commitOid (for modified) or parent commit (for original)
    // to resolve implicit line-end columns and extract selectedText.
    let blob_commit = match args.side {
        ReviewCommentSide::Modified => Some(commit_oid.clone()),
        ReviewCommentSide::Original => backend.parent_commit_oid(&commit_oid)?,
    };
    let file_content = match blob_commit {
        Some(ref oid) => backend.read_blob_at_commit(oid, &path)?,
        None => None,
    };

    let span = resolve_span_with_file(parsed_span, file_content.as_deref());
    let selected_text = if let Some(ref explicit) = args.selected_text {
        Some(truncate_selected_text(explicit))
    } else if args.no_selected_text {
        None
    } else {
        file_content
            .as_deref()
            .and_then(|src| extract_selected_text(src, &span))
    };

    let author = match args.author {
        Some(ref a) if !a.trim().is_empty() => a.trim().to_owned(),
        _ => backend
            .get_config("user.name")?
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
        side: args.side,
        selected_text,
        body,
        author,
        created_at: now_epoch_ms(),
        updated_at: None,
    };

    let mut payload = match backend.read_note(&ref_name, &commit_oid)? {
        Some(raw) => {
            let text = String::from_utf8_lossy(raw.as_slice());
            parse_review_note_payload(&text, &session, &commit_oid)
                .unwrap_or_else(|_| ReviewSessionNotePayload::empty(&session, &commit_oid))
        }
        None => ReviewSessionNotePayload::empty(&session, &commit_oid),
    };
    payload.comments.push(comment.clone());

    let rendered = serialize_review_note_payload(&payload).map_err(|e| anyhow::anyhow!(e))?;
    backend.write_note(&ref_name, &commit_oid, rendered.as_bytes(), true)?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&comment)?);
    } else {
        println!(
            "Added comment {} in session '{}' on {} {}:{} ({})",
            comment.id,
            comment.session,
            &comment.commit_oid[..comment.commit_oid.len().min(12)],
            comment.path,
            format_span(
                comment.start_line,
                comment.start_column,
                comment.end_line,
                comment.end_column
            ),
            comment.side
        );
    }
    Ok(EXIT_OK)
}

pub(crate) struct LocatedComment {
    pub session: String,
    pub ref_name: String,
    pub commit_oid: String,
    pub index: usize,
    pub payload: ReviewSessionNotePayload,
}

pub(crate) fn locate_comment(
    backend: &GitCliBackend,
    id_query: &str,
    session_opt: Option<&str>,
    rev_opt: Option<&str>,
) -> Result<LocatedComment> {
    let query = id_query.trim();
    if query.is_empty() {
        bail!("comment id cannot be empty");
    }

    let explicit_session = match session_opt {
        Some(s) => Some(normalize_review_session_name(s).map_err(|e| anyhow::anyhow!(e))?),
        None => active_session(backend)?,
    };
    let rev_oid = match rev_opt {
        Some(r) => Some(backend.resolve_commit_oid(r)?),
        None => None,
    };

    let discovered = discover_session_refs(backend)?;
    let search_sessions: Vec<(String, String)> = match explicit_session {
        Some(ref s) => discovered
            .into_iter()
            .filter(|(name, _)| name == s)
            .collect(),
        None => discovered,
    };

    let mut exact_matches = Vec::new();
    let mut prefix_matches = Vec::new();

    for (name, ref_name) in search_sessions {
        let payloads = if let Some(ref oid) = rev_oid {
            match backend.read_note(&ref_name, oid)? {
                Some(raw) => {
                    let text = String::from_utf8_lossy(raw.as_slice());
                    match parse_review_note_payload(&text, &name, oid) {
                        Ok(p) => vec![(oid.clone(), p)],
                        Err(_) => Vec::new(),
                    }
                }
                None => Vec::new(),
            }
        } else {
            load_session_payloads(backend, &name, &ref_name)?
        };

        for (commit_oid, payload) in payloads {
            for (idx, c) in payload.comments.iter().enumerate() {
                if c.id == query {
                    exact_matches.push(LocatedComment {
                        session: name.clone(),
                        ref_name: ref_name.clone(),
                        commit_oid: commit_oid.clone(),
                        index: idx,
                        payload: payload.clone(),
                    });
                } else if c.id.starts_with(query) {
                    prefix_matches.push(LocatedComment {
                        session: name.clone(),
                        ref_name: ref_name.clone(),
                        commit_oid: commit_oid.clone(),
                        index: idx,
                        payload: payload.clone(),
                    });
                }
            }
        }
    }

    if exact_matches.len() == 1 {
        return Ok(exact_matches.remove(0));
    }
    if exact_matches.len() > 1 {
        bail!("comment id '{query}' matched multiple sessions; specify -s <SESSION>");
    }
    if prefix_matches.len() == 1 {
        return Ok(prefix_matches.remove(0));
    }
    if prefix_matches.len() > 1 {
        let ids: Vec<&str> = prefix_matches
            .iter()
            .map(|m| m.payload.comments[m.index].id.as_str())
            .collect();
        bail!(
            "comment id prefix '{query}' is ambiguous (matches: {})",
            ids.join(", ")
        );
    }
    bail!("comment '{query}' not found")
}

fn cmd_edit(backend: &GitCliBackend, args: ReviewEditArgs) -> Result<i32> {
    let body = read_message_arg(&args.message)?;
    let mut loc = locate_comment(
        backend,
        &args.id,
        args.session.as_deref(),
        args.rev.as_deref(),
    )?;

    let comment = &mut loc.payload.comments[loc.index];
    comment.body = body;
    comment.updated_at = Some(now_epoch_ms());
    let updated = comment.clone();

    let rendered = serialize_review_note_payload(&loc.payload).map_err(|e| anyhow::anyhow!(e))?;
    backend.write_note(&loc.ref_name, &loc.commit_oid, rendered.as_bytes(), true)?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&updated)?);
    } else {
        println!(
            "Updated comment {} in session '{}' on {}",
            updated.id,
            loc.session,
            &loc.commit_oid[..loc.commit_oid.len().min(12)]
        );
    }
    Ok(EXIT_OK)
}

fn cmd_rm(backend: &GitCliBackend, args: ReviewRmArgs) -> Result<i32> {
    let mut loc = locate_comment(
        backend,
        &args.id,
        args.session.as_deref(),
        args.rev.as_deref(),
    )?;

    let removed = loc.payload.comments.remove(loc.index);
    // Preserve the session note even when comments becomes empty (per code-review.md).
    let rendered = serialize_review_note_payload(&loc.payload).map_err(|e| anyhow::anyhow!(e))?;
    backend.write_note(&loc.ref_name, &loc.commit_oid, rendered.as_bytes(), true)?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&removed)?);
    } else {
        println!(
            "Removed comment {} from session '{}' on {} ({} comment(s) remaining)",
            removed.id,
            loc.session,
            &loc.commit_oid[..loc.commit_oid.len().min(12)],
            loc.payload.comments.len()
        );
    }
    Ok(EXIT_OK)
}

fn resolve_session_filter(
    backend: &GitCliBackend,
    explicit: Option<&str>,
    all: bool,
) -> Result<Option<String>> {
    if let Some(s) = explicit {
        return Ok(Some(
            normalize_review_session_name(s).map_err(|e| anyhow::anyhow!(e))?,
        ));
    }
    if all {
        return Ok(None);
    }
    active_session(backend)
}

fn filter_comments(
    backend: &GitCliBackend,
    comments: Vec<ReviewComment>,
    rev_oid: Option<&str>,
    include_parent: bool,
    path_filter: Option<&str>,
    side_filter: Option<ReviewCommentSide>,
) -> Result<Vec<ReviewComment>> {
    let parent_oid = match (rev_oid, include_parent) {
        (Some(oid), true) => backend.parent_commit_oid(oid)?,
        _ => None,
    };
    let norm_path = match path_filter {
        Some(p) => Some(normalize_repo_path(p).map_err(|e| anyhow::anyhow!(e))?),
        None => None,
    };

    Ok(comments
        .into_iter()
        .filter(|c| {
            if let Some(target_oid) = rev_oid {
                let on_target = c.commit_oid == target_oid;
                let on_parent = parent_oid.as_deref() == Some(c.commit_oid.as_str())
                    && c.side == ReviewCommentSide::Modified;
                if !on_target && !on_parent {
                    return false;
                }
            }
            if let Some(ref p) = norm_path {
                if &c.path != p {
                    return false;
                }
            }
            if let Some(side) = side_filter {
                if c.side != side {
                    return false;
                }
            }
            true
        })
        .collect())
}

fn cmd_list(backend: &GitCliBackend, args: ReviewListArgs) -> Result<i32> {
    let session_filter = resolve_session_filter(backend, args.session.as_deref(), args.all)?;
    let rev_oid = match args.rev {
        Some(ref r) => Some(backend.resolve_commit_oid(r)?),
        None => None,
    };

    let data = load_all_review_data(backend, session_filter.as_deref())?;
    let mut filtered_comments = filter_comments(
        backend,
        data.comments,
        rev_oid.as_deref(),
        args.include_parent,
        args.path.as_deref(),
        args.side,
    )?;

    if let Some(ref author_q) = args.author {
        let needle = author_q.trim().to_ascii_lowercase();
        if !needle.is_empty() {
            filtered_comments.retain(|c| c.author.to_ascii_lowercase().contains(&needle));
        }
    }

    if let Some(ref grep_q) = args.grep {
        let needle = grep_q.trim().to_ascii_lowercase();
        if !needle.is_empty() {
            filtered_comments.retain(|c| {
                c.body.to_ascii_lowercase().contains(&needle)
                    || c.path.to_ascii_lowercase().contains(&needle)
                    || c.selected_text
                        .as_deref()
                        .map(|s| s.to_ascii_lowercase().contains(&needle))
                        .unwrap_or(false)
            });
        }
    }

    sort_review_comments(&mut filtered_comments, args.sort);

    if let Some(limit) = args.limit {
        filtered_comments.truncate(limit);
    }

    let effective_format = if args.json {
        ReviewListFormat::Json
    } else if args.oneline {
        ReviewListFormat::Compact
    } else {
        args.format
    };

    if effective_format == ReviewListFormat::Json {
        let out = ReviewData {
            sessions: data.sessions,
            comments: filtered_comments,
        };
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(EXIT_OK);
    }

    if filtered_comments.is_empty() {
        println!("No matching review comments.");
        return Ok(EXIT_OK);
    }

    let mut blob_cache: HashMap<(String, String), Option<String>> = HashMap::new();
    let mut parent_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut subject_cache: HashMap<String, String> = HashMap::new();

    let render_opts = ListRenderOptions {
        format: effective_format,
        include_code: !args.no_code && effective_format != ReviewListFormat::Compact,
        context: args.context,
        full_ids: args.full_ids,
        include_author: !args.no_author,
    };

    if args.group_by == ReviewGroupBy::None {
        for (idx, c) in filtered_comments.iter().enumerate() {
            if idx > 0 && effective_format != ReviewListFormat::Compact {
                println!();
            }
            print_list_comment(backend, &mut blob_cache, &mut parent_cache, c, &render_opts);
        }
    } else {
        // Group while preserving encounter order (after sorting).
        let mut group_order: Vec<String> = Vec::new();
        let mut groups: HashMap<String, Vec<&ReviewComment>> = HashMap::new();
        for c in &filtered_comments {
            let key = match args.group_by {
                ReviewGroupBy::File => c.path.clone(),
                ReviewGroupBy::Commit => c.commit_oid.clone(),
                ReviewGroupBy::Session => c.session.clone(),
                ReviewGroupBy::None => unreachable!(),
            };
            if !groups.contains_key(&key) {
                group_order.push(key.clone());
            }
            groups.entry(key).or_default().push(c);
        }

        for (g_idx, key) in group_order.iter().enumerate() {
            let items = &groups[key];
            if g_idx > 0 {
                println!();
            }
            let heading = match args.group_by {
                ReviewGroupBy::File => format!("{key} ({} comment(s))", items.len()),
                ReviewGroupBy::Session => format!("session `{key}` ({} comment(s))", items.len()),
                ReviewGroupBy::Commit => {
                    let display_oid = if args.full_ids {
                        key.as_str()
                    } else {
                        &key[..key.len().min(10)]
                    };
                    let subj = subject_cache
                        .entry(key.clone())
                        .or_insert_with(|| backend.commit_subject(key).unwrap_or_default());
                    if subj.is_empty() {
                        format!("commit {display_oid} ({} comment(s))", items.len())
                    } else {
                        format!("commit {display_oid} {subj} ({} comment(s))", items.len())
                    }
                }
                ReviewGroupBy::None => unreachable!(),
            };

            match effective_format {
                ReviewListFormat::Markdown => println!("## {heading}\n"),
                ReviewListFormat::Text | ReviewListFormat::Compact => println!("=== {heading} ==="),
                ReviewListFormat::Json => unreachable!(),
            }

            for (idx, c) in items.iter().enumerate() {
                if idx > 0 && effective_format != ReviewListFormat::Compact {
                    println!();
                }
                print_list_comment(backend, &mut blob_cache, &mut parent_cache, c, &render_opts);
            }
        }
    }

    Ok(EXIT_OK)
}

fn cmd_show(backend: &GitCliBackend, args: ReviewShowArgs) -> Result<i32> {
    let commit_oid = backend.resolve_commit_oid(&args.rev)?;
    let session_filter = resolve_session_filter(backend, args.session.as_deref(), args.all)?;

    if args.raw {
        let discovered = discover_session_refs(backend)?;
        let mut printed = 0usize;
        for (name, ref_name) in discovered {
            if let Some(ref filter) = session_filter {
                if &name != filter {
                    continue;
                }
            }
            if let Some(raw) = backend.read_note(&ref_name, &commit_oid)? {
                if printed > 0 {
                    println!();
                }
                print!("{}", String::from_utf8_lossy(raw.as_slice()));
                printed += 1;
            }
        }
        if printed == 0 {
            bail!(
                "no review note found on commit {}",
                &commit_oid[..commit_oid.len().min(12)]
            );
        }
        return Ok(EXIT_OK);
    }

    let data = load_all_review_data(backend, session_filter.as_deref())?;
    let filtered = filter_comments(
        backend,
        data.comments,
        Some(&commit_oid),
        args.include_parent,
        args.path.as_deref(),
        args.side,
    )?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&filtered)?);
    } else {
        let subject = backend.commit_subject(&commit_oid).unwrap_or_default();
        println!(
            "commit {}  {}",
            &commit_oid[..commit_oid.len().min(12)],
            subject
        );
        if filtered.is_empty() {
            println!("(no review comments)");
        } else {
            for c in &filtered {
                println!();
                print_comment_detailed(c);
            }
        }
    }
    Ok(EXIT_OK)
}

fn cmd_verify(backend: &GitCliBackend, args: ReviewVerifyArgs) -> Result<i32> {
    let session_filter = match args.session {
        Some(ref s) => Some(normalize_review_session_name(s).map_err(|e| anyhow::anyhow!(e))?),
        None => None,
    };

    let refs = backend.list_refs_with_prefix(REVIEW_NOTES_REF_PREFIX)?;
    let mut results = Vec::new();
    let mut error_count = 0usize;

    for ref_name in refs {
        let Some(session) = session_name_from_ref(&ref_name) else {
            if session_filter.is_none() {
                error_count += 1;
                results.push(VerifyNoteResult {
                    session: String::new(),
                    ref_name: ref_name.clone(),
                    commit_oid: String::new(),
                    valid: false,
                    errors: vec![format!("invalid review notes ref name '{ref_name}'")],
                });
            }
            continue;
        };

        if let Some(ref filter) = session_filter {
            if &session != filter {
                continue;
            }
        }

        let entries = backend.list_notes(&ref_name)?;
        for entry in entries {
            let errors = match backend.read_note(&ref_name, &entry.target_oid)? {
                Some(raw) => match std::str::from_utf8(raw.as_slice()) {
                    Ok(text) => validate_review_note_payload(text, &session, &entry.target_oid),
                    Err(e) => vec![format!("note blob is not valid UTF-8: {e}")],
                },
                None => vec!["note disappeared during verification".to_owned()],
            };
            let valid = errors.is_empty();
            if !valid {
                error_count += errors.len();
            }
            results.push(VerifyNoteResult {
                session: session.clone(),
                ref_name: ref_name.clone(),
                commit_oid: entry.target_oid,
                valid,
                errors,
            });
        }
    }

    let report = VerifyReport {
        valid: error_count == 0,
        notes_checked: results.len(),
        error_count,
        results,
    };

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if report.notes_checked == 0 && report.valid {
        println!("No review notes found to verify.");
    } else {
        for r in &report.results {
            let short_oid = if r.commit_oid.len() >= 12 {
                &r.commit_oid[..12]
            } else {
                &r.commit_oid
            };
            if r.valid {
                println!("OK    {}  {}  {}", r.session, short_oid, r.ref_name);
            } else {
                println!("FAIL  {}  {}  {}", r.session, short_oid, r.ref_name);
                for err in &r.errors {
                    println!("      - {err}");
                }
            }
        }
        println!(
            "\nChecked {} note(s): {} error(s).",
            report.notes_checked, report.error_count
        );
    }

    if report.valid {
        Ok(EXIT_OK)
    } else {
        Ok(EXIT_PRECONDITION)
    }
}

/// Recollects all comments from `source_session` onto `target_rev`, screening each comment for
/// applicability to the target commit.
///
/// - If `fork_session` is `None`: consolidates in-place into `source_session` on `target_commit_oid`
///   and removes notes on all other commits in `source_session`.
/// - If `fork_session` is `Some(new_name)`: creates/replaces `new_name` on `target_commit_oid`
///   (removing any other commit notes on `new_name`), leaving `source_session` untouched.
pub(crate) fn recollect_review_session(
    backend: &GitCliBackend,
    source_session_raw: &str,
    target_rev: &str,
    fork_session_raw: Option<&str>,
    dry_run: bool,
) -> Result<RecollectReviewReport> {
    let source_session =
        normalize_review_session_name(source_session_raw).map_err(|e| anyhow::anyhow!(e))?;
    let source_ref = review_session_ref(&source_session).map_err(|e| anyhow::anyhow!(e))?;

    let discovered = discover_session_refs(backend)?;
    if !discovered.iter().any(|(name, _)| name == &source_session) {
        bail!("review session '{source_session}' not found ({source_ref})");
    }

    let (target_session, forked) = match fork_session_raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let norm = normalize_review_session_name(raw).map_err(|e| anyhow::anyhow!(e))?;
            if norm == source_session {
                bail!(
                    "fork session name '{norm}' must differ from source session '{source_session}' (omit --fork for in-place consolidation)"
                );
            }
            (norm, true)
        }
        None => (source_session.clone(), false),
    };
    let target_ref = review_session_ref(&target_session).map_err(|e| anyhow::anyhow!(e))?;
    let target_commit_oid = backend.resolve_commit_oid(target_rev)?;
    let target_parent_oid = backend.parent_commit_oid(&target_commit_oid)?;

    let source_payloads = load_session_payloads(backend, &source_session, &source_ref)?;
    let mut all_comments: Vec<ReviewComment> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    for (_oid, payload) in &source_payloads {
        for c in &payload.comments {
            if seen_ids.insert(c.id.clone()) {
                all_comments.push(c.clone());
            }
        }
    }
    all_comments.sort_by_key(|c| c.created_at);

    // Cache file contents at target commit (modified side) and parent commit (original side).
    let mut blob_cache: HashMap<(ReviewCommentSide, String), Option<String>> = HashMap::new();
    let mut kept_comments: Vec<ReviewComment> = Vec::new();
    let mut outcomes = Vec::with_capacity(all_comments.len());
    let mut unchanged_count = 0usize;
    let mut relocated_count = 0usize;
    let mut dropped_count = 0usize;

    for comment in &all_comments {
        let key = (comment.side, comment.path.clone());
        let file_content = if let Some(cached) = blob_cache.get(&key) {
            cached.as_deref()
        } else {
            let lookup_oid = match comment.side {
                ReviewCommentSide::Modified => Some(target_commit_oid.as_str()),
                ReviewCommentSide::Original => target_parent_oid.as_deref(),
            };
            let loaded = match lookup_oid {
                Some(oid) => backend.read_blob_at_commit(oid, &comment.path)?,
                None => None,
            };
            blob_cache.insert(key.clone(), loaded);
            blob_cache.get(&key).and_then(|v| v.as_deref())
        };

        let (kept, outcome) =
            screen_comment_for_target(comment, &target_commit_oid, &target_session, file_content);
        match outcome.status {
            RecollectCommentStatus::Unchanged => unchanged_count += 1,
            RecollectCommentStatus::Relocated => relocated_count += 1,
            RecollectCommentStatus::Dropped => dropped_count += 1,
        }
        if let Some(c) = kept {
            kept_comments.push(c);
        }
        outcomes.push(outcome);
    }

    // Determine which other commit notes will be removed from target_ref.
    let existing_target_entries = backend.list_notes(&target_ref).unwrap_or_default();
    let mut removed_note_commits: Vec<String> = existing_target_entries
        .into_iter()
        .map(|e| e.target_oid)
        .filter(|oid| oid != &target_commit_oid)
        .collect();
    removed_note_commits.sort();
    removed_note_commits.dedup();

    if !dry_run {
        let payload = ReviewSessionNotePayload {
            version: commit_untangle_core::review::REVIEW_NOTE_VERSION,
            session: target_session.clone(),
            commit_oid: target_commit_oid.clone(),
            comments: kept_comments,
        };
        let rendered = serialize_review_note_payload(&payload).map_err(|e| anyhow::anyhow!(e))?;
        backend.write_note(&target_ref, &target_commit_oid, rendered.as_bytes(), true)?;

        for other_oid in &removed_note_commits {
            let _ = backend.remove_note(&target_ref, other_oid)?;
        }
    }

    Ok(RecollectReviewReport {
        source_session,
        target_session,
        target_commit_oid,
        forked,
        dry_run,
        total_comments: all_comments.len(),
        kept_count: unchanged_count + relocated_count,
        unchanged_count,
        relocated_count,
        dropped_count,
        removed_note_commits,
        outcomes,
    })
}

fn cmd_recollect(backend: &GitCliBackend, args: ReviewRecollectArgs) -> Result<i32> {
    let source_raw = match args.session {
        Some(ref s) => s.clone(),
        None => match active_session(backend)? {
            Some(s) => s,
            None => bail!(
                "no review session specified and no active session set (pass <SESSION> or run `git review use <SESSION>`)"
            ),
        },
    };

    let report = recollect_review_session(
        backend,
        &source_raw,
        &args.rev,
        args.fork.as_deref(),
        args.dry_run,
    )?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        let short_oid = &report.target_commit_oid[..report.target_commit_oid.len().min(12)];
        let prefix = if report.dry_run { "[dry-run] " } else { "" };
        if report.forked {
            println!(
                "{prefix}Forked review '{}' -> '{}' onto commit {short_oid}",
                report.source_session, report.target_session
            );
        } else {
            println!(
                "{prefix}Consolidated review '{}' in-place onto commit {short_oid}",
                report.source_session
            );
        }
        println!(
            "  Comments: {} total — {} kept ({} unchanged, {} relocated), {} dropped",
            report.total_comments,
            report.kept_count,
            report.unchanged_count,
            report.relocated_count,
            report.dropped_count
        );
        if !report.removed_note_commits.is_empty() {
            println!(
                "  Removed notes from {} other commit(s).",
                report.removed_note_commits.len()
            );
        }
        for o in &report.outcomes {
            let tag = match o.status {
                RecollectCommentStatus::Unchanged => "KEEP ",
                RecollectCommentStatus::Relocated => "MOVE ",
                RecollectCommentStatus::Dropped => "DROP ",
            };
            let span_desc = match (&o.new_span, o.status) {
                (Some(ns), RecollectCommentStatus::Relocated) => format!("{} -> {ns}", o.old_span),
                (Some(ns), _) => ns.clone(),
                (None, _) => o.old_span.clone(),
            };
            let reason = o
                .reason
                .as_deref()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default();
            println!(
                "  {tag} {}:{} — {}{}",
                o.path, span_desc, o.body_preview, reason
            );
        }
    }

    Ok(EXIT_OK)
}

struct ListRenderOptions {
    format: ReviewListFormat,
    include_code: bool,
    context: u32,
    full_ids: bool,
    include_author: bool,
}

fn sort_review_comments(comments: &mut [ReviewComment], sort: ReviewSortBy) {
    match sort {
        ReviewSortBy::Location => comments.sort_by(|a, b| {
            a.path
                .cmp(&b.path)
                .then_with(|| a.start_line.cmp(&b.start_line))
                .then_with(|| a.start_column.cmp(&b.start_column))
                .then_with(|| a.created_at.cmp(&b.created_at))
                .then_with(|| a.id.cmp(&b.id))
        }),
        ReviewSortBy::Created => comments.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.start_line.cmp(&b.start_line))
        }),
        ReviewSortBy::Updated => comments.sort_by(|a, b| {
            let ta = a.updated_at.unwrap_or(a.created_at);
            let tb = b.updated_at.unwrap_or(b.created_at);
            tb.cmp(&ta)
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.start_line.cmp(&b.start_line))
        }),
        ReviewSortBy::Session => comments.sort_by(|a, b| {
            a.session
                .cmp(&b.session)
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.start_line.cmp(&b.start_line))
                .then_with(|| a.created_at.cmp(&b.created_at))
        }),
        ReviewSortBy::Commit => comments.sort_by(|a, b| {
            a.commit_oid
                .cmp(&b.commit_oid)
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.start_line.cmp(&b.start_line))
                .then_with(|| a.created_at.cmp(&b.created_at))
        }),
    }
}

fn resolve_code_quote_lines(
    backend: &GitCliBackend,
    blob_cache: &mut HashMap<(String, String), Option<String>>,
    parent_cache: &mut HashMap<String, Option<String>>,
    c: &ReviewComment,
    context: u32,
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
                let start = c.start_line.saturating_sub(context).max(1) as usize;
                let end = (c.end_line.max(c.start_line).saturating_add(context) as usize)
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

fn infer_code_fence_lang(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "rs" => "rust",
        "ts" | "tsx" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" => "python",
        "go" => "go",
        "java" => "java",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" => "cpp",
        "sh" | "bash" | "zsh" => "bash",
        "json" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "md" => "markdown",
        "html" | "htm" => "html",
        "css" => "css",
        "sql" => "sql",
        _ => "",
    }
}

fn print_list_comment(
    backend: &GitCliBackend,
    blob_cache: &mut HashMap<(String, String), Option<String>>,
    parent_cache: &mut HashMap<String, Option<String>>,
    c: &ReviewComment,
    opts: &ListRenderOptions,
) {
    let display_oid = if opts.full_ids {
        c.commit_oid.as_str()
    } else {
        &c.commit_oid[..c.commit_oid.len().min(10)]
    };
    let display_id = if opts.full_ids {
        c.id.as_str()
    } else {
        &c.id[..c.id.len().min(8)]
    };
    let span = format_span(c.start_line, c.start_column, c.end_line, c.end_column);

    match opts.format {
        ReviewListFormat::Compact => {
            let first_line = c.body.lines().next().unwrap_or("");
            if opts.include_author {
                println!(
                    "[{display_id}] ({}) {display_oid} {}:{} ({}) — {}: {}",
                    c.session, c.path, span, c.side, c.author, first_line
                );
            } else {
                println!(
                    "[{display_id}] ({}) {display_oid} {}:{} ({}) — {}",
                    c.session, c.path, span, c.side, first_line
                );
            }
        }
        ReviewListFormat::Text => {
            if opts.include_author {
                println!(
                    "[{display_id}] ({}) {display_oid} {}:{} ({}) — {}",
                    c.session, c.path, span, c.side, c.author
                );
            } else {
                println!(
                    "[{display_id}] ({}) {display_oid} {}:{} ({})",
                    c.session, c.path, span, c.side
                );
            }
            if opts.include_code {
                let code_lines =
                    resolve_code_quote_lines(backend, blob_cache, parent_cache, c, opts.context);
                if !code_lines.is_empty() {
                    let max_no = code_lines.last().map(|(n, _, _)| *n).unwrap_or(1);
                    let width = max_no.to_string().len();
                    for (line_no, text, in_span) in &code_lines {
                        if opts.context > 0 {
                            let marker = if *in_span { '>' } else { ' ' };
                            println!("  {marker} {line_no:>width$} | {text}");
                        } else {
                            println!("  {line_no:>width$} | {text}");
                        }
                    }
                }
            }
            for line in c.body.lines() {
                println!("  > {line}");
            }
        }
        ReviewListFormat::Markdown => {
            let author_part = if opts.include_author {
                format!(" — {}", c.author)
            } else {
                String::new()
            };
            println!(
                "### `{}`:{} (`{}`, `{display_oid}`, `{}` [{}]){author_part}",
                c.path, span, c.side, c.session, display_id
            );
            if opts.include_code {
                let code_lines =
                    resolve_code_quote_lines(backend, blob_cache, parent_cache, c, opts.context);
                if !code_lines.is_empty() {
                    let lang = infer_code_fence_lang(&c.path);
                    let max_no = code_lines.last().map(|(n, _, _)| *n).unwrap_or(1);
                    let width = max_no.to_string().len();
                    println!();
                    println!("```{lang}");
                    for (line_no, text, in_span) in &code_lines {
                        if opts.context > 0 {
                            let marker = if *in_span { '>' } else { ' ' };
                            println!("{marker} {line_no:>width$} | {text}");
                        } else {
                            println!("{line_no:>width$} | {text}");
                        }
                    }
                    println!("```");
                }
            }
            println!();
            println!("{}", c.body);
        }
        ReviewListFormat::Json => unreachable!(),
    }
}

fn print_comment_detailed(c: &ReviewComment) {
    let span = format_span(c.start_line, c.start_column, c.end_line, c.end_column);
    println!(
        "[{}] session={}  {}:{} ({})  by {}",
        c.id, c.session, c.path, span, c.side, c.author
    );
    if let Some(ref excerpt) = c.selected_text {
        for line in excerpt.lines() {
            println!("  | {line}");
        }
    }
    for line in c.body.lines() {
        println!("  > {line}");
    }
}
