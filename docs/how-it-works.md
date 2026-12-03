# How `git-untangle` and `git-mcs` Work

> **A guided walkthrough for developers** who have stared down a 2,000-line commit and wished Git could explain _what actually happened_—without ever risking a single lost byte.

---

## The Problem Every Developer Knows

Picture a Tuesday afternoon code review. You open a commit (or a feature branch) and see:

```text
47 files changed, 1,840 insertions(+), 1,620 deletions(-)
```

Somewhere inside that wall of red and green are five completely different things mashed together:

1. A directory got reorganized (`src/old_auth.rs` moved to `src/auth.rs`).
2. `LegacyClient` was renamed to `HttpClient` in 40 places.
3. Someone's editor reformatted whitespace in 6 files.
4. A real 30-line feature (`RetryPolicy`) and its unit tests were added—along with a subtle 2-line edge-case fix.
5. `Cargo.lock` regenerated 900 lines.

Trying to work with a commit like this hurts in every direction:

- **Code review** turns into skimming and hoping you didn't miss a bug hiding inside a rename.
- **`git bisect`** lands on the monster commit and tells you _"the bug is somewhere in these 47 files."_
- **Cherry-picking** the bug fix onto a release branch triggers a cascade of merge conflicts against the rename and formatting changes.

### Why It's Worth Understanding What Comes Next

`git-untangle` and `git-mcs` attack this problem from two complementary angles:

- **`git untangle`** breaks a tangled commit (or an entire messy branch) into a **clean graph of small, single-purpose commits**—automatically separating mechanical noise from real logic, ordering definitions before uses, and optionally running your compiler or test suite at every intermediate step to _prove_ each commit builds.
- **`git mcs`** (_Minimum Change Script_) compresses a huge, repetitive commit into a **tiny, runnable shell script plus an exact residual patch**—so instead of reading 400 identical lines of diff, you read a 2-line `sed` or `ast-grep` command plus the 8 hand-written lines that didn't fit the pattern. You can even replay _just_ the scripted refactor onto another branch.

And here is the guarantee that makes both tools safe to trust on real repositories:

> **Git is the execution substrate, Rust owns the invariants, and the LLM only proposes ideas.**

Neither tool lets an AI freely edit your source code. Every single output is mathematically and mechanically verified to reproduce your original commit **byte-for-byte** (`HEAD^{tree} == original^{tree}`). Better yet, `git untangle` has a full deterministic core that works with `--no-llm` (zero API keys, zero network), and `git mcs` stores its scripts in Git notes (`refs/notes/mcs`) without rewriting a single commit SHA.

Let's walk through how each algorithm works under the hood—and why each piece of the design pays off.

---

## Part 1: How `git untangle` Works

To make this concrete, imagine we run `git untangle` on the 47-file monster commit above. We want to go from one monolithic diff to a clean, parallel commit graph where every step makes sense on its own.

```mermaid
flowchart TD
    A["1. Zero-Context Hunks & Rename Split<br/>Turn the diff into conflict-free building blocks"] --> B["2. Mechanical & Generated Filter<br/>Skim off moves, whitespace, reorders, bulk renames, lockfiles"]
    B --> C["3. Multi-Signal Clustering<br/>Group related semantic hunks (+ optional LLM refinement)"]
    C --> D["4. Dependency Graph & Cycle Contraction<br/>Order defs before uses; keep independent work parallel"]
    D --> E["5. Build Verification & 4-Tier Repair<br/>Optional: compile every step and auto-fix ordering"]
    E --> F["6. Commit DAG Materialization<br/>Emit real Git commits and prove exact tree equality"]
```

### Step 1: The Trick That Eliminates Merge Conflicts Forever

**Why this matters:** If you've ever tried to split a commit manually with `git add -p` or `git rebase -i`, you know the pain: hunks depend on surrounding context lines, so reordering them causes patch failures and merge conflicts.

`git-untangle` sidesteps that entire problem with one foundational idea: **zero-context hunks anchored to the base file.**

Instead of standard unified diffs (which carry 3 lines of context above and below), `git-untangle` extracts every modified text file using `git diff -U0`. Each hunk is just a non-overlapping slice of the _original_ base file: _"replace lines `[start .. start + old_count)` with `new_lines`."_

