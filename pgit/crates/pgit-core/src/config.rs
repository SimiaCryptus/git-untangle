use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{PgitError, Result};

/// Policy when switching branches causes a dirty/unpushed submodule to disappear.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DirtySubmodulePolicy {
    /// Abort before switching if any disappearing submodule is dirty or has unpushed commits.
    Abort,
    /// Allow the switch and leave the dirty submodule directory untouched on disk.
    Leave,
    /// Relocate the dirty submodule working tree to `~/.pgit/parked/...` before switching.
    Park,
}

impl Default for DirtySubmodulePolicy {
    fn default() -> Self {
        Self::Abort
    }
}

impl DirtySubmodulePolicy {
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "abort" => Ok(Self::Abort),
            "leave" => Ok(Self::Leave),
            "park" => Ok(Self::Park),
            other => Err(PgitError::Config(format!(
                "invalid dirty_submodule_policy '{other}' (expected: abort, leave, park)"
            ))),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct FileConfig {
    pub fetch_ttl_secs: Option<u64>,
    pub offline: Option<bool>,
    pub auto_reconcile_submodules: Option<bool>,
    pub dirty_submodule_policy: Option<DirtySubmodulePolicy>,
    pub ignore_untracked_on_switch: Option<bool>,
    pub max_submodule_depth: Option<usize>,
    pub case_insensitive_hosts: Option<Vec<String>>,
    pub warn_cross_device: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct PgitConfig {
    pub home_dir: PathBuf,
    pub git_bin: String,
    pub offline: bool,
    pub fetch_ttl_secs: u64,
    pub passthrough: bool,
    pub trace: bool,
    pub auto_reconcile_submodules: bool,
    pub dirty_submodule_policy: DirtySubmodulePolicy,
    pub ignore_untracked_on_switch: bool,
    pub max_submodule_depth: usize,
    pub case_insensitive_hosts: Vec<String>,
    pub warn_cross_device: bool,
}

impl PgitConfig {
    pub fn load() -> Result<Self> {
        let git_bin = std::env::var("PGIT_GIT_BIN")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "git".to_string());

        let home_dir = resolve_pgit_home(&git_bin)?;
        let mut cfg = Self::with_home(home_dir);
        cfg.git_bin = git_bin;

        // 1. Load optional ~/.pgit/config.toml
        let config_path = cfg.home_dir.join("config.toml");
        if config_path.is_file() {
            let content = std::fs::read_to_string(&config_path)?;
            let fc: FileConfig = toml::from_str(&content).map_err(|e| {
                PgitError::Config(format!("failed to parse {}: {e}", config_path.display()))
            })?;
            if let Some(v) = fc.fetch_ttl_secs {
                cfg.fetch_ttl_secs = v;
            }
            if let Some(v) = fc.offline {
                cfg.offline = v;
            }
            if let Some(v) = fc.auto_reconcile_submodules {
                cfg.auto_reconcile_submodules = v;
            }
            if let Some(v) = fc.dirty_submodule_policy {
                cfg.dirty_submodule_policy = v;
            }
            if let Some(v) = fc.ignore_untracked_on_switch {
                cfg.ignore_untracked_on_switch = v;
            }
            if let Some(v) = fc.max_submodule_depth {
                cfg.max_submodule_depth = v;
            }
            if let Some(v) = fc.case_insensitive_hosts {
                cfg.case_insensitive_hosts =
                    v.into_iter().map(|h| h.to_ascii_lowercase()).collect();
            }
            if let Some(v) = fc.warn_cross_device {
                cfg.warn_cross_device = v;
            }
        }

        // 2. Apply git config overrides (if present)
        if let Some(v) = git_config_get(&cfg.git_bin, "pgit.autoReconcileSubmodules") {
            if let Some(b) = parse_git_bool(&v) {
                cfg.auto_reconcile_submodules = b;
            }
        }
        if let Some(v) = git_config_get(&cfg.git_bin, "pgit.dirtySubmodulePolicy") {
            cfg.dirty_submodule_policy = DirtySubmodulePolicy::parse(&v)?;
        }
        if let Some(v) = git_config_get(&cfg.git_bin, "pgit.ignoreUntrackedOnSwitch") {
            if let Some(b) = parse_git_bool(&v) {
                cfg.ignore_untracked_on_switch = b;
            }
        }
        if let Some(v) = git_config_get(&cfg.git_bin, "pgit.maxSubmoduleDepth") {
            if let Ok(n) = v.trim().parse::<usize>() {
                cfg.max_submodule_depth = n;
            }
        }
        if let Some(v) = git_config_get(&cfg.git_bin, "pgit.fetchTtl") {
            if let Ok(n) = v.trim().parse::<u64>() {
                cfg.fetch_ttl_secs = n;
            }
        }

        // 3. Apply environment variable overrides (highest priority)
        if env_truthy("PGIT_OFFLINE") {
            cfg.offline = true;
        }
        if env_truthy("PGIT_PASSTHROUGH") {
            cfg.passthrough = true;
        }
        if env_truthy("PGIT_TRACE") {
            cfg.trace = true;
        }
        if let Ok(val) = std::env::var("PGIT_FETCH_TTL") {
            if let Ok(secs) = val.trim().parse::<u64>() {
                cfg.fetch_ttl_secs = secs;
            }
        }
        if let Ok(val) = std::env::var("PGIT_DIRTY_SUBMODULE_POLICY") {
            if !val.trim().is_empty() {
                cfg.dirty_submodule_policy = DirtySubmodulePolicy::parse(&val)?;
            }
        }
        if let Ok(val) = std::env::var("PGIT_AUTO_RECONCILE") {
            if let Some(b) = parse_git_bool(&val) {
                cfg.auto_reconcile_submodules = b;
            }
        }

        Ok(cfg)
    }

    pub fn with_home(home_dir: PathBuf) -> Self {
        Self {
            home_dir,
            git_bin: "git".to_string(),
            offline: false,
            fetch_ttl_secs: 0,
            passthrough: false,
            trace: false,
            auto_reconcile_submodules: true,
            dirty_submodule_policy: DirtySubmodulePolicy::Abort,
            ignore_untracked_on_switch: false,
            max_submodule_depth: 64,
            case_insensitive_hosts: vec![
                "github.com".to_string(),
                "gitlab.com".to_string(),
                "bitbucket.org".to_string(),
                "dev.azure.com".to_string(),
            ],
            warn_cross_device: true,
        }
    }

    pub fn repos_dir(&self) -> PathBuf {
        self.home_dir.join("repos")
    }

    pub fn locks_dir(&self) -> PathBuf {
        self.home_dir.join("locks")
    }

    pub fn tmp_dir(&self) -> PathBuf {
        self.home_dir.join("tmp")
    }

    pub fn parked_dir(&self) -> PathBuf {
        self.home_dir.join("parked")
    }

    pub fn ensure_layout(&self) -> Result<()> {
        std::fs::create_dir_all(self.repos_dir())?;
        std::fs::create_dir_all(self.locks_dir())?;
        std::fs::create_dir_all(self.tmp_dir())?;
        Ok(())
    }

    pub fn is_case_insensitive_host(&self, host: &str) -> bool {
        let lower = host.to_ascii_lowercase();
        self.case_insensitive_hosts.iter().any(|h| h == &lower)
    }
}

fn resolve_pgit_home(git_bin: &str) -> Result<PathBuf> {
    if let Ok(val) = std::env::var("PGIT_HOME") {
        if !val.trim().is_empty() {
            return Ok(expand_tilde(&val));
        }
    }
    if let Some(val) = git_config_get(git_bin, "pgit.home") {
        if !val.trim().is_empty() {
            return Ok(expand_tilde(&val));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return Ok(PathBuf::from(home).join(".pgit"));
        }
    }
    Err(PgitError::Config(
        "could not determine PGIT_HOME (set PGIT_HOME or HOME)".to_string(),
    ))
}

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    } else if path == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home);
        }
    }
    PathBuf::from(path)
}

fn env_truthy(key: &str) -> bool {
    std::env::var(key)
        .ok()
        .and_then(|v| parse_git_bool(&v))
        .unwrap_or(false)
}

pub fn parse_git_bool(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" | "" => Some(false),
        _ => None,
    }
}

pub fn git_config_get(git_bin: &str, key: &str) -> Option<String> {
    git_config_get_in(git_bin, None, key)
}

pub fn git_config_get_in(git_bin: &str, cwd: Option<&Path>, key: &str) -> Option<String> {
    let mut cmd = Command::new(git_bin);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.args(["config", "--get", key]);
    let out = cmd.output().ok()?;
    if out.status.success() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}
