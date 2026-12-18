use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::PgitConfig;
use crate::error::{PgitError, Result};
use crate::git::GitRunner;
use crate::identity::{sha256_hex, RepoIdentity};
use crate::lock::{lock_exclusive, lock_shared};

/// Controls whether `ensure_cached` refreshes from the remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnsureMode {
    /// Ensure cached and refresh from remote (unless `PGIT_FETCH_TTL` hasn't expired or `PGIT_OFFLINE=1`).
    Fresh,
    /// Ensure cached and guarantee the given commit OID is present.
    /// Zero network traffic if the OID is already in the bare cache!
    HasCommit(String),
    /// Never hit the network; fail if not already cached.
    CacheOnly,
}

#[derive(Debug, Clone)]
pub struct CachedRepo {
    pub identity: RepoIdentity,
    pub cache_path: PathBuf,
    pub lock_path: PathBuf,
    pub fetched_from_remote: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CacheEntryInfo {
    pub canonical_id: String,
    pub cache_path: PathBuf,
    pub primary_url: Option<String>,
    pub last_fetched_epoch: Option<u64>,
    pub size_bytes: u64,
    pub gc_auto_disabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub git_version: String,
    pub pgit_home: PathBuf,
    pub same_filesystem_as_cwd: Option<bool>,
    pub cached_repo_count: usize,
    pub total_size_bytes: u64,
    pub orphaned_tmp_entries: Vec<PathBuf>,
    pub warnings: Vec<String>,
}

pub struct CacheManager<'a> {
    pub cfg: &'a PgitConfig,
    pub git: &'a GitRunner,
}

impl<'a> CacheManager<'a> {
    pub fn new(cfg: &'a PgitConfig, git: &'a GitRunner) -> Self {
        Self { cfg, git }
    }

    /// Resolve the actual bare cache path for `identity`, falling back to `_hashed/`
    /// if another canonical ID occupies the primary path.
    pub fn resolve_cache_path(&self, identity: &RepoIdentity) -> PathBuf {
        let primary = identity.primary_cache_path(self.cfg);
        if is_bare_git_dir(&primary) {
            if let Some(existing_id) = self.read_canonical_id(&primary) {
                if existing_id != identity.canonical_id {
                    return identity.hashed_cache_path(self.cfg);
                }
            }
            return primary;
        }
        // Check if a non-repo file or non-empty dir blocks the primary path
        if primary.exists() {
            return identity.hashed_cache_path(self.cfg);
        }
        primary
    }

