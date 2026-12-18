use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, ValueEnum};
use commit_untangle_git::GitCliBackend;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::{EXIT_OK, EXIT_PRECONDITION, EXIT_USAGE_OR_CONFIG};

pub const MANIFEST_FILE_NAME: &str = ".gitscope-manifest.json";
pub const INDEX_FILE_NAME: &str = ".gitscope-index.json";
const DEFAULT_GITSCOPE_URL: &str = "https://gitscope.cognotik.com";

const PRUNED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "build",
    "dist",
    ".gradle",
    ".next",
    ".nuxt",
    ".venv",
    "venv",
    "__pycache__",
    ".cache",
    ".turbo",
    ".parcel-cache",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PublishLayout {
    /// Publish .git/ and manifests only (working files are read from HEAD^{tree} in GitScope)
    GitOnly,
    /// Publish .git/, tracked working-tree files, and manifests
    Full,
}

impl PublishLayout {
    pub fn as_str(self) -> &'static str {
        match self {
            PublishLayout::GitOnly => "git-only",
            PublishLayout::Full => "full",
        }
    }

    fn parse_config(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "git-only" | "git_only" | "bare" => Some(PublishLayout::GitOnly),
            "full" | "worktree" => Some(PublishLayout::Full),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct PublishArgs {
    /// S3 destination URI (e.g. s3://my-bucket/repos/my-app). Defaults to git config gitscope.publishTarget.
    pub target: Option<String>,

    /// Write staged mirror and manifests to a local directory (skips S3 upload if TARGET is omitted)
    #[arg(long = "output-dir", value_name = "PATH")]
    pub output_dir: Option<PathBuf>,

    /// Repository layout to publish: git-only (default) or full
    #[arg(long, value_enum)]
    pub layout: Option<PublishLayout>,

    /// Override repository display name written to .gitscope-manifest.json
    #[arg(long)]
    pub name: Option<String>,

    /// Skip git pack-refs and git repack on the staged mirror
    #[arg(long = "no-pack")]
    pub no_pack: bool,

    /// Include .git/hooks/ in the published mirror (excluded by default)
    #[arg(long = "include-hooks")]
    pub include_hooks: bool,

    /// Do not pass --delete when syncing to S3
    #[arg(long = "no-delete")]
    pub no_delete: bool,

    /// Public HTTP(S) base URL corresponding to TARGET, used to print a shareable GitScope link
    #[arg(long = "public-url")]
    pub public_url: Option<String>,

    /// GitScope web app base URL (defaults to git config gitscope.url or https://gitscope.cognotik.com)
    #[arg(long = "gitscope-url")]
    pub gitscope_url: Option<String>,

    /// AWS CLI profile passed to `aws s3 sync`
    #[arg(long)]
    pub profile: Option<String>,

    /// Custom S3-compatible endpoint URL (e.g. Cloudflare R2, MinIO, DigitalOcean Spaces)
    #[arg(long = "endpoint-url")]
    pub endpoint_url: Option<String>,

    /// Stage and print manifest stats and sync commands without uploading to S3
    #[arg(long = "dry-run")]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DirEntryManifest {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtime_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DirIndexManifest {
    pub version: u32,
    pub dir: String,
    pub entries: Vec<DirEntryManifest>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RepoManifestStats {
    pub file_count: usize,
    pub total_bytes: u64,
    pub pack_count: usize,
    pub loose_object_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RepoManifest {
    pub version: u32,
    pub name: String,
    pub generated_at: String,
    pub revision: String,
    pub layout: String,
    pub index_file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    pub stats: RepoManifestStats,
    pub inline_dirs: BTreeMap<String, Vec<DirEntryManifest>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncCommand {
    pub label: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct StageResult {
    pub stage_dir: PathBuf,
    pub manifest: RepoManifest,
    pub redacted_credentials: usize,
}

struct TempDirGuard {
    path: Option<PathBuf>,
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if let Some(p) = &self.path {
            let _ = fs::remove_dir_all(p);
        }
    }
}

pub fn run_publish_cli(repo_dir: &Path, args: &PublishArgs) -> i32 {
    let (_backend, repo_info) = match GitCliBackend::discover(repo_dir) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("git-scope publish: {e}");
            return EXIT_PRECONDITION;
        }
    };

    let target = args
        .target
        .clone()
        .or_else(|| read_git_config(&repo_info.toplevel, "gitscope.publishTarget"));

    if target.is_none() && args.output_dir.is_none() {
        eprintln!(
            "git-scope publish: specify an S3 TARGET (e.g. s3://bucket/prefix), --output-dir <PATH>, or configure gitscope.publishTarget."
        );
        return EXIT_USAGE_OR_CONFIG;
    }

    if let Some(ref t) = target {
        if !t.starts_with("s3://") || t.len() <= 5 {
            eprintln!(
                "git-scope publish: invalid S3 target '{t}' (expected s3://<bucket>[/<prefix>])."
            );
            return EXIT_USAGE_OR_CONFIG;
        }
    }

    let layout = args
        .layout
        .or_else(|| {
            read_git_config(&repo_info.toplevel, "gitscope.publishLayout")
                .as_deref()
                .and_then(PublishLayout::parse_config)
        })
        .unwrap_or(PublishLayout::GitOnly);

    let profile = args
        .profile
        .clone()
        .or_else(|| read_git_config(&repo_info.toplevel, "gitscope.awsProfile"));
    let endpoint_url = args
        .endpoint_url
        .clone()
        .or_else(|| read_git_config(&repo_info.toplevel, "gitscope.s3EndpointUrl"));
    let public_url = args
        .public_url
        .clone()
        .or_else(|| read_git_config(&repo_info.toplevel, "gitscope.publishPublicUrl"));
    let gitscope_url = args
        .gitscope_url
        .clone()
        .or_else(|| read_git_config(&repo_info.toplevel, "gitscope.url"))
        .unwrap_or_else(|| DEFAULT_GITSCOPE_URL.to_string());

    let (stage_dir, _guard) = match &args.output_dir {
        Some(dir) => (dir.clone(), TempDirGuard { path: None }),
        None => {
            let unique = format!(
                "gitscope-publish-{}-{}",
                std::process::id(),
                unix_millis_now()
            );
            let p = std::env::temp_dir().join(unique);
            (p.clone(), TempDirGuard { path: Some(p) })
        }
    };

    let stage_result = match stage_and_manifest(
        &repo_info.toplevel,
        &repo_info.git_dir,
        &stage_dir,
        layout,
        args.name.as_deref(),
        !args.no_pack,
        args.include_hooks,
    ) {
        Ok(res) => res,
        Err(e) => {
            eprintln!("git-scope publish: failed to stage repository: {e:#}");
            return EXIT_PRECONDITION;
        }
    };

    if stage_result.redacted_credentials > 0 {
        eprintln!(
            "git-scope publish: warning: redacted {} embedded credential(s) from staged .git/config",
            stage_result.redacted_credentials
        );
    }

    println!(
        "Staged '{}' (layout={}, files={}, bytes={}, packs={}, loose={}, rev={})",
        stage_result.manifest.name,
        stage_result.manifest.layout,
        stage_result.manifest.stats.file_count,
        stage_result.manifest.stats.total_bytes,
        stage_result.manifest.stats.pack_count,
        stage_result.manifest.stats.loose_object_count,
        stage_result.manifest.revision
    );

    if let Some(ref out_dir) = args.output_dir {
        println!("Output directory: {}", out_dir.display());
    }

    if let Some(ref s3_target) = target {
        let plan = build_s3_sync_plan(
            &stage_result.stage_dir,
            s3_target,
            layout,
            !args.no_delete,
            profile.as_deref(),
            endpoint_url.as_deref(),
        );

        if args.dry_run {
            println!("Dry run — planned S3 sync commands:");
            for step in &plan {
                println!("  [{}] aws {}", step.label, shell_join(&step.args));
            }
        } else {
            for step in &plan {
                println!("Syncing [{}]...", step.label);
                let status = Command::new("aws").args(&step.args).status();
                match status {
                    Ok(s) if s.success() => {}
                    Ok(s) => {
                        eprintln!(
                            "git-scope publish: aws s3 sync failed during '{}' with exit code {:?}",
                            step.label,
                            s.code()
                        );
                        return EXIT_PRECONDITION;
                    }
                    Err(e) => {
                        eprintln!(
                            "git-scope publish: failed to execute `aws` CLI ({e}). Install AWS CLI v2 or use --output-dir to sync manually."
                        );
                        return EXIT_PRECONDITION;
                    }
                }
            }
            println!("Published to {}", s3_target.trim_end_matches('/'));
        }
    }

    if let Some(ref pub_url) = public_url {
        let trimmed_pub = pub_url.trim().trim_end_matches('/');
        let trimmed_app = gitscope_url.trim().trim_end_matches('/');
        println!(
            "GitScope URL: {}/?repo={}",
            trimmed_app,
            percent_encode_query_value(trimmed_pub)
        );
    }

    EXIT_OK
}

pub fn stage_and_manifest(
    repo_root: &Path,
    source_git_dir: &Path,
    stage_dir: &Path,
    layout: PublishLayout,
    name_override: Option<&str>,
    pack: bool,
    include_hooks: bool,
) -> Result<StageResult> {
    if stage_dir.exists() {
        fs::remove_dir_all(stage_dir)
            .with_context(|| format!("clearing existing output dir {}", stage_dir.display()))?;
    }
    fs::create_dir_all(stage_dir)
        .with_context(|| format!("creating staging dir {}", stage_dir.display()))?;

    let stage_git_dir = stage_dir.join(".git");

    // Clone a full mirror of all refs (including refs/notes/* and refs/replace/*) without mutating the source repo.
    run_git(
        None,
        &[
            "clone",
            "--mirror",
            "--no-hardlinks",
            "-q",
            &source_git_dir.to_string_lossy(),
            &stage_git_dir.to_string_lossy(),
        ],
    )
    .context("creating mirror of .git directory")?;

    if pack {
        run_git(Some(&stage_git_dir), &["pack-refs", "--all"])
            .context("packing refs in staged mirror")?;
        run_git(Some(&stage_git_dir), &["repack", "-a", "-d", "-q"])
            .context("repacking objects in staged mirror")?;
    }

    // Remove volatile / local-only metadata from staged .git
    for rel in [
        "logs",
        "info",
        "hooks",
        "COMMIT_EDITMSG",
        "FETCH_HEAD",
        "ORIG_HEAD",
        "MERGE_HEAD",
        "MERGE_MSG",
        "index.lock",
        "packed-refs.lock",
        "shallow.lock",
        "description",
    ] {
        let p = stage_git_dir.join(rel);
        if p.is_dir() {
            let _ = fs::remove_dir_all(&p);
        } else if p.exists() {
            let _ = fs::remove_file(&p);
        }
    }

    if include_hooks {
        let src_hooks = source_git_dir.join("hooks");
        if src_hooks.is_dir() {
            copy_dir_recursive(&src_hooks, &stage_git_dir.join("hooks"))?;
        }
    }

    // Sanitize .git/config from the source repo so remotes are preserved without credentials or bare=true.
    let src_config_path = source_git_dir.join("config");
    let raw_config = fs::read_to_string(&src_config_path).unwrap_or_default();
    let (sanitized_config, redacted_credentials) = sanitize_git_config(&raw_config);
    fs::write(stage_git_dir.join("config"), sanitized_config)
        .context("writing sanitized .git/config")?;

    // If full layout is requested, copy tracked working-tree files only (never untracked secrets like .env).
    if layout == PublishLayout::Full {
        copy_tracked_worktree(repo_root, stage_dir)?;
    }

    let repo_name = name_override
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            repo_root
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
        })
        .unwrap_or_else(|| "repository".to_string());

    let default_branch = run_git_stdout(Some(&stage_git_dir), &["symbolic-ref", "--short", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let head = run_git_stdout(Some(&stage_git_dir), &["rev-parse", "--verify", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let manifest = generate_manifests(stage_dir, &repo_name, layout, default_branch, head)?;

    Ok(StageResult {
        stage_dir: stage_dir.to_path_buf(),
        manifest,
        redacted_credentials,
    })
}

fn copy_tracked_worktree(repo_root: &Path, stage_dir: &Path) -> Result<()> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["ls-files", "-z"])
        .output()
        .context("running git ls-files -z")?;
    if !out.status.success() {
        bail!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    for raw in out.stdout.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        let rel = String::from_utf8_lossy(raw);
        let first_seg = rel.split('/').next().unwrap_or("");
        if PRUNED_DIRS.contains(&first_seg) {
            continue;
        }
        let src = repo_root.join(rel.as_ref());
        let meta = match fs::symlink_metadata(&src) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if !meta.is_file() {
            continue;
        }
        let dst = stage_dir.join(rel.as_ref());
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&src, &dst).with_context(|| format!("copying tracked file {}", src.display()))?;
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        let target = dst.join(entry.file_name());
        if meta.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if meta.is_file() {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Scrubs credentials, `credential.*` sections, `extraHeader` lines, and `bare = true`
/// from a `.git/config` file prior to publishing to a public static bucket.
pub fn sanitize_git_config(raw: &str) -> (String, usize) {
    let mut out = String::new();
    let mut redacted = 0usize;
    let mut skip_section = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let inner = trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase();
            skip_section = inner == "credential" || inner.starts_with("credential ");
            if !skip_section {
                out.push_str(line);
                out.push('\n');
            }
            continue;
        }
        if skip_section {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("extraheader")
            || lower.starts_with("bare = true")
            || lower == "bare=true"
        {
            continue;
        }
        let (clean_line, count) = strip_url_credentials(line);
        redacted += count;
        out.push_str(&clean_line);
        out.push('\n');
    }

    if out.trim().is_empty() {
        out = "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n"
            .to_string();
    }

    (out, redacted)
}

fn strip_url_credentials(line: &str) -> (String, usize) {
    let mut result = line.to_string();
    let mut count = 0usize;
    for scheme in ["https://", "http://"] {
        let mut search_from = 0usize;
        while let Some(rel_idx) = result[search_from..].find(scheme) {
            let start = search_from + rel_idx + scheme.len();
            let rest = &result[start..];
            let authority_end = rest
                .find(|c: char| c == '/' || c.is_whitespace() || c == '"' || c == '\'')
                .unwrap_or(rest.len());
            let authority = &rest[..authority_end];
            if let Some(at_pos) = authority.rfind('@') {
                result.replace_range(start..start + at_pos + 1, "");
                count += 1;
                search_from = start;
            } else {
                search_from = start + authority_end;
            }
        }
    }
    (result, count)
}

pub fn generate_manifests(
    stage_dir: &Path,
    repo_name: &str,
    layout: PublishLayout,
    default_branch: Option<String>,
    head: Option<String>,
) -> Result<RepoManifest> {
    let mut dir_entries: BTreeMap<String, Vec<DirEntryManifest>> = BTreeMap::new();
    let mut file_count = 0usize;
    let mut total_bytes = 0u64;
    let mut pack_count = 0usize;
    let mut loose_object_count = 0usize;
    let mut hasher = Sha1::new();

    collect_dir_recursive(
        stage_dir,
        "",
        &mut dir_entries,
        &mut file_count,
        &mut total_bytes,
        &mut pack_count,
        &mut loose_object_count,
        &mut hasher,
    )?;

    // Write per-directory `.gitscope-index.json` files
    for (rel_dir, entries) in &dir_entries {
        let dir_path = if rel_dir.is_empty() {
            stage_dir.to_path_buf()
        } else {
            stage_dir.join(rel_dir)
        };
        let index = DirIndexManifest {
            version: 1,
            dir: if rel_dir.is_empty() {
                ".".to_string()
            } else {
                rel_dir.clone()
            },
            entries: entries.clone(),
        };
        let json = serde_json::to_string_pretty(&index)?;
        fs::write(dir_path.join(INDEX_FILE_NAME), json)
            .with_context(|| format!("writing {INDEX_FILE_NAME} in {}", dir_path.display()))?;
    }

    // Inline root + .git metadata directories so initial GitScope boot needs 1 HTTP request for discovery
    let mut inline_dirs: BTreeMap<String, Vec<DirEntryManifest>> = BTreeMap::new();
    for (rel_dir, entries) in &dir_entries {
        let should_inline = rel_dir.is_empty()
            || rel_dir == ".git"
            || rel_dir == ".git/refs"
            || rel_dir.starts_with(".git/refs/")
            || rel_dir == ".git/objects"
            || rel_dir == ".git/objects/pack";
        if should_inline {
            let key = if rel_dir.is_empty() {
                ".".to_string()
            } else {
                rel_dir.clone()
            };
            inline_dirs.insert(key, entries.clone());
        }
    }

    let now_secs = unix_secs_now();
    let digest = hex::encode(hasher.finalize());
    let revision = format!("{now_secs}-{}", &digest[..8]);

    let manifest = RepoManifest {
        version: 1,
        name: repo_name.to_string(),
        generated_at: format_iso8601_utc(now_secs),
        revision,
        layout: layout.as_str().to_string(),
        index_file: INDEX_FILE_NAME.to_string(),
        default_branch,
        head,
        stats: RepoManifestStats {
            file_count,
            total_bytes,
            pack_count,
            loose_object_count,
        },
        inline_dirs,
    };

    let manifest_json = serde_json::to_string_pretty(&manifest)?;
    fs::write(stage_dir.join(MANIFEST_FILE_NAME), manifest_json)
        .context("writing .gitscope-manifest.json")?;

    Ok(manifest)
}

#[allow(clippy::too_many_arguments)]
fn collect_dir_recursive(
    root: &Path,
    rel_dir: &str,
    dir_entries: &mut BTreeMap<String, Vec<DirEntryManifest>>,
    file_count: &mut usize,
    total_bytes: &mut u64,
    pack_count: &mut usize,
    loose_object_count: &mut usize,
    hasher: &mut Sha1,
) -> Result<()> {
    let abs_dir = if rel_dir.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel_dir)
    };

    let mut entries = Vec::new();
    let mut subdirs = BTreeSet::new();

    for item in fs::read_dir(&abs_dir)
        .with_context(|| format!("reading directory {}", abs_dir.display()))?
    {
        let item = item?;
        let name = item.file_name().to_string_lossy().to_string();
        if name == MANIFEST_FILE_NAME || name == INDEX_FILE_NAME {
            continue;
        }
        let meta = item.metadata()?;
        let child_rel = if rel_dir.is_empty() {
            name.clone()
        } else {
            format!("{rel_dir}/{name}")
        };
        if meta.is_dir() {
            entries.push(DirEntryManifest {
                name: name.clone(),
                kind: "dir".to_string(),
                size: None,
                mtime_ms: None,
            });
            subdirs.insert(child_rel);
        } else if meta.is_file() {
            let size = meta.len();
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64);
            *file_count += 1;
            *total_bytes += size;
            if child_rel.starts_with(".git/objects/pack/") && child_rel.ends_with(".pack") {
                *pack_count += 1;
            } else if is_loose_object_path(&child_rel) {
                *loose_object_count += 1;
            }
            hasher.update(child_rel.as_bytes());
            hasher.update(b":");
            hasher.update(size.to_le_bytes());
            if let Some(m) = mtime_ms {
                hasher.update(m.to_le_bytes());
            }
            entries.push(DirEntryManifest {
                name,
                kind: "file".to_string(),
                size: Some(size),
                mtime_ms,
            });
        }
    }

    entries.sort_by(|a, b| a.name.cmp(&b.name));
    dir_entries.insert(rel_dir.to_string(), entries);

    for sub in subdirs {
        collect_dir_recursive(
            root,
            &sub,
            dir_entries,
            file_count,
            total_bytes,
            pack_count,
            loose_object_count,
            hasher,
        )?;
    }

    Ok(())
}