Because two hunks from the same `-U0` diff **never overlap** in the base file, something wonderful happens:

> **Any subset of hunks can be applied in any order and produces the exact same file—with zero merge conflicts, ever.**

On top of that, `git-untangle` decouples **file renames** from **file edits**:

- If `src/old_auth.rs` was moved to `src/auth.rs` _and_ edited, that becomes one pure `MOVE` item (`old_path -> new_path`) plus separate content-hunk items.
- That means the rename can become its own clean `git mv` commit, and the content edits apply cleanly whether they land before or after the move.

Before doing any clustering or AI work, `git-untangle` runs a **round-trip check**: it applies all extracted hunks to the base file in memory and asserts the result matches the tip file **byte-for-byte** (preserving `\r\n` vs. `\n`, missing final newlines, executable bits, and symlinks). For binary files, type changes, or anything that doesn't round-trip cleanly, it safely falls back to a single whole-file replacement item.

**The payoff:** From this point on, the entire commit is just a set of atomic `ChangeItem`s that can be shuffled, grouped, and replayed in any combination without _ever_ risking a corrupted file or a failed patch.

---

### Step 2: Skimming Off the Noise Deterministically

**Why this matters:** In most giant commits, 60–80% of the diff isn't "real logic"—it's mechanical churn. Pulling that noise out first shrinks the problem dramatically and makes the remaining diff much easier for both heuristics and humans (or LLMs) to understand.

Without calling any LLM, `git-untangle` inspects every hunk and classifies the obvious mechanical patterns:

| Kind                 | How it's detected                                                                                                                                                                                                                                    | Example                                       |
| -------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------- |
| **`MOVE`**           | `old_path != new_path` from `git diff -M`                                                                                                                                                                                                            | `src/old_auth.rs -> src/auth.rs`              |
| **`WHITESPACE`**     | Strip all whitespace from removed and added bytes; if identical, it's pure formatting                                                                                                                                                                | Re-indenting a block                          |
| **`REORDER`**        | Same number of lines ($\ge 2$), different order, but identical when sorted                                                                                                                                                                           | Alphabetizing `use` / `import` statements     |
| **`BULK_REPLACE`**   | Find the longest common prefix & suffix of each changed line, back off to identifier boundaries (`[A-Za-z0-9_]`) so partial words aren't sliced, and check if the same `a -> b` replacement appears in $\ge 3$ hunks (configurable via `--bulk-min`) | `LegacyClient` → `HttpClient` across 40 hunks |
| **Generated / Lock** | Path matches lockfiles (`Cargo.lock`, `package-lock.json`, `go.sum`, `*.lock`) or vendored/generated paths (`*.pb.go`, `node_modules/`, `vendor/`)                                                                                                   | 900 lines of `Cargo.lock`                     |

Each mechanical category becomes its own crisp operation (for example, one operation for all moves, one for whitespace, one per distinct bulk replacement `s/LegacyClient/HttpClient/`, and one for generated/lock files).

---

### Step 3: Grouping What Belongs Together (Clustering)

**Why this matters:** After Step 2, only the _semantic_ hunks remain—the actual feature code, bug fixes, and tests. Now we need to group hunks that belong to the same logical change (e.g., adding `RetryPolicy` and wiring it into `fetch()`), while keeping unrelated changes apart.

#### Deterministic multi-signal clustering

`git-untangle` extracts significant identifiers (ignoring common language keywords and short tokens) and rough symbol definitions from each hunk, then scores pairs of hunks using three signals:

1. **Shared rare identifiers (TF-bounded Jaccard similarity):** Two hunks that both mention `RetryPolicy` or `backoff_ms` get a strong similarity boost. Ubiquitous project-wide names (appearing in too many hunks) are filtered out via an inverted-index frequency cap so everything doesn't collapse into one giant blob.
2. **Definition-to-reference affinity (`+0.5`):** If hunk A defines a symbol that hunk B references, they pull toward each other.
3. **Intra-file proximity (`+0.3`):** Two hunks within 3 lines of each other in the same file are likely part of the same edit.

Pairs whose combined score meets the similarity threshold (default `0.5`, tunable via `--similarity`) are joined using a Union-Find (disjoint-set) structure. If a cluster grows too large (default `> 40` items), `git-untangle` automatically ratchets the threshold up by `+0.2` and recursively splits that cluster so it stays digestible.

