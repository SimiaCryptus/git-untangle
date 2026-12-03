# `git-untangle` (`git untangle`)

`git-untangle` decomposes a large or tangled Git commit—or a multi-commit range (`A..B`, `A...B`)—into an ordered DAG of coherent, atomic operations, optionally refined by an LLM and verified via intermediate builds, while guaranteeing byte-for-byte final tree equivalence (`tip^{tree} == untangled_tip^{tree}`).

---

## Synopsis

```bash
git untangle [OPTIONS] [REVISION_OR_RANGE] [-- <PATHSPECS>...]
git-untangle [OPTIONS] [REVISION_OR_RANGE] [-- <PATHSPECS>...]

# Utility modes
git untangle --generate-completions <bash|zsh|fish|powershell>
git untangle --generate-manpage
git untangle --help | --version
```

---

## Description

`git-untangle` executes a deterministic-first, invariant-enforced pipeline:

1. **Target & Diff Extraction**: Resolves `REVISION_OR_RANGE` (defaulting to `HEAD`), optionally narrowed by `--base <REV>` and trailing `-- <PATHSPECS>...`. With `--per-commit`, each commit in a range is exploded individually in chronological order rather than squashing the range.
2. **Zero-Context Hunk Parsing & Classification**: Splits diffs into atomic `ChangeItem` units (zero-context hunks, file mode/rename/binary/symlink changes) and classifies mechanical vs. generated vs. semantic items, promoting repeated patterns (`--bulk-min`) into bulk-replace operations.
3. **Deterministic Clustering & DAG Construction**: Groups semantic items using cosine/structural similarity (`--similarity`), splits oversized clusters (`--max-cluster-size`), infers symbol/file dependencies, and contracts strongly connected components (SCCs) into a valid DAG.
4. **Optional LLM Refinement**: Unless `--no-llm` is set, refines cluster groupings, dependency edges, and commit messages using the configured provider (`--model`) or offline JSONL cassette (`--replay-llm`), bounded by `--max-llm-ops`.
5. **Exact Reconstruction Invariant**: Verifies that replaying the resulting DAG from the base tree produces the exact original tip tree (`verify_exact_reconstruction`).
6. **Optional Build Verification & Repair**: When `--verify <CMD>` is provided, replays intermediate operations in an isolated temporary worktree and runs `<CMD>` (with `--verify-timeout`), automatically repairing dependency order up to `--max-retries` iterations.
7. **Artifact & Ref Emission**: Writes selected `--emit` targets (`branch`, `replace`, `json`, `report`, `patches`, `viewer`).

---

## Options & Arguments

### Positional Arguments

| Flag / Arg          | Argument           | Default | Description                                                  |
| ------------------- | ------------------ | ------- | ------------------------------------------------------------ |
| `REVISION_OR_RANGE` | `REV\|A..B\|A...B` | `HEAD`  | Commit or commit range to untangle.                          |
| `-- PATHSPECS...`   | `PATHSPECS`        | `—`     | Trailing repository pathspecs restricting the analyzed diff. |

### Target & Mode Options

| Flag           | Argument | Default | Description                                                                           |
| -------------- | -------- | ------- | ------------------------------------------------------------------------------------- |
| `-C`, `--repo` | `DIR`    | `.`     | Run as if started in `<DIR>` instead of the current working directory.                |
| `--base`       | `REV`    | `—`     | Explicit base revision (equivalent to `<REV>..<REVISION>`).                           |
| `--per-commit` | `—`      | `false` | Explode each commit in a range individually in chronological order without squashing. |
| `--replace`    | `—`      | `false` | Install `git replace` references (`refs/replace/<oid>`) for exploded commits.         |
| `--dry-run`    | `—`      | `false` | Analyze and emit file artifacts without writing Git branches or `git replace` refs.   |

### LLM & Cassette Options

| Flag            | Argument       | Default | Description                                                                                                          |
| --------------- | -------------- | ------- | -------------------------------------------------------------------------------------------------------------------- |
| `--no-llm`      | `—`            | `false` | Run strictly in deterministic mode without LLM calls.                                                                |
| `-m`, `--model` | `PROVIDER::ID` | `—`     | Provider-qualified LLM identifier (e.g., `anthropic::claude-sonnet-4-5`). Enables LLM mode unless `--no-llm` is set. |
| `--max-llm-ops` | `N`            | `200`   | Maximum operations sent for LLM dependency reasoning (clamped to `0..=2000`).                                        |
| `--record-llm`  | `PATH`         | `—`     | Record LLM requests and responses to a JSONL cassette file.                                                          |
| `--replay-llm`  | `PATH`         | `—`     | Replay LLM responses offline from a JSONL cassette file (enables LLM mode without network/API keys).                 |

