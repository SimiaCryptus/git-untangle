# Data, Schema & Configuration Format Specification

This document specifies all persistent data formats, JSON schemas, Git notes formats, MCP wire interfaces, and configuration files produced or consumed by the **Git Untangle** suite (`git-untangle`, `git-mcs`, `git-review`, `git-chat`, `git-mcp`, and `git-scope`).

---

## 1. Format Inventory

| Format                         | Location / Transport                                                       | Encoding / MIME                                 | Schema Version                |
| :----------------------------- | :------------------------------------------------------------------------- | :---------------------------------------------- | :---------------------------- |
| **Untangle Analysis Artifact** | `<output-dir>/<short-id>_graph.json`                                       | UTF-8 JSON (`application/json`)                 | Unversioned v1 object         |
| **Untangle Patch Series**      | `<output-dir>/patches/*.patch`                                             | Raw bytes / Unified diff (`text/x-patch`)       | Standard Git unified diff     |
| **Minimum Change Script Note** | Git notes `refs/notes/mcs`                                                 | UTF-8 POSIX shell script (`text/x-shellscript`) | `mcs-format: 1`               |
| **Code Review Session Note**   | Git notes `refs/notes/review/<name>.json`                                  | UTF-8 JSON (`application/json`)                 | `"version": 1`                |
| **MCP Wire & Client Config**   | stdio JSON-RPC 2.0 / `mcpServers` JSON                                     | UTF-8 JSON (`application/json`)                 | MCP 2024-11-05 / JSON-RPC 2.0 |
| **LLM Cassette**               | `--record-llm` / `--replay-llm` `*.jsonl`                                  | UTF-8 JSON Lines (`application/x-ndjson`)       | Line-delimited JSON           |
| **Configuration**              | `.git/config`, `~/.gitconfig`, `$XDG_CONFIG_HOME/git-untangle/config.toml` | Git config / TOML (`application/toml`)          | v1                            |

---

## 2. Untangle Analysis Artifact (`*_graph.json`)

Emitted when `--emit json` is active (enabled by default alongside `branch`, `report`, `patches`, `viewer` unless overridden).

### 2.1 Top-Level Schema

```ts
interface AnalysisArtifact {
  commit: string; // Full 40-char tip commit OID
  parent: string; // Full 40-char base commit OID
  subject: string; // Commit subject (or range summary)
  range: RangeArtifact | null; // Populated for multi-commit ranges (A..B, A...B)
  exact_reconstruction: boolean; // True iff all items round-trip byte-for-byte to tip
  operations: OperationArtifact[];
  edges: EdgeArtifact[];
  order: string[]; // Topologically sorted operation IDs (e.g. ["op1", "op2"])
  verification: VerificationReport;
  series: SeriesArtifact;
}

interface RangeArtifact {
  base: string;
  tip: string;
  symmetric: boolean; // True for A...B merge-base ranges
  base_is_ancestor: boolean;
  commits: { sha: string; subject: string }[];
}

interface OperationArtifact {
  id: string; // Stable ID ("op1", "op2", ...)
  name: string;
  description: string;
  category: string; // e.g. "mechanical", "generated", "feature", "refactor"
  commit: string | null; // Emitted Git commit OID (null in --dry-run)
  base_commit: string | null; // Base commit OID for this operation
  merge_parents: string[]; // Prerequisite commit OIDs merged before this op
  mechanical: boolean;
  rule: string | null; // Detector rule (e.g. "bulk_replace:Old->New")
  confidence: number; // [0.0, 1.0]
  verified: boolean | null; // null if --verify not used
  suspicious: boolean;
  suspicion_reason: string | null;
  files: string[]; // Distinct repository-relative POSIX paths
  items: ItemArtifact[];
}

interface ItemArtifact {
  id: string; // Stable ID ("i1", "i2", ...)
  kind:
    | 'EDIT'
    | 'WHITESPACE'
    | 'REORDER'
    | 'BULK_REPLACE'
    | 'MOVE'
    | 'ADD_FILE'
    | 'DELETE_FILE'
    | 'REPLACE_FILE';
  file: string; // Display path (new_path ?? old_path)
  old_path: string | null;
  line_start: number | null; // 1-based line number in base file
  old_line_count: number | null;
  new_line_count: number | null;
  fingerprint: string; // SHA-1 hex of path + NUL + removed + NUL + added
  commit: string | null;
  commit_subject?: string;
  commit_body?: string;
  diff: string | null; // Relative path to .patch file when emitted
  diff_preview?: string; // Optional inline UTF-8 lossy diff preview
  defines: string[]; // Symbols defined/removed by this item
  substitution: [string, string] | null; // [from, to] for BULK_REPLACE
}

interface EdgeArtifact {
  before: string; // Source operation ID
  after: string; // Dependent operation ID
  kind: 'syntactic' | 'structural' | 'semantic' | 'verification';
  reason: string;
}

interface SeriesArtifact {
  layout: 'dag';
  head: string | null; // Sink commit OID
  tree_matches: boolean | null; // Byte-for-byte tree equivalence assertion
  branch: string | null; // Created branch name (e.g. "untangle/a1b2c3d")
  branch_error: string | null;
  replace_ref?: string; // Installed refs/replace/<oid> when --replace is set
  replace_error?: string;
  item_commits: number;
  merge_commits: string[];
}
```

