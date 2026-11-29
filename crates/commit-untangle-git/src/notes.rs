use commit_untangle_core::bytes::RawBytes;

use crate::{GitCliBackend, GitError};

/// Canonical Git empty tree OID (used as base tree for root commits).
pub const EMPTY_TREE_OID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// A single entry returned by `git notes --ref=<ref> list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotesEntry {
    pub note_oid: String,
    pub target_oid: String,
}

impl GitCliBackend {
    /// Reads the raw bytes of a Git note attached to `target_oid` under `notes_ref`.
    /// Returns `Ok(None)` if no note exists for `target_oid`.
    pub fn read_note(
        &self,
        notes_ref: &str,
        target_oid: &str,
    ) -> Result<Option<RawBytes>, GitError> {
        let ref_arg = format!("--ref={notes_ref}");
        let (code, stdout, stderr) = self.git_exec(
            self.root(),
            &["notes", &ref_arg, "show", target_oid],
            &[],
            None,
            &[0, 1],
        )?;
        if code == 0 {
            return Ok(Some(RawBytes::new(stdout)));
        }
        let lower = stderr.to_ascii_lowercase();
        if lower.contains("no note found") {
            return Ok(None);
        }
        Err(GitError::CommandFailed {
            cmd: format!("git notes {ref_arg} show {target_oid}"),
            code,
            stderr,
        })
    }

    /// Writes `content` verbatim as a Git note on `target_oid` under `notes_ref`.
    ///
    /// Uses `git hash-object -w --stdin` + `git notes add -C <blob>` so Git preserves
    /// comments, trailing newlines, and binary residual bytes without `stripspace`.
    pub fn write_note(
        &self,
        notes_ref: &str,
        target_oid: &str,
        content: &[u8],
        force: bool,
    ) -> Result<(), GitError> {
        let (_, blob_out, _) = self.git_exec(
            self.root(),
            &["hash-object", "-w", "--stdin"],
            &[],
            Some(content),
            &[0],
        )?;
        let blob_oid = String::from_utf8_lossy(&blob_out).trim().to_owned();
        if blob_oid.is_empty() {
            return Err(GitError::CommandFailed {
                cmd: "git hash-object -w --stdin".to_owned(),
                code: -1,
                stderr: "empty object id returned".to_owned(),
            });
        }

        let ref_arg = format!("--ref={notes_ref}");
        let mut args = vec!["notes", &ref_arg, "add"];
        if force {
            args.push("-f");
        }
        args.push("-C");
        args.push(&blob_oid);
        args.push(target_oid);

        self.git_exec(self.root(), &args, &[], None, &[0])?;
        Ok(())
    }

    /// Removes a Git note attached to `target_oid` under `notes_ref`.
    /// Returns `Ok(true)` if a note was removed, `Ok(false)` if no note existed.
    pub fn remove_note(&self, notes_ref: &str, target_oid: &str) -> Result<bool, GitError> {
        let ref_arg = format!("--ref={notes_ref}");
        let (code, _, stderr) = self.git_exec(
            self.root(),
            &["notes", &ref_arg, "remove", target_oid],
            &[],
            None,
            &[0, 1],
        )?;
        if code == 0 {
            return Ok(true);
        }
        let lower = stderr.to_ascii_lowercase();
        if lower.contains("has no note") || lower.contains("no note found") {
            return Ok(false);
        }
        Err(GitError::CommandFailed {
            cmd: format!("git notes {ref_arg} remove {target_oid}"),
            code,
            stderr,
        })
    }

