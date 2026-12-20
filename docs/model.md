# Model & Algorithm Specification

This document defines the formal domain model, invariants, and algorithms underlying **Git Untangle** (commit DAG decomposition) and **Minimum Change Script (MCS)** (iterative MDL script synthesis). It is intentionally independent of programming language, repository layout, and user-interface concerns.

For deeper mathematical derivations and worked developer walkthroughs, see the companion documents [Algorithm Specification](../algorithm.md), [Minimum Change Script Plan](../MCS-plan.md), and [How `git-untangle` and `git-mcs` Work](./how-it-works.md).

---

## 1. Problem Formulation

Given a version-controlled repository and a pair of tree states $(T_{\text{base}}, T_{\text{tip}})$ representing either a single commit or a multi-commit range:

1. **Commit Decomposition (`untangle`)** transforms the net delta $T_{\text{base}} \to T_{\text{tip}}$ into a Directed Acyclic Graph $G = (\mathcal{O}, E)$ of atomic, single-intent **Operations**, materialized into a commit DAG whose sink tree equals $T_{\text{tip}}$ byte-for-byte.
2. **Minimum Change Script (`mcs`)** synthesizes a compact, deterministic transformation program $P$ (composed of a short executable script body $B$ and an automatically computed exact residual $R$) such that $P(T_{\text{base}}) = T_{\text{tip}}$ byte-for-byte and the description length $|B| + |R|$ is strictly minimized relative to the raw diff $|D|$.

Both models obey a single architectural separation:

> **The version-control graph is the execution substrate, the deterministic core enforces all structural and byte-exactness invariants, and any optional AI model acts strictly as a constrained proposal engine.**

---

## 2. Domain Model & Core Entities

### 2.1 Byte vs. Display Representation

- **`ByteBuf`**: Canonical raw byte sequence for all file blobs, diff lines (preserving `\r\n` vs. `\n` and missing-EOF-newline states), and emitted patches. All equality assertions and state reconstructions operate exclusively on `ByteBuf`.
- **`DisplayStr`**: Lossy UTF-8 projection used strictly for lexical tokenization, symbol extraction, human-readable summaries, and optional LLM prompts.

### 2.2 Decomposition Entities

```mermaid
erDiagram
    ResolvedTarget ||--o{ FileChange : "net tree delta"
    FileChange ||--o{ ChangeItem : "decomposes into"
    ChangeItem }o--|| Operation : "partitioned into"
    Operation ||--o{ DependencyEdge : "ordered by"
    ChangeGraph ||--o{ Operation : "vertices O"
    ChangeGraph ||--o{ DependencyEdge : "edges E"
```

- **`ResolvedTarget`**: Encapsulates `(base, tip, is_range, symmetric, base_is_ancestor, commits[])` resolved from a single revision, `A..B`, or symmetric merge-base `A...B`.
- **`ZeroContextHunk`**: A contiguous replacement anchored to `old_content` with zero context lines: `(start, old_count, new_start, old_lines[], new_lines[])`. Because zero-context hunks from a single base-to-tip diff never overlap in `old_content`, they form a commutative edit algebra.
- **`FileChange`**: Per-path delta carrying `status` (`A`, `D`, `M`, `R`), `old_path`/`new_path`, tree entry modes (`100644`, `100755`, `120000`, `160000`), `old_content`/`new_content`, optional `move_item`, zero or more `hunk_items`, optional `whole_file_item` (for additions, deletions, binaries, or type changes), and a `generated` flag.
- **`ChangeItem`**: The atomic unit of decomposition (`id`, `kind`, `file`, optional `hunk`, `removed_bytes`, `added_bytes`, optional literal substitution `(a, b)`, deterministic `SHA-1` fingerprint, and derived lexical token/symbol sets).

| `ItemKind`     | Mechanical | Granularity | Semantics                                                                            |
| :------------- | :--------: | :---------- | :----------------------------------------------------------------------------------- |
| `EDIT`         |     No     | Hunk        | Semantic textual modification                                                        |
| `WHITESPACE`   |    Yes     | Hunk        | Pure whitespace change (bytes identical after stripping whitespace)                  |
| `REORDER`      |    Yes     | Hunk        | Pure line permutation ($\ge 2$ lines; multiset of lines unchanged)                   |
| `BULK_REPLACE` |    Yes     | Hunk        | Identifier-bounded literal substitution $a \mapsto b$ occurring $\ge k_{\min}$ times |
| `MOVE`         |    Yes     | Path        | Pure file rename `old_path -> new_path` orthogonal to content hunks                  |
| `ADD_FILE`     |     No     | Whole file  | Creation of a new file                                                               |
| `DELETE_FILE`  |     No     | Whole file  | Deletion of an existing file                                                         |
| `REPLACE_FILE` |     No     | Whole file  | Atomic binary, mode/type-change, or non-round-trippable replacement                  |

