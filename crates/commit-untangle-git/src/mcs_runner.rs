use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use commit_untangle_core::bytes::RawBytes;
use commit_untangle_core::mcs::{
    compact_unified_diff, format_replaced_file_script, McsShell, ReplacedFile,
};

use crate::notes::EMPTY_TREE_OID;
use crate::tempdir::TempDir;
use crate::worktree::TempWorktree;
use crate::GitError;

const MAX_OUTPUT_TAIL_CHARS: usize = 6_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SedFlavor {
    Gnu,
    Bsd,
    Unknown,
}

impl SedFlavor {
    pub fn as_hint(self) -> &'static str {
        match self {
            Self::Gnu => "GNU sed (`sed -i 's/a/b/g' file` works without backup suffix)",
            Self::Bsd => "BSD sed (`sed -i '' 's/a/b/g' file` requires empty backup suffix)",
            Self::Unknown => "unknown sed flavor (prefer portable temp-file redirection)",
        }
    }
}

/// Restricted-`PATH` execution sandbox containing symlinks strictly to approved tools.
#[derive(Debug)]
pub struct ToolSandbox {
    _bin_dir: TempDir,
    _home_dir: TempDir,
    bin_path: PathBuf,
    home_path: PathBuf,
    available_tools: Vec<String>,
    resolved_paths: Vec<(String, PathBuf)>,
    sed_flavor: SedFlavor,
}

impl ToolSandbox {
    /// Resolves `default_tools` (silently skipping unavailable ones) and `extra_tools`
    /// (failing fast if any requested tool is missing from host `PATH`), and builds a
    /// restricted symlink directory.
    pub fn new(default_tools: &[&str], extra_tools: &[String]) -> Result<Self, GitError> {
        let host_paths = host_tool_search_dirs();

        let mut seen = BTreeSet::new();
        let mut resolved_paths: Vec<(String, PathBuf)> = Vec::new();

        for &tool in default_tools {
            let name = tool.trim();
            if name.is_empty() || !seen.insert(name.to_owned()) {
                continue;
            }
            if let Some(full) = find_on_path(name, &host_paths) {
                resolved_paths.push((name.to_owned(), full));
            }
        }

        for raw in extra_tools {
            let name = raw.trim();
            if name.is_empty() {
                continue;
            }
            if !seen.insert(name.to_owned()) {
                continue;
            }
            let Some(full) = find_on_path(name, &host_paths) else {
                return Err(GitError::Precondition(format!(
                    "requested whitelisted tool `{name}` not found on PATH"
                )));
            };
            resolved_paths.push((name.to_owned(), full));
        }

        let bin_dir = TempDir::new("git-mcs-bin")?;
        let home_dir = TempDir::new("git-mcs-home")?;

        for (name, target) in &resolved_paths {
            let link_path = bin_dir.path().join(name);
            link_executable(target, &link_path)?;
        }

        let sed_flavor = resolved_paths
            .iter()
            .find(|(n, _)| n == "sed")
            .map(|(_, p)| probe_sed_flavor(p))
            .unwrap_or(SedFlavor::Unknown);

        let available_tools = resolved_paths.iter().map(|(n, _)| n.clone()).collect();
        let bin_path = bin_dir.path().to_path_buf();
        let home_path = home_dir.path().to_path_buf();

        Ok(Self {
            _bin_dir: bin_dir,
            _home_dir: home_dir,
            bin_path,
            home_path,
            available_tools,
            resolved_paths,
            sed_flavor,
        })
    }

    pub fn available_tools(&self) -> &[String] {
        &self.available_tools
    }

    pub fn sed_flavor(&self) -> SedFlavor {
        self.sed_flavor
    }

    pub fn bin_path(&self) -> &Path {
        &self.bin_path
    }

    pub fn home_path(&self) -> &Path {
        &self.home_path
    }

    pub fn resolve_tool(&self, name: &str) -> Option<&Path> {
        self.resolved_paths
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, p)| p.as_path())
    }

    /// Creates a temporary bin directory containing all sandboxed tools plus `git`, `rm`, `cat`,
    /// and `mkdir`, used when executing a full rendered MCS script (body + optimized residual).
    fn create_verify_bin_dir(&self) -> Result<TempDir, GitError> {
        let dir = TempDir::new("git-mcs-verify-bin")?;
        let mut present = BTreeSet::new();
        for (name, target) in &self.resolved_paths {
            present.insert(name.as_str());
            link_executable(target, &dir.path().join(name))?;
        }
        let required_residual_tools = ["git", "rm", "cat", "mkdir"];
        let missing: Vec<&str> = required_residual_tools
            .iter()
            .copied()
            .filter(|t| !present.contains(t))
            .collect();
        if !missing.is_empty() {
            let host_paths = host_tool_search_dirs();
            for tool in missing {
                if let Some(path) = find_on_path(tool, &host_paths) {
                    link_executable(&path, &dir.path().join(tool))?;
                } else if tool == "git" {
                    return Err(GitError::Precondition(
                        "`git` executable not found on PATH".to_owned(),
                    ));
                }
            }
        }
        Ok(dir)
    }
}

