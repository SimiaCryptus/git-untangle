use std::fs;
use std::path::Path;
use std::process::Command;

use commit_untangle_cli::mcs::{derive_mcs, McsDeriveOptions};
use commit_untangle_git::tempdir::TempDir;
use commit_untangle_git::GitCliBackend;
use commit_untangle_llm::{MockModel, RecordingModel};
use serde_json::json;

const GIT_MCS_BIN: &str = env!("CARGO_BIN_EXE_git-mcs");
const GIT_CHAT_BIN: &str = env!("CARGO_BIN_EXE_git-chat");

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

fn run_mcs(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(GIT_MCS_BIN)
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git-mcs invocation")
}

#[test]
fn end_to_end_git_mcs_cli_lifecycle() {
    let dir = TempDir::new("git-mcs-e2e").unwrap();
    let root = dir.path();

    git(root, &["init", "-q"]);
    git(root, &["config", "user.name", "Test User"]);
    git(root, &["config", "user.email", "test@example.com"]);

    fs::create_dir_all(root.join("src")).unwrap();
    for i in 1..=5 {
        fs::write(
            root.join(format!("src/f{i}.rs")),
            format!("pub fn f{i}(x: LegacyType) -> LegacyType {{ x }}\n"),
        )
        .unwrap();
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "base commit"]);
    let base = git(root, &["rev-parse", "HEAD"]);

    for i in 1..=5 {
        let mut s = format!("pub fn f{i}(x: ModernType) -> ModernType {{ x }}\n");
        if i == 1 {
            s.push_str("// hand-edited exception\n");
        }
        fs::write(root.join(format!("src/f{i}.rs")), s).unwrap();
    }
    git(root, &["add", "-A"]);
    git(
        root,
        &["commit", "-q", "-m", "rename LegacyType to ModernType"],
    );
    let tip = git(root, &["rev-parse", "HEAD"]);

    // Record a deterministic cassette for `--replay-llm`
    let cassette_dir = TempDir::new("git-mcs-e2e-cassette").unwrap();
    let cassette_path = cassette_dir.path().join("cassette.jsonl");
    {
        let (backend, _) = GitCliBackend::discover(root).unwrap();
        let mock = MockModel::with_responses(vec![
            json!({
                "mode": "replace",
                "script": "find src -name '*.rs' -exec sh -c 'for f do sed \"s/LegacyType/ModernType/g\" \"$f\" > \"$f.tmp\" && mv \"$f.tmp\" \"$f\"; done' _ {} +",
                "hypothesis": "bulk rename LegacyType -> ModernType"
            }),
            json!({
                "mode": "done",
                "script": "",
                "hypothesis": "only manual comment remains"
            }),
        ]);
        let recording = RecordingModel::new(mock, &cassette_path);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(derive_mcs(
            &backend,
            &base,
            &tip,
            &[],
            Some(&recording),
            &McsDeriveOptions::default(),
        ))
        .expect("record cassette");
    }

    // 1. Derive via compiled `git-mcs` binary using `--replay-llm` and store in refs/notes/mcs
    let out = run_mcs(
        root,
        &[
            "derive",
            "HEAD",
            "--replay-llm",
            cassette_path.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(
        out.status.success(),
        "derive failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
    assert_eq!(report["verified"], true);
    assert!(
        report["final_total_cost"].as_u64().unwrap() < report["baseline_cost"].as_u64().unwrap()
    );

    // 2. Verify stored note
    let out = run_mcs(root, &["verify", "HEAD"]);
    assert!(
        out.status.success(),
        "verify failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 3. Show (body-only, residual-only, stats JSON)
    let body_out = run_mcs(root, &["show", "HEAD", "--body-only"]);
    assert!(body_out.status.success());
    let body_str = String::from_utf8_lossy(&body_out.stdout);
    assert!(body_str.contains("LegacyType/ModernType"));

    let res_out = run_mcs(root, &["show", "HEAD", "--residual-only"]);
    assert!(res_out.status.success());
    let res_str = String::from_utf8_lossy(&res_out.stdout);
    assert!(res_str.contains("// hand-edited exception"));

    let stats_out = run_mcs(root, &["show", "HEAD", "--stats", "--json"]);
    assert!(stats_out.status.success());
    let meta: serde_json::Value = serde_json::from_slice(&stats_out.stdout).expect("stats JSON");
    assert_eq!(meta["tip"].as_str(), Some(tip.as_str()));

    // 4. List notes
    let list_out = run_mcs(root, &["list"]);
    assert!(list_out.status.success());
    let list_str = String::from_utf8_lossy(&list_out.stdout);
    assert!(list_str.contains(&tip[..10]));
    assert!(list_str.contains("rename LegacyType to ModernType"));

    // 5. Apply `--body-only` on a fresh branch at `base`
    git(root, &["checkout", "-q", "-b", "port-branch", &base]);
    let apply_out = run_mcs(root, &["apply", &tip, "--body-only"]);
    assert!(
        apply_out.status.success(),
        "apply --body-only failed: {}",
        String::from_utf8_lossy(&apply_out.stderr)
    );
    let f1 = fs::read_to_string(root.join("src/f1.rs")).unwrap();
    assert!(f1.contains("ModernType"));
    assert!(!f1.contains("// hand-edited exception"));

    // Clean up working tree and switch back
    git(root, &["reset", "--hard", "-q"]);
    git(root, &["checkout", "-q", "-"]);

    // 6. Remove note and verify it's gone
    let rm_out = run_mcs(root, &["rm", "HEAD"]);
    assert!(rm_out.status.success());
    let show_after = run_mcs(root, &["show", "HEAD"]);
    assert!(!show_after.status.success());

    // 7. Completions & manpage
    let comp = run_mcs(root, &["--generate-completions", "bash"]);
    assert!(comp.status.success());
    assert!(String::from_utf8_lossy(&comp.stdout).contains("_git_mcs"));

    let man = run_mcs(root, &["--generate-manpage"]);
    assert!(man.status.success());
    assert!(String::from_utf8_lossy(&man.stdout).contains(".TH GIT-MCS 1"));

    // 8. `git-chat mcs` dispatch
    let chat_mcs = Command::new(GIT_CHAT_BIN)
        .current_dir(root)
        .args(["mcs", "--generate-manpage"])
        .output()
        .expect("git-chat mcs invocation");
    assert!(chat_mcs.status.success());
    assert!(String::from_utf8_lossy(&chat_mcs.stdout).contains(".TH GIT-MCS 1"));
}

#[test]
fn rejects_non_improving_and_below_threshold_mcs() {
    let dir = TempDir::new("git-mcs-reject").unwrap();
    let root = dir.path();

    git(root, &["init", "-q"]);
    git(root, &["config", "user.name", "Test User"]);
    git(root, &["config", "user.email", "test@example.com"]);

    fs::create_dir_all(root.join("src")).unwrap();
    for i in 1..=5 {
        fs::write(
            root.join(format!("src/f{i}.rs")),
            format!("pub fn f{i}(x: OldName) -> OldName {{ x }}\n"),
        )
        .unwrap();
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "base"]);
    let base = git(root, &["rev-parse", "HEAD"]);

    for i in 1..=5 {
        fs::write(
            root.join(format!("src/f{i}.rs")),
            format!("pub fn f{i}(x: NewName) -> NewName {{ x }}\n"),
        )
        .unwrap();
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "rename OldName to NewName"]);
    let tip = git(root, &["rev-parse", "HEAD"]);

    // 1. `--no-llm` produces a 0-length script -> must be rejected and NOT stored in notes
    let no_llm = run_mcs(root, &["HEAD", "--no-llm"]);
    assert!(!no_llm.status.success());
    let stderr = String::from_utf8_lossy(&no_llm.stderr);
    assert!(
        stderr.contains("rejected"),
        "expected rejection message, got: {stderr}"
    );
    let show = run_mcs(root, &["show", "HEAD"]);
    assert!(!show.status.success(), "rejected MCS must not write a note");

    // Record a real improving cassette
    let cassette_dir = TempDir::new("git-mcs-reject-cassette").unwrap();
    let cassette_path = cassette_dir.path().join("cassette.jsonl");
    {
        let (backend, _) = GitCliBackend::discover(root).unwrap();
        let mock = MockModel::with_responses(vec![
            json!({
                "mode": "replace",
                "script": "find src -name '*.rs' -exec sh -c 'for f do sed \"s/OldName/NewName/g\" \"$f\" > \"$f.tmp\" && mv \"$f.tmp\" \"$f\"; done' _ {} +",
                "hypothesis": "bulk rename OldName -> NewName"
            }),
            json!({
                "mode": "done",
                "script": "",
                "hypothesis": "done"
            }),
        ]);
        let recording = RecordingModel::new(mock, &cassette_path);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(derive_mcs(
            &backend,
            &base,
            &tip,
            &[],
            Some(&recording),
            &McsDeriveOptions::default(),
        ))
        .unwrap();
    }

    // 2. High `--min-savings-bytes` rejects even an improving script
    let too_strict_bytes = run_mcs(
        root,
        &[
            "HEAD",
            "--replay-llm",
            cassette_path.to_str().unwrap(),
            "--min-savings-bytes",
            "50000",
        ],
    );
    assert!(!too_strict_bytes.status.success());
    assert!(String::from_utf8_lossy(&too_strict_bytes.stderr).contains("below threshold"));

    // 3. High `--min-compression-percent` via git config also rejects
    git(root, &["config", "--local", "mcs.minSavingsBytes", "50000"]);
    git(
        root,
        &["config", "--local", "mcs.minCompressionPercent", "99.9"],
    );
    let too_strict_cfg = run_mcs(
        root,
        &["HEAD", "--replay-llm", cassette_path.to_str().unwrap()],
    );
    assert!(!too_strict_cfg.status.success());
    assert!(String::from_utf8_lossy(&too_strict_cfg.stderr).contains("below threshold"));

    // 4. Sensible CLI override accepts and stores note
    let ok = run_mcs(
        root,
        &[
            "HEAD",
            "--replay-llm",
            cassette_path.to_str().unwrap(),
            "--min-compression-percent",
            "20",
        ],
    );
    assert!(
        ok.status.success(),
        "expected acceptance, stderr: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert!(run_mcs(root, &["verify", "HEAD"]).status.success());
}

#[test]
fn batch_commit_selection_confirmation_and_verify_mode() {
    use std::io::Write;
    use std::process::Stdio;

    let dir = TempDir::new("git-mcs-batch").unwrap();
    let root = dir.path();

    git(root, &["init", "-q"]);
    git(root, &["config", "user.name", "Test User"]);
    git(root, &["config", "user.email", "test@example.com"]);

    // Create 12 commits on main + 2 commits on a side branch (14 total across branches)
    for i in 1..=12 {
        fs::write(root.join("file.txt"), format!("commit {i}\n")).unwrap();
        git(root, &["add", "file.txt"]);
        git(root, &["commit", "-q", "-m", &format!("main commit {i}")]);
    }
    let main_head = git(root, &["rev-parse", "HEAD"]);
    let main_prev = git(root, &["rev-parse", "HEAD~1"]);

    git(root, &["checkout", "-q", "-b", "side", "HEAD~3"]);
    for i in 1..=2 {
        fs::write(root.join("side.txt"), format!("side {i}\n")).unwrap();
        git(root, &["add", "side.txt"]);
        git(root, &["commit", "-q", "-m", &format!("side commit {i}")]);
    }
    git(root, &["checkout", "-q", "-"]);

    // 1. `git mcs -n 5 --no-llm --json`: processes exactly 5 commits (no confirmation since <= 10)
    let n5 = run_mcs(root, &["-n", "5", "--no-llm", "--json"]);
    assert!(
        n5.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&n5.stderr)
    );
    let n5_rows: Vec<serde_json::Value> = serde_json::from_slice(&n5.stdout).unwrap();
    assert_eq!(n5_rows.len(), 5);
    assert!(n5_rows.iter().all(|r| r["status"] == "rejected"));

    // 2. `git mcs -n inf --no-llm` has 12 commits (> 10): declining confirmation aborts with exact count
    let mut abort_child = Command::new(GIT_MCS_BIN)
        .current_dir(root)
        .args(["-n", "inf", "--no-llm"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(abort_child.stdin.as_mut().unwrap(), "n").unwrap();
    let abort_out = abort_child.wait_with_output().unwrap();
    assert!(!abort_out.status.success());
    let abort_stderr = String::from_utf8_lossy(&abort_out.stderr);
    assert!(
        abort_stderr.contains("12 commits"),
        "prompt must report exact commit count (12): {abort_stderr}"
    );
    assert!(abort_stderr.contains("Aborted."));

    // 3. Confirming with "y" proceeds across all 12 commits (including the root commit!)
    let mut yes_child = Command::new(GIT_MCS_BIN)
        .current_dir(root)
        .args(["-n", "inf", "--no-llm", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(yes_child.stdin.as_mut().unwrap(), "y").unwrap();
    let yes_out = yes_child.wait_with_output().unwrap();
    assert!(
        yes_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&yes_out.stderr)
    );
    let inf_rows: Vec<serde_json::Value> = serde_json::from_slice(&yes_out.stdout).unwrap();
    assert_eq!(inf_rows.len(), 12);

    // 4. `git mcs --all --yes --no-llm --json` processes all 14 commits across both branches
    let all_out = run_mcs(root, &["--all", "--yes", "--no-llm", "--json"]);
    assert!(
        all_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&all_out.stderr)
    );
    let all_rows: Vec<serde_json::Value> = serde_json::from_slice(&all_out.stdout).unwrap();
    assert_eq!(all_rows.len(), 14);

    // 5. Attach a valid MCS note to `main_head` and test `git mcs --verify -n 5` & `--verify --all`
    let (backend, _) = GitCliBackend::discover(root).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let derived = rt
        .block_on(derive_mcs(
            &backend,
            &main_prev,
            &main_head,
            &[],
            None,
            &McsDeriveOptions::default(),
        ))
        .unwrap();
    let rendered = derived.script.render();
    backend
        .write_note("refs/notes/mcs", &main_head, rendered.as_slice(), true)
        .unwrap();

    let verify_n5 = run_mcs(root, &["--verify", "-n", "5", "--json"]);
    assert!(
        verify_n5.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&verify_n5.stderr)
    );
    let v5_rows: Vec<serde_json::Value> = serde_json::from_slice(&verify_n5.stdout).unwrap();
    assert_eq!(v5_rows.len(), 5);
    assert_eq!(v5_rows[0]["commit"], main_head);
    assert_eq!(v5_rows[0]["status"], "ok");
    assert_eq!(v5_rows[0]["verified"], true);
    assert_eq!(v5_rows[1]["status"], "missing");

    // Verify `git mcs verify --all` also works and never walks refs/notes/mcs
    let verify_all = run_mcs(root, &["verify", "--all", "--json"]);
    assert!(verify_all.status.success());
    let vall_rows: Vec<serde_json::Value> = serde_json::from_slice(&verify_all.stdout).unwrap();
    assert_eq!(vall_rows.len(), 14);
    assert_eq!(vall_rows.iter().filter(|r| r["status"] == "ok").count(), 1);

    // Tamper with the note and ensure `--verify -n 5` fails with non-zero exit code
    backend
        .write_note(
            "refs/notes/mcs",
            &main_head,
            b"#!/bin/sh\nbroken note\n",
            true,
        )
        .unwrap();
    let verify_bad = run_mcs(root, &["--verify", "-n", "5"]);
    assert!(!verify_bad.status.success());
    assert!(String::from_utf8_lossy(&verify_bad.stdout).contains("FAILED"));
}

#[test]
fn prune_removes_invalid_and_non_compressing_notes_while_keeping_valid_ones() {
    let dir = TempDir::new("git-mcs-prune").unwrap();
    let root = dir.path();

    git(root, &["init", "-q"]);
    git(root, &["config", "user.name", "Test User"]);
    git(root, &["config", "user.email", "test@example.com"]);

    // Commit 1: base
    fs::create_dir_all(root.join("src")).unwrap();
    for i in 1..=5 {
        fs::write(
            root.join(format!("src/f{i}.rs")),
            format!("pub fn f{i}(x: LegacyA) -> LegacyA {{ x }}\n"),
        )
        .unwrap();
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "base"]);
    let c1 = git(root, &["rev-parse", "HEAD"]);

    // Commit 2: bulk rename (will have a valid, well-compressing MCS note -> MUST BE KEPT)
    for i in 1..=5 {
        fs::write(
            root.join(format!("src/f{i}.rs")),
            format!("pub fn f{i}(x: ModernA) -> ModernA {{ x }}\n"),
        )
        .unwrap();
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "good compressible rename"]);
    let c2 = git(root, &["rev-parse", "HEAD"]);

    // Commit 3: will have a 0-length body / ratio 1.0000 MCS note -> MUST BE PRUNED
    fs::write(root.join("src/extra.rs"), "pub fn extra() -> i32 { 1 }\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "zero-length mcs note commit"]);
    let c3 = git(root, &["rev-parse", "HEAD"]);

    // Commit 4: will have a malformed MCS note -> MUST BE PRUNED
    fs::write(root.join("src/extra.rs"), "pub fn extra() -> i32 { 2 }\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "malformed mcs note commit"]);
    let c4 = git(root, &["rev-parse", "HEAD"]);

    let (backend, _) = GitCliBackend::discover(root).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // Store a valid, well-compressing note on c2
    let mock = MockModel::with_responses(vec![
        json!({
            "mode": "replace",
            "script": "find src -name '*.rs' -exec sh -c 'for f do sed \"s/LegacyA/ModernA/g\" \"$f\" > \"$f.tmp\" && mv \"$f.tmp\" \"$f\"; done' _ {} +",
            "hypothesis": "bulk rename LegacyA -> ModernA"
        }),
        json!({
            "mode": "done",
            "script": "",
            "hypothesis": "done"
        }),
    ]);
    let good = rt
        .block_on(derive_mcs(
            &backend,
            &c1,
            &c2,
            &[],
            Some(&mock),
            &McsDeriveOptions::default(),
        ))
        .unwrap();
    backend
        .write_note("refs/notes/mcs", &c2, good.script.render().as_slice(), true)
        .unwrap();

    // Store a 0-length baseline note (ratio 1.0000) on c3
    let zero_len = rt
        .block_on(derive_mcs(
            &backend,
            &c2,
            &c3,
            &[],
            None,
            &McsDeriveOptions::default(),
        ))
        .unwrap();
    assert_eq!(zero_len.script.metadata.body_cost, 0);
    backend
        .write_note(
            "refs/notes/mcs",
            &c3,
            zero_len.script.render().as_slice(),
            true,
        )
        .unwrap();

    // Store a malformed note on c4
    backend
        .write_note("refs/notes/mcs", &c4, b"#!/bin/sh\nnot valid mcs\n", true)
        .unwrap();

    // Run `git mcs --prune -n 4 --json`
    let prune_out = run_mcs(root, &["--prune", "-n", "4", "--json"]);
    assert!(
        prune_out.status.success(),
        "prune failed: {}",
        String::from_utf8_lossy(&prune_out.stderr)
    );
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&prune_out.stdout).unwrap();
    assert_eq!(rows.len(), 4);

    // c4 (malformed) -> pruned, c3 (0-length) -> pruned, c2 (good) -> ok, c1 (no note) -> missing
    assert_eq!(rows[0]["commit"], c4);
    assert_eq!(rows[0]["status"], "pruned");
    assert_eq!(rows[0]["pruned"], true);

    assert_eq!(rows[1]["commit"], c3);
    assert_eq!(rows[1]["status"], "pruned");
    assert_eq!(rows[1]["pruned"], true);

    assert_eq!(rows[2]["commit"], c2);
    assert_eq!(rows[2]["status"], "ok");
    assert_eq!(rows[2]["pruned"], false);

    assert_eq!(rows[3]["commit"], c1);
    assert_eq!(rows[3]["status"], "missing");

    // Verify notes in git actually reflect pruning
    assert!(backend.read_note("refs/notes/mcs", &c2).unwrap().is_some());
    assert!(backend.read_note("refs/notes/mcs", &c3).unwrap().is_none());
    assert!(backend.read_note("refs/notes/mcs", &c4).unwrap().is_none());

    // Single-commit `--prune` with strict threshold prunes c2 too
    let prune_single = run_mcs(root, &["--prune", &c2, "--min-savings-bytes", "50000"]);
    assert!(prune_single.status.success());
    assert!(String::from_utf8_lossy(&prune_single.stdout).contains("PRUNED:"));
    assert!(backend.read_note("refs/notes/mcs", &c2).unwrap().is_none());
}

#[test]
fn file_deletion_in_residual_prevents_rm_body_false_savings() {
    let dir = TempDir::new("git-mcs-delete-residual").unwrap();
    let root = dir.path();

    git(root, &["init", "-q"]);
    git(root, &["config", "user.name", "Test User"]);
    git(root, &["config", "user.email", "test@example.com"]);

    fs::create_dir_all(root.join("src")).unwrap();
    let big_notes: String = (0..400)
        .map(|i| format!("Line {i:03}: lots of markdown notes that will be deleted\n"))
        .collect();
    assert!(big_notes.len() > 15_000);
    fs::write(root.join("notes.md"), &big_notes).unwrap();
    fs::write(root.join("src/app.rs"), "pub fn version() -> u32 { 1 }\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "base with large notes.md"]);
    let base = git(root, &["rev-parse", "HEAD"]);

    // Delete the 15 KB file and make a small edit to src/app.rs
    fs::remove_file(root.join("notes.md")).unwrap();
    fs::write(root.join("src/app.rs"), "pub fn version() -> u32 { 2 }\n").unwrap();
    git(root, &["add", "-A"]);
    git(
        root,
        &["commit", "-q", "-m", "delete notes.md and bump version"],
    );
    let tip = git(root, &["rev-parse", "HEAD"]);

    let (backend, _) = GitCliBackend::discover(root).unwrap();
    let cassette_dir = TempDir::new("git-mcs-delete-cassette").unwrap();
    let cassette_path = cassette_dir.path().join("cassette.jsonl");
    {
        let mock = MockModel::with_responses(vec![
            json!({
                "mode": "replace",
                "script": "rm notes.md",
                "hypothesis": "delete notes.md"
            }),
            json!({
                "mode": "done",
                "script": "",
                "hypothesis": "done"
            }),
        ]);
        let recording = RecordingModel::new(mock, &cassette_path);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let out = rt
            .block_on(derive_mcs(
                &backend,
                &base,
                &tip,
                &[],
                Some(&recording),
                &McsDeriveOptions::default(),
            ))
            .unwrap();
        // Baseline must NOT include the 15 KB deleted contents of notes.md!
        assert!(
            out.baseline_bytes < 1000,
            "baseline_bytes should be compact (deletion command + small edit), got {}",
            out.baseline_bytes
        );
        // Even if `rm notes.md` is stored manually as a note, verify works and `--prune` removes it
        backend
            .write_note("refs/notes/mcs", &tip, out.script.render().as_slice(), true)
            .unwrap();
    }

    // 1. `--prune` must remove the low-gain `rm notes.md` note
    let prune_out = run_mcs(root, &["--prune", "HEAD"]);
    assert!(prune_out.status.success());
    assert!(
        String::from_utf8_lossy(&prune_out.stdout).contains("PRUNED:"),
        "expected PRUNED, got: {}",
        String::from_utf8_lossy(&prune_out.stdout)
    );
    assert!(backend.read_note("refs/notes/mcs", &tip).unwrap().is_none());

    // 2. Re-deriving via `git mcs` CLI with the `rm notes.md` cassette must reject it outright
    let derive_out = run_mcs(
        root,
        &["HEAD", "--replay-llm", cassette_path.to_str().unwrap()],
    );
    assert!(!derive_out.status.success());
    assert!(
        String::from_utf8_lossy(&derive_out.stderr).contains("rejected"),
        "stderr: {}",
        String::from_utf8_lossy(&derive_out.stderr)
    );
    assert!(backend.read_note("refs/notes/mcs", &tip).unwrap().is_none());
}

#[test]
fn zero_context_and_whole_file_replacement_optimize_residual_and_reject_cat_body() {
    let dir = TempDir::new("git-mcs-replace-residual").unwrap();
    let root = dir.path();

    git(root, &["init", "-q"]);
    git(root, &["config", "user.name", "Test User"]);
    git(root, &["config", "user.email", "test@example.com"]);

    fs::create_dir_all(root.join("src")).unwrap();
    let old_readme: String = (0..120)
        .map(|i| format!("Old documentation section {i:03}: deprecated details about v1.\n"))
        .collect();
    let old_code: String = (0..40)
        .map(|i| format!("pub fn helper_{i:02}() -> usize {{ {i} }}\n"))
        .collect();
    fs::write(root.join("README.md"), &old_readme).unwrap();
    fs::write(root.join("src/code.rs"), &old_code).unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "base"]);
    let base = git(root, &["rev-parse", "HEAD"]);

    // Completely rewrite README.md (would be ~14 KB as a unified diff) + small 1-line edit in src/code.rs
    let new_readme: String = (0..130)
        .map(|i| format!("New v2 architecture guide line {i:03}: completely rewritten content.\n"))
        .collect();
    let new_code = old_code.replace(
        "pub fn helper_20() -> usize { 20 }",
        "pub fn helper_20() -> usize { 200 }",
    );
    fs::write(root.join("README.md"), &new_readme).unwrap();
    fs::write(root.join("src/code.rs"), &new_code).unwrap();
    git(root, &["add", "-A"]);
    git(
        root,
        &["commit", "-q", "-m", "rewrite README and tweak helper_20"],
    );
    let tip = git(root, &["rev-parse", "HEAD"]);

    let (backend, _) = GitCliBackend::discover(root).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // 1. Baseline residual automatically uses whole-file replacement for README.md and -U0 for src/code.rs
    let baseline = rt
        .block_on(derive_mcs(
            &backend,
            &base,
            &tip,
            &[],
            None,
            &McsDeriveOptions::default(),
        ))
        .unwrap();
    assert!(baseline.report.verified);
    assert_eq!(baseline.script.replaced_files.len(), 1);
    assert_eq!(baseline.script.replaced_files[0].path, "README.md");
    let patch_text = String::from_utf8_lossy(baseline.script.residual.as_slice());
    assert!(patch_text.contains("src/code.rs"));
    assert!(!patch_text.contains("README.md"));
    // 0-context diff must NOT include neighboring unchanged context lines (leading space)
    assert!(!patch_text.contains("\n pub fn helper_19"));
    assert!(!patch_text.contains("\n pub fn helper_21"));
    assert!(!patch_text.contains("helper_18"));
    assert!(
        baseline.baseline_bytes < new_readme.len() + 600,
        "baseline_bytes ({}) should be close to new_readme ({}) + tiny -U0 hunk, not full unified diff",
        baseline.baseline_bytes,
        new_readme.len()
    );

    // 2. An LLM proposing `cat > README.md <<'EOF'\n...EOF` gains ~0 bytes and must be rejected!
    let cassette_dir = TempDir::new("git-mcs-cat-cassette").unwrap();
    let cassette_path = cassette_dir.path().join("cassette.jsonl");
    let cat_script = format!("cat > README.md <<'EOF'\n{new_readme}EOF");
    {
        let mock = MockModel::with_responses(vec![
            json!({
                "mode": "replace",
                "script": cat_script,
                "hypothesis": "overwrite README.md"
            }),
            json!({
                "mode": "done",
                "script": "",
                "hypothesis": "done"
            }),
        ]);
        let recording = RecordingModel::new(mock, &cassette_path);
        let _ = rt
            .block_on(derive_mcs(
                &backend,
                &base,
                &tip,
                &[],
                Some(&recording),
                &McsDeriveOptions::default(),
            ))
            .unwrap();
    }

    let derive_out = run_mcs(
        root,
        &["HEAD", "--replay-llm", cassette_path.to_str().unwrap()],
    );
    assert!(!derive_out.status.success());
    assert!(
        String::from_utf8_lossy(&derive_out.stderr).contains("rejected"),
        "stderr: {}",
        String::from_utf8_lossy(&derive_out.stderr)
    );
    assert!(backend.read_note("refs/notes/mcs", &tip).unwrap().is_none());
}