### Clustering & Verification Options

| Flag                     | Argument      | Default | Description                                                                                 |
| ------------------------ | ------------- | ------- | ------------------------------------------------------------------------------------------- |
| `--mechanical-placement` | `first\|last` | `first` | Placement of mechanical operations relative to semantic operations.                         |
| `--similarity`           | `FLOAT`       | `0.5`   | Similarity threshold for deterministic clustering in `(0.0, 2.0]`.                          |
| `--bulk-min`             | `N`           | `3`     | Minimum occurrences for bulk-replace promotion (clamped to `2..=1000`).                     |
| `--max-cluster-size`     | `N`           | `40`    | Maximum items per deterministic cluster before recursive splitting (clamped to `2..=1000`). |
| `--verify`               | `CMD`         | `—`     | Shell command used to verify intermediate states build in a temporary worktree.             |
| `--verify-timeout`       | `SECS`        | `600`   | Per-build verification timeout in seconds (clamped to `10..=86400`).                        |
| `--max-retries`          | `N`           | `10`    | Maximum verification graph repair iterations (capped at `100`).                             |

### Output & Packaging Options

| Flag                     | Argument  | Default                     | Description                                                                                                   |
| ------------------------ | --------- | --------------------------- | ------------------------------------------------------------------------------------------------------------- |
| `--emit`                 | `TARGETS` | `branch,json,report,viewer` | Comma-separated output targets: `branch`, `replace`, `json`, `report`, `patches`, `viewer`, `all`, or `none`. |
| `-b`, `--branch`         | `NAME`    | `untangle/<short-id>`       | Explicit output branch name (validated as a legal Git branch name).                                           |
| `-o`, `--output-dir`     | `DIR`     | `.`                         | Directory for JSON, Markdown report, patch files, and HTML viewer.                                            |
| `--json`                 | `—`       | `false`                     | Print machine-readable JSON summary to stdout.                                                                |
| `-q`, `--quiet`          | `—`       | `false`                     | Suppress non-essential status messages on stderr.                                                             |
| `-v`, `--verbose`        | `—`       | `0`                         | Increase diagnostic verbosity (`-v`, `-vv`).                                                                  |
| `--generate-completions` | `SHELL`   | `—`                         | Print shell completions (`bash`, `zsh`, `fish`, `powershell`) to stdout and exit.                             |
| `--generate-manpage`     | `—`       | `—`                         | Print roff manpage (`git-untangle.1`) to stdout and exit.                                                     |
| `-h`, `--help`           | `—`       | `—`                         | Print help and exit.                                                                                          |
| `-V`, `--version`        | `—`       | `—`                         | Print version and exit.                                                                                       |

---

## Configuration & Environment

### Configuration Precedence

1. CLI flags (`--model`, `--verify`, `--similarity`, `--emit`, ...)
2. Repository `.git/config` (`[untangle]`)
3. User global `~/.gitconfig` (`[untangle]`)
4. XDG config (`$XDG_CONFIG_HOME/git-untangle/config.toml`)
5. Built-in defaults

### Git Config & TOML Keys

| Git Config Key (`untangle.*`)                  | XDG TOML Key           | Type     | Notes                                                                    |
| ---------------------------------------------- | ---------------------- | -------- | ------------------------------------------------------------------------ |
| `untangle.useLlm` / `use-llm`                  | `use_llm`              | `bool`   | Default LLM enablement (`true` when `--model` or `--replay-llm` is set). |
| `untangle.model`                               | `model`                | `string` | Default `PROVIDER::ID` model specifier.                                  |
| `untangle.verifyCommand` / `verify-command`    | `verify_command`       | `string` | Default `--verify` shell command.                                        |
| `untangle.verifyTimeout` / `verify-timeout`    | `verify_timeout`       | `u64`    | Default `--verify-timeout` in seconds.                                   |
| `untangle.maxRetries` / `max-retries`          | `max_retries`          | `usize`  | Default `--max-retries`.                                                 |
| `untangle.emit`                                | `emit`                 | `string` | Default `--emit` target list.                                            |
| `untangle.branchPrefix` / `branch-prefix`      | `branch_prefix`        | `string` | Branch name prefix when `--branch` is omitted (default: `untangle/`).    |
| `untangle.mechanicalPlacement`                 | `mechanical_placement` | `string` | `first` or `last`.                                                       |
| `untangle.similarity` / `similarityThreshold`  | `similarity_threshold` | `f64`    | Default `--similarity`.                                                  |
| `untangle.bulkMin` / `bulk-min`                | `bulk_min`             | `usize`  | Default `--bulk-min`.                                                    |
| `untangle.maxClusterSize` / `max-cluster-size` | `max_cluster_size`     | `usize`  | Default `--max-cluster-size`.                                            |
| `untangle.maxLlmOps` / `max-llm-ops`           | `max_llm_ops`          | `usize`  | Default `--max-llm-ops`.                                                 |

