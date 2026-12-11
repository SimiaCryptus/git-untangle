use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use commit_untangle_cli::chat::{
    build_initial_chat_messages, truncate_utf8_bytes, CapturedGitOutput,
};
use commit_untangle_core::model::{parse_and_classify, Operation};
use commit_untangle_core::schema::AnalysisArtifact;
use commit_untangle_git::tempdir::TempDir;
use commit_untangle_git::{GitBackend, GitCliBackend, TargetSpec};
use commit_untangle_llm::prompts::{
    build_cluster_refinement_request, build_commit_messages_request,
};
use commit_untangle_llm::{CassetteEntry, ChatMessage, ChatRequest, ChatRole, SemanticTask};

fn bin_git_untangle() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_git-untangle"))
}

fn bin_git_chat() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_git-chat"))
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test Author")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "Test Author")
        .env("GIT_COMMITTER_EMAIL", "author@example.com")
        .output()
        .expect("git command should spawn");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_repo() -> TempDir {
    let tmp = TempDir::new("git-untangle-it").expect("tempdir");
    git(tmp.path(), &["init", "-b", "main"]);
    git(tmp.path(), &["config", "user.name", "Test Author"]);
    git(tmp.path(), &["config", "user.email", "author@example.com"]);
    tmp
}

#[test]
fn test_tangled_commit_rename_chmod_symlink_binary_and_dag_merges() {
    let repo = init_repo();
    let r = repo.path();

    // Base commit:
    // - src/legacy.rs (will be renamed to src/engine.rs AND edited AND bulk-replaced)
    // - scripts/deploy.sh (mode 100644 -> 100755 chmod)
    // - src/a.rs & src/b.rs (bulk replace `old_tok` -> `new_tok` + import reorder)
    // - CRLF + missing EOF newline file (`win.txt`)
    fs::create_dir_all(r.join("src")).unwrap();
    fs::create_dir_all(r.join("scripts")).unwrap();

    fs::write(
        r.join("src/legacy.rs"),
        "use crate::z;\nuse crate::a;\n\npub fn run() {\n    let x = old_tok();\n    println!(\"ok\");\n}\n",
    )
    .unwrap();
    fs::write(r.join("scripts/deploy.sh"), "#!/bin/sh\necho deploy\n").unwrap();
    fs::write(r.join("src/a.rs"), "pub fn fa() { old_tok(); }\n").unwrap();
    fs::write(r.join("src/b.rs"), "pub fn fb() { old_tok(); }\n").unwrap();
    fs::write(r.join("win.txt"), b"line1\r\nline2_no_eof").unwrap();

    git(r, &["add", "-A"]);
    git(r, &["commit", "-m", "Initial baseline"]);

    // Tangled commit mixing:
    // 1. Rename `src/legacy.rs` -> `src/engine.rs` + import reorder + bulk replace + whitespace + new call to `compute_hash`
    // 2. Executable permission `chmod +x scripts/deploy.sh` (with ZERO content change!)
    // 3. Symlink `latest-deploy` -> `scripts/deploy.sh`
    // 4. Binary file `assets/logo.bin` containing NUL bytes
    // 5. Generated lockfile `Cargo.lock`
    // 6. New module `src/hash.rs` defining `compute_hash` (creates syntactic def-before-use edge!)
    // 7. CRLF + unterminated EOF edit in `win.txt`
    git(r, &["mv", "src/legacy.rs", "src/engine.rs"]);
    fs::write(
        r.join("src/engine.rs"),
        "use crate::a;\nuse crate::z;\n\npub fn run() {\n    let x = new_tok();\n    let _h = compute_hash(x);\n    println!(  \"ok\"  );\n}\n",
    )
    .unwrap();

    #[cfg(unix)]
    {
        let mut perms = fs::metadata(r.join("scripts/deploy.sh"))
            .unwrap()
            .permissions();
        perms.set_mode(0o755);
        fs::set_permissions(r.join("scripts/deploy.sh"), perms).unwrap();

        std::os::unix::fs::symlink("scripts/deploy.sh", r.join("latest-deploy")).unwrap();
    }

    fs::create_dir_all(r.join("assets")).unwrap();
    fs::write(
        r.join("assets/logo.bin"),
        [0x89, b'P', b'N', b'G', 0x00, 0xff, 0x10],
    )
    .unwrap();
    fs::write(r.join("Cargo.lock"), "# generated\nversion = 3\n").unwrap();
    fs::write(
        r.join("src/hash.rs"),
        "pub fn compute_hash(v: usize) -> usize { v ^ 0x55 }\n",
    )
    .unwrap();
    fs::write(r.join("src/a.rs"), "pub fn fa() { new_tok(); }\n").unwrap();
    fs::write(r.join("src/b.rs"), "pub fn fb() { new_tok(); }\n").unwrap();
    fs::write(r.join("win.txt"), b"line1_edited\r\nline2_still_no_eof").unwrap();

    git(r, &["add", "-A"]);
    git(r, &["commit", "-m", "WIP: huge tangled commit"]);
    let tip_tree = git(r, &["rev-parse", "HEAD^{tree}"]);

    let out_dir = r.join("untangle-out");
    let out = Command::new(bin_git_untangle())
        .current_dir(r)
        .args([
            "HEAD",
            "--no-llm",
            "--similarity",
            "1.1",
            "--emit",
            "branch,json,report,patches,viewer",
            "--branch",
            "untangled/head",
            "--output-dir",
            out_dir.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("git-untangle should execute");

    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let artifact: AnalysisArtifact =
        serde_json::from_slice(&out.stdout).expect("stdout must be valid AnalysisArtifact JSON");
    assert!(artifact.exact_reconstruction);
    assert_eq!(artifact.series.tree_matches, Some(true));
    assert_eq!(artifact.series.branch.as_deref(), Some("untangled/head"));
    assert!(artifact.operations.len() >= 5);
    assert!(
        !artifact.series.merge_commits.is_empty(),
        "independent branches should be joined by merge commit(s)"
    );

    // Verify Git tree SHA of the untangled branch matches original HEAD^{tree} BIT-FOR-BIT (including chmod +x, symlink, binary, CRLF!)
    let branch_tree = git(r, &["rev-parse", "untangled/head^{tree}"]);
    assert_eq!(
        branch_tree, tip_tree,
        "branch tree OID must match tip^{{tree}} identically"
    );

    // Verify generated artifacts exist and viewer embedded config is valid
    let entries: Vec<String> = fs::read_dir(&out_dir)
        .unwrap()
        .filter_map(|e| e.ok().and_then(|d| d.file_name().into_string().ok()))
        .collect();
    assert!(entries.iter().any(|n| n.ends_with("_graph.json")));
    assert!(entries.iter().any(|n| n.ends_with("_report.md")));
    assert!(entries.iter().any(|n| n.ends_with("_viewer.html")));
    assert!(entries.iter().any(|n| n.ends_with(".patch")));

    let viewer_file = entries
        .iter()
        .find(|n| n.ends_with("_viewer.html"))
        .unwrap();
    let viewer_html = fs::read_to_string(out_dir.join(viewer_file)).unwrap();
    assert!(viewer_html.contains("untangled/head"));
}

#[test]
fn test_git_chat_wrapper_passthrough_and_symmetric_range() {
    let repo = init_repo();
    let r = repo.path();

    fs::write(r.join("base.txt"), "base\n").unwrap();
    git(r, &["add", "base.txt"]);
    git(r, &["commit", "-m", "base"]);

    // Diverge `main` and `feature` to test symmetric `main...feature` merge-base resolution!
    git(r, &["checkout", "-b", "feature"]);
    fs::write(r.join("feat1.rs"), "pub fn alpha() -> i32 { 1 }\n").unwrap();
    git(r, &["add", "feat1.rs"]);
    git(r, &["commit", "-m", "feat part 1"]);

    fs::write(r.join("feat2.rs"), "pub fn beta() -> i32 { alpha() + 2 }\n").unwrap();
    git(r, &["add", "feat2.rs"]);
    git(r, &["commit", "-m", "feat part 2"]);
    let feature_tree = git(r, &["rev-parse", "feature^{tree}"]);

    git(r, &["checkout", "main"]);
    fs::write(r.join("main_only.txt"), "diverged on main\n").unwrap();
    git(r, &["add", "main_only.txt"]);
    git(r, &["commit", "-m", "main diverged"]);

    // 1. Test `git-chat` passthrough for standard Git command (`rev-parse --abbrev-ref HEAD`)
    let pass_out = Command::new(bin_git_chat())
        .current_dir(r)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .unwrap();
    assert!(pass_out.status.success());
    assert_eq!(String::from_utf8_lossy(&pass_out.stdout).trim(), "main");

    // 2. Test `git-chat untangle main...feature --no-llm`
    let untangle_out = Command::new(bin_git_chat())
        .current_dir(r)
        .args([
            "untangle",
            "main...feature",
            "--no-llm",
            "--branch",
            "untangled/feature-range",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        untangle_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&untangle_out.stderr)
    );

    let artifact: AnalysisArtifact = serde_json::from_slice(&untangle_out.stdout).unwrap();
    let range = artifact.range.expect("range metadata present");
    assert!(range.symmetric);
    assert_eq!(range.commits.len(), 2);
    assert_eq!(artifact.series.tree_matches, Some(true));

    let untangled_tree = git(r, &["rev-parse", "untangled/feature-range^{tree}"]);
    assert_eq!(untangled_tree, feature_tree);
}

#[test]
fn test_config_layering_security_guard_dry_run_and_cassette_replay() {
    let repo = init_repo();
    let r = repo.path();

    fs::write(r.join("one.rs"), "pub fn one() {}\n").unwrap();
    git(r, &["add", "one.rs"]);
    git(r, &["commit", "-m", "c1"]);

    fs::write(r.join("one.rs"), "pub fn one() { let _ = 1; }\n").unwrap();
    fs::write(r.join("two.rs"), "pub fn two() { let _ = 2; }\n").unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-m", "c2"]);

    // 1. Security check: storing an API key in `.git/config` must fail with EXIT_USAGE_OR_CONFIG (2)
    git(
        r,
        &["config", "--local", "untangle.apiKey", "sk-secret-leak"],
    );
    let bad_cfg = Command::new(bin_git_untangle())
        .current_dir(r)
        .args(["HEAD", "--no-llm"])
        .output()
        .unwrap();
    assert_eq!(bad_cfg.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad_cfg.stderr).contains("refusing API credential"));
    git(r, &["config", "--local", "--unset", "untangle.apiKey"]);

    // 2. Dry-run check: must not create branch
    let dry = Command::new(bin_git_untangle())
        .current_dir(r)
        .args([
            "HEAD",
            "--no-llm",
            "--dry-run",
            "--branch",
            "should-not-exist",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(dry.status.code(), Some(0));
    let refs = git(r, &["branch", "--list", "should-not-exist"]);
    assert!(refs.is_empty(), "--dry-run must not create branch");

    // 3. Root commit precondition check: untangling initial commit returns EXIT_PRECONDITION (3)
    let root_out = Command::new(bin_git_untangle())
        .current_dir(r)
        .args(["HEAD~1", "--no-llm"])
        .output()
        .unwrap();
    assert_eq!(root_out.status.code(), Some(3));

    // 4. Test cassette replay for BOTH cluster refinement AND LLM-authored commit messages
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (cluster_req, commit_msg_req) = rt.block_on(async {
        let (backend, _) = GitCliBackend::discover(r).unwrap();
        let target = backend
            .resolve_target(&TargetSpec {
                spec: "HEAD".to_owned(),
                ..Default::default()
            })
            .await
            .unwrap();
        let deltas = backend.extract_deltas(&target).await.unwrap();
        let parsed = parse_and_classify(deltas, 3);
        let batch = vec![vec!["i1".to_owned()], vec!["i2".to_owned()]];
        let c_req = build_cluster_refinement_request(&batch, &target.message, &parsed.items);

        let mut merged_op = Operation::new(
            "op1",
            "Initialize numeric bindings in one and two",
            "Merged via cassette replay.",
            "feature",
            vec!["i1".to_owned(), "i2".to_owned()],
        );
        merged_op.confidence = 0.75;
        let m_req = build_commit_messages_request(&[merged_op], &target.message, &parsed.items);
        (c_req, m_req)
    });
    let entry1 = CassetteEntry {
        key: cluster_req.cache_key(),
        task: SemanticTask::RefineClusters,
        prompt_version: "v1".to_owned(),
        response: serde_json::json!({
            "actions": [
                {"type": "merge_clusters", "clusters": ["c1", "c2"], "reason": "Unified update"}
            ],
            "labels": {
                "c1+c2": {
                    "name": "Initialize numeric bindings in one and two",
                    "description": "Merged via cassette replay.",
                    "category": "feature"
                }
            }
        }),
    };
    let entry2 = CassetteEntry {
        key: commit_msg_req.cache_key(),
        task: SemanticTask::WriteCommitMessages,
        prompt_version: "v1".to_owned(),
        response: serde_json::json!({
            "messages": {
                "op1": {
                    "subject": "feat: add numeric bindings across one and two",
                    "body": "Introduces placeholder numeric bindings in both modules for downstream tests.",
                    "item_subjects": {
                        "i1": "feat(one): bind placeholder constant 1",
                        "i2": "feat(two): add module two with binding 2"
                    }
                }
            }
        }),
    };
    let cassette_path = r.join("cassette.jsonl");
    fs::write(
        &cassette_path,
        format!(
            "{}\n{}\n",
            serde_json::to_string(&entry1).unwrap(),
            serde_json::to_string(&entry2).unwrap()
        ),
    )
    .unwrap();

    let replay_out = Command::new(bin_git_untangle())
        .current_dir(r)
        .args([
            "HEAD",
            "--similarity",
            "1.5",
            "--replay-llm",
            cassette_path.to_str().unwrap(),
            "--emit",
            "branch",
            "--branch",
            "untangled/replayed",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        replay_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&replay_out.stderr)
    );
    let replayed: AnalysisArtifact = serde_json::from_slice(&replay_out.stdout).unwrap();
    assert_eq!(replayed.operations.len(), 1);
    assert_eq!(
        replayed.operations[0].name,
        "feat: add numeric bindings across one and two"
    );
    assert_eq!(replayed.series.tree_matches, Some(true));

    // Verify the actual emitted Git commits use the LLM-authored item subjects & body + trailers
    let log_msgs = git(
        r,
        &["log", "--format=%s%n%b---", "HEAD~1..untangled/replayed"],
    );
    assert!(log_msgs.contains("feat(one): bind placeholder constant 1"));
    assert!(log_msgs.contains("feat(two): add module two with binding 2"));
    assert!(log_msgs.contains("Introduces placeholder numeric bindings in both modules"));
    assert!(log_msgs.contains("Commit-Analyzer-Operation: op1"));
}

#[test]
fn test_diamond_dependencies_and_pathspec_filtering() {
    let repo = init_repo();
    let r = repo.path();

    fs::create_dir_all(r.join("src")).unwrap();
    fs::create_dir_all(r.join("docs")).unwrap();
    fs::write(r.join("src/app.rs"), "pub fn main_entry() -> i32 { 0 }\n").unwrap();
    fs::write(r.join("docs/guide.md"), "# Guide\n").unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-m", "init"]);

    // Commit adds:
    // - `src/left.rs` defining `left_helper`
    // - `src/right.rs` defining `right_helper`
    // - `src/app.rs` referencing BOTH `left_helper` AND `right_helper` -> multi-parent prerequisite merge!
    // - `docs/guide.md` unrelated doc update (excluded when `-- src/` pathspec is passed!)
    fs::write(
        r.join("src/left.rs"),
        "pub fn left_helper() -> i32 { 10 }\n",
    )
    .unwrap();
    fs::write(
        r.join("src/right.rs"),
        "pub fn right_helper() -> i32 { 32 }\n",
    )
    .unwrap();
    fs::write(
        r.join("src/app.rs"),
        "pub fn main_entry() -> i32 { left_helper() + right_helper() }\n",
    )
    .unwrap();
    fs::write(r.join("docs/guide.md"), "# Guide\n\nUpdated docs.\n").unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-m", "diamond + docs"]);

    let out = Command::new(bin_git_untangle())
        .current_dir(r)
        .args([
            "HEAD",
            "--no-llm",
            "--similarity",
            "1.5",
            "--branch",
            "untangled/src-only",
            "--json",
            "--",
            "src/",
        ])
        .output()
        .unwrap();

    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let artifact: AnalysisArtifact = serde_json::from_slice(&out.stdout).unwrap();
    assert!(artifact.exact_reconstruction);
    assert_eq!(artifact.series.tree_matches, Some(true));
    assert_eq!(artifact.operations.len(), 3);

    // `app.rs` operation must have BOTH `left.rs` and `right.rs` operations in `merge_parents`,
    // producing a prerequisite merge commit and leaving 1 sink!
    let app_op = artifact
        .operations
        .iter()
        .find(|o| o.files.iter().any(|f| f == "src/app.rs"))
        .expect("app.rs operation");
    assert_eq!(app_op.merge_parents.len(), 2);
    assert_eq!(artifact.series.merge_commits.len(), 1);

    // Verify `docs/guide.md` on `untangled/src-only` stayed at its base version while `src/` matches HEAD!
    let docs_on_branch = git(r, &["show", "untangled/src-only:docs/guide.md"]);
    assert_eq!(docs_on_branch, "# Guide");
}

#[test]
fn test_verify_closed_loop_repair_tiers_and_exhaustion() {
    let repo = init_repo();
    let r = repo.path();

    // Base commit: valid state
    fs::write(r.join("a_consumer.txt"), "STATE=base\n").unwrap();
    fs::write(r.join("z_provider.txt"), "// empty\n").unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-m", "base"]);

    // Commit updates a_consumer (which comes first alphabetically!) to require a symbol defined in z_provider,
    // without using the symbol token in a_consumer so syntactic Stage 3 does NOT add an edge.
    // Our synthetic build command detects the broken intermediate state and prints `missing symbol runtime_hook_v2`.
    fs::write(r.join("a_consumer.txt"), "STATE=v2_enabled\n").unwrap();
    fs::write(r.join("z_provider.txt"), "pub fn runtime_hook_v2() {}\n").unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-m", "enable v2 hook"]);
    let tip_tree = git(r, &["rev-parse", "HEAD^{tree}"]);

    #[cfg(unix)]
    let verify_cmd = "if grep -q v2_enabled a_consumer.txt && ! grep -q runtime_hook_v2 z_provider.txt; then echo 'error: missing symbol runtime_hook_v2' >&2; exit 1; fi";
    #[cfg(windows)]
    let verify_cmd = "findstr /C:v2_enabled a_consumer.txt >nul && (findstr /C:runtime_hook_v2 z_provider.txt >nul || (echo error: missing symbol runtime_hook_v2 1>&2 & exit /b 1)) || exit /b 0";

    // 1. Tier 1 automatic repair should add `z_provider -> a_consumer` and pass!
    let out = Command::new(bin_git_untangle())
        .current_dir(r)
        .args([
            "HEAD",
            "--no-llm",
            "--similarity",
            "1.5",
            "--verify",
            verify_cmd,
            "--branch",
            "untangled/verified",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let artifact: AnalysisArtifact = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(artifact.verification.status, "passed");
    assert!(
        artifact
            .edges
            .iter()
            .any(|e| e.kind == "build-verification"),
        "expected build-verification edge"
    );
    assert_eq!(artifact.operations[0].files, vec!["z_provider.txt"]);
    assert_eq!(artifact.operations[1].files, vec!["a_consumer.txt"]);
    assert_eq!(
        git(r, &["rev-parse", "untangled/verified^{tree}"]),
        tip_tree
    );

    // 2. Retry budget exhaustion (`--max-retries 0`) must return EXIT_VERIFY_EXHAUSTED (4)
    let exhausted = Command::new(bin_git_untangle())
        .current_dir(r)
        .args([
            "HEAD",
            "--no-llm",
            "--similarity",
            "1.5",
            "--verify",
            verify_cmd,
            "--max-retries",
            "0",
            "--emit",
            "none",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(exhausted.status.code(), Some(4));
    let exh_art: AnalysisArtifact = serde_json::from_slice(&exhausted.stdout).unwrap();
    assert!(exh_art
        .verification
        .status
        .contains("retry budget exhausted"));

    // 3. Assumption A0 violated (parent fails to build) skips verification cleanly with exit 0
    let a0 = Command::new(bin_git_untangle())
        .current_dir(r)
        .args([
            "HEAD", "--no-llm", "--verify", "exit 1", "--emit", "none", "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(a0.status.code(), Some(0));
    let a0_art: AnalysisArtifact = serde_json::from_slice(&a0.stdout).unwrap();
    assert!(a0_art.verification.status.contains("assumption A0"));

    // 4. Tier 4 fallback merge when build fails with no identifiable symbol
    #[cfg(unix)]
    let generic_fail = "if grep -q v2_enabled a_consumer.txt && ! grep -q runtime_hook_v2 z_provider.txt; then echo 'generic build error' >&2; exit 1; fi";
    #[cfg(windows)]
    let generic_fail = "findstr /C:v2_enabled a_consumer.txt >nul && (findstr /C:runtime_hook_v2 z_provider.txt >nul || (echo generic build error 1>&2 & exit /b 1)) || exit /b 0";
    let merged = Command::new(bin_git_untangle())
        .current_dir(r)
        .args([
            "HEAD",
            "--no-llm",
            "--similarity",
            "1.5",
            "--verify",
            generic_fail,
            "--emit",
            "none",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(merged.status.code(), Some(0));
    let merged_art: AnalysisArtifact = serde_json::from_slice(&merged.stdout).unwrap();
    assert_eq!(merged_art.verification.status, "passed");
    assert_eq!(
        merged_art.operations.len(),
        1,
        "fallback merge should combine inseparable operations into 1"
    );
}

#[test]
fn test_packaging_completions_and_manpages() {
    for shell in ["bash", "zsh", "fish", "powershell"] {
        let out = Command::new(bin_git_untangle())
            .args(["--generate-completions", shell])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "completions for {shell}");
        let s = String::from_utf8_lossy(&out.stdout);
        assert!(s.contains("git-untangle"));
        assert!(s.contains("no-llm"));
    }

    let man = Command::new(bin_git_untangle())
        .arg("--generate-manpage")
        .output()
        .unwrap();
    assert_eq!(man.status.code(), Some(0));
    let man_text = String::from_utf8_lossy(&man.stdout);
    assert!(man_text.contains(".TH GIT-UNTANGLE 1"));
    assert!(man_text.contains("EXIT STATUS"));

    let chat_man = Command::new(bin_git_chat())
        .arg("--generate-manpage")
        .output()
        .unwrap();
    assert_eq!(chat_man.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&chat_man.stdout).contains(".TH GIT-CHAT 1"));
}

#[test]
fn test_git_chat_interactive_session_and_configurable_byte_limit() {
    use std::io::Write;
    use std::process::Stdio;

    let repo = init_repo();
    let r = repo.path();

    // Create a large file (> 2000 bytes) so `git show HEAD` exceeds a 512-byte self-limit.
    let big_body: String = (0..80)
        .map(|i| format!("line_{i:02}: the quick brown fox jumps over the lazy dog\n"))
        .collect();
    fs::write(r.join("big.txt"), &big_body).unwrap();
    git(r, &["add", "big.txt"]);
    git(r, &["commit", "-m", "add large text fixture"]);

    // Compute exact expected captured output for `git show HEAD` truncated at 512 bytes
    let raw_show = Command::new("git")
        .current_dir(r)
        .args(["show", "HEAD"])
        .output()
        .unwrap();
    let combined = String::from_utf8_lossy(&raw_show.stdout).into_owned();
    assert!(combined.len() > 1500, "git show output should exceed 512B");
    let max_bytes = 512usize;
    let (prefix, truncated) = truncate_utf8_bytes(&combined, max_bytes);
    assert!(truncated);
    let mut context_text = prefix.to_owned();
    context_text.push_str(&format!(
        "\n[... output truncated at {max_bytes} bytes; total {} bytes ...]",
        combined.len()
    ));

    let captured = CapturedGitOutput {
        command_display: "git show HEAD".to_owned(),
        exit_code: 0,
        context_text,
        total_bytes: combined.len(),
        truncated: true,
    };

    // Prepare a 2-turn chat cassette (turn 1 via stdin, turn 2 follow-up)
    let mut msgs1 = build_initial_chat_messages(&captured, max_bytes);
    msgs1.push(ChatMessage {
        role: ChatRole::User,
        content: "Was the output truncated?".to_owned(),
    });
    let req1 = ChatRequest {
        messages: msgs1.clone(),
        temperature: 0.2,
    };
    let reply1 = "Yes, git show output was truncated to 512 bytes.";

    let mut msgs2 = msgs1;
    msgs2.push(ChatMessage {
        role: ChatRole::Assistant,
        content: reply1.to_owned(),
    });
    msgs2.push(ChatMessage {
        role: ChatRole::User,
        content: "What file was added?".to_owned(),
    });
    let req2 = ChatRequest {
        messages: msgs2,
        temperature: 0.2,
    };
    let reply2 = "The commit added `big.txt`.";

    let cassette_path = r.join("chat-cassette.jsonl");
    let e1 = CassetteEntry {
        key: req1.cache_key(),
        task: SemanticTask::InteractiveChat,
        prompt_version: "v1".to_owned(),
        response: serde_json::json!({ "reply": reply1 }),
    };
    let e2 = CassetteEntry {
        key: req2.cache_key(),
        task: SemanticTask::InteractiveChat,
        prompt_version: "v1".to_owned(),
        response: serde_json::json!({ "reply": reply2 }),
    };
    fs::write(
        &cassette_path,
        format!(
            "{}\n{}\n",
            serde_json::to_string(&e1).unwrap(),
            serde_json::to_string(&e2).unwrap()
        ),
    )
    .unwrap();

    // Configure limit via git config `untangle.chatMaxBytes` to verify config layering works too
    git(r, &["config", "--local", "untangle.chatMaxBytes", "512"]);

    let mut child = Command::new(bin_git_chat())
        .current_dir(r)
        .args([
            "--replay-llm",
            cassette_path.to_str().unwrap(),
            "show",
            "HEAD",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "Was the output truncated?").unwrap();
        writeln!(stdin, "What file was added?").unwrap();
        writeln!(stdin, "/quit").unwrap();
    }

    let out = child.wait_with_output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // Direct git output echoed AND both interactive chat answers printed
    assert!(stdout.contains("add large text fixture"));
    assert!(stdout.contains(reply1));
    assert!(stdout.contains(reply2));
    assert!(stderr.contains("limit: 512 bytes, truncated"));
}

#[test]
fn test_live_http_llm_sliced_commit_descriptions_and_404_model_failure() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    let repo = init_repo();
    let r = repo.path();

    fs::write(r.join("README.md"), "# Demo\n").unwrap();
    git(r, &["add", "README.md"]);
    git(r, &["commit", "-m", "docs: initial readme"]);

    // Add 15 new files (> MAX_ITEMS_PER_COMMIT_MSG_BATCH = 12) + Cargo.lock so we exercise:
    // 1. Multi-slice commit message authoring across all 15 semantic items in `op1`
    // 2. Separate `op2` generated lockfile operation with `item_subjects: null`
    // 3. Final merge commit listing LLM-authored operation summaries
    fs::create_dir_all(r.join("src")).unwrap();
    let mut shared_lines = String::new();
    for idx in 1..=15 {
        fs::write(
            r.join(format!("src/mod_{idx:02}.rs")),
            format!("pub fn shared_ core_anchor() {{}}\npub fn feature_{idx:02}() -> usize {{ {idx} }}\n")
                .replace("shared_ core_anchor", "shared_core_anchor"),
        )
        .unwrap();
        shared_lines.push_str(&format!("pub mod mod_{idx:02};\n"));
    }
    fs::write(r.join("Cargo.lock"), "# lockfile\nversion = 3\n").unwrap();
    git(r, &["add", "-A"]);
    git(
        r,
        &["commit", "-m", "feat: add 15 feature modules and lockfile"],
    );

    // Case A: Invalid model (`anthropic::claude-haiku-5-5`) returning HTTP 404 must fail fast (exit 2)
    // instead of silently producing heuristic `Add 15 files` commits!
    let listener_404 = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr_404 = listener_404.local_addr().unwrap();
    let server_404 = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener_404.accept() {
            let mut buf = [0u8; 16384];
            let _ = stream.read(&mut buf);
            let body = r#"{"type":"error","error":{"type":"not_found_error","message":"model: claude-haiku-5-5"}}"#;
            let resp = format!(
                "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let bad_model_out = Command::new(bin_git_untangle())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr_404}"))
        .args(["HEAD", "--model", "anthropic::claude-haiku-5-5"])
        .output()
        .unwrap();
    let _ = server_404.join();
    assert_eq!(
        bad_model_out.status.code(),
        Some(2),
        "404 invalid model must fail with EXIT_USAGE_OR_CONFIG (2), stderr: {}",
        String::from_utf8_lossy(&bad_model_out.stderr)
    );
    let bad_stderr = String::from_utf8_lossy(&bad_model_out.stderr);
    assert!(bad_stderr.contains("404"));
    assert!(bad_stderr.contains("--model"));

    // Case B: Valid Anthropic responses across Stage 2B, Stage 3B, and multi-slice Stage 4B!
    let listener_ok = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr_ok = listener_ok.local_addr().unwrap();
    let server_ok = thread::spawn(move || {
        // Serve dynamically based on prompt content so concurrent Stage 4B slices work in any order!
        for _ in 0..5 {
            let Ok((mut stream, _)) = listener_ok.accept() else {
                break;
            };
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .ok();
            let mut req_bytes = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        req_bytes.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&req_bytes);
                        if let Some(hdr_end) = text.find("\r\n\r\n") {
                            let hdrs = &text[..hdr_end];
                            let cl = hdrs
                                .lines()
                                .find_map(|l| {
                                    let lower = l.to_ascii_lowercase();
                                    lower
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if req_bytes.len() >= hdr_end + 4 + cl {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let req_str = String::from_utf8_lossy(&req_bytes);
            let reply_json = if req_str.contains("Candidate Clusters") {
                serde_json::json!({
                    "actions": [],
                    "labels": {
                        "c1": {
                            "name": "Add modular feature implementations",
                            "description": "Initializes the 15 feature modules.",
                            "category": "feature"
                        }
                    }
                })
            } else if req_str.contains("Known (Syntactic) Dependencies") {
                serde_json::json!({
                    "edges": [],
                    "suggested_order": ["op1", "op2"]
                })
            } else if req_str.contains("slice 1/2") {
                let mut subs = serde_json::Map::new();
                let mut bodies = serde_json::Map::new();
                for item_num in 2..=13 {
                    let mod_idx = item_num - 1;
                    subs.insert(
                        format!("i{item_num}"),
                        serde_json::Value::String(format!(
                            "feat(mod_{mod_idx:02}): implement feature_{mod_idx:02} entry"
                        )),
                    );
                    bodies.insert(
                        format!("i{item_num}"),
                        serde_json::Value::String(format!(
                            "Adds src/mod_{mod_idx:02}.rs providing feature_{mod_idx:02}()."
                        )),
                    );
                }
                serde_json::json!({
                    "messages": {
                        "op1": {
                            "subject": "feat: add 15 modular feature units",
                            "body": "Introduces all 15 feature modules sharing the core anchor API.",
                            "item_subjects": subs,
                            "item_bodies": bodies
                        }
                    }
                })
            } else if req_str.contains("slice 2/2") {
                let mut subs = serde_json::Map::new();
                let mut bodies = serde_json::Map::new();
                for item_num in 14..=16 {
                    let mod_idx = item_num - 1;
                    subs.insert(
                        format!("i{item_num}"),
                        serde_json::Value::String(format!(
                            "feat(mod_{mod_idx:02}): implement feature_{mod_idx:02} entry"
                        )),
                    );
                    bodies.insert(
                        format!("i{item_num}"),
                        serde_json::Value::String(format!(
                            "Adds src/mod_{mod_idx:02}.rs providing feature_{mod_idx:02}()."
                        )),
                    );
                }
                serde_json::json!({
                    "messages": {
                        "op1": {
                            "subject": "feat: add 15 modular feature units",
                            "body": "Introduces all 15 feature modules sharing the core anchor API.",
                            "item_subjects": subs,
                            "item_bodies": bodies
                        }
                    }
                })
            } else {
                // `op2` single-item Cargo.lock batch with explicit null `item_subjects`
                serde_json::json!({
                    "messages": {
                        "op2": {
                            "subject": "chore(deps): record Cargo.lock v3 metadata",
                            "body": "Captures resolved workspace lockfile state.",
                            "item_subjects": null
                        }
                    }
                })
            };

            let envelope = serde_json::json!({
                "content": [{ "type": "text", "text": reply_json.to_string() }],
                "stop_reason": "end_turn"
            })
            .to_string();
            let http_resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                envelope.len(),
                envelope
            );
            let _ = stream.write_all(http_resp.as_bytes());
        }
    });

    let out_dir = r.join("llm-sliced-out");
    let ok_out = Command::new(bin_git_untangle())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr_ok}"))
        .args([
            "HEAD",
            "--model",
            "anthropic::claude-haiku-4-5",
            "--branch",
            "untangled/llm-sliced",
            "--output-dir",
            out_dir.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    let _ = server_ok.join();

    assert_eq!(
        ok_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let art: AnalysisArtifact = serde_json::from_slice(&ok_out.stdout).unwrap();
    assert_eq!(art.operations.len(), 2);
    assert_eq!(art.operations[0].name, "feat: add 15 modular feature units");
    assert_eq!(
        art.operations[1].name,
        "chore(deps): record Cargo.lock v3 metadata"
    );

    // Every single item commit (including slice 2 items i14..i16!) must carry its LLM-authored subject & body!
    let log_range = format!("{}..untangled/llm-sliced", art.parent);
    let full_log = git(r, &["log", "--format=%s%n%b---", &log_range]);
    assert!(
        full_log.contains("feat(mod_01): implement feature_01 entry"),
        "slice 1 item subject missing from git log:\n{full_log}"
    );
    assert!(
        full_log.contains("feat(mod_15): implement feature_15 entry"),
        "slice 2 item subject missing from git log:\n{full_log}"
    );
    assert!(
        full_log.contains("Adds src/mod_15.rs providing feature_15()."),
        "per-item commit description missing from git log:\n{full_log}"
    );
    assert!(
        full_log.contains("Operation context: Introduces all 15 feature modules"),
        "operation context missing from multi-item commit body:\n{full_log}"
    );
    assert!(
        full_log.contains("chore(deps): record Cargo.lock v3 metadata"),
        "op2 commit subject missing from git log:\n{full_log}"
    );
    // Final merge commit at branch tip must summarize the LLM-authored operations!
    let head_msg = git(r, &["log", "-1", "--format=%B", "untangled/llm-sliced"]);
    assert!(
        head_msg.contains("op1 [feature]: feat: add 15 modular feature units"),
        "final merge commit should list LLM-authored operation titles:\n{head_msg}"
    );
}

#[test]
fn test_mcp_log_stdio_server_revision_history_tools() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;

    let repo = init_repo();
    let r = repo.path();

    fs::create_dir_all(r.join("src")).unwrap();
    fs::write(
        r.join("src/auth.rs"),
        "pub fn verify_token(tok: &str) -> bool {\n    tok == \"secret\"\n}\n",
    )
    .unwrap();
    git(r, &["add", "src/auth.rs"]);
    git(r, &["commit", "-m", "feat(auth): add token verification"]);
    let c1 = git(r, &["rev-parse", "HEAD"]);
    git(r, &["tag", "v0.1.0"]);

    git(r, &["mv", "src/auth.rs", "src/security.rs"]);
    fs::write(
        r.join("src/security.rs"),
        "pub fn verify_token(tok: &str) -> bool {\n    tok.starts_with(\"bearer_\")\n}\n",
    )
    .unwrap();
    git(r, &["add", "-A"]);
    git(
        r,
        &[
            "commit",
            "-m",
            "refactor(auth): rename auth module to security",
        ],
    );
    git(r, &["notes", "add", "-m", "default review note", "HEAD"]);
    git(
        r,
        &[
            "notes",
            "--ref=mcs",
            "add",
            "-m",
            "#!/bin/sh\ngit mv src/auth.rs src/security.rs\n",
            "HEAD",
        ],
    );

    let mut child = Command::new(bin_git_chat())
        .args(["--mcp-log-server", "--repo", r.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn --mcp-log-server");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let mut rpc = |req: serde_json::Value| -> serde_json::Value {
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(line.trim()).expect("valid JSON-RPC response")
    };

    // 1. initialize
    let init = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": "2024-11-05", "capabilities": {} }
    }));
    assert_eq!(init["result"]["serverInfo"]["name"], "git-chat-log-mcp");

    // 2. tools/list
    let tools = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    }));
    let tool_names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for expected in [
        "git_log",
        "git_show_commit",
        "git_search_commits",
        "git_diff_revisions",
        "git_file_history",
        "git_blame",
        "git_list_refs",
        "git_show_file",
        "git_commit_ancestry",
        "git_list_notes",
        "git_show_notes",
    ] {
        assert!(tool_names.contains(&expected), "missing tool {expected}");
    }

    // 3. git_search_commits (pickaxe_string)
    let pickaxe = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "git_search_commits",
            "arguments": { "query": "bearer_", "mode": "pickaxe_string" }
        }
    }));
    assert_eq!(pickaxe["result"]["isError"], false);
    assert!(pickaxe["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("rename auth module to security"));

    // 4. git_file_history across rename
    let hist = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "git_file_history",
            "arguments": { "path": "src/security.rs" }
        }
    }));
    let hist_text = hist["result"]["content"][0]["text"].as_str().unwrap();
    assert!(hist_text.contains("add token verification"));
    assert!(hist_text.contains("rename auth module to security"));

    // 5. git_show_file at older rev + git_list_refs + git_commit_ancestry
    let old_file = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": {
            "name": "git_show_file",
            "arguments": { "rev": c1, "path": "src/auth.rs", "start_line": 1, "end_line": 2 }
        }
    }));
    assert!(old_file["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("secret"));

    let refs = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 6,
        "method": "tools/call",
        "params": { "name": "git_list_refs", "arguments": { "kind": "all" } }
    }));
    assert!(refs["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("v0.1.0"));

    // 6. Git notes tools (`git_list_notes`, `git_show_notes`, and `git_show_commit` with notes)
    let list_notes = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": { "name": "git_list_notes", "arguments": {} }
    }));
    assert_eq!(list_notes["result"]["isError"], false);
    let list_notes_text = list_notes["result"]["content"][0]["text"].as_str().unwrap();
    assert!(list_notes_text.contains("refs/notes/commits"));
    assert!(list_notes_text.contains("refs/notes/mcs"));

    let show_notes = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 8,
        "method": "tools/call",
        "params": { "name": "git_show_notes", "arguments": { "rev": "HEAD" } }
    }));
    assert_eq!(show_notes["result"]["isError"], false);
    let show_notes_text = show_notes["result"]["content"][0]["text"].as_str().unwrap();
    assert!(show_notes_text.contains("default review note"));
    assert!(show_notes_text.contains("git mv src/auth.rs src/security.rs"));

    let show_commit_with_notes = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "tools/call",
        "params": { "name": "git_show_commit", "arguments": { "rev": "HEAD", "stat_only": true } }
    }));
    assert_eq!(show_commit_with_notes["result"]["isError"], false);
    let show_commit_text = show_commit_with_notes["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(show_commit_text.contains("git mv src/auth.rs src/security.rs"));

    // 7. Flag-injection protection
    let bad = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "tools/call",
        "params": { "name": "git_show_commit", "arguments": { "rev": "--all" } }
    }));
    assert_eq!(bad["result"]["isError"], true);

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn test_git_chat_log_interactive_mcp_tool_loop() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::process::Stdio;
    use std::thread;

    let repo = init_repo();
    let r = repo.path();

    fs::write(r.join("app.rs"), "pub fn init() {}\n").unwrap();
    git(r, &["add", "app.rs"]);
    git(r, &["commit", "-m", "chore: initial app"]);

    fs::write(
        r.join("app.rs"),
        "pub fn init() { enable_rate_limiter(); }\npub fn enable_rate_limiter() {}\n",
    )
    .unwrap();
    git(r, &["add", "app.rs"]);
    git(r, &["commit", "-m", "feat: add rate limiter hook"]);

    // Mock Anthropic server:
    // Turn 1: asks MCP server to call `git_search_commits` for `enable_rate_limiter`
    // Turn 2: reads MCP tool_result and returns final answer citing the commit
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        for round in 0..2 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .ok();
            let mut req_bytes = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        req_bytes.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&req_bytes);
                        if let Some(hdr_end) = text.find("\r\n\r\n") {
                            let cl = text[..hdr_end]
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if req_bytes.len() >= hdr_end + 4 + cl {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let req_str = String::from_utf8_lossy(&req_bytes);
            assert!(
                req_str.contains("git_search_commits"),
                "MCP tool definitions must be sent to LLM"
            );
            let envelope = if round == 0 {
                serde_json::json!({
                    "content": [{
                        "type": "tool_use",
                        "id": "tu_search_1",
                        "name": "git_search_commits",
                        "input": { "query": "enable_rate_limiter", "mode": "pickaxe_string" }
                    }],
                    "stop_reason": "tool_use"
                })
            } else {
                assert!(
                    req_str.contains("feat: add rate limiter hook"),
                    "second LLM round must receive MCP tool_result:\n{req_str}"
                );
                serde_json::json!({
                    "content": [{
                        "type": "text",
                        "text": "The rate limiter was introduced in `feat: add rate limiter hook`."
                    }],
                    "stop_reason": "end_turn"
                })
            }
            .to_string();

            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                envelope.len(),
                envelope
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let mut child = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr}"))
        .args(["--model", "anthropic::claude-sonnet-4-5", "log"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "/tools").unwrap();
        writeln!(stdin, "/tool git_list_refs {{\"kind\":\"branches\"}}").unwrap();
        writeln!(stdin, "Which commit introduced enable_rate_limiter?").unwrap();
        writeln!(stdin, "/quit").unwrap();
    }

    let out = child.wait_with_output().unwrap();
    let _ = server.join();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("MCP server `git-chat-log-mcp`"));
    assert!(stderr.contains("[mcp] calling git_search_commits"));
    assert!(stdout.contains("HEAD: main"));
    assert!(stdout.contains("The rate limiter was introduced in `feat: add rate limiter hook`."));
}