#[test]
fn split_explodes_commits_into_body_and_residual_via_git_replace() {
    let dir = TempDir::new("git-mcs-split").unwrap();
    let root = dir.path();

    git(root, &["init", "-q"]);
    git(root, &["config", "user.name", "Test User"]);
    git(root, &["config", "user.email", "test@example.com"]);

    fs::create_dir_all(root.join("src")).unwrap();
    let tail = "// stable lines\npub fn a() -> i32 { 1 }\npub fn b() -> i32 { 2 }\npub fn c() -> i32 { 3 }\n";
    for i in 1..=5 {
        fs::write(
            root.join(format!("src/f{i}.rs")),
            format!("pub fn f{i}(x: AlphaV1) -> AlphaV1 {{ x }}\n{tail}"),
        )
        .unwrap();
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "base"]);
    let c1 = git(root, &["rev-parse", "HEAD"]);

    // Commit 2: bulk rename AlphaV1 -> AlphaV2 + hand-edited residual in src/f1.rs
    for i in 1..=5 {
        let mut s = format!("pub fn f{i}(x: AlphaV2) -> AlphaV2 {{ x }}\n{tail}");
        if i == 1 {
            s.push_str("// c2 manual residual\n");
        }
        fs::write(root.join(format!("src/f{i}.rs")), s).unwrap();
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "commit 2"]);
    let c2 = git(root, &["rev-parse", "HEAD"]);

    // Commit 3: bulk rename AlphaV2 -> AlphaV3 + hand-edited residual in src/f2.rs
    for i in 1..=5 {
        let mut s = format!("pub fn f{i}(x: AlphaV3) -> AlphaV3 {{ x }}\n{tail}");
        if i == 1 {
            s.push_str("// c2 manual residual\n");
        }
        if i == 2 {
            s.push_str("// c3 manual residual\n");
        }
        fs::write(root.join(format!("src/f{i}.rs")), s).unwrap();
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "commit 3"]);
    let c3 = git(root, &["rev-parse", "HEAD"]);

    let (backend, _) = GitCliBackend::discover(root).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // Derive and store MCS notes on c2 and c3
    for (base, tip, from_sym, to_sym) in [
        (&c1, &c2, "AlphaV1", "AlphaV2"),
        (&c2, &c3, "AlphaV2", "AlphaV3"),
    ] {
        let mock = MockModel::with_responses(vec![
            json!({
                "mode": "replace",
                "script": format!("find src -name '*.rs' -exec sh -c 'for f do sed \"s/{from_sym}/{to_sym}/g\" \"$f\" > \"$f.tmp\" && mv \"$f.tmp\" \"$f\"; done' _ {{}} +"),
                "hypothesis": format!("rename {from_sym} -> {to_sym}")
            }),
            json!({
                "mode": "done",
                "script": "",
                "hypothesis": "done"
            }),
        ]);
        let out = rt
            .block_on(derive_mcs(
                &backend,
                base,
                tip,
                &[],
                Some(&mock),
                &McsDeriveOptions::default(),
            ))
            .unwrap();
        backend
            .write_note("refs/notes/mcs", tip, out.script.render().as_slice(), true)
            .unwrap();
    }

    let orig_head_tree = git(root, &["rev-parse", "HEAD^{tree}"]);

    // Split the last 2 commits via `git mcs --split -n 2 --json`
    let split_out = run_mcs(root, &["--split", "-n", "2", "--json"]);
    assert!(
        split_out.status.success(),
        "split failed: {}",
        String::from_utf8_lossy(&split_out.stderr)
    );
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&split_out.stdout).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["status"], "split");
    assert_eq!(rows[1]["status"], "split");

    // Chained `git replace` transparently shows the exploded 5-commit history!
    let log_subjects: Vec<String> = git(root, &["log", "--format=%s"])
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        log_subjects,
        vec![
            "commit 3 [mcs:residual]",
            "commit 3 [mcs:body]",
            "commit 2 [mcs:residual]",
            "commit 2 [mcs:body]",
            "base",
        ]
    );

    // Original un-replaced history is untouched
    let raw_subjects: Vec<String> = git(root, &["--no-replace-objects", "log", "--format=%s"])
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(raw_subjects, vec!["commit 3", "commit 2", "base"]);

    // Tree at HEAD is byte-for-byte identical
    assert_eq!(git(root, &["rev-parse", "HEAD^{tree}"]), orig_head_tree);

    // HEAD (commit 3 [mcs:residual]) contains only the manual comment in src/f2.rs
    let res_diff = git(root, &["show", "--format=", "HEAD"]);
    assert!(res_diff.contains("// c3 manual residual"));
    assert!(!res_diff.contains("AlphaV2"));

    // HEAD~1 (commit 3 [mcs:body]) contains only the scripted rename
    let body_diff = git(root, &["show", "--format=", "HEAD~1"]);
    assert!(body_diff.contains("AlphaV3"));
    assert!(!body_diff.contains("// c3 manual residual"));

    // `git replace -l` links both original commits
    let replaces = git(root, &["replace", "-l"]);
    assert!(replaces.contains(&c2));
    assert!(replaces.contains(&c3));

    // Re-running `--split -n 2` without `--force` is idempotent and skips existing replace refs
    let again = run_mcs(root, &["--split", "-n", "2", "--json"]);
    assert!(again.status.success());
    let again_rows: Vec<serde_json::Value> = serde_json::from_slice(&again.stdout).unwrap();
    assert!(again_rows.iter().all(|r| r["status"] == "skipped"));
}