    /// Lists all `(note_oid, target_oid)` pairs stored in `notes_ref`.
    pub fn list_notes(&self, notes_ref: &str) -> Result<Vec<NotesEntry>, GitError> {
        let ref_arg = format!("--ref={notes_ref}");
        let (code, stdout, stderr) = self.git_exec(
            self.root(),
            &["notes", &ref_arg, "list"],
            &[],
            None,
            &[0, 1],
        )?;
        if code == 1 {
            let lower = stderr.to_ascii_lowercase();
            if lower.contains("no note") || stderr.is_empty() {
                return Ok(Vec::new());
            }
            return Err(GitError::CommandFailed {
                cmd: format!("git notes {ref_arg} list"),
                code,
                stderr,
            });
        }

        let text = String::from_utf8_lossy(&stdout);
        let mut entries = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut parts = trimmed.split_whitespace();
            if let (Some(note_oid), Some(target_oid)) = (parts.next(), parts.next()) {
                entries.push(NotesEntry {
                    note_oid: note_oid.to_owned(),
                    target_oid: target_oid.to_owned(),
                });
            }
        }
        Ok(entries)
    }

    /// Resolves a commit/tree revision to its 40-hex tree OID.
    pub fn resolve_tree_oid(&self, rev: &str) -> Result<String, GitError> {
        let trimmed = rev.trim();
        if trimmed == EMPTY_TREE_OID {
            return Ok(EMPTY_TREE_OID.to_owned());
        }
        let spec = format!("{trimmed}^{{tree}}");
        self.git_text(self.root(), &["rev-parse", "--verify", &spec], &[])
    }

    /// Computes a lossless binary-safe Git diff between two tree OIDs (optionally scoped by pathspecs).
    pub fn binary_diff_trees(
        &self,
        from_tree: &str,
        to_tree: &str,
        pathspecs: &[String],
    ) -> Result<RawBytes, GitError> {
        let mut args: Vec<&str> = vec!["diff", "--binary", "--full-index", from_tree, to_tree];
        if !pathspecs.is_empty() {
            args.push("--");
            for p in pathspecs {
                args.push(p.as_str());
            }
        }
        let bytes = self.git_bytes(self.root(), &args, &[])?;
        Ok(RawBytes::new(bytes))
    }

    /// Computes an optimized residual between two tree OIDs using 0-context (`-U0`) diffs,
    /// compact `rm -f` deletions, and automatic whole-file `cat >` replacements when smaller.
    pub fn diff_trees_optimized(
        &self,
        from_tree: &str,
        to_tree: &str,
        pathspecs: &[String],
    ) -> Result<crate::mcs_runner::OptimizedResidual, GitError> {
        crate::mcs_runner::compute_optimized_residual(self.root(), from_tree, to_tree, pathspecs)
    }

    /// Returns the single-line commit subject for `oid`.
    pub fn commit_subject(&self, oid: &str) -> Result<String, GitError> {
        self.git_text(self.root(), &["show", "-s", "--format=%s", oid], &[])
    }

    /// Resolves `rev` to its canonical 40-character commit OID.
    pub fn resolve_commit_oid(&self, rev: &str) -> Result<String, GitError> {
        let trimmed = rev.trim();
        let spec = format!("{trimmed}^{{commit}}");
        self.git_text(self.root(), &["rev-parse", "--verify", &spec], &[])
            .map_err(|_| GitError::InvalidTarget(format!("cannot resolve commit '{trimmed}'")))
    }

    /// Returns the first parent commit OID of `commit_oid`, or `Ok(None)` for a root commit.
    pub fn parent_commit_oid(&self, commit_oid: &str) -> Result<Option<String>, GitError> {
        let spec = format!("{commit_oid}^");
        let (code, stdout, _) = self.git_exec(
            self.root(),
            &["rev-parse", "--verify", "--quiet", &spec],
            &[],
            None,
            &[0, 1, 128],
        )?;
        if code != 0 {
            return Ok(None);
        }
        let oid = String::from_utf8_lossy(&stdout).trim().to_owned();
        if oid.is_empty() {
            Ok(None)
        } else {
            Ok(Some(oid))
        }
    }

    /// Lists all full ref names under `prefix` (e.g. `refs/notes/review/`).
    pub fn list_refs_with_prefix(&self, prefix: &str) -> Result<Vec<String>, GitError> {
        let (_, stdout, _) = self.git_exec(
            self.root(),
            &["for-each-ref", "--format=%(refname)", prefix],
            &[],
            None,
            &[0],
        )?;
        let text = String::from_utf8_lossy(&stdout);
        let mut refs: Vec<String> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        refs.sort();
        Ok(refs)
    }

    /// Deletes a Git ref if it exists. Returns `Ok(true)` if deleted, `Ok(false)` if absent.
    pub fn delete_ref(&self, ref_name: &str) -> Result<bool, GitError> {
        let (code, _, _) = self.git_exec(
            self.root(),
            &["rev-parse", "--verify", "--quiet", ref_name],
            &[],
            None,
            &[0, 1, 128],
        )?;
        if code != 0 {
            return Ok(false);
        }
        self.git_exec(self.root(), &["update-ref", "-d", ref_name], &[], None, &[0])?;
        Ok(true)
    }

    /// Reads the UTF-8 contents of `path` at `commit_oid`, returning `Ok(None)` if absent.
    pub fn read_blob_at_commit(
        &self,
        commit_oid: &str,
        path: &str,
    ) -> Result<Option<String>, GitError> {
        let spec = format!("{commit_oid}:{path}");
        let (code, stdout, _) = self.git_exec(
            self.root(),
            &["show", &spec],
            &[],
            None,
            &[0, 128],
        )?;
        if code != 0 {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&stdout).into_owned()))
    }

    /// Reads a Git config value (`git config --get <key>`), returning `Ok(None)` if unset.
    pub fn get_config(&self, key: &str) -> Result<Option<String>, GitError> {
        let (code, stdout, _) = self.git_exec(
            self.root(),
            &["config", "--get", key],
            &[],
            None,
            &[0, 1],
        )?;
        if code != 0 {
            return Ok(None);
        }
        let val = String::from_utf8_lossy(&stdout).trim().to_owned();
        if val.is_empty() {
            Ok(None)
        } else {
            Ok(Some(val))
        }
    }

    /// Sets a repository-local Git config value (`git config --local <key> <value>`).
    pub fn set_local_config(&self, key: &str, value: &str) -> Result<(), GitError> {
        self.git_exec(
            self.root(),
            &["config", "--local", key, value],
            &[],
            None,
            &[0],
        )?;
        Ok(())
    }

    /// Unsets a repository-local Git config value (`git config --local --unset <key>`).
    /// Returns `Ok(true)` if unset, `Ok(false)` if it was not set.
    pub fn unset_local_config(&self, key: &str) -> Result<bool, GitError> {
        let (code, _, _) = self.git_exec(
            self.root(),
            &["config", "--local", "--unset", key],
            &[],
            None,
            &[0, 5],
        )?;
        Ok(code == 0)
    }
}
