# `git-chat` (`git chat`)

`git-chat` is an interactive, MCP-powered Git wrapper that pairs an LLM assistant with scoped read/write Git tool servers—or forwards directly to `git`, `git untangle`, `git mcs`, and `git review`.

---

## Synopsis

```bash
# Interactive MCP-backed sessions
git chat [CHAT_OPTIONS]
git chat [CHAT_OPTIONS] log [GIT_LOG_ARGS...]
git chat [CHAT_OPTIONS] diff [GIT_DIFF_ARGS...]
git chat [CHAT_OPTIONS] mergetool [PATHS...]
git chat [CHAT_OPTIONS] commit [GIT_COMMIT_ARGS...]
git chat [CHAT_OPTIONS] review [REVIEW_OPTIONS] [[BASE] TARGET | BASE..TARGET] [-- <PATHS>...]
git chat [CHAT_OPTIONS] <git-command> [GIT_ARGS...]

# Dispatched suite commands
git chat untangle [OPTIONS] [REVISION_OR_RANGE] [-- <PATHSPECS>...]
git chat mcs [SUBCOMMAND] [OPTIONS]

# Standalone MCP stdio servers (JSON-RPC 2.0)
git chat --mcp-git-server [--repo <DIR>]
git chat --mcp-log-server [--repo <DIR>]
git chat --mcp-diff-server [--repo <DIR>] [-- <DIFF_ARGS...>]
git chat --mcp-mergetool-server [--repo <DIR>]

# Utility modes
git chat --generate-manpage
git chat --help | help-chat | --version
```

---

## Description

`git-chat` operates in four distinct modes depending on the first non-option subcommand:

1. **General MCP Git Session (`git chat`)**: With no subcommand, opens an interactive chat session connected to `--mcp-git-server` (`git_run` tool) for dispatching Git commands directly.
2. **Specialized MCP Sessions (`log`, `diff`, `mergetool`)**:
   - `log`: Connects to an MCP revision-history server with 10 tools (`git_log`, `git_show_commit`, `git_search_commits`, `git_diff_revisions`, `git_file_history`, `git_blame`, `git_list_refs`, `git_show_file`, `git_commit_ancestry`, `git_list_notes`, `git_show_notes`).
   - `diff`: Pre-feeds a volume-limited diff overview and connects to a scoped MCP diff server (`git_diff_stat`, `git_diff_patch`, `git_diff_search`, `git_diff_show_file`, `git_diff_commits`, `git_show_commit`, `git_file_history`, `git_blame`).
   - `mergetool`: Connects to an MCP merge-conflict server (`git_list_conflicts`, `git_inspect_conflict`, `git_show_conflict_stage`, `git_conflict_diff`, `git_resolve_file`, `git_choose_side`, `git_mark_resolved`, `git_merge_status`).
3. **Auto-Commit (`git chat commit`)**: Starts an automated MCP-interactive session seeded with only the file change list (`--name-status` and `--stat`, not full patches) so the LLM can examine each changed file's patch and baseline code via MCP tools (`git_diff_patch`, `git_diff_show_file`, `git_show_file`, etc.) and call the `commit` MCP tool when ready. Supports `-a`/`--all`, `--amend`, `--dry-run`, and `--allow-empty`.
4. **Auto-Review (`git chat review`)**: Creates a new review session for `HEAD` vs `HEAD^1` (both overridable via `--rev`/`--head`, `--base`, or positional range args) using an automated MCP-interactive session seeded with only the commit metadata and file change list. Warns if the working tree is not clean, lets the LLM fetch old/new/patch contents of any file via MCP, and attaches inline commit comments via `review_add_comment`.
5. **Captured Arbitrary Git Command (`git chat <git-command>`)**: Executes `git <git-command> ...`, echoes stdout/stderr directly, and opens an interactive chat session seeded with up to `--max-bytes` bytes of captured output. Pass `--no-chat` (or `--no-llm`) to run `<git-command>` without starting chat.
6. **Suite Dispatch (`untangle`, `mcs`)**: Forwards directly to `git-untangle` or `git-mcs`.

Inside interactive sessions, type `/tools` to list available MCP tools, `/tool <name> [json]` to invoke a tool manually, or `/quit` / `/exit` to leave.

---

## Subcommands

| Subcommand      | Aliases | Purpose                                                                     |
| --------------- | ------- | --------------------------------------------------------------------------- |
| _(none)_        | `—`     | General interactive Git chat backed by `git_run` MCP tool.                  |
| `log`           | `—`     | Interactive chat over revision history, blame, refs, and Git notes via MCP. |
| `diff`          | `—`     | Interactive chat over a scoped diff with volume-limited overview via MCP.   |
| `mergetool`     | `—`     | Interactive 3-way merge conflict inspection and resolution via MCP.         |
| `commit`        | `—`     | Autogenerate a commit message from staged changes via MCP and commit.       |
| `review`        | `—`     | Create a new code review of `HEAD` vs `HEAD^1` (overridable) via MCP.       |
| `untangle`      | `—`     | Forward to [`git-untangle`](git-untangle.md).                               |
| `mcs`           | `—`     | Forward to [`git-mcs`](git-mcs.md).                                         |
| `<git-command>` | `—`     | Run any Git command, capture output up to `--max-bytes`, and start chat.    |

