use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;

use commit_untangle_git::tempdir::TempDir;

fn bin_git_untangle() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_git-untangle"))
}

fn bin_git_chat() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_git-chat"))
}

fn bin_git_mcs() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_git-mcs"))
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("git command failed");
    assert!(
        out.status.success(),
        "git {:?} failed:\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_repo() -> TempDir {
    let dir = TempDir::new("cost-report-test").unwrap();
    let r = dir.path();
    git(r, &["init", "-b", "main"]);
    git(r, &["config", "user.name", "Test User"]);
    git(r, &["config", "user.email", "test@example.com"]);
    fs::write(r.join("base.txt"), "hello\n").unwrap();
    git(r, &["add", "base.txt"]);
    git(r, &["commit", "-m", "init"]);
    dir
}

fn read_http_request(stream: &mut std::net::TcpStream) -> String {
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
    String::from_utf8_lossy(&req_bytes).into_owned()
}

fn write_http_json(stream: &mut std::net::TcpStream, body: &str) {
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(resp.as_bytes());
}

fn spawn_mock_anthropic_untangle_server(
    expected_requests: usize,
) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        for _ in 0..expected_requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let req = read_http_request(&mut stream);
            let reply_json = if req.contains("Candidate Clusters") {
                serde_json::json!({
                    "actions": [],
                    "labels": {
                        "c1": {
                            "name": "Add alpha module",
                            "description": "Adds alpha.rs",
                            "category": "feature"
                        }
                    }
                })
            } else if req.contains("Known (Syntactic) Dependencies") {
                serde_json::json!({
                    "edges": [],
                    "suggested_order": ["op1"]
                })
            } else {
                serde_json::json!({
                    "messages": {
                        "op1": {
                            "subject": "feat: add alpha",
                            "body": "Adds alpha module.",
                            "item_subjects": null
                        }
                    }
                })
            };
            let envelope = serde_json::json!({
                "content": [{ "type": "text", "text": reply_json.to_string() }],
                "stop_reason": "end_turn",
                "usage": {
                    "input_tokens": 1000,
                    "output_tokens": 200
                }
            })
            .to_string();
            write_http_json(&mut stream, &envelope);
        }
    });
    (format!("http://{addr}"), handle)
}

