use std::path::{Path, PathBuf};
use std::process::Command;

use commit_untangle_cli::scope::{ScopeRepo, ScopeServer};
use commit_untangle_git::tempdir::TempDir;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_test_repo() -> (TempDir, PathBuf) {
    let tmp = TempDir::new("scope-test").expect("tempdir");
    let root = tmp.path().to_path_buf();
    git(&root, &["init", "-b", "main"]);
    git(&root, &["config", "user.name", "Test Author"]);
    git(&root, &["config", "user.email", "test@example.com"]);

    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("README.md"), "# Test Repo\n").unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    )
    .unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "Initial commit"]);

    (tmp, root)
}

#[test]
fn scope_repo_accelerated_git_rpc_workflow() {
    let (_tmp, root) = init_test_repo();
    let repo = ScopeRepo::new(root.clone(), 500)
        .with_tool_bin("git-untangle", env!("CARGO_BIN_EXE_git-untangle"))
        .with_tool_bin("git-mcs", env!("CARGO_BIN_EXE_git-mcs"));

    // 1. list & snapshot
    let workspaces = repo.list();
    assert_eq!(workspaces.len(), 1);
    assert_eq!(workspaces[0].backend, "server");
    assert_eq!(workspaces[0].id, "repo");

    let snap = repo.snapshot(None).expect("snapshot");
    assert_eq!(snap.branch, "main");
    assert_eq!(snap.commits.len(), 1);
    assert_eq!(snap.commits[0].message, "Initial commit");
    assert!(snap.files.contains(&"src/lib.rs".to_owned()));
    assert!(snap.status.is_empty());

    let first_oid = snap.head.clone();

    // 2. Attach an MCS note and verify snapshot picks up mcs metadata
    git(
        &root,
        &[
            "notes",
            "--ref=refs/notes/mcs",
            "add",
            "-f",
            "-m",
            "#!/bin/sh\n# mcs:ratio 0.25\n# mcs:baseline-cost 400\n# mcs:total-cost 100\n# mcs:metric bytes\n",
            &first_oid,
        ],
    );
    let snap_with_mcs = repo.snapshot(None).expect("snapshot with mcs");
    let mcs = snap_with_mcs.commits[0].mcs.as_ref().expect("mcs metadata");
    assert!((mcs.ratio - 0.25).abs() < 1e-6);
    assert!((mcs.compression_pct - 75.0).abs() < 1e-6);

    // 3. Branch, save, stage, commit, tag
    repo.branch("feature").expect("create branch");
    repo.checkout("feature").expect("checkout feature");
    let snap = repo
        .save(
            "src/lib.rs",
            "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\npub fn mul(a: i32, b: i32) -> i32 {\n    a * b\n}\n",
        )
        .expect("save");
    assert!(snap
        .status
        .iter()
        .any(|e| e.path == "src/lib.rs" && e.head == 1 && e.work == 2 && e.stage == 1));

    let snap = repo.stage("src/lib.rs").expect("stage");
    assert!(snap
        .status
        .iter()
        .any(|e| e.path == "src/lib.rs" && e.head == 1 && e.stage == 2));

    let snap = repo.commit("Add mul helper").expect("commit");
    assert_eq!(snap.branch, "feature");
    assert_eq!(snap.commits.len(), 2);
    let second_oid = snap.head.clone();
    repo.tag("v0.1.0").expect("tag");

    // 4. detail & fileAtCommit & safe_path rejection
    let detail = repo.detail(&second_oid, None).expect("detail");
    assert_eq!(detail.changed.len(), 1);
    assert_eq!(detail.changed[0].path, "src/lib.rs");
    assert!(!detail.changed[0].before.contains("pub fn mul"));
    assert!(detail.changed[0].after.contains("pub fn mul"));
    assert!(detail.refs.iter().any(|r| r == "tag: v0.1.0"));

    let (exists, content) = repo
        .file_at_commit("src/lib.rs", &first_oid)
        .expect("fileAtCommit");
    assert!(exists);
    assert!(!content.contains("pub fn mul"));

    assert!(repo.file("../escape", None).is_err());
    assert!(repo.file(".git/HEAD", None).is_err());

    // 5. Native blame (committed + unsaved working buffer)
    let blame_committed = repo
        .blame("src/lib.rs", Some(&second_oid), None)
        .expect("blame committed");
    assert_eq!(blame_committed.len(), 7);
    assert_eq!(blame_committed[0].oid, first_oid);
    assert_eq!(blame_committed[4].oid, second_oid);

    let blame_working = repo
        .blame(
            "src/lib.rs",
            Some(&second_oid),
            Some("pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n// unsaved line\n"),
        )
        .expect("blame working");
    assert_eq!(blame_working.len(), 4);
    assert_eq!(blame_working[3].uncommitted, Some(true));

    // 6. Path filtering & branch comparison
    let filtered = repo
        .filter_commits_by_path("README.md", None)
        .expect("filterCommitsByPath");
    assert_eq!(filtered, vec![first_oid.clone()]);

    let cmp = repo
        .compare_branches("main", "feature")
        .expect("compareBranches");
    assert_eq!(cmp.merge_base.as_deref(), Some(first_oid.as_str()));
    assert_eq!(cmp.ahead_oids, vec![second_oid.clone()]);
    assert!(cmp.behind_oids.is_empty());

    // 7. Code review session lifecycle (refs/notes/review/<session>.json)
    let reviews = repo
        .start_review_session("audit")
        .expect("startReviewSession");
    assert_eq!(reviews.sessions.len(), 1);
    assert_eq!(reviews.sessions[0].name, "audit");

    let reviews = repo
        .add_review_comment(&json!({
            "session": "audit",
            "commitOid": second_oid,
            "path": "src/lib.rs",
            "startLine": 5,
            "startColumn": 1,
            "endLine": 7,
            "endColumn": 2,
            "side": "modified",
            "body": "Check overflow behavior."
        }))
        .expect("addReviewComment");
    assert_eq!(reviews.comments.len(), 1);
    let comment_id = reviews.comments[0].id.clone();

    let reviews = repo
        .update_review_comment(&json!({
            "session": "audit",
            "commitOid": second_oid,
            "commentId": comment_id,
            "body": "Consider checked_mul."
        }))
        .expect("updateReviewComment");
    assert_eq!(reviews.comments[0].body, "Consider checked_mul.");
    assert!(reviews.comments[0].updated_at.is_some());

    let reviews = repo
        .delete_review_comment(&json!({
            "session": "audit",
            "commitOid": second_oid,
            "commentId": comment_id
        }))
        .expect("deleteReviewComment");
    assert!(reviews.comments.is_empty());

    // 8. Terminal
    let term_out = repo.terminal("git status --short").expect("terminal");
    assert!(!term_out.is_empty());
    assert!(repo.terminal("rm -rf /").is_err());
}

