import http from "node:http";
import { MCS_SED_SCRIPT, type MockLlmServer } from "../worktreeDemo.ts";

interface ToolDef {
  function?: { name?: string };
  name?: string;
}

function toolNamesFrom(body: any): Set<string> {
  const tools: ToolDef[] = Array.isArray(body?.tools) ? body.tools : [];
  return new Set(
    tools
      .map((t) => t?.function?.name ?? t?.name ?? "")
      .filter((n): n is string => Boolean(n)),
  );
}

/**
 * Starts a scenario-aware local OpenAI-compatible mock LLM server on 127.0.0.1:0.
 * Handles:
 *   - `git mcs` (no tools -> returns deterministic MCS sed script JSON)
 *   - `git chat review` (invokes review_start_session + review_add_comment)
 *   - `git chat log` (invokes git_log and summarizes)
 *   - `git chat diff` (invokes diff_stat and summarizes)
 *   - `git chat commit` (invokes commit tool with a clean conventional message)
 *   - `git chat mergetool` (lists conflicts and resolves cleanly)
 */
export async function startScenarioMockLlmServer(): Promise<MockLlmServer> {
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

      const toolNames = toolNamesFrom(body);
      const messages: any[] = Array.isArray(body?.messages)
        ? body.messages
        : [];
      const toolResults = messages.filter((m) => m?.role === "tool");

      let choice: any;

      if (toolNames.has("review_add_comment")) {
        // `git chat review`
        const hasAdded = toolResults.some((m) => {
          const c = String(m?.content ?? "");
          return (
            c.includes("AI Review:") ||
            c.includes("docs/scope-walkthrough.md")
          );
        });
        if (toolResults.length === 0) {
          const calls: any[] = [];
          if (toolNames.has("review_get_rubric")) {
            calls.push({
              id: `call_rubric_${requests}`,
              type: "function",
              function: { name: "review_get_rubric", arguments: "{}" },
            });
          }
          if (toolNames.has("git_show_commit")) {
            calls.push({
              id: `call_show_${requests}`,
              type: "function",
              function: {
                name: "git_show_commit",
                arguments: JSON.stringify({ rev: "HEAD", stat_only: true }),
              },
            });
          }
          calls.push({
            id: `call_start_${requests}`,
            type: "function",
            function: {
              name: "review_start_session",
              arguments: JSON.stringify({
                session: "ai-code-review",
                rev: "HEAD",
              }),
            },
          });
          choice = {
            index: 0,
            message: { role: "assistant", content: null, tool_calls: calls },
            finish_reason: "tool_calls",
          };
        } else if (!hasAdded) {
          choice = {
            index: 0,
            message: {
              role: "assistant",
              content: null,
              tool_calls: [
                {
                  id: `call_c1_${requests}`,
                  type: "function",
                  function: {
                    name: "review_add_comment",
                    arguments: JSON.stringify({
                      session: "ai-code-review",
                      rev: "HEAD",
                      path: "README.md",
                      start_line: 1,
                      end_line: 3,
                      body: "AI Review: Documentation branding is consistent; consider linking the Reviews tab in the overview.",
                    }),
                  },
                },
                {
                  id: `call_c2_${requests}`,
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
                "Completed code review session `ai-code-review` on `HEAD` against the repository rubric and attached 2 inline comments (`README.md` and `docs/scope-walkthrough.md`). Open the **Reviews** tab to browse them.",
            },
            finish_reason: "stop",
          };
        }
      } else if (toolNames.has("mergetool_list") || toolNames.has("mergetool_resolve")) {
        // `git chat mergetool`
        const hasResolved = toolResults.some((m) =>
          String(m?.content ?? "").includes("Resolved"),
        );
        if (toolResults.length === 0 && toolNames.has("mergetool_list")) {
          choice = {
            index: 0,
            message: {
              role: "assistant",
              content: null,
              tool_calls: [
                {
                  id: `call_mt_list_${requests}`,
                  type: "function",
                  function: { name: "mergetool_list", arguments: "{}" },
                },
              ],
            },
            finish_reason: "tool_calls",
          };
        } else if (!hasResolved && toolNames.has("mergetool_resolve")) {
          choice = {
            index: 0,
            message: {
              role: "assistant",
              content: null,
              tool_calls: [
                {
                  id: `call_mt_resolve_${requests}`,
                  type: "function",
                  function: {
                    name: "mergetool_resolve",
                    arguments: JSON.stringify({
                      path: "config/demo.toml",
                      content:
                        "[demo]\nmode = \"unified\"\nport = 7878\nretries = 3\n",
                      stage: true,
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
                "Resolved the merge conflict in `config/demo.toml` by combining both branch settings (`mode = \"unified\"`, `port = 7878`, `retries = 3`) and staged the resolution.",
            },
            finish_reason: "stop",
          };
        }
      } else if (toolNames.has("commit")) {
        // `git chat commit`
        const hasCommitted = toolResults.length > 0;
        if (!hasCommitted) {
          choice = {
            index: 0,
            message: {
              role: "assistant",
              content: null,
              tool_calls: [
                {
                  id: `call_commit_${requests}`,
                  type: "function",
                  function: {
                    name: "commit",
                    arguments: JSON.stringify({
                      message:
                        "docs: add release checklist notes for git-scope demo",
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
                "Generated conventional commit message: `docs: add release checklist notes for git-scope demo`.",
            },
            finish_reason: "stop",
          };
        }
      } else if (toolNames.has("diff_stat")) {
        // `git chat diff`
        if (toolResults.length === 0) {
          choice = {
            index: 0,
            message: {
              role: "assistant",
              content: null,
              tool_calls: [
                {
                  id: `call_diff_stat_${requests}`,
                  type: "function",
                  function: { name: "diff_stat", arguments: "{}" },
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
                "Diff summary: the branch adds `docs/scope-walkthrough.md`, `config/demo.toml`, and `src/demo_telemetry.rs` with low risk and clean separation of concerns.",
            },
            finish_reason: "stop",
          };
        }
      } else if (toolNames.has("git_log")) {
        // `git chat log`
        if (toolResults.length === 0) {
          choice = {
            index: 0,
            message: {
              role: "assistant",
              content: null,
              tool_calls: [
                {
                  id: `call_log_${requests}`,
                  type: "function",
                  function: {
                    name: "git_log",
                    arguments: JSON.stringify({ max_count: 5 }),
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
                "Telemetry (`src/demo_telemetry.rs`) was introduced alongside the GitScope case study walkthrough and demo configuration on the `demo/scope-case-study` branch.",
            },
            finish_reason: "stop",
          };
        }
      } else if (toolNames.size > 0) {
        // Generic tool-enabled fallback
        choice = {
          index: 0,
          message: {
            role: "assistant",
            content:
              "Inspected the repository using MCP tools and completed the requested check.",
          },
          finish_reason: "stop",
        };
      } else {
        // `git mcs` synthesis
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
        choice = {
          index: 0,
          message: {
            role: "assistant",
            content: JSON.stringify(proposal),
          },
          finish_reason: "stop",
        };
      }

      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(
        JSON.stringify({
          id: `chatcmpl-demo-${requests}`,
          object: "chat.completion",
          created: Math.floor(Date.now() / 1000),
          model: body?.model ?? "demo-model",
          choices: [choice],
          usage: {
            prompt_tokens: 120,
            completion_tokens: 80,
            total_tokens: 200,
          },
        }),
      );
    });
  });

  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => resolve());
  });

  const address = server.address();
  if (!address || typeof address === "string") {
    throw new Error("Failed to resolve mock LLM server port");
  }

  return {
    baseUrl: `http://127.0.0.1:${address.port}`,
    get requests() {
      return requests;
    },
    stop: async () => {
      await new Promise<void>((resolve) => server.close(() => resolve()));
    },
  };
}
