use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::cache::{same_filesystem, CacheManager, EnsureMode};
use crate::config::{git_config_get_in, PgitConfig};
use crate::error::{PgitError, Result};
use crate::git::GitRunner;
use crate::identity::resolve_and_canonicalize;
use crate::lock::lock_shared;

#[derive(Debug, Clone)]
pub struct ParsedCloneArgs {
    pub url: String,
    pub dest: Option<PathBuf>,
    pub origin_name: String,
    pub recurse_submodules: bool,
    pub bare: bool,
    pub mirror: bool,
    pub no_checkout: bool,
    pub jobs: Option<usize>,
    pub forwarded_flags: Vec<OsString>,
}

/// Flags for `git clone` that consume the next argv token as their value.
fn clone_opt_takes_value(flag: &str) -> bool {
    matches!(
        flag,
        "-o" | "--origin"
            | "-b"
            | "--branch"
            | "-u"
            | "--upload-pack"
            | "--template"
            | "--reference"
            | "--reference-if-able"
            | "--separate-git-dir"
            | "--depth"
            | "--shallow-since"
            | "--shallow-exclude"
            | "--filter"
            | "-j"
            | "--jobs"
            | "-c"
            | "--config"
            | "--server-option"
            | "--bundle-uri"
    )
}

pub fn parse_clone_args(args: &[OsString], default_origin: &str) -> Result<ParsedCloneArgs> {
    let mut forwarded_flags = Vec::new();
    let mut positionals: Vec<String> = Vec::new();
    let mut origin_name = default_origin.to_string();
    let mut recurse_submodules = false;
    let mut bare = false;
    let mut mirror = false;
    let mut no_checkout = false;
    let mut jobs: Option<usize> = None;

    let mut i = 0;
    let mut after_double_dash = false;
    while i < args.len() {
        let Some(s) = args[i].to_str() else {
            forwarded_flags.push(args[i].clone());
            i += 1;
            continue;
        };

        if after_double_dash {
            positionals.push(s.to_string());
            i += 1;
            continue;
        }

        if s == "--" {
            after_double_dash = true;
            i += 1;
            continue;
        }

        if s == "--recurse-submodules"
            || s == "--recursive"
            || s.starts_with("--recurse-submodules=")
        {
            recurse_submodules = true;
            i += 1;
            continue;
        }

        if s == "--no-recurse-submodules" || s == "--no-recursive" {
            recurse_submodules = false;
            i += 1;
            continue;
        }

        if s == "--bare" {
            bare = true;
            forwarded_flags.push(args[i].clone());
            i += 1;
            continue;
        }

        if s == "--mirror" {
            mirror = true;
            bare = true;
            forwarded_flags.push(args[i].clone());
            i += 1;
            continue;
        }

        if s == "-n" || s == "--no-checkout" {
            no_checkout = true;
            forwarded_flags.push(args[i].clone());
            i += 1;
            continue;
        }

        if s == "-o" || s == "--origin" {
            if i + 1 < args.len() {
                if let Some(val) = args[i + 1].to_str() {
                    origin_name = val.to_string();
                }
                forwarded_flags.push(args[i].clone());
                forwarded_flags.push(args[i + 1].clone());
                i += 2;
                continue;
            }
        } else if let Some(val) = s.strip_prefix("--origin=") {
            origin_name = val.to_string();
            forwarded_flags.push(args[i].clone());
            i += 1;
            continue;
        }

        if s == "-j" || s == "--jobs" {
            if i + 1 < args.len() {
                if let Some(val) = args[i + 1].to_str() {
                    jobs = val.parse::<usize>().ok();
                }
                forwarded_flags.push(args[i].clone());
                forwarded_flags.push(args[i + 1].clone());
                i += 2;
                continue;
            }
        } else if let Some(val) = s.strip_prefix("--jobs=") {
            jobs = val.parse::<usize>().ok();
            forwarded_flags.push(args[i].clone());
            i += 1;
            continue;
        }

        if s.starts_with('-') {
            if clone_opt_takes_value(s) && i + 1 < args.len() {
                forwarded_flags.push(args[i].clone());
                forwarded_flags.push(args[i + 1].clone());
                i += 2;
            } else {
                forwarded_flags.push(args[i].clone());
                i += 1;
            }
        } else {
            positionals.push(s.to_string());
            i += 1;
        }
    }

    if positionals.is_empty() {
        return Err(PgitError::Other(
            "pgit clone requires a repository URL".to_string(),
        ));
    }

    let url = positionals[0].clone();
    let dest = positionals.get(1).map(PathBuf::from);

    Ok(ParsedCloneArgs {
        url,
        dest,
        origin_name,
        recurse_submodules,
        bare,
        mirror,
        no_checkout,
        jobs,
        forwarded_flags,
    })
}

