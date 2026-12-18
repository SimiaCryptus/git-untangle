use std::ffi::OsString;
use std::path::Path;

use clap::{Parser, Subcommand};
use pgit_core::cache::{CacheEntryInfo, CacheManager, EnsureMode};
use pgit_core::identity::resolve_and_canonicalize;
use pgit_core::{GitRunner, PgitConfig, PgitError, Result};

#[derive(Debug, Parser)]
#[command(
    name = "pgit cache",
    about = "Manage the central pgit bare repository cache"
)]
struct CacheCli {
    #[command(subcommand)]
    command: CacheSubcommand,
}

#[derive(Debug, Subcommand)]
enum CacheSubcommand {
    /// List cached bare repositories
    List {
        /// Output JSON
        #[arg(long)]
        json: bool,
    },
    /// Print canonical ID and cache path for a repository URL
    Path {
        /// Repository URL or local path
        url: String,
    },
    /// Refresh one or all cached bare repositories from their remotes
    Fetch {
        /// Repository URL or canonical ID to refresh
        target: Option<String>,
        /// Refresh all cached repositories
        #[arg(long)]
        all: bool,
    },
    /// Safely run `git gc` under an exclusive lock on one or all cached repositories
    Gc {
        /// Repository URL or canonical ID
        target: Option<String>,
        /// Run GC on all cached repositories
        #[arg(long)]
        all: bool,
    },
    /// Remove a cached bare repository (never breaks existing working trees)
    Rm {
        /// Repository URL or canonical ID
        target: String,
    },
    /// Remove cached repositories not fetched within N days
    Prune {
        /// Minimum age in days since last fetch
        #[arg(long, default_value_t = 90)]
        older_than: u64,
    },
    /// Show summary of cache root, disk usage, and repository count
    Status {
        /// Output JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Parser)]
#[command(
    name = "pgit doctor",
    about = "Diagnose pgit cache health and hardlink compatibility"
)]
struct DoctorCli {
    /// Output JSON
    #[arg(long)]
    json: bool,
}

pub fn run_cache_cmd(
    cfg: &PgitConfig,
    git: &GitRunner,
    cwd: &Path,
    args: &[OsString],
) -> Result<()> {
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(OsString::from("pgit cache"));
    argv.extend(args.iter().cloned());

    let cli = match CacheCli::try_parse_from(argv) {
        Ok(c) => c,
        Err(e) => {
            let kind = e.kind();
            let _ = e.print();
            return match kind {
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                    Ok(())
                }
                _ => Err(PgitError::Other(String::new())),
            };
        }
    };

    let cache = CacheManager::new(cfg, git);

    match cli.command {
        CacheSubcommand::List { json } => {
            let entries = cache.list_entries()?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&entries).unwrap_or_else(|_| "[]".to_string())
                );
            } else if entries.is_empty() {
                println!("No cached repositories in {}", cfg.repos_dir().display());
            } else {
                for e in entries {
                    println!(
                        "{}\t{}\t{}",
                        e.canonical_id,
                        format_bytes(e.size_bytes),
                        e.cache_path.display()
                    );
                }
            }
        }
        CacheSubcommand::Path { url } => {
            let id = resolve_and_canonicalize(cfg, git, &url, None, Some(cwd))?;
            let path = cache.resolve_cache_path(&id);
            println!("{}", path.display());
        }
        CacheSubcommand::Fetch { target, all } => {
            if all {
                let entries = cache.list_entries()?;
                for e in entries {
                    if let Some(ref url) = e.primary_url {
                        let id = resolve_and_canonicalize(cfg, git, url, None, Some(cwd))?;
                        cache.ensure_cached(&id, EnsureMode::Fresh)?;
                        println!("fetched {}", e.canonical_id);
                    }
                }
            } else if let Some(t) = target {
                if let Some(entry) = find_entry_by_target(cfg, git, cwd, &cache, &t)? {
                    let url = entry.primary_url.unwrap_or(t);
                    let id = resolve_and_canonicalize(cfg, git, &url, None, Some(cwd))?;
                    cache.ensure_cached(&id, EnsureMode::Fresh)?;
                    println!("fetched {}", id.canonical_id);
                } else {
                    let id = resolve_and_canonicalize(cfg, git, &t, None, Some(cwd))?;
                    cache.ensure_cached(&id, EnsureMode::Fresh)?;
                    println!("fetched {}", id.canonical_id);
                }
            } else {
                return Err(PgitError::Other(
                    "specify a repository URL/ID or pass --all".to_string(),
                ));
            }
        }
        CacheSubcommand::Gc { target, all } => {
            if all {
                for e in cache.list_entries()? {
                    cache.gc_entry(&e)?;
                    println!("gc {}", e.canonical_id);
                }
            } else if let Some(t) = target {
                let entry = find_entry_by_target(cfg, git, cwd, &cache, &t)?
                    .ok_or(PgitError::CacheNotFound(t))?;
                cache.gc_entry(&entry)?;
                println!("gc {}", entry.canonical_id);
            } else {
                return Err(PgitError::Other(
                    "specify a repository URL/ID or pass --all".to_string(),
                ));
            }
        }
        CacheSubcommand::Rm { target } => {
            let entry = find_entry_by_target(cfg, git, cwd, &cache, &target)?
                .ok_or(PgitError::CacheNotFound(target))?;
            cache.remove_entry(&entry)?;
            println!(
                "removed {} ({})",
                entry.canonical_id,
                entry.cache_path.display()
            );
        }
        CacheSubcommand::Prune { older_than } => {
            let secs = older_than.saturating_mul(86_400);
            let removed = cache.prune_older_than(secs)?;
            println!("pruned {} cached repositories", removed.len());
        }
        CacheSubcommand::Status { json } => {
            let report = cache.doctor(cwd)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".to_string())
                );
            } else {
                println!("PGIT_HOME:    {}", report.pgit_home.display());
                println!("Repositories: {}", report.cached_repo_count);
                println!("Total size:   {}", format_bytes(report.total_size_bytes));
                println!(
                    "Hardlink FS:  {}",
                    match report.same_filesystem_as_cwd {
                        Some(true) => "same filesystem as cwd (hardlinks active)",
                        Some(false) => "different filesystem from cwd (local copy fallback)",
                        None => "unknown",
                    }
                );
            }
        }
    }

    Ok(())
}