#[test]
fn test_git_chat_commit_autogenerates_message_and_handles_flags() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    let repo = init_repo();
    let r = repo.path();

    fs::write(r.join("constants.rs"), "pub const MATH_VERSION: u32 = 1;\n").unwrap();
    fs::write(
        r.join("lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
    )
    .unwrap();
    git(r, &["add", "constants.rs", "lib.rs"]);
    git(r, &["commit", "-m", "feat: add initial math library"]);

    // 1. Nothing staged should fail with EXIT_PRECONDITION (3)
    let empty_out = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .args(["--model", "anthropic::claude-sonnet-4-5", "commit"])
        .output()
        .unwrap();
    assert_eq!(empty_out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&empty_out.stderr).contains("nothing staged to commit"));

    // 2. Stage a change and test `--dry-run`, actual `git chat commit`, `--prompt`, `-a`, and nudge
    fs::write(
        r.join("lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\npub fn mul(a: i32, b: i32) -> i32 { a * b }\n",
    )
    .unwrap();
    git(r, &["add", "lib.rs"]);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        // Total HTTP rounds across subtests:
        // 2a (--dry-run): 3 rounds (inspect patch+baseline -> inspect unchanged baseline file -> commit)
        // 2b (--prompt):  2 rounds (inspect patch -> commit)
        // 2c (-a):        2 rounds (inspect patch -> commit)
        // 2d (nudge):     2 rounds (plain text -> nudged -> commit with `description`)
        for _ in 0..9 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .ok();
            let mut req_bytes = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        req_bytes.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&req_bytes);
                        if let Some(hdr_end) = text.find("\r\n\r\n") {
                            let cl = text[..hdr_end]
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if req_bytes.len() >= hdr_end + 4 + cl {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let req_str = String::from_utf8_lossy(&req_bytes);
            assert!(
                req_str.contains("\"name\":\"commit\"")
                    && req_str.contains("\"name\":\"git_diff_patch\"")
                    && req_str.contains("\"name\":\"git_diff_show_file\"")
                    && req_str.contains("\"name\":\"git_show_file\""),
                "commit MCP tool definitions must be sent to LLM:\n{req_str}"
            );

            let has_tool_result = req_str.contains("\"type\":\"tool_result\"");
            let envelope = if req_str.contains("nudge_test.txt") {
                if req_str.contains("have not called the `commit` MCP tool yet") {
                    serde_json::json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "tu_commit_nudge",
                            "name": "commit",
                            "input": {
                                "description": "docs: add nudge test note\n\nVerifies nudge fallback."
                            }
                        }],
                        "stop_reason": "tool_use"
                    })
                } else {
                    // Initial prompt must NOT contain file patch contents
                    assert!(
                        !req_str.contains("nudge-body-content"),
                        "initial prompt must not include file patches"
                    );
                    serde_json::json!({
                        "content": [{
                            "type": "text",
                            "text": "I think the message should be docs: add nudge test note."
                        }],
                        "stop_reason": "end_turn"
                    })
                }
            } else if req_str.contains("mention overflow") {
                if !has_tool_result {
                    assert!(
                        !req_str.contains("pub fn mul(a: i32"),
                        "initial prompt must contain file list only, not patches"
                    );
                    serde_json::json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "tu_patch_overflow",
                            "name": "git_diff_patch",
                            "input": { "path": "lib.rs" }
                        }],
                        "stop_reason": "tool_use"
                    })
                } else {
                    assert!(
                        req_str.contains("pub fn mul(a: i32"),
                        "tool_result must include the examined patch"
                    );
                    serde_json::json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "tu_commit_overflow",
                            "name": "commit",
                            "input": {
                                "subject": "feat(math): add mul helper with overflow note",
                                "body": "Adds `mul` alongside `add`.\nNote: callers should check for integer overflow."
                            }
                        }],
                        "stop_reason": "tool_use"
                    })
                }
            } else if req_str.contains("feat(math): add mul helper with overflow note") {
                // Subtest 2c (`git chat commit -a` after 2b's commit is in recent subjects)
                if !has_tool_result {
                    assert!(
                        !req_str.contains("pub fn sub(a: i32"),
                        "initial prompt for `-a` must not include file patches"
                    );
                    serde_json::json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "tu_patch_sub",
                            "name": "git_diff_patch",
                            "input": { "path": "lib.rs" }
                        }],
                        "stop_reason": "tool_use"
                    })
                } else {
                    assert!(
                        req_str.contains("pub fn sub(a: i32"),
                        "MCP git_diff_patch for `-a` must return worktree patch"
                    );
                    serde_json::json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "tu_commit_sub",
                            "name": "commit",
                            "input": {
                                "subject": "feat(math): add sub helper",
                                "body": ""
                            }
                        }],
                        "stop_reason": "tool_use"
                    })
                }
            } else {
                // Subtest 2a (`--dry-run`): multi-round MCP inspection of patch + baseline code
                if !has_tool_result {
                    assert!(
                        req_str.contains("lib.rs"),
                        "initial prompt must contain changed file list"
                    );
                    assert!(
                        !req_str.contains("pub fn mul(a: i32"),
                        "initial prompt must NOT contain file patches:\n{req_str}"
                    );
                    serde_json::json!({
                        "content": [
                            {
                                "type": "tool_use",
                                "id": "tu_patch_1",
                                "name": "git_diff_patch",
                                "input": { "path": "lib.rs" }
                            },
                            {
                                "type": "tool_use",
                                "id": "tu_before_1",
                                "name": "git_diff_show_file",
                                "input": { "path": "lib.rs", "side": "before" }
                            }
                        ],
                        "stop_reason": "tool_use"
                    })
                } else if !req_str.contains("MATH_VERSION") {
                    assert!(
                        req_str.contains("pub fn mul(a: i32")
                            && req_str.contains("pub fn add(a: i32"),
                        "second round must receive patch and baseline file content"
                    );
                    serde_json::json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "tu_baseline_const",
                            "name": "git_show_file",
                            "input": { "path": "constants.rs" }
                        }],
                        "stop_reason": "tool_use"
                    })
                } else {
                    serde_json::json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "tu_commit_dry",
                            "name": "commit",
                            "input": {
                                "subject": "feat(math): add mul helper",
                                "body": "Adds integer multiplication to lib.rs."
                            }
                        }],
                        "stop_reason": "tool_use"
                    })
                }
            }
            .to_string();

            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                envelope.len(),
                envelope
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let head_before = git(r, &["rev-parse", "HEAD"]);

    // 2a. --dry-run prints generated message without creating a commit
    let dry_out = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr}"))
        .args([
            "--model",
            "anthropic::claude-sonnet-4-5",
            "commit",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert_eq!(
        dry_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&dry_out.stderr)
    );
    assert!(String::from_utf8_lossy(&dry_out.stdout).contains("feat(math): add mul helper"));
    assert_eq!(git(r, &["rev-parse", "HEAD"]), head_before);

    // 2b. Real `git chat --prompt "..." commit` commits with autogenerated message
    let commit_out = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr}"))
        .args([
            "--model",
            "anthropic::claude-sonnet-4-5",
            "--prompt",
            "mention overflow",
            "commit",
        ])
        .output()
        .unwrap();
    assert_eq!(
        commit_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&commit_out.stderr)
    );
    let committed_msg = git(r, &["log", "-1", "--format=%B"]);
    assert!(committed_msg.contains("feat(math): add mul helper with overflow note"));
    assert!(committed_msg.contains("integer overflow"));

    // 2c. `git chat commit -a` stages tracked modifications and commits
    fs::write(
        r.join("lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\npub fn mul(a: i32, b: i32) -> i32 { a * b }\npub fn sub(a: i32, b: i32) -> i32 { a - b }\n",
    )
    .unwrap();
    let all_out = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr}"))
        .args(["--model", "anthropic::claude-sonnet-4-5", "commit", "-a"])
        .output()
        .unwrap();
    assert_eq!(
        all_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&all_out.stderr)
    );
    assert_eq!(
        git(r, &["log", "-1", "--format=%s"]),
        "feat(math): add sub helper"
    );

    // 2d. Nudge when LLM replies with plain text instead of calling `commit`
    fs::write(r.join("nudge_test.txt"), "nudge-body-content\n").unwrap();
    git(r, &["add", "nudge_test.txt"]);
    let nudge_out = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr}"))
        .args(["--model", "anthropic::claude-sonnet-4-5", "commit"])
        .output()
        .unwrap();
    let _ = server.join();
    assert_eq!(
        nudge_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&nudge_out.stderr)
    );
    assert_eq!(
        git(r, &["log", "-1", "--format=%s"]),
        "docs: add nudge test note"
    );

    // 3. Explicit `-m` bypasses LLM and commits directly
    fs::write(r.join("notes.txt"), "manual\n").unwrap();
    git(r, &["add", "notes.txt"]);
    let manual_out = Command::new(bin_git_chat())
        .current_dir(r)
        .args(["commit", "-m", "docs: manual commit message"])
        .output()
        .unwrap();
    assert_eq!(manual_out.status.code(), Some(0));
    assert_eq!(
        git(r, &["log", "-1", "--format=%s"]),
        "docs: manual commit message"
    );
}

