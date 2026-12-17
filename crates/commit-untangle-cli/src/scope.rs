use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use commit_untangle_git::GitCliBackend;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use crate::packaging::render_manpage_scope;
use crate::scope_chat::{
    write_chat_sse_stream, ChatSessionManager, CreateChatSessionRequest, ExecuteCommitRequest,
    SendChatMessageRequest,
};
use crate::scope_config::{
    ScopeConfigManager, SetConfigRequest, SetProviderConfigRequest, UnsetConfigRequest,
};
use crate::scope_publish::{run_publish_cli, PublishArgs};
use crate::scope_watchers::{
    RestartWatcherRequest, ScopeWatcherManager, StartWatcherRequest,
};
use crate::{emit_cost_report, EXIT_OK, EXIT_PRECONDITION, EXIT_USAGE_OR_CONFIG};

mod embedded_assets {
    include!(concat!(env!("OUT_DIR"), "/gitscope_assets.rs"));
}

const DEFAULT_COMMIT_LIMIT: usize = 500;
const MAX_EDITABLE_FILE_BYTES: usize = 1024 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_HTTP_HEADERS: usize = 100;
const MAX_HTTP_HEADER_LINE_BYTES: usize = 16 * 1024;
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(15);
const SESSION_COOKIE_NAME: &str = "git_scope_session";
const OTP_QUERY_PARAM: &str = "otp";
const RANDOM_TOKEN_BYTES: usize = 32;
const REVIEW_NOTES_PREFIX: &str = "refs/notes/review/";
const REVIEW_NOTE_SUFFIX: &str = ".json";

#[derive(Debug, Subcommand)]
pub enum ScopeSubcommand {
    /// Stage, generate directory manifests, and sync a read-only repo mirror to S3 / static HTTP
    Publish(PublishArgs),
}

#[derive(Debug, Parser)]
#[command(
    name = "git-scope",
    version,
    about = "Launch the embedded GitScope visual Git workspace for the current repository"
)]
pub struct ScopeCli {
    #[command(subcommand)]
    pub command: Option<ScopeSubcommand>,

    /// Repository directory (defaults to current working directory)
    #[arg(short = 'C', long = "repo", global = true)]
    pub repo: Option<PathBuf>,

    /// Bind address for the local HTTP server
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,

    /// Port to listen on (0 for an OS-assigned ephemeral port)
    #[arg(short = 'p', long, default_value_t = 0)]
    pub port: u16,

    /// Do not automatically open the browser
    #[arg(long)]
    pub no_open: bool,

    /// Serve UI assets from a directory on disk instead of the embedded bundle
    #[arg(long)]
    pub assets_dir: Option<PathBuf>,

    /// Initial commit limit for history snapshots
    #[arg(long, default_value_t = DEFAULT_COMMIT_LIMIT)]
    pub limit: usize,

    /// Append JSONL AI cost report to <PATH> instead of printing to stdout on exit
    #[arg(long = "cost-report", value_name = "PATH")]
    pub cost_report: Option<PathBuf>,

    /// Print a troff manpage for git-scope and exit
    #[arg(long)]
    pub generate_manpage: bool,
}

pub fn entrypoint_scope<I, T>(args: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let collected: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let cli = match ScopeCli::try_parse_from(collected) {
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

    if cli.generate_manpage {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(render_manpage_scope().as_bytes());
        return EXIT_OK;
    }

    let repo_dir = cli
        .repo
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    if let Some(ScopeSubcommand::Publish(ref publish_args)) = cli.command {
        return run_publish_cli(&repo_dir, publish_args);
    }

    let (_backend, repo_info) = match GitCliBackend::discover(&repo_dir) {
        Ok(r) => r,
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
            eprintln!("error: failed to initialize async runtime: {e}");
            return EXIT_PRECONDITION;
        }
    };

    rt.block_on(async move {
        let server = match ScopeServer::bind(
            repo_info.toplevel.clone(),
            &cli.host,
            cli.port,
            cli.assets_dir.clone(),
            cli.limit.max(1),
        )
        .await
        {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: {e}");
                return EXIT_PRECONDITION;
            }
        };

        let url = server.url();
        let repo_name = server.repo().repo_name();
        println!(
            "git-scope serving `{repo_name}` ({})",
            repo_info.toplevel.display()
        );
        println!("  URL: {url}");
        if !server.has_ui_assets() {
            eprintln!(
                "  warning: embedded GitScope UI bundle is not built; run `cd gitscope && npm run build:server` and rebuild `git-scope` (or pass --assets-dir)."
            );
        }
        println!("  Press Ctrl+C to stop.");

        if !cli.no_open {
            open_browser(&url);
        }

        let usage_tracker = Arc::clone(server.chat().usage_tracker());
        let res = server.serve().await;
        emit_cost_report(&usage_tracker, "git-scope", cli.cost_report.as_deref());
        if let Err(e) = res {
            eprintln!("error: server failed: {e}");
            return EXIT_PRECONDITION;
        }
        EXIT_OK
    })
}

fn open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(url);
        c
    };

    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    };

    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };

    let _ = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