#### Optional LLM refinement—with a mathematical leash

If you pass `--model ...` (instead of `--no-llm`), the LLM reviews the deterministic clusters and can propose constrained graph patches:

- `merge_clusters` (e.g., _"these two clusters are both part of the retry feature"_)
- `split_cluster` (e.g., _"pull this unrelated 2-line bug fix out of the feature cluster"_)
- `move_items`
- Human-readable commit subjects, descriptions, categories, and **`suspicious` flags** (calling out sneaky behavioral changes hiding inside a refactor).

Crucially, **Rust enforces the Total Partition invariant**:

- Unknown item IDs are ignored.
- Duplicate assignments are deduplicated.
- Any item the LLM forgets to include is automatically placed back into its original cluster.

The LLM can improve the _story_, but it can **never** drop a line of code or invent new code.

---

### Step 4: Ordering Dependencies—Without Forcing a Fake Linear Chain

**Why this matters:** Grouping hunks into operations isn't enough; order matters. You can't commit a call to `RetryPolicy::new()` before the commit that defines `RetryPolicy`, and you can't delete `old_helper()` before removing its last caller. At the same time, two completely independent changes (like a bug fix and a README update) _shouldn't_ be forced into a fake sequential dependency—keeping them parallel makes the history honest and makes cherry-picking easy.

`git-untangle` builds a **Directed Acyclic Graph (DAG)** of operations:

1. **Syntactic dependencies (deterministic):**
   - **Definition-before-use (`A -> B`):** If operation A adds a definition of symbol `X` and operation B adds a reference to `X`, add edge `A -> B`.
   - **Removal-after-last-use (`B -> A`):** If operation B removes a reference to `X` and operation A removes the definition of `X`, add edge `B -> A` (stop calling it before deleting it).