#[test]
fn test_general_git_chat_mcp_command_dispatch_and_stdio_server() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::process::Stdio;
    use std::thread;

    let repo = init_repo();
    let r = repo.path();

    fs::write(r.join("hello.txt"), "hello\n").unwrap();
    git(r, &["add", "hello.txt"]);
    git(r, &["commit", "-m", "chore: initial commit"]);

    // 1. Standalone `--mcp-git-server` exposes ONLY `git_run` (not git-log toolset) and guards against recursive `git chat`
    let mut srv = Command::new(bin_git_chat())
        .args(["--mcp-git-server", "--repo", r.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut srv_in = srv.stdin.take().unwrap();
    let mut srv_out = BufReader::new(srv.stdout.take().unwrap());
    let mut rpc = |req: serde_json::Value| -> serde_json::Value {
        writeln!(srv_in, "{req}").unwrap();
        srv_in.flush().unwrap();
        let mut line = String::new();
        srv_out.read_line(&mut line).unwrap();
        serde_json::from_str(line.trim()).unwrap()
    };

    let init = rpc(serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}
    }));
    assert_eq!(
        init["result"]["serverInfo"]["name"],
        "git-chat-dispatch-mcp"
    );

    let tools = rpc(serde_json::json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}
    }));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(names, vec!["git_run"]);

    let recursive = rpc(serde_json::json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": { "name": "git_run", "arguments": { "args": ["chat", "status"] } }
    }));
    assert_eq!(recursive["result"]["isError"], true);

    drop(srv_in);
    assert!(srv.wait().unwrap().success());

    // 2. General `git chat` (no subcommand) dispatches git commands via MCP `git_run`
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let mock = thread::spawn(move || {
        for round in 0..2 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .ok();
            let mut req_bytes = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        req_bytes.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&req_bytes);
                        if let Some(hdr_end) = text.find("\r\n\r\n") {
                            let cl = text[..hdr_end]
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if req_bytes.len() >= hdr_end + 4 + cl {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let req_str = String::from_utf8_lossy(&req_bytes);
            assert!(req_str.contains("\"git_run\""));
            assert!(
                !req_str.contains("\"git_search_commits\""),
                "general git chat should not include git-log toolset"
            );
            let envelope = if round == 0 {
                serde_json::json!({
                    "content": [{
                        "type": "tool_use",
                        "id": "tu_branch_1",
                        "name": "git_run",
                        "input": { "args": ["checkout", "-b", "feat/mcp-dispatch"] }
                    }],
                    "stop_reason": "tool_use"
                })
            } else {
                assert!(req_str.contains("exit_code: 0"));
                serde_json::json!({
                    "content": [{
                        "type": "text",
                        "text": "Switched to new branch `feat/mcp-dispatch`."
                    }],
                    "stop_reason": "end_turn"
                })
            }
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                envelope.len(),
                envelope
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let out = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr}"))
        .args([
            "--model",
            "anthropic::claude-sonnet-4-5",
            "--prompt",
            "Create and switch to branch feat/mcp-dispatch",
            "--one-shot",
        ])
        .output()
        .unwrap();
    let _ = mock.join();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("feat/mcp-dispatch"));
    assert_eq!(
        git(r, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "feat/mcp-dispatch"
    );
}

#[test]
fn test_git_chat_mergetool_mcp_resolves_conflicts() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    let repo = init_repo();
    let r = repo.path();

    // Create a clean 3-way merge conflict in `config.txt`
    fs::write(r.join("config.txt"), "timeout=10\nretries=3\n").unwrap();
    git(r, &["add", "config.txt"]);
    git(r, &["commit", "-m", "base config"]);

    git(r, &["checkout", "-b", "feature-timeout"]);
    fs::write(r.join("config.txt"), "timeout=30\nretries=3\n").unwrap();
    git(r, &["add", "config.txt"]);
    git(r, &["commit", "-m", "increase timeout to 30"]);

    git(r, &["checkout", "main"]);
    fs::write(r.join("config.txt"), "timeout=15\nretries=5\n").unwrap();
    git(r, &["add", "config.txt"]);
    git(r, &["commit", "-m", "bump timeout to 15 and retries to 5"]);

    // Trigger merge conflict (expected non-zero exit code)
    let merge_status = Command::new("git")
        .current_dir(r)
        .args(["merge", "feature-timeout"])
        .output()
        .unwrap();
    assert!(!merge_status.status.success(), "merge should conflict");
    assert!(fs::read_to_string(r.join("config.txt"))
        .unwrap()
        .contains("<<<<<<<"));

    // Mock Anthropic server:
    // Round 0: inspect conflict via `git_inspect_conflict`
    // Round 1: resolve conflict via `git_resolve_file` combining timeout=30 and retries=5
    // Round 2: check `git_merge_status` and return final summary
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let mock = thread::spawn(move || {
        for round in 0..3 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .ok();
            let mut req_bytes = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        req_bytes.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&req_bytes);
                        if let Some(hdr_end) = text.find("\r\n\r\n") {
                            let cl = text[..hdr_end]
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if req_bytes.len() >= hdr_end + 4 + cl {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let req_str = String::from_utf8_lossy(&req_bytes);
            assert!(req_str.contains("\"git_resolve_file\""));
            let envelope = match round {
                0 => serde_json::json!({
                    "content": [{
                        "type": "tool_use",
                        "id": "tu_inspect_1",
                        "name": "git_inspect_conflict",
                        "input": { "path": "config.txt" }
                    }],
                    "stop_reason": "tool_use"
                }),
                1 => {
                    assert!(req_str.contains("Conflict markers:"));
                    serde_json::json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "tu_resolve_1",
                            "name": "git_resolve_file",
                            "input": {
                                "path": "config.txt",
                                "content": "timeout=30\nretries=5\n",
                                "stage": true
                            }
                        }],
                        "stop_reason": "tool_use"
                    })
                }
                _ => {
                    assert!(req_str.contains("Remaining unmerged files: 0"));
                    serde_json::json!({
                        "content": [{
                            "type": "text",
                            "text": "Resolved config.txt combining timeout=30 and retries=5 and staged it. Run `git commit` to finish the merge."
                        }],
                        "stop_reason": "end_turn"
                    })
                }
            }
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                envelope.len(),
                envelope
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let out = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr}"))
        .args([
            "--model",
            "anthropic::claude-sonnet-4-5",
            "--prompt",
            "Resolve config.txt keeping timeout=30 and retries=5",
            "--one-shot",
            "mergetool",
        ])
        .output()
        .unwrap();
    let _ = mock.join();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read_to_string(r.join("config.txt")).unwrap(),
        "timeout=30\nretries=5\n"
    );
    let remaining = git(r, &["diff", "--name-only", "--diff-filter=U"]);
    assert!(
        remaining.is_empty(),
        "all conflicts should be resolved and staged"
    );

    // Re-running `git chat mergetool` when no conflicts remain exits cleanly
    let clean_out = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .args(["--model", "anthropic::claude-sonnet-4-5", "mergetool"])
        .output()
        .unwrap();
    assert_eq!(clean_out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&clean_out.stdout).contains("No unmerged files to resolve."));
}

