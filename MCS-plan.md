# `git-mcs`: Minimum Change Script Architecture & Implementation Plan

## 1. Executive Summary & Vision

`git-mcs` (`git mcs`) is a new native Rust Git subcommand in the `git-untangle` workspace that uses an **iterative, verified agentic loop** to derive a **Minimum Change Script (MCS)** for a Git commit or commit range, and stores the verified script directly in **Git notes** (`refs/notes/mcs`) without mutating commit history.

> **Architectural Slogan:** _Git is the execution and storage substrate (worktrees + notes), Rust owns the MDL objective, tool-whitelist sandbox, and tree-equivalence invariant, and the LLM proposes iterative script refinements._

### 1.1 Core Idea

A large commit—such as a bulk rename, API migration, config reformatting, or codemod with a handful of manual edge-case fixes—often produces thousands of lines of raw unified diff. A **Minimum Change Script** compresses that change into two parts:

1. **Script Body ($S$):** A concise shell script invoking standard POSIX/Unix tools (`sed`, `awk`, `jq`, `find`, …) and a configurable whitelist of additional CLI tools on `PATH` (e.g., `ast-grep`, `sd`, `gofmt`, `rustfmt`, `yq`, `python3`).
2. **Auto-Appended Residual Patch ($R$):** Whatever exact byte/mode difference remains between running $S$ on `base` and the target `tip`, automatically computed by Git and appended as a self-contained `git apply --binary` heredoc.

Because $R$ is automatically computed and appended:

- **Every valid script that exits `0` is lossless and exact** (`tree(apply(base, S + R)) == tip^{tree}`).
- **Quality is measured objectively by Minimum Description Length (MDL):**
  $$L(S, R) = \text{cost}(S) + \text{cost}(R)$$
  Starting from $S_0 = \emptyset$ (where $R_0 = \text{diff}(\text{base}, \text{tip})$), each iteration proposes a rewrite or append to $S$. If a candidate fails execution, violates the tool whitelist, or does not strictly reduce $L(S, R)$, it is **discarded** and recorded in a structured **Lessons Learned Log** fed back to the LLM on the next iteration.

### 1.2 Why Git Notes?

Storing derived scripts in Git notes (`refs/notes/mcs`):

- **Preserves commit SHAs** (zero rebase or history rewriting).
- **Travels with the repository** via standard Git note refspecs (`git push origin refs/notes/mcs`, `git fetch origin refs/notes/mcs:refs/notes/mcs`).
- **Makes every note directly executable and inspectable** (`git mcs show HEAD`, `git mcs verify HEAD`, `git mcs apply HEAD`, or even `git notes --ref=mcs show HEAD | bash`).

---

## 2. Formal Invariants & MDL Objective

### 2.1 Invariants

1. **Invariant M1 — Exact Tree Equivalence:**
   Executing the final emitted MCS script (body $S$ + optional residual heredoc $R$) on a clean checkout of `base` MUST produce a Git tree OID byte-for-byte identical to `tip^{tree}`, including file contents, binary blobs, executable bits (`100755`), symlinks (`120000`), additions, deletions, and renames:
   $$\text{write-tree}(\text{exec}(\text{base}, S \circ R)) \equiv \text{tip}^{tree}$$
2. **Invariant M2 — Strict Monotonic MDL Reduction:**
   Candidate $S'_t$ replaces the incumbent $(S_{\text{best}}, R_{\text{best}})$ if and only if:
   - $S'_t$ passes syntax checking and static/runtime tool-whitelist enforcement,
   - $S'_t$ exits `0` within the configured timeout in a clean scratch worktree at `base`,
   - $R'_t = \text{diff}_{\text{binary}}(\text{mid\_tree}, \text{tip}^{tree})$ round-trip verifies to `tip^{tree}`, and
   - $L(S'_t, R'*t) \le L(S*{\text{best}}, R_{\text{best}}) - \Delta_{\min}$ (default $\Delta_{\min} = 1$).
3. **Invariant M3 — Non-Destructive Storage:**
   `git mcs derive` never modifies the user's working tree, index, or `HEAD`. All execution happens in an RAII-guarded `TempWorktree`, and persistence writes only to `refs/notes/mcs` (or the configured notes ref).
