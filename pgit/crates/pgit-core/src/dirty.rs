use std::fmt;
use std::path::{Path, PathBuf};

use crate::cache::{now_secs, CacheManager};
use crate::config::PgitConfig;
use crate::error::Result;
use crate::git::GitRunner;
use crate::identity::{resolve_and_canonicalize, sha256_hex};
use crate::submodule::{read_submodules, superproject_base_url};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirtyReason {
    ModifiedTracked,
    UntrackedFiles,
    UnpushedCommits {
        head_oid: String,
        gitlink_oid: String,
    },
    DirtyNestedSubmodule {
        child_path: String,
        reasons: Vec<DirtyReason>,
    },
}

impl fmt::Display for DirtyReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DirtyReason::ModifiedTracked => write!(f, "modified/staged tracked files"),
            DirtyReason::UntrackedFiles => write!(f, "untracked files"),
            DirtyReason::UnpushedCommits {
                head_oid,
                gitlink_oid,
            } => write!(
                f,
                "unpushed/uncached local commit {} (gitlink expects {})",
                &head_oid[..head_oid.len().min(12)],
                &gitlink_oid[..gitlink_oid.len().min(12)]
            ),
            DirtyReason::DirtyNestedSubmodule {
                child_path,
                reasons,
            } => {
                let summary: Vec<String> = reasons.iter().map(|r| r.to_string()).collect();
                write!(
                    f,
                    "nested dirty submodule '{}' ({})",
                    child_path,
                    summary.join(", ")
                )
            }
        }
    }
}

/// Conservatively inspect a materialized submodule for uncommitted changes,
/// untracked files, unpushed/uncached local commits, or recursively dirty children.
pub fn inspect_submodule_dirty(
    cfg: &PgitConfig,
    git: &GitRunner,
    superproject: &Path,
    sub_path: &str,
    expected_gitlink_oid: &str,
    sub_url: Option<&str>,
) -> Result<Vec<DirtyReason>> {
    let worktree = superproject.join(sub_path);
    if !worktree.exists() || !worktree.join(".git").exists() {
        return Ok(Vec::new());
    }

    let mut reasons = Vec::new();

    // 1. Check tracked modifications and untracked files via `git status --porcelain=v1`
    let status_out = git.run_captured(
        Some(&worktree),
        &["status", "--porcelain=v1", "--untracked-files=normal"],
    )?;
    if status_out.success() {
        let mut has_tracked = false;
        let mut has_untracked = false;
        for line in status_out.stdout.lines() {
            if line.len() < 2 {
                continue;
            }
            if line.starts_with("??") {
                has_untracked = true;
            } else {
                has_tracked = true;
            }
        }
        if has_tracked {
            reasons.push(DirtyReason::ModifiedTracked);
        }
        if has_untracked && !cfg.ignore_untracked_on_switch {
            reasons.push(DirtyReason::UntrackedFiles);
        }
    }

    // 2. Check if HEAD has local commits not matching gitlink and not present in bare cache
    if let Ok(head_oid) = git.run_checked(Some(&worktree), &["rev-parse", "HEAD"]) {
        if head_oid != expected_gitlink_oid {
            let in_cache = is_commit_in_cache(cfg, git, superproject, sub_url, &head_oid);
            if !in_cache {
                reasons.push(DirtyReason::UnpushedCommits {
                    head_oid,
                    gitlink_oid: expected_gitlink_oid.to_string(),
                });
            }
        }
    }

    // 3. Recursively check nested submodules
    if let Ok(children) = read_submodules(git, &worktree) {
        for child in children {
            let child_reasons = inspect_submodule_dirty(
                cfg,
                git,
                &worktree,
                &child.path,
                &child.gitlink_oid,
                Some(&child.url),
            )?;
            if !child_reasons.is_empty() {
                reasons.push(DirtyReason::DirtyNestedSubmodule {
                    child_path: child.path,
                    reasons: child_reasons,
                });
            }
        }
    }

    Ok(reasons)
}

fn is_commit_in_cache(
    cfg: &PgitConfig,
    git: &GitRunner,
    superproject: &Path,
    sub_url: Option<&str>,
    oid: &str,
) -> bool {
    let Some(url) = sub_url else {
        return false;
    };
    let base_url = superproject_base_url(git, superproject);
    let Ok(identity) = resolve_and_canonicalize(cfg, git, url, Some(&base_url), Some(superproject))
    else {
        return false;
    };
    let cache = CacheManager::new(cfg, git);
    let cache_path = cache.resolve_cache_path(&identity);
    git.has_commit(&cache_path, oid)
}

/// Park a dirty submodule working tree under `~/.pgit/parked/<super-hash>/<ts>-<sub-path>`.
pub fn park_submodule(cfg: &PgitConfig, superproject: &Path, sub_path: &str) -> Result<PathBuf> {
    let src = superproject.join(sub_path);
    let super_canon =
        std::fs::canonicalize(superproject).unwrap_or_else(|_| superproject.to_path_buf());
    let super_hash = &sha256_hex(&super_canon.to_string_lossy())[..16];
    let safe_sub = sub_path.replace(['/', '\\'], "_");
    let dest_dir = cfg
        .parked_dir()
        .join(super_hash)
        .join(format!("{}-{safe_sub}", now_secs()));

    if let Some(parent) = dest_dir.parent() {
        std::fs::create_dir_all(parent)?;
    }

    // Try atomic rename first; fall back to recursive copy + remove on cross-device (EXDEV)
    if std::fs::rename(&src, &dest_dir).is_err() {
        copy_dir_recursive(&src, &dest_dir)?;
        std::fs::remove_dir_all(&src)?;
    }

    Ok(dest_dir)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if ty.is_symlink() {
            #[cfg(unix)]
            {
                let target = std::fs::read_link(&from)?;
                std::os::unix::fs::symlink(target, &to)?;
            }
        } else {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}