#[test]
fn test_mcp_diff_stdio_server_scoped_tools_and_notes() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;

    let repo = init_repo();
    let r = repo.path();

    fs::create_dir_all(r.join("src")).unwrap();
    fs::create_dir_all(r.join("docs")).unwrap();
    fs::write(r.join("src/alpha.rs"), "pub fn alpha() -> i32 { 1 }\n").unwrap();
    fs::write(r.join("src/beta.rs"), "pub fn beta() -> i32 { 2 }\n").unwrap();
    fs::write(r.join("docs/guide.md"), "# Guide v1\n").unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-m", "chore: baseline"]);
    git(r, &["notes", "add", "-m", "baseline main note", "HEAD"]);
    git(r, &["checkout", "-b", "feature"]);

    fs::write(r.join("src/alpha.rs"), "pub fn alpha() -> i32 { 42 }\n").unwrap();
    fs::write(
        r.join("src/beta.rs"),
        "pub const NEW_TOKEN: &str = \"v2\";\npub fn beta() -> i32 { 2 }\n",
    )
    .unwrap();
    fs::write(r.join("docs/guide.md"), "# Guide v2 (out of src/ scope)\n").unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-m", "feat: update alpha and beta"]);
    git(
        r,
        &[
            "notes",
            "--ref=mcs",
            "add",
            "-m",
            "#!/bin/sh\n# mcs-version: 1\nsed -i 's/1/42/' src/alpha.rs\n",
            "HEAD",
        ],
    );

    let mut child = Command::new(bin_git_chat())
        .args([
            "--mcp-diff-server",
            "--repo",
            r.to_str().unwrap(),
            "--",
            "main..HEAD",
            "--",
            "src/",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn --mcp-diff-server");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let mut rpc = |req: serde_json::Value| -> serde_json::Value {
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(line.trim()).expect("valid JSON-RPC response")
    };

    // 1. initialize
    let init = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": "2024-11-05", "capabilities": {} }
    }));
    assert_eq!(init["result"]["serverInfo"]["name"], "git-chat-diff-mcp");

    // 2. tools/list
    let tools = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    }));
    let tool_names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for expected in [
        "git_diff_stat",
        "git_diff_patch",
        "git_diff_search",
        "git_diff_show_file",
        "git_diff_commits",
        "git_show_commit",
        "git_file_history",
        "git_blame",
        "git_list_notes",
        "git_show_notes",
    ] {
        assert!(tool_names.contains(&expected), "missing tool {expected}");
    }

    // 3. git_diff_stat is scoped to src/ (excludes docs/guide.md)
    let stat = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": { "name": "git_diff_stat", "arguments": {} }
    }));
    assert_eq!(stat["result"]["isError"], false);
    let stat_text = stat["result"]["content"][0]["text"].as_str().unwrap();
    assert!(stat_text.contains("src/alpha.rs"));
    assert!(stat_text.contains("src/beta.rs"));
    assert!(!stat_text.contains("docs/guide.md"));

    // 4. git_diff_patch rejects out-of-scope path and serves in-scope file
    let oos = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": { "name": "git_diff_patch", "arguments": { "path": "docs/guide.md" } }
    }));
    assert_eq!(oos["result"]["isError"], true);

    let patch = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 5,
        "method": "tools/call",
        "params": { "name": "git_diff_patch", "arguments": { "path": "src/alpha.rs" } }
    }));
    assert_eq!(patch["result"]["isError"], false);
    let patch_text = patch["result"]["content"][0]["text"].as_str().unwrap();
    assert!(patch_text.contains("-pub fn alpha() -> i32 { 1 }"));
    assert!(patch_text.contains("+pub fn alpha() -> i32 { 42 }"));

    // 5. git_diff_search finds pickaxe matches inside scope
    let search = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 6,
        "method": "tools/call",
        "params": { "name": "git_diff_search", "arguments": { "query": "NEW_TOKEN" } }
    }));
    assert_eq!(search["result"]["isError"], false);
    let search_text = search["result"]["content"][0]["text"].as_str().unwrap();
    assert!(search_text.contains("src/beta.rs"));
    assert!(search_text.contains("NEW_TOKEN"));

    // 6. git_diff_show_file reads before and after sides
    let before = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": { "name": "git_diff_show_file", "arguments": { "path": "src/alpha.rs", "side": "before" } }
    }));
    assert!(before["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("{ 1 }"));
    let after = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 8,
        "method": "tools/call",
        "params": { "name": "git_diff_show_file", "arguments": { "path": "src/alpha.rs", "side": "after" } }
    }));
    assert!(after["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("{ 42 }"));

    // 7. git_diff_commits lists commits in main..HEAD
    let commits = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "tools/call",
        "params": { "name": "git_diff_commits", "arguments": {} }
    }));
    let commits_text = commits["result"]["content"][0]["text"].as_str().unwrap();
    assert!(commits_text.contains("feat: update alpha and beta"));
    assert!(!commits_text.contains("chore: baseline"));

    // 8. git_list_notes defaults to diff range (main..HEAD), and git_show_notes defaults to HEAD
    let notes_scoped = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "tools/call",
        "params": { "name": "git_list_notes", "arguments": {} }
    }));
    let notes_scoped_text = notes_scoped["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(notes_scoped_text.contains("refs/notes/mcs (1 matching note(s))"));
    assert!(notes_scoped_text.contains("refs/notes/commits (0 matching note(s))"));

    let show_default = rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "tools/call",
        "params": { "name": "git_show_notes", "arguments": {} }
    }));
    assert!(show_default["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("mcs-version: 1"));

    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn test_git_chat_diff_interactive_mcp_tool_loop_and_volume_limit() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::process::Stdio;
    use std::thread;

    let repo = init_repo();
    let r = repo.path();

    fs::create_dir_all(r.join("src")).unwrap();
    fs::write(r.join("src/big.rs"), "// baseline\n").unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-m", "chore: baseline"]);

    let large_body: String = (0..80)
        .map(|i| format!("pub fn generated_helper_{i:02}() -> usize {{ {i} }}\n"))
        .collect();
    fs::write(r.join("src/big.rs"), &large_body).unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-m", "feat: add generated helpers"]);
    git(
        r,
        &[
            "notes",
            "--ref=mcs",
            "add",
            "-m",
            "#!/bin/sh\n# generated via codegen tool\n",
            "HEAD",
        ],
    );

    // 1. `--no-chat diff` passes through directly to git diff
    let no_chat = Command::new(bin_git_chat())
        .current_dir(r)
        .args(["--no-chat", "diff", "--stat", "HEAD~1..HEAD", "--", "src/"])
        .output()
        .unwrap();
    assert!(no_chat.status.success());
    assert!(String::from_utf8_lossy(&no_chat.stdout).contains("src/big.rs"));

    // 2. Interactive `git chat --max-bytes 512 diff HEAD~1..HEAD -- src/`
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        for round in 0..2 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .ok();
            let mut req_bytes = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        req_bytes.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&req_bytes);
                        if let Some(hdr_end) = text.find("\r\n\r\n") {
                            let cl = text[..hdr_end]
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if req_bytes.len() >= hdr_end + 4 + cl {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let req_str = String::from_utf8_lossy(&req_bytes);
            assert!(
                req_str.contains("git_diff_patch") && req_str.contains("git_show_notes"),
                "scoped diff MCP tool definitions and notes tools must be sent to LLM"
            );
            assert!(
                req_str.contains("truncated to 512 bytes"),
                "pre-fed diff overview must be volume-limited to --max-bytes"
            );
            let envelope = if round == 0 {
                serde_json::json!({
                    "content": [{
                        "type": "tool_use",
                        "id": "tu_notes_1",
                        "name": "git_show_notes",
                        "input": { "notes_ref": "mcs" }
                    }],
                    "stop_reason": "tool_use"
                })
            } else {
                assert!(
                    req_str.contains("generated via codegen tool"),
                    "second LLM round must receive MCP git_show_notes tool_result:\n{req_str}"
                );
                serde_json::json!({
                    "content": [{
                        "type": "text",
                        "text": "The MCS note indicates `src/big.rs` was generated via codegen tool."
                    }],
                    "stop_reason": "end_turn"
                })
            }
            .to_string();

            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                envelope.len(),
                envelope
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let mut child = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr}"))
        .args([
            "--model",
            "anthropic::claude-sonnet-4-5",
            "--max-bytes",
            "512",
            "diff",
            "HEAD~1..HEAD",
            "--",
            "src/",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "Check the MCS note for this diff.").unwrap();
        writeln!(stdin, "/quit").unwrap();
    }

    let out = child.wait_with_output().unwrap();
    let _ = server.join();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("MCP server `git-chat-diff-mcp`"));
    assert!(stderr.contains("[mcp] calling git_show_notes"));
    assert!(stdout.contains("src/big.rs"));
    assert!(stdout.contains("The MCS note indicates `src/big.rs` was generated via codegen tool."));
}

