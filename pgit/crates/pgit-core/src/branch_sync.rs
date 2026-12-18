use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::path::Path;

use crate::config::{DirtySubmodulePolicy, PgitConfig};
use crate::dirty::{inspect_submodule_dirty, park_submodule};
use crate::error::{PgitError, Result};
use crate::git::GitRunner;
use crate::submodule::{
    list_gitlinks_at_rev, list_gitlinks_in_index, materialize_submodules, read_submodules,
    SubmoduleUpdateOpts,
};

/// Execute `pgit checkout` or `pgit switch` with branch-local submodule reconciliation.
/// Returns `Ok(true)` if intercepted and handled, or `Ok(false)` to pass through to native `git`.
pub fn execute_checkout_or_switch(
    cfg: &PgitConfig,
    git: &GitRunner,
    effective_cwd: &Path,
    is_switch: bool,
    sub_args: &[OsString],
) -> Result<bool> {
    let mut explicit_recurse: Option<bool> = None;
    let mut force = false;
    let mut forwarded_args: Vec<OsString> = Vec::new();
    let mut positionals: Vec<String> = Vec::new();
    let mut has_double_dash = false;
    let mut creating_branch = false;

    let mut i = 0;
    while i < sub_args.len() {
        let Some(s) = sub_args[i].to_str() else {
            forwarded_args.push(sub_args[i].clone());
            i += 1;
            continue;
        };

        if has_double_dash {
            // Arguments after `--` are pathspecs (file checkout, not branch switch)
            return Ok(false);
        }

        match s {
            "--" => {
                has_double_dash = true;
                forwarded_args.push(sub_args[i].clone());
                i += 1;
            }
            "--recurse-submodules" => {
                explicit_recurse = Some(true);
                // Strip from native git invocation so pgit drives submodule reconciliation from cache
                i += 1;
            }
            "--no-recurse-submodules" => {
                explicit_recurse = Some(false);
                forwarded_args.push(sub_args[i].clone());
                i += 1;
            }
            "-f" | "--force" => {
                force = true;
                forwarded_args.push(sub_args[i].clone());
                i += 1;
            }
            "-b" | "-B" | "-c" | "-C" | "--create" | "--force-create" | "--orphan" => {
                creating_branch = true;
                forwarded_args.push(sub_args[i].clone());
                if i + 1 < sub_args.len() {
                    forwarded_args.push(sub_args[i + 1].clone());
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "-p" | "--patch" | "--ours" | "--theirs" => {
                // File-level checkout operations -> passthrough
                return Ok(false);
            }
            _ if s.starts_with('-') => {
                forwarded_args.push(sub_args[i].clone());
                i += 1;
            }
            other => {
                positionals.push(other.to_string());
                forwarded_args.push(sub_args[i].clone());
                i += 1;
            }
        }
    }

    let should_reconcile = explicit_recurse.unwrap_or(cfg.auto_reconcile_submodules);
    if !should_reconcile {
        return Ok(false);
    }

    // Must be inside a git worktree
    let toplevel = match git.rev_parse_toplevel(effective_cwd) {
        Ok(p) => p,
        Err(_) => return Ok(false),
    };

    // Determine target commit ref (if any)
    let target_ref = if creating_branch {
        // `git switch -c new-branch [start-point]` -> start-point is positionals[0] if present
        positionals.first().cloned()
    } else {
        if positionals.is_empty() {
            return Ok(false);
        }
        // If there are multiple positionals on `checkout` (e.g. `git checkout HEAD file.rs`), passthrough
        if !is_switch && positionals.len() > 1 {
            return Ok(false);
        }
        Some(positionals[0].clone())
    };

    let target_oid = match target_ref {
        Some(ref r) => {
            let direct = format!("{r}^{{commit}}");
            if let Ok(oid) = git.run_checked(Some(&toplevel), &["rev-parse", "--verify", &direct]) {
                Some(oid)
            } else {
                // Support Git DWIM branch switching (e.g. `git switch feature` -> `refs/remotes/origin/feature`)
                let remote_candidate = format!("refs/remotes/origin/{r}^{{commit}}");
                if let Ok(oid) = git.run_checked(
                    Some(&toplevel),
                    &["rev-parse", "--verify", &remote_candidate],
                ) {
                    Some(oid)
                } else if !is_switch {
                    // Could be a filename on `git checkout <file>` -> passthrough
                    return Ok(false);
                } else {
                    None
                }
            }
        }
        None => None,
    };

    // Snapshot current gitlinks and submodule URLs before switching
    let old_gitlinks = list_gitlinks_in_index(git, &toplevel)?;
    let old_specs = read_submodules(git, &toplevel)?;
    let old_url_by_path: BTreeMap<String, String> =
        old_specs.into_iter().map(|s| (s.path, s.url)).collect();

    let new_gitlinks = match target_oid {
        Some(ref oid) => list_gitlinks_at_rev(git, &toplevel, oid)?,
        None => old_gitlinks.clone(),
    };

    // Identify disappearing and updated submodules
    let disappearing: Vec<(String, String)> = old_gitlinks
        .iter()
        .filter(|(path, _)| !new_gitlinks.contains_key(*path))
        .map(|(p, oid)| (p.clone(), oid.clone()))
        .collect();

    let updated: Vec<(String, String)> = old_gitlinks
        .iter()
        .filter(|(path, old_oid)| {
            new_gitlinks
                .get(*path)
                .map(|new_oid| new_oid != *old_oid)
                .unwrap_or(false)
        })
        .map(|(p, oid)| (p.clone(), oid.clone()))
        .collect();

    // Pre-flight dirty check on disappearing (and updated) submodules unless `--force`
    let mut preserved_dirty_paths: HashSet<String> = HashSet::new();
    if !force {
        let mut dirty_reports = Vec::new();
        for (path, old_oid) in disappearing.iter().chain(updated.iter()) {
            let sub_url = old_url_by_path.get(path).map(|s| s.as_str());
            let reasons = inspect_submodule_dirty(cfg, git, &toplevel, path, old_oid, sub_url)?;
            if !reasons.is_empty() {
                let summary: Vec<String> = reasons.iter().map(|r| r.to_string()).collect();
                let is_disappearing = !new_gitlinks.contains_key(path);
                dirty_reports.push((path.clone(), is_disappearing, summary.join("; ")));
            }
        }

        if !dirty_reports.is_empty() {
            match cfg.dirty_submodule_policy {
                DirtySubmodulePolicy::Abort => {
                    let details = dirty_reports
                        .iter()
                        .map(|(p, dis, msg)| {
                            let kind = if *dis { "disappearing" } else { "changing" };
                            format!("  - {p} ({kind}): {msg}")
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    return Err(PgitError::DirtySubmodules {
                        details: format!(
                            "{details}\nCommit/stash your changes, pass --force, or set pgit.dirtySubmodulePolicy=leave|park."
                        ),
                    });
                }
                DirtySubmodulePolicy::Leave => {
                    for (path, is_disappearing, msg) in &dirty_reports {
                        if *is_disappearing {
                            eprintln!(
                                "pgit: warning: leaving dirty disappearing submodule '{path}' in place ({msg})"
                            );
                            preserved_dirty_paths.insert(path.clone());
                        }
                    }
                }
                DirtySubmodulePolicy::Park => {
                    for (path, is_disappearing, msg) in &dirty_reports {
                        if *is_disappearing {
                            let parked_to = park_submodule(cfg, &toplevel, path)?;
                            eprintln!(
                                "pgit: parked dirty disappearing submodule '{path}' ({msg}) -> {}",
                                parked_to.display()
                            );
                            preserved_dirty_paths.insert(path.clone());
                        }
                    }
                }
            }
        }
    }

    // Run native `git checkout` or `git switch` (with `--no-recurse-submodules` so Git never fetches)
    let mut cmd_args: Vec<OsString> = Vec::with_capacity(forwarded_args.len() + 2);
    cmd_args.push(OsString::from(if is_switch {
        "switch"
    } else {
        "checkout"
    }));
    cmd_args.push(OsString::from("--no-recurse-submodules"));
    cmd_args.extend(forwarded_args);
    git.run_inherited_checked(Some(&toplevel), &cmd_args)?;

    // Re-read actual post-switch gitlinks so disappearing/appearing are always exact
    let actual_new_gitlinks = list_gitlinks_in_index(git, &toplevel)?;
    let actual_disappearing: Vec<String> = old_gitlinks
        .keys()
        .filter(|path| !actual_new_gitlinks.contains_key(*path))
        .cloned()
        .collect();

    // Remove clean disappearing submodule working trees (`.git/modules/<name>` stays intact)
    for path in &actual_disappearing {
        if preserved_dirty_paths.contains(path) {
            continue;
        }
        let sub_dir = toplevel.join(path);
        if sub_dir.exists() {
            std::fs::remove_dir_all(&sub_dir)?;
        }
    }

    // Materialize all appearing & updated submodules locally from cache
    if !actual_new_gitlinks.is_empty() {
        let opts = SubmoduleUpdateOpts {
            init: true,
            recursive: true,
            force,
            ..Default::default()
        };
        materialize_submodules(cfg, git, &toplevel, &opts)?;
    }

    Ok(true)
}
