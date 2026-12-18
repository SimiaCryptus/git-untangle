use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};

use crate::error::{PgitError, Result};

#[derive(Debug, Clone)]
pub struct GitOutput {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

impl GitOutput {
    pub fn success(&self) -> bool {
        self.status.success()
    }
}

#[derive(Debug, Clone)]
pub struct GitRunner {
    pub git_bin: String,
    pub trace: bool,
}

impl GitRunner {
    pub fn new(git_bin: impl Into<String>, trace: bool) -> Self {
        Self {
            git_bin: git_bin.into(),
            trace,
        }
    }

    fn log_cmd<S: AsRef<OsStr>>(&self, cwd: Option<&Path>, args: &[S]) {
        if self.trace {
            let rendered: Vec<String> = args
                .iter()
                .map(|a| sanitize_for_trace(&a.as_ref().to_string_lossy()))
                .collect();
            match cwd {
                Some(dir) => eprintln!(
                    "[pgit:git] (cwd={}) {} {}",
                    dir.display(),
                    self.git_bin,
                    rendered.join(" ")
                ),
                None => eprintln!("[pgit:git] {} {}", self.git_bin, rendered.join(" ")),
            }
        }
    }

    /// Replace current process with `git <args...>` on Unix for zero-overhead passthrough.
    pub fn exec_passthrough(&self, args: &[OsString]) -> Result<i32> {
        self.log_cmd(None, args);
        let mut cmd = Command::new(&self.git_bin);
        cmd.args(args);

        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let err = cmd.exec();
            Err(PgitError::Io(err))
        }
        #[cfg(not(unix))]
        {
            let status = cmd.status()?;
            Ok(status.code().unwrap_or(1))
        }
    }

    /// Run git inheriting stdin/stdout/stderr (preserves TTY, colors, prompts, progress).
    pub fn run_inherited<S: AsRef<OsStr>>(
        &self,
        cwd: Option<&Path>,
        args: &[S],
    ) -> Result<ExitStatus> {
        self.log_cmd(cwd, args);
        let mut cmd = Command::new(&self.git_bin);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        cmd.args(args)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        let status = cmd.status()?;
        Ok(status)
    }

    /// Run git inheriting stdio and fail with `GitFailed` on non-zero exit.
    pub fn run_inherited_checked<S: AsRef<OsStr>>(
        &self,
        cwd: Option<&Path>,
        args: &[S],
    ) -> Result<()> {
        let status = self.run_inherited(cwd, args)?;
        if status.success() {
            Ok(())
        } else {
            let rendered: Vec<String> = args
                .iter()
                .map(|a| sanitize_for_trace(&a.as_ref().to_string_lossy()))
                .collect();
            Err(PgitError::GitFailed {
                command: format!("{} {}", self.git_bin, rendered.join(" ")),
                code: status.code(),
                stderr: "(see output above)".to_string(),
            })
        }
    }

    /// Run git and capture stdout/stderr without failing on non-zero exit.
    pub fn run_captured<S: AsRef<OsStr>>(
        &self,
        cwd: Option<&Path>,
        args: &[S],
    ) -> Result<GitOutput> {
        self.log_cmd(cwd, args);
        let mut cmd = Command::new(&self.git_bin);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = cmd.output()?;
        Ok(GitOutput {
            status: output.status,
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// Run git, capture stdout, and return trimmed stdout or `GitFailed`.
    pub fn run_checked<S: AsRef<OsStr>>(&self, cwd: Option<&Path>, args: &[S]) -> Result<String> {
        let out = self.run_captured(cwd, args)?;
        if out.success() {
            Ok(out.stdout.trim().to_string())
        } else {
            let rendered: Vec<String> = args
                .iter()
                .map(|a| sanitize_for_trace(&a.as_ref().to_string_lossy()))
                .collect();
            Err(PgitError::GitFailed {
                command: format!("{} {}", self.git_bin, rendered.join(" ")),
                code: out.status.code(),
                stderr: out.stderr.trim().to_string(),
            })
        }
    }

    /// Run git, capture stdout without trimming, or return `GitFailed`.
    pub fn run_checked_raw<S: AsRef<OsStr>>(
        &self,
        cwd: Option<&Path>,
        args: &[S],
    ) -> Result<String> {
        let out = self.run_captured(cwd, args)?;
        if out.success() {
            Ok(out.stdout)
        } else {
            let rendered: Vec<String> = args
                .iter()
                .map(|a| sanitize_for_trace(&a.as_ref().to_string_lossy()))
                .collect();
            Err(PgitError::GitFailed {
                command: format!("{} {}", self.git_bin, rendered.join(" ")),
                code: out.status.code(),
                stderr: out.stderr.trim().to_string(),
            })
        }
    }

    /// Build args prefixed with `-c protocol.file.allow=always` strictly for internal local-cache operations.
    pub fn with_file_protocol_allowed<S: AsRef<OsStr>>(args: &[S]) -> Vec<OsString> {
        let mut out = Vec::with_capacity(args.len() + 2);
        out.push(OsString::from("-c"));
        out.push(OsString::from("protocol.file.allow=always"));
        out.extend(args.iter().map(|a| a.as_ref().to_os_string()));
        out
    }

    /// Resolve the effective git repository toplevel for `cwd`.
    pub fn rev_parse_toplevel(&self, cwd: &Path) -> Result<std::path::PathBuf> {
        let out = self.run_checked(Some(cwd), &["rev-parse", "--show-toplevel"])?;
        Ok(std::path::PathBuf::from(out))
    }

    /// Resolve the absolute git directory (`--absolute-git-dir`) for `cwd`.
    pub fn rev_parse_git_dir(&self, cwd: &Path) -> Result<std::path::PathBuf> {
        let out = self.run_checked(Some(cwd), &["rev-parse", "--absolute-git-dir"])?;
        Ok(std::path::PathBuf::from(out))
    }

    /// Check whether a commit object exists in `repo_dir`.
    pub fn has_commit(&self, repo_dir: &Path, oid: &str) -> bool {
        let spec = format!("{oid}^{{commit}}");
        self.run_captured(Some(repo_dir), &["cat-file", "-e", &spec])
            .map(|o| o.success())
            .unwrap_or(false)
    }
}

/// Scrub embedded `user:pass@` credentials from URLs before tracing/logging.
pub fn sanitize_for_trace(arg: &str) -> String {
    if let Some(scheme_idx) = arg.find("://") {
        let after_scheme = &arg[scheme_idx + 3..];
        if let Some(at_idx) = after_scheme.find('@') {
            let slash_idx = after_scheme.find('/').unwrap_or(after_scheme.len());
            if at_idx < slash_idx {
                let prefix = &arg[..scheme_idx + 3];
                let rest = &after_scheme[at_idx + 1..];
                return format!("{prefix}***@{rest}");
            }
        }
    }
    arg.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_url_credentials() {
        assert_eq!(
            sanitize_for_trace("https://x-access-token:ghp_secret@github.com/org/repo.git"),
            "https://***@github.com/org/repo.git"
        );
        assert_eq!(
            sanitize_for_trace("git@github.com:org/repo.git"),
            "git@github.com:org/repo.git"
        );
        assert_eq!(
            sanitize_for_trace("https://github.com/org/repo.git"),
            "https://github.com/org/repo.git"
        );
    }
}