#[test]
fn test_git_chat_review_creates_review_via_mcp_and_warns_dirty() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    let repo = init_repo();
    let r = repo.path();

    // Commit 1 (baseline)
    fs::write(
        r.join("tools.rs"),
        "pub fn div(a: i32, b: i32) -> i32 {\n    if b == 0 { return 0; }\n    a / b\n}\n",
    )
    .unwrap();
    fs::write(r.join("helper.rs"), "pub const MAX_VAL: i32 = 100;\n").unwrap();
    git(r, &["add", "tools.rs", "helper.rs"]);
    git(r, &["commit", "-m", "feat: add initial math and helper"]);
    let c1 = git(r, &["rev-parse", "HEAD"]);

    // Commit 2 (introduces a bug in tools.rs: removes zero check)
    fs::write(
        r.join("tools.rs"),
        "pub fn div(a: i32, b: i32) -> i32 {\n    a / b\n}\n",
    )
    .unwrap();
    git(r, &["add", "tools.rs"]);
    git(r, &["commit", "-m", "refactor: simplify div"]);
    let c2 = git(r, &["rev-parse", "HEAD"]);

    // Commit 3 (HEAD: touches tools.rs again)
    fs::write(
        r.join("tools.rs"),
        "pub fn div(a: i32, b: i32) -> i32 {\n    // fast path\n    a / b\n}\n",
    )
    .unwrap();
    git(r, &["add", "tools.rs"]);
    git(r, &["commit", "-m", "docs: add comment to div"]);
    let c3 = git(r, &["rev-parse", "HEAD"]);

    // Make working tree dirty before test 1
    fs::write(r.join("uncommitted.txt"), "dirty worktree\n").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        // Test 1 (HEAD vs HEAD^1, dirty tree): 3 rounds
        //   round 0: inspect patch + old file + new file
        //   round 1: add inline comment via review_add_comment
        //   round 2: final summary
        // Test 2 (--base c1 --rev c2 --session custom-audit, clean tree): 3 rounds
        //   round 0: inspect patch + old file + unchanged helper.rs
        //   round 1: add comment on side="original" (checks base_rev override!)
        //   round 2: final summary
        for _ in 0..6 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .ok();
            let mut req_bytes = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        req_bytes.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&req_bytes);
                        if let Some(hdr_end) = text.find("\r\n\r\n") {
                            let cl = text[..hdr_end]
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if req_bytes.len() >= hdr_end + 4 + cl {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let req_str = String::from_utf8_lossy(&req_bytes);
            assert!(
                req_str.contains("\"name\":\"git_diff_patch\"")
                    && req_str.contains("\"name\":\"git_diff_show_file\"")
                    && req_str.contains("\"name\":\"git_show_file\"")
                    && req_str.contains("\"name\":\"review_add_comment\""),
                "review MCP tool definitions must be sent to LLM:\n{req_str}"
            );

            let has_tool_result = req_str.contains("\"type\":\"tool_result\"");
            let envelope = if req_str.contains("custom-audit") {
                if !has_tool_result {
                    assert!(
                        req_str.contains("tools.rs"),
                        "initial prompt must contain changed file list"
                    );
                    assert!(
                        !req_str.contains("if b == 0"),
                        "initial prompt must NOT include file patches"
                    );
                    serde_json::json!({
                        "content": [
                            {
                                "type": "tool_use",
                                "id": "tu_rev2_patch",
                                "name": "git_diff_patch",
                                "input": { "path": "tools.rs" }
                            },
                            {
                                "type": "tool_use",
                                "id": "tu_rev2_before",
                                "name": "git_diff_show_file",
                                "input": { "path": "tools.rs", "side": "before" }
                            },
                            {
                                "type": "tool_use",
                                "id": "tu_rev2_helper",
                                "name": "git_show_file",
                                "input": { "path": "helper.rs" }
                            }
                        ],
                        "stop_reason": "tool_use"
                    })
                } else if !req_str.contains("Division by zero guard was removed") {
                    assert!(
                        req_str.contains("if b == 0") && req_str.contains("MAX_VAL"),
                        "tool results must contain old file patch and helper.rs"
                    );
                    serde_json::json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "tu_rev2_comment",
                            "name": "review_add_comment",
                            "input": {
                                "path": "tools.rs",
                                "start_line": 2,
                                "end_line": 2,
                                "side": "original",
                                "body": "Division by zero guard was removed here."
                            }
                        }],
                        "stop_reason": "tool_use"
                    })
                } else {
                    serde_json::json!({
                        "content": [{
                            "type": "text",
                            "text": "Review complete for custom-audit: 1 critical issue found."
                        }],
                        "stop_reason": "end_turn"
                    })
                }
            } else if !has_tool_result {
                // Test 1: HEAD vs HEAD^1
                assert!(
                    req_str.contains("tools.rs"),
                    "initial prompt must contain file change list"
                );
                assert!(
                    !req_str.contains("// fast path"),
                    "initial prompt must NOT contain file patches:\n{req_str}"
                );
                serde_json::json!({
                    "content": [
                        {
                            "type": "tool_use",
                            "id": "tu_rev1_patch",
                            "name": "git_diff_patch",
                            "input": { "path": "tools.rs" }
                        },
                        {
                            "type": "tool_use",
                            "id": "tu_rev1_before",
                            "name": "git_diff_show_file",
                            "input": { "path": "tools.rs", "side": "before" }
                        },
                        {
                            "type": "tool_use",
                            "id": "tu_rev1_after",
                            "name": "git_diff_show_file",
                            "input": { "path": "tools.rs", "side": "after" }
                        }
                    ],
                    "stop_reason": "tool_use"
                })
            } else if !req_str.contains("Comment does not guard against b == 0") {
                assert!(
                    req_str.contains("// fast path"),
                    "tool results must contain the new file / patch"
                );
                serde_json::json!({
                    "content": [{
                        "type": "tool_use",
                        "id": "tu_rev1_comment",
                        "name": "review_add_comment",
                        "input": {
                            "path": "tools.rs",
                            "start_line": 2,
                            "end_line": 3,
                            "side": "modified",
                            "body": "Comment does not guard against b == 0."
                        }
                    }],
                    "stop_reason": "tool_use"
                })
            } else {
                serde_json::json!({
                    "content": [{
                        "type": "text",
                        "text": "Review complete: added 1 comment on tools.rs."
                    }],
                    "stop_reason": "end_turn"
                })
            }
            .to_string();

            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                envelope.len(),
                envelope
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    // 1. Default `git chat review` (HEAD vs HEAD^1) on dirty working tree
    let out1 = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr}"))
        .args(["--model", "anthropic::claude-sonnet-4-5", "review"])
        .output()
        .unwrap();
    assert_eq!(
        out1.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let stderr1 = String::from_utf8_lossy(&out1.stderr);
    let stdout1 = String::from_utf8_lossy(&out1.stdout);
    assert!(
        stderr1.contains("warning: working tree is not clean"),
        "expected dirty working tree warning, got:\n{stderr1}"
    );
    assert!(stdout1.contains("Review complete: added 1 comment on tools.rs."));

    let expected_session = format!("review-{}", &c3[..7]);
    let note1 = git(
        r,
        &[
            "notes",
            &format!("--ref=refs/notes/review/{expected_session}.json"),
            "show",
            &c3,
        ],
    );
    assert!(
        note1.contains("Comment does not guard against b == 0."),
        "review note on HEAD must contain the comment:\n{note1}"
    );
    assert!(
        note1.contains("// fast path"),
        "selectedText should be extracted from HEAD:\n{note1}"
    );

    // 2. Clean tree + override base and target via --base and --rev (and --session)
    fs::remove_file(r.join("uncommitted.txt")).unwrap();
    let out2 = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr}"))
        .args([
            "--model",
            "anthropic::claude-sonnet-4-5",
            "review",
            "--session",
            "custom-audit",
            "--base",
            &c1,
            "--rev",
            &c2,
        ])
        .output()
        .unwrap();
    let _ = server.join();
    assert_eq!(
        out2.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let stderr2 = String::from_utf8_lossy(&out2.stderr);
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(
        !stderr2.contains("warning: working tree is not clean"),
        "clean working tree should not warn:\n{stderr2}"
    );
    assert!(stdout2.contains("Review complete for custom-audit: 1 critical issue found."));

    let note2 = git(
        r,
        &[
            "notes",
            "--ref=refs/notes/review/custom-audit.json",
            "show",
            &c2,
        ],
    );
    assert!(
        note2.contains("Division by zero guard was removed here."),
        "review note on c2 must contain the comment:\n{note2}"
    );
    assert!(
        note2.contains("if b == 0 { return 0; }"),
        "original-side selectedText should be extracted from overridden base c1:\n{note2}"
    );
}