// ---------------------------------------------------------------------------
// Data Transfer Objects (matching gitscope/src/types.ts)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteInfo {
    pub name: String,
    pub url: String,
    pub via_proxy: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSummary {
    pub id: String,
    pub name: String,
    pub backend: String,
    pub lab: bool,
    pub permission_mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McsMetadata {
    pub ratio: f64,
    pub compression_pct: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline_cost: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_cost: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub residual_cost: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_cost: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metric: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitDto {
    pub oid: String,
    pub message: String,
    pub parents: Vec<String>,
    pub author: String,
    pub time: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcs: Option<McsMetadata>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefEntry {
    pub name: String,
    pub oid: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusEntry {
    pub path: String,
    pub head: u8,
    pub work: u8,
    pub stage: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotDto {
    pub id: String,
    pub name: String,
    pub backend: String,
    pub permission_mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    pub lab: bool,
    pub head: String,
    pub branch: String,
    pub branches: Vec<RefEntry>,
    pub tags: Vec<RefEntry>,
    pub commits: Vec<CommitDto>,
    pub has_more_commits: bool,
    pub status: Vec<StatusEntry>,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitNoteDto {
    pub ref_name: String,
    pub text: String,
}

// Note: gitscope expects `{ ref, text }` on CommitNote.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireCommitNote {
    #[serde(rename = "ref")]
    pub ref_name: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangedFileDto {
    pub path: String,
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetailDto {
    pub files: Vec<String>,
    pub changed: Vec<ChangedFileDto>,
    pub refs: Vec<String>,
    pub notes: Vec<WireCommitNote>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchComparisonDto {
    pub base: String,
    pub compare: String,
    pub base_oid: String,
    pub compare_oid: String,
    pub merge_base: Option<String>,
    pub ahead_oids: Vec<String>,
    pub behind_oids: Vec<String>,
    pub commits: Vec<CommitDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlameLineDto {
    pub line: usize,
    pub oid: String,
    pub author: String,
    pub time: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uncommitted: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHookInfoDto {
    pub name: String,
    pub exists: bool,
    pub enabled: bool,
    pub has_sample: bool,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_content: Option<String>,
    pub path: String,
    pub size: usize,
    pub is_custom: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHooksSnapshotDto {
    pub hooks_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configured_hooks_path: Option<String>,
    pub is_custom_path: bool,
    pub hooks: Vec<GitHookInfoDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitRemoteBranchInfoDto {
    pub name: String,
    pub full_name: String,
    pub oid: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitRemoteDetailDto {
    pub name: String,
    pub fetch_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push_url: Option<String>,
    pub fetch_refspecs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_branch: Option<String>,
    pub branches: Vec<GitRemoteBranchInfoDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitRemotesSnapshotDto {
    pub remotes: Vec<GitRemoteDetailDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandActionResultDto {
    pub snapshot: SnapshotDto,
    pub output: String,
}

fn validate_hook_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() || name.len() > 80 {
        return Err("Hook name must be between 1 and 80 characters.".to_owned());
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        || name.contains("..")
    {
        return Err(
            "Hook name must start with a letter or digit and contain only letters, digits, '.', '_', or '-'."
                .to_owned(),
        );
    }
    if name.ends_with(".sample") || name.ends_with(".disabled") {
        return Err("Hook name cannot end with .sample or .disabled.".to_owned());
    }
    Ok(name.to_owned())
}

fn is_file_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| (m.permissions().mode() & 0o111) != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.exists()
    }
}

fn set_file_executable(path: &Path, enabled: bool) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)
            .map_err(|e| format!("Failed to read permissions: {e}"))?
            .permissions();
        let mode = perms.mode();
        let next_mode = if enabled { mode | 0o755 } else { mode & !0o111 };
        perms.set_mode(next_mode);
        std::fs::set_permissions(path, perms)
            .map_err(|e| format!("Failed to update permissions: {e}"))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, enabled);
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewCommentDto {
    pub id: String,
    pub session: String,
    pub commit_oid: String,
    pub path: String,
    pub start_line: u32,
    pub start_column: u32,
    pub end_line: u32,
    pub end_column: u32,
    pub side: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_text: Option<String>,
    pub body: String,
    pub author: String,
    pub created_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewSessionNotePayload {
    pub version: u32,
    pub session: String,
    pub commit_oid: String,
    pub comments: Vec<ReviewCommentDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewSessionSummaryDto {
    pub name: String,
    #[serde(rename = "ref")]
    pub ref_name: String,
    pub comment_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewDataDto {
    pub sessions: Vec<ReviewSessionSummaryDto>,
    pub comments: Vec<ReviewCommentDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmoduleAncestorInfoDto {
    pub name: String,
    pub repo_path: String,
    pub relative_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded_oid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    pub depth: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSubmoduleInfoDto {
    pub name: String,
    pub path: String,
    pub full_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_path: Option<String>,
    pub depth: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shallow: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignore: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded_oid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_out_oid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_out_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_out_message: Option<String>,
    pub configured: bool,
    pub initialized: bool,
    pub dirty: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gitdir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nested_count: Option<usize>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSubmodulesSnapshotDto {
    pub has_gitmodules: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_remote_url: Option<String>,
    pub ancestors: Vec<SubmoduleAncestorInfoDto>,
    pub submodules: Vec<GitSubmoduleInfoDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmoduleLogSnapshotDto {
    pub name: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub commits: Vec<CommitDto>,
}

#[derive(Debug, Clone)]
struct GitmoduleParsedEntry {
    name: String,
    path: String,
    url: String,
    branch: Option<String>,
    update: Option<String>,
    shallow: Option<bool>,
    ignore: Option<String>,
}

fn parse_git_config_val(raw: &str) -> String {
    let mut out = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in raw.chars() {
        if escaped {
            match ch {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'b' => out.push('\x08'),
                other => out.push(other),
            }
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if !in_quotes && (ch == '#' || ch == ';') {
            break;
        }
        out.push(ch);
    }
    out.trim().to_owned()
}

// ---------------------------------------------------------------------------
// Native Accelerated Git Engine
// ---------------------------------------------------------------------------

pub struct ScopeRepo {
    initial_toplevel: PathBuf,
    active_toplevel: Mutex<PathBuf>,
    commit_limit: Mutex<usize>,
    tool_bins: HashMap<String, PathBuf>,
}

impl ScopeRepo {
    pub fn new(toplevel: PathBuf, commit_limit: usize) -> Self {
        let canonical = std::fs::canonicalize(&toplevel).unwrap_or(toplevel);
        Self {
            initial_toplevel: canonical.clone(),
            active_toplevel: Mutex::new(canonical),
            commit_limit: Mutex::new(commit_limit.max(1)),
            tool_bins: HashMap::new(),
        }
    }

    pub fn with_tool_bin(mut self, bin_name: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        self.tool_bins.insert(bin_name.into(), path.into());
        self
    }

    pub fn toplevel(&self) -> PathBuf {
        self.active_toplevel.lock().unwrap().clone()
    }

    pub fn repo_name(&self) -> String {
        self.toplevel()
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("repository")
            .to_owned()
    }

    fn git_in(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .map_err(|e| format!("failed to run git: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            let msg = if !stderr.is_empty() {
                stderr
            } else if !stdout.is_empty() {
                stdout
            } else {
                format!("git {} failed with status {}", args.join(" "), out.status)
            };
            return Err(msg);
        }
        Ok(out.stdout)
    }

    fn git_string_in(dir: &Path, args: &[&str]) -> Result<String, String> {
        let bytes = Self::git_in(dir, args)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn git(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        let dir = self.toplevel();
        Self::git_in(&dir, args)
    }

    fn git_with_stdin(&self, args: &[&str], stdin_bytes: &[u8]) -> Result<Vec<u8>, String> {
        let dir = self.toplevel();
        let mut child = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("failed to spawn git: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(stdin_bytes)
                .map_err(|e| format!("failed to write to git stdin: {e}"))?;
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("failed to wait for git: {e}"))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(if stderr.is_empty() {
                format!("git {} failed with status {}", args.join(" "), out.status)
            } else {
                stderr
            });
        }
        Ok(out.stdout)
    }

    fn git_string(&self, args: &[&str]) -> Result<String, String> {
        let bytes = self.git(args)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn resolve_oid(&self, rev: &str) -> Result<String, String> {
        let trimmed = rev.trim();
        if trimmed.is_empty() {
            return Err("Empty revision.".to_owned());
        }
        let spec = format!("{trimmed}^{{commit}}");
        let out = self.git_string(&["rev-parse", "--verify", &spec])?;
        Ok(out.trim().to_owned())
    }

    fn remote_info(&self) -> Option<RemoteInfo> {
        let url = self
            .git_string(&["config", "--get", "remote.origin.url"])
            .ok()?
            .trim()
            .to_owned();
        if url.is_empty() {
            return None;
        }
        Some(RemoteInfo {
            name: "origin".to_owned(),
            url,
            via_proxy: false,
        })
    }

    fn author_name(&self) -> String {
        self.git_string(&["config", "--get", "user.name"])
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "GitScope User".to_owned())
    }

    pub fn dispatch(&self, method: &str, args: &[Value]) -> Result<Value, String> {
        match method {
            "list" => Ok(serde_json::to_value(self.list()).unwrap()),
            "open" => Ok(serde_json::to_value(self.snapshot(None)?).unwrap()),
            "refresh" | "snapshot" => {
                let limit = args.first().and_then(|v| v.as_u64()).map(|n| n as usize);
                Ok(serde_json::to_value(self.snapshot(limit)?).unwrap())
            }
            "detail" => {
                let rev = arg_str(args, 0, "ref")?;
                let compare = args
                    .get(1)
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty());
                Ok(serde_json::to_value(self.detail(rev, compare)?).unwrap())
            }
            "file" => {
                let path = arg_str(args, 0, "path")?;
                let rev = args
                    .get(1)
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty());
                Ok(Value::String(self.file(path, rev)?))
            }
            "fileAtCommit" => {
                let path = arg_str(args, 0, "path")?;
                let rev = arg_str(args, 1, "ref")?;
                let (exists, content) = self.file_at_commit(path, rev)?;
                Ok(json!({ "exists": exists, "content": content }))
            }
            "blame" => {
                let path = arg_str(args, 0, "path")?;
                let rev = args
                    .get(1)
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty());
                let working = args.get(2).and_then(|v| v.as_str());
                Ok(serde_json::to_value(self.blame(path, rev, working)?).unwrap())
            }
            "filterCommitsByPath" => {
                let prefix = arg_str(args, 0, "prefix")?;
                let oids: Option<Vec<String>> = args.get(1).and_then(|v| {
                    v.as_array().map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(ToOwned::to_owned))
                            .collect()
                    })
                });
                Ok(
                    serde_json::to_value(self.filter_commits_by_path(prefix, oids.as_deref())?)
                        .unwrap(),
                )
            }
            "compareBranches" => {
                let base = arg_str(args, 0, "baseBranch")?;
                let compare = arg_str(args, 1, "compareBranch")?;
                Ok(serde_json::to_value(self.compare_branches(base, compare)?).unwrap())
            }
            "save" => {
                let path = arg_str(args, 0, "path")?;
                let text = arg_str(args, 1, "text")?;
                Ok(serde_json::to_value(self.save(path, text)?).unwrap())
            }
            "remove" => {
                let path = arg_str(args, 0, "path")?;
                Ok(serde_json::to_value(self.remove(path)?).unwrap())
            }
            "stage" => {
                let path = arg_str(args, 0, "path")?;
                Ok(serde_json::to_value(self.stage(path)?).unwrap())
            }
            "commit" => {
                let msg = arg_str(args, 0, "message")?;
                Ok(serde_json::to_value(self.commit(msg)?).unwrap())
            }
            "branch" => {
                let name = arg_str(args, 0, "name")?;
                Ok(serde_json::to_value(self.branch(name)?).unwrap())
            }
            "checkout" => {
                let rev = arg_str(args, 0, "ref")?;
                Ok(serde_json::to_value(self.checkout(rev)?).unwrap())
            }
            "tag" => {
                let name = arg_str(args, 0, "name")?;
                Ok(serde_json::to_value(self.tag(name)?).unwrap())
            }
            "merge" => {
                let target = arg_str(args, 0, "target")?;
                let kind = args.get(1).and_then(|v| v.as_str()).unwrap_or("merge");
                Ok(serde_json::to_value(self.merge(target, kind)?).unwrap())
            }
            "rebase" => {
                let input = args
                    .first()
                    .ok_or_else(|| "Missing rebase payload.".to_owned())?;
                Ok(serde_json::to_value(self.rebase(input)?).unwrap())
            }
            "untangle" => {
                let empty = json!({});
                let input = args.first().unwrap_or(&empty);
                Ok(serde_json::to_value(self.untangle(input)?).unwrap())
            }
            "mcs" => {
                let empty = json!({});
                let input = args.first().unwrap_or(&empty);
                Ok(serde_json::to_value(self.mcs(input)?).unwrap())
            }
            "fetchRemote" => {
                let remote = args
                    .first()
                    .and_then(|v| {
                        v.as_str()
                            .or_else(|| v.get("remote").and_then(|r| r.as_str()))
                    })
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                Ok(serde_json::to_value(self.fetch_remote(remote)?).unwrap())
            }
            "terminal" => {
                let input = arg_str(args, 0, "input")?;
                Ok(Value::String(self.terminal(input)?))
            }
            "listReviews" => Ok(serde_json::to_value(self.list_reviews()?).unwrap()),
            "startReviewSession" => {
                let name = arg_str(args, 0, "session")?;
                Ok(serde_json::to_value(self.start_review_session(name)?).unwrap())
            }
            "addReviewComment" => {
                let input = args
                    .first()
                    .ok_or_else(|| "Missing addReviewComment payload.".to_owned())?;
                Ok(serde_json::to_value(self.add_review_comment(input)?).unwrap())
            }
            "updateReviewComment" => {
                let input = args
                    .first()
                    .ok_or_else(|| "Missing updateReviewComment payload.".to_owned())?;
                Ok(serde_json::to_value(self.update_review_comment(input)?).unwrap())
            }
            "deleteReviewComment" => {
                let input = args
                    .first()
                    .ok_or_else(|| "Missing deleteReviewComment payload.".to_owned())?;
                Ok(serde_json::to_value(self.delete_review_comment(input)?).unwrap())
            }
            "recollectReview" => {
                let input = args
                    .first()
                    .ok_or_else(|| "Missing recollectReview payload.".to_owned())?;
                Ok(self.recollect_review(input)?)
            }
            "listHooks" => Ok(serde_json::to_value(self.list_hooks()?).unwrap()),
            "saveHook" => {
                let name = arg_str(args, 0, "name")?;
                let content = arg_str(args, 1, "content")?;
                let enabled = args.get(2).and_then(|v| v.as_bool()).unwrap_or(true);
                Ok(serde_json::to_value(self.save_hook(name, content, enabled)?).unwrap())
            }
            "toggleHook" => {
                let name = arg_str(args, 0, "name")?;
                let enabled = args
                    .get(1)
                    .and_then(|v| v.as_bool())
                    .ok_or_else(|| "Missing `enabled` boolean argument.".to_owned())?;
                Ok(serde_json::to_value(self.toggle_hook(name, enabled)?).unwrap())
            }
            "deleteHook" => {
                let name = arg_str(args, 0, "name")?;
                Ok(serde_json::to_value(self.delete_hook(name)?).unwrap())
            }
            "setHooksPath" => {
                let path = args.first().and_then(|v| v.as_str());
                Ok(serde_json::to_value(self.set_hooks_path(path)?).unwrap())
            }
            "listRemotes" => Ok(serde_json::to_value(self.list_remotes()?).unwrap()),
            "addRemote" => {
                let name = arg_str(args, 0, "name")?;
                let url = arg_str(args, 1, "url")?;
                let push_url = args.get(2).and_then(|v| v.as_str());
                Ok(serde_json::to_value(self.add_remote(name, url, push_url)?).unwrap())
            }
            "updateRemote" => {
                let name = arg_str(args, 0, "name")?;
                let url = arg_str(args, 1, "url")?;
                let push_url = args.get(2).and_then(|v| v.as_str());
                Ok(serde_json::to_value(self.update_remote(name, url, push_url)?).unwrap())
            }
            "deleteRemote" => {
                let name = arg_str(args, 0, "name")?;
                Ok(serde_json::to_value(self.delete_remote(name)?).unwrap())
            }
            "listSubmodules" => Ok(serde_json::to_value(self.list_submodules()?).unwrap()),
            "submoduleLog" => {
                let target = arg_str(args, 0, "nameOrPath")?;
                let limit = args
                    .get(1)
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize)
                    .unwrap_or(25);
                Ok(serde_json::to_value(self.submodule_log(target, limit)?).unwrap())
            }
            "addSubmodule" => {
                let input = args
                    .first()
                    .ok_or_else(|| "Missing addSubmodule payload.".to_owned())?;
                Ok(serde_json::to_value(self.add_submodule(input)?).unwrap())
            }
            "initSubmodule" => {
                let target = args
                    .first()
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty());
                let recursive = args
                    .get(1)
                    .and_then(|v| v.get("recursive"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                Ok(serde_json::to_value(self.init_submodule(target, recursive)?).unwrap())
            }
            "syncSubmodule" => {
                let target = args
                    .first()
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty());
                let recursive = args
                    .get(1)
                    .and_then(|v| v.get("recursive"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                Ok(serde_json::to_value(self.sync_submodule(target, recursive)?).unwrap())
            }
            "updateSubmodule" => {
                let empty = json!({});
                let input = args.first().unwrap_or(&empty);
                Ok(serde_json::to_value(self.update_submodule(input)?).unwrap())
            }
            "editSubmodule" => {
                let input = args
                    .first()
                    .ok_or_else(|| "Missing editSubmodule payload.".to_owned())?;
                Ok(serde_json::to_value(self.edit_submodule(input)?).unwrap())
            }
            "removeSubmodule" => {
                let target = arg_str(args, 0, "nameOrPath")?;
                let remove_files = args
                    .get(1)
                    .and_then(|v| v.get("removeFiles"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                Ok(serde_json::to_value(self.remove_submodule(target, remove_files)?).unwrap())
            }
            "switchRepo" => {
                let repo_path = arg_str(args, 0, "repoPath")?;
                Ok(serde_json::to_value(self.switch_repo(repo_path)?).unwrap())
            }
            other => Err(format!(
                "Operation `{other}` is not supported in local server mode."
            )),
        }
    }

    pub fn list(&self) -> Vec<WorkspaceSummary> {
        vec![WorkspaceSummary {
            id: "repo".to_owned(),
            name: self.repo_name(),
            backend: "server".to_owned(),
            lab: false,
            permission_mode: "readwrite".to_owned(),
            remote: self.remote_info(),
            repo_path: Some(self.toplevel().display().to_string()),
        }]
    }

    fn resolve_hooks_dir(&self) -> Result<(PathBuf, String, Option<String>, bool), String> {
        let toplevel = self.toplevel();
        let configured = self
            .git_string(&["config", "--get", "core.hooksPath"])
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if let Some(cfg) = configured {
            let p = PathBuf::from(&cfg);
            let abs = if p.is_absolute() {
                p
            } else {
                toplevel.join(&p)
            };
            return Ok((abs, cfg.clone(), Some(cfg), true));
        }
        let default_rel = self
            .git_string(&["rev-parse", "--git-path", "hooks"])
            .map(|s| s.trim().to_owned())
            .unwrap_or_else(|_| ".git/hooks".to_owned());
        let p = PathBuf::from(&default_rel);
        let abs = if p.is_absolute() {
            p
        } else {
            toplevel.join(&p)
        };
        Ok((abs, default_rel, None, false))
    }

    pub fn list_hooks(&self) -> Result<GitHooksSnapshotDto, String> {
        const STANDARD_HOOK_NAMES: &[&str] = &[
            "pre-commit",
            "prepare-commit-msg",
            "commit-msg",
            "post-commit",
            "pre-merge-commit",
            "post-merge",
            "pre-push",
            "pre-rebase",
            "post-checkout",
            "post-rewrite",
            "applypatch-msg",
            "pre-applypatch",
            "post-applypatch",
            "pre-receive",
            "update",
            "post-receive",
            "post-update",
            "reference-transaction",
            "pre-auto-gc",
        ];

        let (abs_dir, display_path, configured_hooks_path, is_custom_path) =
            self.resolve_hooks_dir()?;
        let mut entry_names = BTreeSet::new();
        if let Ok(rd) = std::fs::read_dir(&abs_dir) {
            for entry in rd.flatten() {
                if let Some(name) = entry.file_name().to_str() {
                    if entry
                        .file_type()
                        .map(|t| t.is_file() || t.is_symlink())
                        .unwrap_or(false)
                    {
                        entry_names.insert(name.to_owned());
                    }
                }
            }
        }

        let standard_set: HashSet<&str> = STANDARD_HOOK_NAMES.iter().copied().collect();
        let mut custom_names = BTreeSet::new();
        for entry in &entry_names {
            if entry.starts_with('.') {
                continue;
            }
            let base = entry
                .strip_suffix(".sample")
                .or_else(|| entry.strip_suffix(".disabled"))
                .unwrap_or(entry);
            if !base.is_empty() && !standard_set.contains(base) && validate_hook_name(base).is_ok()
            {
                custom_names.insert(base.to_owned());
            }
        }

        let mut ordered: Vec<(String, bool)> = STANDARD_HOOK_NAMES
            .iter()
            .map(|s| ((*s).to_owned(), false))
            .collect();
        for c in custom_names {
            ordered.push((c, true));
        }

        let mut hooks = Vec::with_capacity(ordered.len());
        for (name, is_custom) in ordered {
            let active_path = abs_dir.join(&name);
            let disabled_name = format!("{name}.disabled");
            let disabled_path = abs_dir.join(&disabled_name);
            let sample_name = format!("{name}.sample");
            let sample_path = abs_dir.join(&sample_name);

            let has_active = entry_names.contains(&name);
            let has_disabled = !has_active && entry_names.contains(&disabled_name);
            let has_sample = entry_names.contains(&sample_name);

            let (exists, enabled, content, rel_name) = if has_active {
                let text = std::fs::read_to_string(&active_path).unwrap_or_default();
                let exec = is_file_executable(&active_path);
                (true, exec, text, name.clone())
            } else if has_disabled {
                let text = std::fs::read_to_string(&disabled_path).unwrap_or_default();
                (true, false, text, disabled_name)
            } else {
                (false, false, String::new(), name.clone())
            };

            let sample_content = if has_sample {
                std::fs::read_to_string(&sample_path).ok()
            } else {
                None
            };
            let size = if exists { content.len() } else { 0 };
            hooks.push(GitHookInfoDto {
                name,
                exists,
                enabled,
                has_sample,
                content,
                sample_content,
                path: format!("{}/{}", display_path.trim_end_matches('/'), rel_name),
                size,
                is_custom,
            });
        }

        Ok(GitHooksSnapshotDto {
            hooks_path: display_path,
            configured_hooks_path,
            is_custom_path,
            hooks,
        })
    }

    pub fn save_hook(
        &self,
        raw_name: &str,
        content: &str,
        enabled: bool,
    ) -> Result<GitHooksSnapshotDto, String> {
        let name = validate_hook_name(raw_name)?;
        let (abs_dir, _, _, _) = self.resolve_hooks_dir()?;
        std::fs::create_dir_all(&abs_dir)
            .map_err(|e| format!("Failed to create hooks directory: {e}"))?;
        let active_path = abs_dir.join(&name);
        let disabled_path = abs_dir.join(format!("{name}.disabled"));
        let normalized = if content.ends_with('\n') {
            content.to_owned()
        } else {
            format!("{content}\n")
        };
        std::fs::write(&active_path, normalized.as_bytes())
            .map_err(|e| format!("Failed to write hook `{name}`: {e}"))?;
        set_file_executable(&active_path, enabled)?;
        if disabled_path.exists() {
            let _ = std::fs::remove_file(&disabled_path);
        }
        self.list_hooks()
    }

    pub fn toggle_hook(
        &self,
        raw_name: &str,
        enabled: bool,
    ) -> Result<GitHooksSnapshotDto, String> {
        let name = validate_hook_name(raw_name)?;
        let (abs_dir, _, _, _) = self.resolve_hooks_dir()?;
        let active_path = abs_dir.join(&name);
        let disabled_path = abs_dir.join(format!("{name}.disabled"));
        if active_path.exists() {
            set_file_executable(&active_path, enabled)?;
            return self.list_hooks();
        }
        if disabled_path.exists() {
            let content = std::fs::read_to_string(&disabled_path)
                .map_err(|e| format!("Failed to read hook `{name}`: {e}"))?;
            return self.save_hook(&name, &content, enabled);
        }
        Err(format!("Hook `{name}` does not exist yet."))
    }

    pub fn delete_hook(&self, raw_name: &str) -> Result<GitHooksSnapshotDto, String> {
        let name = validate_hook_name(raw_name)?;
        let (abs_dir, _, _, _) = self.resolve_hooks_dir()?;
        let active_path = abs_dir.join(&name);
        let disabled_path = abs_dir.join(format!("{name}.disabled"));
        if active_path.exists() {
            std::fs::remove_file(&active_path)
                .map_err(|e| format!("Failed to delete hook `{name}`: {e}"))?;
        }
        if disabled_path.exists() {
            let _ = std::fs::remove_file(&disabled_path);
        }
        self.list_hooks()
    }

    pub fn set_hooks_path(&self, raw_path: Option<&str>) -> Result<GitHooksSnapshotDto, String> {
        let trimmed = raw_path.unwrap_or("").trim();
        if trimmed.is_empty() {
            let _ = self.git(&["config", "--local", "--unset", "core.hooksPath"]);
        } else {
            self.git(&["config", "--local", "core.hooksPath", trimmed])?;
        }
        self.list_hooks()
    }

    fn validate_remote_name(raw: &str) -> Result<String, String> {
        let name = raw.trim();
        if name.is_empty() {
            return Err("Remote name is required.".to_owned());
        }
        let valid_chars = name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        let starts_ok = name
            .chars()
            .next()
            .map(|c| c.is_ascii_alphanumeric())
            .unwrap_or(false);
        if !valid_chars || !starts_ok || name.contains("..") {
            return Err(format!(
                "Invalid remote name \"{name}\". Use letters, numbers, \".\", \"_\", or \"-\"."
            ));
        }
        Ok(name.to_owned())
    }

    pub fn list_remotes(&self) -> Result<GitRemotesSnapshotDto, String> {
        let names_out = self.git_string(&["remote"]).unwrap_or_default();
        let mut names: Vec<String> = names_out
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect();

        names.sort_by(|a, b| {
            if a == "origin" {
                std::cmp::Ordering::Less
            } else if b == "origin" {
                std::cmp::Ordering::Greater
            } else {
                a.cmp(b)
            }
        });

        let mut remotes = Vec::with_capacity(names.len());
        for name in names {
            let fetch_url = self
                .git_string(&["remote", "get-url", &name])
                .map(|s| s.trim().to_owned())
                .unwrap_or_default();

            let push_url = self
                .git_string(&["remote", "get-url", "--push", &name])
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|u| !u.is_empty() && u != &fetch_url);

            let fetch_key = format!("remote.{name}.fetch");
            let fetch_refspecs: Vec<String> = self
                .git_string(&["config", "--get-all", &fetch_key])
                .unwrap_or_default()
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect();

            let head_ref_arg = format!("refs/remotes/{name}/HEAD");
            let head_prefix = format!("refs/remotes/{name}/");
            let head_branch = self
                .git_string(&["symbolic-ref", "--quiet", &head_ref_arg])
                .ok()
                .map(|s| s.trim().to_owned())
                .and_then(|s| s.strip_prefix(&head_prefix).map(str::to_owned));

            let refs_prefix = format!("refs/remotes/{name}/");
            let refs_out = self
                .git_string(&[
                    "for-each-ref",
                    "--format=%(refname)\t%(objectname)",
                    &refs_prefix,
                ])
                .unwrap_or_default();

            let mut branches = Vec::new();
            for line in refs_out.lines() {
                let mut parts = line.splitn(2, '\t');
                let Some(refname) = parts.next() else {
                    continue;
                };
                let Some(oid) = parts.next() else {
                    continue;
                };
                if let Some(short) = refname.strip_prefix(&refs_prefix) {
                    if short == "HEAD" || short.is_empty() {
                        continue;
                    }
                    branches.push(GitRemoteBranchInfoDto {
                        name: short.to_owned(),
                        full_name: format!("{name}/{short}"),
                        oid: oid.trim().to_owned(),
                    });
                }
            }

            remotes.push(GitRemoteDetailDto {
                name,
                fetch_url,
                push_url,
                fetch_refspecs,
                head_branch,
                branches,
            });
        }

        Ok(GitRemotesSnapshotDto { remotes })
    }

    pub fn add_remote(
        &self,
        raw_name: &str,
        raw_url: &str,
        raw_push_url: Option<&str>,
    ) -> Result<GitRemotesSnapshotDto, String> {
        let name = Self::validate_remote_name(raw_name)?;
        let url = raw_url.trim();
        if url.is_empty() {
            return Err("Remote URL is required.".to_owned());
        }
        self.git(&["remote", "add", &name, url])?;
        if let Some(push) = raw_push_url
            .map(str::trim)
            .filter(|p| !p.is_empty() && *p != url)
        {
            self.git(&["remote", "set-url", "--push", &name, push])?;
        }
        self.list_remotes()
    }

    pub fn update_remote(
        &self,
        raw_name: &str,
        raw_url: &str,
        raw_push_url: Option<&str>,
    ) -> Result<GitRemotesSnapshotDto, String> {
        let name = Self::validate_remote_name(raw_name)?;
        let url = raw_url.trim();
        if url.is_empty() {
            return Err("Remote URL is required.".to_owned());
        }
        self.git(&["remote", "set-url", &name, url])?;
        let push_key = format!("remote.{name}.pushurl");
        if let Some(push) = raw_push_url
            .map(str::trim)
            .filter(|p| !p.is_empty() && *p != url)
        {
            self.git(&["remote", "set-url", "--push", &name, push])?;
        } else {
            let _ = self.git(&["config", "--local", "--unset-all", &push_key]);
        }
        self.list_remotes()
    }

    pub fn delete_remote(&self, raw_name: &str) -> Result<GitRemotesSnapshotDto, String> {
        let name = Self::validate_remote_name(raw_name)?;
        self.git(&["remote", "remove", &name])?;
        self.list_remotes()
    }

    // -----------------------------------------------------------------------
    // Submodules (recursive nesting + upward superproject ancestor chain)
    // -----------------------------------------------------------------------

    fn normalize_submodule_path(raw: &str) -> String {
        let mut s = raw.trim().replace('\\', "/");
        while let Some(stripped) = s.strip_prefix("./") {
            s = stripped.to_owned();
        }
        while s.ends_with('/') {
            s.pop();
        }
        s
    }

    fn validate_submodule_path(raw: &str) -> Result<String, String> {
        let norm = Self::normalize_submodule_path(raw);
        if norm.is_empty() {
            return Err("Submodule path is required.".to_owned());
        }
        if norm.starts_with('/') || norm.contains('\0') {
            return Err("Submodule path must be relative to the repository root.".to_owned());
        }
        for part in norm.split('/') {
            if part.is_empty() || part == "." || part == ".." || part == ".git" {
                return Err(format!("Invalid submodule path \"{raw}\"."));
            }
        }
        Ok(norm)
    }

    fn validate_submodule_name(raw: &str) -> Result<String, String> {
        let name = raw.trim();
        if name.is_empty()
            || name.contains('\0')
            || name.contains('\n')
            || name.contains('\r')
            || name.contains("..")
        {
            return Err(format!("Invalid submodule name \"{raw}\"."));
        }
        Ok(name.to_owned())
    }

    fn derive_submodule_path_from_url(url: &str) -> String {
        let cleaned = url.trim().trim_end_matches('/');
        if cleaned.is_empty() {
            return String::new();
        }
        let pos = cleaned
            .rfind('/')
            .into_iter()
            .chain(cleaned.rfind(':'))
            .max();
        let seg = match pos {
            Some(i) => &cleaned[i + 1..],
            None => cleaned,
        };
        seg.strip_suffix(".git")
            .or_else(|| seg.strip_suffix(".GIT"))
            .unwrap_or(seg)
            .trim()
            .to_owned()
    }

    fn resolve_submodule_url_str(submodule_url: &str, parent_remote_url: Option<&str>) -> String {
        let raw = submodule_url.trim();
        if raw.is_empty() || (!raw.starts_with("./") && !raw.starts_with("../")) {
            return raw.to_owned();
        }
        let Some(parent_raw) = parent_remote_url.map(|s| s.trim().trim_end_matches('/')) else {
            return raw.to_owned();
        };
        if parent_raw.is_empty() {
            return raw.to_owned();
        }

        // Standard scheme://host/path URLs
        if let Some(scheme_idx) = parent_raw.find("://") {
            let after_scheme = &parent_raw[scheme_idx + 3..];
            let (authority, path_part) = match after_scheme.find('/') {
                Some(idx) => (&after_scheme[..idx], &after_scheme[idx + 1..]),
                None => (after_scheme, ""),
            };
            let mut parts: Vec<String> = path_part
                .split('/')
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect();
            for seg in raw.split('/') {
                if seg.is_empty() || seg == "." {
                    continue;
                }
                if seg == ".." {
                    parts.pop();
                } else {
                    parts.push(seg.to_owned());
                }
            }
            return format!(
                "{}://{}/{}",
                &parent_raw[..scheme_idx],
                authority,
                parts.join("/")
            );
        }

        // SCP-style git@host:org/repo.git
        if let Some((prefix, rest)) = parent_raw.split_once(':') {
            if prefix.contains('@') {
                let mut parts: Vec<String> = rest
                    .trim_start_matches('/')
                    .split('/')
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect();
                for seg in raw.split('/') {
                    if seg.is_empty() || seg == "." {
                        continue;
                    }
                    if seg == ".." {
                        parts.pop();
                    } else {
                        parts.push(seg.to_owned());
                    }
                }
                return format!("{prefix}:{}", parts.join("/"));
            }
        }

        raw.to_owned()
    }

    fn parse_gitmodules_entries(content: &str) -> Vec<GitmoduleParsedEntry> {
        let mut entries: Vec<GitmoduleParsedEntry> = Vec::new();
        let mut by_name: HashMap<String, usize> = HashMap::new();
        let mut current: Option<usize> = None;

        for raw_line in content.replace("\r\n", "\n").lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                let inner = &trimmed[1..trimmed.len() - 1];
                let lower = inner.to_ascii_lowercase();
                if lower.starts_with("submodule") {
                    if let (Some(q1), Some(q2)) = (inner.find('"'), inner.rfind('"')) {
                        if q2 > q1 {
                            let name = inner[q1 + 1..q2]
                                .replace("\\\"", "\"")
                                .replace("\\\\", "\\");
                            let idx = *by_name.entry(name.clone()).or_insert_with(|| {
                                let i = entries.len();
                                entries.push(GitmoduleParsedEntry {
                                    name,
                                    path: String::new(),
                                    url: String::new(),
                                    branch: None,
                                    update: None,
                                    shallow: None,
                                    ignore: None,
                                });
                                i
                            });
                            current = Some(idx);
                            continue;
                        }
                    }
                }
                current = None;
                continue;
            }

            let Some(idx) = current else {
                continue;
            };
            let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
                continue;
            };
            let key = raw_key.trim().to_ascii_lowercase();
            let val = parse_git_config_val(raw_val);
            let entry = &mut entries[idx];
            match key.as_str() {
                "path" => entry.path = Self::normalize_submodule_path(&val),
                "url" => entry.url = val,
                "branch" => {
                    if !val.is_empty() {
                        entry.branch = Some(val);
                    }
                }
                "update" => {
                    if !val.is_empty() {
                        entry.update = Some(val);
                    }
                }
                "shallow" => {
                    entry.shallow = Some(val.eq_ignore_ascii_case("true") || val == "1");
                }
                "ignore" => {
                    if !val.is_empty() {
                        entry.ignore = Some(val);
                    }
                }
                _ => {}
            }
        }
        entries.into_iter().filter(|e| !e.name.is_empty()).collect()
    }

    fn read_gitmodules_in(dir: &Path) -> Option<String> {
        let working = dir.join(".gitmodules");
        if let Ok(text) = std::fs::read_to_string(&working) {
            return Some(text);
        }
        Self::git_string_in(dir, &["show", "HEAD:.gitmodules"]).ok()
    }

    fn read_head_gitlinks_in(dir: &Path) -> HashMap<String, String> {
        let mut links = HashMap::new();
        let Ok(out) = Self::git_string_in(dir, &["ls-tree", "-r", "HEAD"]) else {
            return links;
        };
        for line in out.lines() {
            let Some((meta, path)) = line.split_once('\t') else {
                continue;
            };
            let mut parts = meta.split_whitespace();
            let mode = parts.next().unwrap_or("");
            let kind = parts.next().unwrap_or("");
            let oid = parts.next().unwrap_or("");
            if (mode == "160000" || kind == "commit") && !oid.is_empty() {
                let norm = Self::normalize_submodule_path(path);
                if !norm.is_empty() {
                    links.insert(norm, oid.to_owned());
                }
            }
        }
        links
    }

    fn remote_origin_url_in(dir: &Path) -> Option<String> {
        if let Ok(url) = Self::git_string_in(dir, &["config", "--get", "remote.origin.url"]) {
            let trimmed = url.trim().to_owned();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
        let remotes = Self::git_string_in(dir, &["remote"]).ok()?;
        let first = remotes.lines().map(str::trim).find(|l| !l.is_empty())?;
        let key = format!("remote.{first}.url");
        let url = Self::git_string_in(dir, &["config", "--get", &key]).ok()?;
        let trimmed = url.trim().to_owned();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }

    fn path_relative_posix(base: &Path, child: &Path) -> Option<String> {
        let rel = child.strip_prefix(base).ok()?;
        let joined = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if joined.is_empty() {
            None
        } else {
            Some(joined)
        }
    }

    fn discover_ancestors(start_dir: &Path) -> Vec<SubmoduleAncestorInfoDto> {
        let mut ancestors = Vec::new();
        let start_canon =
            std::fs::canonicalize(start_dir).unwrap_or_else(|_| start_dir.to_path_buf());
        let mut current = start_canon.clone();
        let mut seen: HashSet<PathBuf> = HashSet::new();
        seen.insert(current.clone());

        for depth in 1..=16usize {
            let Ok(super_out) =
                Self::git_string_in(&current, &["rev-parse", "--show-superproject-working-tree"])
            else {
                break;
            };
            let super_trimmed = super_out.trim();
            if super_trimmed.is_empty() {
                break;
            }
            let super_path = PathBuf::from(super_trimmed);
            let super_canon = std::fs::canonicalize(&super_path).unwrap_or(super_path);
            if !seen.insert(super_canon.clone()) {
                break;
            }

            let name = super_canon
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("superproject")
                .to_owned();
            let relative_path = Self::path_relative_posix(&super_canon, &start_canon)
                .unwrap_or_else(|| start_canon.display().to_string());
            let immediate_child_rel = Self::path_relative_posix(&super_canon, &current);

            let head = Self::git_string_in(&super_canon, &["rev-parse", "--verify", "HEAD"])
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let branch = Self::git_string_in(&super_canon, &["symbolic-ref", "--short", "HEAD"])
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let recorded_oid = immediate_child_rel.and_then(|rel| {
                let out =
                    Self::git_string_in(&super_canon, &["ls-tree", "HEAD", "--", &rel]).ok()?;
                for line in out.lines() {
                    let (meta, _) = line.split_once('\t')?;
                    let mut parts = meta.split_whitespace();
                    let mode = parts.next().unwrap_or("");
                    let kind = parts.next().unwrap_or("");
                    let oid = parts.next().unwrap_or("");
                    if (mode == "160000" || kind == "commit") && !oid.is_empty() {
                        return Some(oid.to_owned());
                    }
                }
                None
            });
            let remote_url = Self::remote_origin_url_in(&super_canon);

            ancestors.push(SubmoduleAncestorInfoDto {
                name,
                repo_path: super_canon.display().to_string(),
                relative_path,
                branch,
                head,
                recorded_oid,
                remote_url,
                depth,
            });

            current = super_canon;
        }
        ancestors
    }

    fn collect_submodules_recursive(
        root_dir: &Path,
        parent_dir: &Path,
        parent_full_path: Option<&str>,
        depth: usize,
        visited_dirs: &mut HashSet<PathBuf>,
        out: &mut Vec<GitSubmoduleInfoDto>,
    ) -> usize {
        if depth > 10 {
            return 0;
        }
        let raw_gitmodules = Self::read_gitmodules_in(parent_dir);
        let parsed = raw_gitmodules
            .as_deref()
            .map(Self::parse_gitmodules_entries)
            .unwrap_or_default();
        let head_gitlinks = Self::read_head_gitlinks_in(parent_dir);
        let parent_remote_url = Self::remote_origin_url_in(parent_dir);

        let mut by_path: HashMap<String, GitmoduleParsedEntry> = HashMap::new();
        for entry in parsed {
            let key = if entry.path.is_empty() {
                entry.name.clone()
            } else {
                entry.path.clone()
            };
            by_path.insert(key, entry);
        }

        let mut all_keys: BTreeSet<String> = BTreeSet::new();
        all_keys.extend(by_path.keys().cloned());
        all_keys.extend(head_gitlinks.keys().cloned());

        let mut direct_count = 0usize;
        for key in all_keys {
            let entry = by_path.get(&key);
            let in_gitmodules = entry.is_some();
            let name = entry.map(|e| e.name.clone()).unwrap_or_else(|| key.clone());
            let rel_path = entry
                .filter(|e| !e.path.is_empty())
                .map(|e| e.path.clone())
                .unwrap_or_else(|| key.clone());
            let full_path = match parent_full_path {
                Some(p) => format!("{p}/{rel_path}"),
                None => rel_path.clone(),
            };
            let url = entry.map(|e| e.url.clone()).unwrap_or_default();
            let resolved_url = if url.is_empty() {
                None
            } else {
                let r = Self::resolve_submodule_url_str(&url, parent_remote_url.as_deref());
                if r != url {
                    Some(r)
                } else {
                    None
                }
            };
            let recorded_oid = head_gitlinks.get(&rel_path).cloned();

            let cfg_key = format!("submodule.{name}.url");
            let configured = Self::git_string_in(parent_dir, &["config", "--get", &cfg_key])
                .ok()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);

            let sub_dir = parent_dir.join(&rel_path);
            let dot_git = sub_dir.join(".git");
            let initialized = dot_git.exists()
                && Self::git_string_in(&sub_dir, &["rev-parse", "--git-dir"]).is_ok();

            let mut checked_out_oid = None;
            let mut checked_out_branch = None;
            let mut checked_out_message = None;
            let mut dirty = false;
            let mut gitdir = None;
            let mut sub_canon_opt = None;

            if initialized {
                let sub_canon =
                    std::fs::canonicalize(&sub_dir).unwrap_or_else(|_| sub_dir.clone());
                sub_canon_opt = Some(sub_canon.clone());
                checked_out_oid =
                    Self::git_string_in(&sub_canon, &["rev-parse", "--verify", "HEAD"])
                        .ok()
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty());
                checked_out_branch =
                    Self::git_string_in(&sub_canon, &["symbolic-ref", "--short", "HEAD"])
                        .ok()
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty());
                checked_out_message = Self::git_string_in(&sub_canon, &["log", "-1", "--format=%s"])
                    .ok()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                dirty = Self::git_string_in(&sub_canon, &["status", "--porcelain"])
                    .ok()
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false);
                if let Ok(gd) = Self::git_string_in(&sub_canon, &["rev-parse", "--git-dir"]) {
                    let gd_trimmed = gd.trim();
                    let gd_path = PathBuf::from(gd_trimmed);
                    let gd_abs = if gd_path.is_absolute() {
                        gd_path
                    } else {
                        sub_canon.join(gd_path)
                    };
                    let gd_canon = std::fs::canonicalize(&gd_abs).unwrap_or(gd_abs);
                    gitdir = Self::path_relative_posix(root_dir, &gd_canon)
                        .or_else(|| Some(gd_trimmed.to_owned()));
                }
            }

            let status = if !in_gitmodules && recorded_oid.is_some() {
                "untracked-gitlink"
            } else if recorded_oid.is_none() {
                "missing-gitlink"
            } else if !initialized {
                "uninitialized"
            } else if dirty {
                "dirty"
            } else if checked_out_oid.is_some() && checked_out_oid != recorded_oid {
                "modified"
            } else {
                "clean"
            }
            .to_owned();

            let out_idx = out.len();
            out.push(GitSubmoduleInfoDto {
                name,
                path: rel_path,
                full_path: full_path.clone(),
                parent_path: parent_full_path.map(ToOwned::to_owned),
                depth,
                repo_path: sub_canon_opt.as_ref().map(|p| p.display().to_string()),
                url,
                resolved_url,
                branch: entry.and_then(|e| e.branch.clone()),
                update: entry.and_then(|e| e.update.clone()),
                shallow: entry.and_then(|e| e.shallow),
                ignore: entry.and_then(|e| e.ignore.clone()),
                recorded_oid,
                checked_out_oid,
                checked_out_branch,
                checked_out_message,
                configured,
                initialized,
                dirty,
                gitdir,
                nested_count: None,
                status,
            });
            direct_count += 1;

            if let Some(sub_canon) = sub_canon_opt {
                if visited_dirs.insert(sub_canon.clone()) {
                    let child_count = Self::collect_submodules_recursive(
                        root_dir,
                        &sub_canon,
                        Some(&full_path),
                        depth + 1,
                        visited_dirs,
                        out,
                    );
                    if child_count > 0 {
                        out[out_idx].nested_count = Some(child_count);
                    }
                }
            }
        }
        direct_count
    }

    fn match_submodule<'a>(
        submodules: &'a [GitSubmoduleInfoDto],
        name_or_path: &str,
    ) -> Option<&'a GitSubmoduleInfoDto> {
        let norm = Self::normalize_submodule_path(name_or_path);
        submodules
            .iter()
            .find(|s| s.full_path == norm)
            .or_else(|| {
                submodules
                    .iter()
                    .find(|s| s.path == norm || s.name == name_or_path || s.name == norm)
            })
    }

    fn parent_dir_for(&self, parent_path: Option<&str>) -> Result<PathBuf, String> {
        let root = self.toplevel();
        match parent_path.filter(|p| !p.trim().is_empty()) {
            None => Ok(root),
            Some(p) => {
                let norm = Self::validate_submodule_path(p)?;
                let dir = root.join(norm);
                if !dir.join(".git").exists() {
                    return Err(format!("Parent submodule \"{p}\" is not initialized."));
                }
                Ok(dir)
            }
        }
    }

    pub fn list_submodules(&self) -> Result<GitSubmodulesSnapshotDto, String> {
        let root = self.toplevel();
        let has_gitmodules = Self::read_gitmodules_in(&root).is_some();
        let parent_remote_url = Self::remote_origin_url_in(&root);
        let ancestors = Self::discover_ancestors(&root);

        let mut submodules = Vec::new();
        let mut visited = HashSet::new();
        visited.insert(std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone()));
        Self::collect_submodules_recursive(&root, &root, None, 0, &mut visited, &mut submodules);

        Ok(GitSubmodulesSnapshotDto {
            has_gitmodules,
            parent_remote_url,
            ancestors,
            submodules,
        })
    }

    pub fn submodule_log(
        &self,
        name_or_path: &str,
        limit: usize,
    ) -> Result<SubmoduleLogSnapshotDto, String> {
        let snap = self.list_submodules()?;
        let target = Self::match_submodule(&snap.submodules, name_or_path)
            .ok_or_else(|| format!("Submodule \"{name_or_path}\" not found."))?;
        let Some(ref repo_path) = target.repo_path else {
            return Ok(SubmoduleLogSnapshotDto {
                name: target.name.clone(),
                path: target.full_path.clone(),
                head: None,
                branch: None,
                commits: Vec::new(),
            });
        };
        let sub_dir = PathBuf::from(repo_path);
        let max_n = limit.max(1).to_string();
        let fmt = "%H%x1f%P%x1f%an%x1f%at%x1f%B%x1e";
        let out = Self::git_string_in(
            &sub_dir,
            &["log", "-n", &max_n, &format!("--format={fmt}")],
        )
        .unwrap_or_default();
        let mut commits = Vec::new();
        for rec in out.split('\x1e') {
            let trimmed = rec.trim();
            if trimmed.is_empty() {
                continue;
            }
            let parts: Vec<&str> = trimmed.split('\x1f').collect();
            if parts.len() < 5 {
                continue;
            }
            let oid = parts[0].trim().to_owned();
            let parents: Vec<String> = parts[1]
                .split_whitespace()
                .map(ToOwned::to_owned)
                .collect();
            let author = parts[2].trim().to_owned();
            let time = parts[3].trim().parse::<i64>().unwrap_or(0);
            let message = parts[4].trim().to_owned();
            commits.push(CommitDto {
                oid,
                message,
                parents,
                author,
                time,
                mcs: None,
            });
        }
        Ok(SubmoduleLogSnapshotDto {
            name: target.name.clone(),
            path: target.full_path.clone(),
            head: target.checked_out_oid.clone(),
            branch: target.checked_out_branch.clone(),
            commits,
        })
    }

    pub fn add_submodule(&self, input: &Value) -> Result<GitSubmodulesSnapshotDto, String> {
        let url = input
            .get("url")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Submodule URL is required.".to_owned())?;
        let raw_path = input
            .get("path")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| Self::derive_submodule_path_from_url(url));
        let path = Self::validate_submodule_path(&raw_path)?;
        let name = match input
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(n) => Self::validate_submodule_name(n)?,
            None => Self::validate_submodule_name(&path)?,
        };
        let branch = input
            .get("branch")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let shallow = input
            .get("shallow")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let clone_now = input.get("clone").and_then(|v| v.as_bool()).unwrap_or(true);
        let parent_path = input.get("parentPath").and_then(|v| v.as_str());
        let parent_dir = self.parent_dir_for(parent_path)?;

        if clone_now {
            let mut args: Vec<String> = vec!["submodule".to_owned(), "add".to_owned()];
            if let Some(b) = branch {
                args.push("-b".to_owned());
                args.push(b.to_owned());
            }
            if shallow {
                args.push("--depth".to_owned());
                args.push("1".to_owned());
            }
            if name != path {
                args.push("--name".to_owned());
                args.push(name.clone());
            }
            args.push("--".to_owned());
            args.push(url.to_owned());
            args.push(path.clone());
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            Self::git_in(&parent_dir, &arg_refs)?;
        } else {
            let gm_path = parent_dir.join(".gitmodules");
            let gm_str = gm_path.to_string_lossy().into_owned();
            let path_key = format!("submodule.{name}.path");
            let url_key = format!("submodule.{name}.url");
            Self::git_in(&parent_dir, &["config", "-f", &gm_str, &path_key, &path])?;
            Self::git_in(&parent_dir, &["config", "-f", &gm_str, &url_key, url])?;
            if let Some(b) = branch {
                let key = format!("submodule.{name}.branch");
                Self::git_in(&parent_dir, &["config", "-f", &gm_str, &key, b])?;
            }
            if shallow {
                let key = format!("submodule.{name}.shallow");
                Self::git_in(&parent_dir, &["config", "-f", &gm_str, &key, "true"])?;
            }
            let parent_remote = Self::remote_origin_url_in(&parent_dir);
            let resolved = Self::resolve_submodule_url_str(url, parent_remote.as_deref());
            Self::git_in(&parent_dir, &["config", "--local", &url_key, &resolved])?;
            let active_key = format!("submodule.{name}.active");
            Self::git_in(&parent_dir, &["config", "--local", &active_key, "true"])?;
        }

        self.list_submodules()
    }

    pub fn init_submodule(
        &self,
        name_or_path: Option<&str>,
        recursive: bool,
    ) -> Result<GitSubmodulesSnapshotDto, String> {
        let root = self.toplevel();
        if let Some(target_arg) = name_or_path {
            let snap = self.list_submodules()?;
            let target = Self::match_submodule(&snap.submodules, target_arg)
                .ok_or_else(|| format!("Submodule \"{target_arg}\" not found."))?;
            let parent_dir = self.parent_dir_for(target.parent_path.as_deref())?;
            Self::git_in(&parent_dir, &["submodule", "init", "--", &target.path])?;
            if recursive && target.initialized {
                if let Some(ref sub_repo) = target.repo_path {
                    let _ = Self::git_in(Path::new(sub_repo), &["submodule", "init"]);
                }
            }
        } else {
            Self::git_in(&root, &["submodule", "init"])?;
            if recursive {
                let snap = self.list_submodules()?;
                for sm in &snap.submodules {
                    if sm.initialized {
                        if let Some(ref sub_repo) = sm.repo_path {
                            let _ = Self::git_in(Path::new(sub_repo), &["submodule", "init"]);
                        }
                    }
                }
            }
        }
        self.list_submodules()
    }

    pub fn sync_submodule(
        &self,
        name_or_path: Option<&str>,
        recursive: bool,
    ) -> Result<GitSubmodulesSnapshotDto, String> {
        let root = self.toplevel();
        if let Some(target_arg) = name_or_path {
            let snap = self.list_submodules()?;
            let target = Self::match_submodule(&snap.submodules, target_arg)
                .ok_or_else(|| format!("Submodule \"{target_arg}\" not found."))?;
            let parent_dir = self.parent_dir_for(target.parent_path.as_deref())?;
            let mut args = vec!["submodule", "sync"];
            if recursive {
                args.push("--recursive");
            }
            args.push("--");
            args.push(&target.path);
            Self::git_in(&parent_dir, &args)?;
        } else {
            let mut args = vec!["submodule", "sync"];
            if recursive {
                args.push("--recursive");
            }
            Self::git_in(&root, &args)?;
        }
        self.list_submodules()
    }

    pub fn update_submodule(&self, input: &Value) -> Result<GitSubmodulesSnapshotDto, String> {
        let root = self.toplevel();
        let name_or_path = input
            .get("nameOrPath")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let init = input.get("init").and_then(|v| v.as_bool()).unwrap_or(true);
        let remote = input
            .get("remote")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let recursive = input
            .get("recursive")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let depth = input.get("depth").and_then(|v| v.as_u64());

        let mut args: Vec<String> = vec!["submodule".to_owned(), "update".to_owned()];
        if init {
            args.push("--init".to_owned());
        }
        if remote {
            args.push("--remote".to_owned());
        }
        if recursive {
            args.push("--recursive".to_owned());
        }
        if let Some(d) = depth {
            args.push("--depth".to_owned());
            args.push(d.max(1).to_string());
        }

        if let Some(target_arg) = name_or_path {
            let snap = self.list_submodules()?;
            let target = Self::match_submodule(&snap.submodules, target_arg)
                .ok_or_else(|| format!("Submodule \"{target_arg}\" not found."))?;
            let parent_dir = self.parent_dir_for(target.parent_path.as_deref())?;
            args.push("--".to_owned());
            args.push(target.path.clone());
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            Self::git_in(&parent_dir, &arg_refs)?;
        } else {
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            Self::git_in(&root, &arg_refs)?;
        }
        self.list_submodules()
    }

    pub fn edit_submodule(&self, input: &Value) -> Result<GitSubmodulesSnapshotDto, String> {
        let raw_name = input
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Submodule name is required.".to_owned())?;
        let name = Self::validate_submodule_name(raw_name)?;
        let url = input
            .get("url")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Submodule URL is required.".to_owned())?;

        let full_path = input.get("fullPath").and_then(|v| v.as_str());
        let parent_path_opt = input
            .get("parentPath")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned)
            .or_else(|| {
                full_path.and_then(|fp| {
                    self.list_submodules().ok().and_then(|snap| {
                        Self::match_submodule(&snap.submodules, fp)
                            .and_then(|sm| sm.parent_path.clone())
                    })
                })
            });
        let parent_dir = self.parent_dir_for(parent_path_opt.as_deref())?;
        let gm_path = parent_dir.join(".gitmodules");
        let gm_str = gm_path.to_string_lossy().into_owned();

        let url_key = format!("submodule.{name}.url");
        Self::git_in(&parent_dir, &["config", "-f", &gm_str, &url_key, url])?;

        for (field, key_suffix) in [
            ("branch", "branch"),
            ("update", "update"),
            ("ignore", "ignore"),
        ] {
            let key = format!("submodule.{name}.{key_suffix}");
            match input
                .get(field)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(val) => {
                    Self::git_in(&parent_dir, &["config", "-f", &gm_str, &key, val])?;
                }
                None => {
                    let _ = Self::git_in(&parent_dir, &["config", "-f", &gm_str, "--unset", &key]);
                }
            }
        }
        let shallow_key = format!("submodule.{name}.shallow");
        if let Some(sh) = input.get("shallow").and_then(|v| v.as_bool()) {
            Self::git_in(
                &parent_dir,
                &[
                    "config",
                    "-f",
                    &gm_str,
                    &shallow_key,
                    if sh { "true" } else { "false" },
                ],
            )?;
        }

        let sync_cfg = input
            .get("syncConfig")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if sync_cfg {
            let target = full_path.unwrap_or(&name);
            let _ = self.sync_submodule(Some(target), false);
        }
        self.list_submodules()
    }

    pub fn remove_submodule(
        &self,
        name_or_path: &str,
        remove_files: bool,
    ) -> Result<GitSubmodulesSnapshotDto, String> {
        let snap = self.list_submodules()?;
        let target = Self::match_submodule(&snap.submodules, name_or_path)
            .ok_or_else(|| format!("Submodule \"{name_or_path}\" not found."))?;
        let parent_dir = self.parent_dir_for(target.parent_path.as_deref())?;

        let _ = Self::git_in(
            &parent_dir,
            &["submodule", "deinit", "-f", "--", &target.path],
        );

        let gm_path = parent_dir.join(".gitmodules");
        if gm_path.is_file() {
            let gm_str = gm_path.to_string_lossy().into_owned();
            let section = format!("submodule.{}", target.name);
            let _ = Self::git_in(
                &parent_dir,
                &["config", "-f", &gm_str, "--remove-section", &section],
            );
            if let Ok(content) = std::fs::read_to_string(&gm_path) {
                if content.trim().is_empty() {
                    let _ = std::fs::remove_file(&gm_path);
                }
            }
        }

        let cfg_section = format!("submodule.{}", target.name);
        let _ = Self::git_in(
            &parent_dir,
            &["config", "--local", "--remove-section", &cfg_section],
        );

        if remove_files {
            let sub_work = parent_dir.join(&target.path);
            if sub_work.exists() {
                let _ = std::fs::remove_dir_all(&sub_work);
            }
            if let Ok(parent_gd) = Self::git_string_in(&parent_dir, &["rev-parse", "--git-dir"]) {
                let gd_path = PathBuf::from(parent_gd.trim());
                let gd_abs = if gd_path.is_absolute() {
                    gd_path
                } else {
                    parent_dir.join(gd_path)
                };
                let mod_dir = gd_abs.join("modules").join(&target.name);
                if mod_dir.exists() {
                    let _ = std::fs::remove_dir_all(&mod_dir);
                }
            }
        }

        self.list_submodules()
    }

    pub fn switch_repo(&self, target_path: &str) -> Result<SnapshotDto, String> {
        let trimmed = target_path.trim();
        if trimmed.is_empty() {
            return Err("Target repository path is required.".to_owned());
        }
        let requested = std::fs::canonicalize(Path::new(trimmed))
            .map_err(|e| format!("Invalid repository path \"{trimmed}\": {e}"))?;

        let mut allowed: HashSet<PathBuf> = HashSet::new();
        allowed.insert(self.initial_toplevel.clone());
        let active = self.toplevel();
        allowed.insert(active.clone());
        for anc in Self::discover_ancestors(&active)
            .into_iter()
            .chain(Self::discover_ancestors(&self.initial_toplevel))
        {
            if let Ok(c) = std::fs::canonicalize(Path::new(&anc.repo_path)) {
                allowed.insert(c);
            }
        }
        if let Ok(snap) = self.list_submodules() {
            for sm in snap.submodules {
                if let Some(rp) = sm.repo_path {
                    if let Ok(c) = std::fs::canonicalize(Path::new(&rp)) {
                        allowed.insert(c);
                    }
                }
            }
        }

        if !allowed.contains(&requested) {
            return Err(format!(
                "Cannot switch to \"{trimmed}\": repository is not a known ancestor superproject or initialized submodule."
            ));
        }

        *self.active_toplevel.lock().unwrap() = requested;
        self.snapshot(None)
    }

    pub fn snapshot(&self, limit_override: Option<usize>) -> Result<SnapshotDto, String> {
        let limit = {
            let mut guard = self.commit_limit.lock().unwrap();
            if let Some(n) = limit_override {
                *guard = n.max(1);
            }
            *guard
        };

        let head = self
            .git_string(&["rev-parse", "--verify", "HEAD"])
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();

        let branch = self
            .git_string(&["symbolic-ref", "--short", "HEAD"])
            .map(|s| s.trim().to_owned())
            .unwrap_or_else(|_| {
                if head.is_empty() {
                    "main".to_owned()
                } else {
                    "HEAD".to_owned()
                }
            });

        let branches = self.list_refs("refs/heads")?;
        let tags = self.list_refs("refs/tags")?;

        let (mut commits, has_more_commits) = self.read_commits_all(limit)?;
        let mcs_map = self.load_mcs_metadata_map();
        if !mcs_map.is_empty() {
            for c in &mut commits {
                if let Some(meta) = mcs_map.get(&c.oid) {
                    c.mcs = Some(meta.clone());
                }
            }
        }

        let status = self.read_status()?;
        let files = self.list_working_files()?;

        Ok(SnapshotDto {
            id: "repo".to_owned(),
            name: self.repo_name(),
            backend: "server".to_owned(),
            permission_mode: "readwrite".to_owned(),
            remote: self.remote_info(),
            repo_path: Some(self.toplevel().display().to_string()),
            lab: false,
            head,
            branch,
            branches,
            tags,
            commits,
            has_more_commits,
            status,
            files,
        })
    }

    fn list_refs(&self, prefix: &str) -> Result<Vec<RefEntry>, String> {
        let out = self.git_string(&[
            "for-each-ref",
            "--format=%(refname:short)%00%(objectname)",
            prefix,
        ])?;
        let mut refs = Vec::new();
        for line in out.lines() {
            if let Some((name, oid)) = line.split_once('\0') {
                if !name.is_empty() && !oid.is_empty() {
                    refs.push(RefEntry {
                        name: name.to_owned(),
                        oid: oid.to_owned(),
                    });
                }
            }
        }
        Ok(refs)
    }

    fn read_commits_all(&self, limit: usize) -> Result<(Vec<CommitDto>, bool), String> {
        let max_count = format!("-n{}", limit + 1);
        let out = match self.git_string(&[
            "log",
            "--exclude=refs/notes/*",
            "--all",
            "--topo-order",
            &max_count,
            "--format=%H%x1f%P%x1f%an%x1f%at%x1f%B%x1e",
        ]) {
            Ok(s) => s,
            Err(_) => return Ok((Vec::new(), false)),
        };
        let mut commits = parse_git_log_records(&out);
        let has_more = commits.len() > limit;
        if has_more {
            commits.truncate(limit);
        }
        Ok((commits, has_more))
    }

    fn load_mcs_metadata_map(&self) -> HashMap<String, McsMetadata> {
        let Ok(list_out) = self.git_string(&["notes", "--ref=refs/notes/mcs", "list"]) else {
            return HashMap::new();
        };
        let mut pairs: Vec<(String, String)> = Vec::new();
        for line in list_out.lines() {
            let mut parts = line.split_whitespace();
            if let (Some(note_blob), Some(commit_oid)) = (parts.next(), parts.next()) {
                pairs.push((note_blob.to_owned(), commit_oid.to_owned()));
            }
        }
        if pairs.is_empty() {
            return HashMap::new();
        }
        let mut stdin_buf = String::new();
        for (blob, _) in &pairs {
            stdin_buf.push_str(blob);
            stdin_buf.push('\n');
        }
        let Ok(batch) = self.git_with_stdin(&["cat-file", "--batch"], stdin_buf.as_bytes()) else {
            return HashMap::new();
        };
        let blobs = parse_cat_file_batch(&batch);
        let mut map = HashMap::new();
        for ((_, commit_oid), maybe_bytes) in pairs.into_iter().zip(blobs) {
            if let Some(bytes) = maybe_bytes {
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    if let Some(meta) = parse_mcs_header(text) {
                        map.insert(commit_oid, meta);
                    }
                }
            }
        }
        map
    }

    fn read_status(&self) -> Result<Vec<StatusEntry>, String> {
        let out = self.git(&["status", "--porcelain=v1", "-z", "-uall"])?;
        Ok(parse_porcelain_status_z(&out))
    }

    fn list_working_files(&self) -> Result<Vec<String>, String> {
        let out = self.git(&[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])?;
        let mut set = BTreeSet::new();
        for raw in out.split(|&b| b == 0) {
            if raw.is_empty() {
                continue;
            }
            if let Ok(path) = std::str::from_utf8(raw) {
                if self.toplevel().join(path).is_file() {
                    set.insert(path.to_owned());
                }
            }
        }
        Ok(set.into_iter().collect())
    }

    pub fn detail(&self, rev: &str, compare: Option<&str>) -> Result<DetailDto, String> {
        let oid = self.resolve_oid(rev)?;

        let prev_oid = if let Some(cmp) = compare {
            Some(self.resolve_oid(cmp)?)
        } else {
            self.resolve_oid(&format!("{oid}^")).ok()
        };

        let files_raw = self.git(&["ls-tree", "-r", "--name-only", "-z", &oid])?;
        let mut files: Vec<String> = files_raw
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .filter_map(|s| std::str::from_utf8(s).ok().map(ToOwned::to_owned))
            .collect();
        files.sort();

        let diff_raw = if let Some(ref prev) = prev_oid {
            self.git(&[
                "diff-tree",
                "--no-commit-id",
                "-r",
                "--name-status",
                "-z",
                prev,
                &oid,
            ])?
        } else {
            self.git(&[
                "diff-tree",
                "--root",
                "--no-commit-id",
                "-r",
                "--name-status",
                "-z",
                &oid,
            ])?
        };

        let changed_paths = parse_diff_tree_name_status_z(&diff_raw);
        let mut changed = Vec::with_capacity(changed_paths.len());
        for path in changed_paths {
            let before = match prev_oid.as_deref() {
                Some(prev) => self.read_blob_display(prev, &path),
                None => String::new(),
            };
            let after = self.read_blob_display(&oid, &path);
            changed.push(ChangedFileDto {
                path,
                before,
                after,
            });
        }

        let mut refs = Vec::new();
        if let Ok(head_oid) = self.resolve_oid("HEAD") {
            if head_oid == oid {
                refs.push("HEAD".to_owned());
            }
        }
        if let Ok(branches) = self.list_refs("refs/heads") {
            for b in branches {
                if b.oid == oid {
                    refs.push(b.name);
                }
            }
        }
        if let Ok(tags) = self.list_refs("refs/tags") {
            for t in tags {
                if t.oid == oid {
                    refs.push(format!("tag: {}", t.name));
                }
            }
        }

        let notes = self.read_notes_for_commit(&oid);

        Ok(DetailDto {
            files,
            changed,
            refs,
            notes,
        })
    }

    fn read_blob_display(&self, rev: &str, path: &str) -> String {
        let spec = format!("{rev}:{path}");
        match self.git(&["cat-file", "-p", &spec]) {
            Ok(bytes) => decode_text_or_binary_placeholder(&bytes),
            Err(_) => String::new(),
        }
    }

    fn read_notes_for_commit(&self, oid: &str) -> Vec<WireCommitNote> {
        let Ok(refs_out) = self.git_string(&["for-each-ref", "--format=%(refname)", "refs/notes"])
        else {
            return Vec::new();
        };
        let mut notes = Vec::new();
        for note_ref in refs_out.lines().map(str::trim).filter(|s| !s.is_empty()) {
            if let Ok(text) = self.git_string(&["notes", "--ref", note_ref, "show", oid]) {
                let short_ref = note_ref.strip_prefix("refs/notes/").unwrap_or(note_ref);
                notes.push(WireCommitNote {
                    ref_name: short_ref.to_owned(),
                    text: text.trim_end_matches('\n').to_owned(),
                });
            }
        }
        notes
    }

    pub fn file(&self, path: &str, rev: Option<&str>) -> Result<String, String> {
        safe_path(path)?;
        if let Some(r) = rev {
            let oid = self.resolve_oid(r)?;
            let spec = format!("{oid}:{path}");
            match self.git(&["cat-file", "-p", &spec]) {
                Ok(bytes) => decode_strict_utf8(&bytes),
                Err(_) => Ok(String::new()),
            }
        } else {
            let full = self.toplevel().join(path);
            match std::fs::read(&full) {
                Ok(bytes) => decode_strict_utf8(&bytes),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
                Err(e) => Err(format!("Failed to read {path}: {e}")),
            }
        }
    }

    pub fn file_at_commit(&self, path: &str, rev: &str) -> Result<(bool, String), String> {
        safe_path(path)?;
        let oid = self.resolve_oid(rev)?;
        let spec = format!("{oid}:{path}");
        match self.git(&["cat-file", "-p", &spec]) {
            Ok(bytes) => Ok((true, decode_text_or_binary_placeholder(&bytes))),
            Err(_) => Ok((false, String::new())),
        }
    }

    pub fn blame(
        &self,
        path: &str,
        rev: Option<&str>,
        working_content: Option<&str>,
    ) -> Result<Vec<BlameLineDto>, String> {
        safe_path(path)?;
        let target_rev = rev.unwrap_or("HEAD");
        let target_oid = self.resolve_oid(target_rev).ok();

        if let Some(content) = working_content {
            if content.is_empty() {
                return Ok(Vec::new());
            }
            if let Some(ref oid) = target_oid {
                if let Ok(out) = self.git_with_stdin(
                    &["blame", "--porcelain", "--contents", "-", oid, "--", path],
                    content.as_bytes(),
                ) {
                    let parsed = parse_blame_porcelain(&String::from_utf8_lossy(&out));
                    if !parsed.is_empty() {
                        return Ok(parsed);
                    }
                }
            }
            // Fallback for untracked / unborn file: every line is uncommitted
            let line_count = split_blame_line_count(content);
            return Ok((1..=line_count)
                .map(|line| BlameLineDto {
                    line,
                    oid: String::new(),
                    author: "Not Committed Yet".to_owned(),
                    time: 0,
                    message: "Uncommitted local change".to_owned(),
                    uncommitted: Some(true),
                })
                .collect());
        }

        let Some(oid) = target_oid else {
            return Ok(Vec::new());
        };
        match self.git_string(&["blame", "--porcelain", &oid, "--", path]) {
            Ok(out) => Ok(parse_blame_porcelain(&out)),
            Err(_) => Ok(Vec::new()),
        }
    }

    pub fn filter_commits_by_path(
        &self,
        prefix: &str,
        oids: Option<&[String]>,
    ) -> Result<Vec<String>, String> {
        let trimmed = prefix.trim().trim_start_matches('/').trim_end_matches('/');
        if trimmed.is_empty() {
            return Ok(oids.map(|s| s.to_vec()).unwrap_or_default());
        }
        let out = self
            .git_string(&["rev-list", "--exclude=refs/notes/*", "--all", "--", trimmed])
            .unwrap_or_default();
        let matched: HashSet<&str> = out
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if let Some(filter_list) = oids {
            Ok(filter_list
                .iter()
                .filter(|oid| matched.contains(oid.as_str()))
                .cloned()
                .collect())
        } else {
            Ok(out
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect())
        }
    }

    pub fn compare_branches(
        &self,
        base_branch: &str,
        compare_branch: &str,
    ) -> Result<BranchComparisonDto, String> {
        let base_oid = self.resolve_oid(base_branch)?;
        let compare_oid = self.resolve_oid(compare_branch)?;
        let merge_base = self
            .git_string(&["merge-base", &base_oid, &compare_oid])
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        let ahead_range = format!("{base_oid}..{compare_oid}");
        let behind_range = format!("{compare_oid}..{base_oid}");

        let ahead_oids: Vec<String> = self
            .git_string(&["rev-list", &ahead_range])
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();

        let behind_oids: Vec<String> = self
            .git_string(&["rev-list", &behind_range])
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();

        let limit = *self.commit_limit.lock().unwrap();
        let max_count = format!("-n{limit}");

        let log_out = if let Some(ref mb) = merge_base {
            let mut args = vec![
                "log",
                "--topo-order",
                &max_count,
                "--format=%H%x1f%P%x1f%an%x1f%at%x1f%B%x1e",
            ];
            let sym = format!("{base_oid}...{compare_oid}");
            args.push(&sym);
            let mut commits = parse_git_log_records(&self.git_string(&args).unwrap_or_default());
            if !commits.iter().any(|c| c.oid == *mb) {
                if let Ok(mb_out) = self.git_string(&[
                    "log",
                    "-n1",
                    "--format=%H%x1f%P%x1f%an%x1f%at%x1f%B%x1e",
                    mb,
                ]) {
                    commits.extend(parse_git_log_records(&mb_out));
                }
            }
            commits
        } else {
            let out = self
                .git_string(&[
                    "log",
                    "--topo-order",
                    &max_count,
                    "--format=%H%x1f%P%x1f%an%x1f%at%x1f%B%x1e",
                    &base_oid,
                    &compare_oid,
                ])
                .unwrap_or_default();
            parse_git_log_records(&out)
        };

        let mcs_map = self.load_mcs_metadata_map();
        let mut commits = log_out;
        if !mcs_map.is_empty() {
            for c in &mut commits {
                if let Some(meta) = mcs_map.get(&c.oid) {
                    c.mcs = Some(meta.clone());
                }
            }
        }

        Ok(BranchComparisonDto {
            base: base_branch.to_owned(),
            compare: compare_branch.to_owned(),
            base_oid,
            compare_oid,
            merge_base,
            ahead_oids,
            behind_oids,
            commits,
        })
    }

    pub fn save(&self, path: &str, text: &str) -> Result<SnapshotDto, String> {
        safe_path(path)?;
        if text.len() > MAX_EDITABLE_FILE_BYTES {
            return Err("Text files are limited to 1 MiB.".to_owned());
        }
        let full = self.toplevel().join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create parent directories: {e}"))?;
        }
        std::fs::write(&full, text.as_bytes())
            .map_err(|e| format!("Failed to write {path}: {e}"))?;
        self.snapshot(None)
    }

    pub fn remove(&self, path: &str) -> Result<SnapshotDto, String> {
        safe_path(path)?;
        let full = self.toplevel().join(path);
        std::fs::remove_file(&full).map_err(|e| format!("Failed to remove {path}: {e}"))?;
        self.snapshot(None)
    }

    pub fn stage(&self, path: &str) -> Result<SnapshotDto, String> {
        if path == "." {
            self.git(&["add", "-A"])?;
        } else {
            safe_path(path)?;
            self.git(&["add", "--", path])?;
        }
        self.snapshot(None)
    }

    pub fn commit(&self, message: &str) -> Result<SnapshotDto, String> {
        let trimmed = message.trim();
        if trimmed.is_empty() {
            return Err("Commit message is required.".to_owned());
        }
        self.git(&["commit", "-m", trimmed])?;
        self.snapshot(None)
    }

    pub fn branch(&self, name: &str) -> Result<SnapshotDto, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("Use a valid Git branch name.".to_owned());
        }
        self.git(&["branch", trimmed])?;
        self.snapshot(None)
    }

    pub fn checkout(&self, rev: &str) -> Result<SnapshotDto, String> {
        let trimmed = rev.trim();
        if trimmed.is_empty() {
            return Err("Branch or commit ref is required.".to_owned());
        }
        self.git(&["checkout", trimmed])?;
        self.snapshot(None)
    }

    pub fn tag(&self, name: &str) -> Result<SnapshotDto, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("Tag name is required.".to_owned());
        }
        self.git(&["tag", trimmed])?;
        self.snapshot(None)
    }

    pub fn merge(&self, target: &str, kind: &str) -> Result<SnapshotDto, String> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return Err("Target ref is required.".to_owned());
        }
        if kind == "cherry-pick" {
            self.git(&["cherry-pick", trimmed])?;
        } else {
            self.git(&["merge", "--no-edit", trimmed])?;
        }
        self.snapshot(None)
    }

    pub fn fetch_remote(&self, remote: Option<&str>) -> Result<SnapshotDto, String> {
        let target = remote.unwrap_or("origin");
        self.git(&["fetch", target])?;
        self.snapshot(None)
    }

    fn resolve_tool_command(&self, bin_name: &str, git_subcommand: &str) -> Command {
        let toplevel = self.toplevel();
        if let Some(explicit) = self.tool_bins.get(bin_name) {
            if explicit.is_file() {
                let mut cmd = Command::new(explicit);
                cmd.arg("-C").arg(&toplevel);
                return cmd;
            }
        }
        let exe_filename = format!("{bin_name}{}", std::env::consts::EXE_SUFFIX);
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let direct = dir.join(&exe_filename);
                if direct.is_file() {
                    let mut cmd = Command::new(direct);
                    cmd.arg("-C").arg(&toplevel);
                    return cmd;
                }
                if let Some(parent_dir) = dir.parent() {
                    let parent_candidate = parent_dir.join(&exe_filename);
                    if parent_candidate.is_file() {
                        let mut cmd = Command::new(parent_candidate);
                        cmd.arg("-C").arg(&toplevel);
                        return cmd;
                    }
                }
            }
        }
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(&toplevel).arg(git_subcommand);
        cmd
    }

    fn run_captured(cmd: &mut Command, label: &str) -> Result<String, String> {
        let out = cmd
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("failed to run {label}: {e}"))?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !out.status.success() {
            let msg = match (stderr.trim(), stdout.trim()) {
                ("", "") => format!("{label} exited with {}", out.status),
                (e, "") => e.to_owned(),
                ("", o) => o.to_owned(),
                (e, o) => format!("{e}\n{o}"),
            };
            return Err(msg);
        }
        let combined = match (stdout.trim_end(), stderr.trim_end()) {
            ("", "") => "Done.".to_owned(),
            (o, "") => o.to_owned(),
            ("", e) => e.to_owned(),
            (o, e) => format!("{o}\n{e}"),
        };
        Ok(combined)
    }

    fn validate_ref_arg(raw: &str, field: &str) -> Result<String, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(format!("{field} is required."));
        }
        if trimmed.starts_with('-') {
            return Err(format!("Invalid {field}: cannot start with '-'."));
        }
        Ok(trimmed.to_owned())
    }

    pub fn rebase(&self, input: &Value) -> Result<CommandActionResultDto, String> {
        let (onto_raw, branch_opt, autostash) = if let Some(s) = input.as_str() {
            (s, None, false)
        } else {
            let onto = input.get("onto").and_then(|v| v.as_str()).unwrap_or("");
            let branch = input
                .get("branch")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let autostash = input
                .get("autostash")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            (onto, branch, autostash)
        };
        let onto = Self::validate_ref_arg(onto_raw, "Target base branch or ref")?;
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(self.toplevel()).arg("rebase");
        if autostash {
            cmd.arg("--autostash");
        }
        cmd.arg(&onto);
        if let Some(branch_raw) = branch_opt {
            let branch = Self::validate_ref_arg(branch_raw, "Branch to rebase")?;
            cmd.arg(branch);
        }
        let output = Self::run_captured(&mut cmd, "git rebase")?;
        let snapshot = self.snapshot(None)?;
        Ok(CommandActionResultDto { snapshot, output })
    }

    pub fn untangle(&self, input: &Value) -> Result<CommandActionResultDto, String> {
        let target = input
            .get("target")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let base = input
            .get("base")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let branch = input
            .get("branch")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let per_commit = input
            .get("perCommit")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let replace = input
            .get("replace")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let emit_branch = input
            .get("emitBranch")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let no_llm = input
            .get("noLlm")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let dry_run = input
            .get("dryRun")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let mut cmd = self.resolve_tool_command("git-untangle", "untangle");

        let mut emit_targets: Vec<&str> = Vec::new();
        if emit_branch {
            emit_targets.push("branch");
        }
        if replace {
            emit_targets.push("replace");
        }
        if emit_targets.is_empty() {
            emit_targets.push(if dry_run { "none" } else { "branch" });
        }
        cmd.arg("--emit").arg(emit_targets.join(","));

        if let Some(b) = base {
            cmd.arg("--base")
                .arg(Self::validate_ref_arg(b, "Base revision")?);
        }
        if let Some(br) = branch {
            cmd.arg("--branch")
                .arg(Self::validate_ref_arg(br, "Output branch")?);
        }
        if per_commit {
            cmd.arg("--per-commit");
        }
        if no_llm {
            cmd.arg("--no-llm");
        }
        if dry_run {
            cmd.arg("--dry-run");
        }
        if let Some(t) = target {
            cmd.arg(Self::validate_ref_arg(t, "Target revision or range")?);
        }

        let output = Self::run_captured(&mut cmd, "git untangle")?;
        let snapshot = self.snapshot(None)?;
        Ok(CommandActionResultDto { snapshot, output })
    }

    pub fn mcs(&self, input: &Value) -> Result<CommandActionResultDto, String> {
        let action = input
            .get("action")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("derive");
        if !matches!(action, "derive" | "verify" | "split" | "rm") {
            return Err(format!("Unsupported MCS action `{action}`."));
        }
        let target = input
            .get("target")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let base = input
            .get("base")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let max_count = input
            .get("maxCount")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let all = input.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
        let no_llm = input
            .get("noLlm")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let force = input
            .get("force")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let prune = input
            .get("prune")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let metric = input
            .get("metric")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut cmd = self.resolve_tool_command("git-mcs", "mcs");
        cmd.arg(action);

        match action {
            "derive" => {
                cmd.arg("-y");
                if let Some(b) = base {
                    cmd.arg("--base")
                        .arg(Self::validate_ref_arg(b, "Base revision")?);
                }
                if let Some(n) = max_count {
                    if n != "inf" && n.parse::<usize>().is_err() {
                        return Err(
                            "Max commit count must be a positive integer or `inf`.".to_owned()
                        );
                    }
                    cmd.arg("-n").arg(n);
                }
                if all {
                    cmd.arg("--all");
                }
                if no_llm {
                    cmd.arg("--no-llm");
                }
                if force {
                    cmd.arg("--force");
                }
                if let Some(m) = metric {
                    if !matches!(m, "bytes" | "lines") {
                        return Err(format!(
                            "Invalid MCS metric `{m}` (expected `bytes` or `lines`)."
                        ));
                    }
                    cmd.arg("--metric").arg(m);
                }
                if let Some(t) = target {
                    cmd.arg(Self::validate_ref_arg(t, "Target revision or range")?);
                }
            }
            "verify" => {
                if let Some(n) = max_count {
                    if n != "inf" && n.parse::<usize>().is_err() {
                        return Err(
                            "Max commit count must be a positive integer or `inf`.".to_owned()
                        );
                    }
                    cmd.arg("-n").arg(n);
                }
                if all {
                    cmd.arg("--all");
                }
                if prune {
                    cmd.arg("--prune");
                }
                if let Some(t) = target {
                    cmd.arg(Self::validate_ref_arg(t, "Target revision or range")?);
                }
            }
            "split" => {
                if let Some(n) = max_count {
                    if n != "inf" && n.parse::<usize>().is_err() {
                        return Err(
                            "Max commit count must be a positive integer or `inf`.".to_owned()
                        );
                    }
                    cmd.arg("-n").arg(n);
                }
                if all {
                    cmd.arg("--all");
                }
                if force {
                    cmd.arg("--force");
                }
                if let Some(t) = target {
                    cmd.arg(Self::validate_ref_arg(t, "Target revision or range")?);
                }
            }
            "rm" => {
                if let Some(t) = target {
                    cmd.arg(Self::validate_ref_arg(t, "Target revision")?);
                }
            }
            _ => unreachable!(),
        }

        let output = Self::run_captured(&mut cmd, &format!("git mcs {action}"))?;
        let snapshot = self.snapshot(None)?;
        Ok(CommandActionResultDto { snapshot, output })
    }

    pub fn terminal(&self, input: &str) -> Result<String, String> {
        let tokens = tokenize_command(input)?;
        if tokens.is_empty() {
            return Ok(String::new());
        }
        let args: &[String] = if tokens[0] == "git" {
            &tokens[1..]
        } else {
            &tokens[..]
        };
        if args.is_empty() || args[0] == "help" {
            return Ok(
                "Supported Git commands (executed natively in this repository):\n\
                 git status | log | diff | show | branch | checkout | switch | add | commit | tag | merge | rebase | cherry-pick | notes | submodule | blame | rev-parse | stash | fetch | config | untangle | mcs | review | chat | mcp"
                    .to_owned(),
            );
        }
        let allowed_subcommands = [
            "status",
            "log",
            "diff",
            "show",
            "branch",
            "checkout",
            "switch",
            "add",
            "reset",
            "restore",
            "commit",
            "tag",
            "merge",
            "rebase",
            "cherry-pick",
            "notes",
            "submodule",
            "blame",
            "rev-parse",
            "rev-list",
            "merge-base",
            "stash",
            "fetch",
            "ls-files",
            "config",
            "untangle",
            "mcs",
            "review",
            "chat",
            "mcp",
        ];
        if !allowed_subcommands.contains(&args[0].as_str()) {
            return Err(format!(
                "Unsupported command `{}`. Type `help` for supported Git commands.",
                args[0]
            ));
        }
        let out = Command::new("git")
            .arg("-C")
            .arg(self.toplevel())
            .args(args)
            .output()
            .map_err(|e| format!("failed to run git: {e}"))?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !out.status.success() {
            let msg = if !stderr.trim().is_empty() {
                stderr.trim().to_owned()
            } else if !stdout.trim().is_empty() {
                stdout.trim().to_owned()
            } else {
                format!("git {} exited with {}", args[0], out.status)
            };
            return Err(msg);
        }
        let combined = match (stdout.trim_end(), stderr.trim_end()) {
            ("", "") => "Done.".to_owned(),
            (o, "") => o.to_owned(),
            ("", e) => e.to_owned(),
            (o, e) => format!("{o}\n{e}"),
        };
        Ok(combined)
    }

    // -----------------------------------------------------------------------
    // Code Review Sessions (`refs/notes/review/<session>.json`)
    // -----------------------------------------------------------------------

    pub fn list_reviews(&self) -> Result<ReviewDataDto, String> {
        let refs_out = self
            .git_string(&["for-each-ref", "--format=%(refname)", "refs/notes/review"])
            .unwrap_or_default();

        let mut sessions = Vec::new();
        let mut all_comments = Vec::new();

        for full_ref in refs_out.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let Some(rest) = full_ref.strip_prefix(REVIEW_NOTES_PREFIX) else {
                continue;
            };
            let Some(session_name) = rest.strip_suffix(REVIEW_NOTE_SUFFIX) else {
                continue;
            };
            let list_out = self
                .git_string(&["notes", "--ref", full_ref, "list"])
                .unwrap_or_default();
            let mut session_count = 0usize;
            for line in list_out.lines() {
                let mut parts = line.split_whitespace();
                let (Some(_note_blob), Some(commit_oid)) = (parts.next(), parts.next()) else {
                    continue;
                };
                if let Ok(raw) = self.git_string(&["notes", "--ref", full_ref, "show", commit_oid])
                {
                    let parsed = parse_review_note_payload(&raw, session_name, commit_oid);
                    session_count += parsed.len();
                    all_comments.extend(parsed);
                }
            }
            sessions.push(ReviewSessionSummaryDto {
                name: session_name.to_owned(),
                ref_name: full_ref.to_owned(),
                comment_count: session_count,
            });
        }

        sessions.sort_by(|a, b| a.name.cmp(&b.name));
        all_comments.sort_by_key(|c| c.created_at);

        Ok(ReviewDataDto {
            sessions,
            comments: all_comments,
        })
    }

    pub fn start_review_session(&self, raw_name: &str) -> Result<ReviewDataDto, String> {
        let session = normalize_review_session_name(raw_name)?;
        let note_ref = review_session_ref(&session);
        let existing_ref = self.git_string(&["rev-parse", "--verify", &note_ref]);
        if existing_ref.is_err() {
            let head = self
                .resolve_oid("HEAD")
                .map_err(|_| "Create a commit before starting a review session.".to_owned())?;
            let payload = serialize_review_note_payload(&session, &head, &[]);
            self.write_note(&note_ref, &head, &payload)?;
        }
        self.list_reviews()
    }

    pub fn add_review_comment(&self, input: &Value) -> Result<ReviewDataDto, String> {
        let raw_session = input
            .get("session")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Enter a name for the review session.".to_owned())?;
        let session = normalize_review_session_name(raw_session)?;
        let body = input
            .get("body")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        if body.is_empty() {
            return Err("Enter a review comment.".to_owned());
        }
        let path = input
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        if path.is_empty() {
            return Err("Select a file to annotate.".to_owned());
        }
        let commit_rev = input
            .get("commitOid")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("HEAD");
        let commit_oid = self.resolve_oid(commit_rev)?;
        let note_ref = review_session_ref(&session);

        let mut comments = self.read_review_comments_for_commit(&note_ref, &session, &commit_oid);

        let start_line = input
            .get("startLine")
            .and_then(|v| v.as_u64())
            .unwrap_or(1)
            .max(1) as u32;
        let start_column = input
            .get("startColumn")
            .and_then(|v| v.as_u64())
            .unwrap_or(1)
            .max(1) as u32;
        let end_line = input
            .get("endLine")
            .and_then(|v| v.as_u64())
            .unwrap_or(start_line as u64)
            .max(start_line as u64) as u32;
        let end_column = input
            .get("endColumn")
            .and_then(|v| v.as_u64())
            .unwrap_or(start_column as u64)
            .max(1) as u32;
        let side = match input.get("side").and_then(|v| v.as_str()) {
            Some("original") => "original".to_owned(),
            _ => "modified".to_owned(),
        };
        let selected_text = input
            .get("selectedText")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(400).collect());

        let now = now_millis();
        let comment = ReviewCommentDto {
            id: generate_comment_id(now),
            session: session.clone(),
            commit_oid: commit_oid.clone(),
            path,
            start_line,
            start_column,
            end_line,
            end_column,
            side,
            selected_text,
            body,
            author: self.author_name(),
            created_at: now,
            updated_at: None,
        };
        comments.push(comment);
        let payload = serialize_review_note_payload(&session, &commit_oid, &comments);
        self.write_note(&note_ref, &commit_oid, &payload)?;
        self.list_reviews()
    }

    pub fn update_review_comment(&self, input: &Value) -> Result<ReviewDataDto, String> {
        let raw_session = input
            .get("session")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Missing review session.".to_owned())?;
        let session = normalize_review_session_name(raw_session)?;
        let body = input
            .get("body")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        if body.is_empty() {
            return Err("Review comment cannot be empty.".to_owned());
        }
        let commit_rev = input
            .get("commitOid")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Missing commitOid.".to_owned())?;
        let comment_id = input
            .get("commentId")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Missing commentId.".to_owned())?;
        let commit_oid = self.resolve_oid(commit_rev)?;
        let note_ref = review_session_ref(&session);

        let mut comments = self.read_review_comments_for_commit(&note_ref, &session, &commit_oid);
        let mut found = false;
        let now = now_millis();
        for c in &mut comments {
            if c.id == comment_id {
                c.body = body.clone();
                c.updated_at = Some(now);
                found = true;
            }
        }
        if !found {
            return Err("Review comment not found.".to_owned());
        }
        let payload = serialize_review_note_payload(&session, &commit_oid, &comments);
        self.write_note(&note_ref, &commit_oid, &payload)?;
        self.list_reviews()
    }

    pub fn delete_review_comment(&self, input: &Value) -> Result<ReviewDataDto, String> {
        let raw_session = input
            .get("session")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Missing review session.".to_owned())?;
        let session = normalize_review_session_name(raw_session)?;
        let commit_rev = input
            .get("commitOid")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Missing commitOid.".to_owned())?;
        let comment_id = input
            .get("commentId")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Missing commentId.".to_owned())?;
        let commit_oid = self.resolve_oid(commit_rev)?;
        let note_ref = review_session_ref(&session);

        let mut comments = self.read_review_comments_for_commit(&note_ref, &session, &commit_oid);
        let before_len = comments.len();
        comments.retain(|c| c.id != comment_id);
        if comments.len() == before_len {
            return Err("Review comment not found.".to_owned());
        }
        let payload = serialize_review_note_payload(&session, &commit_oid, &comments);
        self.write_note(&note_ref, &commit_oid, &payload)?;
        self.list_reviews()
    }

    pub fn recollect_review(&self, input: &Value) -> Result<Value, String> {
        let source_session = input
            .get("session")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Missing review session to recollect.".to_owned())?;
        let target_rev = input
            .get("targetCommitOid")
            .or_else(|| input.get("targetRev"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("HEAD");
        let fork_session = input
            .get("forkSession")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let dry_run = input
            .get("dryRun")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let (backend, _) = GitCliBackend::discover(&self.toplevel())
            .map_err(|e| format!("failed to open git repository: {e}"))?;
        let report = crate::review::recollect_review_session(
            &backend,
            source_session,
            target_rev,
            fork_session,
            dry_run,
        )
        .map_err(|e| e.to_string())?;
        let review_data = self.list_reviews()?;
        Ok(json!({
            "report": report,
            "reviewData": review_data,
        }))
    }

    fn read_review_comments_for_commit(
        &self,
        note_ref: &str,
        session: &str,
        commit_oid: &str,
    ) -> Vec<ReviewCommentDto> {
        match self.git_string(&["notes", "--ref", note_ref, "show", commit_oid]) {
            Ok(raw) => parse_review_note_payload(&raw, session, commit_oid),
            Err(_) => Vec::new(),
        }
    }

    fn write_note(&self, note_ref: &str, commit_oid: &str, content: &str) -> Result<(), String> {
        self.git_with_stdin(
            &[
                "notes", "--ref", note_ref, "add", "-f", "-F", "-", commit_oid,
            ],
            content.as_bytes(),
        )?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// Embedded HTTP/1.1 Server + OTP Session Authentication
// ---------------------------------------------------------------------------

struct ScopeAuth {
    pending_otp: Mutex<Option<String>>,
    sessions: Mutex<HashSet<String>>,
    bound_addr: SocketAddr,
}

impl ScopeAuth {
    fn new(bound_addr: SocketAddr) -> (Self, String) {
        let otp = generate_random_token();
        let auth = Self {
            pending_otp: Mutex::new(Some(otp.clone())),
            sessions: Mutex::new(HashSet::new()),
            bound_addr,
        };
        (auth, otp)
    }

    fn redeem_otp(&self, candidate: &str) -> Option<String> {
        let mut guard = self.pending_otp.lock().unwrap();
        let expected = guard.as_deref()?;
        if !constant_time_eq(expected.as_bytes(), candidate.as_bytes()) {
            return None;
        }
        *guard = None;
        let session_token = generate_random_token();
        self.sessions.lock().unwrap().insert(session_token.clone());
        Some(session_token)
    }

    fn is_valid_session(&self, candidate: &str) -> bool {
        let guard = self.sessions.lock().unwrap();
        let mut matched = false;
        for tok in guard.iter() {
            if constant_time_eq(tok.as_bytes(), candidate.as_bytes()) {
                matched = true;
            }
        }
        matched
    }

    fn bound_addr(&self) -> SocketAddr {
        self.bound_addr
    }
}

fn generate_random_token() -> String {
    let mut bytes = [0u8; RANDOM_TOKEN_BYTES];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_allowed_host(host_header: &str, bound_addr: SocketAddr) -> bool {
    let trimmed = host_header.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return false;
    }

    let (host_part, port_part) = if let Some(rest) = trimmed.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return false;
        };
        let host = &trimmed[..=end + 1];
        let after = &rest[end + 1..];
        if after.is_empty() {
            (host, None)
        } else if let Some(p) = after.strip_prefix(':') {
            (host, Some(p))
        } else {
            return false;
        }
    } else if let Some((h, p)) = trimmed.split_once(':') {
        if p.contains(':') {
            return false;
        }
        (h, Some(p))
    } else {
        (trimmed, None)
    };

    if let Some(p) = port_part {
        let Ok(parsed_port) = p.parse::<u16>() else {
            return false;
        };
        if bound_addr.ip().is_loopback() && parsed_port != bound_addr.port() {
            return false;
        }
    }

    let host_lower = host_part.to_ascii_lowercase();
    if bound_addr.ip().is_loopback() {
        let bound_ip = bound_addr.ip().to_string();
        let bound_ip_bracketed = format!("[{bound_ip}]");
        matches!(host_lower.as_str(), "localhost" | "127.0.0.1" | "[::1]")
            || host_lower == bound_ip
            || host_lower == bound_ip_bracketed
    } else if bound_addr.ip().is_unspecified() {
        !host_lower.is_empty()
    } else {
        let bound_ip = bound_addr.ip().to_string();
        let bound_ip_bracketed = format!("[{bound_ip}]");
        matches!(host_lower.as_str(), "localhost" | "127.0.0.1" | "[::1]")
            || host_lower == bound_ip
            || host_lower == bound_ip_bracketed
    }
}

fn is_allowed_origin(origin: &str, bound_addr: SocketAddr) -> bool {
    let trimmed = origin.trim();
    let authority = if let Some(rest) = trimmed.strip_prefix("http://") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("https://") {
        rest
    } else {
        return false;
    };
    if authority.contains('/') || authority.contains('?') || authority.contains('#') {
        return false;
    }
    is_allowed_host(authority, bound_addr)
}

fn extract_session_cookie(cookie_headers: &[String]) -> Option<String> {
    for header in cookie_headers {
        for pair in header.split(';') {
            if let Some((name, val)) = pair.trim().split_once('=') {
                if name.trim() == SESSION_COOKIE_NAME {
                    let token = val.trim();
                    if !token.is_empty() {
                        return Some(token.to_owned());
                    }
                }
            }
        }
    }
    None
}

fn extract_otp_and_sanitize_redirect(path: &str, raw_target: &str) -> (Option<String>, String) {
    let mut otp: Option<String> = None;
    let mut kept_params: Vec<&str> = Vec::new();
    if let Some((_, query)) = raw_target.split_once('?') {
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = match pair.split_once('=') {
                Some((k, v)) => (k, Some(v)),
                None => (pair, None),
            };
            if k == OTP_QUERY_PARAM {
                if otp.is_none() {
                    if let Some(raw_val) = v {
                        otp = Some(percent_decode_query_value(raw_val));
                    }
                }
            } else {
                kept_params.push(pair);
            }
        }
    }

    let safe_redirect_path = if path.starts_with('/')
        && !path.starts_with("//")
        && !path.contains('\\')
        && !path.bytes().any(|b| b.is_ascii_control())
    {
        path
    } else {
        "/"
    };

    let location = if kept_params.is_empty() {
        safe_redirect_path.to_owned()
    } else {
        format!("{safe_redirect_path}?{}", kept_params.join("&"))
    };

    (otp, location)
}

fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

async fn read_bounded_line(
    reader: &mut BufReader<TcpStream>,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len().saturating_add(take) > max_bytes {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "HTTP header line too long",
                ));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        let len = available.len();
        if buf.len().saturating_add(len) > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "HTTP header line too long",
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

pub struct ScopeServer {
    listener: TcpListener,
    addr: SocketAddr,
    initial_otp: String,
    auth: Arc<ScopeAuth>,
    repo: Arc<ScopeRepo>,
    config: Arc<ScopeConfigManager>,
    chat: Arc<ChatSessionManager>,
    watchers: Arc<ScopeWatcherManager>,
    assets_dir: Option<PathBuf>,
}

impl ScopeServer {
    pub async fn bind(
        toplevel: PathBuf,
        host: &str,
        port: u16,
        assets_dir: Option<PathBuf>,
        commit_limit: usize,
    ) -> Result<Self, String> {
        let bind_addr = format!("{host}:{port}");
        let listener = TcpListener::bind(&bind_addr)
            .await
            .map_err(|e| format!("failed to bind {bind_addr}: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("failed to read local address: {e}"))?;
        let (auth, initial_otp) = ScopeAuth::new(addr);
        let auth = Arc::new(auth);
        let repo = Arc::new(ScopeRepo::new(toplevel.clone(), commit_limit));
        let config = Arc::new(ScopeConfigManager::new(toplevel.clone()));
        let chat = Arc::new(ChatSessionManager::new(
            toplevel,
            Arc::clone(&config),
        ));
        let watchers = Arc::new(ScopeWatcherManager::new(Arc::clone(&repo)));
        Ok(Self {
            listener,
            addr,
            initial_otp,
            auth,
            repo,
            config,
            chat,
            watchers,
            assets_dir,
        })
    }

    pub fn with_watchers_manager(mut self, watchers: ScopeWatcherManager) -> Self {
        self.watchers = Arc::new(watchers);
        self
    }

    pub fn with_watchers_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.watchers = Arc::new(
            ScopeWatcherManager::new(Arc::clone(&self.repo)).with_watchers_dir(dir),
        );
        self
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Initial launch URL containing the single-use OTP token.
    pub fn url(&self) -> String {
        format!("http://{}/?{OTP_QUERY_PARAM}={}", self.addr, self.initial_otp)
    }

    /// Base URL without the one-time login query parameter.
    pub fn base_url(&self) -> String {
        format!("http://{}/", self.addr)
    }

    /// The initial single-use OTP token generated when this server bound.
    pub fn otp(&self) -> &str {
        &self.initial_otp
    }

    pub fn repo(&self) -> &ScopeRepo {
        &self.repo
    }

    pub fn config(&self) -> &ScopeConfigManager {
        &self.config
    }

    pub fn chat(&self) -> &ChatSessionManager {
        &self.chat
    }

    pub fn watchers(&self) -> &ScopeWatcherManager {
        &self.watchers
    }

    pub fn has_ui_assets(&self) -> bool {
        if let Some(ref dir) = self.assets_dir {
            return dir.join("index.html").is_file();
        }
        embedded_assets::EMBEDDED_UI_AVAILABLE
    }

    pub async fn serve(self) -> Result<(), String> {
        loop {
            let (stream, _peer) = self
                .listener
                .accept()
                .await
                .map_err(|e| format!("accept error: {e}"))?;
            let auth = Arc::clone(&self.auth);
            let repo = Arc::clone(&self.repo);
            let config = Arc::clone(&self.config);
            let chat = Arc::clone(&self.chat);
            let watchers = Arc::clone(&self.watchers);
            let assets_dir = self.assets_dir.clone();
            tokio::spawn(async move {
                let _ = handle_connection(stream, auth, repo, config, chat, watchers, assets_dir)
                    .await;
            });
        }
    }
}

async fn handle_connection(
    stream: TcpStream,
    auth: Arc<ScopeAuth>,
    repo: Arc<ScopeRepo>,
    config: Arc<ScopeConfigManager>,
    chat: Arc<ChatSessionManager>,
    watchers: Arc<ScopeWatcherManager>,
    assets_dir: Option<PathBuf>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let request_line = match tokio::time::timeout(
        HTTP_READ_TIMEOUT,
        read_bounded_line(&mut reader, MAX_HTTP_HEADER_LINE_BYTES),
    )
    .await
    {
        Ok(Ok(Some(line))) => line,
        Ok(Ok(None)) => return Ok(()),
        Ok(Err(_)) => {
            return write_http_response(
                reader.get_mut(),
                431,
                "Request Header Fields Too Large",
                "text/plain; charset=utf-8",
                b"Request Header Fields Too Large",
                false,
            )
            .await;
        }
        Err(_) => {
            return write_http_response(
                reader.get_mut(),
                408,
                "Request Timeout",
                "text/plain; charset=utf-8",
                b"Request Timeout",
                false,
            )
            .await;
        }
    };

    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return write_http_response(
            reader.get_mut(),
            400,
            "Bad Request",
            "text/plain; charset=utf-8",
            b"Bad Request",
            false,
        )
        .await;
    }
    let method = parts[0].to_owned();
    let raw_target = parts[1].to_owned();
    let path = raw_target.split('?').next().unwrap_or("/").to_owned();

    let mut content_length: usize = 0;
    let mut chunked = false;
    let mut host_header: Option<String> = None;
    let mut origin_header: Option<String> = None;
    let mut sec_fetch_site: Option<String> = None;
    let mut cookie_headers: Vec<String> = Vec::new();
    let mut header_count: usize = 0;

    loop {
        let line = match tokio::time::timeout(
            HTTP_READ_TIMEOUT,
            read_bounded_line(&mut reader, MAX_HTTP_HEADER_LINE_BYTES),
        )
        .await
        {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) => break,
            Ok(Err(_)) => {
                return write_http_response(
                    reader.get_mut(),
                    431,
                    "Request Header Fields Too Large",
                    "text/plain; charset=utf-8",
                    b"Request Header Fields Too Large",
                    false,
                )
                .await;
            }
            Err(_) => {
                return write_http_response(
                    reader.get_mut(),
                    408,
                    "Request Timeout",
                    "text/plain; charset=utf-8",
                    b"Request Timeout",
                    false,
                )
                .await;
            }
        };
        if line == "\r\n" || line == "\n" {
            break;
        }
        header_count += 1;
        if header_count > MAX_HTTP_HEADERS {
            return write_http_response(
                reader.get_mut(),
                431,
                "Request Header Fields Too Large",
                "text/plain; charset=utf-8",
                b"Too many HTTP headers",
                false,
            )
            .await;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "content-length" => match val.parse::<usize>() {
                    Ok(len) => content_length = len,
                    Err(_) => {
                        return write_http_response(
                            reader.get_mut(),
                            400,
                            "Bad Request",
                            "text/plain; charset=utf-8",
                            b"Invalid Content-Length",
                            false,
                        )
                        .await;
                    }
                },
                "transfer-encoding" => {
                    if val.to_ascii_lowercase().contains("chunked") {
                        chunked = true;
                    }
                }
                "host" => host_header = Some(val.to_owned()),
                "origin" => origin_header = Some(val.to_owned()),
                "sec-fetch-site" => sec_fetch_site = Some(val.to_owned()),
                "cookie" => cookie_headers.push(val.to_owned()),
                _ => {}
            }
        }
    }

    // DNS rebinding defense: validate Host header against bound address.
    let bound_addr = auth.bound_addr();
    let host_valid = host_header
        .as_deref()
        .is_some_and(|h| is_allowed_host(h, bound_addr));
    if !host_valid {
        return write_http_response(
            reader.get_mut(),
            403,
            "Forbidden",
            "text/plain; charset=utf-8",
            b"Forbidden: invalid Host header",
            method == "HEAD",
        )
        .await;
    }

    // Read body before handling authenticated API requests (enforce size + timeout).
    let mut body = Vec::new();
    if chunked {
        loop {
            let size_line = match tokio::time::timeout(
                HTTP_READ_TIMEOUT,
                read_bounded_line(&mut reader, MAX_HTTP_HEADER_LINE_BYTES),
            )
            .await
            {
                Ok(Ok(Some(l))) => l,
                Ok(Ok(None)) => break,
                _ => {
                    return write_http_response(
                        reader.get_mut(),
                        400,
                        "Bad Request",
                        "text/plain; charset=utf-8",
                        b"Malformed chunked body",
                        false,
                    )
                    .await;
                }
            };
            let hex_part = size_line.trim().split(';').next().unwrap_or("0");
            let Ok(chunk_size) = usize::from_str_radix(hex_part, 16) else {
                return write_http_response(
                    reader.get_mut(),
                    400,
                    "Bad Request",
                    "text/plain; charset=utf-8",
                    b"Invalid chunk size",
                    false,
                )
                .await;
            };
            if chunk_size == 0 {
                let _ = tokio::time::timeout(
                    HTTP_READ_TIMEOUT,
                    read_bounded_line(&mut reader, MAX_HTTP_HEADER_LINE_BYTES),
                )
                .await;
                break;
            }
            if body.len().saturating_add(chunk_size) > MAX_HTTP_BODY_BYTES {
                return write_http_response(
                    reader.get_mut(),
                    413,
                    "Payload Too Large",
                    "application/json; charset=utf-8",
                    br#"{"error":"Request body too large"}"#,
                    false,
                )
                .await;
            }
            let start = body.len();
            body.resize(start + chunk_size, 0);
            if tokio::time::timeout(HTTP_READ_TIMEOUT, reader.read_exact(&mut body[start..]))
                .await
                .is_err()
            {
                return write_http_response(
                    reader.get_mut(),
                    408,
                    "Request Timeout",
                    "text/plain; charset=utf-8",
                    b"Request Timeout",
                    false,
                )
                .await;
            }
            let mut crlf = [0u8; 2];
            let _ = tokio::time::timeout(HTTP_READ_TIMEOUT, reader.read_exact(&mut crlf)).await;
        }
    } else if content_length > 0 {
        if content_length > MAX_HTTP_BODY_BYTES {
            return write_http_response(
                reader.get_mut(),
                413,
                "Payload Too Large",
                "application/json; charset=utf-8",
                br#"{"error":"Request body too large"}"#,
                false,
            )
            .await;
        }
        body.resize(content_length, 0);
        match tokio::time::timeout(HTTP_READ_TIMEOUT, reader.read_exact(&mut body)).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                return write_http_response(
                    reader.get_mut(),
                    408,
                    "Request Timeout",
                    "text/plain; charset=utf-8",
                    b"Request Timeout",
                    false,
                )
                .await;
            }
        }
    }

    let stream = reader.get_mut();
    let head_only = method == "HEAD";

    // Authenticate via session cookie or initial single-use OTP link.
    let session_cookie = extract_session_cookie(&cookie_headers);
    let authenticated = session_cookie
        .as_deref()
        .is_some_and(|tok| auth.is_valid_session(tok));
    let (otp_param, redirect_location) = extract_otp_and_sanitize_redirect(&path, &raw_target);

    if authenticated {
        // If an already-authenticated browser revisits the startup URL with ?otp=...,
        // cleanly redirect to strip the query parameter without failing.
        if method == "GET" && !path.starts_with("/api/") && otp_param.is_some() {
            return write_redirect_response(stream, &redirect_location, None).await;
        }
    } else {
        if method == "GET" && !path.starts_with("/api/") {
            if let Some(ref candidate_otp) = otp_param {
                if let Some(session_token) = auth.redeem_otp(candidate_otp) {
                    let set_cookie = format!(
                        "{SESSION_COOKIE_NAME}={session_token}; Path=/; HttpOnly; SameSite=Strict"
                    );
                    return write_redirect_response(stream, &redirect_location, Some(&set_cookie))
                        .await;
                }
            }
        }
        return write_unauthorized_response(stream, path.starts_with("/api/"), head_only).await;
    }

    // Defense-in-depth CSRF protection for state-changing or API requests.
    let is_state_changing = !matches!(method.as_str(), "GET" | "HEAD");
    if is_state_changing || path.starts_with("/api/") {
        if let Some(ref origin) = origin_header {
            if !is_allowed_origin(origin, bound_addr) {
                return write_forbidden_response(
                    stream,
                    path.starts_with("/api/"),
                    "Forbidden: cross-origin request rejected",
                    head_only,
                )
                .await;
            }
        }
        if let Some(ref fetch_site) = sec_fetch_site {
            if fetch_site.eq_ignore_ascii_case("cross-site") {
                return write_forbidden_response(
                    stream,
                    path.starts_with("/api/"),
                    "Forbidden: cross-site request rejected",
                    head_only,
                )
                .await;
            }
        }
    }

    if method == "OPTIONS" {
        return write_http_response(
            stream,
            405,
            "Method Not Allowed",
            "text/plain; charset=utf-8",
            b"Method Not Allowed",
            false,
        )
        .await;
    }

    if path == "/api/health" && (method == "GET" || method == "HEAD") {
        let payload = json!({
            "ok": true,
            "mode": "server",
            "repo": repo.repo_name(),
            "repoPath": repo.toplevel().display().to_string(),
            "embeddedUi": embedded_assets::EMBEDDED_UI_AVAILABLE,
            "chat": true,
            "config": true,
            "watchers": true,
        });
        let bytes = serde_json::to_vec(&payload).unwrap_or_default();
        return write_http_response(
            stream,
            200,
            "OK",
            "application/json; charset=utf-8",
            &bytes,
            method == "HEAD",
        )
        .await;
    }

    if path == "/api/config" || path.starts_with("/api/config/") {
        return handle_config_api(stream, &method, &path, &raw_target, &body, config).await;
    }

    if path == "/api/watchers" || path.starts_with("/api/watchers/") {
        return handle_watchers_api(stream, &method, &path, &raw_target, &body, watchers).await;
    }

    if path.starts_with("/api/chat") {
        return handle_chat_api(stream, &method, &path, &body, chat).await;
    }

    if path == "/api/rpc" && method == "POST" {
        let parsed: Result<Value, _> = serde_json::from_slice(&body);
        let resp_bytes = match parsed {
            Err(e) => serde_json::to_vec(&json!({ "error": format!("Invalid JSON body: {e}") }))
                .unwrap_or_default(),
            Ok(val) => {
                let rpc_method = val
                    .get("method")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                let rpc_args = val
                    .get("args")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let repo_clone = Arc::clone(&repo);
                let result = tokio::task::spawn_blocking(move || {
                    repo_clone.dispatch(&rpc_method, &rpc_args)
                })
                .await
                .unwrap_or_else(|e| Err(format!("Internal server error: {e}")));
                match result {
                    Ok(res) => serde_json::to_vec(&json!({ "result": res })).unwrap_or_default(),
                    Err(msg) => serde_json::to_vec(&json!({ "error": msg })).unwrap_or_default(),
                }
            }
        };
        return write_http_response(
            stream,
            200,
            "OK",
            "application/json; charset=utf-8",
            &resp_bytes,
            false,
        )
        .await;
    }

    if method != "GET" && method != "HEAD" {
        return write_http_response(
            stream,
            405,
            "Method Not Allowed",
            "text/plain; charset=utf-8",
            b"Method Not Allowed",
            false,
        )
        .await;
    }

    if let Some((mime, bytes)) = resolve_ui_asset(&path, assets_dir.as_deref()) {
        return write_http_response(stream, 200, "OK", mime, &bytes, head_only).await;
    }

    // SPA fallback to index.html for non-asset routes
    if !path.starts_with("/api/") && !path.starts_with("/assets/") {
        if let Some((mime, bytes)) = resolve_ui_asset("/index.html", assets_dir.as_deref()) {
            return write_http_response(stream, 200, "OK", mime, &bytes, head_only).await;
        }
        let escaped_repo = html_escape(&repo.toplevel().display().to_string());
        let fallback = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>git-scope</title></head>\
             <body style=\"font-family:system-ui,sans-serif;background:#101319;color:#e5e7eb;padding:2rem\">\
             <h1>git-scope server is running</h1>\
             <p>Repository: <code>{escaped_repo}</code></p>\
             <p>The embedded GitScope UI bundle was not present when <code>git-scope</code> was compiled.</p>\
             <pre>cd gitscope &amp;&amp; npm ci &amp;&amp; npm run build:server\ncargo build --bin git-scope</pre>\
             </body></html>"
        );
        return write_http_response(
            stream,
            200,
            "OK",
            "text/html; charset=utf-8",
            fallback.as_bytes(),
            head_only,
        )
        .await;
    }

    write_http_response(
        stream,
        404,
        "Not Found",
        "text/plain; charset=utf-8",
        b"Not Found",
        head_only,
    )
    .await
}