4. **Invariant M4 — Whitelisted Tool Isolation:**
   Candidate scripts execute with a synthesized `PATH` containing symlinks **only** to approved tools resolved from the host `PATH`.

### 2.2 Descriptive Length Metrics (`McsMetric`)

The objective function $L(S, R)$ is configurable via `--metric` / `mcs.metric`:

| Metric              | Definition                                                                                                                                                 | Best For                                                                 |
| ------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------ |
| `bytes` _(default)_ | `script_body.len() + residual_patch.len()` (exact UTF-8/raw byte length, excluding the fixed metadata header and heredoc boilerplate when $R = \emptyset$) | Simple, transparent, directly minimizes stored note size                 |
| `lines`             | `line_count(S) + line_count(R)`                                                                                                                            | Human-review readability                                                 |
| `zlib`              | `zlib_compressed_bytes(S) + zlib_compressed_bytes(R)`                                                                                                      | Approximation of Kolmogorov complexity when repetitive diffs are present |

When $R = \emptyset$ (exact zero-residual script), the heredoc wrapper is omitted entirely; $L(S, \emptyset) = \text{cost}(S)$, giving an extra natural bonus for eliminating the residual completely.

---

## 3. Executable Script Format & Git Notes Schema

Each Git note in `refs/notes/mcs` attached to commit `<tip_oid>` is a **self-contained, directly executable shell script** with a parseable `# mcs:*` comment header:

```bash
#!/usr/bin/env bash
# mcs:version 1
# mcs:base 8f3a1c2d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b
# mcs:tip  1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b
# mcs:base-tree 91a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0
# mcs:tip-tree  44e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d2e3
# mcs:metric bytes
# mcs:baseline-cost 48210
# mcs:body-cost 164
# mcs:residual-cost 412
# mcs:total-cost 576
# mcs:ratio 0.0119
# mcs:tools find,sed,jq
# mcs:model anthropic::claude-sonnet-4-5
set -euo pipefail

# --- MCS BODY ---
find src -name '*.rs' -print0 | xargs -0 sed -i 's/LegacyClient/HttpClient/g'
jq '.api_version = "2.0"' config.json > config.json.tmp && mv config.json.tmp config.json

# --- MCS RESIDUAL ---
git apply --binary --allow-empty - <<'__MCS_RESIDUAL_EOF__'
diff --git a/src/lib.rs b/src/lib.rs
index 1234567..89abcdef 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -12,1 +12,2 @@
+// Edge case: preserve backwards-compatible type alias
+pub type LegacyClient = HttpClient;
__MCS_RESIDUAL_EOF__
```

### Design Details

- **Collision-Proof Heredoc Delimiter:** Before emitting `# --- MCS RESIDUAL ---`, Rust checks whether `__MCS_RESIDUAL_EOF__` appears on any line of $R$. If it does, it deterministically selects `__MCS_RESIDUAL_<8-hex-sha256-prefix>__`.
- **Zero Residual Elision:** If `mid_tree == tip_tree`, the `# --- MCS RESIDUAL ---` section is omitted completely.
- **Single Commit vs. Range Notes:**
  - Single commit (`git mcs HEAD`): `base = HEAD^` (or empty tree `4b825dc642cb6eb9a060e54bf8d69288fbee4904` for root commits), `tip = HEAD`, note attached to `HEAD`.
  - Range (`git mcs main..feature` or `main...feature`): `base` and `tip` resolved via existing `GitBackend::resolve_target`, note attached to `tip` (with `mcs:base` recording the exact base OID so `git mcs verify` and `git mcs show` always know the exact pair).
- **Section Markers:** `# --- MCS BODY ---` and `# --- MCS RESIDUAL ---` allow `git mcs show --body-only`, `git mcs show --residual-only`, and `git mcs apply --body-only` to slice the stored note cleanly without fragile regex heuristics.

---

## 4. Tool Whitelist & Sandboxed Execution

### 4.1 Tool Whitelist Model

The LLM is responsible for knowing how to invoke tools, and every allowed tool must exist on the host `PATH`.