#[test]
fn test_git_chat_commit_prompt_and_review_rubric_config_and_cli_overrides() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    let repo = init_repo();
    let r = repo.path();

    fs::write(r.join("app.rs"), "fn main() { println!(\"v1\"); }\n").unwrap();
    git(r, &["add", "app.rs"]);
    git(r, &["commit", "-m", "init"]);

    // Configure multi-line commit prompt and review rubric in local git config
    git(
        r,
        &[
            "config",
            "--local",
            "untangle.commitPrompt",
            "Always prefix subject with [TEAM].\nInclude a Risk section in the body.",
        ],
    );
    git(
        r,
        &[
            "config",
            "--local",
            "review.rubric",
            "1. Check panic safety.\n2. Check integer overflow.",
        ],
    );

    // Stage a change for commit tests
    fs::write(r.join("app.rs"), "fn main() { println!(\"v2\"); }\n").unwrap();
    git(r, &["add", "app.rs"]);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        // 4 requests:
        // 0: commit --dry-run (uses git config untangle.commitPrompt)
        // 1: commit --commit-prompt "..." (CLI override replaces git config)
        // 2: review (uses git config review.rubric)
        // 3: review --rubric "..." (CLI override replaces git config)
        for round in 0..4 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .ok();
            let mut req_bytes = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        req_bytes.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&req_bytes);
                        if let Some(hdr_end) = text.find("\r\n\r\n") {
                            let cl = text[..hdr_end]
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if req_bytes.len() >= hdr_end + 4 + cl {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let req_str = String::from_utf8_lossy(&req_bytes);

            let envelope = match round {
                0 => {
                    assert!(
                        req_str.contains("Always prefix subject with [TEAM].")
                            && req_str.contains("Include a Risk section in the body."),
                        "git config untangle.commitPrompt must reach commit LLM prompt:\n{req_str}"
                    );
                    serde_json::json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "tu_c0",
                            "name": "commit",
                            "input": { "subject": "[TEAM] bump app to v2", "body": "Risk: low" }
                        }],
                        "stop_reason": "tool_use"
                    })
                }
                1 => {
                    assert!(
                        req_str.contains("CLI_COMMIT_STYLE_OVERRIDE"),
                        "CLI --commit-prompt must reach commit LLM prompt:\n{req_str}"
                    );
                    assert!(
                        !req_str.contains("Always prefix subject with [TEAM]."),
                        "CLI --commit-prompt must override git config:\n{req_str}"
                    );
                    serde_json::json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "tu_c1",
                            "name": "commit",
                            "input": { "subject": "chore: v2 override", "body": "" }
                        }],
                        "stop_reason": "tool_use"
                    })
                }
                2 => {
                    assert!(
                        req_str.contains("1. Check panic safety.")
                            && req_str.contains("2. Check integer overflow."),
                        "git config review.rubric must reach review LLM prompt:\n{req_str}"
                    );
                    serde_json::json!({
                        "content": [{
                            "type": "text",
                            "text": "Checked panic safety and integer overflow: LGTM."
                        }],
                        "stop_reason": "end_turn"
                    })
                }
                _ => {
                    assert!(
                        req_str.contains("CLI_RUBRIC_SECURITY_ONLY"),
                        "CLI --rubric must reach review LLM prompt:\n{req_str}"
                    );
                    assert!(
                        !req_str.contains("1. Check panic safety."),
                        "CLI --rubric must override git config:\n{req_str}"
                    );
                    serde_json::json!({
                        "content": [{
                            "type": "text",
                            "text": "Security-only rubric review complete."
                        }],
                        "stop_reason": "end_turn"
                    })
                }
            }
            .to_string();

            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                envelope.len(),
                envelope
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    // 1. Commit dry-run picks up git config untangle.commitPrompt
    let out0 = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr}"))
        .args([
            "--model",
            "anthropic::claude-sonnet-4-5",
            "commit",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out0.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out0.stderr)
    );
    assert!(String::from_utf8_lossy(&out0.stdout).contains("[TEAM] bump app to v2"));

    // 2. Commit with subcommand `--commit-prompt` overrides git config and commits cleanly
    let out1 = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr}"))
        .args([
            "--model",
            "anthropic::claude-sonnet-4-5",
            "commit",
            "--commit-prompt",
            "CLI_COMMIT_STYLE_OVERRIDE",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out1.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert_eq!(git(r, &["log", "-1", "--format=%s"]), "chore: v2 override");

    // 3. Review picks up git config review.rubric
    let out2 = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr}"))
        .args(["--model", "anthropic::claude-sonnet-4-5", "review"])
        .output()
        .unwrap();
    assert_eq!(
        out2.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(String::from_utf8_lossy(&out2.stdout).contains("Checked panic safety"));

    // 4. Review with `--rubric` overrides git config review.rubric
    let out3 = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr}"))
        .args([
            "--model",
            "anthropic::claude-sonnet-4-5",
            "review",
            "--rubric",
            "CLI_RUBRIC_SECURITY_ONLY",
        ])
        .output()
        .unwrap();
    let _ = server.join();
    assert_eq!(
        out3.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out3.stderr)
    );
    assert!(String::from_utf8_lossy(&out3.stdout).contains("Security-only rubric review complete."));
}

