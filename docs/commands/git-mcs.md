# `git-mcs` (`git mcs`)

`git-mcs` derives, verifies, inspects, applies, and manages **Minimum Change Scripts (MCS)**—compact, reproducible shell scripts paired with an exact heredoc residual—stored natively in Git notes (`refs/notes/mcs`) under a Minimum Description Length (MDL) objective.

---

## Synopsis

```bash
git mcs [GLOBAL_OPTIONS] [derive] [DERIVE_OPTIONS] [REVISION_OR_RANGE] [-- <PATHSPECS>...]
git mcs [GLOBAL_OPTIONS] show [SHOW_OPTIONS] [REV]
git mcs [GLOBAL_OPTIONS] verify [VERIFY_OPTIONS] [REV] [-- <PATHSPECS>...]
git mcs [GLOBAL_OPTIONS] apply [APPLY_OPTIONS] [REV]
git mcs [GLOBAL_OPTIONS] list [--json]
git mcs [GLOBAL_OPTIONS] split [SPLIT_OPTIONS] [REV] [-- <PATHSPECS>...]
git mcs [GLOBAL_OPTIONS] rm [REV]

# Utility modes
git mcs --generate-completions <bash|zsh|fish|powershell>
git mcs --generate-manpage
git mcs --help | --version
```

_(When no subcommand is given, `git mcs` defaults to `derive`.)_

---

## Description

A Minimum Change Script decomposes a commit's `base_tree -> tip_tree` transformation into two parts:

1. **Script Body (`# --- MCS BODY ---`)**: A deterministic shell script (e.g., `sed`, `awk`, `ast-grep`, `jq`) that performs the bulk/mechanical edit inside a restricted-`PATH` `ToolSandbox`.
2. **Residual (`# --- MCS RESIDUAL ---`)**: A deterministic heredoc payload for any remaining file creations, deletions, or edits not covered by the script body.

During `derive`, `git-mcs` iteratively proposes script bodies via an LLM (bounded by `--max-iterations` and `--max-stalls`), evaluates each candidate in an isolated worktree against the MDL metric (`--metric bytes|lines`), enforces exact `tip_tree` equivalence, and stores the best script as a Git note at `refs/notes/mcs` (unless `--no-note` is set). Running with `--no-llm` emits a deterministic baseline residual script.

When processing more than `10` commits (e.g., via `-n inf` or `--all`), `git mcs` prompts for confirmation unless `-y` / `--yes` is passed.

---

## Subcommands

| Subcommand           | Aliases | Purpose                                                                                         |
| -------------------- | ------- | ----------------------------------------------------------------------------------------------- |
| `derive` _(default)_ | `—`     | Derive, verify, and store an MCS note for a commit, range, `-n N`, or `--all`.                  |
| `show`               | `—`     | Display the stored MCS note, script body, residual, or compression stats for a revision.        |
| `verify`             | `—`     | Re-execute and verify stored MCS notes against their recorded tip trees (optionally `--prune`). |
| `apply`              | `—`     | Execute a stored MCS script in the current working tree (or `--body-only`).                     |
| `list`               | `—`     | List all commits that have stored MCS notes.                                                    |
| `split`              | `—`     | Explode commits with MCS notes into `mcs:body` + `mcs:residual` commits via `git replace`.      |
| `rm`                 | `—`     | Remove the stored MCS note from a revision.                                                     |

### `derive` (Default)

```bash
git mcs [derive] [OPTIONS] [REVISION_OR_RANGE] [-- <PATHSPECS>...]
```

Derives an MCS for `REVISION_OR_RANGE` (default `HEAD`), `--base <REV>`, `-n <N|inf>`, or `--all`. Convenience flags `--verify`, `--prune`, and `--split` on `derive` delegate to batch verification/pruning/splitting workflows.

### `show`

```bash
git mcs show [REV] [--body-only | --residual-only] [--stats] [--json]
```

Displays the MCS note attached to `REV` (default `HEAD`).

### `verify`

```bash
git mcs verify [REV] [-n <N|inf>] [--all] [--prune] [--min-savings-bytes <B>] [--min-compression-percent <P>] [--allow-tool <TOOL>] [--timeout <SECS>] [--json] [-q] [-- <PATHSPECS>...]
```

Re-runs stored MCS notes in an isolated worktree and verifies exact `tip_tree` equivalence. With `--prune`, deletes notes that are invalid or fail the compression thresholds (`--min-savings-bytes`, `--min-compression-percent`).

### `apply`

```bash
git mcs apply [REV] [--body-only] [--allow-tool <TOOL>] [--allow-dirty] [--dry-run] [--timeout <SECS>]
```

Applies the stored MCS for `REV` (default `HEAD`) to the current working tree. Requires a clean working tree unless `--allow-dirty` is set. Use `--body-only` to replay only the scripted refactor onto another branch.

### `list`

```bash
git mcs list [--json]
```

Lists all commit OIDs in `--notes-ref` that have stored MCS notes.

### `split`

```bash
git mcs split [REV] [-n <N|inf>] [--all] [-f|--force] [--dry-run] [--allow-tool <TOOL>] [--timeout <SECS>] [--json] [-q] [-- <PATHSPECS>...]
```