#[test]
fn untangle_outputs_cost_report_to_stdout_or_appends_jsonl_and_silent_with_no_llm() {
    let repo = init_repo();
    let r = repo.path();

    fs::write(r.join("alpha.rs"), "pub fn alpha() -> i32 { 1 }\n").unwrap();
    fs::write(r.join("beta.rs"), "pub fn beta() -> i32 { 2 }\n").unwrap();
    git(r, &["add", "-A"]);
    git(r, &["commit", "-m", "feat: add alpha and beta"]);

    // 1. `--no-llm` must NOT print a cost report or create a cost report file
    let no_llm_cost_file = r.join("no-llm-costs.jsonl");
    let no_llm_out = Command::new(bin_git_untangle())
        .current_dir(r)
        .args([
            "HEAD",
            "--no-llm",
            "--dry-run",
            "--emit",
            "none",
            "--cost-report",
            no_llm_cost_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(no_llm_out.status.code(), Some(0));
    assert!(
        !String::from_utf8_lossy(&no_llm_out.stdout).contains("AI Cost Report"),
        "stdout should not contain cost report in --no-llm mode"
    );
    assert!(
        !no_llm_cost_file.exists(),
        "cost report file should not be created when no AI calls are made"
    );

    // 2. Live LLM run without `--cost-report`: prints human-readable cost report to stdout
    let (base_url1, h1) = spawn_mock_anthropic_untangle_server(3);
    let stdout_run = Command::new(bin_git_untangle())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", &base_url1)
        .args([
            "HEAD",
            "--model",
            "anthropic::claude-sonnet-4-5",
            "--dry-run",
            "--emit",
            "none",
        ])
        .output()
        .unwrap();
    let _ = h1.join();
    assert_eq!(
        stdout_run.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&stdout_run.stderr)
    );
    let stdout_text = String::from_utf8_lossy(&stdout_run.stdout);
    assert!(
        stdout_text.contains("AI Cost Report (git-untangle):"),
        "expected cost report on stdout, got: {stdout_text}"
    );
    assert!(stdout_text.contains("anthropic::claude-sonnet-4-5"));
    assert!(stdout_text.contains("Estimated cost: $"));

    // 3. Live LLM run with `--cost-report <file>` (run twice): suppresses stdout & appends 2 JSONL lines
    let cost_file = r.join("logs/costs.jsonl");
    for _ in 0..2 {
        let (base_url, h) = spawn_mock_anthropic_untangle_server(3);
        let file_run = Command::new(bin_git_untangle())
            .current_dir(r)
            .env("ANTHROPIC_API_KEY", "test-key")
            .env("ANTHROPIC_BASE_URL", &base_url)
            .args([
                "HEAD",
                "--model",
                "anthropic::claude-sonnet-4-5",
                "--dry-run",
                "--emit",
                "none",
                "--cost-report",
                cost_file.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        let _ = h.join();
        assert_eq!(file_run.status.code(), Some(0));
        assert!(
            !String::from_utf8_lossy(&file_run.stdout).contains("AI Cost Report"),
            "stdout must not contain cost report when --cost-report is supplied"
        );
    }

    let content = fs::read_to_string(&cost_file).expect("cost report file should exist");
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(
        lines.len(),
        2,
        "expected 2 appended JSONL lines, got: {content}"
    );
    for line in lines {
        let v: serde_json::Value =
            serde_json::from_str(line).expect("each line must be valid JSON");
        assert_eq!(v["command"], "git-untangle");
        assert!(v["calls"].as_u64().unwrap() >= 1);
        assert!(v["input_tokens"].as_u64().unwrap() >= 1000);
        assert!(v["output_tokens"].as_u64().unwrap() >= 200);
        assert_eq!(v["pricing_complete"], true);
        assert!(v["estimated_cost_usd"].as_f64().unwrap() > 0.0);
        assert_eq!(v["models"][0]["provider"], "anthropic");
        assert_eq!(v["models"][0]["model"], "claude-sonnet-4-5");
    }

    // 4. `--json` mode without `--cost-report`: stdout stays valid JSON and embeds `cost_report`
    let (base_url_json, h_json) = spawn_mock_anthropic_untangle_server(3);
    let json_run = Command::new(bin_git_untangle())
        .current_dir(r)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", &base_url_json)
        .args([
            "HEAD",
            "--model",
            "anthropic::claude-sonnet-4-5",
            "--dry-run",
            "--emit",
            "none",
            "--json",
        ])
        .output()
        .unwrap();
    let _ = h_json.join();
    assert_eq!(json_run.status.code(), Some(0));
    let parsed: serde_json::Value =
        serde_json::from_slice(&json_run.stdout).expect("stdout must remain valid single JSON");
    assert_eq!(parsed["cost_report"]["command"], "git-untangle");
    assert!(parsed["cost_report"]["calls"].as_u64().unwrap() >= 1);
}

#[test]
fn git_chat_and_git_mcs_cost_reporting_stdout_and_jsonl() {
    let repo = init_repo();
    let r = repo.path();

    // --- Part A: git-chat (OpenAI mock) ---
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        for _ in 0..2 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = read_http_request(&mut stream);
            let body = serde_json::json!({
                "choices": [{ "message": { "content": "The repo has one commit." } }],
                "usage": {
                    "prompt_tokens": 500,
                    "completion_tokens": 100
                }
            })
            .to_string();
            write_http_json(&mut stream, &body);
        }
    });

    // 1. git-chat without --cost-report -> prints cost report to stdout
    let chat_stdout = Command::new(bin_git_chat())
        .current_dir(r)
        .env("OPENAI_API_KEY", "test-key")
        .env("OPENAI_BASE_URL", format!("http://{addr}"))
        .args([
            "--model",
            "openai::gpt-4.1",
            "--prompt",
            "Summarize",
            "--one-shot",
            "status",
        ])
        .output()
        .unwrap();
    assert_eq!(
        chat_stdout.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&chat_stdout.stderr)
    );
    let chat_out_str = String::from_utf8_lossy(&chat_stdout.stdout);
    assert!(
        chat_out_str.contains("AI Cost Report (git-chat status):"),
        "expected cost report on stdout, got: {chat_out_str}"
    );
    assert!(chat_out_str.contains("openai::gpt-4.1 (1 call)"));
    assert!(chat_out_str.contains("500 input + 100 output = 600 total"));

    // 2. git-chat with --cost-report -> appends JSONL and suppresses stdout cost report
    let shared_cost_file = r.join("shared-costs.jsonl");
    let chat_file = Command::new(bin_git_chat())
        .current_dir(r)
        .env("OPENAI_API_KEY", "test-key")
        .env("OPENAI_BASE_URL", format!("http://{addr}"))
        .args([
            "--model",
            "openai::gpt-4.1",
            "--prompt",
            "Summarize",
            "--one-shot",
            "--cost-report",
            shared_cost_file.to_str().unwrap(),
            "status",
        ])
        .output()
        .unwrap();
    let _ = server.join();
    assert_eq!(chat_file.status.code(), Some(0));
    assert!(!String::from_utf8_lossy(&chat_file.stdout).contains("AI Cost Report"));

    // 3. git-chat with --no-chat -> no cost report
    let chat_no_llm = Command::new(bin_git_chat())
        .current_dir(r)
        .args(["--no-chat", "status"])
        .output()
        .unwrap();
    assert_eq!(chat_no_llm.status.code(), Some(0));
    assert!(!String::from_utf8_lossy(&chat_no_llm.stdout).contains("AI Cost Report"));

    // --- Part B: git-mcs (Gemini mock) ---
    let mut big = String::new();
    for i in 0..200 {
        big.push_str(&format!("let value_{i} = old_token_name;\n"));
    }
    fs::write(r.join("big.txt"), &big).unwrap();
    git(r, &["add", "big.txt"]);
    git(r, &["commit", "-m", "add big file"]);
    fs::write(
        r.join("big.txt"),
        big.replace("old_token_name", "new_token_name"),
    )
    .unwrap();
    git(r, &["add", "big.txt"]);
    git(r, &["commit", "-m", "rename token"]);

    let gem_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let gem_addr = gem_listener.local_addr().unwrap();
    let gem_server = thread::spawn(move || {
        for _ in 0..4 {
            let Ok((mut stream, _)) = gem_listener.accept() else {
                break;
            };
            let _ = read_http_request(&mut stream);
            let proposal = serde_json::json!({
                "mode": "replace",
                "script": "sed \"s/old_token_name/new_token_name/g\" big.txt > big.txt.tmp && mv big.txt.tmp big.txt",
                "hypothesis": "global token rename"
            });
            let body = serde_json::json!({
                "candidates": [{
                    "content": {
                        "parts": [{ "text": proposal.to_string() }]
                    }
                }],
                "usageMetadata": {
                    "promptTokenCount": 800,
                    "candidatesTokenCount": 120
                }
            })
            .to_string();
            write_http_json(&mut stream, &body);
        }
    });

    // git-mcs with --cost-report appends to the same shared JSONL file
    let mcs_out = Command::new(bin_git_mcs())
        .current_dir(r)
        .env("GEMINI_API_KEY", "test-key")
        .env("GEMINI_BASE_URL", format!("http://{gem_addr}"))
        .args([
            "derive",
            "HEAD",
            "--model",
            "gemini::gemini-2.5-flash",
            "--no-note",
            "--cost-report",
            shared_cost_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        mcs_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&mcs_out.stderr)
    );
    assert!(!String::from_utf8_lossy(&mcs_out.stdout).contains("AI Cost Report"));

    // git-mcs without --cost-report prints cost report to stdout
    let mcs_stdout = Command::new(bin_git_mcs())
        .current_dir(r)
        .env("GEMINI_API_KEY", "test-key")
        .env("GEMINI_BASE_URL", format!("http://{gem_addr}"))
        .args([
            "derive",
            "HEAD",
            "--model",
            "gemini::gemini-2.5-flash",
            "--no-note",
        ])
        .output()
        .unwrap();
    drop(gem_server);
    assert_eq!(mcs_stdout.status.code(), Some(0));
    let mcs_out_str = String::from_utf8_lossy(&mcs_stdout.stdout);
    assert!(
        mcs_out_str.contains("AI Cost Report (git-mcs):"),
        "expected cost report on stdout, got: {mcs_out_str}"
    );
    assert!(mcs_out_str.contains("gemini::gemini-2.5-flash"));

    // Verify shared JSONL file has 2 valid lines: one from git-chat, one from git-mcs
    let shared_text = fs::read_to_string(&shared_cost_file).unwrap();
    let shared_lines: Vec<&str> = shared_text.lines().collect();
    assert_eq!(shared_lines.len(), 2);

    let line0: serde_json::Value = serde_json::from_str(shared_lines[0]).unwrap();
    assert_eq!(line0["command"], "git-chat status");
    assert_eq!(line0["calls"], 1);
    assert_eq!(line0["input_tokens"], 500);
    assert_eq!(line0["output_tokens"], 100);
    assert_eq!(line0["models"][0]["provider"], "openai");

    let line1: serde_json::Value = serde_json::from_str(shared_lines[1]).unwrap();
    assert_eq!(line1["command"], "git-mcs");
    assert!(line1["calls"].as_u64().unwrap() >= 1);
    assert!(line1["input_tokens"].as_u64().unwrap() >= 800);
    assert!(line1["output_tokens"].as_u64().unwrap() >= 120);
    assert_eq!(line1["models"][0]["provider"], "gemini");
}