### `commit`

```bash
git chat [CHAT_OPTIONS] commit [-a|--all] [--amend] [--dry-run] [--allow-empty] [GIT_COMMIT_ARGS...]
```

Seeds an automated MCP-interactive LLM session with the file change list (`--name-status` and `--stat`, without full patches) for staged changes (or working tree with `-a`/`--all`, or `HEAD~1` with `--amend`), optionally guided by `-p`/`--prompt`. The LLM uses MCP tools to inspect individual file patches and baseline code, then calls the `commit` MCP tool with its description. Invokes `git commit` with any remaining `GIT_COMMIT_ARGS` (or prints the generated message without committing when `--dry-run` is passed).

### `review`

```bash
git chat [CHAT_OPTIONS] review [-s|--session <NAME>] [-r|--rev|--head <REV>] [-b|--base <REV>] [--full|--tree] [--rubric <TEXT>] [-p|--prompt <TEXT>] [--author <NAME>] [[BASE] TARGET | BASE..TARGET | BASE...TARGET] [-- <PATHSPECS>...]
```

Creates a new review session (auto-named `review-<short-oid>` unless `-s`/`--session` is provided) comparing `HEAD` against `HEAD^1` by default (both overridable via flags or positional arguments), or pass `--full` (aliases: `--tree`, `--all-files`, `--snapshot`) to review the **total code** in `<TARGET>` without focusing on a diff. Warns if the working tree is not clean since review annotations are attached to the committed revision. Seeds an automated MCP-interactive LLM session with only the commit metadata and file list (`--name-status`/`--stat` for diff mode, or `git ls-tree` file listing for `--full` mode), giving the LLM MCP tools to inspect files (`git_diff_patch`, `git_diff_show_file`, `git_show_file`, or `git_list_files` and `git_grep_files` in `--full` mode) and attach inline commit comments (`review_add_comment`, `review_list_comments`, `review_update_comment`, `review_delete_comment`).

---

## Options & Arguments

Place `CHAT_OPTIONS` **before** `<git-command>` so subsequent arguments pass through untouched to `git`.

### Chat Options

| Flag                          | Argument       | Default | Description                                                                                                                                      |
| ----------------------------- | -------------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------ |
| `-m`, `--model`               | `PROVIDER::ID` | `—`     | Provider-qualified LLM identifier (e.g., `anthropic::claude-sonnet-4-5`).                                                                        |
| `--max-bytes`                 | `N`            | `20480` | Max bytes of captured Git output sent to chat context (clamped to `512..=2000000`).                                                              |
| `-p`, `--prompt`              | `QUESTION`     | `—`     | Initial question to ask (or per-invocation commit/review guidance).                                                                              |
| `--commit-prompt`             | `TEXT`         | `—`     | Direct `git chat commit` description style (overrides `untangle.commitPrompt` / `chat.commitPrompt`; also accepted after `commit`).              |
| `--review-rubric`, `--rubric` | `TEXT`         | `—`     | Focus rubric for `git chat review` (overrides `untangle.reviewRubric` / `review.rubric`; alias `--review-prompt`; also accepted after `review`). |
| `--one-shot`                  | `—`            | `false` | Exit immediately after answering `--prompt`.                                                                                                     |
| `--no-chat`, `--no-llm`       | `—`            | `false` | Run `<git-command>` directly without starting an interactive chat session.                                                                       |
| `--record-llm`                | `PATH`         | `—`     | Record chat turns to a JSONL cassette file.                                                                                                      |
| `--replay-llm`                | `PATH`         | `—`     | Replay chat turns offline from a JSONL cassette file.                                                                                            |

### MCP Server & Utility Flags

| Flag                        | Argument | Default | Description                                                                           |
| --------------------------- | -------- | ------- | ------------------------------------------------------------------------------------- |
| `--mcp-git-server`          | `—`      | `—`     | Run the `git_run` MCP JSON-RPC 2.0 server over stdio.                                 |
| `--mcp-log-server`          | `—`      | `—`     | Run the revision-history MCP JSON-RPC 2.0 server over stdio.                          |
| `--mcp-diff-server`         | `—`      | `—`     | Run the scoped diff MCP JSON-RPC 2.0 server over stdio (accepts `-- <DIFF_ARGS...>`). |
| `--mcp-mergetool-server`    | `—`      | `—`     | Run the merge-conflict MCP JSON-RPC 2.0 server over stdio.                            |
| `-C`, `--repo`              | `DIR`    | `.`     | Repository directory for `--mcp-*-server` modes.                                      |
| `--generate-manpage`        | `—`      | `—`     | Print roff manpage (`git-chat.1`) to stdout and exit.                                 |
| `-h`, `--help`, `help-chat` | `—`      | `—`     | Print `git-chat` usage summary and exit.                                              |
| `-V`, `--version`           | `—`      | `—`     | Print version and exit.                                                               |