async fn write_json_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    payload: &impl Serialize,
    head_only: bool,
) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    write_http_response(
        stream,
        status,
        reason,
        "application/json; charset=utf-8",
        &bytes,
        head_only,
    )
    .await
}

async fn handle_config_api(
    stream: &mut TcpStream,
    method: &str,
    path: &str,
    raw_target: &str,
    body: &[u8],
    config: Arc<ScopeConfigManager>,
) -> std::io::Result<()> {
    let head_only = method == "HEAD";

    if path == "/api/config/mcs-tools" && (method == "GET" || head_only) {
        let extra: Vec<String> = raw_target
            .split_once('?')
            .map(|(_, q)| q)
            .unwrap_or("")
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .filter(|(k, _)| *k == "extra")
            .flat_map(|(_, v)| v.split(','))
            .map(percent_decode_query_value)
            .filter(|s| !s.trim().is_empty())
            .collect();
        let cfg = Arc::clone(&config);
        let result = tokio::task::spawn_blocking(move || cfg.probe_mcs_tools(&extra))
            .await
            .unwrap_or_else(|e| Err(format!("Internal error: {e}")));
        return match result {
            Ok(report) => write_json_response(stream, 200, "OK", &report, head_only).await,
            Err(msg) => {
                write_json_response(
                    stream,
                    500,
                    "Internal Server Error",
                    &json!({ "error": msg }),
                    head_only,
                )
                .await
            }
        };
    }

    if path == "/api/config" && (method == "GET" || head_only) {
        let cfg = Arc::clone(&config);
        let result = tokio::task::spawn_blocking(move || cfg.snapshot())
            .await
            .unwrap_or_else(|e| Err(format!("Internal error: {e}")));
        return match result {
            Ok(snap) => write_json_response(stream, 200, "OK", &snap, head_only).await,
            Err(msg) => {
                write_json_response(
                    stream,
                    500,
                    "Internal Server Error",
                    &json!({ "error": msg }),
                    head_only,
                )
                .await
            }
        };
    }

    if path == "/api/config/set" && method == "POST" {
        let req: SetConfigRequest = match serde_json::from_slice(body) {
            Ok(r) => r,
            Err(e) => {
                return write_json_response(
                    stream,
                    400,
                    "Bad Request",
                    &json!({ "error": format!("Invalid JSON body: {e}") }),
                    false,
                )
                .await;
            }
        };
        let cfg = Arc::clone(&config);
        let result = tokio::task::spawn_blocking(move || cfg.set_config(req))
            .await
            .unwrap_or_else(|e| Err(format!("Internal error: {e}")));
        return match result {
            Ok(snap) => write_json_response(stream, 200, "OK", &snap, false).await,
            Err(msg) => {
                write_json_response(stream, 400, "Bad Request", &json!({ "error": msg }), false)
                    .await
            }
        };
    }

    if path == "/api/config/unset" && method == "POST" {
        let req: UnsetConfigRequest = match serde_json::from_slice(body) {
            Ok(r) => r,
            Err(e) => {
                return write_json_response(
                    stream,
                    400,
                    "Bad Request",
                    &json!({ "error": format!("Invalid JSON body: {e}") }),
                    false,
                )
                .await;
            }
        };
        let cfg = Arc::clone(&config);
        let result = tokio::task::spawn_blocking(move || cfg.unset_config(req))
            .await
            .unwrap_or_else(|e| Err(format!("Internal error: {e}")));
        return match result {
            Ok(snap) => write_json_response(stream, 200, "OK", &snap, false).await,
            Err(msg) => {
                write_json_response(stream, 400, "Bad Request", &json!({ "error": msg }), false)
                    .await
            }
        };
    }

    if path == "/api/config/provider" && method == "POST" {
        let req: SetProviderConfigRequest = match serde_json::from_slice(body) {
            Ok(r) => r,
            Err(e) => {
                return write_json_response(
                    stream,
                    400,
                    "Bad Request",
                    &json!({ "error": format!("Invalid JSON body: {e}") }),
                    false,
                )
                .await;
            }
        };
        let cfg = Arc::clone(&config);
        let result = tokio::task::spawn_blocking(move || cfg.set_provider_config(req))
            .await
            .unwrap_or_else(|e| Err(format!("Internal error: {e}")));
        return match result {
            Ok(snap) => write_json_response(stream, 200, "OK", &snap, false).await,
            Err(msg) => {
                write_json_response(stream, 400, "Bad Request", &json!({ "error": msg }), false)
                    .await
            }
        };
    }

    write_json_response(
        stream,
        404,
        "Not Found",
        &json!({ "error": "Not Found" }),
        head_only,
    )
    .await
}

