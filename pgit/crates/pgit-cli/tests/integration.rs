use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn pgit_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pgit"))
}

fn run_git(cwd: &Path, args: &[&str]) -> Output {
    let out = Command::new("git")
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .args(args)
        .output()
        .expect("failed to spawn git");
    if !out.status.success() {
        panic!(
            "git {:?} failed in {}:\nstdout: {}\nstderr: {}",
            args,
            cwd.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    out
}

fn run_pgit(cwd: &Path, pgit_home: &Path, envs: &[(&str, &str)], args: &[&str]) -> Output {
    let mut cmd = Command::new(pgit_bin());
    cmd.current_dir(cwd)
        .env("PGIT_HOME", pgit_home)
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("failed to spawn pgit")
}

fn assert_pgit_ok(cwd: &Path, pgit_home: &Path, envs: &[(&str, &str)], args: &[&str]) -> Output {
    let out = run_pgit(cwd, pgit_home, envs, args);
    if !out.status.success() {
        panic!(
            "pgit {:?} failed in {}:\nstdout: {}\nstderr: {}",
            args,
            cwd.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    out
}

/// Create a bare remote repo seeded with one commit containing `file_name` -> `content`,
/// and run `git gc` so packfiles exist for hardlink verification.
fn create_bare_remote(root: &Path, name: &str, file_name: &str, content: &str) -> PathBuf {
    let bare = root.join(format!("{name}.git"));
    let seed = root.join(format!("_seed_{name}"));
    std::fs::create_dir_all(&bare).unwrap();
    std::fs::create_dir_all(&seed).unwrap();

    run_git(&bare, &["init", "--bare", "-b", "main"]);
    run_git(&seed, &["init", "-b", "main"]);
    std::fs::write(seed.join(file_name), content).unwrap();
    run_git(&seed, &["add", "."]);
    run_git(&seed, &["commit", "-m", &format!("init {name}")]);
    run_git(&seed, &["remote", "add", "origin", bare.to_str().unwrap()]);
    run_git(&seed, &["push", "-u", "origin", "main"]);
    run_git(&bare, &["gc"]);
    std::fs::remove_dir_all(&seed).unwrap();
    bare
}

fn find_object_files(objects_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(objects_dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "pack" {
            if let Ok(prd) = std::fs::read_dir(&p) {
                for pe in prd.flatten() {
                    let pp = pe.path();
                    if pp.extension().and_then(|e| e.to_str()) == Some("pack") {
                        out.push(pp);
                    }
                }
            }
        } else if name.len() == 2 && name.chars().all(|c| c.is_ascii_hexdigit()) && p.is_dir() {
            if let Ok(lrd) = std::fs::read_dir(&p) {
                for le in lrd.flatten() {
                    if le.path().is_file() {
                        out.push(le.path());
                    }
                }
            }
        }
    }
    out.sort();
    out
}

#[test]
fn clone_hardlinks_objects_and_survives_cache_deletion() {
    let tmp = TempDir::new().unwrap();
    let remotes = tmp.path().join("remotes");
    let pgit_home = tmp.path().join("pgit_home");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&remotes).unwrap();
    std::fs::create_dir_all(&work).unwrap();

    let remote_a = create_bare_remote(&remotes, "repo-a", "hello.txt", "hello world\n");

    // 1. Cold clone into ws1
    assert_pgit_ok(
        &work,
        &pgit_home,
        &[],
        &["clone", remote_a.to_str().unwrap(), "ws1"],
    );
    let ws1 = work.join("ws1");
    assert_eq!(
        std::fs::read_to_string(ws1.join("hello.txt")).unwrap(),
        "hello world\n"
    );

    // Verify `origin` points to the real remote, NOT ~/.pgit
    let origin = String::from_utf8_lossy(&run_git(&ws1, &["remote", "get-url", "origin"]).stdout)
        .trim()
        .to_string();
    assert_eq!(
        origin,
        std::fs::canonicalize(&remote_a).unwrap().to_str().unwrap()
    );

    // 2. Second clone with PGIT_OFFLINE=1 succeeds with ZERO network/remote access
    assert_pgit_ok(
        &work,
        &pgit_home,
        &[("PGIT_OFFLINE", "1")],
        &["clone", remote_a.to_str().unwrap(), "ws2"],
    );
    let ws2 = work.join("ws2");
    assert_eq!(
        std::fs::read_to_string(ws2.join("hello.txt")).unwrap(),
        "hello world\n"
    );

    // 3. Verify POSIX hardlinks between bare cache object files and ws1/ws2 object files
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let cache_path_out = assert_pgit_ok(
            &work,
            &pgit_home,
            &[],
            &["cache", "path", remote_a.to_str().unwrap()],
        );
        let cache_path = PathBuf::from(String::from_utf8_lossy(&cache_path_out.stdout).trim());
        let cache_objs = find_object_files(&cache_path.join("objects"));
        let ws1_objs = find_object_files(&ws1.join(".git/objects"));
        let ws2_objs = find_object_files(&ws2.join(".git/objects"));
        assert!(
            !cache_objs.is_empty(),
            "expected object files in bare cache"
        );
        assert!(!ws1_objs.is_empty(), "expected object files in ws1");
        assert!(!ws2_objs.is_empty(), "expected object files in ws2");

        let cache_inodes: std::collections::HashSet<u64> = cache_objs
            .iter()
            .map(|p| std::fs::metadata(p).unwrap().ino())
            .collect();
        let ws1_shared = ws1_objs
            .iter()
            .any(|p| cache_inodes.contains(&std::fs::metadata(p).unwrap().ino()));
        let ws2_shared = ws2_objs
            .iter()
            .any(|p| cache_inodes.contains(&std::fs::metadata(p).unwrap().ino()));
        assert!(ws1_shared, "ws1 objects should be hardlinked to cache");
        assert!(ws2_shared, "ws2 objects should be hardlinked to cache");
    }

    // 4. Disposable cache invariant: delete PGIT_HOME completely and verify ws1 & ws2 are intact
    std::fs::remove_dir_all(&pgit_home).unwrap();
    run_git(&ws1, &["fsck", "--full"]);
    run_git(&ws2, &["fsck", "--full"]);
    run_git(&ws1, &["fetch", "origin"]);
    run_git(&ws2, &["status"]);
}

#[test]
fn recursive_diamond_submodules_and_relative_urls() {
    let tmp = TempDir::new().unwrap();
    let remotes = tmp.path().join("remotes");
    let pgit_home = tmp.path().join("pgit_home");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&remotes).unwrap();
    std::fs::create_dir_all(&work).unwrap();

    // Diamond graph: A -> B, C; B -> D; C -> D (using relative URLs `../d.git` etc.)
    let _remote_d = create_bare_remote(&remotes, "d", "d.txt", "leaf D\n");
    let remote_b = create_bare_remote(&remotes, "b", "b.txt", "lib B\n");
    let remote_c = create_bare_remote(&remotes, "c", "c.txt", "lib C\n");
    let remote_a = create_bare_remote(&remotes, "a", "a.txt", "root A\n");

    // Wire B -> ../d.git and C -> ../d.git
    for (name, remote) in [("b", &remote_b), ("c", &remote_c)] {
        let tmp_clone = work.join(format!("_setup_{name}"));
        run_git(
            &work,
            &[
                "clone",
                remote.to_str().unwrap(),
                tmp_clone.to_str().unwrap(),
            ],
        );
        run_git(
            &tmp_clone,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "../d.git",
                "deps/d",
            ],
        );
        run_git(&tmp_clone, &["commit", "-m", "add d"]);
        run_git(&tmp_clone, &["push", "origin", "main"]);
    }

    // Wire A -> ../b.git and ../c.git
    {
        let tmp_a = work.join("_setup_a");
        run_git(
            &work,
            &["clone", remote_a.to_str().unwrap(), tmp_a.to_str().unwrap()],
        );
        run_git(
            &tmp_a,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "../b.git",
                "libs/b",
            ],
        );
        run_git(
            &tmp_a,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "../c.git",
                "libs/c",
            ],
        );
        run_git(&tmp_a, &["commit", "-m", "add b and c"]);
        run_git(&tmp_a, &["push", "origin", "main"]);
    }

    // Clone A recursively with pgit
    assert_pgit_ok(
        &work,
        &pgit_home,
        &[],
        &[
            "clone",
            "--recurse-submodules",
            "-j",
            "2",
            remote_a.to_str().unwrap(),
            "ws1",
        ],
    );

    let ws1 = work.join("ws1");
    assert_eq!(
        std::fs::read_to_string(ws1.join("libs/b/deps/d/d.txt")).unwrap(),
        "leaf D\n"
    );
    assert_eq!(
        std::fs::read_to_string(ws1.join("libs/c/deps/d/d.txt")).unwrap(),
        "leaf D\n"
    );

    // Standard `.git/modules/` absorbed layout must work with plain `git`
    assert!(ws1.join(".git/modules/libs/b").is_dir());
    assert!(ws1.join("libs/b/.git").is_file());
    run_git(&ws1, &["submodule", "status", "--recursive"]);

    // Verify D was cached only once (total 4 repos: a, b, c, d)
    let list_out = assert_pgit_ok(&work, &pgit_home, &[], &["cache", "list", "--json"]);
    let entries: serde_json::Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(entries.as_array().unwrap().len(), 4);

    // Second recursive clone in PGIT_OFFLINE=1 mode succeeds 100% locally!
    assert_pgit_ok(
        &work,
        &pgit_home,
        &[("PGIT_OFFLINE", "1")],
        &[
            "clone",
            "--recurse-submodules",
            remote_a.to_str().unwrap(),
            "ws2",
        ],
    );
    assert_eq!(
        std::fs::read_to_string(work.join("ws2/libs/b/deps/d/d.txt")).unwrap(),
        "leaf D\n"
    );
}