- **Built-in Default Whitelist** (standard POSIX/GNU text & filesystem utilities):
  `sh`, `bash`, `awk`, `sed`, `jq`, `find`, `xargs`, `grep`, `tr`, `cut`, `sort`, `uniq`, `head`, `tail`, `wc`, `cat`, `cp`, `mv`, `rm`, `mkdir`, `rmdir`, `touch`, `chmod`, `ln`, `readlink`, `dirname`, `basename`, `printf`, `tee`, `comm`, `join`, `paste`, `diff`, `patch`, `env`, `true`, `false`, `test`, `[`
- **User-Configurable Extensions:**
  - CLI: `--allow-tool <NAME>` (repeatable) or `--tools <CSV>` (replaces defaults when combined with `--no-default-tools`).
  - Config: `mcs.allowTools` in `.git/config`, `~/.gitconfig`, or `$XDG_CONFIG_HOME/git-untangle/config.toml` (e.g., `ast-grep`, `sg`, `sd`, `rg`, `yq`, `python3`, `perl`, `gofmt`, `rustfmt`, `prettier`).
- **Startup Discovery & Prompt Manifest:**
  At startup, `git-mcs` resolves each whitelisted tool on the host `PATH`:
  - Tools explicitly requested via `--allow-tool` / `mcs.allowTools` that are **missing** from `PATH` fail fast with a clear error.
  - Default tools missing on the current OS (e.g., `jq` not installed) are silently omitted from the active whitelist and noted in verbose logs.
  - The exact list of **available resolved tools** (plus platform flavor hints like GNU vs. BSD `sed`, since `sed -i` differs between Linux and macOS) is included in the LLM system prompt.

### 4.2 Defense-in-Depth Execution Sandbox

Every candidate script $S'$ executes inside the RAII `TempWorktree` (reusing `commit-untangle-git/src/worktree.rs`):

1. **Restricted `PATH` Directory:** Create a temporary directory (`TempDir::new("git-mcs-bin")`) containing symlinks **only** to the resolved absolute binaries of the active whitelist. Run the script with `PATH=<restricted_bin_dir>`.
2. **Environment Hygiene:** Set `LC_ALL=C`, `LANG=C`, `TZ=UTC`, `GIT_TERMINAL_PROMPT=0`, and `HOME=<scratch_home>`. Working directory is always the scratch worktree root (even if invoked from a subdirectory).
3. **Static Pre-Flight Linter (`commit-untangle-core::mcs::lint_script`):**
   - Rejects empty/whitespace-only scripts when `mode != "done"`.
   - Rejects explicit absolute binary paths outside the worktree (e.g., `/usr/bin/curl`, `/bin/nc`), `PATH=` mutations, `..` path-escape patterns, or `.git` directory writes.
   - Runs `bash -n` (or `sh -n`) syntax validation before executing.
4. **Hard Timeout & Process-Group Termination:**
   - Reuses the timeout/kill pattern from `run_verify_command` (upgraded to spawn in a new process group via `setsid`/`setpgid` on Unix so `kill(-pgid, SIGKILL)` cleans up backgrounded child pipelines on timeout).
5. **Post-Execution Integrity Check:**
   - Verifies the scratch worktree's `.git` file is untouched before staging (`git add -A`) and computing `mid_tree = git write-tree`.

---

## 5. Iterative Agentic Derivation Loop

```mermaid
flowchart TD
    START["Resolve base..tip & compute baseline R0 = diff(base, tip)"] --> SEED["Optional deterministic pre-analysis<br/>(file stats, BULK_REPLACE / RENAME hints)"]
    SEED --> LOOP{"Iter t <= max_iters<br/>& stalls < max_stalls<br/>& R_best non-empty?"}
    LOOP -- No --> FINAL["Assemble final script (header + S_best + heredoc R_best)<br/>Clean-room verify tree == tip_tree<br/>Write Git note to refs/notes/mcs"]
    LOOP -- Yes --> PROMPT["Build prompt:<br/>• Available tools + OS flavor<br/>• S_best & L_best vs L_0<br/>• Budgeted residual R_best<br/>• Lessons Learned Log"]
    PROMPT --> LLM["SemanticModel::generate_json<br/>(DeriveMcsScript)"]
    LLM --> MODE{"Proposal mode?"}
    MODE -- done --> FINAL
    MODE -- replace / append --> LINT["Assemble S' & run static lint + bash -n"]
    LINT -- Fail --> REJECT["Discard S'<br/>Append failure to Lessons Log<br/>stalls += 1"]
    LINT -- Pass --> EXEC["Reset TempWorktree to base<br/>Run S' in restricted PATH + timeout"]
    EXEC -- "Non-zero / timeout" --> REJECT
    EXEC -- "Exit 0" --> RESID["git add -A -> mid_tree<br/>R' = git diff --binary mid_tree tip_tree<br/>Round-trip verify git apply R' == tip_tree"]
    RESID --> MDL{"L(S', R') < L_best?"}
    MDL -- No --> REJECT
    MDL -- Yes --> ACCEPT["S_best = S', R_best = R', L_best = L'<br/>Append success to Lessons Log<br/>stalls = 0"]
    REJECT --> LOOP
    ACCEPT --> LOOP
```