/// Optimized residual between two Git trees:
/// - `deleted_files`: pure deletions (`rm -f -- '...'`)
/// - `replaced_files`: regular UTF-8 files where `cat > '...' <<'DELIM'` is smaller than `-U0` diff
/// - `patch`: `-U0` binary-safe diff for all remaining changes (`git apply --unidiff-zero --binary`)
#[derive(Clone, Debug, Default)]
pub struct OptimizedResidual {
    pub deleted_files: Vec<String>,
    pub replaced_files: Vec<ReplacedFile>,
    pub patch: RawBytes,
}

#[derive(Clone, Debug)]
pub struct McsEvalResult {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub mid_tree: Option<String>,
    pub deleted_files: Vec<String>,
    pub replaced_files: Vec<ReplacedFile>,
    pub residual: RawBytes,
    pub roundtrip_verified: bool,
    pub verify_error: Option<String>,
}

/// Reusable RAII scratch worktree evaluator for iterative MCS derivation and verification.
#[derive(Debug)]
pub struct McsWorktreeEvaluator {
    base_commit: String,
    worktree: TempWorktree,
    original_dot_git: Vec<u8>,
}

impl McsWorktreeEvaluator {
    pub fn open(repo_root: &Path, base_commit: &str) -> Result<Self, GitError> {
        let worktree = if base_commit.trim() == EMPTY_TREE_OID {
            TempWorktree::open_empty(repo_root)?
        } else {
            TempWorktree::open(repo_root, base_commit)?
        };
        let original_dot_git = fs::read(worktree.path().join(".git"))?;
        Ok(Self {
            base_commit: base_commit.to_owned(),
            worktree,
            original_dot_git,
        })
    }

    pub fn worktree_path(&self) -> &Path {
        self.worktree.path()
    }

    /// Resets the scratch worktree back to a pristine checkout of `base_commit`.
    pub fn reset_to_base(&self) -> Result<(), GitError> {
        // Restore `.git` file if a prior failing script somehow damaged it.
        let dot_git_path = self.worktree.path().join(".git");
        if fs::read(&dot_git_path).ok().as_deref() != Some(self.original_dot_git.as_slice()) {
            fs::write(&dot_git_path, &self.original_dot_git)?;
        }

        if self.base_commit.trim() == EMPTY_TREE_OID {
            run_git_in_dir(self.worktree.path(), &["read-tree", "--empty"], None)?;
            run_git_in_dir(self.worktree.path(), &["clean", "-fdx", "-q"], None)?;
            return Ok(());
        }

        run_git_in_dir(
            self.worktree.path(),
            &["reset", "--hard", "--quiet", &self.base_commit],
            None,
        )?;
        run_git_in_dir(self.worktree.path(), &["clean", "-fdx", "-q"], None)?;
        Ok(())
    }

