use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

use crate::config::PgitConfig;
use crate::error::{PgitError, Result};
use crate::git::GitRunner;

/// Canonical identity of a Git repository, strictly separated from the transport `fetch_url`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoIdentity {
    /// Transport-agnostic, credential-free canonical identifier (e.g. `github.com/org/repo`).
    pub canonical_id: String,
    /// Actual fetch locator to use when talking to the remote (preserves scheme/user/port).
    pub fetch_url: String,
    /// Relative path under `~/.pgit/repos/` (e.g. `github.com/org/repo.git`).
    pub cache_rel_path: PathBuf,
    /// Hex-encoded SHA-256 of `canonical_id` (used for lockfile & collision fallback).
    pub id_hash: String,
    /// True if `fetch_url` refers to a local filesystem path or `file://` URL.
    pub is_local_remote: bool,
}

impl RepoIdentity {
    pub fn primary_cache_path(&self, cfg: &PgitConfig) -> PathBuf {
        cfg.repos_dir().join(&self.cache_rel_path)
    }

    pub fn hashed_cache_path(&self, cfg: &PgitConfig) -> PathBuf {
        cfg.repos_dir()
            .join("_hashed")
            .join(format!("{}.git", self.id_hash))
    }

    pub fn lock_path(&self, cfg: &PgitConfig) -> PathBuf {
        cfg.locks_dir().join(format!("{}.lock", self.id_hash))
    }
}

pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

/// Apply Git's `url.<base>.insteadOf` rewrites (longest-prefix match).
pub fn apply_instead_of(git: &GitRunner, cwd: Option<&Path>, raw_url: &str) -> String {
    let Ok(out) = git.run_captured(cwd, &["config", "--get-regexp", r"^url\..*\.insteadof$"])
    else {
        return raw_url.to_string();
    };
    if !out.success() {
        return raw_url.to_string();
    }

    let mut best_match: Option<(usize, String, String)> = None;
    for line in out.stdout.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        // key format: url.<base>.insteadof
        let Some(rest) = key.strip_prefix("url.") else {
            continue;
        };
        let Some(base) = rest.strip_suffix(".insteadof") else {
            continue;
        };
        if raw_url.starts_with(value) {
            let len = value.len();
            if best_match
                .as_ref()
                .map(|(l, _, _)| len > *l)
                .unwrap_or(true)
            {
                best_match = Some((len, base.to_string(), value.to_string()));
            }
        }
    }

    if let Some((_, base, prefix)) = best_match {
        format!("{base}{}", &raw_url[prefix.len()..])
    } else {
        raw_url.to_string()
    }
}

/// Resolve a relative submodule URL (`./...` or `../...`) against a superproject's remote URL
/// following Git's exact `relative_url` path-segment rules.
pub fn resolve_relative_url(superproject_remote: &str, rel_url: &str) -> Result<String> {
    if !is_relative_url(rel_url) {
        return Ok(rel_url.to_string());
    }

    // 1. Standard URL with scheme (`https://...`, `ssh://...`, `file:///...`)
    if let Some(scheme_idx) = superproject_remote.find("://") {
        let scheme = &superproject_remote[..scheme_idx];
        let rest = &superproject_remote[scheme_idx + 3..];
        if scheme == "file" {
            let joined = join_posix_path(rest, rel_url)?;
            return Ok(format!("file://{joined}"));
        }
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let joined = join_posix_path(path, rel_url)?;
        return Ok(format!("{scheme}://{authority}{joined}"));
    }

    // 2. SCP-like syntax (`git@github.com:org/super.git`)
    if is_scp_locator(superproject_remote) {
        let colon = superproject_remote.find(':').unwrap();
        let prefix = &superproject_remote[..colon];
        let path = &superproject_remote[colon + 1..];
        let had_leading_slash = path.starts_with('/');
        let joined = join_posix_path(path, rel_url)?;
        let final_path = if !had_leading_slash {
            joined.trim_start_matches('/').to_string()
        } else {
            joined
        };
        return Ok(format!("{prefix}:{final_path}"));
    }

    // 3. Local filesystem path
    let joined = join_posix_path(superproject_remote, rel_url)?;
    Ok(joined)
}