#[test]
fn branch_local_submodule_topology_and_dirty_policies() {
    let tmp = TempDir::new().unwrap();
    let remotes = tmp.path().join("remotes");
    let pgit_home = tmp.path().join("pgit_home");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&remotes).unwrap();
    std::fs::create_dir_all(&work).unwrap();

    let _remote_b = create_bare_remote(&remotes, "b", "b.txt", "branch main sub B\n");
    let _remote_c = create_bare_remote(&remotes, "c", "c.txt", "branch feat sub C\n");
    let remote_a = create_bare_remote(&remotes, "a", "a.txt", "root\n");

    // Setup: `main` has `libs/b`; `feature` removes `libs/b` and adds `libs/c`
    {
        let setup = work.join("_setup_a");
        run_git(
            &work,
            &["clone", remote_a.to_str().unwrap(), setup.to_str().unwrap()],
        );
        run_git(
            &setup,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "../b.git",
                "libs/b",
            ],
        );
        run_git(&setup, &["commit", "-m", "main with b"]);
        run_git(&setup, &["push", "origin", "main"]);

        run_git(&setup, &["checkout", "-b", "feature"]);
        run_git(&setup, &["rm", "-f", "libs/b"]);
        run_git(
            &setup,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "../c.git",
                "libs/c",
            ],
        );
        run_git(&setup, &["add", ".gitmodules"]);
        run_git(&setup, &["commit", "-m", "feature with c"]);
        run_git(&setup, &["push", "origin", "feature"]);
    }

    // Clone `main` with pgit
    assert_pgit_ok(
        &work,
        &pgit_home,
        &[],
        &[
            "clone",
            "--recurse-submodules",
            remote_a.to_str().unwrap(),
            "ws",
        ],
    );
    let ws = work.join("ws");
    assert!(ws.join("libs/b/b.txt").is_file());
    assert!(!ws.join("libs/c").exists());

    // 1. Clean switch `main` -> `feature` (auto-reconciles by default!)
    assert_pgit_ok(&ws, &pgit_home, &[], &["switch", "feature"]);
    assert!(
        !ws.join("libs/b").exists(),
        "clean disappearing libs/b should be removed"
    );
    assert!(
        ws.join("libs/c/c.txt").is_file(),
        "appearing libs/c should be materialized"
    );

    // 2. Switch back `feature` -> `main` under PGIT_OFFLINE=1 (zero network!)
    assert_pgit_ok(
        &ws,
        &pgit_home,
        &[("PGIT_OFFLINE", "1")],
        &["switch", "main"],
    );
    assert!(
        ws.join("libs/b/b.txt").is_file(),
        "libs/b should rematerialize from cache/modules"
    );
    assert!(!ws.join("libs/c").exists());

    // 3. Dirty disappearing submodule + default `abort` policy -> MUST block!
    std::fs::write(ws.join("libs/b/b.txt"), "uncommitted user edit\n").unwrap();
    let aborted = run_pgit(&ws, &pgit_home, &[], &["switch", "feature"]);
    assert!(
        !aborted.status.success(),
        "switch should abort on dirty disappearing submodule"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("libs/b/b.txt")).unwrap(),
        "uncommitted user edit\n"
    );

    // 4. `leave` policy -> switches and preserves dirty directory
    assert_pgit_ok(
        &ws,
        &pgit_home,
        &[("PGIT_DIRTY_SUBMODULE_POLICY", "leave")],
        &["switch", "feature"],
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("libs/b/b.txt")).unwrap(),
        "uncommitted user edit\n"
    );
    assert!(ws.join("libs/c/c.txt").is_file());

    // Clean up left directory and test `park` policy on `libs/c`
    std::fs::remove_dir_all(ws.join("libs/b")).unwrap();
    std::fs::write(ws.join("libs/c/wip.txt"), "park me\n").unwrap();
    assert_pgit_ok(
        &ws,
        &pgit_home,
        &[
            ("PGIT_DIRTY_SUBMODULE_POLICY", "park"),
            ("PGIT_OFFLINE", "1"),
        ],
        &["switch", "main"],
    );
    assert!(!ws.join("libs/c").exists());
    assert!(
        pgit_home.join("parked").is_dir(),
        "parked directory should exist"
    );
}