/// Derive default clone destination directory name from a repository URL (matching Git).
pub fn infer_clone_dir_name(url: &str, bare: bool) -> String {
    let trimmed = url.trim_end_matches('/');
    // Handle SCP-like `host:repo.git` as well as path `/repo.git`
    let last = trimmed.rsplit(['/', ':']).next().unwrap_or("repo");
    if bare {
        if last.ends_with(".git") {
            last.to_string()
        } else {
            format!("{last}.git")
        }
    } else {
        last.strip_suffix(".git").unwrap_or(last).to_string()
    }
}

/// Warn once if cache and target workspace are on different filesystems (no hardlinking).
pub fn warn_if_cross_device(cfg: &PgitConfig, cache_path: &Path, dest: &Path) {
    if !cfg.warn_cross_device {
        return;
    }
    if same_filesystem(cache_path, dest) == Some(false) {
        eprintln!(
            "pgit: note: cache ({}) and destination ({}) are on different filesystems; Git will copy objects locally instead of hardlinking (set PGIT_HOME on the same volume for zero-copy clones)",
            cfg.home_dir.display(),
            dest.display()
        );
    }
}

/// Execute `pgit clone`: acquire into bare cache, clone locally under `LOCK_SH`,
/// restore real `origin` URL, and return the materialized destination path and parsed options.
pub fn execute_clone(
    cfg: &PgitConfig,
    git: &GitRunner,
    effective_cwd: &Path,
    sub_args: &[OsString],
) -> Result<(PathBuf, ParsedCloneArgs)> {
    let default_origin =
        git_config_get_in(&cfg.git_bin, Some(effective_cwd), "clone.defaultRemoteName")
            .unwrap_or_else(|| "origin".to_string());
    let parsed = parse_clone_args(sub_args, &default_origin)?;

    let identity = resolve_and_canonicalize(cfg, git, &parsed.url, None, Some(effective_cwd))?;
    let cache = CacheManager::new(cfg, git);
    let cached = cache.ensure_cached(&identity, EnsureMode::Fresh)?;

    let dest_rel = parsed
        .dest
        .clone()
        .unwrap_or_else(|| PathBuf::from(infer_clone_dir_name(&parsed.url, parsed.bare)));
    let dest_abs = if dest_rel.is_absolute() {
        dest_rel.clone()
    } else {
        effective_cwd.join(&dest_rel)
    };

    warn_if_cross_device(cfg, &cached.cache_path, &dest_abs);

    // Clone locally from the bare cache under LOCK_SH
    {
        let _sh = lock_shared(&cached.lock_path)?;
        let mut cmd_args: Vec<OsString> = Vec::new();
        cmd_args.push(OsString::from("-c"));
        cmd_args.push(OsString::from("protocol.file.allow=always"));
        cmd_args.push(OsString::from("clone"));
        cmd_args.extend(parsed.forwarded_flags.iter().cloned());
        cmd_args.push(cached.cache_path.as_os_str().to_os_string());
        cmd_args.push(dest_rel.as_os_str().to_os_string());

        git.run_inherited_checked(Some(effective_cwd), &cmd_args)?;
    }

    // Restore real upstream remote URL immediately so the materialization is boring Git
    let restore_url = &identity.fetch_url;
    let _ = git.run_checked(
        Some(&dest_abs),
        &["remote", "set-url", &parsed.origin_name, restore_url],
    );

    Ok((dest_abs, parsed))
}

/// Resolve the default remote name for a repository (current branch's remote -> `origin`).
pub fn resolve_default_remote(git: &GitRunner, repo_dir: &Path) -> Option<String> {
    if let Ok(branch) = git.run_checked(Some(repo_dir), &["symbolic-ref", "--short", "HEAD"]) {
        let key = format!("branch.{branch}.remote");
        if let Ok(remote) = git.run_checked(Some(repo_dir), &["config", "--get", &key]) {
            if !remote.is_empty() {
                return Some(remote);
            }
        }
    }
    if git
        .run_captured(Some(repo_dir), &["config", "--get", "remote.origin.url"])
        .map(|o| o.success())
        .unwrap_or(false)
    {
        return Some("origin".to_string());
    }
    None
}