pub fn run_doctor(cfg: &PgitConfig, git: &GitRunner, cwd: &Path, args: &[OsString]) -> Result<()> {
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(OsString::from("pgit doctor"));
    argv.extend(args.iter().cloned());

    let cli = match DoctorCli::try_parse_from(argv) {
        Ok(c) => c,
        Err(e) => {
            let kind = e.kind();
            let _ = e.print();
            return match kind {
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                    Ok(())
                }
                _ => Err(PgitError::Other(String::new())),
            };
        }
    };

    let cache = CacheManager::new(cfg, git);
    let report = cache.doctor(cwd)?;

    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".to_string())
        );
        return Ok(());
    }

    println!("git:          {}", report.git_version);
    println!("PGIT_HOME:    {}", report.pgit_home.display());
    println!("Repositories: {}", report.cached_repo_count);
    println!("Total size:   {}", format_bytes(report.total_size_bytes));
    println!(
        "Hardlink FS:  {}",
        match report.same_filesystem_as_cwd {
            Some(true) => "OK (same filesystem as cwd)",
            Some(false) => "DIFFERENT (set PGIT_HOME on same volume for hardlinks)",
            None => "unknown",
        }
    );

    if report.warnings.is_empty() {
        println!("Status:       OK (no warnings)");
    } else {
        println!("Warnings:");
        for w in &report.warnings {
            println!("  - {w}");
        }
    }
    Ok(())
}

fn find_entry_by_target(
    cfg: &PgitConfig,
    git: &GitRunner,
    cwd: &Path,
    cache: &CacheManager<'_>,
    target: &str,
) -> Result<Option<CacheEntryInfo>> {
    let entries = cache.list_entries()?;
    // 1. Direct match by canonical ID
    if let Some(e) = entries.iter().find(|e| e.canonical_id == target) {
        return Ok(Some(e.clone()));
    }
    // 2. Match by canonicalizing target as URL
    if let Ok(id) = resolve_and_canonicalize(cfg, git, target, None, Some(cwd)) {
        if let Some(e) = entries.iter().find(|e| e.canonical_id == id.canonical_id) {
            return Ok(Some(e.clone()));
        }
    }
    Ok(None)
}

fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    if bytes >= GIB {
        format!("{:.2} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.2} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}