pub fn is_relative_url(url: &str) -> bool {
    url.starts_with("./") || url.starts_with("../") || url == "." || url == ".."
}

/// Join a relative URL onto a base repository path using Git's directory semantics:
/// `../foo.git` steps up out of `/org/super.git` -> `/org/foo.git`.
fn join_posix_path(base: &str, rel: &str) -> Result<String> {
    let is_abs = base.starts_with('/');
    let mut parts: Vec<&str> = base
        .trim_end_matches('/')
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();

    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(PgitError::InvalidUrl {
                        url: rel.to_string(),
                        reason: format!("relative URL traverses above root of '{base}'"),
                    });
                }
            }
            other => parts.push(other),
        }
    }

    let joined = parts.join("/");
    if is_abs {
        Ok(format!("/{joined}"))
    } else {
        Ok(joined)
    }
}

/// Detect SCP-like Git locator: `[user@]host:path` (no `://`, no `/` before `:`, not Windows drive).
pub fn is_scp_locator(s: &str) -> bool {
    if s.contains("://") {
        return false;
    }
    let Some(colon) = s.find(':') else {
        return false;
    };
    if colon == 0 {
        return false;
    }
    let before = &s[..colon];
    // Reject local paths like `./foo:bar` or `/a/b:c`
    if before.contains('/') || before.starts_with('.') {
        return false;
    }
    // Reject Windows drive letter like `C:\...`
    if before.len() == 1 && before.chars().next().unwrap().is_ascii_alphabetic() {
        return false;
    }
    true
}

/// Canonicalize a repository URL (after relative resolution and `insteadOf`).
pub fn canonicalize_url(
    cfg: &PgitConfig,
    raw_url: &str,
    cwd: Option<&Path>,
) -> Result<RepoIdentity> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(PgitError::InvalidUrl {
            url: raw_url.to_string(),
            reason: "empty URL".to_string(),
        });
    }

    // 1. Standard URL with scheme
    if let Some(scheme_idx) = trimmed.find("://") {
        let scheme = trimmed[..scheme_idx].to_ascii_lowercase();
        let rest = &trimmed[scheme_idx + 3..];

        if scheme == "file" {
            let path_part = if let Some(stripped) = rest.strip_prefix("localhost/") {
                format!("/{stripped}")
            } else {
                rest.to_string()
            };
            return canonicalize_local_path(&path_part, trimmed, cwd);
        }

        let (authority, raw_path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i + 1..]),
            None => (rest, ""),
        };

        // Strip user[:pass]@ credentials
        let host_port = match authority.rfind('@') {
            Some(i) => &authority[i + 1..],
            None => authority,
        };

        let (host, port) = split_host_port(host_port)?;
        let default_port = match scheme.as_str() {
            "https" => Some("443"),
            "http" => Some("80"),
            "ssh" => Some("22"),
            "git" => Some("9418"),
            _ => None,
        };
        let norm_port = port.filter(|p| Some(*p) != default_port);

        return build_remote_identity(cfg, &host, norm_port, raw_path, trimmed);
    }

    // 2. SCP-like syntax: `[user@]host:path`
    if is_scp_locator(trimmed) {
        let colon = trimmed.find(':').unwrap();
        let authority = &trimmed[..colon];
        let raw_path = &trimmed[colon + 1..];
        let host = match authority.rfind('@') {
            Some(i) => &authority[i + 1..],
            None => authority,
        };
        let host_lower = host.to_ascii_lowercase();
        if host_lower.is_empty() {
            return Err(PgitError::InvalidUrl {
                url: raw_url.to_string(),
                reason: "empty hostname".to_string(),
            });
        }
        return build_remote_identity(cfg, &host_lower, None, raw_path, trimmed);
    }

    // 3. Local filesystem path
    canonicalize_local_path(trimmed, trimmed, cwd)
}

