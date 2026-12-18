use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use crate::cache::{CacheManager, EnsureMode};
use crate::config::PgitConfig;
use crate::error::{PgitError, Result};
use crate::git::GitRunner;
use crate::identity::{is_relative_url, resolve_and_canonicalize, resolve_relative_url};
use crate::lock::lock_shared;
use crate::materialize::{
    infer_clone_dir_name, resolve_default_remote, resolve_remote_url, warn_if_cross_device,
};

#[derive(Debug, Clone)]
pub struct SubmoduleSpec {
    pub name: String,
    pub path: String,
    pub url: String,
    pub gitlink_oid: String,
    pub update_mode: String,
    pub branch: Option<String>,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct SubmoduleUpdateOpts {
    pub init: bool,
    pub recursive: bool,
    pub remote: bool,
    pub force: bool,
    pub checkout: bool,
    pub rebase: bool,
    pub merge: bool,
    pub jobs: usize,
    pub pathspecs: Vec<String>,
}

impl Default for SubmoduleUpdateOpts {
    fn default() -> Self {
        Self {
            init: false,
            recursive: false,
            remote: false,
            force: false,
            checkout: false,
            rebase: false,
            merge: false,
            jobs: 1,
            pathspecs: Vec::new(),
        }
    }
}

/// List all `160000` gitlink entries `(path -> commit_oid)` in the current index.
pub fn list_gitlinks_in_index(
    git: &GitRunner,
    repo_dir: &Path,
) -> Result<BTreeMap<String, String>> {
    let out = git.run_captured(Some(repo_dir), &["ls-files", "--stage"])?;
    if !out.success() {
        return Ok(BTreeMap::new());
    }
    let mut map = BTreeMap::new();
    for line in out.stdout.lines() {
        // Format: `160000 <oid> <stage>\t<path>`
        let Some((meta, path)) = line.split_once('\t') else {
            continue;
        };
        let mut parts = meta.split_whitespace();
        let mode = parts.next().unwrap_or("");
        let oid = parts.next().unwrap_or("");
        if mode == "160000" && !oid.is_empty() {
            map.insert(unquote_git_path(path), oid.to_string());
        }
    }
    Ok(map)
}

/// List all `160000` gitlink entries `(path -> commit_oid)` in a given commit/tree revision.
pub fn list_gitlinks_at_rev(
    git: &GitRunner,
    repo_dir: &Path,
    rev: &str,
) -> Result<BTreeMap<String, String>> {
    let out = git.run_captured(Some(repo_dir), &["ls-tree", "-r", rev])?;
    if !out.success() {
        return Ok(BTreeMap::new());
    }
    let mut map = BTreeMap::new();
    for line in out.stdout.lines() {
        // Format: `160000 commit <oid>\t<path>`
        let Some((meta, path)) = line.split_once('\t') else {
            continue;
        };
        let mut parts = meta.split_whitespace();
        let mode = parts.next().unwrap_or("");
        let _kind = parts.next().unwrap_or("");
        let oid = parts.next().unwrap_or("");
        if mode == "160000" && !oid.is_empty() {
            map.insert(unquote_git_path(path), oid.to_string());
        }
    }
    Ok(map)
}

#[derive(Debug, Default)]
struct RawSubmoduleConfig {
    path: Option<String>,
    url: Option<String>,
    update: Option<String>,
    branch: Option<String>,
    active: Option<bool>,
}

/// Parse `.gitmodules` and `.git/config` in `repo_dir`, combined with current index gitlinks.
pub fn read_submodules(git: &GitRunner, repo_dir: &Path) -> Result<Vec<SubmoduleSpec>> {
    let gitlinks = list_gitlinks_in_index(git, repo_dir)?;
    if gitlinks.is_empty() {
        return Ok(Vec::new());
    }

    let mut by_name: BTreeMap<String, RawSubmoduleConfig> = BTreeMap::new();

    // 1. Parse `.gitmodules` if present
    let gitmodules_path = repo_dir.join(".gitmodules");
    if gitmodules_path.is_file() {
        if let Ok(out) = git.run_captured(
            Some(repo_dir),
            &["config", "--file", ".gitmodules", "--list"],
        ) {
            if out.success() {
                parse_submodule_config_lines(&out.stdout, &mut by_name);
            }
        }
    }

    // 2. Overlay superproject `.git/config` (`--local`)
    if let Ok(out) = git.run_captured(Some(repo_dir), &["config", "--local", "--list"]) {
        if out.success() {
            parse_submodule_config_lines(&out.stdout, &mut by_name);
        }
    }

    // Build path -> name map
    let mut specs = Vec::new();
    for (name, raw) in by_name {
        let Some(path) = raw.path else { continue };
        let Some(gitlink_oid) = gitlinks.get(&path) else {
            continue;
        };
        let Some(url) = raw.url else { continue };
        specs.push(SubmoduleSpec {
            name,
            path,
            url,
            gitlink_oid: gitlink_oid.clone(),
            update_mode: raw.update.unwrap_or_else(|| "checkout".to_string()),
            branch: raw.branch,
            active: raw.active.unwrap_or(false),
        });
    }

    // Sort deterministically by path
    specs.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(specs)
}

fn parse_submodule_config_lines(stdout: &str, by_name: &mut BTreeMap<String, RawSubmoduleConfig>) {
    for line in stdout.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let Some(rest) = key.strip_prefix("submodule.") else {
            continue;
        };
        let Some((name, field)) = rest.rsplit_once('.') else {
            continue;
        };
        let entry = by_name.entry(name.to_string()).or_default();
        match field {
            "path" => entry.path = Some(value.to_string()),
            "url" => entry.url = Some(value.to_string()),
            "update" => entry.update = Some(value.to_string()),
            "branch" => entry.branch = Some(value.to_string()),
            "active" => {
                entry.active = Some(matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "true" | "1" | "yes"
                ));
            }
            _ => {}
        }
    }
}

