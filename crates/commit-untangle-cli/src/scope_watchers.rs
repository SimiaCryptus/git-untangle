use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

use serde::{Deserialize, Serialize};
use toml_edit::Document;

use crate::scope::ScopeRepo;

const WATCHERS_DIR_ENV: &str = "GIT_WATCHERS_DIR";
const WATCHER_BIN_ENV: &str = "GIT_FS_WATCHER_BIN";
const GIT_WATCH_BIN_ENV: &str = "GIT_WATCH_BIN";
const METADATA_FILE: &str = "watcher.toml";
const PID_FILE: &str = "watcher.pid";
const LOG_FILE: &str = "watcher.log";
const MIRROR_DIR_NAME: &str = "mirror";

// ---------------------------------------------------------------------------
// DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatcherMirrorStatusDto {
    pub exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_oid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_short_oid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_timestamp: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_message: Option<String>,
    pub commit_count: u64,
    pub git_dir_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatcherEntryDto {
    pub id: String,
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub is_current_repo: bool,
    pub repo_root: String,
    pub repo_name: String,
    pub source_branch: String,
    pub watch_branch: String,
    pub is_remote: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_name: Option<String>,
    pub push_target: String,
    pub mirror_dir: String,
    pub log_file: String,
    pub pid_file: String,
    pub started_at: u64,
    pub log_bytes: u64,
    pub mirror: WatcherMirrorStatusDto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchersSnapshotDto {
    pub supported: bool,
    pub watchers_dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watcher_bin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_watch_bin: Option<String>,
    pub repo_path: String,
    pub repo_name: String,
    pub current_branch: String,
    pub remotes: Vec<String>,
    pub watchers: Vec<WatcherEntryDto>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartWatcherRequest {
    pub watch_branch: String,
    #[serde(default)]
    pub remote_name: Option<String>,
    #[serde(default)]
    pub debounce: Option<String>,
    #[serde(default)]
    pub max_wait: Option<String>,
    #[serde(default)]
    pub min_interval: Option<String>,
    #[serde(default)]
    pub max_file_size: Option<String>,
    #[serde(default)]
    pub excludes: Vec<String>,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestartWatcherRequest {
    #[serde(default)]
    pub debounce: Option<String>,
    #[serde(default)]
    pub max_wait: Option<String>,
    #[serde(default)]
    pub min_interval: Option<String>,
    #[serde(default)]
    pub max_file_size: Option<String>,
    #[serde(default)]
    pub excludes: Vec<String>,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatcherActionResponseDto {
    pub ok: bool,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    pub snapshot: WatchersSnapshotDto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatcherLogsResponseDto {
    pub id: String,
    pub log_file: String,
    pub exists: bool,
    pub lines: Vec<String>,
    pub total_lines: usize,
    pub size_bytes: u64,
}

// ---------------------------------------------------------------------------
// Internal metadata record parsed from ~/.git-watchers/<id>/watcher.toml
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct WatcherRecord {
    id: String,
    repo_root: PathBuf,
    source_branch: String,
    watch_branch: String,
    is_remote: bool,
    remote_name: Option<String>,
    push_target: String,
    mirror_dir: PathBuf,
    log_file: PathBuf,
    pid_file: PathBuf,
    started_at: u64,
}

fn parse_watcher_toml(raw: &str, fallback_dir: &Path) -> Option<WatcherRecord> {
    let doc = raw.parse::<Document>().ok()?;
    let str_field = |k: &str| doc.get(k).and_then(|v| v.as_str()).map(|s| s.to_owned());

    let id = str_field("id").unwrap_or_else(|| {
        fallback_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("watcher")
            .to_owned()
    });
    let repo_root = PathBuf::from(str_field("repo_root")?);
    let source_branch = str_field("source_branch").unwrap_or_else(|| "HEAD".to_owned());
    let watch_branch = str_field("watch_branch")?;
    let is_remote = doc
        .get("is_remote")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let remote_name = str_field("remote_name").filter(|s| !s.trim().is_empty());
    let push_target =
        str_field("push_target").unwrap_or_else(|| repo_root.to_string_lossy().into_owned());
    let mirror_dir = str_field("mirror_dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| fallback_dir.join(MIRROR_DIR_NAME));
    let log_file = str_field("log_file")
        .map(PathBuf::from)
        .unwrap_or_else(|| fallback_dir.join(LOG_FILE));
    let pid_file = str_field("pid_file")
        .map(PathBuf::from)
        .unwrap_or_else(|| fallback_dir.join(PID_FILE));
    let started_at = doc
        .get("started_at")
        .and_then(|v| v.as_integer())
        .and_then(|n| u64::try_from(n).ok())
        .unwrap_or(0);

    Some(WatcherRecord {
        id,
        repo_root,
        source_branch,
        watch_branch,
        is_remote,
        remote_name,
        push_target,
        mirror_dir,
        log_file,
        pid_file,
        started_at,
    })
}

// ---------------------------------------------------------------------------
// Manager
// ---------------------------------------------------------------------------

pub struct ScopeWatcherManager {
    repo: Arc<ScopeRepo>,
    watchers_dir_override: Option<PathBuf>,
    watcher_bin_override: Option<PathBuf>,
    git_watch_bin_override: Option<PathBuf>,
}

impl ScopeWatcherManager {
    pub fn new(repo: Arc<ScopeRepo>) -> Self {
        Self {
            repo,
            watchers_dir_override: None,
            watcher_bin_override: None,
            git_watch_bin_override: None,
        }
    }

    pub fn with_watchers_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.watchers_dir_override = Some(dir.into());
        self
    }

    pub fn with_watcher_bin(mut self, bin: impl Into<PathBuf>) -> Self {
        self.watcher_bin_override = Some(bin.into());
        self
    }

    pub fn with_git_watch_bin(mut self, bin: impl Into<PathBuf>) -> Self {
        self.git_watch_bin_override = Some(bin.into());
        self
    }

    pub fn is_supported() -> bool {
        cfg!(target_os = "linux")
    }

    pub fn resolve_watchers_dir(&self) -> Result<PathBuf, String> {
        if let Some(ref dir) = self.watchers_dir_override {
            return Ok(dir.clone());
        }
        if let Ok(env_dir) = env::var(WATCHERS_DIR_ENV) {
            if !env_dir.trim().is_empty() {
                return Ok(PathBuf::from(env_dir));
            }
        }
        if let Some(home) = xdg_home::home_dir() {
            return Ok(home.join(".git-watchers"));
        }
        env::var("HOME")
            .map(|h| PathBuf::from(h).join(".git-watchers"))
            .map_err(|_| "HOME environment variable is not set".to_owned())
    }

    fn find_binary(
        &self,
        override_path: Option<&Path>,
        env_var: &str,
        name: &str,
    ) -> Option<PathBuf> {
        if let Some(p) = override_path {
            if p.is_file() {
                return Some(p.to_path_buf());
            }
        }
        if let Ok(p) = env::var(env_var) {
            let pb = PathBuf::from(p.trim());
            if pb.is_file() {
                return Some(pb);
            }
        }
        if let Ok(exe) = env::current_exe() {
            if let Some(dir) = exe.parent() {
                let sibling = dir.join(name);
                if sibling.is_file() {
                    return Some(sibling);
                }
            }
        }
        if let Ok(path_var) = env::var("PATH") {
            for dir in env::split_paths(&path_var) {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    pub fn resolve_watcher_bin(&self) -> Option<PathBuf> {
        self.find_binary(
            self.watcher_bin_override.as_deref(),
            WATCHER_BIN_ENV,
            "git-fs-watcher",
        )
    }

    pub fn resolve_git_watch_bin(&self) -> Option<PathBuf> {
        self.find_binary(
            self.git_watch_bin_override.as_deref(),
            GIT_WATCH_BIN_ENV,
            "git-watch",
        )
    }

    pub fn snapshot(&self) -> Result<WatchersSnapshotDto, String> {
        let watchers_root = self.resolve_watchers_dir()?;
        let active_repo = self.repo.toplevel();
        let active_repo_canon =
            fs::canonicalize(&active_repo).unwrap_or_else(|_| active_repo.clone());
        let current_branch = current_git_branch(&active_repo);
        let remotes = list_git_remotes(&active_repo);
        let records = self.load_all_records(&watchers_root)?;

        let mut watchers: Vec<WatcherEntryDto> = records
            .into_iter()
            .map(|rec| {
                let live_pid = read_live_pid(&rec.pid_file);
                let running = live_pid.is_some();
                let rec_canon =
                    fs::canonicalize(&rec.repo_root).unwrap_or_else(|_| rec.repo_root.clone());
                let is_current_repo = rec_canon == active_repo_canon;
                let repo_name = rec
                    .repo_root
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("repository")
                    .to_owned();
                let log_bytes = fs::metadata(&rec.log_file).map(|m| m.len()).unwrap_or(0);
                let mirror = inspect_mirror_status(&rec.mirror_dir);

                WatcherEntryDto {
                    id: rec.id,
                    running,
                    pid: live_pid,
                    is_current_repo,
                    repo_root: rec.repo_root.display().to_string(),
                    repo_name,
                    source_branch: rec.source_branch,
                    watch_branch: rec.watch_branch,
                    is_remote: rec.is_remote,
                    remote_name: rec.remote_name,
                    push_target: rec.push_target,
                    mirror_dir: rec.mirror_dir.display().to_string(),
                    log_file: rec.log_file.display().to_string(),
                    pid_file: rec.pid_file.display().to_string(),
                    started_at: rec.started_at,
                    log_bytes,
                    mirror,
                }
            })
            .collect();

        // Sort: current repo first, then running first, then newest started_at first, then id.
        watchers.sort_by(|a, b| {
            b.is_current_repo
                .cmp(&a.is_current_repo)
                .then_with(|| b.running.cmp(&a.running))
                .then_with(|| b.started_at.cmp(&a.started_at))
                .then_with(|| a.id.cmp(&b.id))
        });

        Ok(WatchersSnapshotDto {
            supported: Self::is_supported(),
            watchers_dir: watchers_root.display().to_string(),
            watcher_bin: self.resolve_watcher_bin().map(|p| p.display().to_string()),
            git_watch_bin: self
                .resolve_git_watch_bin()
                .map(|p| p.display().to_string()),
            repo_path: active_repo.display().to_string(),
            repo_name: self.repo.repo_name(),
            current_branch,
            remotes,
            watchers,
        })
    }

    pub fn start_watcher(
        &self,
        req: StartWatcherRequest,
    ) -> Result<WatcherActionResponseDto, String> {
        if !Self::is_supported() {
            return Err(
                "git-fs-watcher is only supported on Linux (requires inotify and hardlinks)"
                    .to_owned(),
            );
        }
        let watch_branch = req.watch_branch.trim().to_owned();
        if watch_branch.is_empty() {
            return Err("watchBranch must not be empty".to_owned());
        }
        let repo_root = self.repo.toplevel();
        let output = self.invoke_git_watch_start(
            &repo_root,
            req.remote_name.as_deref(),
            &watch_branch,
            req.debounce.as_deref(),
            req.max_wait.as_deref(),
            req.min_interval.as_deref(),
            req.max_file_size.as_deref(),
            &req.excludes,
            req.force,
        )?;
        let snapshot = self.snapshot()?;
        Ok(WatcherActionResponseDto {
            ok: true,
            message: format!("Started watcher targeting branch `{watch_branch}`"),
            output: Some(output),
            snapshot,
        })
    }

    pub fn restart_watcher(
        &self,
        id: &str,
        req: RestartWatcherRequest,
    ) -> Result<WatcherActionResponseDto, String> {
        if !Self::is_supported() {
            return Err("git-fs-watcher is only supported on Linux".to_owned());
        }
        let record = self.find_record(id)?;
        if let Some(pid) = read_live_pid(&record.pid_file) {
            return Err(format!("watcher `{id}` is already running (pid {pid})"));
        }
        if !record.repo_root.is_dir() {
            return Err(format!(
                "repository directory no longer exists: {}",
                record.repo_root.display()
            ));
        }
        let output = self.invoke_git_watch_start(
            &record.repo_root,
            record.remote_name.as_deref(),
            &record.watch_branch,
            req.debounce.as_deref(),
            req.max_wait.as_deref(),
            req.min_interval.as_deref(),
            req.max_file_size.as_deref(),
            &req.excludes,
            req.force,
        )?;
        let snapshot = self.snapshot()?;
        Ok(WatcherActionResponseDto {
            ok: true,
            message: format!("Restarted watcher `{id}`"),
            output: Some(output),
            snapshot,
        })
    }

    pub fn stop_watcher(&self, id: &str) -> Result<WatcherActionResponseDto, String> {
        let record = self.find_record(id)?;
        let Some(pid) = read_live_pid(&record.pid_file) else {
            if record.pid_file.exists() {
                let _ = fs::remove_file(&record.pid_file);
            }
            let snapshot = self.snapshot()?;
            return Ok(WatcherActionResponseDto {
                ok: true,
                message: format!("Watcher `{id}` was already stopped"),
                output: None,
                snapshot,
            });
        };

        stop_process(pid)?;
        let _ = fs::remove_file(&record.pid_file);
        let snapshot = self.snapshot()?;
        Ok(WatcherActionResponseDto {
            ok: true,
            message: format!("Stopped watcher `{id}` (pid {pid})"),
            output: None,
            snapshot,
        })
    }

    pub fn flush_watcher(&self, id: &str) -> Result<WatcherActionResponseDto, String> {
        let record = self.find_record(id)?;
        let Some(pid) = read_live_pid(&record.pid_file) else {
            return Err(format!(
                "watcher `{id}` is not running; use Sync Once for stopped watchers"
            ));
        };
        send_sigusr1(pid)?;
        // Brief pause so the daemon can flush before we re-snapshot mirror status.
        thread::sleep(Duration::from_millis(250));
        let snapshot = self.snapshot()?;
        Ok(WatcherActionResponseDto {
            ok: true,
            message: format!("Sent flush signal (SIGUSR1) to watcher `{id}` (pid {pid})"),
            output: None,
            snapshot,
        })
    }

    pub fn sync_watcher(&self, id: &str) -> Result<WatcherActionResponseDto, String> {
        if !Self::is_supported() {
            return Err("git-fs-watcher is only supported on Linux".to_owned());
        }
        let record = self.find_record(id)?;
        if let Some(pid) = read_live_pid(&record.pid_file) {
            return Err(format!(
                "watcher `{id}` is currently running (pid {pid}); use Flush instead of one-shot Sync"
            ));
        }
        let watcher_bin = self.resolve_watcher_bin().ok_or_else(|| {
            "could not find `git-fs-watcher` binary in PATH or next to `git-scope`".to_owned()
        })?;
        let mut cmd = Command::new(&watcher_bin);
        cmd.args([
            "sync",
            "--source",
            &record.repo_root.to_string_lossy(),
            "--mirror",
            &record.mirror_dir.to_string_lossy(),
            "--push-remote",
            &record.push_target,
            "--push-branch",
            &record.watch_branch,
        ]);
        let out = cmd
            .output()
            .map_err(|e| format!("failed to run `{}`: {e}", watcher_bin.display()))?;
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        if !out.status.success() {
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(format!("git-fs-watcher sync failed: {detail}"));
        }
        let combined = [stdout, stderr]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let snapshot = self.snapshot()?;
        Ok(WatcherActionResponseDto {
            ok: true,
            message: format!("Synced watcher `{id}`"),
            output: if combined.is_empty() {
                None
            } else {
                Some(combined)
            },
            snapshot,
        })
    }

    pub fn delete_watcher(&self, id: &str) -> Result<WatcherActionResponseDto, String> {
        validate_watcher_id(id)?;
        let watchers_root = self.resolve_watchers_dir()?;
        let watcher_dir = watchers_root.join(id);
        if !watcher_dir.is_dir() {
            return Err(format!("watcher `{id}` not found"));
        }
        let pid_file = watcher_dir.join(PID_FILE);
        if let Some(pid) = read_live_pid(&pid_file) {
            return Err(format!(
                "watcher `{id}` is still running (pid {pid}); stop it before deleting"
            ));
        }
        fs::remove_dir_all(&watcher_dir).map_err(|e| {
            format!(
                "failed to remove watcher directory {}: {e}",
                watcher_dir.display()
            )
        })?;
        let snapshot = self.snapshot()?;
        Ok(WatcherActionResponseDto {
            ok: true,
            message: format!("Removed watcher `{id}` and its mirror directory"),
            output: None,
            snapshot,
        })
    }

    pub fn read_logs(&self, id: &str, max_lines: usize) -> Result<WatcherLogsResponseDto, String> {
        let record = self.find_record(id)?;
        let clamped = max_lines.clamp(10, 2000);
        if !record.log_file.is_file() {
            return Ok(WatcherLogsResponseDto {
                id: record.id,
                log_file: record.log_file.display().to_string(),
                exists: false,
                lines: Vec::new(),
                total_lines: 0,
                size_bytes: 0,
            });
        }
        let size_bytes = fs::metadata(&record.log_file).map(|m| m.len()).unwrap_or(0);
        let raw = fs::read_to_string(&record.log_file)
            .map_err(|e| format!("failed to read log {}: {e}", record.log_file.display()))?;
        let all_lines: Vec<String> = raw.lines().map(strip_ansi_escapes).collect();
        let total_lines = all_lines.len();
        let start = total_lines.saturating_sub(clamped);
        Ok(WatcherLogsResponseDto {
            id: record.id,
            log_file: record.log_file.display().to_string(),
            exists: true,
            lines: all_lines[start..].to_vec(),
            total_lines,
            size_bytes,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke_git_watch_start(
        &self,
        repo_root: &Path,
        remote_name: Option<&str>,
        watch_branch: &str,
        debounce: Option<&str>,
        max_wait: Option<&str>,
        min_interval: Option<&str>,
        max_file_size: Option<&str>,
        excludes: &[String],
        force: bool,
    ) -> Result<String, String> {
        let git_watch_bin = self.resolve_git_watch_bin().ok_or_else(|| {
            "could not find `git-watch` binary in PATH or next to `git-scope` (build/install git-fs-watcher first)".to_owned()
        })?;
        let watchers_root = self.resolve_watchers_dir()?;

        let mut cmd = Command::new(&git_watch_bin);
        cmd.current_dir(repo_root);
        cmd.arg("--watchers-dir").arg(&watchers_root);

        if let Some(watcher_bin) = self.resolve_watcher_bin() {
            cmd.env(WATCHER_BIN_ENV, watcher_bin);
        }

        if let Some(v) = debounce.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.args(["--debounce", v]);
        }
        if let Some(v) = max_wait.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.args(["--max-wait", v]);
        }
        if let Some(v) = min_interval.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.args(["--min-interval", v]);
        }
        if let Some(v) = max_file_size.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.args(["--max-file-size", v]);
        }
        for pat in excludes {
            let trimmed = pat.trim();
            if !trimmed.is_empty() {
                cmd.args(["--exclude", trimmed]);
            }
        }
        if force {
            cmd.arg("--force");
        }
        if let Some(remote) = remote_name.map(str::trim).filter(|s| !s.is_empty()) {
            cmd.arg(remote);
        }
        cmd.arg(watch_branch);

        let out = cmd
            .output()
            .map_err(|e| format!("failed to launch `{}`: {e}", git_watch_bin.display()))?;
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        if !out.status.success() {
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(detail.trim_start_matches("error: ").to_owned());
        }
        Ok(stdout)
    }

    fn load_all_records(&self, watchers_root: &Path) -> Result<Vec<WatcherRecord>, String> {
        if !watchers_root.exists() {
            return Ok(Vec::new());
        }
        let entries = fs::read_dir(watchers_root).map_err(|e| {
            format!(
                "failed to read watchers directory {}: {e}",
                watchers_root.display()
            )
        })?;
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let meta_path = path.join(METADATA_FILE);
            if !meta_path.is_file() {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&meta_path) else {
                continue;
            };
            if let Some(rec) = parse_watcher_toml(&raw, &path) {
                out.push(rec);
            }
        }
        Ok(out)
    }

    fn find_record(&self, id: &str) -> Result<WatcherRecord, String> {
        validate_watcher_id(id)?;
        let watchers_root = self.resolve_watchers_dir()?;
        let dir = watchers_root.join(id);
        let meta_path = dir.join(METADATA_FILE);
        if !meta_path.is_file() {
            return Err(format!("watcher `{id}` not found"));
        }
        let raw = fs::read_to_string(&meta_path)
            .map_err(|e| format!("failed to read metadata for `{id}`: {e}"))?;
        parse_watcher_toml(&raw, &dir)
            .ok_or_else(|| format!("invalid metadata in {}", meta_path.display()))
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn validate_watcher_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id == "."
        || id == ".."
        || id.contains('/')
        || id.contains('\\')
        || id.contains('\0')
    {
        return Err(format!("invalid watcher id: `{id}`"));
    }
    Ok(())
}

fn current_git_branch(repo_root: &Path) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["symbolic-ref", "--short", "HEAD"])
        .output();
    if let Ok(o) = out {
        if o.status.success() {
            let name = String::from_utf8_lossy(&o.stdout).trim().to_owned();
            if !name.is_empty() {
                return name;
            }
        }
    }
    "HEAD".to_owned()
}

fn list_git_remotes(repo_root: &Path) -> Vec<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["remote"])
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn inspect_mirror_status(mirror_dir: &Path) -> WatcherMirrorStatusDto {
    let git_dir = mirror_dir.join(".git");
    if !git_dir.exists() {
        return WatcherMirrorStatusDto {
            exists: mirror_dir.is_dir(),
            head_oid: None,
            head_short_oid: None,
            head_timestamp: None,
            head_message: None,
            commit_count: 0,
            git_dir_bytes: 0,
        };
    }

    let head_oid = Command::new("git")
        .arg("-C")
        .arg(mirror_dir)
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|s| !s.is_empty());

    let head_short_oid = head_oid
        .as_ref()
        .map(|oid| oid.chars().take(10).collect::<String>());

    let (head_timestamp, head_message) = if head_oid.is_some() {
        let out = Command::new("git")
            .arg("-C")
            .arg(mirror_dir)
            .args(["show", "-s", "--format=%ct%x00%s", "HEAD"])
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        if let Some(raw) = out {
            let trimmed = raw.trim_end_matches(['\r', '\n']);
            if let Some((ts_str, msg)) = trimmed.split_once('\0') {
                (ts_str.parse::<i64>().ok(), Some(msg.to_owned()))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    let commit_count = if head_oid.is_some() {
        Command::new("git")
            .arg("-C")
            .arg(mirror_dir)
            .args(["rev-list", "--count", "HEAD"])
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .parse::<u64>()
                    .ok()
            })
            .unwrap_or(0)
    } else {
        0
    };

    let git_dir_bytes = dir_size_bytes(&git_dir);

    WatcherMirrorStatusDto {
        exists: true,
        head_oid,
        head_short_oid,
        head_timestamp,
        head_message,
        commit_count,
        git_dir_bytes,
    }
}

fn dir_size_bytes(root: &Path) -> u64 {
    let mut total: u64 = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn read_live_pid(pid_file: &Path) -> Option<u32> {
    let raw = fs::read_to_string(pid_file).ok()?;
    let pid: u32 = raw.trim().parse().ok()?;
    if is_watcher_alive(pid) {
        Some(pid)
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn is_watcher_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EPERM) {
            return false;
        }
    }
    if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) {
        if let Some(rparen) = stat.rfind(')') {
            let state = stat[rparen + 1..].trim_start().chars().next();
            if state == Some('Z') {
                return false;
            }
        }
    }
    match fs::read(format!("/proc/{pid}/cmdline")) {
        Ok(bytes) => {
            let cmdline = String::from_utf8_lossy(&bytes);
            cmdline.contains("git-fs-watcher")
        }
        Err(_) => false,
    }
}

#[cfg(not(target_os = "linux"))]
fn is_watcher_alive(_pid: u32) -> bool {
    false
}

#[cfg(unix)]
fn stop_process(pid: u32) -> Result<(), String> {
    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        return Err(format!("failed to send SIGTERM to pid {pid}: {err}"));
    }

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !is_watcher_alive(pid) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }

    let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    let kill_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < kill_deadline {
        if !is_watcher_alive(pid) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }

    Err(format!("timed out waiting for pid {pid} to exit"))
}

#[cfg(not(unix))]
fn stop_process(_pid: u32) -> Result<(), String> {
    Err("stopping git-fs-watcher daemons is only supported on Linux".to_owned())
}

#[cfg(unix)]
fn send_sigusr1(pid: u32) -> Result<(), String> {
    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGUSR1) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!("failed to send SIGUSR1 to pid {pid}: {err}"));
    }
    Ok(())
}