Replays the MCS body to produce an intermediate `mcs:body` commit and the residual to produce an `mcs:residual` commit, installing `refs/replace/<orig-oid>` so `git log` / `git show` display the two-step history.

### `rm`

```bash
git mcs rm [REV]
```

Removes the MCS note from `REV` (default `HEAD`) under `--notes-ref`.

---

## Options & Arguments

### Global Options

| Flag                     | Argument | Default          | Description                                                             |
| ------------------------ | -------- | ---------------- | ----------------------------------------------------------------------- |
| `-C`, `--repo`           | `DIR`    | `.`              | Run as if started in `<DIR>` instead of the current working directory.  |
| `--notes-ref`            | `REF`    | `refs/notes/mcs` | Git notes reference used to read and write MCS notes.                   |
| `--generate-completions` | `SHELL`  | `—`              | Print shell completions (`bash`, `zsh`, `fish`, `powershell`) and exit. |
| `--generate-manpage`     | `—`      | `—`              | Print roff manpage (`git-mcs.1`) to stdout and exit.                    |
| `-h`, `--help`           | `—`      | `—`              | Print help and exit.                                                    |
| `-V`, `--version`        | `—`      | `—`              | Print version and exit.                                                 |

### `derive` Options

| Flag                        | Argument           | Default | Description                                                                      |
| --------------------------- | ------------------ | ------- | -------------------------------------------------------------------------------- |
| `REVISION_OR_RANGE`         | `REV\|A..B\|A...B` | `HEAD`  | Target commit or range.                                                          |
| `-n`, `--max-count`         | `N\|inf`           | `—`     | Process the last `N` commits (or `inf` for entire history).                      |
| `--all`                     | `—`                | `false` | Process all commits reachable from all branches.                                 |
| `-y`, `--yes`               | `—`                | `false` | Skip confirmation prompt when processing more than `10` commits.                 |
| `--verify`                  | `—`                | `false` | List and validate existing MCS notes instead of deriving new scripts.            |
| `--prune`                   | `—`                | `false` | Like `--verify`, but remove notes that are invalid or fail compression criteria. |
| `--split`                   | `—`                | `false` | Explode commits with MCS notes into body + residual commits via `git replace`.   |
| `--base`                    | `REV`              | `—`     | Explicit base revision (equivalent to `<REV>..<REVISION>`).                      |
| `--min-savings-bytes`       | `BYTES`            | `1024`  | Minimum raw byte savings required over the 0-length baseline script.             |
| `--min-compression-percent` | `PERCENT`          | `10.0`  | Minimum percent compression required over the 0-length baseline (`0..=100`).     |
| `-m`, `--model`             | `PROVIDER::ID`     | `—`     | Provider-qualified LLM identifier (e.g., `anthropic::claude-sonnet-4-5`).        |
| `--no-llm`                  | `—`                | `false` | Run deterministically without LLM calls (emits baseline residual MCS).           |
| `--allow-tool`              | `TOOL`             | `—`     | Add a tool to the sandbox whitelist (repeatable).                                |
| `--tools`                   | `CSV`              | `—`     | Comma-separated list of additional whitelisted tools.                            |
| `--no-default-tools`        | `—`                | `false` | Start from an empty tool whitelist before `--allow-tool` / `--tools`.            |
| `--shell`                   | `bash\|sh`         | `bash`  | Target shell interpreter.                                                        |
| `--metric`                  | `bytes\|lines`     | `bytes` | MDL cost metric.                                                                 |
| `--max-iterations`          | `N`                | `8`     | Maximum refinement iterations (clamped to `1..=50`).                             |
| `--max-stalls`              | `N`                | `3`     | Stop after `N` consecutive non-improving iterations (clamped to `1..=20`).       |
| `--timeout`                 | `SECS`             | `30`    | Per-iteration script execution timeout in seconds (clamped to `1..=3600`).       |
| `--no-note`                 | `—`                | `false` | Do not write the derived script to Git notes.                                    |
| `-o`, `--output`            | `PATH`             | `—`     | Also write the final executable script to `<PATH>`.                              |
| `-f`, `--force`             | `—`                | `false` | Overwrite an existing MCS note on the target commit.                             |
| `--check-determinism`       | `—`                | `false` | Run the final script body twice and assert identical `mid_tree`.                 |
| `--record-llm`              | `PATH`             | `—`     | Record LLM calls to a JSONL cassette file.                                       |
| `--replay-llm`              | `PATH`             | `—`     | Replay LLM calls offline from a JSONL cassette file.                             |
| `--json`                    | `—`                | `false` | Print structured JSON run report to stdout.                                      |
| `-q`, `--quiet`             | `—`                | `false` | Suppress non-essential status messages on stderr.                                |
| `-- PATHSPECS...`           | `PATHSPECS`        | `—`     | Optional repository pathspecs restricting the analyzed diff.                     |

---

## Configuration & Environment

### Configuration Precedence