fn split_host_port(host_port: &str) -> Result<(String, Option<&str>)> {
    if host_port.is_empty() {
        return Err(PgitError::InvalidUrl {
            url: host_port.to_string(),
            reason: "empty host".to_string(),
        });
    }
    // IPv6 bracketed form: [::1]:2222
    if host_port.starts_with('[') {
        if let Some(end_bracket) = host_port.find(']') {
            let host = host_port[..=end_bracket].to_ascii_lowercase();
            let after = &host_port[end_bracket + 1..];
            let port = after.strip_prefix(':').filter(|p| !p.is_empty());
            return Ok((host, port));
        }
    }
    if let Some((h, p)) = host_port.rsplit_once(':') {
        if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) {
            return Ok((h.to_ascii_lowercase(), Some(p)));
        }
    }
    Ok((host_port.to_ascii_lowercase(), None))
}

fn build_remote_identity(
    cfg: &PgitConfig,
    host_lower: &str,
    non_default_port: Option<&str>,
    raw_path: &str,
    fetch_url: &str,
) -> Result<RepoIdentity> {
    // Strip query/fragment if any
    let clean_path = raw_path
        .split('?')
        .next()
        .unwrap_or(raw_path)
        .split('#')
        .next()
        .unwrap_or(raw_path);

    let trimmed = clean_path.trim_matches('/');
    let stripped_git = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let stripped_git = stripped_git.trim_matches('/');

    let mut segments: Vec<String> = Vec::new();
    let case_insensitive = cfg.is_case_insensitive_host(host_lower);

    for seg in stripped_git.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." || seg.contains('\0') {
            return Err(PgitError::InvalidUrl {
                url: fetch_url.to_string(),
                reason: format!("unsafe path segment '{seg}'"),
            });
        }
        if case_insensitive {
            segments.push(seg.to_ascii_lowercase());
        } else {
            segments.push(seg.to_string());
        }
    }

    if segments.is_empty() {
        return Err(PgitError::InvalidUrl {
            url: fetch_url.to_string(),
            reason: "repository path is empty".to_string(),
        });
    }

    let host_key = match non_default_port {
        Some(p) => format!("{host_lower}_{p}"),
        None => host_lower.to_string(),
    };

    let canonical_id = format!("{host_key}/{}", segments.join("/"));
    let id_hash = sha256_hex(&canonical_id);

    let cache_rel_path = build_safe_rel_path(&host_key, &segments, &id_hash);

    Ok(RepoIdentity {
        canonical_id,
        fetch_url: fetch_url.to_string(),
        cache_rel_path,
        id_hash,
        is_local_remote: false,
    })
}

fn canonicalize_local_path(
    path_str: &str,
    original_url: &str,
    cwd: Option<&Path>,
) -> Result<RepoIdentity> {
    let raw_path = if let Some(rest) = path_str.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            PathBuf::from(home).join(rest)
        } else {
            PathBuf::from(path_str)
        }
    } else {
        PathBuf::from(path_str)
    };

    let abs_path = if raw_path.is_absolute() {
        raw_path
    } else if let Some(base) = cwd {
        base.join(raw_path)
    } else {
        std::env::current_dir()?.join(raw_path)
    };

    let canonical_path = std::fs::canonicalize(&abs_path).unwrap_or(abs_path);
    let path_norm = canonical_path.to_string_lossy().to_string();
    let trimmed = path_norm.trim_end_matches('/');
    let canonical_id = format!("local:{}", trimmed.strip_suffix(".git").unwrap_or(trimmed));
    let id_hash = sha256_hex(&canonical_id);

    let basename = canonical_path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "repo".to_string());
    let clean_name = sanitize_segment(basename.strip_suffix(".git").unwrap_or(&basename));
    let cache_rel_path =
        PathBuf::from("local").join(format!("{}-{}.git", &id_hash[..16], clean_name));

    // Preserve a clean fetch URL (prefer absolute path so it works from any cwd)
    let fetch_url = if original_url.starts_with("file://") {
        original_url.to_string()
    } else {
        canonical_path.to_string_lossy().to_string()
    };

    Ok(RepoIdentity {
        canonical_id,
        fetch_url,
        cache_rel_path,
        id_hash,
        is_local_remote: true,
    })
}

