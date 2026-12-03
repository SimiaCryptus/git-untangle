# `git-review` (`git review`)

`git-review` manages named code review sessions and inline, span-anchored review comments stored natively as Git notes under `refs/notes/review/<name>.json`.

---

## Synopsis

```bash
git review [GLOBAL_OPTIONS] <SUBCOMMAND> [SUBCOMMAND_OPTIONS]
git-review [GLOBAL_OPTIONS] <SUBCOMMAND> [SUBCOMMAND_OPTIONS]

# Utility modes
git review --generate-completions <bash|zsh|fish|powershell>
git review --generate-manpage
git review --help | --version
```

---

## Description

`git-review` provides a CLI workflow for creating, switching, annotating, inspecting, and validating code review sessions that interoperate directly with GitScope's UI and standard Git tooling:

- **Named Sessions**: Each session maps to a dedicated Git notes ref `refs/notes/review/<name>.json`. Session names may contain ASCII letters, digits, hyphens (`-`), underscores (`_`), and dots (`.`), and cannot start/end with `.`, contain `..`, or end with `.lock`. Optional `refs/notes/review/`, `review/`, and `.json` affixes are normalized automatically.
- **Active Session Tracking**: The active session is persisted in local Git config under `review.activeSession`, allowing `add`, `edit`, `rm`, `list`, and `show` to target the active session without repeating `--session`.
- **Span-Anchored Comments**: Comments attach to a commit OID, repository-relative POSIX path, 1-based line/column span (`CodeSpan`), and diff pane side (`original` or `modified`), with automatic `selectedText` extraction from the commit blob (capped at `400` characters).

---

## Subcommands

| Subcommand | Aliases          | Purpose                                                                                         |
| ---------- | ---------------- | ----------------------------------------------------------------------------------------------- |
| `start`    | `—`              | Start or resume a named review session (initializes `refs/notes/review/<name>.json` on `HEAD`). |
| `use`      | `switch`         | Switch the active review session in `review.activeSession`.                                     |
| `end`      | `stop`           | Clear `review.activeSession` without deleting any notes.                                        |
| `status`   | `—`              | Show the active review session and all discovered sessions.                                     |
| `sessions` | `—`              | List all discovered review sessions under `refs/notes/review/*.json`.                           |
| `drop`     | `delete-session` | Delete a review session's Git notes ref (`refs/notes/review/<name>.json`).                      |
| `add`      | `comment`        | Attach a review comment to a commit, file path, and code span.                                  |
| `edit`     | `update`         | Edit an existing review comment's body (updates `updatedAt`).                                   |
| `rm`       | `delete`, `del`  | Remove a review comment while preserving the session note.                                      |
| `list`     | `ls`             | List review comments across sessions or filtered by session/commit/path/side.                   |
| `show`     | `—`              | Display review comments (or raw JSON note payload) attached to a commit.                        |
| `verify`   | `validate`       | Validate review notes against the code-review JSON schema.                                      |

### `start` / `use` / `end` / `status` / `sessions` / `drop`

```bash
git review start <SESSION> [-r|--rev <REV>] [--no-activate] [--json]
git review use <SESSION> [--json]
git review end [--json]
git review status [--json]
git review sessions [--json]
git review drop <SESSION> [--json]
```

- `start` initializes an empty `ReviewSessionNotePayload` on `--rev` (default `HEAD`) if the session ref does not yet exist, and sets `review.activeSession` unless `--no-activate` is passed.
- `end` unsets `review.activeSession`; all notes in `refs/notes/review/<name>.json` remain intact.
- `drop` deletes the `refs/notes/review/<name>.json` ref and clears `review.activeSession` if it pointed to the dropped session.

### `add`

```bash
git review add [-s|--session <NAME>] [-r|--rev <REV>] -p|--path <PATH> [-l|--span <SPAN>] [--side <original|modified>] -m|--message <BODY> [--author <NAME>] [--selected-text <TEXT>] [--no-selected-text] [--json]
```