1. CLI flags
2. Repository `.git/config` (`[mcs]`, falling back to `untangle.model` if `mcs.model` is unset)
3. User global `~/.gitconfig` (`[mcs]`)
4. XDG config (`$XDG_CONFIG_HOME/git-untangle/config.toml` under `[mcs]`)
5. Built-in defaults

### Git Config & TOML Keys

| Git Config Key (`mcs.*`)         | XDG TOML `[mcs]` Key      | Default          | Notes                                                            |
| -------------------------------- | ------------------------- | ---------------- | ---------------------------------------------------------------- |
| `mcs.model`                      | `model`                   | `untangle.model` | Provider-qualified model specifier.                              |
| `mcs.notesRef` / `notes-ref`     | `notes_ref`               | `refs/notes/mcs` | Git notes ref.                                                   |
| `mcs.allowTools` / `allow-tools` | `allow_tools`             | `—`              | Comma-separated (Git config) or array/string (TOML) extra tools. |
| `mcs.maxIterations`              | `max_iterations`          | `8`              | Clamped to `1..=50`.                                             |
| `mcs.maxStalls`                  | `max_stalls`              | `3`              | Clamped to `1..=20`.                                             |
| `mcs.timeoutSecs` / `timeout`    | `timeout_secs`            | `30`             | Clamped to `1..=3600`.                                           |
| `mcs.metric`                     | `metric`                  | `bytes`          | `bytes` or `lines`.                                              |
| `mcs.shell`                      | `shell`                   | `bash`           | `bash` or `sh`.                                                  |
| `mcs.minSavingsBytes`            | `min_savings_bytes`       | `1024`           | Minimum byte savings for pruning/acceptance.                     |
| `mcs.minCompressionPercent`      | `min_compression_percent` | `10.0`           | Minimum compression percentage (`0..=100`).                      |

### Environment Variables

Uses the same LLM provider environment variables as [`git-untangle`](git-untangle.md#environment-variables) (`ANTHROPIC_API_KEY`, `GEMINI_API_KEY`/`GOOGLE_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `OLLAMA_HOST`, `XDG_CONFIG_HOME`).

---

## Outputs, Side Effects & Storage

- **Git Notes (`refs/notes/mcs`)**: Stores the derived MCS script (with metadata header, `# --- MCS BODY ---`, and `# --- MCS RESIDUAL ---`) on the target commit OID. Shareable via `git push origin refs/notes/mcs`.
- **Restricted Tool Sandbox**: Script bodies execute in an isolated temporary directory with a symlinked `PATH` containing only `DEFAULT_ALLOWED_TOOLS` (`sh`, `bash`, `awk`, `sed`, `jq`, `find`, `xargs`, `grep`, `tr`, `cut`, `sort`, `uniq`, `head`, `tail`, `wc`, `cat`, `cp`, `mv`, `rm`, `mkdir`, `rmdir`, `touch`, `chmod`, `ln`, `readlink`, `dirname`, `basename`, `printf`, `tee`, `comm`, `join`, `paste`, `diff`, `patch`, `env`, `true`, `false`, `test`, `[`) plus any `--allow-tool` / `--tools` entries (unless `--no-default-tools` is set).
- **`split` Mode**: Creates two commits (`mcs:body` and `mcs:residual`) and writes `refs/replace/<orig-oid>`.
- **`apply` Mode**: Modifies files in the current working tree (requires a clean tree unless `--allow-dirty` is passed).

---

## Exit Codes

| Code | Constant                   | Meaning                                                                                       |
| ---- | -------------------------- | --------------------------------------------------------------------------------------------- |
| `0`  | `EXIT_OK`                  | Success (including `--help`, `--version`, completions, manpage).                              |
| `2`  | `EXIT_USAGE_OR_CONFIG`     | Invalid CLI arguments, invalid `--metric`/`--shell`, or forbidden credential in config.       |
| `3`  | `EXIT_PRECONDITION`        | Repository/revision error, missing MCS note, dirty working tree on `apply`, or sandbox error. |
| `5`  | `EXIT_INVARIANT_VIOLATION` | Verification failure, `tip_tree` mismatch, or `--check-determinism` failure.                  |

---

## Examples

```bash
# Derive an MCS for HEAD allowing ast-grep
git mcs HEAD --model anthropic::claude-sonnet-4-5 --allow-tool ast-grep

# Derive across the last 5 commits, or entire history without prompting
git mcs -n 5 --model anthropic::claude-sonnet-4-5
git mcs -n inf -y --model anthropic::claude-sonnet-4-5

# Verify and prune non-compressing notes across all branches
git mcs verify --all --prune

# Inspect note statistics and replay only the scripted refactor onto another branch
git mcs show HEAD --stats
git mcs apply HEAD --body-only

# Explode commits into body + residual via git replace
git mcs split -n 5

# Share MCS notes with collaborators
git push origin refs/notes/mcs
```

---

## See Also

- [README](../../README.md)
- [Command Documentation Standard](../COMMAND_DOC_STANDARD.md)
- [Minimum Change Script (`git mcs`) Plan](../../MCS-plan.md)
- [`git-untangle`](git-untangle.md) · [`git-chat`](git-chat.md) · [`git-review`](git-review.md)
