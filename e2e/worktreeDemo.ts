import { execFileSync, spawn, type ChildProcess } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";

export const REPO_ROOT = path.resolve(import.meta.dirname, "..");

export const SED_TARGET_FILES = [
  "README.md",
  "design.md",
  "MCS-plan.md",
  "TOOL-README.md",
  "docs/commands/git-chat.md",
  "docs/commands/git-mcs.md",
  "docs/commands/git-review.md",
  "docs/commands/git-untangle.md",
] as const;

export const MCS_SED_SCRIPT =
  'for f in README.md design.md MCS-plan.md TOOL-README.md docs/commands/*.md; do sed "s/git-untangle/git-untangle-suite/g" "$f" > "$f.tmp" && mv "$f.tmp" "$f"; done';

export interface DemoWorktree {
  tempRoot: string;
  cloneDir: string;
  worktreeDir: string;
  branch: string;
  baseOid: string;
  tangledOid: string;
  sedRefactorOid: string;
  cleanup: () => void;
}

export interface RunningScopeServer {
  url: string;
  process: ChildProcess;
  logs: string[];
  stop: () => Promise<void>;
}

export interface MockLlmServer {
  baseUrl: string;
  requests: number;
  stop: () => Promise<void>;
}

function git(cwd: string, args: string[]): string {
  return execFileSync("git", ["-C", cwd, ...args], {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  }).trim();
}

export function resolveBinDir(): string {
  if (process.env.GIT_UNTANGLE_BIN_DIR) {
    const dir = path.resolve(process.env.GIT_UNTANGLE_BIN_DIR);
    if (existsSync(path.join(dir, "git-scope"))) {
      return dir;
    }
    throw new Error(`GIT_UNTANGLE_BIN_DIR does not contain git-scope: ${dir}`);
  }

  for (const profile of ["debug", "release"]) {
    const candidate = path.join(REPO_ROOT, "target", profile);
    if (
      existsSync(path.join(candidate, "git-scope")) &&
      existsSync(path.join(candidate, "git-untangle")) &&
      existsSync(path.join(candidate, "git-mcs")) &&
      existsSync(path.join(candidate, "git-review"))
    ) {
      return candidate;
    }
  }

  throw new Error(
    `Could not find built git-* binaries under ${path.join(REPO_ROOT, "target")}. ` +
      `Run \`(cd gitscope && npm run build:server) && cargo build --bins\` first.`,
  );
}

/**
 * Prepares an isolated linked git worktree of this repository with two
 * case-study commits:
 *   1. A tangled multi-concern commit (for `git untangle`)
 *   2. A `sed`-generated bulk rename commit + small hand-edited note (for `git mcs` & `git mcs split`)
 */