async fn handle_watchers_api(
    stream: &mut TcpStream,
    method: &str,
    path: &str,
    raw_target: &str,
    body: &[u8],
    watchers: Arc<ScopeWatcherManager>,
) -> std::io::Result<()> {
    let head_only = method == "HEAD";

    if path == "/api/watchers" && (method == "GET" || head_only) {
        let mgr = Arc::clone(&watchers);
        let result = tokio::task::spawn_blocking(move || mgr.snapshot())
            .await
            .unwrap_or_else(|e| Err(format!("Internal error: {e}")));
        return match result {
            Ok(snap) => write_json_response(stream, 200, "OK", &snap, head_only).await,
            Err(msg) => {
                write_json_response(
                    stream,
                    500,
                    "Internal Server Error",
                    &json!({ "error": msg }),
                    head_only,
                )
                .await
            }
        };
    }

    if path == "/api/watchers/start" && method == "POST" {
        let req: StartWatcherRequest = match serde_json::from_slice(body) {
            Ok(r) => r,
            Err(e) => {
                return write_json_response(
                    stream,
                    400,
                    "Bad Request",
                    &json!({ "error": format!("Invalid JSON body: {e}") }),
                    false,
                )
                .await;
            }
        };
        let mgr = Arc::clone(&watchers);
        let result = tokio::task::spawn_blocking(move || mgr.start_watcher(req))
            .await
            .unwrap_or_else(|e| Err(format!("Internal error: {e}")));
        return match result {
            Ok(resp) => write_json_response(stream, 200, "OK", &resp, false).await,
            Err(msg) => {
                write_json_response(stream, 400, "Bad Request", &json!({ "error": msg }), false)
                    .await
            }
        };
    }

    if let Some(rest) = path.strip_prefix("/api/watchers/") {
        let (raw_id, sub) = match rest.split_once('/') {
            Some((id, tail)) => (id, Some(tail)),
            None => (rest, None),
        };
        let id = percent_decode_query_value(raw_id);

        if sub == Some("stop") && method == "POST" {
            let mgr = Arc::clone(&watchers);
            let result = tokio::task::spawn_blocking(move || mgr.stop_watcher(&id))
                .await
                .unwrap_or_else(|e| Err(format!("Internal error: {e}")));
            return match result {
                Ok(resp) => write_json_response(stream, 200, "OK", &resp, false).await,
                Err(msg) => {
                    write_json_response(stream, 400, "Bad Request", &json!({ "error": msg }), false)
                        .await
                }
            };
        }

        if sub == Some("flush") && method == "POST" {
            let mgr = Arc::clone(&watchers);
            let result = tokio::task::spawn_blocking(move || mgr.flush_watcher(&id))
                .await
                .unwrap_or_else(|e| Err(format!("Internal error: {e}")));
            return match result {
                Ok(resp) => write_json_response(stream, 200, "OK", &resp, false).await,
                Err(msg) => {
                    write_json_response(stream, 400, "Bad Request", &json!({ "error": msg }), false)
                        .await
                }
            };
        }

        if sub == Some("sync") && method == "POST" {
            let mgr = Arc::clone(&watchers);
            let result = tokio::task::spawn_blocking(move || mgr.sync_watcher(&id))
                .await
                .unwrap_or_else(|e| Err(format!("Internal error: {e}")));
            return match result {
                Ok(resp) => write_json_response(stream, 200, "OK", &resp, false).await,
                Err(msg) => {
                    write_json_response(stream, 400, "Bad Request", &json!({ "error": msg }), false)
                        .await
                }
            };
        }

        if sub == Some("restart") && method == "POST" {
            let req: RestartWatcherRequest = if body.is_empty() {
                RestartWatcherRequest::default()
            } else {
                match serde_json::from_slice(body) {
                    Ok(r) => r,
                    Err(e) => {
                        return write_json_response(
                            stream,
                            400,
                            "Bad Request",
                            &json!({ "error": format!("Invalid JSON body: {e}") }),
                            false,
                        )
                        .await;
                    }
                }
            };
            let mgr = Arc::clone(&watchers);
            let result = tokio::task::spawn_blocking(move || mgr.restart_watcher(&id, req))
                .await
                .unwrap_or_else(|e| Err(format!("Internal error: {e}")));
            return match result {
                Ok(resp) => write_json_response(stream, 200, "OK", &resp, false).await,
                Err(msg) => {
                    write_json_response(stream, 400, "Bad Request", &json!({ "error": msg }), false)
                        .await
                }
            };
        }

        if sub == Some("logs") && (method == "GET" || head_only) {
            let lines = raw_target
                .split_once('?')
                .map(|(_, q)| q)
                .unwrap_or("")
                .split('&')
                .filter_map(|pair| pair.split_once('='))
                .find(|(k, _)| *k == "lines")
                .and_then(|(_, v)| v.parse::<usize>().ok())
                .unwrap_or(200);
            let mgr = Arc::clone(&watchers);
            let result = tokio::task::spawn_blocking(move || mgr.read_logs(&id, lines))
                .await
                .unwrap_or_else(|e| Err(format!("Internal error: {e}")));
            return match result {
                Ok(resp) => write_json_response(stream, 200, "OK", &resp, head_only).await,
                Err(msg) => {
                    write_json_response(
                        stream,
                        404,
                        "Not Found",
                        &json!({ "error": msg }),
                        head_only,
                    )
                    .await
                }
            };
        }

        if sub.is_none() && method == "DELETE" {
            let mgr = Arc::clone(&watchers);
            let result = tokio::task::spawn_blocking(move || mgr.delete_watcher(&id))
                .await
                .unwrap_or_else(|e| Err(format!("Internal error: {e}")));
            return match result {
                Ok(resp) => write_json_response(stream, 200, "OK", &resp, false).await,
                Err(msg) => {
                    write_json_response(stream, 400, "Bad Request", &json!({ "error": msg }), false)
                        .await
                }
            };
        }
    }

    write_json_response(
        stream,
        404,
        "Not Found",
        &json!({ "error": "Not Found" }),
        head_only,
    )
    .await
}