Attaches a UUID v4 comment to `<REV>` (default `HEAD`) at `<PATH>`. Specify the code range with `--span` (e.g., `12`, `12-14`, `12:5-14:22`, `L12:5–L14:22`) or individual `--start-line`, `--start-col`, `--end-line`, `--end-col` flags. Pass `-m -` to read the comment body from stdin.

### `edit` / `rm`

```bash
git review edit <ID> [-s|--session <NAME>] [-r|--rev <REV>] -m|--message <BODY> [--json]
git review rm <ID> [-s|--session <NAME>] [-r|--rev <REV>] [--json]
```

`<ID>` accepts a full UUID or a unique prefix. If `--session` is omitted, searches the active session (if set) or all sessions.

### `list` / `show`

```bash
git review list [-s|--session <NAME>] [--all] [-r|--rev <REV>] [--include-parent] [-p|--path <PATH>] [--side <original|modified>] [--author <AUTHOR>] [-g|--grep <QUERY>] [-n|--limit <N>] [-f|--format <text|markdown|compact|json>] [--oneline] [-U|--context <N>] [--no-code] [--group-by <none|file|commit|session>] [--sort <location|created|updated|session|commit>] [--full-ids] [--no-author] [--json]
git review show [REV] [-s|--session <NAME>] [--all] [-p|--path <PATH>] [--side <original|modified>] [--include-parent] [--raw] [--json]
```

- By default, `list` (`ls`) quotes the related code lines (with line numbers) and prints the full comment body. Use `-U`/`--context <N>` to include surrounding lines, `--no-code` to hide code quotes, `--oneline` (or `--format compact`) for single-line summaries, or `--format markdown` (`md`) for Markdown with fenced code blocks.
- Supports grouping (`--group-by file|commit|session`), sorting (`--sort location|created|updated|session|commit`), filtering (`--author`, `-g`/`--grep`, `-n`/`--limit`), `--full-ids`, and `--no-author`.
- When `--rev` is set on `list` (or on `show`), `--include-parent` also includes the parent commit's `modified` comments to mirror two-pane diff behavior.
- `show --raw` prints the raw stored JSON note payload(s).

### `verify`

```bash
git review verify [-s|--session <NAME>] [--json]
```

Validates all notes in the target session (or all `refs/notes/review/*.json` sessions) against `ReviewSessionNotePayload` schema invariants.

---

## Options & Arguments

### Global Options

| Flag                     | Argument | Default | Description                                                             |
| ------------------------ | -------- | ------- | ----------------------------------------------------------------------- |
| `-C`, `--repo`           | `DIR`    | `.`     | Run as if started in `<DIR>` instead of the current working directory.  |
| `--generate-completions` | `SHELL`  | `—`     | Print shell completions (`bash`, `zsh`, `fish`, `powershell`) and exit. |
| `--generate-manpage`     | `—`      | `—`     | Print roff manpage (`git-review.1`) to stdout and exit.                 |
| `-h`, `--help`           | `—`      | `—`     | Print help and exit.                                                    |
| `-V`, `--version`        | `—`      | `—`     | Print version and exit.                                                 |

### `add` Options