export function prepareDemoWorktree(): DemoWorktree {
  const tempRoot = mkdtempSync(path.join(os.tmpdir(), "git-scope-demo-"));
  const cloneDir = path.join(tempRoot, "repo.git");
  const worktreeDir = path.join(tempRoot, "worktree");
  const branch = "demo/scope-case-study";

  // Use a local shared bare clone + linked worktree so we exercise real
  // `git worktree` semantics on this repository without mutating the main
  // repository's refs, notes, replace refs, or config.
  execFileSync(
    "git",
    ["clone", "--bare", "--shared", "--quiet", REPO_ROOT, cloneDir],
    { stdio: ["ignore", "pipe", "pipe"] },
  );

  git(cloneDir, ["worktree", "add", "-b", branch, worktreeDir, "HEAD"]);
  git(worktreeDir, ["config", "user.name", "GitScope Demo"]);
  git(worktreeDir, ["config", "user.email", "demo@git-untangle.local"]);

  const baseOid = git(worktreeDir, ["rev-parse", "HEAD"]);

  // --- Commit 1: Tangled multi-concern commit (3 independent concerns) ---
  mkdirSync(path.join(worktreeDir, "docs", "examples"), { recursive: true });
  writeFileSync(
    path.join(worktreeDir, "docs", "scope-walkthrough.md"),
    [
      "# GitScope Case Study Walkthrough",
      "",
      "This document records the interactive `git scope` demo workflow:",
      "",
      "1. Decompose a tangled commit with `git untangle`.",
      "2. Compress a mechanical `sed` refactor with `git mcs`.",
      "3. Split scripted vs. hand-edited changes with `git mcs split`.",
      "4. Attach span-anchored code review comments with `git review`.",
      "",
    ].join("\n"),
    "utf8",
  );

  writeFileSync(
    path.join(worktreeDir, "docs", "examples", "scope-demo.toml"),
    [
      "# Example configuration for git-untangle + git-scope workflows",
      "[untangle]",
      "similarity = 0.5",
      "mechanical_placement = \"first\"",
      "",
      "[mcs]",
      "metric = \"bytes\"",
      "max_iterations = 4",
      "",
    ].join("\n"),
    "utf8",
  );

  writeFileSync(
    path.join(
      worktreeDir,
      "crates",
      "commit-untangle-core",
      "src",
      "demo_telemetry.rs",
    ),
    [
      "//! Standalone helper metrics used by the git-scope Playwright case study.",
      "",
      "pub struct DemoCompressionSummary {",
      "    pub baseline_bytes: usize,",
      "    pub compressed_bytes: usize,",
      "}",
      "",
      "impl DemoCompressionSummary {",
      "    pub fn savings_ratio(&self) -> f64 {",
      "        if self.baseline_bytes == 0 {",
      "            return 0.0;",
      "        }",
      "        1.0 - (self.compressed_bytes as f64 / self.baseline_bytes as f64)",
      "    }",
      "}",
      "",
    ].join("\n"),
    "utf8",
  );

  git(worktreeDir, ["add", "-A"]);
  git(worktreeDir, [
    "commit",
    "-q",
    "-m",
    "Tangled: add scope guide, demo config, and telemetry helper",
  ]);
  const tangledOid = git(worktreeDir, ["rev-parse", "HEAD"]);

  // --- Commit 2: sed-generated bulk refactor + 1 small manual exception ---
  execFileSync("sh", ["-c", MCS_SED_SCRIPT], {
    cwd: worktreeDir,
    stdio: ["ignore", "pipe", "pipe"],
  });

  // Add a small hand-edited note so `git mcs` produces both a compressing body
  // and a minimal residual that `git mcs split` cleanly separates.
  const readmePath = path.join(worktreeDir, "README.md");
  const updatedReadme =
    readFileSync(readmePath, "utf8") +
    "\n<!-- Hand-edited note: verified suite branding migration in worktree demo -->\n";
  writeFileSync(readmePath, updatedReadme, "utf8");

  git(worktreeDir, ["add", "-A"]);
  git(worktreeDir, [
    "commit",
    "-q",
    "-m",
    "Bulk rename git-untangle to git-untangle-suite across docs",
  ]);
  const sedRefactorOid = git(worktreeDir, ["rev-parse", "HEAD"]);

  return {
    tempRoot,
    cloneDir,
    worktreeDir,
    branch,
    baseOid,
    tangledOid,
    sedRefactorOid,
    cleanup: () => {
      try {
        git(cloneDir, ["worktree", "remove", "--force", worktreeDir]);
      } catch {
        // Ignore cleanup errors if already removed
      }
      rmSync(tempRoot, { recursive: true, force: true });
    },
  };
}

/**
 * Starts a tiny local OpenAI-compatible mock server on 127.0.0.1:0 so
 * `git mcs HEAD --model openai::demo-mcs` exercises the real MCS sandbox,
 * MDL scoring, tree-equivalence verification, and Git notes storage offline.
 */