- **`Operation`**: A non-empty subset of `ChangeItem`s representing one coherent logical change (`id`, `name`, `description`, `category`, `item_ids`, `mechanical`, `rule`, `confidence`, `verified`, `suspicious`).
- **`ChangeGraph`**: Directed graph $G = (\mathcal{O}, E)$ where each edge $(u, v, \text{kind}, \text{reason}) \in E$ asserts that operation $u$ must precede operation $v$ (`syntactic`, `structural`, `semantic`, or `verification`).

---

## 3. Formal Invariants

### 3.1 Commit Decomposition Invariants

| ID     | Name                     | Formal Statement                                                                                                                                                                                                        |
| :----- | :----------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **I1** | **Total Partition**      | After partitioning, $\mathcal{O} = \{O_1, \dots, O_m\}$ is an exact partition of $\mathcal{I}$: $\bigcup_k O_k = \mathcal{I}$, $O_j \cap O_k = \emptyset$ ($j \neq k$), and $O_k \neq \emptyset$.                       |
| **I2** | **Subset Commutativity** | For every file $f$ and every subset $S \subseteq \mathcal{I}$, the materialized file state $\text{fileState}(f, S)$ is uniquely determined and independent of the order in which items of $S$ are accumulated.          |
| **I3** | **Boundary Identity**    | $\text{fileState}(f, \emptyset) = \text{state}(f, T_{\text{base}})$ and $\text{fileState}(f, \mathcal{I}) = \text{state}(f, T_{\text{tip}})$ byte-for-byte for every file $f$.                                          |
| **I4** | **DAG Acyclicity**       | Prior to linearization and commit emission, $G = (\mathcal{O}, E)$ is strictly acyclic. Any syntactic or verification-induced cycle is contracted into a single operation; any cycle-inducing LLM proposal is rejected. |
| **I5** | **Git Tree Equivalence** | The final sink commit $C_{\text{head}}$ satisfies $C_{\text{head}}\text{^{tree}} = T_{\text{tip}}\text{^{tree}}$ across all blobs, paths, and tracked file modes.                                                       |

### 3.2 Minimum Change Script Invariants

| ID     | Name                          | Formal Statement                                                                                                                                                                      |
| :----- | :---------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **M1** | **Exact Reconstruction**      | Executing body $B$ on $T_{\text{base}}$ in a restricted sandbox and then applying residual $R$ yields $T_{\text{tip}}$ byte-for-byte.                                                 |
| **M2** | **Monotonic MDL Improvement** | A candidate $(B', R')$ replaces incumbent $(B, R)$ iff $\text{cost}(B', R') \le \text{cost}(B, R) - \delta_{\min}$ ($\delta_{\min} \ge 1$) under the chosen metric (bytes or lines).  |
| **M3** | **Non-Destructive Storage**   | Accepted scripts are attached as Git notes (`refs/notes/mcs`); existing commit OIDs and parent chains are never mutated unless the user explicitly invokes `--split` (`git replace`). |

---

## 4. Commit Decomposition Pipeline

```mermaid
flowchart TD
    S0["Stage 0: Target & Range Resolution<br/>Resolve (T_base, T_tip) & commit context"]
    S1["Stage 1: Extraction & Classification<br/>-U0 hunks, round-trip check, MOVE/WS/REORDER/BULK"]
    S2["Stage 2: Partitioning & Clustering<br/>Isolate mechanical/generated; Jaccard + Union-Find + optional LLM"]
    S3["Stage 3: Dependency Graph & Ordering<br/>Def-before-use, Tarjan SCC contraction, Kahn topo sort"]
    S4["Stage 4: Build Verification & Repair (Optional)<br/>Worktree replay & 4-tier repair cascade"]
    S5["Stage 5: DAG Materialization<br/>Transitive reduction, prerequisite merges, sink commit, tree assertion"]

    S0 --> S1 --> S2 --> S3 --> S4 --> S5
```

### 4.1 Zero-Context Hunk Algebra & Round-Trip Verification

For each modified text file, zero-context hunks are extracted directly from the base-to-tip diff. Given any subset $H \subseteq \text{hunks}(f)$, hunks are sorted by `(start, old_count)` and applied in a single forward pass over base lines, copying untouched slices verbatim and splicing `new_lines` in place of `[start .. start + old_count)`.

Because no two hunks share a base line range, the reconstruction function $\text{apply}(f_{\text{base}}, H)$ is:

- **Conflict-free** for all $2^{|\text{hunks}(f)|}$ subsets.
- **Order-independent** (invariant **I2**).
- **Verified upfront**: before Stage 2, the engine asserts $\text{apply}(f_{\text{base}}, \text{all\_hunks}) = f_{\text{tip}}$ byte-for-byte; any file failing round-trip (binary, encoding anomaly, mode/type change) falls back to an atomic `REPLACE_FILE` item, preserving **I3**.

File renames (`old_path != new_path`) are decomposed into an orthogonal `MOVE` item plus independent content hunks. Path resolution during materialization maps a file to `new_path` iff its `MOVE` item is in $S$, and `old_path` otherwise.

### 4.2 Mechanical Classification

Deterministic detectors isolate low-signal churn before semantic clustering:

- **`WHITESPACE`**: `strip_ws(removed_bytes) == strip_ws(added_bytes)`.
- **`REORDER`**: $|old\_lines| = |new\_lines| \ge 2$, line sequences differ, but sorted multisets are identical.
- **`BULK_REPLACE`**: Compute longest common prefix and suffix on changed line pairs, back off to identifier boundaries (`[A-Za-z0-9_]`), and promote any literal substitution $(a, b)$ occurring in at least `bulk_min` (default `3`) hunks.
- **Generated / Lockfiles**: Path-pattern matching for lockfiles and vendored/generated directories.

### 4.3 Multi-Signal Clustering & Constrained Proposal Algebra

Remaining semantic items are clustered using an inverted index of significant identifiers (filtering language stopwords and high-frequency project-wide tokens to prevent giant-component collapse). Pairwise similarity combines:

$$
\text{sim}(u, v) = J_{\text{TF}}(u, v) + 0.5 \cdot \mathbb{I}[\text{def-ref}(u, v)] + 0.3 \cdot \mathbb{I}[\text{same\_file} \land \text{line\_gap}(u, v) \le 3]
$$

Pairs meeting threshold $\tau$ (default `0.5`) are unioned via disjoint-set (Union-Find). Any cluster exceeding `max_cluster_size` (default `40`) is recursively re-clustered with threshold $\tau + 0.2$ until bounded.

When an LLM is enabled, it operates strictly through a **constrained proposal algebra**:

- `merge_clusters(ids[])`
- `split_cluster(id, partitions[][])`
- `move_items(item_ids[], target_op)`

Every proposal is validated against **I1** (no dropped, duplicated, or invented `ChangeItem` IDs) before acceptance; invalid proposals are rejected deterministically.

### 4.4 Syntactic Dependencies, SCC Contraction & Linearization

1. **Syntactic Edges**: For any symbol $s$ defined in operation $A$ and newly referenced in operation $B$ ($A \neq B$), add edge $A \to B$ (def-before-use). Symmetrically, if $A$ drops a reference to $s$ and $B$ removes the definition of $s$, add $A \to B$ (use-removal before def-removal). Mechanical placement (`first` or `last`) adds soft ordering preferences.
2. **SCC Contraction**: Tarjan's algorithm identifies strongly connected components with $|C| > 1$ (mutually dependent operations) and contracts each SCC into a single merged operation, enforcing **I4**.
3. **Optional Semantic Edges**: An LLM may propose additional edges $(u, v)$ and tie-break priorities; any edge creating a cycle in $G$ is rejected.
4. **Deterministic Linearization**: Kahn's topological sort with deterministic priority ordering produces a total order compatible with $G$.

### 4.5 Closed-Loop Verification & 4-Tier Repair Cascade

When a build/test verification command is provided and baseline $T_{\text{base}}$ passes (**A0**), operations are replayed cumulatively in an isolated worktree. If step $k$ fails, the engine executes a bounded 4-tier repair cascade:

```mermaid
stateDiagram-v2
    [*] --> ReplayStep
    ReplayStep --> NextStep : build passes
    ReplayStep --> Tier1_DiagnosticEdge : build fails
    Tier1_DiagnosticEdge --> ReplayStep : missing-symbol def found in j > k (add edge j -> k)
    Tier1_DiagnosticEdge --> Tier2_LLMDiagnosis : no syntactic match
    Tier2_LLMDiagnosis --> ReplayStep : valid LLM reorder/merge proposal
    Tier2_LLMDiagnosis --> Tier3_BisectPrereq : no LLM or invalid proposal
    Tier3_BisectPrereq --> ReplayStep : binary search finds minimal culprit j > k
    Tier3_BisectPrereq --> Tier4_Contract : retry budget exhausted
    Tier4_Contract --> ReplayStep : contract failing step with next operation
    NextStep --> [*] : all operations verified
```

Because each repair either adds a valid prerequisite edge (reducing inversions) or strictly decreases $|\mathcal{O}|$ by contraction, the repair loop is guaranteed to terminate.

### 4.6 DAG Materialization