| Flag                        | Argument             | Default                             | Description                                                       |
| --------------------------- | -------------------- | ----------------------------------- | ----------------------------------------------------------------- |
| `-s`, `--session`           | `NAME`               | `review.activeSession`              | Target review session name.                                       |
| `-r`, `--rev`               | `REV`                | `HEAD`                              | Target commit revision.                                           |
| `-p`, `--path`              | `PATH`               | _(required)_                        | Repository-relative POSIX file path (e.g., `src/config.ts`).      |
| `-l`, `--span`, `--lines`   | `SPAN`               | `—`                                 | Code span (`12`, `12-14`, `12:5-14:22`, `L12:5–L14:22`).          |
| `--start-line`              | `N`                  | `—`                                 | 1-based inclusive starting line number.                           |
| `--start-col`               | `N`                  | `—`                                 | 1-based inclusive starting column number.                         |
| `--end-line`                | `N`                  | `—`                                 | 1-based inclusive ending line number.                             |
| `--end-col`                 | `N`                  | `—`                                 | 1-based inclusive ending column number.                           |
| `--side`                    | `original\|modified` | `modified`                          | Diff pane side.                                                   |
| `-m`, `--message`, `--body` | `TEXT\|-`            | _(required)_                        | Comment body (pass `-` to read from stdin).                       |
| `--author`                  | `NAME`               | `git user.name` / `"GitScope User"` | Author display name.                                              |
| `--selected-text`           | `TEXT`               | _(auto-extracted)_                  | Explicit selected code excerpt (capped at `400` characters).      |
| `--no-selected-text`        | `—`                  | `false`                             | Skip automatic extraction of `selectedText` from the commit blob. |
| `--json`                    | `—`                  | `false`                             | Emit machine-readable JSON output.                                |

---

## Configuration & Environment

### Configuration Precedence

1. Explicit CLI flags (`--session`, `--author`, ...)
2. Local `.git/config` (`review.activeSession`, `user.name`)
3. Global `~/.gitconfig` (`user.name`)
4. Built-in defaults (`"GitScope User"` author fallback, `HEAD` revision, `modified` side)

### Git Config Keys

| Key                    | Scope               | Purpose                                                                          |
| ---------------------- | ------------------- | -------------------------------------------------------------------------------- |
| `review.activeSession` | Local `.git/config` | Stores the currently active review session name (`start`, `use`, `end`, `drop`). |
| `user.name`            | Local / Global      | Default `--author` when creating comments with `add`.                            |

_(No LLM API keys or environment variables are required by `git-review`.)_

---

## Outputs, Side Effects & Storage

- **Git Notes (`refs/notes/review/<name>.json`)**: Each commit with comments in session `<name>` holds a UTF-8 pretty-printed JSON blob conforming to `ReviewSessionNotePayload` (`version`, `session`, `commitOid`, `comments[]`).
- **Standard Git Interoperability**: Notes can be inspected with `git notes --ref=refs/notes/review/<name>.json show <rev>` and shared via `git push origin refs/notes/review/*`.
- **`--json` Output**: All subcommands support `--json` for structured stdout output suitable for scripts and IDE integrations.

---

## Exit Codes

| Code | Constant               | Meaning                                                                                                          |
| ---- | ---------------------- | ---------------------------------------------------------------------------------------------------------------- |
| `0`  | `EXIT_OK`              | Success (including `--help`, `--version`, completions, manpage, and passing `verify`).                           |
| `2`  | `EXIT_USAGE_OR_CONFIG` | Invalid CLI arguments, invalid session name, invalid span syntax, or ambiguous comment ID prefix.                |
| `3`  | `EXIT_PRECONDITION`    | Repository discovery failed, no active session when required, commit/note not found, or `verify` schema failure. |

---

## Examples

```bash
# Start a named review session and add a span-anchored comment
git review start security-audit
git review add -p src/config.ts --span 1:1-3:3 -m "Verify default theme fallback."

# Inspect comments on HEAD and across all sessions
git review show HEAD
git review list --all --json

# Edit and remove a comment by UUID prefix
git review edit a1b2c3d4 -m "Updated comment body."
git review rm a1b2c3d4

# Validate all review notes and end the active session
git review verify
git review end
```

---

## See Also

- [README](../../README.md)
- [Command Documentation Standard](../COMMAND_DOC_STANDARD.md)
- [Code Review Sessions Specification](../../code-review.md)
- [`git-untangle`](git-untangle.md) · [`git-chat`](git-chat.md) · [`git-mcs`](git-mcs.md)
