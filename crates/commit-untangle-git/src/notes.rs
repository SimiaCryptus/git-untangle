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

    /// Computes a deletion-aware split residual between two tree OIDs:
    /// - `deleted_files`: purely deleted UTF-8 file paths (`git diff -M --diff-filter=D --name-only -z`)
    /// - `patch`: lossless binary-safe diff for all non-deleted files (`git diff -M --binary --full-index --diff-filter=d`)
    ///
    /// Falls back to a single combined `binary_diff_trees` patch if any deleted path is non-UTF-8.
    pub fn diff_trees_split(
        &self,
        from_tree: &str,
        to_tree: &str,
        pathspecs: &[String],
    ) -> Result<(Vec<String>, RawBytes), GitError> {
        let mut del_args: Vec<&str> = vec![
            "diff",
            "-M",
            "--diff-filter=D",
            "--name-only",
            "-z",
            from_tree,
            to_tree,
        ];
        if !pathspecs.is_empty() {
            del_args.push("--");
            for p in pathspecs {
                del_args.push(p.as_str());
            }
        }
        let del_bytes = self.git_bytes(self.root(), &del_args, &[])?;
        let mut deleted_files = Vec::new();
        for chunk in del_bytes.split(|&b| b == 0) {
            if chunk.is_empty() {
                continue;
            }
            match std::str::from_utf8(chunk) {
                Ok(s) => deleted_files.push(s.to_owned()),
                Err(_) => {
                    return Ok((Vec::new(), self.binary_diff_trees(from_tree, to_tree, pathspecs)?));
                }
            }
        }

        let mut patch_args: Vec<&str> = vec![
            "diff",
            "-M",
            "--binary",
            "--full-index",
            "--diff-filter=d",
            from_tree,
            to_tree,
        ];
        if !pathspecs.is_empty() {
            patch_args.push("--");
            for p in pathspecs {
                patch_args.push(p.as_str());
            }
        }
        let patch_bytes = self.git_bytes(self.root(), &patch_args, &[])?;
        Ok((deleted_files, RawBytes::new(patch_bytes)))
    }

    /// Returns the single-line commit subject for `oid`.
    pub fn commit_subject(&self, oid: &str) -> Result<String, GitError> {
        self.git_text(self.root(), &["show", "-s", "--format=%s", oid], &[])
    }
}