#[test]
fn test_git_chat_review_full_tree_mode() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    let repo = init_repo();
    let r = repo.path();

    // Commit 1 adds legacy.rs with an unwrap()
    fs::write(
        r.join("legacy.rs"),
        "pub fn parse_id(s: &str) -> u32 {\n    s.parse::<u32>().unwrap()\n}\n",
    )
    .unwrap();
    git(r, &["add", "legacy.rs"]);
    git(r, &["commit", "-m", "feat: add legacy parser"]);

    // Commit 2 (HEAD) only touches recent.rs (legacy.rs is unchanged in HEAD vs HEAD^1)
    fs::write(r.join("recent.rs"), "pub fn ok() -> bool { true }\n").unwrap();
    git(r, &["add", "recent.rs"]);
    git(r, &["commit", "-m", "feat: add recent helper"]);
    let head_oid = git(r, &["rev-parse", "HEAD"]);

    // 1. `--full` cannot be combined with `--base`
    let bad = Command::new(bin_git_chat())
        .current_dir(r)
        .args(["review", "--full", "--base", "HEAD~1"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("cannot be combined with `--base`"));

    // 2. Full-codebase review inspects unchanged legacy.rs via git_grep_files + git_list_files + git_show_file
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        for round in 0..3 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .ok();
            let mut req_bytes = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        req_bytes.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&req_bytes);
                        if let Some(hdr_end) = text.find("\r\n\r\n") {
                            let cl = text[..hdr_end]
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if req_bytes.len() >= hdr_end + 4 + cl {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let req_str = String::from_utf8_lossy(&req_bytes);
            assert!(
                req_str.contains("\"name\":\"git_list_files\"")
                    && req_str.contains("\"name\":\"git_grep_files\"")
                    && req_str.contains("\"name\":\"git_show_file\"")
                    && req_str.contains("\"name\":\"review_add_comment\""),
                "full-tree review must expose tree inspection and comment tools:\n{req_str}"
            );
            assert!(
                !req_str.contains("\"name\":\"git_diff_patch\""),
                "full-tree review should not expose diff-only tools"
            );

            let envelope = match round {
                0 => {
                    assert!(
                        req_str.contains("legacy.rs") && req_str.contains("recent.rs"),
                        "initial prompt must list all files in commit tree"
                    );
                    assert!(
                        !req_str.contains("s.parse::<u32>().unwrap()"),
                        "initial prompt must NOT include file contents"
                    );
                    serde_json::json!({
                        "content": [
                            {
                                "type": "tool_use",
                                "id": "tu_grep",
                                "name": "git_grep_files",
                                "input": { "query": "unwrap()" }
                            },
                            {
                                "type": "tool_use",
                                "id": "tu_list",
                                "name": "git_list_files",
                                "input": { "pattern": "legacy" }
                            },
                            {
                                "type": "tool_use",
                                "id": "tu_show",
                                "name": "git_show_file",
                                "input": { "path": "legacy.rs" }
                            }
                        ],
                        "stop_reason": "tool_use"
                    })
                }
                1 => {
                    assert!(
                        req_str.contains("legacy.rs:2:") && req_str.contains("s.parse::<u32>().unwrap()"),
                        "tool results must contain grep match and legacy.rs contents:\n{req_str}"
                    );
                    serde_json::json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "tu_comment",
                            "name": "review_add_comment",
                            "input": {
                                "path": "legacy.rs",
                                "start_line": 2,
                                "end_line": 2,
                                "side": "modified",
                                "body": "Avoid unwrap() on untrusted input; return Result."
                            }
                        }],
                        "stop_reason": "tool_use"
                    })
                }
                _ => serde_json::json!({
                    "content": [{
                        "type": "text",
                        "text": "Full-codebase review complete: flagged 1 unwrap() panic risk in legacy.rs."
                    }],
                    "stop_reason": "end_turn"
                }),
            }
            .to_string();

            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                envelope.len(),
                envelope
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let out = Command::new(bin_git_chat())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", format!("http://{addr}"))
        .args([
            "--model",
            "anthropic::claude-sonnet-4-5",
            "review",
            "--full",
            "--session",
            "full-audit",
        ])
        .output()
        .unwrap();
    let _ = server.join();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("flagged 1 unwrap() panic risk in legacy.rs")
    );

    let note = git(
        r,
        &[
            "notes",
            "--ref=refs/notes/review/full-audit.json",
            "show",
            &head_oid,
        ],
    );
    assert!(note.contains("Avoid unwrap() on untrusted input; return Result."));
    assert!(note.contains("s.parse::<u32>().unwrap()"));
}