async fn handle_chat_api(
    stream: &mut TcpStream,
    method: &str,
    path: &str,
    body: &[u8],
    chat: Arc<ChatSessionManager>,
) -> std::io::Result<()> {
    let head_only = method == "HEAD";

    if path == "/api/chat/config" && (method == "GET" || head_only) {
        let cfg = chat.config();
        return write_json_response(stream, 200, "OK", &cfg, head_only).await;
    }

    if path == "/api/chat/sessions" {
        if method == "GET" || head_only {
            let list = chat.list_sessions().await;
            return write_json_response(stream, 200, "OK", &json!({ "sessions": list }), head_only)
                .await;
        }
        if method == "POST" {
            let req: CreateChatSessionRequest = match serde_json::from_slice(body) {
                Ok(r) => r,
                Err(e) => {
                    return write_json_response(
                        stream,
                        400,
                        "Bad Request",
                        &json!({ "error": format!("Invalid JSON body: {e}") }),
                        false,
                    )
                    .await;
                }
            };
            return match chat.create_session(req).await {
                Ok(detail) => write_json_response(stream, 201, "Created", &detail, false).await,
                Err(msg) => {
                    write_json_response(stream, 400, "Bad Request", &json!({ "error": msg }), false)
                        .await
                }
            };
        }
        return write_json_response(
            stream,
            405,
            "Method Not Allowed",
            &json!({ "error": "Method Not Allowed" }),
            false,
        )
        .await;
    }

    if let Some(rest) = path.strip_prefix("/api/chat/sessions/") {
        let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return write_json_response(
                stream,
                404,
                "Not Found",
                &json!({ "error": "Not Found" }),
                head_only,
            )
            .await;
        }
        let session_id = segments[0];

        if segments.len() == 1 {
            if method == "GET" || head_only {
                return match chat.get_session(session_id).await {
                    Some(s) => {
                        let detail = s.detail().await;
                        write_json_response(stream, 200, "OK", &detail, head_only).await
                    }
                    None => {
                        write_json_response(
                            stream,
                            404,
                            "Not Found",
                            &json!({ "error": format!("Chat session `{session_id}` not found.") }),
                            head_only,
                        )
                        .await
                    }
                };
            }
            if method == "DELETE" {
                let deleted = chat.delete_session(session_id).await;
                if deleted {
                    return write_json_response(stream, 200, "OK", &json!({ "ok": true }), false)
                        .await;
                }
                return write_json_response(
                    stream,
                    404,
                    "Not Found",
                    &json!({ "error": format!("Chat session `{session_id}` not found.") }),
                    false,
                )
                .await;
            }
        } else if segments.len() == 2 {
            match (segments[1], method) {
                ("events", "GET") => {
                    return match chat.get_session(session_id).await {
                        Some(s) => write_chat_sse_stream(stream, s).await,
                        None => write_json_response(
                            stream,
                            404,
                            "Not Found",
                            &json!({ "error": format!("Chat session `{session_id}` not found.") }),
                            false,
                        )
                        .await,
                    };
                }
                ("messages", "POST") => {
                    let req: SendChatMessageRequest = match serde_json::from_slice(body) {
                        Ok(r) => r,
                        Err(e) => {
                            return write_json_response(
                                stream,
                                400,
                                "Bad Request",
                                &json!({ "error": format!("Invalid JSON body: {e}") }),
                                false,
                            )
                            .await;
                        }
                    };
                    return match chat.send_message(session_id, req.content).await {
                        Ok(val) => write_json_response(stream, 200, "OK", &val, false).await,
                        Err(msg) => {
                            let status = if msg.contains("not found") { 404 } else { 400 };
                            let reason = if status == 404 {
                                "Not Found"
                            } else {
                                "Bad Request"
                            };
                            write_json_response(
                                stream,
                                status,
                                reason,
                                &json!({ "error": msg }),
                                false,
                            )
                            .await
                        }
                    };
                }
                ("cancel", "POST") => {
                    return match chat.get_session(session_id).await {
                        Some(s) => {
                            let cancelled = s.cancel().await;
                            write_json_response(
                                stream,
                                200,
                                "OK",
                                &json!({ "ok": true, "cancelled": cancelled }),
                                false,
                            )
                            .await
                        }
                        None => write_json_response(
                            stream,
                            404,
                            "Not Found",
                            &json!({ "error": format!("Chat session `{session_id}` not found.") }),
                            false,
                        )
                        .await,
                    };
                }
                ("commit", "POST") => {
                    let req: ExecuteCommitRequest = match serde_json::from_slice(body) {
                        Ok(r) => r,
                        Err(e) => {
                            return write_json_response(
                                stream,
                                400,
                                "Bad Request",
                                &json!({ "error": format!("Invalid JSON body: {e}") }),
                                false,
                            )
                            .await;
                        }
                    };
                    return match chat.execute_commit(session_id, req).await {
                        Ok(resp) => write_json_response(stream, 200, "OK", &resp, false).await,
                        Err(msg) => {
                            let status = if msg.contains("not found") { 404 } else { 400 };
                            let reason = if status == 404 {
                                "Not Found"
                            } else {
                                "Bad Request"
                            };
                            write_json_response(
                                stream,
                                status,
                                reason,
                                &json!({ "error": msg }),
                                false,
                            )
                            .await
                        }
                    };
                }
                _ => {}
            }
        }
    }

    write_json_response(
        stream,
        404,
        "Not Found",
        &json!({ "error": "Not Found" }),
        head_only,
    )
    .await
}