/// Resolve the superproject's base remote URL (for resolving relative submodule URLs).
pub fn superproject_base_url(git: &GitRunner, superproject: &Path) -> String {
    if let Some(remote) = resolve_default_remote(git, superproject) {
        if let Some(url) = resolve_remote_url(git, superproject, &remote) {
            return url;
        }
    }
    superproject.to_string_lossy().to_string()
}

/// Materialize submodules of `superproject` from the central bare cache.
pub fn materialize_submodules(
    cfg: &PgitConfig,
    git: &GitRunner,
    superproject: &Path,
    opts: &SubmoduleUpdateOpts,
) -> Result<()> {
    // Seed ancestor stack with superproject's own `(canonical_id, HEAD)` if available
    let mut ancestors = Vec::new();
    if let (Some(remote), Ok(head_oid)) = (
        resolve_default_remote(git, superproject)
            .and_then(|r| resolve_remote_url(git, superproject, &r)),
        git.run_checked(Some(superproject), &["rev-parse", "HEAD"]),
    ) {
        if let Ok(id) = resolve_and_canonicalize(cfg, git, &remote, None, Some(superproject)) {
            ancestors.push((id.canonical_id, head_oid));
        }
    }
    materialize_submodules_inner(cfg, git, superproject, opts, &ancestors, 0)
}