fn build_safe_rel_path(host_key: &str, segments: &[String], id_hash: &str) -> PathBuf {
    let safe_host = sanitize_segment(host_key);
    let mut rel = PathBuf::from(&safe_host);
    let mut total_len = safe_host.len();
    for (idx, seg) in segments.iter().enumerate() {
        let safe = sanitize_segment(seg);
        if safe.is_empty() || safe == "." || safe == ".." {
            return PathBuf::from("_hashed").join(format!("{id_hash}.git"));
        }
        let component = if idx + 1 == segments.len() {
            format!("{safe}.git")
        } else {
            safe
        };
        total_len += 1 + component.len();
        rel.push(component);
    }

    if total_len > 200 {
        return PathBuf::from("_hashed").join(format!("{id_hash}.git"));
    }
    rel
}

fn sanitize_segment(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Full resolution pipeline for a URL (optionally relative to a superproject):
/// 1. Relative URL resolution (if `superproject_remote` provided)
/// 2. `url.<base>.insteadOf` rewriting
/// 3. Canonicalization
pub fn resolve_and_canonicalize(
    cfg: &PgitConfig,
    git: &GitRunner,
    raw_url: &str,
    superproject_remote: Option<&str>,
    cwd: Option<&Path>,
) -> Result<RepoIdentity> {
    let resolved = if is_relative_url(raw_url) {
        let base = superproject_remote.ok_or_else(|| PgitError::InvalidUrl {
            url: raw_url.to_string(),
            reason: "relative URL without superproject remote".to_string(),
        })?;
        resolve_relative_url(base, raw_url)?
    } else {
        raw_url.to_string()
    };

    let rewritten = apply_instead_of(git, cwd, &resolved);
    canonicalize_url(cfg, &rewritten, cwd)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cfg() -> PgitConfig {
        PgitConfig::with_home(PathBuf::from("/tmp/pgit-test"))
    }

    #[test]
    fn canonicalizes_equivalent_github_urls_identically() {
        let cfg = test_cfg();
        let urls = [
            "git@github.com:Org/Foo.git",
            "ssh://git@github.com/org/foo",
            "ssh://git@github.com:22/org/foo.git",
            "https://github.com/org/foo.git",
            "https://github.com:443/ORG/FOO",
            "https://x-access-token:ghp_secret@github.com/org/foo.git",
        ];

        let first = canonicalize_url(&cfg, urls[0], None).unwrap();
        assert_eq!(first.canonical_id, "github.com/org/foo");
        assert_eq!(
            first.cache_rel_path,
            PathBuf::from("github.com/org/foo.git")
        );

        for u in &urls[1..] {
            let id = canonicalize_url(&cfg, u, None).unwrap();
            assert_eq!(id.canonical_id, first.canonical_id, "mismatch for {u}");
            assert_eq!(
                id.cache_rel_path, first.cache_rel_path,
                "path mismatch for {u}"
            );
            assert_eq!(id.fetch_url, *u);
        }
    }

    #[test]
    fn preserves_non_default_ports_and_self_hosted_case() {
        let cfg = test_cfg();
        let id = canonicalize_url(
            &cfg,
            "ssh://git@git.corp.local:2222/TeamA/ServiceB.git",
            None,
        )
        .unwrap();
        assert_eq!(id.canonical_id, "git.corp.local_2222/TeamA/ServiceB");
        assert_eq!(
            id.cache_rel_path,
            PathBuf::from("git.corp.local_2222/TeamA/ServiceB.git")
        );
    }

    #[test]
    fn resolves_relative_submodule_urls() {
        assert_eq!(
            resolve_relative_url("git@github.com:org/super.git", "../sub.git").unwrap(),
            "git@github.com:org/sub.git"
        );
        assert_eq!(
            resolve_relative_url("https://github.com/org/super.git", "../sub.git").unwrap(),
            "https://github.com/org/sub.git"
        );
        assert_eq!(
            resolve_relative_url("https://github.com/org/super.git", "../../other/sub.git")
                .unwrap(),
            "https://github.com/other/sub.git"
        );
        assert_eq!(
            resolve_relative_url("/srv/repos/super.git", "../sub.git").unwrap(),
            "/srv/repos/sub.git"
        );
        assert_eq!(
            resolve_relative_url("file:///srv/repos/super.git", "../sub.git").unwrap(),
            "file:///srv/repos/sub.git"
        );
    }

    #[test]
    fn rejects_path_traversal_in_remote_url() {
        let cfg = test_cfg();
        assert!(canonicalize_url(&cfg, "https://github.com/org/../../etc/passwd", None).is_err());
    }
}