export async function startMockMcsLlmServer(): Promise<MockLlmServer> {
  let requests = 0;
  let mcsRequests = 0;

  const server = http.createServer((req, res) => {
    if (req.method !== "POST" || !req.url?.endsWith("/v1/chat/completions")) {
      res.writeHead(404, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ error: "not found" }));
      return;
    }

    const chunks: Buffer[] = [];
    req.on("data", (chunk) => chunks.push(chunk));
    req.on("end", () => {
      requests += 1;
      let body: any = {};
      try {
        body = JSON.parse(Buffer.concat(chunks).toString("utf8"));
      } catch {
        body = {};
      }

      const hasTools = Array.isArray(body?.tools) && body.tools.length > 0;
      if (hasTools) {
        const messages: any[] = Array.isArray(body?.messages)
          ? body.messages
          : [];
        const toolResults = messages.filter((m) => m?.role === "tool");
        const hasAddedComments = toolResults.some((m) => {
          const content = String(m?.content ?? "");
          return (
            content.includes("AI Review:") ||
            content.includes("docs/scope-walkthrough.md")
          );
        });

        let choice: any;
        if (toolResults.length === 0) {
          choice = {
            index: 0,
            message: {
              role: "assistant",
              content: null,
              tool_calls: [
                {
                  id: `call_show_${requests}`,
                  type: "function",
                  function: {
                    name: "git_show_commit",
                    arguments: JSON.stringify({ rev: "HEAD", stat_only: true }),
                  },
                },
                {
                  id: `call_start_${requests}`,
                  type: "function",
                  function: {
                    name: "review_start_session",
                    arguments: JSON.stringify({
                      session: "ai-code-review",
                      rev: "HEAD",
                    }),
                  },
                },
              ],
            },
            finish_reason: "tool_calls",
          };
        } else if (!hasAddedComments) {
          choice = {
            index: 0,
            message: {
              role: "assistant",
              content: null,
              tool_calls: [
                {
                  id: `call_comment1_${requests}`,
                  type: "function",
                  function: {
                    name: "review_add_comment",
                    arguments: JSON.stringify({
                      session: "ai-code-review",
                      rev: "HEAD",
                      path: "README.md",
                      start_line: 1,
                      end_line: 3,
                      body: "AI Review: Documentation suite branding is consistent; consider linking the Reviews tab in the overview.",
                    }),
                  },
                },
                {
                  id: `call_comment2_${requests}`,
                  type: "function",
                  function: {
                    name: "review_add_comment",
                    arguments: JSON.stringify({
                      session: "ai-code-review",
                      rev: "HEAD",
                      path: "docs/scope-walkthrough.md",
                      start_line: 1,
                      end_line: 4,
                      body: "AI Review: Walkthrough clearly demonstrates untangle and MCS workflows; keep CLI flags synced with docs.",
                    }),
                  },
                },
              ],
            },
            finish_reason: "tool_calls",
          };
        } else {
          choice = {
            index: 0,
            message: {
              role: "assistant",
              content:
                "Completed code review of `HEAD` and saved 2 inline comments in review session `ai-code-review`:\n\n" +
                "1. **`README.md` (L1–L3)**: Confirmed suite branding consistency and suggested linking the Reviews tab.\n" +
                "2. **`docs/scope-walkthrough.md` (L1–L4)**: Verified walkthrough clarity and noted keeping CLI flags synced.\n\n" +
                "Open the **Reviews** tab to browse, filter, edit, or recollect these findings.",
            },
            finish_reason: "stop",
          };
        }

        const payload = {
          id: `chatcmpl-review-${requests}`,
          object: "chat.completion",
          created: Math.floor(Date.now() / 1000),
          model: body?.model || "demo-mcs",
          choices: [choice],
        };

        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(JSON.stringify(payload));
        return;
      }

      mcsRequests += 1;
      const proposal =
        mcsRequests === 1
          ? {
              mode: "replace",
              script: MCS_SED_SCRIPT,
              hypothesis:
                "Mechanically rename git-untangle to git-untangle-suite across markdown documentation files using sed",
            }
          : {
              mode: "done",
              script: "",
              hypothesis:
                "Only the single hand-edited HTML comment in README.md remains in the residual",
            };

      const payload = {
        id: `chatcmpl-demo-${requests}`,
        object: "chat.completion",
        created: Math.floor(Date.now() / 1000),
        model: "demo-mcs",
        choices: [
          {
            index: 0,
            message: {
              role: "assistant",
              content: JSON.stringify(proposal),
            },
            finish_reason: "stop",
          },
        ],
      };

      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(JSON.stringify(payload));
    });
  });

  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => resolve());
  });

  const addr = server.address();
  if (!addr || typeof addr === "string") {
    throw new Error("Failed to bind mock LLM server");
  }

  return {
    baseUrl: `http://127.0.0.1:${addr.port}`,
    get requests() {
      return requests;
    },
    stop: () =>
      new Promise<void>((resolve) => {
        server.close(() => resolve());
      }),
  };
}

/**
 * Spawns `git-scope` against the prepared worktree with the compiled `git-*`
 * binaries on `PATH`, waits for the bound URL, and returns a handle to stop it.
 */
export async function startGitScope(options: {
  worktreeDir: string;
  binDir: string;
  extraEnv?: Record<string, string>;
}): Promise<RunningScopeServer> {
  const { worktreeDir, binDir, extraEnv } = options;
  const gitScopeBin = path.join(binDir, "git-scope");
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    PATH: `${binDir}${path.delimiter}${process.env.PATH ?? ""}`,
    ...extraEnv,
  };

  const child = spawn(
    gitScopeBin,
    ["--repo", worktreeDir, "--host", "127.0.0.1", "--port", "0", "--no-open"],
    {
      cwd: worktreeDir,
      env,
      stdio: ["ignore", "pipe", "pipe"],
    },
  );

  const logs: string[] = [];

  const url = await new Promise<string>((resolve, reject) => {
    const timer = setTimeout(() => {
      reject(
        new Error(
          `Timed out waiting for git-scope startup URL. Logs:\n${logs.join("")}`,
        ),
      );
    }, 15000);

    let buffer = "";
    const onData = (chunk: Buffer) => {
      const text = chunk.toString("utf8");
      logs.push(text);
      buffer += text;
      const match = buffer.match(/URL:\s*(http:\/\/[^\s]+)/);
      if (match) {
        clearTimeout(timer);
        resolve(match[1]);
      }
    };

    child.stdout?.on("data", onData);
    child.stderr?.on("data", onData);
    child.once("exit", (code) => {
      clearTimeout(timer);
      reject(
        new Error(
          `git-scope exited prematurely with code ${code}. Logs:\n${logs.join("")}`,
        ),
      );
    });
  });

  return {
    url,
    process: child,
    logs,
    stop: async () => {
      if (child.exitCode !== null) return;
      child.kill("SIGTERM");
      await new Promise<void>((resolve) => {
        const timer = setTimeout(() => {
          child.kill("SIGKILL");
          resolve();
        }, 5000);
        child.once("exit", () => {
          clearTimeout(timer);
          resolve();
        });
      });
    },
  };
}