### 5.1 LLM Proposal Schema (`McsProposal`)

Using `commit-untangle-llm`'s existing `SemanticModel::generate_json` + `generate_typed` (which already provides native JSON Schema enforcement, 1-shot schema-repair retry, and JSONL cassette recording/replay):

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McsActionMode {
    /// Replace the entire script body with `script`.
    Replace,
    /// Append `script` to the current best script body.
    Append,
    /// Stop iterating; current best script + residual is minimal.
    Done,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McsProposal {
    pub mode: McsActionMode,
    /// Shell commands (without shebang or `set -euo pipefail`). Empty when `mode == Done`.
    #[serde(default)]
    pub script: String,
    /// Concise explanation of the transformation pattern targeted by this iteration.
    pub hypothesis: String,
}
```

### 5.2 Lessons Learned Log

Every iteration appends a compact `LessonEntry` to the session log (capped to the most recent $K$ entries, e.g., $K = 8$, in the prompt to keep context bounded):

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LessonEntry {
    pub iteration: usize,
    pub mode: McsActionMode,
    pub hypothesis: String,
    pub outcome: LessonOutcome,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LessonOutcome {
    Accepted {
        prev_total: usize,
        new_total: usize,
        body_cost: usize,
        residual_cost: usize,
        delta: isize,
    },
    RejectedNoImprovement {
        best_total: usize,
        candidate_total: usize,
        body_cost: usize,
        residual_cost: usize,
        note: String, // e.g., "sed matched 0 lines" or "introduced 14 extra diff hunks in src/foo.rs"
    },
    RejectedLint {
        reason: String,
    },
    RejectedRuntime {
        exit_code: Option<i32>,
        timed_out: bool,
        stderr_tail: String,
    },
    RejectedVerify {
        reason: String,
    },
}
```

This gives the model concrete, actionable feedback when a script fails or regresses (e.g., _"Iteration 2 (`replace`, 'rename Foo->Bar with sed'): REJECTED — candidate total 5,120 bytes > best 4,800 bytes; script matched `FooBar` in `src/bar.rs`, creating 12 new residual hunks"_), preventing repeated mistakes.

### 5.3 Prompt Budgeting for Large Residuals

When $R_{\text{best}}$ exceeds the prompt character budget (e.g., `DEFAULT_MCS_RESIDUAL_BUDGET = 24_000` chars):

1. Always include a **file-level diffstat** (`--stat` summary of remaining residual files and byte sizes).
2. Include **deterministic pattern hints** extracted by `commit-untangle-core::classify` (e.g., detected `BULK_REPLACE` token substitutions, `WHITESPACE`-only hunks, file renames/mode changes).
3. Include **full residual hunks** prioritized by largest-contribution files up to the budget, plus a note indicating how many files/bytes were elided, so the LLM can still write glob/find loops covering all matching files.

---

## 6. CLI Specification: `git mcs`

Installed as `git-mcs` alongside `git-untangle` and `git-chat` via `cargo install --path crates/commit-untangle-cli` (and optionally dispatched via `git chat mcs ...`).

### 6.1 Subcommands

| Command                                                   | Description                                                                                                                                                                                                                                                 |
| --------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `git mcs [derive] [TARGET] [OPTIONS] [-- <PATHSPECS>...]` | Derive, verify, and store an MCS in Git notes for `TARGET` (default `HEAD`; supports single commits and `A..B` / `A...B` ranges). Default subcommand when omitted (`git mcs HEAD` == `git mcs derive HEAD`).                                                |
| `git mcs show [REV]`                                      | Print the stored MCS note for `REV` (default `HEAD`). Flags: `--body-only`, `--residual-only`, `--stats`, `--json`, `--notes-ref <REF>`.                                                                                                                    |
| `git mcs verify [REV]`                                    | Re-execute the stored MCS note in a clean `TempWorktree` at its recorded `mcs:base` and assert `write-tree == mcs:tip-tree`. Exits non-zero on mismatch.                                                                                                    |
| `git mcs apply [REV]`                                     | Execute the stored MCS script in the current working tree (useful for replaying a bulk refactor onto another branch). Flags: `--body-only` (apply only the scripted transformation, skipping the original commit's residual), `--allow-dirty`, `--dry-run`. |
| `git mcs list`                                            | List commits with MCS notes in `refs/notes/mcs`, showing short SHA, subject, baseline → MCS cost, and compression ratio.                                                                                                                                    |
| `git mcs rm [REV]`                                        | Remove the MCS note from `REV`.                                                                                                                                                                                                                             |

### 6.2 Key Flags for `git mcs derive`

```text
git mcs [derive] [OPTIONS] [REVISION_OR_RANGE] [-- <PATHSPECS>...]

Options:
  -C, --repo <DIR>              Run as if started in <DIR>
      --base <REV>              Explicit base revision (equivalent to <BASE>..<REV>)
  -m, --model <PROVIDER::ID>    LLM specifier (inherits untangle.model if unset)
      --no-llm                  Deterministic mode (no LLM calls; emits baseline or trivial bulk-replace seed)
      --allow-tool <NAME>       Add a tool to the execution whitelist (repeatable)
      --tools <CSV>             Explicit comma-separated tool whitelist
      --no-default-tools        Start from an empty tool whitelist before --allow-tool
      --shell <bash|sh>         Target shell interpreter [default: bash]
      --metric <bytes|lines|zlib>  MDL cost metric [default: bytes]
      --max-iterations <N>      Maximum refinement iterations [default: 8]
      --max-stalls <N>          Stop after N consecutive non-improving iterations [default: 3]
      --timeout <SECS>          Per-iteration script execution timeout [default: 30]
      --notes-ref <REF>         Git notes ref [default: refs/notes/mcs]
      --no-note                 Do not write to Git notes (print script to stdout or -o)
  -o, --output <PATH>           Also write the final executable script to <PATH> (chmod +x)
      --force                   Overwrite an existing MCS note on the target commit
      --check-determinism       Run the final script twice and assert identical mid_tree
      --record-llm <PATH>       Record LLM calls to a JSONL cassette
      --replay-llm <PATH>       Replay LLM calls offline from a JSONL cassette
      --json                    Print structured JSON summary (including iteration trace) to stdout
      --generate-completions <SHELL>
      --generate-manpage
  -q, --quiet / -v, --verbose
```

### 6.3 Configuration Layering

Follows `git-untangle`'s existing 5-layer precedence (`CLI > .git/config > ~/.gitconfig > $XDG_CONFIG_HOME/git-untangle/config.toml > defaults`) with a new `mcs.*` / `[mcs]` namespace:

- `mcs.model` (falls back to `untangle.model`)
- `mcs.notesRef` (default `refs/notes/mcs`)
- `mcs.allowTools` (multi-valued in Git config; string array in `config.toml`)
- `mcs.maxIterations` (default `8`)
- `mcs.maxStalls` (default `3`)
- `mcs.timeoutSecs` (default `30`)
- `mcs.metric` (default `bytes`)
- `mcs.shell` (default `bash`)

---

## 7. Workspace & Crate Integration Plan

The implementation fits cleanly into the existing **4-crate acyclic workspace** with zero new crates required:

```mermaid
flowchart TD
    CLI["commit-untangle-cli<br/>+ src/bin/git_mcs.rs<br/>+ src/mcs.rs (CLI + derivation loop)<br/>~ src/config.rs, packaging.rs, chat.rs"]
    GIT["commit-untangle-git<br/>+ src/notes.rs (git notes CRUD)<br/>+ src/mcs_runner.rs (restricted PATH + worktree exec + residual)"]
    LLM["commit-untangle-llm<br/>~ src/lib.rs (+ SemanticTask::DeriveMcsScript)<br/>~ src/schemas.rs (+ mcs_proposal_schema)<br/>~ src/prompts.rs (+ build_mcs_iteration_prompt)"]
    CORE["commit-untangle-core<br/>+ src/mcs.rs (pure MCS model, MDL scoring,<br/>  heredoc formatter/parser, static linter)"]

    CLI --> CORE
    CLI --> GIT
    CLI --> LLM
    GIT --> CORE
    LLM --> CORE
```

### 7.1 `commit-untangle-core` (Pure, Zero I/O)

- **Add `crates/commit-untangle-core/src/mcs.rs`:**
  - `McsShell` (`Bash`, `Sh`), `McsMetric` (`Bytes`, `Lines`, `Zlib`).
  - `McsMetadata` (header fields: `version`, `base`, `tip`, `base_tree`, `tip_tree`, `metric`, `baseline_cost`, `body_cost`, `residual_cost`, `total_cost`, `tools`, `model`).
  - `McsScript` (header + body + optional residual bytes):
    - `render(&self) -> RawBytes`: formats executable script with collision-proof heredoc delimiter.
    - `parse(raw: &[u8]) -> Result<McsScript, CoreError>`: parses stored Git note back into structured metadata, body, and residual.
  - `McsActionMode`, `McsProposal`, `LessonEntry`, `LessonOutcome`, `McsIterationRecord`, `McsRunReport` (serializable for `--json`).
  - `score_mdl(body: &str, residual: &[u8], metric: McsMetric) -> MdlScore`.
  - `lint_script(script: &str, allowed_tools: &[String]) -> Result<(), String>` (pure static checks: no `.git` tampering, no `PATH=` override, no absolute binary paths outside worktree).
  - Optional deterministic seed generator `synthesize_deterministic_seed(files: &[FileChange], items: &[ChangeItem]) -> Option<String>` leveraging `classify.rs` (`BULK_REPLACE`, pure renames) for `--no-llm` or Iteration 0 warm-start.

### 7.2 `commit-untangle-git` (Git Subprocesses & Worktree Sandbox)

- **Add `crates/commit-untangle-git/src/notes.rs`:**
  - `NotesEntry { note_oid: String, target_oid: String }`
  - Methods on `GitCliBackend`:
    - `read_note(&self, notes_ref: &str, target_oid: &str) -> Result<Option<RawBytes>, GitError>` (`git notes --ref=<ref> show <oid>`)
    - `write_note(&self, notes_ref: &str, target_oid: &str, content: &[u8], force: bool) -> Result<(), GitError>` (`git notes --ref=<ref> add [-f] -F - <oid>`)
    - `remove_note(&self, notes_ref: &str, target_oid: &str) -> Result<(), GitError>` (`git notes --ref=<ref> remove <oid>`)
    - `list_notes(&self, notes_ref: &str) -> Result<Vec<NotesEntry>, GitError>` (`git notes --ref=<ref> list`)
    - `resolve_tree_oid(&self, rev: &str) -> Result<String, GitError>` (`git rev-parse <rev>^{tree}`)
    - `binary_diff_trees(&self, from_tree: &str, to_tree: &str) -> Result<RawBytes, GitError>` (`git diff --binary <from_tree> <to_tree>`)
- **Add `crates/commit-untangle-git/src/mcs_runner.rs`:**
  - `ToolSandbox`: resolves whitelisted tool names against host `PATH` and materializes a `TempDir` of symlinks for restricted `PATH`.
  - `McsWorktreeEvaluator`: wraps a single reusable `TempWorktree` for the duration of a `derive` or `verify` run:
    - `reset_to_base(&self)` (`git reset --hard <base>` + `git clean -fdx`).
    - `syntax_check(&self, shell: McsShell, body: &str) -> Result<(), String>` (`bash -n` / `sh -n`).
    - `evaluate_body(&self, shell: McsShell, body: &str, tip_tree: &str, timeout_secs: u64) -> Result<EvalResult, GitError>`:
      1. Resets worktree to `base`.
      2. Executes `body` under `ToolSandbox` with timeout & process-group kill.
      3. Verifies `.git` file integrity, runs `git add -A`, computes `mid_tree = git write-tree`.
      4. Computes `residual = if mid_tree == tip_tree { empty } else { git diff --binary <mid_tree> <tip_tree> }`.
      5. If `residual` non-empty, applies `git apply --binary` in-place, runs `git add -A`, and asserts `git write-tree == tip_tree`.
    - `verify_full_script(&self, full_script: &[u8], shell: McsShell, tip_tree: &str, timeout_secs: u64) -> Result<bool, GitError>`: clean-room execution of the complete rendered script (body + heredoc) from `base` asserting `write-tree == tip_tree`.

### 7.3 `commit-untangle-llm` (Prompting, Schema & Cassettes)

- **Update `crates/commit-untangle-llm/src/lib.rs`:**
  - Add `SemanticTask::DeriveMcsScript`.
- **Update `crates/commit-untangle-llm/src/schemas.rs`:**
  - Add `mcs_proposal_schema() -> serde_json::Value` enforcing `{ mode, script, hypothesis }`.
- **Update `crates/commit-untangle-llm/src/prompts.rs`:**
  - Add `build_mcs_iteration_prompt(...) -> StructuredRequest` containing:
    - System prompt explaining the MCS objective, heredoc residual semantics, determinism rules, OS tool flavor (`GNU sed` vs `BSD sed`), and exact available tools list.
    - User prompt with baseline vs. current MDL stats, current `S_best`, budgeted `R_best`, optional deterministic pattern hints, and formatted Lessons Learned Log.
  - Automatically works with `ProviderModel`, `RecordingModel`, `ReplayModel`, and `MockModel`.

### 7.4 `commit-untangle-cli` (Binary, Subcommands & Packaging)

- **Update `crates/commit-untangle-cli/Cargo.toml`:**
  - Add `[[bin]] name = "git-mcs"` pointing to `src/bin/git_mcs.rs`.
  - (Optional: add `flate2` to workspace dependencies if `--metric zlib` is enabled.)
- **Add `crates/commit-untangle-cli/src/bin/git_mcs.rs`:**
  - Minimal entrypoint calling `commit_untangle_cli::entrypoint_mcs(std::env::args_os())`.
- **Add `crates/commit-untangle-cli/src/mcs.rs`:**
  - `clap` subcommand definitions (`Derive`, `Show`, `Verify`, `Apply`, `List`, `Rm`).
  - Iterative orchestration loop connecting `GitCliBackend`, `McsWorktreeEvaluator`, `SemanticModel`, and `McsScript`.
  - Human-readable stderr progress output (iteration table: iter #, mode, status, body/residual/total bytes, ratio) and `--json` stdout report.
- **Update `crates/commit-untangle-cli/src/config.rs`:**
  - Add `McsConfig` resolution across all 5 config layers (`mcs.*` / `[mcs]`).
- **Update `crates/commit-untangle-cli/src/packaging.rs`:**
  - Support `--generate-completions` and `--generate-manpage` for `git-mcs`.
- **Update `crates/commit-untangle-cli/src/chat.rs`:**
  - Optional: register `mcs` in `git-chat` wrapper dispatch alongside `untangle`.

---

## 8. Edge Cases & Mitigations

| Edge Case                                              | Handling                                                                                                                                                                           |
| ------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Binary files & mode changes (`chmod +x`, symlinks)** | `git diff --binary` + `git apply --binary` preserves binary blobs, symlinks (`120000`), and executable bits (`100755`) losslessly in the residual.                                 |
| **Root commits (no parent)**                           | Use Git's canonical empty tree `4b825dc642cb6eb9a060e54bf8d69288fbee4904` as `base_tree`; `McsWorktreeEvaluator` initializes an empty worktree when `base` is the empty tree.      |
| **Merge commits**                                      | Default to first-parent diff (`HEAD^1..HEAD`), matching `git-untangle` target resolution.                                                                                          |
| **Pathspecs (`-- src/`)**                              | Restrict `tip_tree` comparison and residual computation to matching pathspecs (or warn that `git mcs` operates on full-tree diffs by default unless pathspecs are scoped cleanly). |
| **Heredoc delimiter collision**                        | Scan residual bytes for `__MCS_RESIDUAL_EOF__`; fall back to content-hashed delimiter `__MCS_RESIDUAL_<hash>__`.                                                                   |
| **Non-deterministic scripts**                          | Controlled env (`LC_ALL=C`, `TZ=UTC`); optional `--check-determinism` executes `S_best` twice on fresh resets and asserts identical `mid_tree`.                                    |
| **Subdirectory invocation in monorepo**                | `GitCliBackend::discover` resolves `RepoInfo.toplevel`; scripts always execute at repo toplevel so stored notes are directory-independent.                                         |
| **Existing note on commit**                            | Refuse to overwrite unless `--force` is passed (mirrors `git notes add` safety).                                                                                                   |
| **Non-zero residual with `--no-llm`**                  | Valid! Stores a clean baseline MCS note (or deterministic `BULK_REPLACE` seed + residual) so `verify`, `show`, and `apply` work identically offline.                               |
| **Portable `sed -i` (GNU vs BSD)**                     | Probe `sed --version` once during `ToolSandbox` setup and inform the LLM whether `sed` is GNU or BSD (or recommend portable temp-file / `perl` / `python3` when whitelisted).      |

---

## 9. Phased Implementation Milestones & Verification Plan

### Milestone 1: Pure Core Model & MDL Algebra (`commit-untangle-core`)

- Implement `src/mcs.rs`: types, `McsScript::render` / `parse` round-trip, collision-proof heredoc selection, `score_mdl` (`bytes`, `lines`), `lint_script`, and `LessonEntry`.
- **Verification:** Unit tests for render/parse round-trip, heredoc collision handling, MDL comparisons, and static linter rejections (`cargo test -p commit-untangle-core`).

### Milestone 2: Git Notes & Sandboxed Evaluator (`commit-untangle-git`)

- Implement `src/notes.rs` (`read_note`, `write_note`, `remove_note`, `list_notes`, `resolve_tree_oid`, `binary_diff_trees`).
- Implement `src/mcs_runner.rs` (`ToolSandbox` restricted `PATH`, `McsWorktreeEvaluator` reset/exec/residual/round-trip verification, process-group timeout kill).
- **Verification:** Integration tests on temporary Git repos verifying:
  - Notes CRUD in `refs/notes/mcs`.
  - A `sed` script reducing a multi-file change to zero residual.
  - A partial script producing an exact binary-safe residual that round-trips to `tip^{tree}`.
  - Non-whitelisted binary execution failing inside the restricted `PATH`.
  - Timeout killing a hung script cleanly without leaving orphan processes.

### Milestone 3: LLM Integration & Iteration Loop (`commit-untangle-llm` + `commit-untangle-cli`)

- Add `SemanticTask::DeriveMcsScript`, `mcs_proposal_schema`, and `build_mcs_iteration_prompt`.
- Implement the iterative derivation loop in `commit-untangle-cli/src/mcs.rs` with `MockModel` / `ReplayModel` / `RecordingModel` support.
- **Verification:** Deterministic cassette/mock tests covering:
  - Multi-iteration improvement (`replace` → `append` → `done`).
  - Rejected iteration (runtime error and MDL regression) populating the Lessons Learned Log and recovering on the next iteration.
  - Early stop on zero residual and on `max_stalls`.

### Milestone 4: Full `git mcs` CLI, Config & Packaging (`commit-untangle-cli`)

- Wire `git-mcs` binary (`src/bin/git_mcs.rs`) and subcommands (`derive`, `show`, `verify`, `apply`, `list`, `rm`).
- Extend `config.rs` with `mcs.*` / `[mcs]` 5-layer config and `packaging.rs` with completions + manpage.
- **Verification:** End-to-end CLI tests in `crates/commit-untangle-cli/tests/` invoking the compiled `git-mcs` binary (including `git mcs derive --replay-llm`, `git mcs verify`, `git mcs show --body-only`, `git mcs apply --body-only`, `git mcs list`, `git mcs rm`).

### Milestone 5: Polish & Extensions

- Add `--metric zlib` (if `flate2` is added), `--check-determinism`, and `classify.rs`-powered deterministic pattern hints for Iteration 1 / `--no-llm`.
- Wire `git chat mcs ...` dispatch in `chat.rs` and update `README.md` with `git mcs` installation, usage, and notes sharing examples.