#[test]
fn test_git_mcp_serve_bundle_readonly_tools_and_config() {
    use std::collections::HashSet;
    use std::io::{BufRead, BufReader, Write};
    use std::path::Path;
    use std::process::Stdio;

    let repo = init_repo();
    let r = repo.path();

    fs::write(
        r.join("hello.rs"),
        "pub fn hi() -> &'static str { \"hi\" }\n",
    )
    .unwrap();
    git(r, &["add", "hello.rs"]);
    git(r, &["commit", "-m", "feat: add hello"]);
    git(r, &["config", "--local", "review.rubric", "Check safety."]);
    git(
        r,
        &[
            "config",
            "--local",
            "untangle.commitPrompt",
            "Use concise subjects.",
        ],
    );

    let bin_git_mcp = env!("CARGO_BIN_EXE_git-mcp");
    let bin_dir = Path::new(bin_git_mcp).parent().unwrap();
    let orig_path = std::env::var_os("PATH").unwrap_or_default();
    let test_path = std::env::join_paths(
        std::iter::once(bin_dir.to_path_buf()).chain(std::env::split_paths(&orig_path)),
    )
    .expect("join PATH");

    // 1. `git mcp tools --json`
    let tools_out = Command::new("git")
        .current_dir(r)
        .env("PATH", &test_path)
        .args(["mcp", "tools", "--json"])
        .output()
        .unwrap();
    assert!(
        tools_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&tools_out.stderr)
    );
    let tools_json: serde_json::Value = serde_json::from_slice(&tools_out.stdout).unwrap();
    let tool_arr = tools_json.as_array().unwrap();
    let mut seen = HashSet::new();
    for item in tool_arr {
        let name = item["name"].as_str().unwrap();
        assert!(seen.insert(name.to_owned()), "duplicate tool name `{name}`");
    }
    for expected in [
        "git_log",
        "git_diff_patch",
        "review_list_comments",
        "review_get_rubric",
        "commit_get_prompt",
        "commit",
        "git_list_conflicts",
        "git_run",
    ] {
        assert!(
            seen.contains(expected),
            "missing expected tool `{expected}`"
        );
    }

    // 2. `git mcp config --toolset review,log --read-only`
    let cfg_out = Command::new("git")
        .current_dir(r)
        .env("PATH", &test_path)
        .args(["mcp", "config", "--toolset", "review,log", "--read-only"])
        .output()
        .unwrap();
    assert!(cfg_out.status.success());
    let cfg_json: serde_json::Value = serde_json::from_slice(&cfg_out.stdout).unwrap();
    assert_eq!(cfg_json["mcpServers"]["git-mcp"]["command"], "git");
    let cfg_args: Vec<&str> = cfg_json["mcpServers"]["git-mcp"]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        cfg_args,
        vec!["mcp", "serve", "--toolset", "review,log", "--read-only"]
    );

    // 3. `git mcp serve` full bundle over stdio JSON-RPC
    let mut child = Command::new("git")
        .current_dir(r)
        .env("PATH", &test_path)
        .args(["mcp", "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn `git mcp serve`");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let mut send_recv = |req: serde_json::Value| -> serde_json::Value {
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(line.trim()).unwrap()
    };

    let init = send_recv(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {}
    }));
    assert_eq!(init["result"]["serverInfo"]["name"], "git-mcp");

    let log_res = send_recv(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": { "name": "git_log", "arguments": { "limit": 5 } }
    }));
    assert_eq!(log_res["result"]["isError"], false);
    assert!(log_res["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("feat: add hello"));

    let rubric_res = send_recv(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": { "name": "review_get_rubric", "arguments": {} }
    }));
    assert_eq!(rubric_res["result"]["isError"], false);
    assert!(rubric_res["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Check safety."));

    let prompt_res = send_recv(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": { "name": "commit_get_prompt", "arguments": {} }
    }));
    assert_eq!(prompt_res["result"]["isError"], false);
    assert!(prompt_res["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Use concise subjects."));

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());

    // 4. `git mcp serve --toolset review,diff --read-only` blocks mutating tools
    let mut ro_child = Command::new("git")
        .current_dir(r)
        .env("PATH", &test_path)
        .args(["mcp", "serve", "--toolset", "review,diff", "--read-only"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn read-only `git mcp serve`");

    let mut ro_in = ro_child.stdin.take().unwrap();
    let mut ro_out = BufReader::new(ro_child.stdout.take().unwrap());

    let mut ro_rpc = |req: serde_json::Value| -> serde_json::Value {
        writeln!(ro_in, "{req}").unwrap();
        ro_in.flush().unwrap();
        let mut line = String::new();
        ro_out.read_line(&mut line).unwrap();
        serde_json::from_str(line.trim()).unwrap()
    };

    let ro_list = ro_rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": {}
    }));
    let ro_names: Vec<&str> = ro_list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(ro_names.contains(&"review_list_comments"));
    assert!(ro_names.contains(&"git_diff_patch"));
    assert!(!ro_names.contains(&"review_add_comment"));
    assert!(!ro_names.contains(&"git_run"));

    let blocked = ro_rpc(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "review_add_comment",
            "arguments": { "session": "s", "path": "hello.rs", "start_line": 1, "body": "nope" }
        }
    }));
    assert_eq!(blocked["result"]["isError"], true);
    assert!(blocked["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("--read-only"));

    drop(ro_in);
    assert!(ro_child.wait().unwrap().success());
}