fn resolve_ui_asset(url_path: &str, assets_dir: Option<&Path>) -> Option<(&'static str, Vec<u8>)> {
    let normalized = if url_path == "/" || url_path.is_empty() {
        "/index.html"
    } else {
        url_path
    };

    if let Some(dir) = assets_dir {
        let rel = normalized.trim_start_matches('/');
        if !rel.is_empty() && !rel.contains("..") && !rel.contains('\\') && !rel.contains('\0') {
            let candidate = dir.join(rel);
            if candidate.is_file() {
                if let Ok(bytes) = std::fs::read(&candidate) {
                    return Some((guess_mime(normalized), bytes));
                }
            }
        }
        return None;
    }

    embedded_assets::lookup_embedded_asset(normalized).map(|(mime, bytes)| (mime, bytes.to_vec()))
}

const SECURITY_RESPONSE_HEADERS: &str = "\
X-Content-Type-Options: nosniff\r\n\
X-Frame-Options: DENY\r\n\
Referrer-Policy: no-referrer\r\n\
Cross-Origin-Resource-Policy: same-origin\r\n";

async fn write_redirect_response(
    stream: &mut TcpStream,
    location: &str,
    set_cookie: Option<&str>,
) -> std::io::Result<()> {
    let mut header = format!(
        "HTTP/1.1 302 Found\r\n\
         Location: {location}\r\n\
         Cache-Control: no-store\r\n\
         {SECURITY_RESPONSE_HEADERS}"
    );
    if let Some(cookie) = set_cookie {
        header.push_str(&format!("Set-Cookie: {cookie}\r\n"));
    }
    header.push_str("Content-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(header.as_bytes()).await?;
    stream.flush().await
}

async fn write_unauthorized_response(
    stream: &mut TcpStream,
    is_api: bool,
    head_only: bool,
) -> std::io::Result<()> {
    if is_api {
        write_json_response(
            stream,
            401,
            "Unauthorized",
            &json!({ "error": "Unauthorized: valid git-scope session cookie required." }),
            head_only,
        )
        .await
    } else {
        let body = b"<!doctype html><html><head><meta charset=\"utf-8\"><title>git-scope - Unauthorized</title></head>\
<body style=\"font-family:system-ui,sans-serif;background:#101319;color:#e5e7eb;padding:2rem\">\
<h1>Unauthorized</h1>\
<p>This <code>git-scope</code> session requires the one-time login URL printed in your terminal.</p>\
<p>If the link has already been used in another browser, restart <code>git-scope</code> to generate a new link.</p>\
</body></html>";
        write_http_response(
            stream,
            401,
            "Unauthorized",
            "text/html; charset=utf-8",
            body,
            head_only,
        )
        .await
    }
}

async fn write_forbidden_response(
    stream: &mut TcpStream,
    is_api: bool,
    message: &str,
    head_only: bool,
) -> std::io::Result<()> {
    if is_api {
        write_json_response(
            stream,
            403,
            "Forbidden",
            &json!({ "error": message }),
            head_only,
        )
        .await
    } else {
        write_http_response(
            stream,
            403,
            "Forbidden",
            "text/plain; charset=utf-8",
            message.as_bytes(),
            head_only,
        )
        .await
    }
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
    head_only: bool,
) -> std::io::Result<()> {
    let cache = if status >= 300
        || content_type.starts_with("text/html")
        || content_type.starts_with("application/json")
        || content_type.starts_with("text/plain")
    {
        "no-store"
    } else {
        "private, max-age=31536000, immutable"
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: {cache}\r\n\
         {SECURITY_RESPONSE_HEADERS}\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    if !head_only && !body.is_empty() {
        stream.write_all(body).await?;
    }
    stream.flush().await
}

// ---------------------------------------------------------------------------
// Parsing & Validation Helpers
// ---------------------------------------------------------------------------

fn arg_str<'a>(args: &'a [Value], idx: usize, name: &str) -> Result<&'a str, String> {
    args.get(idx)
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("Missing string argument `{name}`."))
}