### 2.2 Semantics & Validation Rules

- `operations` MUST partition all `ChangeItem`s without duplicates or omissions.
- `edges` MUST form a strict DAG over `operations[*].id`; `order` MUST be a valid topological ordering of `(operations, edges)`.
- When commits are materialized (non-dry-run), `series.tree_matches` MUST be `true`; if `false`, the CLI exits non-zero and reports a fatal reconstruction error.

### 2.3 Minimal Example

```json
{
  "commit": "9b2f4c10e8a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5",
  "parent": "1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b",
  "subject": "Rename client and add retry policy",
  "range": null,
  "exact_reconstruction": true,
  "operations": [
    {
      "id": "op1",
      "name": "Bulk replace LegacyClient -> HttpClient",
      "description": "Mechanical identifier substitution across 4 hunks.",
      "category": "mechanical",
      "commit": "2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d",
      "base_commit": "1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b",
      "merge_parents": [],
      "mechanical": true,
      "rule": "bulk_replace:LegacyClient->HttpClient",
      "confidence": 1.0,
      "verified": true,
      "suspicious": false,
      "suspicion_reason": null,
      "files": ["src/client.rs"],
      "items": [
        {
          "id": "i1",
          "kind": "BULK_REPLACE",
          "file": "src/client.rs",
          "old_path": "src/client.rs",
          "line_start": 12,
          "old_line_count": 1,
          "new_line_count": 1,
          "fingerprint": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4",
          "commit": "2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d",
          "diff": "patches/001-op1-i1.patch",
          "defines": [],
          "substitution": ["LegacyClient", "HttpClient"]
        }
      ]
    }
  ],
  "edges": [],
  "order": ["op1"],
  "verification": {
    "enabled": true,
    "command": "cargo check --quiet",
    "baseline_passed": true,
    "iterations": 1,
    "passed": true
  },
  "series": {
    "layout": "dag",
    "head": "2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d",
    "tree_matches": true,
    "branch": "untangle/9b2f4c1",
    "branch_error": null,
    "item_commits": 1,
    "merge_commits": []
  }
}
```

---

## 3. Minimum Change Script Note Format (`refs/notes/mcs`)

Stored as a Git note attached to the target commit OID under `refs/notes/mcs` (configurable via `--notes-ref` / `mcs.notesRef`).

### 3.1 Structure & Markers

An MCS note is a valid, self-contained POSIX shell script (`bash` or `sh`) with structured header comments and two canonical section delimiters:

1. **Shebang & Preamble**: `#!/usr/bin/env bash` + `set -euo pipefail` (for `bash`) or `#!/bin/sh` + `set -eu` (for `sh`).
2. **Metadata Header Comments**: `# key: value` lines recording `mcs-format: 1`, `commit`, `parent`, `shell`, `metric` (`bytes` | `lines`), `baseline-cost`, `body-cost`, `residual-cost`, `total-cost`, `compression-ratio`, and `tools`.
3. **Body Section (`# --- MCS BODY ---`)**: The synthesized transformation commands (e.g., `sed`, `awk`, `ast-grep`, `mv`).
4. **Residual Section (`# --- MCS RESIDUAL ---`)**: Automatically computed exact residual ensuring byte-for-byte reconstruction, combining:
   - Compact file deletions: `rm -f -- '<posix-quoted-path>'`
   - Compact whole-file replacements (when shorter than unified diff): `mkdir -p -- '<parent>'` + `cat > '<path>' <<'__MCS_FILE_EOF__'`
   - Unified patch application: `git apply --binary <<'__MCS_RESIDUAL_EOF__'`

Heredoc delimiters dynamically avoid collisions with payload content by appending a numeric suffix if `__MCS_RESIDUAL_EOF__` or `__MCS_FILE_EOF__` appears in the body.

### 3.2 Example MCS Note

```sh
#!/usr/bin/env bash
# mcs-format: 1
# commit: 9b2f4c10e8a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5
# parent: 1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b
# shell: bash
# metric: bytes
# baseline-cost: 8420
# body-cost: 74
# residual-cost: 196
# total-cost: 270
# tools: find, sed, xargs
set -euo pipefail

# --- MCS BODY ---
find src -name '*.rs' -print0 | xargs -0 sed -i 's/LegacyClient/HttpClient/g'

# --- MCS RESIDUAL ---
git apply --binary <<'__MCS_RESIDUAL_EOF__'
diff --git a/src/retry.rs b/src/retry.rs
index 1111111..2222222 100644
--- a/src/retry.rs
+++ b/src/retry.rs
@@ -1,2 +1,3 @@
 // Retry configuration
+pub const DEFAULT_RETRIES: u32 = 3;
__MCS_RESIDUAL_EOF__
```

---

## 4. Code Review Session Note Format (`refs/notes/review/<name>.json`)

Stored as a Git note attached to each reviewed commit OID under `refs/notes/review/<session-name>.json`. Both `git review` and GitScope read and write this schema identically.

### 4.1 Schema (Version 1)

```ts
interface ReviewSessionNotePayload {
  version: 1; // Schema version (currently 1)
  session: string; // Normalized session slug matching <name>
  commitOid: string; // Full 40-char commit OID
  comments: ReviewComment[];
}

interface ReviewComment {
  id: string; // UUID v4
  session: string; // Normalized session slug
  commitOid: string; // Full 40-char commit OID
  path: string; // Repository-relative POSIX path
  startLine: number; // 1-based inclusive
  startColumn: number; // 1-based inclusive
  endLine: number; // 1-based inclusive (>= startLine)
  endColumn: number; // 1-based inclusive
  side: 'original' | 'modified'; // Diff pane side ("original" = before, "modified" = after/source)
  selectedText?: string; // Optional code excerpt (truncated to 400 chars on write)
  body: string; // Non-empty reviewer comment
  author: string; // Reviewer display name (default: git user.name or "GitScope User")
  createdAt: number; // Unix epoch milliseconds
  updatedAt?: number; // Optional last-edit Unix epoch milliseconds
}
```

### 4.2 Example Review Note

```json
{
  "version": 1,
  "session": "security-audit",
  "commitOid": "9b2f4c10e8a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5",
  "comments": [
    {
      "id": "550e8400-e29b-41d4-a716-446655440000",
      "session": "security-audit",
      "commitOid": "9b2f4c10e8a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5",
      "path": "src/config.ts",
      "startLine": 14,
      "startColumn": 1,
      "endLine": 18,
      "endColumn": 42,
      "side": "modified",
      "selectedText": "export function resolveBaseUrl(env: Record<string, string>) {",
      "body": "Ensure untrusted base URLs are rejected before issuing requests.",
      "author": "Alice",
      "createdAt": 1765500000000
    }
  ]
}
```

---

## 5. MCP Server Protocol & Client Configuration (`git mcp`)

`git mcp serve` exposes the suite's Git toolsets over **Model Context Protocol (JSON-RPC 2.0 over stdio)**.