fn is_loose_object_path(rel: &str) -> bool {
    let Some(rest) = rel.strip_prefix(".git/objects/") else {
        return false;
    };
    let mut parts = rest.split('/');
    let (Some(fan), Some(hash), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    fan.len() == 2
        && hash.len() == 38
        && fan.bytes().all(|b| b.is_ascii_hexdigit())
        && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Builds the ordered multi-phase `aws s3 sync` plan so immutable Git objects
/// are uploaded before mutable refs/manifests and pruned only afterward.
pub fn build_s3_sync_plan(
    stage_dir: &Path,
    s3_target: &str,
    layout: PublishLayout,
    delete_stale: bool,
    profile: Option<&str>,
    endpoint_url: Option<&str>,
) -> Vec<SyncCommand> {
    let target = s3_target.trim_end_matches('/');
    let stage_str = stage_dir.to_string_lossy().to_string();
    let objects_local = stage_dir
        .join(".git")
        .join("objects")
        .to_string_lossy()
        .to_string();
    let objects_remote = format!("{target}/.git/objects");

    let mut common_flags: Vec<String> = Vec::new();
    if let Some(p) = profile {
        common_flags.push("--profile".to_string());
        common_flags.push(p.to_string());
    }
    if let Some(ep) = endpoint_url {
        common_flags.push("--endpoint-url".to_string());
        common_flags.push(ep.to_string());
    }

    let mut steps = Vec::new();

    // Phase A: Upload immutable Git objects first (no --delete yet)
    let mut phase_a = vec![
        "s3".to_string(),
        "sync".to_string(),
        objects_local.clone(),
        objects_remote.clone(),
        "--cache-control".to_string(),
        "public, max-age=31536000, immutable".to_string(),
    ];
    phase_a.extend(common_flags.clone());
    steps.push(SyncCommand {
        label: "Phase A: upload immutable Git objects".to_string(),
        args: phase_a,
    });

    // Phase A2: Upload working-tree files if full layout
    if layout == PublishLayout::Full {
        let mut phase_a2 = vec![
            "s3".to_string(),
            "sync".to_string(),
            stage_str.clone(),
            target.to_string(),
            "--exclude".to_string(),
            ".git/*".to_string(),
            "--exclude".to_string(),
            MANIFEST_FILE_NAME.to_string(),
            "--exclude".to_string(),
            INDEX_FILE_NAME.to_string(),
            "--exclude".to_string(),
            format!("*/{INDEX_FILE_NAME}"),
            "--cache-control".to_string(),
            "public, max-age=300".to_string(),
        ];
        phase_a2.extend(common_flags.clone());
        steps.push(SyncCommand {
            label: "Phase A2: upload working-tree files".to_string(),
            args: phase_a2,
        });
    }

    // Phase B: Upload mutable refs, HEAD, config, and directory manifests last
    let mut phase_b = vec![
        "s3".to_string(),
        "sync".to_string(),
        stage_str,
        target.to_string(),
        "--exclude".to_string(),
        ".git/objects/*".to_string(),
        "--cache-control".to_string(),
        "no-cache, must-revalidate".to_string(),
    ];
    if delete_stale {
        phase_b.push("--delete".to_string());
    }
    phase_b.extend(common_flags.clone());
    steps.push(SyncCommand {
        label: "Phase B: upload refs and manifests".to_string(),
        args: phase_b,
    });

    // Phase C: Prune old packfiles/objects now that refs & manifests point to the new pack
    if delete_stale {
        let mut phase_c = vec![
            "s3".to_string(),
            "sync".to_string(),
            objects_local,
            objects_remote,
            "--cache-control".to_string(),
            "public, max-age=31536000, immutable".to_string(),
            "--delete".to_string(),
        ];
        phase_c.extend(common_flags);
        steps.push(SyncCommand {
            label: "Phase C: prune obsolete Git objects".to_string(),
            args: phase_c,
        });
    }

    steps
}

fn run_git(dir: Option<&Path>, args: &[&str]) -> Result<()> {
    let mut cmd = Command::new("git");
    if let Some(d) = dir {
        cmd.arg("-C").arg(d);
    }
    let out = cmd
        .args(args)
        .output()
        .with_context(|| format!("spawning git {}", args.join(" ")))?;
    if !out.status.success() {
        return Err(anyhow!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

fn run_git_stdout(dir: Option<&Path>, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new("git");
    if let Some(d) = dir {
        cmd.arg("-C").arg(d);
    }
    let out = cmd
        .args(args)
        .output()
        .with_context(|| format!("spawning git {}", args.join(" ")))?;
    if !out.status.success() {
        return Err(anyhow!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn read_git_config(repo_root: &Path, key: &str) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["config", "--get", key])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if val.is_empty() {
        None
    } else {
        Some(val)
    }
}

fn unix_secs_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn unix_millis_now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Converts a Unix timestamp (seconds) into an RFC-3339 UTC timestamp string
/// without pulling in external datetime crates.
fn format_iso8601_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil_from_days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn percent_encode_query_value(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if a.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':' | '*')
            }) {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_git_config_strips_credentials_and_bare() {
        let raw = r#"[core]
	repositoryformatversion = 0
	bare = true
[remote "origin"]
	url = https://alice:ghp_secret123@github.com/org/repo.git
	fetch = +refs/heads/*:refs/remotes/origin/*
[credential]
	helper = store
[http]
	extraHeader = AUTHORIZATION: basic abc
	sslVerify = true
"#;
        let (clean, count) = sanitize_git_config(raw);
        assert_eq!(count, 1);
        assert!(!clean.contains("ghp_secret123"));
        assert!(!clean.contains("alice:"));
        assert!(clean.contains("https://github.com/org/repo.git"));
        assert!(!clean.contains("bare = true"));
        assert!(!clean.contains("[credential]"));
        assert!(!clean.contains("extraHeader"));
        assert!(clean.contains("sslVerify = true"));
    }

    #[test]
    fn build_s3_sync_plan_orders_objects_before_manifests_and_prunes_last() {
        let stage = Path::new("/tmp/stage-repo");
        let plan = build_s3_sync_plan(
            stage,
            "s3://my-bucket/repos/app/",
            PublishLayout::GitOnly,
            true,
            Some("prod"),
            Some("https://r2.example.com"),
        );
        assert_eq!(plan.len(), 3);
        assert!(plan[0].label.contains("Phase A"));
        assert!(!plan[0].args.contains(&"--delete".to_string()));
        assert!(plan[0].args.contains(&"prod".to_string()));
        assert!(plan[0].args.contains(&"https://r2.example.com".to_string()));

        assert!(plan[1].label.contains("Phase B"));
        assert!(plan[1].args.contains(&"--delete".to_string()));
        assert!(plan[1]
            .args
            .contains(&"no-cache, must-revalidate".to_string()));

        assert!(plan[2].label.contains("Phase C"));
        assert!(plan[2].args.contains(&"--delete".to_string()));
    }

    #[test]
    fn format_iso8601_utc_epoch_and_known_date() {
        assert_eq!(format_iso8601_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_iso8601_utc(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn stage_and_manifest_creates_valid_manifests_and_preserves_notes() {
        let base = std::env::temp_dir().join(format!(
            "gitscope-publish-test-{}-{}",
            std::process::id(),
            unix_millis_now()
        ));
        let repo = base.join("repo");
        let out_git_only = base.join("out-git-only");
        let out_full = base.join("out-full");
        fs::create_dir_all(&repo).unwrap();

        run_git(Some(&repo), &["init", "-b", "main"]).unwrap();
        run_git(Some(&repo), &["config", "user.name", "Test User"]).unwrap();
        run_git(Some(&repo), &["config", "user.email", "test@example.com"]).unwrap();
        run_git(
            Some(&repo),
            &[
                "remote",
                "add",
                "origin",
                "https://user:topsecret@github.com/SimiaCryptus/demo.git",
            ],
        )
        .unwrap();

        fs::write(repo.join("README.md"), "# Demo\n").unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src/lib.rs"), "pub fn ok() -> bool { true }\n").unwrap();
        fs::write(repo.join(".env"), "SECRET_KEY=do-not-publish\n").unwrap();
        fs::write(repo.join(".gitignore"), ".env\n").unwrap();

        run_git(
            Some(&repo),
            &["add", "README.md", "src/lib.rs", ".gitignore"],
        )
        .unwrap();
        run_git(Some(&repo), &["commit", "-m", "Initial commit"]).unwrap();
        run_git(
            Some(&repo),
            &["notes", "--ref=mcs", "add", "-m", "MCS-Version: 1\n"],
        )
        .unwrap();

        // Add a local hook that should be excluded by default
        fs::create_dir_all(repo.join(".git/hooks")).unwrap();
        fs::write(repo.join(".git/hooks/pre-commit"), "#!/bin/sh\nexit 0\n").unwrap();

        // 1. Test git-only layout
        let res = stage_and_manifest(
            &repo,
            &repo.join(".git"),
            &out_git_only,
            PublishLayout::GitOnly,
            Some("demo-repo"),
            true,
            false,
        )
        .unwrap();

        assert_eq!(res.redacted_credentials, 1);
        assert_eq!(res.manifest.name, "demo-repo");
        assert_eq!(res.manifest.layout, "git-only");
        assert_eq!(res.manifest.default_branch.as_deref(), Some("main"));
        assert!(res.manifest.head.is_some());
        assert_eq!(res.manifest.stats.pack_count, 1);
        assert_eq!(res.manifest.stats.loose_object_count, 0);
        assert!(out_git_only.join(MANIFEST_FILE_NAME).is_file());
        assert!(out_git_only.join(INDEX_FILE_NAME).is_file());
        assert!(!out_git_only.join("README.md").exists());
        assert!(!out_git_only.join(".git/hooks").exists());

        let packed_refs = fs::read_to_string(out_git_only.join(".git/packed-refs")).unwrap();
        assert!(packed_refs.contains("refs/heads/main"));
        assert!(packed_refs.contains("refs/notes/mcs"));

        let staged_cfg = fs::read_to_string(out_git_only.join(".git/config")).unwrap();
        assert!(!staged_cfg.contains("topsecret"));

        // 2. Test full layout (includes tracked files, excludes untracked .env)
        let res_full = stage_and_manifest(
            &repo,
            &repo.join(".git"),
            &out_full,
            PublishLayout::Full,
            None,
            true,
            false,
        )
        .unwrap();
        assert_eq!(res_full.manifest.layout, "full");
        assert!(out_full.join("README.md").is_file());
        assert!(out_full.join("src/lib.rs").is_file());
        assert!(out_full.join("src").join(INDEX_FILE_NAME).is_file());
        assert!(!out_full.join(".env").exists());

        let _ = fs::remove_dir_all(&base);
    }
}