async fn http_request(addr: std::net::SocketAddr, req: &str) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.write_all(req.as_bytes()).await.expect("write");
    stream.flush().await.expect("flush");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read");
    let text = String::from_utf8_lossy(&buf).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").expect("http split");
    let status_line = head.lines().next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, head.to_owned(), body.to_owned())
}

async fn authenticate_with_otp(addr: std::net::SocketAddr, otp: &str) -> String {
    let req = format!(
        "GET /?otp={otp} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        addr.port()
    );
    let (status, head, _body) = http_request(addr, &req).await;
    assert_eq!(
        status, 302,
        "expected 302 redirect on OTP redemption: {head}"
    );
    let set_cookie = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            if k.eq_ignore_ascii_case("set-cookie") {
                Some(v.trim().to_owned())
            } else {
                None
            }
        })
        .expect("expected Set-Cookie header");
    assert!(
        set_cookie.contains("HttpOnly"),
        "cookie must be HttpOnly: {set_cookie}"
    );
    assert!(
        set_cookie.contains("SameSite=Strict"),
        "cookie must be SameSite=Strict: {set_cookie}"
    );
    assert!(
        set_cookie.contains("Path=/"),
        "cookie must have Path=/: {set_cookie}"
    );
    set_cookie
        .split(';')
        .next()
        .expect("cookie pair")
        .trim()
        .to_owned()
}