    /// Ensure the bare cache exists (and optionally contains `oid` or is refreshed).
    pub fn ensure_cached(&self, identity: &RepoIdentity, mode: EnsureMode) -> Result<CachedRepo> {
        self.cfg.ensure_layout()?;
        let lock_path = identity.lock_path(self.cfg);

        // Fast path under shared lock: check if already cached & satisfies mode without network!
        {
            let _sh = lock_shared(&lock_path)?;
            let cache_path = self.resolve_cache_path(identity);
            if is_bare_git_dir(&cache_path) {
                match &mode {
                    EnsureMode::CacheOnly => {
                        return Ok(CachedRepo {
                            identity: identity.clone(),
                            cache_path,
                            lock_path,
                            fetched_from_remote: false,
                        });
                    }
                    EnsureMode::HasCommit(oid) => {
                        if self.git.has_commit(&cache_path, oid) {
                            return Ok(CachedRepo {
                                identity: identity.clone(),
                                cache_path,
                                lock_path,
                                fetched_from_remote: false,
                            });
                        }
                    }
                    EnsureMode::Fresh => {
                        if self.cfg.offline || self.is_within_ttl(&cache_path) {
                            return Ok(CachedRepo {
                                identity: identity.clone(),
                                cache_path,
                                lock_path,
                                fetched_from_remote: false,
                            });
                        }
                    }
                }
            }
        }

        // Offline check before acquiring exclusive lock for network operations
        if self.cfg.offline || matches!(mode, EnsureMode::CacheOnly) {
            return Err(PgitError::OfflineCacheMiss {
                url: identity.fetch_url.clone(),
            });
        }

        // Slow path: acquire exclusive lock for cold init or remote fetch
        let _ex = lock_exclusive(&lock_path)?;
        let cache_path = self.resolve_cache_path(identity);

        // Double-check after acquiring LOCK_EX (another process may have just populated it!)
        if !is_bare_git_dir(&cache_path) {
            self.cold_init_locked(identity, &cache_path)?;
            // If a specific OID was requested, verify it is present (else fetch by OID)
            if let EnsureMode::HasCommit(ref oid) = mode {
                if !self.git.has_commit(&cache_path, oid) {
                    self.fetch_oid_locked(&cache_path, identity, oid)?;
                }
            }
            return Ok(CachedRepo {
                identity: identity.clone(),
                cache_path,
                lock_path,
                fetched_from_remote: true,
            });
        }

        // Cache exists under LOCK_EX; re-check fast conditions before hitting network
        match &mode {
            EnsureMode::HasCommit(oid) => {
                if self.git.has_commit(&cache_path, oid) {
                    return Ok(CachedRepo {
                        identity: identity.clone(),
                        cache_path,
                        lock_path,
                        fetched_from_remote: false,
                    });
                }
                self.refresh_locked(&cache_path, identity)?;
                if !self.git.has_commit(&cache_path, oid) {
                    self.fetch_oid_locked(&cache_path, identity, oid)?;
                }
                Ok(CachedRepo {
                    identity: identity.clone(),
                    cache_path,
                    lock_path,
                    fetched_from_remote: true,
                })
            }
            EnsureMode::Fresh => {
                if self.is_within_ttl(&cache_path) {
                    return Ok(CachedRepo {
                        identity: identity.clone(),
                        cache_path,
                        lock_path,
                        fetched_from_remote: false,
                    });
                }
                self.refresh_locked(&cache_path, identity)?;
                Ok(CachedRepo {
                    identity: identity.clone(),
                    cache_path,
                    lock_path,
                    fetched_from_remote: true,
                })
            }
            EnsureMode::CacheOnly => Ok(CachedRepo {
                identity: identity.clone(),
                cache_path,
                lock_path,
                fetched_from_remote: false,
            }),
        }
    }

    /// Cold-initialize a bare cache atomically via `~/.pgit/tmp/` + `rename(2)`.
    fn cold_init_locked(&self, identity: &RepoIdentity, final_path: &Path) -> Result<()> {
        let staging_name = format!("init-{}-{}.git", std::process::id(), now_nanos());
        let staging_path = self.cfg.tmp_dir().join(staging_name);
        std::fs::create_dir_all(&staging_path)?;

        let init_result = (|| -> Result<()> {
            self.git
                .run_checked(Some(&staging_path), &["init", "--bare"])?;
            self.configure_bare_invariants(&staging_path, identity)?;
            self.fetch_refs_into(&staging_path, identity)?;
            self.sync_head_symref(&staging_path, identity);
            self.record_fetch_metadata(&staging_path, identity)?;

            if let Some(parent) = final_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::rename(&staging_path, final_path)?;
            Ok(())
        })();

        if init_result.is_err() {
            let _ = std::fs::remove_dir_all(&staging_path);
        }
        init_result
    }

    fn refresh_locked(&self, cache_path: &Path, identity: &RepoIdentity) -> Result<()> {
        // Ensure invariants remain set even on older caches
        self.ensure_gc_disabled(cache_path)?;
        self.fetch_refs_into(cache_path, identity)?;
        self.sync_head_symref(cache_path, identity);
        self.record_fetch_metadata(cache_path, identity)?;
        Ok(())
    }

    fn configure_bare_invariants(&self, bare_dir: &Path, identity: &RepoIdentity) -> Result<()> {
        self.ensure_gc_disabled(bare_dir)?;
        // Add origin remote with clean branch/tag refspecs
        let _ = self.git.run_captured(
            Some(bare_dir),
            &[
                "remote",
                "add",
                "origin",
                &sanitize_for_config(&identity.fetch_url),
            ],
        );
        self.git.run_checked(
            Some(bare_dir),
            &[
                "config",
                "--replace-all",
                "remote.origin.fetch",
                "+refs/heads/*:refs/heads/*",
            ],
        )?;
        self.git.run_checked(
            Some(bare_dir),
            &[
                "config",
                "--add",
                "remote.origin.fetch",
                "+refs/tags/*:refs/tags/*",
            ],
        )?;
        self.git
            .run_checked(Some(bare_dir), &["config", "remote.origin.prune", "true"])?;
        self.git.run_checked(
            Some(bare_dir),
            &["config", "pgit.canonicalId", &identity.canonical_id],
        )?;
        self.git.run_checked(
            Some(bare_dir),
            &["config", "pgit.createdAt", &now_secs().to_string()],
        )?;
        Ok(())
    }