#[test]
fn historical_cycle_expands_cleanly_from_single_cache() {
    let tmp = TempDir::new().unwrap();
    let remotes = tmp.path().join("remotes");
    let pgit_home = tmp.path().join("pgit_home");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&remotes).unwrap();
    std::fs::create_dir_all(&work).unwrap();

    // A@a0 (leaf), B@b1 -> A@a0, A@a1 -> B@b1
    let remote_a = create_bare_remote(&remotes, "a", "a.txt", "A v0\n");
    let remote_b = create_bare_remote(&remotes, "b", "b.txt", "B v0\n");

    {
        let setup_b = work.join("_setup_b");
        run_git(
            &work,
            &[
                "clone",
                remote_b.to_str().unwrap(),
                setup_b.to_str().unwrap(),
            ],
        );
        run_git(
            &setup_b,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "../a.git",
                "nested/a",
            ],
        );
        run_git(&setup_b, &["commit", "-m", "B points to A@a0"]);
        run_git(&setup_b, &["push", "origin", "main"]);
    }

    {
        let setup_a = work.join("_setup_a");
        run_git(
            &work,
            &[
                "clone",
                remote_a.to_str().unwrap(),
                setup_a.to_str().unwrap(),
            ],
        );
        std::fs::write(setup_a.join("a.txt"), "A v1\n").unwrap();
        run_git(
            &setup_a,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "../b.git",
                "libs/b",
            ],
        );
        run_git(&setup_a, &["add", "a.txt"]);
        run_git(&setup_a, &["commit", "-m", "A@a1 points to B@b1"]);
        run_git(&setup_a, &["push", "origin", "main"]);
    }

    assert_pgit_ok(
        &work,
        &pgit_home,
        &[],
        &[
            "clone",
            "--recurse-submodules",
            remote_a.to_str().unwrap(),
            "ws",
        ],
    );

    let ws = work.join("ws");
    assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "A v1\n");
    assert_eq!(
        std::fs::read_to_string(ws.join("libs/b/nested/a/a.txt")).unwrap(),
        "A v0\n"
    );
}