/// Resolve the URL of a named remote in `repo_dir`.
pub fn resolve_remote_url(git: &GitRunner, repo_dir: &Path, remote: &str) -> Option<String> {
    let key = format!("remote.{remote}.url");
    git.run_captured(Some(repo_dir), &["config", "--get", &key])
        .ok()
        .filter(|o| o.success())
        .map(|o| o.stdout.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Execute cache-backed `pgit fetch`.
/// Returns `Ok(Some(recurse))` if handled via cache, or `Ok(None)` if caller should fall back to passthrough.
pub fn execute_fetch(
    cfg: &PgitConfig,
    git: &GitRunner,
    effective_cwd: &Path,
    sub_args: &[OsString],
) -> Result<Option<bool>> {
    // Check for flags that we should pass directly to native git
    let mut remote_arg: Option<String> = None;
    let mut extra_positionals = 0usize;
    let mut recurse_submodules = false;
    let mut prune = false;
    let mut tags = false;
    let mut quiet = false;

    for a in sub_args {
        let Some(s) = a.to_str() else {
            return Ok(None);
        };
        if matches!(
            s,
            "--all"
                | "--multiple"
                | "--unshallow"
                | "--deepen"
                | "--shallow-since"
                | "--shallow-exclude"
        ) || s.starts_with("--depth")
            || s.starts_with("--filter")
        {
            return Ok(None);
        }
        if s == "--recurse-submodules"
            || s.starts_with("--recurse-submodules=yes")
            || s.starts_with("--recurse-submodules=on-demand")
        {
            recurse_submodules = true;
            continue;
        }
        if s == "-p" || s == "--prune" {
            prune = true;
            continue;
        }
        if s == "-t" || s == "--tags" {
            tags = true;
            continue;
        }
        if s == "-q" || s == "--quiet" {
            quiet = true;
            continue;
        }
        if s.starts_with('-') {
            // Unknown fetch flag -> let native git handle it cleanly
            return Ok(None);
        }
        if remote_arg.is_none() {
            remote_arg = Some(s.to_string());
        } else {
            extra_positionals += 1;
        }
    }

    // Custom refspecs -> fall back to native git
    if extra_positionals > 0 {
        return Ok(None);
    }

    let toplevel = match git.rev_parse_toplevel(effective_cwd) {
        Ok(p) => p,
        Err(_) => return Ok(None),
    };

    let remote_name = match remote_arg {
        Some(r) => r,
        None => match resolve_default_remote(git, &toplevel) {
            Some(r) => r,
            None => return Ok(None),
        },
    };

    let Some(remote_url) = resolve_remote_url(git, &toplevel, &remote_name) else {
        // Might be a direct URL instead of a configured remote name -> fall back
        return Ok(None);
    };

    let identity = resolve_and_canonicalize(cfg, git, &remote_url, None, Some(&toplevel))?;
    let cache = CacheManager::new(cfg, git);
    let cached = cache.ensure_cached(&identity, EnsureMode::Fresh)?;

    // Fetch locally from bare cache into working repo under LOCK_SH
    {
        let _sh = lock_shared(&cached.lock_path)?;
        let refspec = format!("+refs/heads/*:refs/remotes/{remote_name}/*");
        let mut args: Vec<OsString> = vec![
            OsString::from("-c"),
            OsString::from("protocol.file.allow=always"),
            OsString::from("fetch"),
            OsString::from("--no-recurse-submodules"),
        ];
        if prune {
            args.push(OsString::from("--prune"));
        }
        if tags {
            args.push(OsString::from("--tags"));
        }
        if quiet {
            args.push(OsString::from("--quiet"));
        }
        args.push(cached.cache_path.as_os_str().to_os_string());
        args.push(OsString::from(refspec));
        args.push(OsString::from("+refs/tags/*:refs/tags/*"));

        git.run_inherited_checked(Some(&toplevel), &args)?;
    }

    Ok(Some(recurse_submodules))
}

/// Execute cache-backed `pgit pull`:
/// 1. Refresh bare cache for the tracking remote (zero network if within TTL).
/// 2. Fetch locally from bare cache into the working repo's remote-tracking refs.
/// 3. Merge/rebase the upstream tracking branch locally (zero second network hit!).
///
/// Returns `Ok(Some((toplevel, recurse)))` if handled, or `Ok(None)` to fall back to native `git pull`.
pub fn execute_pull(
    cfg: &PgitConfig,
    git: &GitRunner,
    effective_cwd: &Path,
    sub_args: &[OsString],
) -> Result<Option<(PathBuf, bool)>> {
    let mut rebase = false;
    let mut ff_only = false;
    let mut no_ff = false;
    let mut autostash = false;
    let mut quiet = false;
    let mut recurse_submodules = cfg.auto_reconcile_submodules;
    let mut positionals: Vec<String> = Vec::new();

    for a in sub_args {
        let Some(s) = a.to_str() else {
            return Ok(None);
        };
        match s {
            "-r" | "--rebase" => rebase = true,
            "--ff-only" => ff_only = true,
            "--no-ff" => no_ff = true,
            "--autostash" => autostash = true,
            "-q" | "--quiet" => quiet = true,
            "--recurse-submodules" | "--recurse-submodules=yes" => recurse_submodules = true,
            "--no-recurse-submodules" | "--recurse-submodules=no" => recurse_submodules = false,
            _ if s.starts_with('-') => return Ok(None),
            _ => positionals.push(s.to_string()),
        }
    }

    if positionals.len() > 2 {
        return Ok(None);
    }

    let toplevel = match git.rev_parse_toplevel(effective_cwd) {
        Ok(p) => p,
        Err(_) => return Ok(None),
    };

    // Determine remote and upstream branch
    let remote_name = if let Some(r) = positionals.first() {
        r.clone()
    } else if let Some(r) = resolve_default_remote(git, &toplevel) {
        r
    } else {
        return Ok(None);
    };

    let Some(remote_url) = resolve_remote_url(git, &toplevel, &remote_name) else {
        return Ok(None);
    };

    let upstream_branch = if let Some(b) = positionals.get(1) {
        b.clone()
    } else {
        // Resolve current branch's tracking merge ref (`branch.<cur>.merge`)
        let Ok(cur_branch) = git.run_checked(Some(&toplevel), &["symbolic-ref", "--short", "HEAD"])
        else {
            return Ok(None);
        };
        let merge_key = format!("branch.{cur_branch}.merge");
        match git.run_checked(Some(&toplevel), &["config", "--get", &merge_key]) {
            Ok(m) => m.strip_prefix("refs/heads/").unwrap_or(&m).to_string(),
            Err(_) => cur_branch,
        }
    };

    // Check git config `pull.rebase` if not explicitly passed
    if !rebase {
        if let Some(v) = git_config_get_in(&cfg.git_bin, Some(&toplevel), "pull.rebase") {
            if matches!(v.as_str(), "true" | "1" | "yes") {
                rebase = true;
            }
        }
    }

    // 1. Update bare cache from remote
    let identity = resolve_and_canonicalize(cfg, git, &remote_url, None, Some(&toplevel))?;
    let cache = CacheManager::new(cfg, git);
    let cached = cache.ensure_cached(&identity, EnsureMode::Fresh)?;

    // 2. Fetch locally from bare cache into working repo under LOCK_SH
    let target_tracking_ref = format!("refs/remotes/{remote_name}/{upstream_branch}");
    {
        let _sh = lock_shared(&cached.lock_path)?;
        let refspec = format!("+refs/heads/*:refs/remotes/{remote_name}/*");
        let mut fetch_args: Vec<OsString> = vec![
            OsString::from("-c"),
            OsString::from("protocol.file.allow=always"),
            OsString::from("fetch"),
            OsString::from("--no-recurse-submodules"),
        ];
        if quiet {
            fetch_args.push(OsString::from("--quiet"));
        }
        fetch_args.push(cached.cache_path.as_os_str().to_os_string());
        fetch_args.push(OsString::from(refspec));
        fetch_args.push(OsString::from("+refs/tags/*:refs/tags/*"));
        git.run_inherited_checked(Some(&toplevel), &fetch_args)?;
    }

    // 3. Integrate locally via merge or rebase (zero network!)
    if rebase {
        let mut args = vec!["rebase"];
        if autostash {
            args.push("--autostash");
        }
        if quiet {
            args.push("--quiet");
        }
        args.push(&target_tracking_ref);
        git.run_inherited_checked(Some(&toplevel), &args)?;
    } else {
        let mut args = vec!["merge"];
        if ff_only {
            args.push("--ff-only");
        }
        if no_ff {
            args.push("--no-ff");
        }
        if quiet {
            args.push("--quiet");
        }
        args.push(&target_tracking_ref);
        git.run_inherited_checked(Some(&toplevel), &args)?;
    }

    Ok(Some((toplevel, recurse_submodules)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_clone_dir_names() {
        assert_eq!(
            infer_clone_dir_name("https://github.com/org/foo.git", false),
            "foo"
        );
        assert_eq!(
            infer_clone_dir_name("git@github.com:org/bar.git", false),
            "bar"
        );
        assert_eq!(
            infer_clone_dir_name("https://github.com/org/foo", true),
            "foo.git"
        );
        assert_eq!(infer_clone_dir_name("/srv/repos/baz.git/", false), "baz");
    }

    #[test]
    fn parses_clone_flags_and_strips_recursive() {
        let args: Vec<OsString> = [
            "-b",
            "dev",
            "--recurse-submodules",
            "-o",
            "upstream",
            "-j",
            "4",
            "https://github.com/org/app.git",
            "my-app",
        ]
        .iter()
        .map(OsString::from)
        .collect();

        let parsed = parse_clone_args(&args, "origin").unwrap();
        assert_eq!(parsed.url, "https://github.com/org/app.git");
        assert_eq!(parsed.dest, Some(PathBuf::from("my-app")));
        assert_eq!(parsed.origin_name, "upstream");
        assert!(parsed.recurse_submodules);
        assert_eq!(parsed.jobs, Some(4));
        assert!(!parsed
            .forwarded_flags
            .iter()
            .any(|f| f == "--recurse-submodules"));
    }
}