    /// Runs `<shell> -n` syntax validation on `body` without executing it.
    pub fn syntax_check(
        &self,
        shell: McsShell,
        body: &str,
        sandbox: &ToolSandbox,
    ) -> Result<(), String> {
        let shell_bin = sandbox.resolve_tool(shell.as_str()).ok_or_else(|| {
            format!(
                "shell `{}` is not available in the tool sandbox",
                shell.as_str()
            )
        })?;

        let mut cmd = Command::new(shell_bin);
        cmd.arg("-n").current_dir(self.worktree.path());
        configure_sandbox_env(&mut cmd, sandbox.bin_path(), sandbox.home_path());
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("failed to spawn `{}` -n: {e}", shell.as_str()))?;

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(body.as_bytes());
        }

        let out = child
            .wait_with_output()
            .map_err(|e| format!("syntax check failed: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
        }
    }

    /// Evaluates a candidate script body on a clean checkout of `base_commit`:
    /// 1. Resets worktree to `base`.
    /// 2. Runs `body` inside the restricted-`PATH` sandbox with hard timeout.
    /// 3. Stages all resulting changes (`git add -A`) and computes `mid_tree = git write-tree`.
    /// 4. Computes `residual = git diff --binary --full-index <mid_tree> <tip_tree>`.
    /// 5. Round-trip verifies applying `residual` yields `tip_tree` exactly.
    pub fn evaluate_body(
        &self,
        shell: McsShell,
        body: &str,
        tip_tree: &str,
        sandbox: &ToolSandbox,
        timeout_secs: u64,
    ) -> Result<McsEvalResult, GitError> {
        self.reset_to_base()?;

        let mut script_bytes = Vec::new();
        script_bytes.extend_from_slice(shell.preamble().as_bytes());
        script_bytes.push(b'\n');
        script_bytes.extend_from_slice(body.as_bytes());
        if !body.ends_with('\n') {
            script_bytes.push(b'\n');
        }

        let shell_bin = sandbox.resolve_tool(shell.as_str()).ok_or_else(|| {
            GitError::Precondition(format!(
                "shell `{}` is not available in sandbox PATH",
                shell.as_str()
            ))
        })?;

        let exec = run_sandboxed_script(
            shell_bin,
            &script_bytes,
            self.worktree.path(),
            sandbox.bin_path(),
            sandbox.home_path(),
            timeout_secs,
        )?;

        if !exec.success {
            return Ok(McsEvalResult {
                success: false,
                exit_code: exec.exit_code,
                timed_out: exec.timed_out,
                stdout_tail: exec.stdout_tail,
                stderr_tail: exec.stderr_tail,
                mid_tree: None,
                deleted_files: Vec::new(),
                replaced_files: Vec::new(),
                residual: RawBytes::default(),
                roundtrip_verified: false,
                verify_error: None,
            });
        }

        if fs::read(self.worktree.path().join(".git")).ok().as_deref()
            != Some(self.original_dot_git.as_slice())
        {
            return Ok(McsEvalResult {
                success: true,
                exit_code: exec.exit_code,
                timed_out: false,
                stdout_tail: exec.stdout_tail,
                stderr_tail: exec.stderr_tail,
                mid_tree: None,
                deleted_files: Vec::new(),
                replaced_files: Vec::new(),
                residual: RawBytes::default(),
                roundtrip_verified: false,
                verify_error: Some("candidate script modified `.git` metadata".to_owned()),
            });
        }

        run_git_in_dir(self.worktree.path(), &["add", "-A"], None)?;
        let mid_tree = String::from_utf8_lossy(&run_git_in_dir(
            self.worktree.path(),
            &["write-tree"],
            None,
        )?)
        .trim()
        .to_owned();

        if mid_tree == tip_tree {
            return Ok(McsEvalResult {
                success: true,
                exit_code: exec.exit_code,
                timed_out: false,
                stdout_tail: exec.stdout_tail,
                stderr_tail: exec.stderr_tail,
                mid_tree: Some(mid_tree),
                deleted_files: Vec::new(),
                replaced_files: Vec::new(),
                residual: RawBytes::default(),
                roundtrip_verified: true,
                verify_error: None,
            });
        }

        let opt_res = compute_optimized_residual(self.worktree.path(), &mid_tree, tip_tree, &[])?;

        // Round-trip verify: deleting `deleted_files`, writing `replaced_files`, and applying
        // `patch` (`--unidiff-zero`) on top of `mid_tree` must yield `tip_tree` exactly.
        for rel in &opt_res.deleted_files {
            let full = self.worktree.path().join(rel);
            let _ = fs::remove_file(&full);
        }
        for rf in &opt_res.replaced_files {
            let full = self.worktree.path().join(&rf.path);
            if let Some(parent) = full.parent() {
                if !parent.as_os_str().is_empty() {
                    let _ = fs::create_dir_all(parent);
                }
            }
            if let Err(err) = fs::write(&full, rf.content.as_bytes()) {
                let err_msg = format!("residual file write failed for `{}`: {err}", rf.path);
                return Ok(McsEvalResult {
                    success: true,
                    exit_code: exec.exit_code,
                    timed_out: false,
                    stdout_tail: exec.stdout_tail,
                    stderr_tail: exec.stderr_tail,
                    mid_tree: Some(mid_tree),
                    deleted_files: opt_res.deleted_files,
                    replaced_files: opt_res.replaced_files,
                    residual: opt_res.patch,
                    roundtrip_verified: false,
                    verify_error: Some(err_msg),
                });
            }
        }
        if !opt_res.patch.is_empty() {
            let apply_res = run_git_in_dir(
                self.worktree.path(),
                &["apply", "--unidiff-zero", "--binary", "--allow-empty", "-"],
                Some(opt_res.patch.as_slice()),
            );
            if let Err(err) = apply_res {
                return Ok(McsEvalResult {
                    success: true,
                    exit_code: exec.exit_code,
                    timed_out: false,
                    stdout_tail: exec.stdout_tail,
                    stderr_tail: exec.stderr_tail,
                    mid_tree: Some(mid_tree),
                    deleted_files: opt_res.deleted_files,
                    replaced_files: opt_res.replaced_files,
                    residual: opt_res.patch,
                    roundtrip_verified: false,
                    verify_error: Some(format!("residual git apply failed: {err}")),
                });
            }
        }

        run_git_in_dir(self.worktree.path(), &["add", "-A"], None)?;
        let final_tree = String::from_utf8_lossy(&run_git_in_dir(
            self.worktree.path(),
            &["write-tree"],
            None,
        )?)
        .trim()
        .to_owned();

        let verified = final_tree == tip_tree;
        let verify_error = if verified {
            None
        } else {
            Some(format!(
                "round-trip tree mismatch: expected {tip_tree}, got {final_tree}"
            ))
        };

        Ok(McsEvalResult {
            success: true,
            exit_code: exec.exit_code,
            timed_out: false,
            stdout_tail: exec.stdout_tail,
            stderr_tail: exec.stderr_tail,
            mid_tree: Some(mid_tree),
            deleted_files: opt_res.deleted_files,
            replaced_files: opt_res.replaced_files,
            residual: opt_res.patch,
            roundtrip_verified: verified,
            verify_error,
        })
    }

    /// Clean-room verification of a complete rendered MCS script (body + optional residual heredoc).
    pub fn verify_full_script(
        &self,
        full_script: &[u8],
        shell: McsShell,
        tip_tree: &str,
        sandbox: &ToolSandbox,
        timeout_secs: u64,
    ) -> Result<bool, GitError> {
        self.reset_to_base()?;
        let shell_bin = sandbox.resolve_tool(shell.as_str()).ok_or_else(|| {
            GitError::Precondition(format!(
                "shell `{}` is not available in sandbox PATH",
                shell.as_str()
            ))
        })?;
        let verify_bin = sandbox.create_verify_bin_dir()?;
        let exec = run_sandboxed_script(
            shell_bin,
            full_script,
            self.worktree.path(),
            verify_bin.path(),
            sandbox.home_path(),
            timeout_secs,
        )?;
        if !exec.success {
            return Ok(false);
        }
        if fs::read(self.worktree.path().join(".git")).ok().as_deref()
            != Some(self.original_dot_git.as_slice())
        {
            return Ok(false);
        }
        run_git_in_dir(self.worktree.path(), &["add", "-A"], None)?;
        let final_tree = String::from_utf8_lossy(&run_git_in_dir(
            self.worktree.path(),
            &["write-tree"],
            None,
        )?)
        .trim()
        .to_owned();
        Ok(final_tree == tip_tree)
    }
}