pub fn safe_path(path: &str) -> Result<&str, String> {
    if path.is_empty()
        || path.len() > 240
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains('\0')
        || path.split('/').any(|seg| {
            seg.is_empty() || seg == "." || seg == ".." || seg.eq_ignore_ascii_case(".git")
        })
    {
        return Err(
            "Use a relative file path outside .git, without .. or empty segments.".to_owned(),
        );
    }
    Ok(path)
}

fn percent_decode_query_value(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn decode_strict_utf8(bytes: &[u8]) -> Result<String, String> {
    if bytes.contains(&0) {
        return Err(
            "Binary files are preserved in backups but cannot be edited or merged in the text tools."
                .to_owned(),
        );
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| {
        "Binary files are preserved in backups but cannot be edited or merged in the text tools."
            .to_owned()
    })
}

fn decode_text_or_binary_placeholder(bytes: &[u8]) -> String {
    if bytes.contains(&0) {
        return "[Binary file — export to inspect]".to_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => "[Binary file — export to inspect]".to_owned(),
    }
}

fn parse_git_log_records(raw: &str) -> Vec<CommitDto> {
    let mut commits = Vec::new();
    for rec in raw.split('\x1e') {
        let trimmed = rec.trim_start_matches('\n');
        if trimmed.is_empty() {
            continue;
        }
        let mut fields = trimmed.splitn(5, '\x1f');
        let (Some(oid), Some(parents_str), Some(author), Some(time_str), Some(message)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            continue;
        };
        let oid = oid.trim();
        if oid.is_empty() {
            continue;
        }
        let parents = parents_str
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        let time = time_str.trim().parse::<i64>().unwrap_or(0);
        commits.push(CommitDto {
            oid: oid.to_owned(),
            message: message.trim().to_owned(),
            parents,
            author: author.to_owned(),
            time,
            mcs: None,
        });
    }
    commits
}

fn parse_cat_file_batch(raw: &[u8]) -> Vec<Option<Vec<u8>>> {
    let mut results = Vec::new();
    let mut i = 0usize;
    while i < raw.len() {
        let Some(nl_rel) = raw[i..].iter().position(|&b| b == b'\n') else {
            break;
        };
        let header = String::from_utf8_lossy(&raw[i..i + nl_rel]);
        i += nl_rel + 1;
        let parts: Vec<&str> = header.split_whitespace().collect();
        if parts.len() >= 3 && parts[1] != "missing" {
            if let Ok(size) = parts[2].parse::<usize>() {
                if i + size <= raw.len() {
                    results.push(Some(raw[i..i + size].to_vec()));
                    i += size;
                    if i < raw.len() && raw[i] == b'\n' {
                        i += 1;
                    }
                    continue;
                }
            }
        }
        results.push(None);
    }
    results
}

pub fn parse_mcs_header(text: &str) -> Option<McsMetadata> {
    let mut fields: BTreeMap<String, String> = BTreeMap::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if idx == 0 && trimmed.starts_with("#!") {
            continue;
        }
        let Some(rest) = trimmed.strip_prefix('#') else {
            break;
        };
        let rest = rest.trim_start();
        if let Some(after_mcs) = rest.strip_prefix("mcs:") {
            let mut parts = after_mcs.splitn(2, char::is_whitespace);
            if let (Some(key), Some(val)) = (parts.next(), parts.next()) {
                let k = key.trim().to_ascii_lowercase();
                let v = val.trim().to_owned();
                if !k.is_empty() && !v.is_empty() {
                    fields.insert(k, v);
                }
            }
        }
    }

    let parse_num = |k: &str| -> Option<f64> {
        fields
            .get(k)
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|n| n.is_finite())
    };

    let baseline_cost = parse_num("baseline-cost");
    let body_cost = parse_num("body-cost");
    let residual_cost = parse_num("residual-cost");
    let total_cost = parse_num("total-cost");
    let mut ratio = parse_num("ratio");
    if ratio.is_none() {
        if let (Some(base), Some(total)) = (baseline_cost, total_cost) {
            if base > 0.0 {
                ratio = Some(total / base);
            }
        }
    }
    let ratio = ratio?;
    let compression_pct = (1.0 - ratio) * 100.0;
    Some(McsMetadata {
        ratio,
        compression_pct,
        baseline_cost,
        body_cost,
        residual_cost,
        total_cost,
        metric: fields.get("metric").cloned(),
        tools: fields.get("tools").cloned(),
        model: fields.get("model").cloned(),
    })
}

pub fn parse_porcelain_status_z(raw: &[u8]) -> Vec<StatusEntry> {
    let mut entries = Vec::new();
    let mut parts = raw.split(|&b| b == 0).peekable();
    while let Some(rec) = parts.next() {
        if rec.len() < 4 {
            continue;
        }
        let x = rec[0] as char;
        let y = rec[1] as char;
        let Ok(path) = std::str::from_utf8(&rec[3..]) else {
            continue;
        };
        // Renames/copies emit an extra NUL-terminated original path.
        if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            let _ = parts.next();
        }
        let (head, work, stage) = match (x, y) {
            ('?', '?') => (0, 2, 0),
            ('A', ' ') => (0, 2, 2),
            ('A', 'M') => (0, 2, 3),
            ('A', 'D') => (0, 0, 3),
            (' ', 'M') => (1, 2, 1),
            ('M', ' ') => (1, 2, 2),
            ('M', 'M') => (1, 2, 3),
            (' ', 'D') => (1, 0, 1),
            ('D', ' ') => (1, 0, 0),
            ('M', 'D') => (1, 0, 2),
            ('R', ' ') | ('C', ' ') => (0, 2, 2),
            ('R', 'M') | ('C', 'M') => (0, 2, 3),
            _ => (1, 2, 1),
        };
        entries.push(StatusEntry {
            path: path.to_owned(),
            head,
            work,
            stage,
        });
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    entries
}

fn parse_diff_tree_name_status_z(raw: &[u8]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut parts = raw.split(|&b| b == 0);
    while let Some(status_bytes) = parts.next() {
        if status_bytes.is_empty() {
            continue;
        }
        let status = String::from_utf8_lossy(status_bytes);
        let first = status.chars().next().unwrap_or('M');
        if matches!(first, 'R' | 'C') {
            let _old = parts.next();
            if let Some(new_p) = parts.next() {
                if let Ok(s) = std::str::from_utf8(new_p) {
                    if !s.is_empty() {
                        paths.push(s.to_owned());
                    }
                }
            }
        } else if let Some(p) = parts.next() {
            if let Ok(s) = std::str::from_utf8(p) {
                if !s.is_empty() {
                    paths.push(s.to_owned());
                }
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

pub fn parse_blame_porcelain(raw: &str) -> Vec<BlameLineDto> {
    #[derive(Default, Clone)]
    struct CommitMeta {
        author: String,
        time: i64,
        summary: String,
    }

    let mut metas: HashMap<String, CommitMeta> = HashMap::new();
    let mut lines_out = Vec::new();
    let mut cur_oid = String::new();
    let mut cur_final_line: usize = 0;

    for raw_line in raw.lines() {
        if raw_line.starts_with('\t') {
            let is_uncommitted = cur_oid.chars().all(|c| c == '0') && !cur_oid.is_empty();
            let meta = metas.get(&cur_oid).cloned().unwrap_or_default();
            lines_out.push(BlameLineDto {
                line: cur_final_line,
                oid: if is_uncommitted {
                    String::new()
                } else {
                    cur_oid.clone()
                },
                author: if is_uncommitted {
                    "Not Committed Yet".to_owned()
                } else if meta.author.is_empty() {
                    "Unknown".to_owned()
                } else {
                    meta.author
                },
                time: if is_uncommitted { 0 } else { meta.time },
                message: if is_uncommitted {
                    "Uncommitted local change".to_owned()
                } else {
                    meta.summary
                },
                uncommitted: if is_uncommitted { Some(true) } else { None },
            });
            continue;
        }

        let parts: Vec<&str> = raw_line.split_whitespace().collect();
        if parts.len() >= 3
            && parts[0].len() == 40
            && parts[0].chars().all(|c| c.is_ascii_hexdigit())
            && parts[1].parse::<usize>().is_ok()
            && parts[2].parse::<usize>().is_ok()
        {
            cur_oid = parts[0].to_owned();
            cur_final_line = parts[2].parse::<usize>().unwrap_or(0);
            metas.entry(cur_oid.clone()).or_default();
            continue;
        }

        if let Some(meta) = metas.get_mut(&cur_oid) {
            if let Some(val) = raw_line.strip_prefix("author ") {
                meta.author = val.to_owned();
            } else if let Some(val) = raw_line.strip_prefix("author-time ") {
                meta.time = val.trim().parse::<i64>().unwrap_or(0);
            } else if let Some(val) = raw_line.strip_prefix("summary ") {
                meta.summary = val.to_owned();
            }
        }
    }

    lines_out
}

fn split_blame_line_count(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let normalized = text.replace("\r\n", "\n");
    let mut parts: Vec<&str> = normalized.split('\n').collect();
    if parts.len() > 1 && parts.last() == Some(&"") {
        parts.pop();
    }
    parts.len()
}

pub fn normalize_review_session_name(raw: &str) -> Result<String, String> {
    let mut name = raw.trim();
    if let Some(rest) = name.strip_prefix(REVIEW_NOTES_PREFIX) {
        name = rest;
    } else if let Some(rest) = name.strip_prefix("review/") {
        name = rest;
    }
    if let Some(rest) = name.strip_suffix(REVIEW_NOTE_SUFFIX) {
        name = rest;
    }
    let name = name.trim();
    if name.is_empty() {
        return Err("Enter a name for the review session.".to_owned());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        || name.starts_with('.')
        || name.ends_with('.')
        || name.contains("..")
        || name.ends_with(".lock")
    {
        return Err(
            "Use letters, numbers, hyphens, underscores, or dots for the review session name."
                .to_owned(),
        );
    }
    Ok(name.to_owned())
}

fn review_session_ref(session: &str) -> String {
    format!("{REVIEW_NOTES_PREFIX}{session}{REVIEW_NOTE_SUFFIX}")
}

fn parse_review_note_payload(
    raw: &str,
    fallback_session: &str,
    fallback_commit: &str,
) -> Vec<ReviewCommentDto> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let list = if let Some(arr) = val.as_array() {
        arr
    } else if let Some(arr) = val.get("comments").and_then(|v| v.as_array()) {
        arr
    } else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for item in list {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let path = obj
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let body = obj
            .get("body")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        if path.is_empty() || body.trim().is_empty() {
            continue;
        }
        let start_line = obj
            .get("startLine")
            .and_then(|v| v.as_u64())
            .unwrap_or(1)
            .max(1) as u32;
        let start_column = obj
            .get("startColumn")
            .and_then(|v| v.as_u64())
            .unwrap_or(1)
            .max(1) as u32;
        let end_line = obj
            .get("endLine")
            .and_then(|v| v.as_u64())
            .unwrap_or(start_line as u64)
            .max(start_line as u64) as u32;
        let end_column = obj
            .get("endColumn")
            .and_then(|v| v.as_u64())
            .unwrap_or(start_column as u64)
            .max(1) as u32;
        let side = match obj.get("side").and_then(|v| v.as_str()) {
            Some("original") => "original".to_owned(),
            _ => "modified".to_owned(),
        };
        let id = obj
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                format!(
                    "{fallback_session}-{fallback_commit}-{path}-{start_line}-{}",
                    out.len()
                )
            });
        let session = obj
            .get("session")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_session)
            .to_owned();
        let commit_oid = obj
            .get("commitOid")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_commit)
            .to_owned();
        let author = obj
            .get("author")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("GitScope User")
            .to_owned();
        let created_at = obj.get("createdAt").and_then(|v| v.as_u64()).unwrap_or(0);
        let updated_at = obj.get("updatedAt").and_then(|v| v.as_u64());
        let selected_text = obj
            .get("selectedText")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned);

        out.push(ReviewCommentDto {
            id,
            session,
            commit_oid,
            path,
            start_line,
            start_column,
            end_line,
            end_column,
            side,
            selected_text,
            body,
            author,
            created_at,
            updated_at,
        });
    }
    out
}

fn serialize_review_note_payload(
    session: &str,
    commit_oid: &str,
    comments: &[ReviewCommentDto],
) -> String {
    let payload = ReviewSessionNotePayload {
        version: 1,
        session: session.to_owned(),
        commit_oid: commit_oid.to_owned(),
        comments: comments.to_vec(),
    };
    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_owned())
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn generate_comment_id(now: u64) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("c-{now:x}-{seq:x}")
}

fn tokenize_command(input: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut in_token = false;

    for ch in input.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            None => match ch {
                '"' | '\'' => {
                    quote = Some(ch);
                    in_token = true;
                }
                c if c.is_whitespace() => {
                    if in_token {
                        tokens.push(std::mem::take(&mut cur));
                        in_token = false;
                    }
                }
                c => {
                    cur.push(c);
                    in_token = true;
                }
            },
        }
    }
    if quote.is_some() {
        return Err("Unclosed quote".to_owned());
    }
    if in_token {
        tokens.push(cur);
    }
    Ok(tokens)
}

fn guess_mime(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".html") || lower.ends_with(".htm") {
        "text/html; charset=utf-8"
    } else if lower.ends_with(".js") || lower.ends_with(".mjs") {
        "application/javascript; charset=utf-8"
    } else if lower.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if lower.ends_with(".json") || lower.ends_with(".webmanifest") {
        "application/json; charset=utf-8"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".ico") {
        "image/x-icon"
    } else if lower.ends_with(".woff2") {
        "font/woff2"
    } else if lower.ends_with(".woff") {
        "font/woff"
    } else if lower.ends_with(".ttf") {
        "font/ttf"
    } else if lower.ends_with(".wasm") {
        "application/wasm"
    } else {
        "application/octet-stream"
    }
}


#[cfg(test)]
mod submodule_tests {
    use super::*;

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git command failed to spawn");
        assert!(
            out.status.success(),
            "git {:?} in {:?} failed:\nstdout: {}\nstderr: {}",
            args,
            dir,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn init_repo(dir: &Path, initial_file: &str, msg: &str) -> String {
        std::fs::create_dir_all(dir).unwrap();
        run_git(dir, &["init", "-b", "main"]);
        run_git(dir, &["config", "user.name", "Test User"]);
        run_git(dir, &["config", "user.email", "test@example.com"]);
        std::fs::write(dir.join(initial_file), format!("{msg}\n")).unwrap();
        run_git(dir, &["add", "."]);
        run_git(dir, &["commit", "-m", msg]);
        run_git(dir, &["rev-parse", "HEAD"])
    }

    #[test]
    fn nested_submodules_ancestors_and_switch_repo() {
        let tmp = std::env::temp_dir().join(format!(
            "gitscope-nested-submodules-{}",
            now_millis()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let leaf_src = tmp.join("leaf-src");
        let leaf_oid = init_repo(&leaf_src, "leaf.txt", "Initial leaf commit");

        let mid_src = tmp.join("mid-src");
        init_repo(&mid_src, "mid.txt", "Initial mid commit");
        run_git(
            &mid_src,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                leaf_src.to_str().unwrap(),
                "leaf",
            ],
        );
        run_git(&mid_src, &["commit", "-m", "Add leaf submodule"]);
        let mid_oid = run_git(&mid_src, &["rev-parse", "HEAD"]);

        let root_dir = tmp.join("root");
        init_repo(&root_dir, "root.txt", "Initial root commit");
        run_git(
            &root_dir,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                mid_src.to_str().unwrap(),
                "mid",
            ],
        );
        run_git(&root_dir, &["commit", "-m", "Add mid submodule"]);
        run_git(
            &root_dir,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "update",
                "--init",
                "--recursive",
            ],
        );

        // 1. From root: listSubmodules discovers mid (depth 0) and mid/leaf (depth 1)
        let root_repo = ScopeRepo::new(root_dir.clone(), 100);
        let root_snap = root_repo.list_submodules().expect("list_submodules at root");
        assert!(root_snap.has_gitmodules);
        assert!(root_snap.ancestors.is_empty());
        assert_eq!(root_snap.submodules.len(), 2);

        let mid = root_snap
            .submodules
            .iter()
            .find(|s| s.full_path == "mid")
            .expect("mid submodule");
        assert_eq!(mid.depth, 0);
        assert_eq!(mid.nested_count, Some(1));
        assert_eq!(mid.recorded_oid.as_deref(), Some(mid_oid.as_str()));
        assert_eq!(mid.checked_out_oid.as_deref(), Some(mid_oid.as_str()));
        assert_eq!(mid.status, "clean");

        let leaf = root_snap
            .submodules
            .iter()
            .find(|s| s.full_path == "mid/leaf")
            .expect("mid/leaf submodule");
        assert_eq!(leaf.depth, 1);
        assert_eq!(leaf.parent_path.as_deref(), Some("mid"));
        assert_eq!(leaf.recorded_oid.as_deref(), Some(leaf_oid.as_str()));
        assert_eq!(leaf.checked_out_oid.as_deref(), Some(leaf_oid.as_str()));
        assert_eq!(leaf.status, "clean");

        // submoduleLog on nested mid/leaf
        let leaf_log = root_repo
            .submodule_log("mid/leaf", 10)
            .expect("submodule_log mid/leaf");
        assert_eq!(leaf_log.commits.len(), 1);
        assert_eq!(leaf_log.commits[0].oid, leaf_oid);

        // Terminal git submodule status --recursive
        let term = root_repo
            .terminal("git submodule status --recursive")
            .expect("terminal submodule status");
        assert!(term.contains("mid"));
        assert!(term.contains("mid/leaf"));

        // 2. From inside deepest nested submodule (`root/mid/leaf`): sees BOTH ancestors
        let leaf_work = root_dir.join("mid").join("leaf");
        let leaf_repo = ScopeRepo::new(leaf_work.clone(), 100);
        let leaf_snap = leaf_repo
            .list_submodules()
            .expect("list_submodules inside leaf");
        assert_eq!(leaf_snap.ancestors.len(), 2);
        assert_eq!(leaf_snap.ancestors[0].depth, 1);
        assert_eq!(leaf_snap.ancestors[0].name, "mid");
        assert_eq!(leaf_snap.ancestors[0].relative_path, "leaf");
        assert_eq!(
            leaf_snap.ancestors[0].recorded_oid.as_deref(),
            Some(leaf_oid.as_str())
        );

        assert_eq!(leaf_snap.ancestors[1].depth, 2);
        assert_eq!(leaf_snap.ancestors[1].name, "root");
        assert_eq!(leaf_snap.ancestors[1].relative_path, "mid/leaf");
        assert_eq!(
            leaf_snap.ancestors[1].recorded_oid.as_deref(),
            Some(mid_oid.as_str())
        );

        // 3. switchRepo upward to root and back down to mid/leaf
        let switched_to_root = leaf_repo
            .switch_repo(&leaf_snap.ancestors[1].repo_path)
            .expect("switch to root ancestor");
        assert_eq!(switched_to_root.name, "root");

        let switched_back = leaf_repo
            .switch_repo(leaf.repo_path.as_deref().unwrap())
            .expect("switch down to mid/leaf");
        assert_eq!(switched_back.name, "leaf");

        // Switching to an unrelated directory outside the hierarchy must be rejected
        assert!(leaf_repo.switch_repo(tmp.to_str().unwrap()).is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