#[test]
fn concurrent_cold_clones_do_not_race_or_corrupt_cache() {
    let tmp = TempDir::new().unwrap();
    let remotes = tmp.path().join("remotes");
    let pgit_home = tmp.path().join("pgit_home");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&remotes).unwrap();
    std::fs::create_dir_all(&work).unwrap();

    let remote_a = create_bare_remote(&remotes, "concurrent", "file.txt", "shared data\n");

    let n = 12usize;
    std::thread::scope(|s| {
        for i in 0..n {
            let work = work.clone();
            let pgit_home = pgit_home.clone();
            let remote_str = remote_a.to_str().unwrap().to_string();
            s.spawn(move || {
                let dest = format!("ws-{i}");
                assert_pgit_ok(&work, &pgit_home, &[], &["clone", &remote_str, &dest]);
                run_git(&work.join(&dest), &["fsck", "--full"]);
            });
        }
    });

    // Verify bare cache itself passes `git fsck --full` and `pgit doctor`
    let cache_path_out = assert_pgit_ok(
        &work,
        &pgit_home,
        &[],
        &["cache", "path", remote_a.to_str().unwrap()],
    );
    let cache_path = PathBuf::from(String::from_utf8_lossy(&cache_path_out.stdout).trim());
    run_git(&cache_path, &["fsck", "--full"]);
    assert_pgit_ok(&work, &pgit_home, &[], &["doctor"]);
}