    fn ensure_gc_disabled(&self, bare_dir: &Path) -> Result<()> {
        self.git
            .run_checked(Some(bare_dir), &["config", "gc.auto", "0"])?;
        self.git
            .run_checked(Some(bare_dir), &["config", "gc.autoDetach", "false"])?;
        self.git
            .run_checked(Some(bare_dir), &["config", "maintenance.auto", "false"])?;
        Ok(())
    }

    fn fetch_refs_into(&self, bare_dir: &Path, identity: &RepoIdentity) -> Result<()> {
        let base_args = [
            "-c",
            "gc.auto=0",
            "-c",
            "gc.autoDetach=false",
            "fetch",
            "--prune",
            "--no-tags",
            &identity.fetch_url,
            "+refs/heads/*:refs/heads/*",
            "+refs/tags/*:refs/tags/*",
        ];
        if identity.is_local_remote {
            let args = GitRunner::with_file_protocol_allowed(&base_args);
            self.git.run_checked(Some(bare_dir), &args)?;
        } else {
            // Inherit stderr/stdin for remote fetches so auth prompts and progress work naturally
            self.git.run_inherited_checked(Some(bare_dir), &base_args)?;
        }
        Ok(())
    }

    fn fetch_oid_locked(&self, bare_dir: &Path, identity: &RepoIdentity, oid: &str) -> Result<()> {
        let base_args = [
            "-c",
            "gc.auto=0",
            "-c",
            "gc.autoDetach=false",
            "fetch",
            "--no-tags",
            &identity.fetch_url,
            oid,
        ];
        if identity.is_local_remote {
            let args = GitRunner::with_file_protocol_allowed(&base_args);
            self.git.run_checked(Some(bare_dir), &args)?;
        } else {
            self.git.run_inherited_checked(Some(bare_dir), &base_args)?;
        }
        Ok(())
    }

    /// Update the bare cache's `HEAD` symref to match the remote's default branch.
    fn sync_head_symref(&self, bare_dir: &Path, identity: &RepoIdentity) {
        let base_args = ["ls-remote", "--symref", &identity.fetch_url, "HEAD"];
        let out = if identity.is_local_remote {
            let args = GitRunner::with_file_protocol_allowed(&base_args);
            self.git.run_captured(Some(bare_dir), &args)
        } else {
            self.git.run_captured(Some(bare_dir), &base_args)
        };
        let Ok(out) = out else { return };
        if !out.success() {
            return;
        }
        for line in out.stdout.lines() {
            // Format: `ref: refs/heads/main\tHEAD`
            if let Some(rest) = line.strip_prefix("ref: ") {
                if let Some((target_ref, _)) = rest.split_once('\t') {
                    let target_ref = target_ref.trim();
                    if target_ref.starts_with("refs/heads/") {
                        let _ = self
                            .git
                            .run_captured(Some(bare_dir), &["symbolic-ref", "HEAD", target_ref]);
                        return;
                    }
                }
            }
        }
    }

    fn record_fetch_metadata(&self, bare_dir: &Path, identity: &RepoIdentity) -> Result<()> {
        let now = now_secs().to_string();
        self.git
            .run_checked(Some(bare_dir), &["config", "pgit.lastFetchedAt", &now])?;

        let safe_url = sanitize_for_config(&identity.fetch_url);
        let existing = self
            .git
            .run_captured(Some(bare_dir), &["config", "--get-all", "pgit.seenUrl"])
            .ok()
            .filter(|o| o.success())
            .map(|o| o.stdout)
            .unwrap_or_default();

        if !existing.lines().any(|l| l.trim() == safe_url) {
            let _ = self.git.run_captured(
                Some(bare_dir),
                &["config", "--add", "pgit.seenUrl", &safe_url],
            );
        }
        Ok(())
    }

