use std::fs;
use std::path::Path;
use std::process::Command;

use commit_untangle_git::tempdir::TempDir;
use serde_json::Value;

const GIT_REVIEW_BIN: &str = env!("CARGO_BIN_EXE_git-review");

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git invocation");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn run_review(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(GIT_REVIEW_BIN)
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git-review invocation")
}

fn setup_repo() -> (TempDir, String, String) {
    let dir = TempDir::new("git-review-e2e").unwrap();
    let root = dir.path();

    git(root, &["init", "-q"]);
    git(root, &["config", "user.name", "Alice Reviewer"]);
    git(root, &["config", "user.email", "alice@example.com"]);

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/config.ts"),
        "export const config = {\n  theme: \"dark\",\n};\n",
    )
    .unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "initial config"]);
    let c1 = git(root, &["rev-parse", "HEAD"]);

    fs::write(
        root.join("src/config.ts"),
        "export const config = {\n  theme: \"light\",\n};\n",
    )
    .unwrap();
    git(root, &["add", "-A"]);
    git(
        root,
        &["commit", "-q", "-m", "switch default theme to light"],
    );
    let c2 = git(root, &["rev-parse", "HEAD"]);

    (dir, c1, c2)
}

#[test]
fn end_to_end_review_session_lifecycle() {
    let (dir, c1, c2) = setup_repo();
    let root = dir.path();

    // 1. Start session with prefix/suffix normalization
    let out = run_review(
        root,
        &["start", "refs/notes/review/security-audit.json", "--json"],
    );
    assert!(
        out.status.success(),
        "start failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let started: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(started["session"], "security-audit");
    assert_eq!(started["refName"], "refs/notes/review/security-audit.json");
    assert_eq!(started["commitOid"], c2);
    assert_eq!(started["active"], true);
    assert_eq!(started["created"], true);

    // Inspect raw Git note via native `git notes`
    let raw_note = git(
        root,
        &[
            "notes",
            "--ref=refs/notes/review/security-audit.json",
            "show",
            "HEAD",
        ],
    );
    let note_json: Value = serde_json::from_str(&raw_note).unwrap();
    assert_eq!(note_json["version"], 1);
    assert_eq!(note_json["session"], "security-audit");
    assert_eq!(note_json["commitOid"], c2);
    assert_eq!(note_json["comments"].as_array().unwrap().len(), 0);

    // 2. Add a comment on modified side (uses active session automatically)
    let out = run_review(
        root,
        &[
            "add",
            "-p",
            "src/config.ts",
            "--span",
            "1:1-3:3",
            "-m",
            "Verify default theme fallback when user preference is unset.",
            "--json",
        ],
    );
    assert!(
        out.status.success(),
        "add failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let added: Value = serde_json::from_slice(&out.stdout).unwrap();
    let comment_id = added["id"].as_str().unwrap().to_owned();
    assert_eq!(comment_id.len(), 36);
    assert_eq!(added["session"], "security-audit");
    assert_eq!(added["commitOid"], c2);
    assert_eq!(added["path"], "src/config.ts");
    assert_eq!(added["startLine"], 1);
    assert_eq!(added["startColumn"], 1);
    assert_eq!(added["endLine"], 3);
    assert_eq!(added["endColumn"], 3);
    assert_eq!(added["side"], "modified");
    assert_eq!(
        added["selectedText"],
        "export const config = {\n  theme: \"light\",\n};"
    );
    assert_eq!(added["author"], "Alice Reviewer");
    assert!(added["createdAt"].as_i64().unwrap() > 0);
    assert!(added.get("updatedAt").is_none());

    // 3. Add a comment on original side (should extract selectedText from parent commit c1)
    let out = run_review(
        root,
        &[
            "add",
            "-p",
            "src/config.ts",
            "--span",
            "2",
            "--side",
            "original",
            "-m",
            "Dark theme was the previous default.",
            "--json",
        ],
    );
    assert!(
        out.status.success(),
        "add original failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let orig_comment: Value = serde_json::from_slice(&out.stdout).unwrap();
    let orig_id = orig_comment["id"].as_str().unwrap().to_owned();
    assert_eq!(orig_comment["side"], "original");
    assert_eq!(orig_comment["selectedText"], "  theme: \"dark\",");

    // 4. Add a comment on parent commit c1 in a second session
    let out = run_review(
        root,
        &[
            "add",
            "-s",
            "ux-pass",
            "-r",
            &c1,
            "-p",
            "src/config.ts",
            "--span",
            "2",
            "-m",
            "Initial theme check.",
            "--json",
        ],
    );
    assert!(out.status.success());

    // 5. While security-audit is active, `list` filters to active session; `--all` shows both
    let out = run_review(root, &["list", "--json"]);
    assert!(out.status.success());
    let active_list: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(active_list["comments"].as_array().unwrap().len(), 2);

    let out = run_review(root, &["list", "--all", "--json"]);
    assert!(out.status.success());
    let all_list: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(all_list["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(all_list["comments"].as_array().unwrap().len(), 3);

    // 6. `show HEAD --include-parent --all --json` includes c1's modified comment too
    let out = run_review(
        root,
        &["show", "HEAD", "--include-parent", "--all", "--json"],
    );
    assert!(out.status.success());
    let with_parent: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(with_parent.as_array().unwrap().len(), 3);

    // 7. Edit comment using unique prefix ID
    let prefix = &comment_id[..8];
    let out = run_review(
        root,
        &["edit", prefix, "-m", "Updated review feedback.", "--json"],
    );
    assert!(
        out.status.success(),
        "edit failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let edited: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(edited["id"], comment_id);
    assert_eq!(edited["body"], "Updated review feedback.");
    assert!(edited["updatedAt"].as_i64().unwrap() >= edited["createdAt"].as_i64().unwrap());

    // 8. Verify passes on all notes
    let out = run_review(root, &["verify", "--json"]);
    assert!(out.status.success());
    let verified: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(verified["valid"], true);
    assert_eq!(verified["notesChecked"], 2);
    assert_eq!(verified["errorCount"], 0);

    // 9. Remove both comments from security-audit and verify the session note is preserved
    assert!(run_review(root, &["rm", prefix, "--json"]).status.success());
    assert!(run_review(root, &["rm", &orig_id[..8], "--json"])
        .status
        .success());

    let raw_after_rm = git(
        root,
        &[
            "notes",
            "--ref=refs/notes/review/security-audit.json",
            "show",
            "HEAD",
        ],
    );
    let parsed_after_rm: Value = serde_json::from_str(&raw_after_rm).unwrap();
    assert_eq!(parsed_after_rm["comments"].as_array().unwrap().len(), 0);

    // 10. End active session (preserves notes) and verify `list` now returns all sessions
    let out = run_review(root, &["end", "--json"]);
    assert!(out.status.success());
    let ended: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(ended["endedSession"], "security-audit");
    assert!(ended["activeSession"].is_null());

    let out = run_review(root, &["list", "--json"]);
    assert!(out.status.success());
    let unactive_list: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(unactive_list["comments"].as_array().unwrap().len(), 1);
    assert_eq!(unactive_list["comments"][0]["session"], "ux-pass");

    // 11. `use` switches active session, `drop` deletes ref and clears active session
    assert!(run_review(root, &["use", "ux-pass"]).status.success());
    let out = run_review(root, &["drop", "ux-pass", "--json"]);
    assert!(out.status.success());
    let dropped: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(dropped["deleted"], true);

    let out = run_review(root, &["status", "--json"]);
    assert!(out.status.success());
    let status: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(status["activeSession"].is_null());
    assert_eq!(status["sessions"].as_array().unwrap().len(), 1);
}

#[test]
fn verify_detects_invalid_notes_and_lenient_list_recovers() {
    let (dir, _c1, c2) = setup_repo();
    let root = dir.path();

    // Write a hand-edited note missing optional/fallback fields
    let hand_edited = r#"{
  "version": 1,
  "comments": [
    { "path": "src/config.ts", "body": "Hand-edited note" }
  ]
}"#;
    let mut child = Command::new("git")
        .current_dir(root)
        .args(["hash-object", "-w", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(hand_edited.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let blob_oid = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    git(
        root,
        &[
            "notes",
            "--ref=refs/notes/review/manual.json",
            "add",
            "-f",
            "-C",
            &blob_oid,
            &c2,
        ],
    );

    // Lenient list recovers session, commitOid, synthetic id, default side & author
    let out = run_review(root, &["list", "--json"]);
    assert!(out.status.success());
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(data["comments"].as_array().unwrap().len(), 1);
    assert_eq!(data["comments"][0]["session"], "manual");
    assert_eq!(data["comments"][0]["commitOid"], c2);
    assert_eq!(data["comments"][0]["side"], "modified");
    assert_eq!(data["comments"][0]["author"], "GitScope User");

    // Strict verify fails because required fields are missing
    let out = run_review(root, &["verify", "--json"]);
    assert!(!out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["valid"], false);
    assert!(report["errorCount"].as_u64().unwrap() > 0);
}

#[test]
fn git_subcommand_dispatch_completions_and_validation() {
    let (dir, _c1, _c2) = setup_repo();
    let root = dir.path();

    // Invoke via `git review ...` with `git-review` binary's directory on PATH
    let bin_dir = Path::new(GIT_REVIEW_BIN).parent().unwrap();
    let orig_path = std::env::var_os("PATH").unwrap_or_default();
    let new_path = std::env::join_paths(
        std::iter::once(bin_dir.to_path_buf()).chain(std::env::split_paths(&orig_path)),
    )
    .expect("join PATH");

    let out = Command::new("git")
        .current_dir(root)
        .env("PATH", new_path)
        .args(["review", "start", "via-git", "--json"])
        .output()
        .expect("git review invocation");
    assert!(
        out.status.success(),
        "git review failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let started: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(started["session"], "via-git");

    // Invalid session names rejected
    for bad in [".hidden", "trailing.", "a..b", "foo.lock", "bad name"] {
        let out = run_review(root, &["start", bad]);
        assert!(!out.status.success(), "expected '{bad}' to be rejected");
    }

    // Completions and manpage
    let comp = run_review(root, &["--generate-completions", "bash"]);
    assert!(comp.status.success());
    assert!(String::from_utf8_lossy(&comp.stdout).contains("_git_review"));

    let man = run_review(root, &["--generate-manpage"]);
    assert!(man.status.success());
    assert!(String::from_utf8_lossy(&man.stdout).contains(".TH GIT-REVIEW 1"));
}

#[test]
fn list_output_quotes_code_by_default_and_supports_format_context_grouping_and_filters() {
    let (dir, _c1, c2) = setup_repo();
    let root = dir.path();

    assert!(run_review(root, &["start", "audit"]).status.success());
    assert!(run_review(
        root,
        &[
            "add",
            "-p",
            "src/config.ts",
            "-l",
            "2",
            "--author",
            "Alice Reviewer",
            "-m",
            "First line of comment.\nSecond line with details.",
        ],
    )
    .status
    .success());
    assert!(run_review(
        root,
        &[
            "add",
            "-p",
            "src/config.ts",
            "-l",
            "2",
            "--side",
            "original",
            "--author",
            "Bob Security",
            "-m",
            "Check dark theme fallback.",
        ],
    )
    .status
    .success());

    // 1. Default `ls` quotes the related code with line numbers and shows multi-line bodies
    let default_out = run_review(root, &["ls"]);
    assert!(default_out.status.success());
    let default_text = String::from_utf8_lossy(&default_out.stdout);
    assert!(
        default_text.contains("2 |   theme: \"light\","),
        "default output must quote modified code:\n{default_text}"
    );
    assert!(
        default_text.contains("2 |   theme: \"dark\","),
        "default output must quote original code:\n{default_text}"
    );
    assert!(
        default_text.contains("Second line with details."),
        "default output must preserve multi-line comment body:\n{default_text}"
    );

    // 2. `--context 1` (-U 1) includes surrounding lines and marks the commented line with `>`
    let ctx_out = run_review(root, &["ls", "--side", "modified", "-U", "1"]);
    assert!(ctx_out.status.success());
    let ctx_text = String::from_utf8_lossy(&ctx_out.stdout);
    assert!(ctx_text.contains("1 | export const config = {"));
    assert!(ctx_text.contains("> 2 |   theme: \"light\","));
    assert!(ctx_text.contains("3 | };"));

    // 3. `--no-code` suppresses code quotes while keeping comment body
    let no_code_out = run_review(root, &["ls", "--no-code", "--no-author"]);
    assert!(no_code_out.status.success());
    let no_code_text = String::from_utf8_lossy(&no_code_out.stdout);
    assert!(!no_code_text.contains("theme: \"light\""));
    assert!(!no_code_text.contains("Alice Reviewer"));
    assert!(no_code_text.contains("First line of comment."));

    // 4. `--oneline` / `--format compact` produces single-line summaries without code quotes
    let oneline_out = run_review(root, &["ls", "--oneline"]);
    assert!(oneline_out.status.success());
    let oneline_text = String::from_utf8_lossy(&oneline_out.stdout);
    assert_eq!(oneline_text.lines().count(), 2);
    assert!(!oneline_text.contains("theme: \"light\""));

    // 5. `--format md --group-by file --full-ids` produces Markdown with fenced typescript blocks
    let md_out = run_review(
        root,
        &["ls", "--format", "md", "--group-by", "file", "--full-ids"],
    );
    assert!(md_out.status.success());
    let md_text = String::from_utf8_lossy(&md_out.stdout);
    assert!(md_text.contains("## src/config.ts (2 comment(s))"));
    assert!(md_text.contains("```typescript"));
    assert!(md_text.contains(&c2));

    // 6. `--author`, `--grep`, and `--limit` filters
    let author_out = run_review(root, &["ls", "--author", "bob", "--json"]);
    assert!(author_out.status.success());
    let author_json: Value = serde_json::from_slice(&author_out.stdout).unwrap();
    assert_eq!(author_json["comments"].as_array().unwrap().len(), 1);
    assert_eq!(author_json["comments"][0]["author"], "Bob Security");

    let grep_out = run_review(root, &["ls", "--grep", "dark", "--json"]);
    assert!(grep_out.status.success());
    let grep_json: Value = serde_json::from_slice(&grep_out.stdout).unwrap();
    assert_eq!(grep_json["comments"].as_array().unwrap().len(), 1);

    let limit_out = run_review(root, &["ls", "--limit", "1", "--json"]);
    assert!(limit_out.status.success());
    let limit_json: Value = serde_json::from_slice(&limit_out.stdout).unwrap();
    assert_eq!(limit_json["comments"].as_array().unwrap().len(), 1);
}