fn materialize_submodules_inner(
    cfg: &PgitConfig,
    git: &GitRunner,
    superproject: &Path,
    opts: &SubmoduleUpdateOpts,
    ancestors: &[(String, String)],
    depth: usize,
) -> Result<()> {
    if depth >= cfg.max_submodule_depth {
        eprintln!(
            "pgit: warning: reached max submodule recursion depth ({}) at {}; stopping recursion",
            cfg.max_submodule_depth,
            superproject.display()
        );
        return Ok(());
    }

    let specs = read_submodules(git, superproject)?;
    if specs.is_empty() {
        return Ok(());
    }

    let super_git_dir = git.rev_parse_git_dir(superproject)?;
    let base_url = superproject_base_url(git, superproject);

    let targets: Vec<SubmoduleSpec> = specs
        .into_iter()
        .filter(|s| {
            if !opts.pathspecs.is_empty()
                && !opts.pathspecs.iter().any(|p| pathspec_matches(&s.path, p))
            {
                return false;
            }
            if !opts.init && !s.active {
                // Also materialize if gitdir already exists (initialized previously)
                let gitdir = super_git_dir.join("modules").join(&s.name);
                if !gitdir.exists() {
                    return false;
                }
            }
            true
        })
        .collect();

    if targets.is_empty() {
        return Ok(());
    }

    let worker_count = opts.jobs.max(1).min(targets.len());
    if worker_count <= 1 {
        for spec in &targets {
            materialize_one_submodule(
                cfg,
                git,
                superproject,
                &super_git_dir,
                &base_url,
                spec,
                opts,
                ancestors,
                depth,
            )?;
        }
    } else {
        // Bounded parallel worker pool using std::thread::scope (no extra crate needed)
        let queue = Mutex::new(targets.into_iter());
        let first_err: Mutex<Option<PgitError>> = Mutex::new(None);
        // Serialize writes to superproject `.git/config` so concurrent `git config` never races
        let super_cfg_lock = Mutex::new(());

        std::thread::scope(|s| {
            for _ in 0..worker_count {
                s.spawn(|| loop {
                    if first_err.lock().unwrap().is_some() {
                        break;
                    }
                    let next = { queue.lock().unwrap().next() };
                    let Some(spec) = next else { break };
                    if let Err(e) = materialize_one_submodule_with_cfg_lock(
                        cfg,
                        git,
                        superproject,
                        &super_git_dir,
                        &base_url,
                        &spec,
                        opts,
                        ancestors,
                        depth,
                        Some(&super_cfg_lock),
                    ) {
                        let mut guard = first_err.lock().unwrap();
                        if guard.is_none() {
                            *guard = Some(e);
                        }
                        break;
                    }
                });
            }
        });

        if let Some(e) = first_err.into_inner().unwrap() {
            return Err(e);
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn materialize_one_submodule(
    cfg: &PgitConfig,
    git: &GitRunner,
    superproject: &Path,
    super_git_dir: &Path,
    base_url: &str,
    spec: &SubmoduleSpec,
    opts: &SubmoduleUpdateOpts,
    ancestors: &[(String, String)],
    depth: usize,
) -> Result<()> {
    materialize_one_submodule_with_cfg_lock(
        cfg,
        git,
        superproject,
        super_git_dir,
        base_url,
        spec,
        opts,
        ancestors,
        depth,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn materialize_one_submodule_with_cfg_lock(
    cfg: &PgitConfig,
    git: &GitRunner,
    superproject: &Path,
    super_git_dir: &Path,
    base_url: &str,
    spec: &SubmoduleSpec,
    opts: &SubmoduleUpdateOpts,
    ancestors: &[(String, String)],
    depth: usize,
    super_cfg_lock: Option<&Mutex<()>>,
) -> Result<()> {
    if spec.update_mode == "none" && !opts.force {
        return Ok(());
    }

    let identity =
        resolve_and_canonicalize(cfg, git, &spec.url, Some(base_url), Some(superproject))?;
    let cache = CacheManager::new(cfg, git);

    // 1. Ensure cache has the required commit (zero network if OID already cached!)
    let (cached, target_oid) = if opts.remote {
        let cached = cache.ensure_cached(&identity, EnsureMode::Fresh)?;
        let branch_ref = spec
            .branch
            .as_deref()
            .filter(|b| *b != ".")
            .map(|b| format!("refs/heads/{b}"))
            .unwrap_or_else(|| "HEAD".to_string());
        let oid = git
            .run_checked(Some(&cached.cache_path), &["rev-parse", &branch_ref])
            .unwrap_or_else(|_| spec.gitlink_oid.clone());
        (cached, oid)
    } else {
        let cached =
            cache.ensure_cached(&identity, EnsureMode::HasCommit(spec.gitlink_oid.clone()))?;
        (cached, spec.gitlink_oid.clone())
    };

    // 2. Exact-cycle guard: `(canonical_id, target_oid)` already on ancestor stack
    if is_exact_cycle(ancestors, &identity.canonical_id, &target_oid) {
        eprintln!(
            "pgit: warning: exact submodule cycle detected for {}@{} at {}; stopping expansion",
            identity.canonical_id,
            &target_oid[..target_oid.len().min(12)],
            spec.path
        );
        return Ok(());
    }

    let gitdir = super_git_dir.join("modules").join(&spec.name);
    let worktree = superproject.join(&spec.path);

    warn_if_cross_device(cfg, &cached.cache_path, &worktree);

    let mut worktree_recreated = false;

    // 3. Materialize into standard `.git/modules/<name>` layout
    if !gitdir.exists() {
        // Remove empty placeholder directory created by superproject checkout so `git clone` succeeds
        if worktree.is_dir() && is_dir_empty(&worktree) {
            let _ = std::fs::remove_dir(&worktree);
        }
        if let Some(parent) = worktree.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if let Some(parent) = gitdir.parent() {
            std::fs::create_dir_all(parent)?;
        }

        {
            let _sh = lock_shared(&cached.lock_path)?;
            let args = vec![
                OsString::from("-c"),
                OsString::from("protocol.file.allow=always"),
                OsString::from("clone"),
                OsString::from("--no-checkout"),
                OsString::from("--quiet"),
                OsString::from("--separate-git-dir"),
                gitdir.as_os_str().to_os_string(),
                cached.cache_path.as_os_str().to_os_string(),
                worktree.as_os_str().to_os_string(),
            ];
            git.run_checked(Some(superproject), &args)?;
        }

        // Restore real upstream remote URL
        git.run_checked(
            Some(&worktree),
            &["remote", "set-url", "origin", &identity.fetch_url],
        )?;

        // Normalize relative `gitdir:` and `core.worktree` paths
        write_relative_gitlink_pointers(&worktree, &gitdir, git)?;
        worktree_recreated = true;
    } else {
        // gitdir already exists; ensure worktree `.git` pointer exists (e.g. returning to a branch)
        if !worktree.join(".git").exists() {
            std::fs::create_dir_all(&worktree)?;
            write_relative_gitlink_pointers(&worktree, &gitdir, git)?;
            worktree_recreated = true;
        }
        // If target commit is missing in submodule's object DB, fetch locally from bare cache
        if !git.has_commit(&worktree, &target_oid) {
            let _sh = lock_shared(&cached.lock_path)?;
            let args = vec![
                OsString::from("-c"),
                OsString::from("protocol.file.allow=always"),
                OsString::from("fetch"),
                OsString::from("--quiet"),
                cached.cache_path.as_os_str().to_os_string(),
                OsString::from(&target_oid),
            ];
            git.run_checked(Some(&worktree), &args)?;
        }
    }

    // 4. Register submodule config in superproject `.git/config`
    {
        let _guard = super_cfg_lock.map(|m| m.lock().unwrap());
        let url_key = format!("submodule.{}.url", spec.name);
        let active_key = format!("submodule.{}.active", spec.name);
        git.run_checked(
            Some(superproject),
            &["config", &url_key, &identity.fetch_url],
        )?;
        git.run_checked(Some(superproject), &["config", &active_key, "true"])?;
    }

    // 5. Update working tree to `target_oid` respecting update strategy
    apply_submodule_update_mode(
        git,
        &worktree,
        &target_oid,
        &spec.update_mode,
        opts,
        worktree_recreated,
    )?;

    // 6. Recurse into nested submodules if requested
    if opts.recursive {
        let mut next_ancestors = ancestors.to_vec();
        next_ancestors.push((identity.canonical_id, target_oid));
        let mut child_opts = opts.clone();
        child_opts.pathspecs.clear(); // pathspecs apply only at top level
        materialize_submodules_inner(cfg, git, &worktree, &child_opts, &next_ancestors, depth + 1)?;
    }

    Ok(())
}

fn apply_submodule_update_mode(
    git: &GitRunner,
    worktree: &Path,
    target_oid: &str,
    configured_mode: &str,
    opts: &SubmoduleUpdateOpts,
    worktree_recreated: bool,
) -> Result<()> {
    let mode = if opts.checkout || worktree_recreated {
        "checkout"
    } else if opts.rebase {
        "rebase"
    } else if opts.merge {
        "merge"
    } else {
        configured_mode
    };

    if let Some(custom_cmd) = mode.strip_prefix('!') {
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{custom_cmd} {target_oid}"))
            .current_dir(worktree)
            .status()?;
        if !status.success() {
            return Err(PgitError::Other(format!(
                "custom submodule update command failed in {}",
                worktree.display()
            )));
        }
        return Ok(());
    }

    match mode {
        "rebase" => {
            git.run_checked(Some(worktree), &["rebase", target_oid])?;
        }
        "merge" => {
            git.run_checked(Some(worktree), &["merge", target_oid])?;
        }
        _ => {
            let mut args = vec!["checkout", "--quiet", "--detach"];
            if opts.force || worktree_recreated {
                args.push("--force");
            }
            args.push(target_oid);
            git.run_checked(Some(worktree), &args)?;
        }
    }
    Ok(())
}

/// Write standard relative `.git` gitfile in `worktree` and relative `core.worktree` in `gitdir`.
fn write_relative_gitlink_pointers(worktree: &Path, gitdir: &Path, git: &GitRunner) -> Result<()> {
    let rel_to_gitdir = relative_path(worktree, gitdir);
    let rel_to_worktree = relative_path(gitdir, worktree);

    let gitfile = worktree.join(".git");
    if gitfile.is_dir() {
        // Shouldn't happen with --separate-git-dir, but handle defensively
        return Ok(());
    }
    std::fs::write(
        &gitfile,
        format!("gitdir: {}\n", rel_to_gitdir.to_string_lossy()),
    )?;
    git.run_checked(
        Some(gitdir),
        &[
            "config",
            "core.worktree",
            &rel_to_worktree.to_string_lossy(),
        ],
    )?;
    Ok(())
}

/// Compute a relative path from directory `from` to `to`.
pub fn relative_path(from: &Path, to: &Path) -> PathBuf {
    let from_abs = std::fs::canonicalize(from).unwrap_or_else(|_| from.to_path_buf());
    let to_abs = std::fs::canonicalize(to).unwrap_or_else(|_| to.to_path_buf());

    let from_comps: Vec<Component<'_>> = from_abs.components().collect();
    let to_comps: Vec<Component<'_>> = to_abs.components().collect();

    let mut common = 0;
    while common < from_comps.len()
        && common < to_comps.len()
        && from_comps[common] == to_comps[common]
    {
        common += 1;
    }

    let mut out = PathBuf::new();
    for _ in common..from_comps.len() {
        out.push("..");
    }
    for comp in &to_comps[common..] {
        out.push(comp.as_os_str());
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

pub fn is_exact_cycle(ancestors: &[(String, String)], canonical_id: &str, oid: &str) -> bool {
    ancestors
        .iter()
        .any(|(id, commit)| id == canonical_id && commit == oid)
}

/// Handle `pgit submodule <subcommand> [args...]`.
/// Returns `Ok(true)` if handled by pgit, or `Ok(false)` to pass through to native `git submodule`.
pub fn execute_submodule_command(
    cfg: &PgitConfig,
    git: &GitRunner,
    effective_cwd: &Path,
    sub_args: &[OsString],
) -> Result<bool> {
    if sub_args.is_empty() {
        return Ok(false);
    }

    // Find the submodule subcommand (skipping leading flags like `-q`/`--quiet`)
    let mut subcmd_idx = 0;
    while subcmd_idx < sub_args.len() {
        let Some(s) = sub_args[subcmd_idx].to_str() else {
            return Ok(false);
        };
        if s.starts_with('-') {
            subcmd_idx += 1;
        } else {
            break;
        }
    }

    if subcmd_idx >= sub_args.len() {
        return Ok(false);
    }

    let subcmd = sub_args[subcmd_idx].to_str().unwrap_or("");
    let rest = &sub_args[subcmd_idx + 1..];

    match subcmd {
        "update" => {
            let toplevel = git.rev_parse_toplevel(effective_cwd)?;
            let opts = parse_submodule_update_args(rest)?;
            materialize_submodules(cfg, git, &toplevel, &opts)?;
            Ok(true)
        }
        "init" => {
            let toplevel = git.rev_parse_toplevel(effective_cwd)?;
            execute_submodule_init(git, &toplevel, rest)?;
            Ok(true)
        }
        "add" => {
            let toplevel = git.rev_parse_toplevel(effective_cwd)?;
            execute_submodule_add(cfg, git, &toplevel, rest)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub fn parse_submodule_update_args(args: &[OsString]) -> Result<SubmoduleUpdateOpts> {
    let mut opts = SubmoduleUpdateOpts::default();
    let mut i = 0;
    let mut after_double_dash = false;
    while i < args.len() {
        let Some(s) = args[i].to_str() else {
            i += 1;
            continue;
        };
        if after_double_dash {
            opts.pathspecs.push(s.to_string());
            i += 1;
            continue;
        }
        match s {
            "--" => after_double_dash = true,
            "--init" => opts.init = true,
            "--recursive" => opts.recursive = true,
            "--remote" => opts.remote = true,
            "-f" | "--force" => opts.force = true,
            "--checkout" => opts.checkout = true,
            "--rebase" => opts.rebase = true,
            "--merge" => opts.merge = true,
            "-j" | "--jobs" => {
                if i + 1 < args.len() {
                    if let Some(n) = args[i + 1].to_str().and_then(|v| v.parse::<usize>().ok()) {
                        opts.jobs = n.max(1);
                    }
                    i += 1;
                }
            }
            s if s.starts_with("--jobs=") => {
                if let Ok(n) = s["--jobs=".len()..].parse::<usize>() {
                    opts.jobs = n.max(1);
                }
            }
            "-q"
            | "--quiet"
            | "--no-fetch"
            | "-N"
            | "--recommend-shallow"
            | "--no-recommend-shallow"
            | "--progress"
            | "--single-branch"
            | "--no-single-branch" => {}
            s if s.starts_with('-') => {}
            other => opts.pathspecs.push(other.to_string()),
        }
        i += 1;
    }
    Ok(opts)
}

fn execute_submodule_init(git: &GitRunner, superproject: &Path, args: &[OsString]) -> Result<()> {
    let pathspecs: Vec<String> = args
        .iter()
        .filter_map(|a| a.to_str())
        .filter(|s| *s != "--" && !s.starts_with('-'))
        .map(String::from)
        .collect();

    let specs = read_submodules(git, superproject)?;
    let base_url = superproject_base_url(git, superproject);

    for spec in specs {
        if !pathspecs.is_empty() && !pathspecs.iter().any(|p| pathspec_matches(&spec.path, p)) {
            continue;
        }
        let resolved_url = if is_relative_url(&spec.url) {
            resolve_relative_url(&base_url, &spec.url)?
        } else {
            spec.url.clone()
        };
        let url_key = format!("submodule.{}.url", spec.name);
        let active_key = format!("submodule.{}.active", spec.name);
        git.run_checked(Some(superproject), &["config", &url_key, &resolved_url])?;
        git.run_checked(Some(superproject), &["config", &active_key, "true"])?;
    }
    Ok(())
}

fn execute_submodule_add(
    cfg: &PgitConfig,
    git: &GitRunner,
    superproject: &Path,
    args: &[OsString],
) -> Result<()> {
    let mut branch: Option<String> = None;
    let mut custom_name: Option<String> = None;
    let mut force = false;
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0;
    let mut after_dd = false;
    while i < args.len() {
        let Some(s) = args[i].to_str() else {
            i += 1;
            continue;
        };
        if after_dd {
            positionals.push(s.to_string());
            i += 1;
            continue;
        }
        match s {
            "--" => after_dd = true,
            "-b" => {
                if i + 1 < args.len() {
                    branch = args[i + 1].to_str().map(String::from);
                    i += 1;
                }
            }
            "--name" => {
                if i + 1 < args.len() {
                    custom_name = args[i + 1].to_str().map(String::from);
                    i += 1;
                }
            }
            "-f" | "--force" => force = true,
            s if s.starts_with('-') => {}
            other => positionals.push(other.to_string()),
        }
        i += 1;
    }

    if positionals.is_empty() {
        return Err(PgitError::Other(
            "pgit submodule add requires a repository URL".to_string(),
        ));
    }

    let raw_url = &positionals[0];
    let sub_path = positionals
        .get(1)
        .cloned()
        .unwrap_or_else(|| infer_clone_dir_name(raw_url, false));
    let sub_name = custom_name.unwrap_or_else(|| sub_path.clone());

    let base_url = superproject_base_url(git, superproject);
    let identity =
        resolve_and_canonicalize(cfg, git, raw_url, Some(&base_url), Some(superproject))?;
    let cache = CacheManager::new(cfg, git);
    let cached = cache.ensure_cached(&identity, EnsureMode::Fresh)?;

    let super_git_dir = git.rev_parse_git_dir(superproject)?;
    let gitdir = super_git_dir.join("modules").join(&sub_name);
    let worktree = superproject.join(&sub_path);

    if let Some(parent) = worktree.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if let Some(parent) = gitdir.parent() {
        std::fs::create_dir_all(parent)?;
    }

    // Clone locally from bare cache into standard `.git/modules/<name>` layout
    {
        let _sh = lock_shared(&cached.lock_path)?;
        let mut clone_args: Vec<OsString> = vec![
            OsString::from("-c"),
            OsString::from("protocol.file.allow=always"),
            OsString::from("clone"),
            OsString::from("--separate-git-dir"),
            gitdir.as_os_str().to_os_string(),
        ];
        if let Some(ref b) = branch {
            clone_args.push(OsString::from("-b"));
            clone_args.push(OsString::from(b));
        }
        clone_args.push(cached.cache_path.as_os_str().to_os_string());
        clone_args.push(worktree.as_os_str().to_os_string());
        git.run_inherited_checked(Some(superproject), &clone_args)?;
    }

    git.run_checked(
        Some(&worktree),
        &["remote", "set-url", "origin", &identity.fetch_url],
    )?;
    write_relative_gitlink_pointers(&worktree, &gitdir, git)?;

    // Record in `.gitmodules` (preserving raw_url as the user specified it, including relative URLs)
    git.run_checked(
        Some(superproject),
        &[
            "config",
            "--file",
            ".gitmodules",
            &format!("submodule.{sub_name}.path"),
            &sub_path,
        ],
    )?;
    git.run_checked(
        Some(superproject),
        &[
            "config",
            "--file",
            ".gitmodules",
            &format!("submodule.{sub_name}.url"),
            raw_url,
        ],
    )?;
    if let Some(ref b) = branch {
        git.run_checked(
            Some(superproject),
            &[
                "config",
                "--file",
                ".gitmodules",
                &format!("submodule.{sub_name}.branch"),
                b,
            ],
        )?;
    }

    // Register in superproject `.git/config`
    git.run_checked(
        Some(superproject),
        &[
            "config",
            &format!("submodule.{sub_name}.url"),
            &identity.fetch_url,
        ],
    )?;
    git.run_checked(
        Some(superproject),
        &["config", &format!("submodule.{sub_name}.active"), "true"],
    )?;

    // Stage `.gitmodules` and the submodule gitlink
    let mut add_args = vec!["add"];
    if force {
        add_args.push("-f");
    }
    add_args.push(".gitmodules");
    add_args.push(&sub_path);
    git.run_checked(Some(superproject), &add_args)?;

    Ok(())
}

fn is_dir_empty(path: &Path) -> bool {
    std::fs::read_dir(path)
        .map(|mut rd| rd.next().is_none())
        .unwrap_or(false)
}

fn pathspec_matches(sub_path: &str, spec: &str) -> bool {
    let norm_sub = sub_path.trim_matches('/');
    let norm_spec = spec.trim_matches('/');
    norm_sub == norm_spec || norm_sub.starts_with(&format!("{norm_spec}/"))
}

fn unquote_git_path(s: &str) -> String {
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_cycle_allows_different_commits_of_same_repo() {
        let ancestors = vec![
            ("github.com/org/a".to_string(), "aaaa1111".to_string()),
            ("github.com/org/b".to_string(), "bbbb7777".to_string()),
        ];
        // A@a0 != A@a1 -> NOT a cycle
        assert!(!is_exact_cycle(&ancestors, "github.com/org/a", "aaaa0000"));
        // A@a1 == A@a1 -> EXACT cycle
        assert!(is_exact_cycle(&ancestors, "github.com/org/a", "aaaa1111"));
    }

    #[test]
    fn computes_relative_paths_accurately() {
        assert_eq!(
            relative_path(
                Path::new("/tmp/super/libs/sub"),
                Path::new("/tmp/super/.git/modules/libs/sub")
            ),
            PathBuf::from("../../.git/modules/libs/sub")
        );
    }
}