#[test]
fn scope_http_server_serves_health_rpc_and_ui() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async {
        let (_tmp, root) = init_test_repo();
        let server = ScopeServer::bind(root.clone(), "127.0.0.1", 0, None, 500)
            .await
            .expect("bind");
        let addr = server.addr();
        let otp = server.otp().to_owned();
        assert!(server.url().contains(&format!("?otp={otp}")));

        let handle = tokio::spawn(async move {
            let _ = server.serve().await;
        });

        let cookie = authenticate_with_otp(addr, &otp).await;

        // Health endpoint
        let (status, _head, body) = http_request(
            addr,
            &format!(
                "GET /api/health HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 200);
        let health: Value = serde_json::from_str(&body).expect("health json");
        assert_eq!(health["ok"], true);
        assert_eq!(health["mode"], "server");

        // Root HTML
        let (status, head, body) = http_request(
            addr,
            &format!(
                "GET / HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 200);
        assert!(head.contains("text/html"));
        assert!(body.contains("<!doctype html>") || body.contains("<!DOCTYPE html>"));

        // RPC: list
        let rpc_body = r#"{"method":"list","args":[]}"#;
        let req = format!(
            "POST /api/rpc HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            rpc_body.len(),
            rpc_body
        );
        let (status, _head, body) = http_request(addr, &req).await;
        assert_eq!(status, 200);
        let resp: Value = serde_json::from_str(&body).expect("rpc list json");
        assert_eq!(resp["result"][0]["backend"], "server");
        assert_eq!(resp["result"][0]["id"], "repo");

        // RPC: snapshot
        let rpc_body = r#"{"method":"snapshot","args":[]}"#;
        let req = format!(
            "POST /api/rpc HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            rpc_body.len(),
            rpc_body
        );
        let (status, _head, body) = http_request(addr, &req).await;
        assert_eq!(status, 200);
        let resp: Value = serde_json::from_str(&body).expect("rpc snapshot json");
        assert_eq!(resp["result"]["branch"], "main");
        assert_eq!(resp["result"]["commits"].as_array().unwrap().len(), 1);

        // RPC: unsupported method returns structured error
        let rpc_body = r#"{"method":"demo","args":[]}"#;
        let req = format!(
            "POST /api/rpc HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            rpc_body.len(),
            rpc_body
        );
        let (status, _head, body) = http_request(addr, &req).await;
        assert_eq!(status, 200);
        let resp: Value = serde_json::from_str(&body).expect("rpc error json");
        assert!(resp["error"].as_str().unwrap().contains("not supported"));

        handle.abort();
    });
}

#[test]
fn scope_http_server_otp_auth_and_hardening() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async {
        let (_tmp, root) = init_test_repo();
        let server = ScopeServer::bind(root.clone(), "127.0.0.1", 0, None, 500)
            .await
            .expect("bind");
        let addr = server.addr();
        let otp = server.otp().to_owned();
        assert_eq!(otp.len(), 64, "expected 256-bit hex OTP");

        let handle = tokio::spawn(async move {
            let _ = server.serve().await;
        });

        // 1. Unauthenticated requests to UI and all API routes are rejected with 401
        for req in [
            "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            "GET /api/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            "GET /api/config HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            "GET /api/watchers HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            "GET /api/chat/sessions HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            "POST /api/rpc HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 27\r\nConnection: close\r\n\r\n{\"method\":\"list\",\"args\":[]}",
            "OPTIONS /api/rpc HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        ] {
            let (status, head, _body) = http_request(addr, req).await;
            assert_eq!(status, 401, "expected 401 for unauthenticated request: {req}\n{head}");
            assert!(head.contains("Cache-Control: no-store"), "{head}");
            assert!(head.contains("X-Content-Type-Options: nosniff"), "{head}");
            assert!(head.contains("X-Frame-Options: DENY"), "{head}");
            assert!(head.contains("Referrer-Policy: no-referrer"), "{head}");
        }

        // 2. Wrong OTP is rejected with 401 and does NOT consume the valid OTP
        let (status, _head, _body) = http_request(
            addr,
            "GET /?otp=deadbeef HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(status, 401);

        // 3. HEAD with valid OTP does NOT consume the OTP
        let (status, _head, _body) = http_request(
            addr,
            &format!(
                "HEAD /?otp={otp} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 401);

        // 4. DNS rebinding protection: disallowed Host header returns 403
        let (status, _head, _body) = http_request(
            addr,
            &format!(
                "GET /?otp={otp} HTTP/1.1\r\nHost: evil.example.com:{}\r\nConnection: close\r\n\r\n",
                addr.port()
            ),
        )
        .await;
        assert_eq!(status, 403);

        // 5. Open redirect protection + query param preservation on OTP redemption
        let (status, head, _body) = http_request(
            addr,
            &format!(
                "GET //evil.example.com/?view=chat&otp={otp} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
                addr.port()
            ),
        )
        .await;
        assert_eq!(status, 302, "expected 302 on valid OTP: {head}");
        assert!(
            head.lines().any(|l| l.eq_ignore_ascii_case("Location: /?view=chat")),
            "expected safe relative redirect preserving non-otp params: {head}"
        );
        assert!(head.contains("Cache-Control: no-store"), "{head}");
        let set_cookie = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("set-cookie").then(|| v.trim().to_owned())
            })
            .expect("Set-Cookie header");
        assert!(set_cookie.contains("HttpOnly"), "{set_cookie}");
        assert!(set_cookie.contains("SameSite=Strict"), "{set_cookie}");
        let cookie_pair = set_cookie.split(';').next().unwrap().trim().to_owned();
        let session_token = cookie_pair.split_once('=').unwrap().1;
        assert_ne!(
            session_token, otp,
            "session cookie token must be distinct from the one-time OTP"
        );
        assert_eq!(session_token.len(), 64, "expected 256-bit hex session token");

        // 6. Replaying the same OTP without the session cookie fails (single-use)
        let (status, _head, _body) = http_request(
            addr,
            &format!(
                "GET /?otp={otp} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 401, "OTP must be strictly single-use");

        // 7. Re-clicking the startup URL in an already-authenticated browser redirects cleanly
        let (status, head, _body) = http_request(
            addr,
            &format!(
                "GET /?otp={otp} HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie_pair}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 302, "authenticated revisit should redirect: {head}");
        assert!(
            head.lines().any(|l| l.eq_ignore_ascii_case("Location: /")),
            "{head}"
        );

        // 8. Forged session cookie is rejected
        let (status, _head, _body) = http_request(
            addr,
            "GET /api/health HTTP/1.1\r\nHost: localhost\r\nCookie: git_scope_session=forgedtoken\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(status, 401);

        // 9. CSRF defense: cross-origin Origin or Sec-Fetch-Site: cross-site rejected with 403
        let rpc_body = r#"{"method":"list","args":[]}"#;
        let (status, _head, _body) = http_request(
            addr,
            &format!(
                "POST /api/rpc HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie_pair}\r\nOrigin: http://evil.example.com\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                rpc_body.len(),
                rpc_body
            ),
        )
        .await;
        assert_eq!(status, 403, "cross-origin Origin header must be rejected");

        let (status, _head, _body) = http_request(
            addr,
            &format!(
                "POST /api/rpc HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie_pair}\r\nSec-Fetch-Site: cross-site\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                rpc_body.len(),
                rpc_body
            ),
        )
        .await;
        assert_eq!(status, 403, "Sec-Fetch-Site: cross-site must be rejected");

        // 10. Same-origin authenticated POST succeeds
        let (status, head, _body) = http_request(
            addr,
            &format!(
                "POST /api/rpc HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nCookie: {cookie_pair}\r\nOrigin: http://127.0.0.1:{}\r\nSec-Fetch-Site: same-origin\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                addr.port(),
                addr.port(),
                rpc_body.len(),
                rpc_body
            ),
        )
        .await;
        assert_eq!(status, 200, "same-origin authenticated RPC should succeed: {head}");

        handle.abort();
    });
}

#[test]
fn scope_http_server_chat_sessions_and_sse_workflow() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio rt");

    rt.block_on(async {
        let (_tmp, root) = init_test_repo();
        // Create an empty replay cassette file so sessions can be constructed offline
        let cassette_path = root.join("empty-cassette.jsonl");
        std::fs::write(&cassette_path, "").expect("write empty cassette");

        let server = ScopeServer::bind(root.clone(), "127.0.0.1", 0, None, 500)
            .await
            .expect("bind");
        let addr = server.addr();
        let otp = server.otp().to_owned();

        let handle = tokio::spawn(async move {
            let _ = server.serve().await;
        });

        let cookie = authenticate_with_otp(addr, &otp).await;

        // 1. Health advertises chat support
        let (status, _head, body) = http_request(
            addr,
            &format!(
                "GET /api/health HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 200);
        let health: Value = serde_json::from_str(&body).expect("health json");
        assert_eq!(health["chat"], true);

        // 2. Chat config endpoint
        let (status, _head, body) = http_request(
            addr,
            &format!(
                "GET /api/chat/config HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 200);
        let cfg: Value = serde_json::from_str(&body).expect("chat config json");
        assert!(cfg["providers"].as_array().unwrap().len() >= 4);
        assert!(cfg["defaultMaxBytes"].as_u64().unwrap() >= 512);

        // 3. Create two concurrent sessions: `log` and `diff`
        let log_req = json!({
            "mode": "log",
            "limit": 10,
            "replayLlm": cassette_path.display().to_string(),
        })
        .to_string();
        let (status, _head, body) = http_request(
            addr,
            &format!(
                "POST /api/chat/sessions HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                log_req.len(),
                log_req
            ),
        )
        .await;
        assert_eq!(status, 201, "log session create failed: {body}");
        let log_session: Value = serde_json::from_str(&body).expect("log session json");
        let log_id = log_session["id"].as_str().unwrap().to_owned();
        assert_eq!(log_session["mode"], "log");
        assert!(!log_session["tools"].as_array().unwrap().is_empty());

        let diff_req = json!({
            "mode": "diff",
            "diffTarget": "working",
            "replayLlm": cassette_path.display().to_string(),
        })
        .to_string();
        let (status, _head, body) = http_request(
            addr,
            &format!(
                "POST /api/chat/sessions HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                diff_req.len(),
                diff_req
            ),
        )
        .await;
        assert_eq!(status, 201, "diff session create failed: {body}");
        let diff_session: Value = serde_json::from_str(&body).expect("diff session json");
        let diff_id = diff_session["id"].as_str().unwrap().to_owned();
        assert_eq!(diff_session["mode"], "diff");
        assert_ne!(log_id, diff_id);

        // 4. List sessions shows both
        let (status, _head, body) = http_request(
            addr,
            &format!(
                "GET /api/chat/sessions HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 200);
        let list: Value = serde_json::from_str(&body).expect("list json");
        assert_eq!(list["sessions"].as_array().unwrap().len(), 2);

        // 5. Connect to SSE stream for the log session and send a direct `/tool git_log` command
        let mut sse_stream = TcpStream::connect(addr).await.expect("connect sse");
        let sse_req = format!(
            "GET /api/chat/sessions/{log_id}/events HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nAccept: text/event-stream\r\n\r\n"
        );
        sse_stream
            .write_all(sse_req.as_bytes())
            .await
            .expect("write sse req");

        // Read initial headers + snapshot event
        let mut sse_buf = vec![0u8; 8192];
        let n = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            sse_stream.read(&mut sse_buf),
        )
        .await
        .expect("sse timeout")
        .expect("sse read");
        let initial_chunk = String::from_utf8_lossy(&sse_buf[..n]).into_owned();
        assert!(initial_chunk.contains("text/event-stream"), "{initial_chunk}");
        assert!(initial_chunk.contains("event: snapshot"), "{initial_chunk}");

        // Invoke `/tool git_log {"limit": 5}` over POST /messages
        let msg_body = json!({ "content": "/tool git_log {\"limit\": 5}" }).to_string();
        let (status, _head, body) = http_request(
            addr,
            &format!(
                "POST /api/chat/sessions/{log_id}/messages HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                msg_body.len(),
                msg_body
            ),
        )
        .await;
        assert_eq!(status, 200, "send message failed: {body}");

        // Collect realtime SSE events until `event: turn_end`
        let mut collected = String::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !collected.contains("event: turn_end") && tokio::time::Instant::now() < deadline {
            let mut chunk = vec![0u8; 4096];
            match tokio::time::timeout(
                std::time::Duration::from_millis(500),
                sse_stream.read(&mut chunk),
            )
            .await
            {
                Ok(Ok(0)) => break,
                Ok(Ok(bytes_read)) => {
                    collected.push_str(&String::from_utf8_lossy(&chunk[..bytes_read]));
                }
                _ => {}
            }
        }
        assert!(collected.contains("event: turn_start"), "{collected}");
        assert!(collected.contains("event: tool_call_start"), "{collected}");
        assert!(collected.contains("event: tool_call_end"), "{collected}");
        assert!(collected.contains("event: assistant_message"), "{collected}");
        assert!(collected.contains("Initial commit"), "{collected}");
        assert!(collected.contains("event: turn_end"), "{collected}");

        // 6. Delete a session
        let (status, _head, _body) = http_request(
            addr,
            &format!(
                "DELETE /api/chat/sessions/{diff_id} HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 200);

        let (status, _head, body) = http_request(
            addr,
            &format!(
                "GET /api/chat/sessions HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 200);
        let list: Value = serde_json::from_str(&body).expect("list json");
        assert_eq!(list["sessions"].as_array().unwrap().len(), 1);

        handle.abort();
    });
}

#[test]
fn scope_http_server_config_and_provider_keys_workflow() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio rt");

    rt.block_on(async {
        let (_tmp, root) = init_test_repo();
        let server = ScopeServer::bind(root.clone(), "127.0.0.1", 0, None, 500)
            .await
            .expect("bind");
        let addr = server.addr();
        let otp = server.otp().to_owned();

        let handle = tokio::spawn(async move {
            let _ = server.serve().await;
        });

        let cookie = authenticate_with_otp(addr, &otp).await;

        // 1. Health advertises config support
        let (status, _head, body) = http_request(
            addr,
            &format!(
                "GET /api/health HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 200);
        let health: Value = serde_json::from_str(&body).expect("health json");
        assert_eq!(health["config"], true);

        // 2. GET /api/config returns entries & providers
        let (status, _head, body) = http_request(
            addr,
            &format!(
                "GET /api/config HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 200);
        let snap: Value = serde_json::from_str(&body).expect("config json");
        assert!(snap["providers"].as_array().unwrap().len() >= 5);

        // 3. Set standard + custom local git config keys
        let set_model = json!({
            "scope": "local",
            "key": "untangle.model",
            "value": "anthropic::claude-sonnet-4-5"
        })
        .to_string();
        let (status, _head, body) = http_request(
            addr,
            &format!(
                "POST /api/config/set HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                set_model.len(),
                set_model
            ),
        )
        .await;
        assert_eq!(status, 200, "set untangle.model failed: {body}");
        let snap: Value = serde_json::from_str(&body).expect("set resp");
        assert_eq!(snap["effectiveModel"], "anthropic::claude-sonnet-4-5");
        assert_eq!(snap["effectiveModelSource"], "local");

        let set_custom = json!({
            "scope": "local",
            "key": "custom.exampleFlag",
            "value": "hello-world"
        })
        .to_string();
        let (status, _head, body) = http_request(
            addr,
            &format!(
                "POST /api/config/set HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                set_custom.len(),
                set_custom
            ),
        )
        .await;
        assert_eq!(status, 200, "set custom key failed: {body}");
        let snap: Value = serde_json::from_str(&body).expect("custom resp");
        assert!(snap["entries"].as_array().unwrap().iter().any(|e| {
            e["key"].as_str().unwrap().eq_ignore_ascii_case("custom.exampleFlag")
                && e["value"] == "hello-world"
                && e["scope"] == "local"
        }));

        // 4. Reject invalid key
        let bad_key = json!({ "scope": "local", "key": "notakey", "value": "1" }).to_string();
        let (status, _head, _body) = http_request(
            addr,
            &format!(
                "POST /api/config/set HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                bad_key.len(),
                bad_key
            ),
        )
        .await;
        assert_eq!(status, 400);

        // 5. Configure provider API key in local git config and verify masking
        let secret_val = "sk-test-supersecret-9876";
        let set_prov_local = json!({
            "provider": "openrouter",
            "storage": "local",
            "apiKey": secret_val
        })
        .to_string();
        let (status, _head, body) = http_request(
            addr,
            &format!(
                "POST /api/config/provider HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                set_prov_local.len(),
                set_prov_local
            ),
        )
        .await;
        assert_eq!(status, 200, "set provider local failed: {body}");
        assert!(!body.contains(secret_val), "raw secret must never be returned over HTTP");
        let snap: Value = serde_json::from_str(&body).expect("provider local resp");
        let openrouter = snap["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "openrouter")
            .unwrap();
        assert_eq!(openrouter["localConfigured"], true);
        assert_eq!(openrouter["configured"], true);
        assert_eq!(openrouter["maskedKey"], "sk-t••••9876");

        // 6. Override with ephemeral session-env and verify precedence, then clear
        let set_prov_sess = json!({
            "provider": "openrouter",
            "storage": "session-env",
            "apiKey": "sk-sess-ephemeral-4321"
        })
        .to_string();
        let (status, _head, body) = http_request(
            addr,
            &format!(
                "POST /api/config/provider HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                set_prov_sess.len(),
                set_prov_sess
            ),
        )
        .await;
        assert_eq!(status, 200);
        let snap: Value = serde_json::from_str(&body).expect("provider sess resp");
        let openrouter = snap["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "openrouter")
            .unwrap();
        assert_eq!(openrouter["sessionEnvConfigured"], true);
        assert_eq!(openrouter["activeSource"], "session-env");
        assert_eq!(openrouter["maskedKey"], "sk-s••••4321");

        // Clear session-env override -> falls back to local git config
        let clear_sess = json!({
            "provider": "openrouter",
            "storage": "session-env",
            "clearApiKey": true
        })
        .to_string();
        let (status, _head, body) = http_request(
            addr,
            &format!(
                "POST /api/config/provider HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                clear_sess.len(),
                clear_sess
            ),
        )
        .await;
        assert_eq!(status, 200);
        let snap: Value = serde_json::from_str(&body).expect("clear sess resp");
        let openrouter = snap["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "openrouter")
            .unwrap();
        assert_eq!(openrouter["sessionEnvConfigured"], false);
        assert_eq!(openrouter["localConfigured"], true);

        // 7. Unset custom key
        let unset_custom = json!({
            "scope": "local",
            "key": "custom.exampleFlag"
        })
        .to_string();
        let (status, _head, body) = http_request(
            addr,
            &format!(
                "POST /api/config/unset HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                unset_custom.len(),
                unset_custom
            ),
        )
        .await;
        assert_eq!(status, 200);
        let snap: Value = serde_json::from_str(&body).expect("unset resp");
        assert!(!snap["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["key"].as_str().unwrap().eq_ignore_ascii_case("custom.exampleFlag")));

        // 8. Probe MCS tools via GET /api/config/mcs-tools and verify realpath + mcs.allowTools sync
        let set_tools = json!({
            "scope": "local",
            "key": "mcs.allowTools",
            "value": "ruff,git"
        })
        .to_string();
        let (status, _head, _body) = http_request(
            addr,
            &format!(
                "POST /api/config/set HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                set_tools.len(),
                set_tools
            ),
        )
        .await;
        assert_eq!(status, 200);

        let (status, _head, body) = http_request(
            addr,
            &format!(
                "GET /api/config/mcs-tools?extra=git HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(status, 200, "GET /api/config/mcs-tools failed: {body}");
        let report: Value = serde_json::from_str(&body).expect("mcs-tools json");
        let tools = report["tools"].as_array().expect("tools array");
        assert!(
            tools.iter().any(|t| t["command"] == "ruff"),
            "common tool `ruff` should be listed"
        );
        let git_tool = tools
            .iter()
            .find(|t| t["command"] == "git")
            .expect("probed `git` tool should be present");
        assert_eq!(git_tool["available"], true);
        assert!(
            git_tool["realpath"]
                .as_str()
                .is_some_and(|p| !p.is_empty()),
            "git realpath should be resolved: {git_tool}"
        );
        assert_eq!(git_tool["enabledLocal"], true);
        assert!(
            !report["builtinTools"].as_array().unwrap().is_empty(),
            "builtinTools should list default sandbox commands"
        );

        handle.abort();
    });
}

#[test]
fn scope_rpc_supports_branch_switch_rebase_untangle_and_mcs() {
    let (_tmp, root) = init_test_repo();

    // Create a feature branch with a multi-file commit
    git(&root, &["checkout", "-b", "feature"]);
    std::fs::write(root.join("alpha.txt"), "alpha 1\n").unwrap();
    std::fs::write(root.join("beta.txt"), "beta 1\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "Add alpha and beta"]);

    // Advance main with an independent commit
    git(&root, &["checkout", "main"]);
    std::fs::write(root.join("main_only.txt"), "main update\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "Advance main"]);

    let repo = ScopeRepo::new(root.clone(), 500)
        .with_tool_bin("git-untangle", env!("CARGO_BIN_EXE_git-untangle"))
        .with_tool_bin("git-mcs", env!("CARGO_BIN_EXE_git-mcs"));

    // 1. Switch current branch via `checkout` RPC
    let switched = repo
        .dispatch("checkout", &[json!("feature")])
        .expect("checkout RPC");
    assert_eq!(switched["branch"], "feature");

    // 2. Rebase feature onto main via `rebase` RPC
    let rebased = repo
        .dispatch(
            "rebase",
            &[json!({ "onto": "main", "branch": "feature", "autostash": true })],
        )
        .expect("rebase RPC");
    assert_eq!(rebased["snapshot"]["branch"], "feature");
    assert!(
        rebased["output"].is_string(),
        "rebase should return command output"
    );
    // Verify feature now has main_only.txt from rebased parent
    assert!(root.join("main_only.txt").is_file());

    // 3. Untangle HEAD deterministically via `untangle` RPC
    let untangled = repo
        .dispatch(
            "untangle",
            &[json!({
                "target": "HEAD",
                "branch": "untangled/feature-test",
                "emitBranch": true,
                "replace": false,
                "noLlm": true
            })],
        )
        .expect("untangle RPC");
    let branches = untangled["snapshot"]["branches"].as_array().unwrap();
    assert!(
        branches
            .iter()
            .any(|b| b["name"] == "untangled/feature-test"),
        "expected untangled/feature-test branch to be created, got: {branches:?}"
    );

    // 4. Invoke `mcs` RPC (`verify` succeeds cleanly; `derive --no-llm` reaches git-mcs)
    let mcs_verify = repo
        .dispatch(
            "mcs",
            &[json!({
                "action": "verify",
                "all": true
            })],
        )
        .expect("mcs verify RPC");
    assert!(
        mcs_verify["output"].is_string(),
        "mcs verify should return command output"
    );
    assert!(mcs_verify["snapshot"]["commits"].is_array());

    let mcs_derive = repo.dispatch(
        "mcs",
        &[json!({
            "action": "derive",
            "target": "HEAD",
            "noLlm": true,
            "force": true
        })],
    );
    match mcs_derive {
        Ok(val) => {
            assert!(val["output"].is_string());
            assert!(val["snapshot"]["commits"].is_array());
        }
        Err(msg) => {
            assert!(
                msg.contains("[git-mcs]"),
                "expected git-mcs diagnostic output, got: {msg}"
            );
        }
    }
}

#[test]
fn scope_http_watchers_api_lifecycle() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async {
    let (_tmp, root) = init_test_repo();
    let watchers_tmp = TempDir::new("scope-watchers-test").expect("watchers tempdir");
    let watchers_dir = watchers_tmp.path().to_path_buf();

    let server = ScopeServer::bind(root.clone(), "127.0.0.1", 0, None, 200)
        .await
        .expect("bind server")
        .with_watchers_dir(watchers_dir.clone());
    let addr = server.addr();
    let otp = server.otp().to_owned();
    let handle = tokio::spawn(async move {
        let _ = server.serve().await;
    });

    let cookie = authenticate_with_otp(addr, &otp).await;

    // 1. Health check advertises watchers support
    let (status, _, health_body) = http_request(
        addr,
        &format!("GET /api/health HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\n\r\n"),
    )
    .await;
    assert_eq!(status, 200);
    let health: Value = serde_json::from_str(&health_body).expect("health json");
    assert_eq!(health["watchers"], json!(true));

    // 2. Initial GET /api/watchers returns empty watcher list
    let (status, _, body) = http_request(
        addr,
        &format!("GET /api/watchers HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\n\r\n"),
    )
    .await;
    assert_eq!(status, 200);
    let snap: Value = serde_json::from_str(&body).expect("watchers snapshot json");
    assert_eq!(snap["currentBranch"], json!("main"));
    assert_eq!(snap["watchers"].as_array().unwrap().len(), 0);

    // 3. Reject invalid watcher ID (path traversal)
    let (status, _, _) = http_request(
        addr,
        &format!(
            "DELETE /api/watchers/..%2Fescape HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(status, 400);

    // 4. If Linux and git-fs-watcher + git-watch binaries are available, exercise full daemon lifecycle
    let supported = snap["supported"].as_bool().unwrap_or(false);
    let has_bins = snap["watcherBin"].is_string() && snap["gitWatchBin"].is_string();
    if supported && has_bins {
        // Start a local watcher targeting `main-watch`
        let start_payload = serde_json::to_string(&json!({
            "watchBranch": "main-watch",
            "debounce": "200ms",
            "maxWait": "1s",
            "minInterval": "100ms"
        }))
        .unwrap();
        let start_req = format!(
            "POST /api/watchers/start HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            start_payload.len(),
            start_payload
        );
        let (status, _, start_body) = http_request(addr, &start_req).await;
        assert_eq!(status, 200, "start failed: {start_body}");
        let start_json: Value = serde_json::from_str(&start_body).unwrap();
        assert_eq!(start_json["ok"], json!(true));
        let watchers = start_json["snapshot"]["watchers"].as_array().unwrap();
        assert_eq!(watchers.len(), 1);
        let watcher = &watchers[0];
        assert_eq!(watcher["running"], json!(true));
        assert_eq!(watcher["watchBranch"], json!("main-watch"));
        assert_eq!(watcher["isCurrentRepo"], json!(true));
        let id = watcher["id"].as_str().unwrap().to_owned();

        // Modify a file and trigger immediate SIGUSR1 flush
        std::fs::write(root.join("watched.txt"), "hello from watcher test\n").unwrap();
        let flush_req = format!(
            "POST /api/watchers/{id}/flush HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Length: 0\r\n\r\n"
        );
        let (status, _, flush_body) = http_request(addr, &flush_req).await;
        assert_eq!(status, 200, "flush failed: {flush_body}");

        // Read logs
        let logs_req = format!(
            "GET /api/watchers/{id}/logs?lines=50 HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\n\r\n"
        );
        let (status, _, logs_body) = http_request(addr, &logs_req).await;
        assert_eq!(status, 200, "logs failed: {logs_body}");
        let logs_json: Value = serde_json::from_str(&logs_body).unwrap();
        assert_eq!(logs_json["exists"], json!(true));

        // Refuse deleting while running
        let del_running_req = format!(
            "DELETE /api/watchers/{id} HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\n\r\n"
        );
        let (status, _, _) = http_request(addr, &del_running_req).await;
        assert_eq!(status, 400);

        // Stop the watcher
        let stop_req = format!(
            "POST /api/watchers/{id}/stop HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Length: 0\r\n\r\n"
        );
        let (status, _, stop_body) = http_request(addr, &stop_req).await;
        assert_eq!(status, 200, "stop failed: {stop_body}");
        let stop_json: Value = serde_json::from_str(&stop_body).unwrap();
        assert_eq!(stop_json["snapshot"]["watchers"][0]["running"], json!(false));

        // One-shot sync while stopped
        std::fs::write(root.join("watched.txt"), "updated after stop\n").unwrap();
        let sync_req = format!(
            "POST /api/watchers/{id}/sync HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\nContent-Length: 0\r\n\r\n"
        );
        let (status, _, sync_body) = http_request(addr, &sync_req).await;
        assert_eq!(status, 200, "sync failed: {sync_body}");

        // Delete the stopped watcher
        let del_req = format!(
            "DELETE /api/watchers/{id} HTTP/1.1\r\nHost: localhost\r\nCookie: {cookie}\r\n\r\n"
        );
        let (status, _, del_body) = http_request(addr, &del_req).await;
        assert_eq!(status, 200, "delete failed: {del_body}");
        let del_json: Value = serde_json::from_str(&del_body).unwrap();
        assert_eq!(del_json["snapshot"]["watchers"].as_array().unwrap().len(), 0);
    }

    handle.abort();
    });
}
