use std::fs;
use std::path::Path;
use std::process::Command;

use commit_untangle_git::tempdir::TempDir;
use serde_json::Value;

const GIT_UNTANGLE_BIN: &str = env!("CARGO_BIN_EXE_git-untangle");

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

fn run_untangle(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(GIT_UNTANGLE_BIN)
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git-untangle invocation")
}

#[test]
fn single_commit_installs_git_replace_ref_and_is_idempotent() {
    let dir = TempDir::new("git-untangle-replace-single").unwrap();
    let r = dir.path();

    git(r, &["init", "-q"]);
    git(r, &["config", "user.name", "Test User"]);
    git(r, &["config", "user.email", "test@example.com"]);

    fs::write(r.join("a.txt"), "base a\n").unwrap();
    fs::write(r.join("b.txt"), "base b\n").unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-q", "-m", "base"]);
    let base = git(r, &["rev-parse", "HEAD"]);

    fs::write(r.join("a.txt"), "updated a\n").unwrap();
    fs::write(r.join("b.txt"), "updated b\n").unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-q", "-m", "tangled a and b"]);
    let tip = git(r, &["rev-parse", "HEAD"]);
    let orig_tip_tree = git(
        r,
        &[
            "--no-replace-objects",
            "rev-parse",
            &format!("{tip}^{{tree}}"),
        ],
    );

    // 1. Dry run (even with --replace) must NOT install a replace ref
    let dry = run_untangle(r, &["HEAD", "--no-llm", "--replace", "--dry-run", "--json"]);
    assert!(dry.status.success());
    let refs_after_dry = git(r, &["replace", "-l"]);
    assert!(
        refs_after_dry.is_empty(),
        "dry-run must not create replace refs"
    );

    // 2. Default run (without --replace) must NOT install a replace ref
    let default_run = run_untangle(
        r,
        &[
            "HEAD",
            "--no-llm",
            "--branch",
            "untangled/default-no-replace",
            "--json",
        ],
    );
    assert!(default_run.status.success());
    let default_art: Value = serde_json::from_slice(&default_run.stdout).unwrap();
    assert!(default_art["series"]["replace_ref"].is_null());
    let refs_after_default = git(r, &["replace", "-l"]);
    assert!(
        refs_after_default.is_empty(),
        "default run without --replace must not create replace refs"
    );

    // 3. Explicit --replace installs refs/replace/<tip> -> <exploded head>
    let out = run_untangle(
        r,
        &[
            "HEAD",
            "--no-llm",
            "--replace",
            "--branch",
            "untangled/with-replace",
            "--json",
        ],
    );
    assert!(
        out.status.success(),
        "untangle failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let art: Value = serde_json::from_slice(&out.stdout).unwrap();
    let expected_ref = format!("refs/replace/{tip}");
    assert_eq!(art["series"]["replace_ref"], expected_ref);

    let head_sha = art["series"]["head"].as_str().unwrap();
    let resolved_replace = git(r, &["rev-parse", &expected_ref]);
    assert_eq!(resolved_replace, head_sha);

    // Tree equivalence holds transparently through `git replace`
    let replaced_tree = git(r, &["rev-parse", &format!("{tip}^{{tree}}")]);
    assert_eq!(replaced_tree, orig_tip_tree);

    // `git log base..HEAD` (with replace enabled) transparently shows the exploded commits!
    let replaced_log = git(r, &["log", "--oneline", &format!("{base}..{tip}")]);
    assert!(
        replaced_log.lines().count() >= 2,
        "expected exploded commits via git replace, got:\n{replaced_log}"
    );

    // 4. Running untangle a second time on HEAD is idempotent because GitCliBackend uses --no-replace-objects
    let out2 = run_untangle(r, &["HEAD", "--no-llm", "--emit", "replace", "--json"]);
    assert!(
        out2.status.success(),
        "second untangle failed: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
    let art2: Value = serde_json::from_slice(&out2.stdout).unwrap();
    assert_eq!(art2["commit"], tip);
    assert_eq!(art2["parent"], base);
    assert_eq!(art2["series"]["replace_ref"], expected_ref);
}

#[test]
fn per_commit_explodes_each_commit_in_order_without_squashing_and_installs_replace_refs() {
    let dir = TempDir::new("git-untangle-per-commit").unwrap();
    let r = dir.path();

    git(r, &["init", "-q"]);
    git(r, &["config", "user.name", "Test User"]);
    git(r, &["config", "user.email", "test@example.com"]);

    fs::write(r.join("alpha.txt"), "alpha v0\n").unwrap();
    fs::write(r.join("beta.txt"), "beta v0\n").unwrap();
    fs::write(r.join("gamma.txt"), "gamma v0\n").unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-q", "-m", "base"]);
    let base = git(r, &["rev-parse", "HEAD"]);

    // Commit 1: touches alpha.txt and beta.txt (independent -> 2 operations)
    fs::write(r.join("alpha.txt"), "alpha v1\n").unwrap();
    fs::write(r.join("beta.txt"), "beta v1\n").unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-q", "-m", "commit 1: alpha and beta"]);
    let c1 = git(r, &["rev-parse", "HEAD"]);
    let c1_tree = git(r, &["rev-parse", &format!("{c1}^{{tree}}")]);

    // Commit 2: empty commit (tests reparenting continuity across empty commits)
    git(
        r,
        &[
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "commit 2: empty marker",
        ],
    );
    let c2 = git(r, &["rev-parse", "HEAD"]);
    let c2_tree = git(r, &["rev-parse", &format!("{c2}^{{tree}}")]);

    // Commit 3: updates alpha.txt again (v1 -> v2) and touches gamma.txt
    // If squashed, alpha.txt would jump directly v0 -> v2; with --per-commit, v1 must exist before v2!
    fs::write(r.join("alpha.txt"), "alpha v2\n").unwrap();
    fs::write(r.join("gamma.txt"), "gamma v1\n").unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-q", "-m", "commit 3: alpha v2 and gamma"]);
    let c3 = git(r, &["rev-parse", "HEAD"]);
    let c3_tree = git(r, &["rev-parse", &format!("{c3}^{{tree}}")]);

    let range = format!("{base}..{c3}");
    let out = run_untangle(
        r,
        &[
            &range,
            "--per-commit",
            "--replace",
            "--no-llm",
            "--branch",
            "untangled/per-commit",
            "--json",
        ],
    );
    assert!(
        out.status.success(),
        "per-commit untangle failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let summary: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(summary["mode"], "per-commit");
    assert_eq!(summary["exact_reconstruction"], true);
    assert_eq!(summary["branch"], "untangled/per-commit");
    assert_eq!(summary["commits"].as_array().unwrap().len(), 3);
    assert_eq!(summary["replace_refs"].as_array().unwrap().len(), 3);

    // Branch tree matches original C3 tree byte-for-byte
    let branch_tree = git(
        r,
        &[
            "--no-replace-objects",
            "rev-parse",
            "untangled/per-commit^{tree}",
        ],
    );
    assert_eq!(branch_tree, c3_tree);

    // Every commit C1, C2, C3 has a git replace ref whose tree matches its original tree
    for (cid, expected_tree) in [(&c1, &c1_tree), (&c2, &c2_tree), (&c3, &c3_tree)] {
        let rref = format!("refs/replace/{cid}");
        let replacement = git(r, &["--no-replace-objects", "rev-parse", &rref]);
        assert_ne!(
            &replacement, cid,
            "replace ref for {cid} should point to new commit"
        );
        let rep_tree = git(
            r,
            &[
                "--no-replace-objects",
                "rev-parse",
                &format!("{replacement}^{{tree}}"),
            ],
        );
        assert_eq!(&rep_tree, expected_tree);
    }

    // Verify no squashing occurred: walking `base..untangled/per-commit` must visit a commit
    // where `alpha.txt` has intermediate state `alpha v1\n` before reaching `alpha v2\n`!
    let commits_in_branch = git(
        r,
        &[
            "--no-replace-objects",
            "rev-list",
            "--reverse",
            &format!("{base}..untangled/per-commit"),
        ],
    );
    let mut saw_v1 = false;
    let mut saw_v2_after_v1 = false;
    for sha in commits_in_branch.lines() {
        let content = git(
            r,
            &["--no-replace-objects", "show", &format!("{sha}:alpha.txt")],
        );
        if content == "alpha v1" {
            saw_v1 = true;
        } else if content == "alpha v2" && saw_v1 {
            saw_v2_after_v1 = true;
        }
    }
    assert!(
        saw_v1,
        "per-commit must preserve intermediate commit 1 state (alpha v1)"
    );
    assert!(
        saw_v2_after_v1,
        "per-commit must apply commit 3 (alpha v2) strictly after commit 1 (alpha v1)"
    );

    // Verify `git log base..HEAD` WITH replace objects enabled transparently matches the branch history!
    // (Note: `git rev-list` prints the original tip OID `c3` while reading its tree & parents from the replace ref.)
    let log_via_replace = git(r, &["log", "--format=%T %s", &format!("{base}..HEAD")]);
    let log_via_branch = git(
        r,
        &[
            "--no-replace-objects",
            "log",
            "--format=%T %s",
            &format!("{base}..untangled/per-commit"),
        ],
    );
    assert_eq!(log_via_replace, log_via_branch);
}