#[cfg(not(unix))]
fn send_sigusr1(_pid: u32) -> Result<(), String> {
    Err("flushing git-fs-watcher daemons is only supported on Linux".to_owned())
}

/// Strips ANSI/VT100 escape sequences (CSI, OSC, and 2-byte ESC sequences) from a log line.
fn strip_ansi_escapes(input: &str) -> String {
    if !input.contains('\x1b') {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                // CSI: ESC [ ... final byte in 0x40..=0x7E
                b'[' => {
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                // OSC: ESC ] ... terminated by BEL (0x07) or ST (ESC \)
                b']' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                // Other 2-byte ESC sequence
                _ => {
                    i += 1;
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

#[cfg(test)]
mod tests {
    use super::strip_ansi_escapes;

    #[test]
    fn strips_tracing_ansi_sequences() {
        let raw = "\x1b[2m2026-12-13T10:38:59.085944Z\x1b[0m \x1b[33m WARN\x1b[0m skipping file exceeding max_file_size_bytes \x1b[3mpath\x1b[0m\x1b[2m=\x1b[0mtools/git-untangle/target/debug/dep-graph.bin \x1b[3msize_bytes\x1b[0m\x1b[2m=\x1b[0m13262759 \x1b[3mlimit_bytes\x1b[0m\x1b[2m=\x1b[0m5242880";
        assert_eq!(
            strip_ansi_escapes(raw),
            "2026-12-13T10:38:59.085944Z  WARN skipping file exceeding max_file_size_bytes path=tools/git-untangle/target/debug/dep-graph.bin size_bytes=13262759 limit_bytes=5242880"
        );
    }

    #[test]
    fn preserves_plain_and_utf8_lines() {
        let plain = "2026-12-13T10:38:59Z INFO synced — ✓ 3 files";
        assert_eq!(strip_ansi_escapes(plain), plain);
    }
}