    fn is_within_ttl(&self, bare_dir: &Path) -> bool {
        if self.cfg.fetch_ttl_secs == 0 {
            return false;
        }
        let Some(last) = self.read_last_fetched(bare_dir) else {
            return false;
        };
        now_secs().saturating_sub(last) < self.cfg.fetch_ttl_secs
    }

    fn read_canonical_id(&self, bare_dir: &Path) -> Option<String> {
        self.git
            .run_captured(Some(bare_dir), &["config", "--get", "pgit.canonicalId"])
            .ok()
            .filter(|o| o.success())
            .map(|o| o.stdout.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn read_last_fetched(&self, bare_dir: &Path) -> Option<u64> {
        self.git
            .run_captured(Some(bare_dir), &["config", "--get", "pgit.lastFetchedAt"])
            .ok()
            .filter(|o| o.success())
            .and_then(|o| o.stdout.trim().parse::<u64>().ok())
    }

    fn read_primary_url(&self, bare_dir: &Path) -> Option<String> {
        self.git
            .run_captured(Some(bare_dir), &["config", "--get", "remote.origin.url"])
            .ok()
            .filter(|o| o.success())
            .map(|o| o.stdout.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    /// List all bare repositories currently stored under `~/.pgit/repos/`.
    pub fn list_entries(&self) -> Result<Vec<CacheEntryInfo>> {
        let repos_dir = self.cfg.repos_dir();
        if !repos_dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut bare_dirs = Vec::new();
        collect_bare_repos(&repos_dir, &mut bare_dirs)?;
        bare_dirs.sort();

        let mut entries = Vec::with_capacity(bare_dirs.len());
        for dir in bare_dirs {
            let canonical_id = self.read_canonical_id(&dir).unwrap_or_else(|| {
                dir.strip_prefix(&repos_dir)
                    .unwrap_or(&dir)
                    .to_string_lossy()
                    .trim_end_matches(".git")
                    .to_string()
            });
            let gc_auto_disabled = self
                .git
                .run_captured(Some(&dir), &["config", "--get", "gc.auto"])
                .ok()
                .filter(|o| o.success())
                .map(|o| o.stdout.trim() == "0")
                .unwrap_or(false);

            entries.push(CacheEntryInfo {
                canonical_id,
                primary_url: self.read_primary_url(&dir),
                last_fetched_epoch: self.read_last_fetched(&dir),
                size_bytes: dir_size_bytes(&dir),
                gc_auto_disabled,
                cache_path: dir,
            });
        }
        Ok(entries)
    }

    /// Safely run `git gc` on a cached bare repo under `LOCK_EX`.
    pub fn gc_entry(&self, entry: &CacheEntryInfo) -> Result<()> {
        let lock_path = self
            .cfg
            .locks_dir()
            .join(format!("{}.lock", sha256_hex(&entry.canonical_id)));
        let _ex = lock_exclusive(&lock_path)?;
        self.git.run_checked(
            Some(&entry.cache_path),
            &["-c", "gc.autoDetach=false", "gc", "--prune=now"],
        )?;
        Ok(())
    }

    /// Safely remove a cached bare repo under `LOCK_EX`.
    pub fn remove_entry(&self, entry: &CacheEntryInfo) -> Result<()> {
        let lock_path = self
            .cfg
            .locks_dir()
            .join(format!("{}.lock", sha256_hex(&entry.canonical_id)));
        let _ex = lock_exclusive(&lock_path)?;
        if entry.cache_path.exists() {
            std::fs::remove_dir_all(&entry.cache_path)?;
        }
        Ok(())
    }

    /// Prune cached entries whose `lastFetchedAt` is older than `max_age_secs`.
    pub fn prune_older_than(&self, max_age_secs: u64) -> Result<Vec<PathBuf>> {
        let now = now_secs();
        let mut removed = Vec::new();
        for entry in self.list_entries()? {
            if let Some(last) = entry.last_fetched_epoch {
                if now.saturating_sub(last) >= max_age_secs {
                    self.remove_entry(&entry)?;
                    removed.push(entry.cache_path);
                }
            }
        }
        Ok(removed)
    }

    /// Run health diagnostics for `pgit doctor`.
    pub fn doctor(&self, cwd: &Path) -> Result<DoctorReport> {
        let git_version = self
            .git
            .run_checked(None, &["--version"])
            .unwrap_or_else(|_| "unknown".to_string());

        let entries = self.list_entries()?;
        let total_size_bytes: u64 = entries.iter().map(|e| e.size_bytes).sum();

        let mut warnings = Vec::new();
        for e in &entries {
            if !e.gc_auto_disabled {
                warnings.push(format!(
                    "cache '{}' does not have gc.auto=0 set ({})",
                    e.canonical_id,
                    e.cache_path.display()
                ));
            }
        }

        let same_filesystem_as_cwd = same_filesystem(&self.cfg.home_dir, cwd);
        if same_filesystem_as_cwd == Some(false) {
            warnings.push(format!(
                "PGIT_HOME ({}) is on a different filesystem than {} — local clones will copy objects instead of hardlinking; set PGIT_HOME on the same volume for zero-copy clones",
                self.cfg.home_dir.display(),
                cwd.display()
            ));
        }

        let mut orphaned_tmp_entries = Vec::new();
        if self.cfg.tmp_dir().is_dir() {
            if let Ok(rd) = std::fs::read_dir(self.cfg.tmp_dir()) {
                for entry in rd.flatten() {
                    orphaned_tmp_entries.push(entry.path());
                }
            }
        }
        if !orphaned_tmp_entries.is_empty() {
            warnings.push(format!(
                "found {} leftover staging entries in {}",
                orphaned_tmp_entries.len(),
                self.cfg.tmp_dir().display()
            ));
        }

        Ok(DoctorReport {
            git_version,
            pgit_home: self.cfg.home_dir.clone(),
            same_filesystem_as_cwd,
            cached_repo_count: entries.len(),
            total_size_bytes,
            orphaned_tmp_entries,
            warnings,
        })
    }
}

pub fn is_bare_git_dir(path: &Path) -> bool {
    path.is_dir() && path.join("HEAD").is_file() && path.join("objects").is_dir()
}

fn collect_bare_repos(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    if is_bare_git_dir(dir) {
        out.push(dir.to_path_buf());
        return Ok(());
    }
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return Ok(()),
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_bare_repos(&p, out)?;
        }
    }
    Ok(())
}

pub fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(rd) = std::fs::read_dir(path) else {
        return 0;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if let Ok(meta) = std::fs::symlink_metadata(&p) {
            if meta.is_dir() {
                total = total.saturating_add(dir_size_bytes(&p));
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

/// Compare POSIX `st_dev` of two paths (walking up to nearest existing ancestor if needed).
#[cfg(unix)]
pub fn same_filesystem(a: &Path, b: &Path) -> Option<bool> {
    use std::os::unix::fs::MetadataExt;
    let ma = existing_ancestor(a).and_then(|p| std::fs::metadata(p).ok())?;
    let mb = existing_ancestor(b).and_then(|p| std::fs::metadata(p).ok())?;
    Some(ma.dev() == mb.dev())
}

#[cfg(not(unix))]
pub fn same_filesystem(_a: &Path, _b: &Path) -> Option<bool> {
    None
}

#[cfg(unix)]
fn existing_ancestor(path: &Path) -> Option<PathBuf> {
    let mut cur = path.to_path_buf();
    loop {
        if cur.exists() {
            return Some(cur);
        }
        if !cur.pop() {
            return None;
        }
    }
}

/// Remove embedded `user:pass@` before storing a URL in `[pgit]` or `remote.origin.url` config.
fn sanitize_for_config(url: &str) -> String {
    if let Some(scheme_idx) = url.find("://") {
        let after = &url[scheme_idx + 3..];
        if let Some(at_idx) = after.find('@') {
            let slash_idx = after.find('/').unwrap_or(after.len());
            if at_idx < slash_idx {
                return format!("{}{}", &url[..scheme_idx + 3], &after[at_idx + 1..]);
            }
        }
    }
    url.to_string()
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}
