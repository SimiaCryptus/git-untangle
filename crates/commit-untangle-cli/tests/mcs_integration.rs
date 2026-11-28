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
    git(root, &["commit", "-q", "-m", "rename LegacyType to ModernType"]);
    let tip = git(root, &["rev-parse", "HEAD"]);

    // Record a deterministic cassette for `--replay-llm`
    let cassette_dir = TempDir::new("git-mcs-e2e-cassette").unwrap();
    let cassette_path = cassette_dir.path().join("cassette.jsonl");
    {
        let (backend, _) = GitCliBackend::discover(root).unwrap();
        let mock = MockModel::with_responses(vec![
            json!({
                "mode": "replace",
                "script": "find src -name '*.rs' -exec sed -i 's/LegacyType/ModernType/g' {} +",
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
    assert!(report["final_total_cost"].as_u64().unwrap() < report["baseline_cost"].as_u64().unwrap());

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