> **Security**: API credentials (`*apikey*`, `*secret*`, `*token`) are explicitly rejected if placed in `.git/config`, `~/.gitconfig`, or `config.toml`. Always pass credentials via environment variables.

### Environment Variables

| Variable                                              | Purpose                                                                   |
| ----------------------------------------------------- | ------------------------------------------------------------------------- |
| `ANTHROPIC_API_KEY`, `ANTHROPIC_BASE_URL`             | Anthropic provider credentials and optional base URL (`anthropic::<id>`). |
| `GEMINI_API_KEY`, `GOOGLE_API_KEY`, `GEMINI_BASE_URL` | Google Gemini credentials and optional base URL (`gemini::<id>`).         |
| `OPENAI_API_KEY`, `OPENAI_BASE_URL`                   | OpenAI credentials and optional base URL (`openai::<id>`).                |
| `OPENROUTER_API_KEY`, `OPENROUTER_BASE_URL`           | OpenRouter credentials and optional base URL (`openrouter::<id>`).        |
| `OLLAMA_HOST`                                         | Local Ollama endpoint (`ollama::<id>`, no API key required).              |
| `XDG_CONFIG_HOME`                                     | Overrides the base directory for `git-untangle/config.toml`.              |

---

## Outputs, Side Effects & Storage

When emitting to `--output-dir` (default `.`), files are prefixed with `untangle_<short-id>`:

- **`branch` target**: Creates or updates `refs/heads/<branch>` (default `untangle/<short-id>`) with the decomposed commit DAG. Skipped under `--dry-run`.
- **`replace` target**: Installs `refs/replace/<orig-oid>` pointing to the untangled tip commit so `git log` / `git show` transparently display the untangled history. Enabled via `--replace` or `--emit replace`; skipped under `--dry-run`.
- **`json` target**: Writes `untangle_<short-id>_graph.json` (`AnalysisArtifact`).
- **`report` target**: Writes `untangle_<short-id>_report.md` (human-readable summary, cluster table, verification results).
- **`patches` target**: Writes per-item (`untangle_<short-id>_item_<id>_<path>.patch`) and per-operation (`untangle_<short-id>_<NNNN>_<op>.patch`) patch files.
- **`viewer` target**: Writes `untangle_<short-id>_viewer.html` (standalone interactive DAG/diff viewer).
- **`--json` stdout**: Prints the JSON summary to stdout.

---

## Exit Codes

| Code | Constant                   | Meaning                                                                                                 |
| ---- | -------------------------- | ------------------------------------------------------------------------------------------------------- |
| `0`  | `EXIT_OK`                  | Success (including `--help`, `--version`, completions, and manpage generation).                         |
| `2`  | `EXIT_USAGE_OR_CONFIG`     | Invalid CLI arguments, unknown `--emit` target, invalid branch name, or forbidden credential in config. |
| `3`  | `EXIT_PRECONDITION`        | Git repository discovery failed, target revision/range invalid, or I/O precondition failed.             |
| `4`  | `EXIT_VERIFY_EXHAUSTED`    | `--verify` build check failed and could not be repaired within `--max-retries`.                         |
| `5`  | `EXIT_INVARIANT_VIOLATION` | Exact tree reconstruction or DAG invariant check failed.                                                |

---

## Examples

```bash
# Pure deterministic decomposition (no network / no API keys)
git untangle HEAD --no-llm

# Decompose a diverged branch range restricted to src/
git untangle main...HEAD --no-llm -- src/

# Explode each commit in a range individually and install git replace refs
git untangle main..HEAD --per-commit --replace --no-llm

# Verify every intermediate operation builds and auto-repair dependency order
git untangle HEAD --no-llm --verify "cargo check --quiet"

# Refine clusters and commit messages with an LLM, writing artifacts to ./out
export ANTHROPIC_API_KEY="sk-ant-..."
git untangle HEAD --model anthropic::claude-sonnet-4-5 --verify "cargo check --quiet" -o ./out

# Record and replay LLM responses deterministically for CI
git untangle HEAD --model gemini::gemini-2.5-pro --record-llm cassette.jsonl
git untangle HEAD --replay-llm cassette.jsonl --dry-run
```

---

## See Also

- [README](../../README.md)
- [Command Documentation Standard](../COMMAND_DOC_STANDARD.md)
- [Algorithm Specification](../../algorithm.md)
- [Software Design & Architecture](../../design.md)
- [`git-chat`](git-chat.md) · [`git-mcs`](git-mcs.md) · [`git-review`](git-review.md)