#[test]
fn pull_fetch_submodule_add_and_cache_management() {
    let tmp = TempDir::new().unwrap();
    let remotes = tmp.path().join("remotes");
    let pgit_home = tmp.path().join("pgit_home");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&remotes).unwrap();
    std::fs::create_dir_all(&work).unwrap();

    let remote_a = create_bare_remote(&remotes, "app", "v.txt", "v1\n");
    let remote_lib = create_bare_remote(&remotes, "lib", "lib.txt", "lib v1\n");

    assert_pgit_ok(
        &work,
        &pgit_home,
        &[],
        &["clone", remote_a.to_str().unwrap(), "ws"],
    );
    let ws = work.join("ws");

    // Push a new commit to remote_a from another clone
    let pusher = work.join("_pusher");
    run_git(
        &work,
        &[
            "clone",
            remote_a.to_str().unwrap(),
            pusher.to_str().unwrap(),
        ],
    );
    std::fs::write(pusher.join("v.txt"), "v2\n").unwrap();
    run_git(&pusher, &["add", "v.txt"]);
    run_git(&pusher, &["commit", "-m", "bump to v2"]);
    run_git(&pusher, &["push", "origin", "main"]);

    // `pgit pull` updates cache and workspace
    assert_pgit_ok(&ws, &pgit_home, &[], &["pull"]);
    assert_eq!(std::fs::read_to_string(ws.join("v.txt")).unwrap(), "v2\n");

    // `pgit submodule add` caches and adds submodule
    assert_pgit_ok(
        &ws,
        &pgit_home,
        &[],
        &[
            "submodule",
            "add",
            remote_lib.to_str().unwrap(),
            "vendor/lib",
        ],
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("vendor/lib/lib.txt")).unwrap(),
        "lib v1\n"
    );

    // Transparent passthrough (`pgit status`)
    assert_pgit_ok(&ws, &pgit_home, &[], &["status", "--short"]);

    // Cache management commands
    assert_pgit_ok(&ws, &pgit_home, &[], &["cache", "status"]);
    assert_pgit_ok(&ws, &pgit_home, &[], &["cache", "gc", "--all"]);
    assert_pgit_ok(&ws, &pgit_home, &[], &["doctor", "--json"]);
    assert_pgit_ok(
        &ws,
        &pgit_home,
        &[],
        &["cache", "rm", remote_lib.to_str().unwrap()],
    );
}

#[test]
fn help_flags_exit_successfully() {
    let tmp = TempDir::new().unwrap();
    let pgit_home = tmp.path().join("pgit_home");

    let cache_help = assert_pgit_ok(tmp.path(), &pgit_home, &[], &["cache", "--help"]);
    assert!(String::from_utf8_lossy(&cache_help.stdout).contains("pgit cache"));

    let doctor_help = assert_pgit_ok(tmp.path(), &pgit_home, &[], &["doctor", "--help"]);
    assert!(String::from_utf8_lossy(&doctor_help.stdout).contains("pgit doctor"));

    let bad = run_pgit(tmp.path(), &pgit_home, &[], &["cache", "--not-a-flag"]);
    assert!(!bad.status.success());
}