2. **Cycle contraction (Tarjan's SCC):** What if operation A and operation B mutually depend on each other (for example, two mutually recursive types, or a tightly coupled signature change)? Neither can legally come before the other—they are really _one_ atomic change. `git-untangle` runs **Tarjan's Strongly Connected Components** algorithm to find any directed cycle and merges the operations in that cycle into a single operation.
3. **Optional LLM semantic edges:** Some dependencies are invisible to token matching—like a config key read from a string literal, a database migration, or a test that asserts new behavior. When enabled, the LLM can propose additional semantic edges and a preferred human reading order. Before accepting _any_ LLM edge `A -> B`, Rust checks whether `B` can already reach `A`. If adding the edge would create a cycle, it is rejected immediately.

The result is guaranteed to be a strict DAG, which can also be deterministically linearized (using Kahn's topological sort with a priority queue that puts pure moves and mechanical ops first, semantic ops in the middle, and generated lockfiles last).

---

### Step 5: Proving Every Step Builds (Closed-Loop Verification & 4-Tier Repair)

**Why this matters:** Static heuristics are fast and language-agnostic, which means they can occasionally miss language-specific rules—like a Rust trait implementation in another file, a TypeScript type narrowing change, or a macro expansion. If you want a commit history where `git bisect` never hits a broken build, you want the _actual compiler_ to sign off on every intermediate state.

When you pass `--verify "cargo check --quiet"` (or `npm test`, `go test ./...`, etc.):

1. `git-untangle` checks out `T_base` in an isolated scratch worktree and confirms the baseline builds. (If the parent commit was already broken, it skips verification cleanly instead of crashing.)
2. It replays the operations one by one in topological order—writing only the files that changed at each step—and runs your verification command.
3. If operation `F` fails to build, `git-untangle` doesn't just give up. It runs a **4-tier repair cascade** using the compiler output and the list of later operations `L`:

   - **Tier 1 (Missing symbol):** Scan the compiler error for identifiers defined by a later operation `P` in `L`. Pull `P` before `F` (or merge `P` into `F` if `F` already precedes `P`).
   - **Tier 2 (Premature deletion):** If Tier 1 didn't match, check if the compiler complained about a symbol deleted by `F` that a later operation `P` stops referencing. Pull `P` before `F`.
   - **Tier 3 (LLM diagnosis):** If still unresolved and LLM mode is on, show the compiler error tail and the later operations to the LLM to ask which operation `F` depends on.
   - **Tier 4 (Guaranteed convergence fallback):** If none of the above identifies the culprit, merge the very next operation in `L` directly into `F`.

4. Any newly formed cycle is contracted, and verification retries from the top.

Because every repair step either adds a valid edge to a finite DAG or strictly reduces the number of operations by merging two of them, **the repair loop is mathematically guaranteed to terminate.**

---

### Step 6: Materializing the Commit DAG Back Into Git

Finally, `git-untangle` turns the verified operation graph into real Git commits:

```mermaid
flowchart LR
    Base(["Original Base (T_base)"])
    Op1["op1: Move src/old_auth.rs"]
    Op2["op2: Bulk rename LegacyClient -> HttpClient"]
    Op3["op3: Add RetryPolicy"]
    Op4["op4: Independent 2-line bug fix"]
    M1(["Merge prerequisites"])
    Op5["op5: Add RetryPolicy unit tests"]
    Head(["Final Sink Merge<br/>Exact match: T_tip^{tree}"])

    Base --> Op1
    Base --> Op2
    Base --> Op4
    Op1 --> Op3
    Op2 --> Op3
    Op3 --> M1
    M1 --> Op5
    Op5 --> Head
    Op4 --> Head
```

- **Transitive reduction** strips redundant dependency edges so the Git graph stays clean and minimal.
- **Parallel branches** stay parallel: independent operations branch straight off `T_base`.
- **Conflict-free merges:** Whenever an operation has multiple prerequisites (or when all final "sink" operations join at the end), `git-untangle` materializes the exact union tree directly from the zero-context hunks—no 3-way merge heuristics needed.
- **Dual verification:** It verifies both in memory _and_ by comparing Git's own tree object ID (`<untangled_head>^{tree} == <original_tip>^{tree}`).
- **Non-destructive history via `git replace`:** `git-untangle` writes a branch (`untangle/<short-id>`), and when you pass `--replace` it also installs a `refs/replace/<orig-oid>` reference so `git log` and `git show` transparently display the untangled history without rewriting your real commit SHAs.

---

## Part 2: How `git mcs` Works

Now suppose you have a different kind of monster commit.

Maybe someone migrated an API across 300 files, updated a field across 80 JSON configs, and also made 12 lines of hand-crafted edge-case tweaks. Even after `git untangle` separates the bulk rename from the rest of the branch, that bulk operation is still **300 files of diff**.

- Reading 300 hunks to verify that _every single one_ followed the rule is tedious and error-prone.
- Replaying that same migration onto another long-lived branch with `git cherry-pick` will fail with conflicts on any file that changed in the meantime.

### The Core Insight: Minimum Description Length (MDL)

In information theory, **Minimum Description Length** says that the best explanation of data is the shortest program that reproduces it.

Applied to a Git commit: instead of describing a 50 KB change by listing all 50 KB of changed lines, describe it in **two parts**:

1. **The Script Body (`# --- MCS BODY ---`):** A short, deterministic shell script using standard Unix tools (`sed`, `awk`, `jq`, `find`) or whitelisted codemod tools (`ast-grep`, `gofmt`, `rustfmt`, etc.) that performs the mechanical bulk of the change.
2. **The Residual (`# --- MCS RESIDUAL ---`):** Whatever exact difference _remains_ after running the script on `base`, compared to the real `tip`.

Here is what a real Minimum Change Script looks like (stored directly as an executable Git note in `refs/notes/mcs`):

```bash
#!/usr/bin/env bash
# mcs:version 1
# mcs:base 8f3a1c2d...
# mcs:tip  1a2b3c4d...
# mcs:baseline-cost 48210
# mcs:body-cost 164
# mcs:residual-cost 412
# mcs:total-cost 576
# mcs:ratio 0.0119
set -euo pipefail

# --- MCS BODY ---
find src -name '*.rs' -print0 | xargs -0 sed -i 's/LegacyClient/HttpClient/g'
jq '.api_version = "2.0"' config.json > config.json.tmp && mv config.json.tmp config.json

# --- MCS RESIDUAL ---
git apply --unidiff-zero --binary --allow-empty - <<'__MCS_RESIDUAL_EOF__'
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -12,0 +13,2 @@
+// Edge case: preserve backwards-compatible type alias
+pub type LegacyClient = HttpClient;
__MCS_RESIDUAL_EOF__
```

**Look at what just happened (the carrot):**

1. **A 48 KB diff compressed to 576 bytes (1.2% of original size).** You can review the entire commit in 10 seconds.
2. **The residual automatically spotlights the human exceptions.** Everything mechanical got absorbed by the 2-line script body; the _only_ thing left in the residual is the hand-written backwards-compatibility alias you actually need to think about!
3. **You can replay _only_ the rule onto another branch.** Running `git mcs apply HEAD --body-only` executes the `find`/`sed`/`jq` body on your current branch—handling even brand-new files that didn't exist when the original commit was written.
4. **It is 100% lossless.** Because the residual is computed automatically by Git against `tip_tree`, running the full script (body + residual) on `base` reproduces `tip_tree` **byte-for-byte**.

---

### How the Residual Stays Tiny

`git-mcs` doesn't just dump a naive unified diff into the residual. It computes an **Optimized Residual** across three compact representations:

- **Pure deletions** become one-line `rm -f -- '<path>'` commands (much smaller than a diff repeating every deleted line of a removed file).
- **Whole-file replacements** use `cat > '<path>' <<'__MCS_FILE_EOF__'` whenever writing a regular UTF-8 file outright is smaller than a `-U0` diff (with collision-proof heredoc delimiters).
- **Everything else** (partial edits, binary files, mode changes) uses a zero-context binary-safe `git apply --unidiff-zero --binary` patch.
- **Zero-residual elision:** If the script body alone reproduces `tip_tree` with zero differences, the `# --- MCS RESIDUAL ---` section is omitted completely.

---

### The Objective Function: No Hand-Waving Allowed

How does `git-mcs` decide whether a candidate script is actually better? It measures the **MDL score**:

$$\text{Score} = \text{cost}(\text{Body}) + \text{cost}(\text{Residual})$$

where `cost` is measured in raw `bytes` (default) or `lines` (`--metric lines`).

- **Iteration 0 (Baseline):** Start with an empty script body (`""`). The residual is the full diff from `base` to `tip`. That gives the baseline score $L_0$.
- **Strict monotonic improvement:** A proposed script replaces the current champion **if and only if** it runs cleanly, passes round-trip verification, and **strictly reduces** the total score. If a 400-byte script only shaves 150 bytes off the residual, it made things _worse_ and is thrown away.

---

### The Iterative Derivation Loop (Propose → Sandbox → Verify → Learn)

Deriving the shortest script is an iterative feedback loop where the LLM proposes hypotheses and Rust acts as an unforgiving referee:

```mermaid
flowchart TD
    Start["Compute baseline residual R_0<br/>(empty body -> full diff)"] --> Loop{"Iterations left<br/>& stalls < max_stalls<br/>& residual non-empty?"}
    Loop -- No --> Done["Clean-room verify full script == tip_tree<br/>Store in Git note (refs/notes/mcs)"]
    Loop -- Yes --> Prompt["Build prompt:<br/>• Whitelisted tools + GNU/BSD sed flavor<br/>• Current best script & score<br/>• Budgeted residual + pattern hints<br/>• Lessons Learned Log"]
    Prompt --> LLM["LLM proposes:<br/>replace | append | done"]
    LLM -- done --> Done
    LLM -- "replace / append" --> Lint["Static linter + bash -n syntax check"]
    Lint -- Fail --> Reject["Discard candidate<br/>Record reason in Lessons Log<br/>stalls += 1"]
    Lint -- Pass --> Exec["Reset scratch worktree to base<br/>Run script in restricted-PATH sandbox"]
    Exec -- "Error / timeout" --> Reject
    Exec -- "Exit 0" --> Resid["Stage output -> mid_tree<br/>Compute optimized residual to tip_tree<br/>Verify residual round-trips to tip_tree"]
    Resid --> Score{"New total score<br/>< best score?"}
    Score -- No --> Reject
    Score -- Yes --> Accept["New champion!<br/>Record win in Lessons Log<br/>stalls = 0"]
    Reject --> Loop
    Accept --> Loop
```

Three engineering details make this loop work reliably in the real world:

1. **Defense-in-Depth Tool Sandbox:**
   Candidate scripts never run in your working tree and never see your full `PATH`. `git-mcs` creates a scratch Git worktree and a temporary `bin/` directory containing symlinks **only** to approved tools (standard POSIX text/file utilities like `sed`, `awk`, `jq`, `find`, `grep`, plus any extras you explicitly allow with `--allow-tool ast-grep`). A static pre-flight linter blocks absolute binary paths outside the worktree, `PATH=` tampering, `..` path escapes, and `.git` writes; `bash -n` checks syntax; and execution runs under clean locale/timezone (`LC_ALL=C`, `TZ=UTC`) with a hard process-group timeout.

2. **The Lessons Learned Log:**
   When a candidate script fails or fails to compress, `git-mcs` doesn't just say _"try again."_ It appends a structured entry to the **Lessons Learned Log**—for instance: _"Iteration 2 (`replace`): rejected — candidate total 5,120 bytes > best 4,800 bytes; script over-matched `FooBar` in `src/bar.rs`, creating 12 extra residual hunks."_ On the next iteration, the model sees exactly what went wrong and tightens its regex or switches tools.

3. **Clean-Room Final Verification & Non-Destructive Storage:**
   Before saving anything, `git-mcs` executes the _entire_ final assembled script (header + body + residual) from scratch on `base` and asserts that `git write-tree` equals `tip^{tree}` (and with `--check-determinism`, runs it twice to prove repeatability). The verified script is written to `refs/notes/mcs`—leaving commit SHAs untouched and shareable via `git push origin refs/notes/mcs`.

And if you want to _see_ the script body and the manual residual as two separate commits in `git log`, `git mcs split` replays the body into an `mcs:body` commit and the residual into an `mcs:residual` commit via `git replace`.

---

## Part 3: When to Use Which (and How They Fit Together)

Both tools share the same philosophy—**exact tree equivalence, deterministic invariants, optional LLM intelligence**—but solve different halves of the "tangled commit" problem:

| Situation                                                                                                            | Best Tool                                                   | What You Get                                                                                                                           |
| -------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| A commit or branch mixes **multiple distinct concerns** (feature + bugfix + refactor + tests + lockfile)             | **`git untangle`**                                          | A clean, parallel commit DAG where each commit has one intent and optionally builds on its own                                         |
| A commit has **huge repetitive/mechanical edits** (bulk API migration, config rewrites) with a few manual edge cases | **`git mcs`**                                               | A compact executable script + tiny residual that spotlights exceptions and can be replayed onto other branches                         |
| You want to **audit history without rewriting SHAs**                                                                 | **`git mcs`** (notes) or **`git untangle`** (`git replace`) | Collaborators keep exact commit SHAs while gaining structured, inspectable views of history                                            |
| You have a **messy multi-commit branch** with both mixed concerns _and_ big codemods                                 | **Both**                                                    | Use `git untangle` to separate independent concerns, and `git mcs` (or `git mcs split`) to compress and replay repetitive bulk changes |

---

## Try It Yourself in 30 Seconds

You don't need an API key to see the deterministic core in action:

```bash
# 1. Deterministically untangle HEAD (zero LLM calls, zero network)
git untangle HEAD --no-llm

# 2. Untangle and verify every intermediate operation compiles
git untangle HEAD --no-llm --verify "cargo check --quiet"

# 3. With an LLM: refine clusters, semantic edges, and commit messages
git untangle HEAD --model anthropic::claude-sonnet-4-5 --verify "cargo check --quiet"

# 4. Derive a Minimum Change Script for HEAD and inspect its compression stats
git mcs HEAD --model anthropic::claude-sonnet-4-5
git mcs show HEAD --stats

# 5. Replay ONLY the scripted refactor onto another branch
git mcs apply HEAD --body-only

# 6. Explode a commit with an MCS note into mcs:body + mcs:residual commits
git mcs split HEAD
```

---

## Further Reading

- **Command References:** [`git-untangle`](commands/git-untangle.md) · [`git-mcs`](commands/git-mcs.md)
- **Formal Specifications:** [Commit Decomposition Algorithm Specification](../algorithm.md) · [Minimum Change Script (`git mcs`) Plan](../MCS-plan.md)
- **Architecture:** [Software Design & Architecture](../design.md)