---

## Configuration & Environment

### Configuration Precedence

1. CLI flags (`--model`, `--max-bytes`, `--commit-prompt`, `--review-rubric`/`--rubric`, ...)
2. Repository `.git/config` (`untangle.model`, `untangle.useLlm`, `untangle.chatMaxBytes`, `untangle.commitPrompt` / `chat.commitPrompt`, `untangle.reviewRubric` / `untangle.reviewPrompt` / `review.rubric` / `review.prompt`)
3. User global `~/.gitconfig` (same keys)
4. XDG config (`$XDG_CONFIG_HOME/git-untangle/config.toml`: `model`, `use_llm`, `chat_max_bytes`, `commit_prompt`, `review_rubric` / `review_prompt`)
5. Environment variables (`GIT_CHAT_MAX_BYTES`, `GIT_CHAT_COMMIT_PROMPT`, `GIT_CHAT_REVIEW_RUBRIC` / `GIT_CHAT_REVIEW_PROMPT`)
6. Built-in defaults (`20480` bytes)

### Environment Variables

| Variable                                              | Purpose                                                                                         |
| ----------------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| `GIT_CHAT_MAX_BYTES`                                  | Default `--max-bytes` limit when not set in Git/XDG config or CLI (clamped to `512..=2000000`). |
| `ANTHROPIC_API_KEY`, `ANTHROPIC_BASE_URL`             | Anthropic provider credentials and optional base URL.                                           |
| `GEMINI_API_KEY`, `GOOGLE_API_KEY`, `GEMINI_BASE_URL` | Google Gemini credentials and optional base URL.                                                |
| `OPENAI_API_KEY`, `OPENAI_BASE_URL`                   | OpenAI credentials and optional base URL.                                                       |
| `OPENROUTER_API_KEY`, `OPENROUTER_BASE_URL`           | OpenRouter credentials and optional base URL.                                                   |
| `OLLAMA_HOST`                                         | Local Ollama endpoint.                                                                          |
| `XDG_CONFIG_HOME`                                     | Overrides base directory for `git-untangle/config.toml`.                                        |

---

## Outputs, Side Effects & Storage

- **Interactive & One-Shot Chat**: Streams responses to stdout; diagnostics/prompts go to stderr.
- **MCP Tool Limits**: Interactive MCP tool loops are capped at `12` tool-calling rounds per turn (`MAX_MCP_TOOL_ROUNDS`).
- **`mergetool` Mode**: Can modify working tree files and stage resolutions in the Git index when `git_resolve_file`, `git_choose_side`, or `git_mark_resolved` are invoked.
- **`commit` Mode**: Creates a Git commit in the repository unless `--dry-run` is passed.
- **Cassettes**: `--record-llm <PATH>` writes JSONL turn records to `<PATH>`.

---

## Exit Codes

| Code | Constant               | Meaning                                                                                         |
| ---- | ---------------------- | ----------------------------------------------------------------------------------------------- |
| `0`  | `EXIT_OK`              | Success (including `--help`, `--version`, `--generate-manpage`).                                |
| `2`  | `EXIT_USAGE_OR_CONFIG` | Invalid CLI flag, missing option value, or invalid `--max-bytes`.                               |
| `3`  | `EXIT_PRECONDITION`    | Git execution failure, missing staged changes for `commit`, or MCP server initialization error. |

_(When dispatching to `untangle`, `mcs`, or `review`, returns that command's exit code.)_

---

## Examples

```bash
# General interactive Git chat
git chat --model anthropic::claude-sonnet-4-5

# Ask a one-shot question about revision history
git chat --model anthropic::claude-sonnet-4-5 -p "When was auth added?" --one-shot log

# Chat about a scoped diff
git chat --model anthropic::claude-sonnet-4-5 diff main..HEAD -- src/

# Resolve merge conflicts interactively
git chat --model anthropic::claude-sonnet-4-5 mergetool

# Autogenerate a commit message from staged changes (dry-run first)
git chat --model anthropic::claude-sonnet-4-5 commit --dry-run
git chat --model anthropic::claude-sonnet-4-5 commit

# Run any git command with captured output (no chat)
git chat --no-chat status -sb

# Start the scoped diff MCP server for an external MCP client
git chat --mcp-diff-server --repo . -- main..HEAD -- src/
```

---

## See Also

- [README](../../README.md)
- [Command Documentation Standard](../COMMAND_DOC_STANDARD.md)
- [`git-untangle`](git-untangle.md) · [`git-mcs`](git-mcs.md) · [`git-review`](git-review.md)