struct ScriptExecOutput {
    success: bool,
    exit_code: Option<i32>,
    timed_out: bool,
    stdout_tail: String,
    stderr_tail: String,
}

fn configure_sandbox_env(cmd: &mut Command, bin_path: &Path, home_path: &Path) {
    cmd.env_clear()
        .env("PATH", bin_path)
        .env("HOME", home_path)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("TZ", "UTC")
        .env("GIT_TERMINAL_PROMPT", "0");

    #[cfg(windows)]
    {
        for key in [
            "SYSTEMROOT",
            "WINDIR",
            "SystemDrive",
            "COMSPEC",
            "PATHEXT",
            "TEMP",
            "TMP",
        ] {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
    }
}

fn run_sandboxed_script(
    shell_bin: &Path,
    script_bytes: &[u8],
    worktree_dir: &Path,
    bin_path: &Path,
    home_path: &Path,
    timeout_secs: u64,
) -> Result<ScriptExecOutput, GitError> {
    if !shell_bin.exists() {
        return Err(GitError::Precondition(format!(
            "shell `{}` is not available in sandbox PATH",
            shell_bin.display()
        )));
    }

    let log_dir = TempDir::new("git-mcs-exec")?;
    let stdout_path = log_dir.path().join("stdout.log");
    let stderr_path = log_dir.path().join("stderr.log");
    let stdout_file = fs::File::create(&stdout_path)?;
    let stderr_file = fs::File::create(&stderr_path)?;

    let mut cmd = Command::new(shell_bin);
    cmd.arg("-s").current_dir(worktree_dir);
    configure_sandbox_env(&mut cmd, bin_path, home_path);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    let mut child = cmd.spawn()?;
    let pid = child.id();

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(script_bytes);
    }

    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let status = child.wait();
        let _ = tx.send(status);
    });

    match rx.recv_timeout(Duration::from_secs(timeout_secs)) {
        Ok(Ok(status)) => {
            let _ = handle.join();
            let stdout_tail = read_tail(&stdout_path, MAX_OUTPUT_TAIL_CHARS);
            let stderr_tail = read_tail(&stderr_path, MAX_OUTPUT_TAIL_CHARS);
            Ok(ScriptExecOutput {
                success: status.success(),
                exit_code: status.code(),
                timed_out: false,
                stdout_tail,
                stderr_tail,
            })
        }
        Ok(Err(e)) => {
            let _ = handle.join();
            Err(GitError::Io(e))
        }
        Err(_) => {
            kill_process_group(pid);
            let _ = handle.join();
            let stdout_tail = read_tail(&stdout_path, MAX_OUTPUT_TAIL_CHARS);
            let stderr_raw = read_tail(&stderr_path, MAX_OUTPUT_TAIL_CHARS);
            let stderr_tail = if stderr_raw.is_empty() {
                format!("TIMEOUT after {timeout_secs}s")
            } else {
                format!("TIMEOUT after {timeout_secs}s\n{stderr_raw}")
            };
            Ok(ScriptExecOutput {
                success: false,
                exit_code: None,
                timed_out: true,
                stdout_tail,
                stderr_tail,
            })
        }
    }
}