1. Compute the **transitive reduction** $E^-$ of $G$ so each operation depends only on its minimal direct prerequisites.
2. For each operation $O_k$ in topological order:
   - If $O_k$ has 0 prerequisites, root it at $T_{\text{base}}$.
   - If $O_k$ has 1 prerequisite, attach directly to that prerequisite's commit.
   - If $O_k$ has $\ge 2$ prerequisites, create a deterministic prerequisite merge commit whose tree equals the cumulative state of all ancestor operations.
   - Emit atomic commits for $O_k$'s items (or one commit per operation).
3. If multiple leaf operations exist, emit a final sink merge commit combining all leaves.
4. Assert **I5**: verify `sink^{tree} == T_tip^{tree}` byte-for-byte.

---

## 5. Minimum Change Script (MCS) Algorithm

Given $(T_{\text{base}}, T_{\text{tip}})$ with baseline unified diff $D$ of cost $|D|$:

1. **Baseline**: Initial incumbent is $(B_0 = \emptyset, R_0 = D)$ with cost $|D|$.
2. **Iterative Proposal Loop** (up to $N$ iterations):
   - Provide the LLM with diff summaries, current incumbent score, and a ledger of prior failed/non-improving attempts.
   - LLM proposes a candidate script body $B_t$ using only a whitelisted POSIX/CLI toolset (`sed`, `awk`, `jq`, `mv`, `rm`, optional `ast-grep`, etc.).
   - Execute $B_t$ on a clean worktree of $T_{\text{base}}$ inside a **restricted-`PATH`, network-isolated, timeout-bounded sandbox** to obtain intermediate tree $T_{\text{mid}}$.
   - Compute exact residual $R_t = \Delta(T_{\text{mid}} \to T_{\text{tip}})$ (combining compact `rm -f` lines for deletions, heredoc replacements when shorter than diffs, and unified patch hunks).
   - Compute $\text{cost}(B_t, R_t) = |B_t| + |R_t|$ under the configured metric (`bytes` or `lines`).
   - Accept iff **M2** holds (strictly lower total cost) and independent re-execution from $T_{\text{base}}$ verifies **M1** ($T_{\text{replayed}} = T_{\text{tip}}$).
3. **Persistence**: If the final script meets minimum savings and compression thresholds, serialize into `refs/notes/mcs` on the target commit.

---

## 6. Complexity & Determinism Guarantees

Let $F$ be the number of changed files, $N = |\mathcal{I}|$ the number of `ChangeItem`s, $L$ the total diff lines, and $M = |\mathcal{O}| \le N$ the number of operations:

| Stage                                          | Time Complexity                                                                          | Space Complexity     | Determinism (`--no-llm`)                |
| :--------------------------------------------- | :--------------------------------------------------------------------------------------- | :------------------- | :-------------------------------------- |
| Stage 1 (Hunks & Classification)               | $O(L \log L)$                                                                            | $O(L)$               | Fully deterministic                     |
| Stage 2A (TF-bounded Jaccard + Union-Find)     | $O(N \cdot \bar{k} \cdot C_{\max})$ where $C_{\max}$ is the inverted-index frequency cap | $O(N \cdot \bar{k})$ | Fully deterministic                     |
| Stage 3A (Syntactic Edges + Tarjan SCC + Kahn) | $O(M +                                                                                   | E                    | \log M)$                                | $O(M +       | E                                                                       | )$  | Fully deterministic |
| Stage 4 (Build Verification)                   | $O(M \cdot T_{\text{build}} \cdot R_{\max})$                                             | $O(\text{worktree})$ | Deterministic given deterministic build |
| Stage 5 (Transitive Reduction & Emission)      | $O(M \cdot                                                                               | E                    | + F \cdot M)$                           | $O(M^2 + L)$ | Deterministic trees (commit SHAs vary only with timestamps if unpinned) |

---

## 7. Trade-Offs & Non-Goals

- **Zero-context hunks vs. AST-level diffs**: Zero-context line hunks are language-agnostic and guarantee universal byte-exactness across every text format (Rust, TypeScript, SQL, Markdown, TOML, YAML) without requiring per-language parsers. The trade-off is that syntactic dependency extraction uses lexical symbol heuristics rather than full compiler name resolution—which is why Stage 4 build verification exists to catch true semantic dependencies.
- **Non-goal: Semantic equivalence of intermediate states without a verifier**: Without `--verify`, intermediate commits are guaranteed to be conflict-free and syntactically ordered, but only the final sink tree is guaranteed to match $T_{\text{tip}}$; compile-time validity of every intermediate node requires supplying a build/test verifier.
- **Non-goal: Rewriting shared history in place**: Untangle emits new branches or non-destructive `git replace` views (`refs/replace/*`), and MCS/Review store metadata in `refs/notes/*`, preserving original commit integrity.