### 5.1 Toolsets & Capability Boundaries

| Toolset (`--toolset`) | Scope                                                              | Read-Only Safe?             |
| :-------------------- | :----------------------------------------------------------------- | :-------------------------- |
| `log`                 | Revision history, search, blame, refs, notes                       | Yes                         |
| `diff`                | Scoped diff stats, patches, pickaxe search, before/after blobs     | Yes                         |
| `review`              | Review session listing, code-quoted comments, rubric, comment CRUD | Filtered when `--read-only` |
| `commit`              | Staged diff inspection, commit prompt, and `commit` execution      | Filtered when `--read-only` |
| `mergetool`           | 3-way conflict inspection and resolution                           | Filtered when `--read-only` |
| `git`                 | General `git_run` command dispatch                                 | Disabled when `--read-only` |
| `all`                 | Union of all toolsets above (default)                              | Filtered when `--read-only` |

Use `git mcp tools --json` to dump the exact machine-readable JSON Schema (`inputSchema`) of every tool in the selected toolset.

### 5.2 Client Configuration Snippet (`git mcp config`)

```json
{
  "mcpServers": {
    "git-mcp": {
      "command": "git-mcp",
      "args": ["serve", "--repo", "/path/to/repo", "--toolset", "log,diff,review", "--read-only"]
    }
  }
}
```

---

## 6. Configuration Files & Precedence

Configuration resolves in strict descending priority:

1. CLI flags (`--model`, `--verify`, `--similarity`, `--emit`, …)
2. Repository `.git/config` (`untangle.*`, `mcs.*`)
3. User global `~/.gitconfig` (`untangle.*`, `mcs.*`)
4. XDG config file (`$XDG_CONFIG_HOME/git-untangle/config.toml` or `~/.config/git-untangle/config.toml`)
5. Built-in defaults

### 6.1 XDG `config.toml` Example

```toml
model = "anthropic::claude-sonnet-4-5"
verify_command = "cargo check --quiet"
verify_timeout = 120
max_retries = 4
similarity = 0.5
bulk_min = 3
max_cluster_size = 40
mechanical_placement = "first"
chat_max_bytes = 20480

[mcs]
model = "anthropic::claude-sonnet-4-5"
shell = "bash"
metric = "bytes"
min_savings_bytes = 1024
min_compression_percent = 10.0
notes_ref = "refs/notes/mcs"
```

### 6.2 Security & Limits

- **Credential rejection**: API keys (`*api_key*`, `*apikey*`, `*token*`, `*secret*`) in `.git/config`, `~/.gitconfig`, or `config.toml` are explicitly rejected with an error. Credentials MUST be supplied exclusively via environment variables (`ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`).
- **Chat output cap**: `untangle.chatMaxBytes` is bounded to `[512, 2_000_000]` bytes (default `20_480`).
- **MCS sandbox**: Candidate scripts execute in a clean temporary worktree with a restricted `PATH` containing only whitelisted tools, per-run timeout enforcement, and no access to user credentials.
- **Review comment excerpt cap**: `selectedText` is truncated to `400` characters on write.

---

## 7. LLM Cassette Format (`--record-llm` / `--replay-llm`)

To enable deterministic offline testing and CI replay without live API calls, LLM interactions can be recorded to and replayed from a UTF-8 **JSON Lines (`.jsonl`)** cassette file. Each line is a self-contained JSON object capturing the request stage, model identifier, prompt digest/payload, and structured provider response (plus token usage metadata), replayed sequentially in exact invocation order.

---

## 8. Versioning & Compatibility

- **Additive JSON evolution**: Consumers of `*_graph.json` and `refs/notes/review/<name>.json` SHOULD ignore unknown keys to remain forward-compatible with newer minor releases.
- **Explicit schema versions**: `refs/notes/mcs` (`mcs-format: 1`) and `refs/notes/review/<name>.json` (`"version": 1`) carry explicit version numbers so breaking format revisions can be detected and migrated cleanly.
- **Git-native portability**: All persistent metadata uses standard Git objects (`refs/notes/*`, `refs/replace/*`, standard branches and commits), requiring no external database or custom Git extensions.