fn ls_tree_blob_mode_and_oid(dir: &Path, tree: &str, path: &str) -> Option<(String, String)> {
    let out = run_git_in_dir(dir, &["ls-tree", tree, "--", path], None).ok()?;
    let line = std::str::from_utf8(&out).ok()?.lines().next()?;
    let (meta, _) = line.split_once('\t')?;
    let mut parts = meta.split_whitespace();
    let mode = parts.next()?.to_owned();
    let kind = parts.next()?;
    let oid = parts.next()?.to_owned();
    if kind == "blob" {
        Some((mode, oid))
    } else {
        None
    }
}

/// Computes an optimized residual between `from_tree` and `to_tree`:
/// 1. Pure file deletions (`D`) become compact `rm -f -- '<path>'` commands.
/// 2. Modified/added regular UTF-8 text files (`100644`, ending in `\n`) where whole-file
///    `cat > '<path>' <<'DELIM'` is strictly smaller than their `-U0` diff become `replaced_files`.
/// 3. All remaining changes use 0-context (`-U0`) binary-safe unified diffs.
pub fn compute_optimized_residual(
    dir: &Path,
    from_tree: &str,
    to_tree: &str,
    pathspecs: &[String],
) -> Result<OptimizedResidual, GitError> {
    let mut ns_args: Vec<&str> = vec!["diff", "-M", "--name-status", "-z", from_tree, to_tree];
    if !pathspecs.is_empty() {
        ns_args.push("--");
        for p in pathspecs {
            ns_args.push(p.as_str());
        }
    }
    let ns_bytes = run_git_in_dir(dir, &ns_args, None)?;
    if ns_bytes.is_empty() {
        return Ok(OptimizedResidual::default());
    }

    let tokens: Vec<&[u8]> = ns_bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .collect();

    let mut deleted_files: Vec<String> = Vec::new();
    let mut candidates: Vec<(bool, String)> = Vec::new(); // (is_added, path)
    let mut patch_paths: Vec<String> = Vec::new();
    let mut has_non_utf8 = false;

    let mut i = 0usize;
    while i < tokens.len() {
        let Ok(status) = std::str::from_utf8(tokens[i]) else {
            has_non_utf8 = true;
            break;
        };
        i += 1;
        if status.starts_with('R') || status.starts_with('C') {
            if i + 1 >= tokens.len() {
                break;
            }
            match (
                std::str::from_utf8(tokens[i]),
                std::str::from_utf8(tokens[i + 1]),
            ) {
                (Ok(old_p), Ok(new_p)) => {
                    patch_paths.push(old_p.to_owned());
                    patch_paths.push(new_p.to_owned());
                }
                _ => {
                    has_non_utf8 = true;
                    break;
                }
            }
            i += 2;
        } else {
            if i >= tokens.len() {
                break;
            }
            let Ok(path) = std::str::from_utf8(tokens[i]) else {
                has_non_utf8 = true;
                break;
            };
            i += 1;
            match status {
                "D" => deleted_files.push(path.to_owned()),
                "M" => candidates.push((false, path.to_owned())),
                "A" => candidates.push((true, path.to_owned())),
                _ => patch_paths.push(path.to_owned()),
            }
        }
    }

    if has_non_utf8 {
        let mut fallback_args: Vec<&str> = vec![
            "diff",
            "-M",
            "-U0",
            "--binary",
            "--full-index",
            from_tree,
            to_tree,
        ];
        if !pathspecs.is_empty() {
            fallback_args.push("--");
            for p in pathspecs {
                fallback_args.push(p.as_str());
            }
        }
        let full = run_git_in_dir(dir, &fallback_args, None)?;
        return Ok(OptimizedResidual {
            deleted_files: Vec::new(),
            replaced_files: Vec::new(),
            patch: RawBytes::new(compact_unified_diff(&full)),
        });
    }

    let mut replaced_files: Vec<ReplacedFile> = Vec::new();
    for (is_added, path) in candidates {
        let mut picked_replace = false;
        if let Some((to_mode, to_oid)) = ls_tree_blob_mode_and_oid(dir, to_tree, &path) {
            let mode_ok = if is_added {
                to_mode == "100644"
            } else {
                to_mode == "100644"
                    && ls_tree_blob_mode_and_oid(dir, from_tree, &path)
                        .map(|(m, _)| m == "100644")
                        .unwrap_or(false)
            };
            if mode_ok {
                if let Ok(blob_bytes) = run_git_in_dir(dir, &["cat-file", "blob", &to_oid], None) {
                    if !blob_bytes.contains(&0) {
                        if let Ok(content) = std::str::from_utf8(&blob_bytes) {
                            if content.ends_with('\n') {
                                let rf = ReplacedFile {
                                    path: path.clone(),
                                    content: content.to_owned(),
                                };
                                let rep_len = format_replaced_file_script(&rf).len();
                                if let Ok(file_diff) = run_git_in_dir(
                                    dir,
                                    &[
                                        "diff",
                                        "-M",
                                        "-U0",
                                        "--binary",
                                        "--full-index",
                                        from_tree,
                                        to_tree,
                                        "--",
                                        &path,
                                    ],
                                    None,
                                ) {
                                    let compact_diff_len = compact_unified_diff(&file_diff).len();
                                    if rep_len < compact_diff_len {
                                        replaced_files.push(rf);
                                        picked_replace = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if !picked_replace {
            patch_paths.push(path);
        }
    }

    let patch = if patch_paths.is_empty() {
        RawBytes::default()
    } else {
        let mut patch_args: Vec<&str> = vec![
            "diff",
            "-M",
            "-U0",
            "--binary",
            "--full-index",
            "--diff-filter=d",
            from_tree,
            to_tree,
            "--",
        ];
        for p in &patch_paths {
            patch_args.push(p.as_str());
        }
        let raw_patch = run_git_in_dir(dir, &patch_args, None)?;
        RawBytes::new(compact_unified_diff(&raw_patch))
    };

    Ok(OptimizedResidual {
        deleted_files,
        replaced_files,
        patch,
    })
}

fn run_git_in_dir(
    dir: &Path,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
) -> Result<Vec<u8>, GitError> {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .arg("-c")
        .arg("core.quotePath=false")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }

    let mut child = cmd.spawn()?;
    if let Some(input) = stdin_bytes {
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(input)?;
        }
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(GitError::CommandFailed {
            cmd: format!("git {}", args.join(" ")),
            code: out.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        });
    }
    Ok(out.stdout)
}

/// Result of probing a command name against the host `PATH` using the same
/// search rules as [`ToolSandbox`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedHostTool {
    /// Path found on `PATH` (may be a symlink, shim, or wrapper).
    pub path: PathBuf,
    /// Canonicalized `realpath` if resolvable, otherwise identical to `path`.
    pub realpath: PathBuf,
}

/// Probes `name` against the host `PATH` using the same search directories and
/// Windows executable-extension rules as [`ToolSandbox::new`].
pub fn probe_host_tool(name: &str) -> Option<ResolvedHostTool> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let dirs = host_tool_search_dirs();
    let path = find_on_path(trimmed, &dirs)?;
    let realpath = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    Some(ResolvedHostTool { path, realpath })
}

fn host_tool_search_dirs() -> Vec<PathBuf> {
    #[allow(unused_mut)]
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();

    #[cfg(windows)]
    if let Some(git_path) = find_on_path("git", &dirs) {
        let mut cur = git_path.parent();
        for _ in 0..3 {
            let Some(dir) = cur else { break };
            // Prefer `usr\bin` over `bin`: Git for Windows's `bin\bash.exe`
            // wrapper unconditionally prepends `usr\bin` to `PATH`, bypassing
            // the sandbox's restricted `PATH`.
            let usr_bin = dir.join("usr").join("bin");
            if usr_bin.is_dir() {
                dirs.retain(|d| d != &usr_bin);
                let insert_at = dirs
                    .iter()
                    .position(|d| d == &dir.join("bin"))
                    .unwrap_or(dirs.len());
                dirs.insert(insert_at, usr_bin);
            }
            let bin = dir.join("bin");
            if bin.is_dir() && !dirs.iter().any(|d| d == &bin) {
                dirs.push(bin);
            }
            cur = dir.parent();
        }
    }

    dirs
}

fn find_on_path(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in dirs {
        #[cfg(windows)]
        {
            if Path::new(name).extension().is_some() {
                let candidate = dir.join(name);
                if is_executable_file(&candidate) {
                    return Some(candidate);
                }
            } else {
                for ext in ["", ".exe", ".cmd", ".bat"] {
                    let candidate = dir.join(format!("{name}{ext}"));
                    if is_executable_file(&candidate) {
                        return Some(candidate);
                    }
                }
            }
        }
        #[cfg(not(windows))]
        {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match fs::metadata(path) {
        Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

#[cfg(unix)]
fn link_executable(target: &Path, link_path: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link_path)
}

#[cfg(not(unix))]
fn link_executable(target: &Path, link_path: &Path) -> std::io::Result<()> {
    // On Windows, MSYS2/Git-for-Windows binaries depend on DLLs in their own
    // directory, so copying an `.exe` into a bare temp directory breaks DLL
    // loading. Emit a POSIX wrapper script that execs the original binary.
    let posix_target = target.to_string_lossy().replace('\\', "/");
    let escaped = posix_target.replace('\'', "'\\''");
    let script = format!("#!/bin/sh\nexec '{escaped}' \"$@\"\n");
    fs::write(link_path, script)
}

fn probe_sed_flavor(sed_path: &Path) -> SedFlavor {
    match Command::new(sed_path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
    {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            if text.contains("GNU sed") {
                SedFlavor::Gnu
            } else {
                SedFlavor::Unknown
            }
        }
        Ok(_) => SedFlavor::Bsd,
        Err(_) => SedFlavor::Unknown,
    }
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    unsafe {
        let pgid = pid as libc::pid_t;
        libc::kill(-pgid, libc::SIGKILL);
        libc::kill(pgid, libc::SIGKILL);
    }
}

#[cfg(windows)]
fn kill_process_group(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(any(unix, windows)))]
fn kill_process_group(_pid: u32) {}

fn read_tail(path: &Path, max_chars: usize) -> String {
    let raw = fs::read(path).unwrap_or_default();
    let s = String::from_utf8_lossy(&raw);
    let count = s.chars().count();
    if count <= max_chars {
        s.into_owned()
    } else {
        s.chars().skip(count - max_chars).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GitCliBackend;
    use commit_untangle_core::mcs::{
        McsMetadata, McsMetric, McsScript, DEFAULT_ALLOWED_TOOLS, DEFAULT_NOTES_REF,
        MCS_FORMAT_VERSION,
    };

    fn init_temp_repo() -> (TempDir, GitCliBackend, String, String, String, String) {
        let dir = TempDir::new("git-mcs-repo-test").unwrap();
        let root = dir.path();

        run_git_in_dir(root, &["init", "-q"], None).unwrap();
        run_git_in_dir(root, &["config", "user.name", "Test User"], None).unwrap();
        run_git_in_dir(root, &["config", "user.email", "test@example.com"], None).unwrap();

        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/a.txt"), "hello LegacyClient\nkeep me\n").unwrap();
        fs::write(root.join("src/b.txt"), "use LegacyClient;\n").unwrap();
        run_git_in_dir(root, &["add", "-A"], None).unwrap();
        run_git_in_dir(root, &["commit", "-q", "-m", "initial"], None).unwrap();

        let base = String::from_utf8(run_git_in_dir(root, &["rev-parse", "HEAD"], None).unwrap())
            .unwrap()
            .trim()
            .to_owned();

        fs::write(
            root.join("src/a.txt"),
            "hello HttpClient\nkeep me\n// extra manual line\n",
        )
        .unwrap();
        fs::write(root.join("src/b.txt"), "use HttpClient;\n").unwrap();
        run_git_in_dir(root, &["add", "-A"], None).unwrap();
        run_git_in_dir(root, &["commit", "-q", "-m", "migrate client"], None).unwrap();

        let tip = String::from_utf8(run_git_in_dir(root, &["rev-parse", "HEAD"], None).unwrap())
            .unwrap()
            .trim()
            .to_owned();

        let (backend, _) = GitCliBackend::discover(root).unwrap();
        let base_tree = backend.resolve_tree_oid(&base).unwrap();
        let tip_tree = backend.resolve_tree_oid(&tip).unwrap();
        (dir, backend, base, tip, base_tree, tip_tree)
    }

    #[test]
    fn notes_crud_preserves_exact_bytes() {
        let (_dir, backend, _base, tip, _base_tree, _tip_tree) = init_temp_repo();

        assert!(backend
            .read_note(DEFAULT_NOTES_REF, &tip)
            .unwrap()
            .is_none());
        assert!(backend.list_notes(DEFAULT_NOTES_REF).unwrap().is_empty());

        let payload = b"#!/usr/bin/env bash\n# mcs:version 1\nset -euo pipefail\n";
        backend
            .write_note(DEFAULT_NOTES_REF, &tip, payload, false)
            .unwrap();

        // Refusing to overwrite without --force
        assert!(backend
            .write_note(DEFAULT_NOTES_REF, &tip, payload, false)
            .is_err());

        let read_back = backend
            .read_note(DEFAULT_NOTES_REF, &tip)
            .unwrap()
            .expect("note should exist");
        assert_eq!(read_back.as_slice(), payload);

        let entries = backend.list_notes(DEFAULT_NOTES_REF).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].target_oid, tip);

        assert!(backend.remove_note(DEFAULT_NOTES_REF, &tip).unwrap());
        assert!(!backend.remove_note(DEFAULT_NOTES_REF, &tip).unwrap());
        assert!(backend
            .read_note(DEFAULT_NOTES_REF, &tip)
            .unwrap()
            .is_none());
    }

    #[test]
    fn partial_script_computes_exact_residual_and_verifies_full_script() {
        let (_dir, backend, base, tip, base_tree, tip_tree) = init_temp_repo();
        let sandbox = ToolSandbox::new(DEFAULT_ALLOWED_TOOLS, &[]).unwrap();
        let eval = McsWorktreeEvaluator::open(backend.root(), &base).unwrap();

        let body = "find src -name '*.txt' -exec sh -c 'for f do sed \"s/LegacyClient/HttpClient/g\" \"$f\" > \"$f.tmp\" && mv \"$f.tmp\" \"$f\"; done' _ {} +";
        assert!(eval.syntax_check(McsShell::Bash, body, &sandbox).is_ok());

        let res = eval
            .evaluate_body(McsShell::Bash, body, &tip_tree, &sandbox, 15)
            .unwrap();
        assert!(res.success, "stderr: {}", res.stderr_tail);
        assert!(res.roundtrip_verified, "err: {:?}", res.verify_error);
        assert!(!res.residual.is_empty() || !res.replaced_files.is_empty());
        let mut residual_text = res
            .replaced_files
            .iter()
            .map(|rf| rf.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        residual_text.push_str(&String::from_utf8_lossy(res.residual.as_slice()));
        assert!(residual_text.contains("// extra manual line"));
        assert!(!residual_text.contains("LegacyClient"));

        // Assemble full MCS script and verify clean-room execution matches tip_tree
        let mcs = McsScript {
            metadata: McsMetadata {
                version: MCS_FORMAT_VERSION,
                shell: McsShell::Bash,
                base: base.clone(),
                tip: tip.clone(),
                base_tree,
                tip_tree: tip_tree.clone(),
                metric: McsMetric::Bytes,
                baseline_cost: 500,
                body_cost: body.len(),
                residual_cost: res.residual.len(),
                total_cost: body.len() + res.residual.len(),
                tools: vec!["find".to_owned(), "sed".to_owned()],
                model: None,
            },
            body: body.to_owned(),
            deleted_files: res.deleted_files,
            replaced_files: res.replaced_files,
            residual: res.residual,
        };
        let rendered = mcs.render();
        let ok = eval
            .verify_full_script(rendered.as_slice(), McsShell::Bash, &tip_tree, &sandbox, 15)
            .unwrap();
        assert!(ok, "full rendered MCS script must verify to exact tip_tree");
    }

    #[test]
    fn zero_residual_script_matches_tip_tree() {
        let (_dir, backend, base, _tip, _base_tree, tip_tree) = init_temp_repo();
        let sandbox = ToolSandbox::new(DEFAULT_ALLOWED_TOOLS, &[]).unwrap();
        let eval = McsWorktreeEvaluator::open(backend.root(), &base).unwrap();

        let body = "find src -name '*.txt' -exec sh -c 'for f do sed \"s/LegacyClient/HttpClient/g\" \"$f\" > \"$f.tmp\" && mv \"$f.tmp\" \"$f\"; done' _ {} +\nprintf '// extra manual line\\n' >> src/a.txt";
        let res = eval
            .evaluate_body(McsShell::Bash, body, &tip_tree, &sandbox, 15)
            .unwrap();
        assert!(res.success, "stderr: {}", res.stderr_tail);
        assert!(res.roundtrip_verified);
        assert!(res.residual.is_empty());
        assert_eq!(res.mid_tree.as_deref(), Some(tip_tree.as_str()));
    }

    #[test]
    fn restricted_path_blocks_unlisted_tool() {
        let (_dir, backend, base, _tip, _base_tree, tip_tree) = init_temp_repo();
        // Minimal whitelist: only bash, no sed/python3/curl
        let sandbox = ToolSandbox::new(&["bash"], &[]).unwrap();
        let eval = McsWorktreeEvaluator::open(backend.root(), &base).unwrap();

        let res = eval
            .evaluate_body(McsShell::Bash, "sed --version", &tip_tree, &sandbox, 10)
            .unwrap();
        assert!(!res.success);
        assert_eq!(res.exit_code, Some(127));
    }

    #[test]
    fn timeout_kills_hung_script_cleanly() {
        let (_dir, backend, base, _tip, _base_tree, tip_tree) = init_temp_repo();
        let sandbox = ToolSandbox::new(&["bash", "sleep"], &[]).unwrap();
        let eval = McsWorktreeEvaluator::open(backend.root(), &base).unwrap();

        let res = eval
            .evaluate_body(McsShell::Bash, "sleep 30", &tip_tree, &sandbox, 1)
            .unwrap();
        assert!(!res.success);
        assert!(res.timed_out);
        assert!(res.stderr_tail.contains("TIMEOUT"));
    }
}
