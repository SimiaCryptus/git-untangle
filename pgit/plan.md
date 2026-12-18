# pgit — Implementation Plan

## 1. Overview, Thesis & Core Invariants

`pgit` is a caching and acquisition-interposition layer over Git. It maintains one durable, local bare copy of every remote repository under a central store (`~/.pgit/repos/...`) and materializes ordinary, independent Git working repositories from that cache via Git's native local-clone hardlink mechanism—including recursively and branch-locally across submodule graphs.

> **Core Thesis:** `pgit` makes repository acquisition persistent and repository materialization cheap, then lets Git remain Git.

### Three Objects

1. **Cached Repository (`~/.pgit/repos/.../<repo>.git`)**: The single durable local bare repository for a given repository identity. All network fetches land here. Because all bare caches live in one central directory, `~/.pgit/repos/` also serves as a clean, self-contained target for backups and archival.
2. **Materialization**: An ordinary, independent Git working repository created cheaply from the local bare cache via Git's local clone optimization (POSIX hardlinks for immutable object packfiles/loose objects on the same filesystem), with its `origin` remote immediately restored to the real upstream URL.
3. **Acquisition Interposer (`pgit`)**: A drop-in CLI wrapper around `git` that intercepts commands capable of acquiring or materializing repositories (`clone`, `submodule`, `fetch`, `pull`, `checkout`/`switch`) and passes all other Git commands (`status`, `add`, `diff`, `log`, `commit`, `push`, etc.) straight through to `git` untouched.

### Core Invariants

1. **Acquire Once**: Once `pgit` has acquired a repository, encountering it again—in another workspace, on another branch, or nested arbitrarily deep in a submodule graph—never requires another network clone.
2. **Boring Git Materializations**: Every materialized repository (and every materialized submodule) is a 100% standard Git repository using standard `.git/modules/<name>` layout. IDEs, build tools, hooks, `git-lfs`, and plain `git` commands work without knowing `pgit` exists.
3. **Disposable Cache Invariant**: Deleting `~/.pgit` makes subsequent acquisitions slower, **never** breaks or corrupts any existing working tree. For this reason, `pgit` uses standard local clones (object hardlinks) and **never** uses `--shared` / `objects/info/alternates` as its correctness foundation.
4. **Preserve Git Semantics**: `pgit` replaces *where acquisition comes from*, not *what `.gitmodules`, gitlinks, or Git commands mean*.
5. **Conservative Working-Tree Safety**: Cached object data is treated as disposable/immutable; dirty or unpushed working trees in materialized submodules are treated as user data and are never silently destroyed.
6. **Zero External Database**: State is derived from Git itself plus minimal per-repo `[pgit]` config entries inside each bare cache and lockfiles under `~/.pgit/locks/`.

### Non-Goals (v1)

- No FUSE or virtual filesystem layer.
- No custom Git object database or reimplementation of Git's storage/transport protocols (no `libgit2` in v1; shell out aggressively to the user's `git` binary).
- No `--shared` alternates dependency between working trees and the cache.
- No custom workspace manifest format or replacement for `.gitmodules`.
- No daemon or background sync service (all operations are synchronous per CLI invocation).

---

## 2. Tech Stack & Crate Layout

Implement `pgit` as a standalone Rust Cargo workspace under `pgit/` (matching the sibling `git-fs-watcher/` and `git-untangle/` conventions), with **zero `libgit2` dependency**.

### Why Shell Out to `git` Exclusively in v1

- Automatically inherits the user's SSH agent, `~/.ssh/config`, HTTPS credential helpers, `GIT_ASKPASS`, proxy settings, `url.<base>.insteadOf`, GPG signing, Git LFS filters, and newer Git object formats (SHA-256, reftables).
- Delegates packfile hardlinking, refspec negotiation, checkout, merge, rebase, and submodule gitdir absorption directly to Git's battle-tested implementation.
- Keeps the binary small, fast to compile, and easy to audit (~5k–10k LOC).

### Cargo Workspace Layout

```text
pgit/
├── Cargo.toml                      # Workspace manifest
├── install.sh                      # Build & install `pgit` binary
├── crates/
│   ├── pgit-core/                  # Pure Rust core library
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── config.rs           # PGIT_HOME, config.toml, git-config overrides
│   │       ├── error.rs            # Structured error types (thiserror)
│   │       ├── git.rs              # Git process runner, tracing, exit handling, exec passthrough
│   │       ├── identity.rs         # URL parsing, relative resolution, insteadOf, canonical ID
│   │       ├── lock.rs             # Per-cache flock(2) RWLock (shared/exclusive)
│   │       ├── cache.rs            # Bare repo lifecycle: atomic init, fetch, OID lookup, GC
│   │       ├── materialize.rs      # Local clone + remote URL restoration + hardlink/st_dev check
│   │       ├── submodule.rs        # .gitmodules/gitlink parser, recursive materializer, cycle guard
│   │       ├── dirty.rs            # Conservative dirty/unpushed submodule inspection & policy
│   │       ├── branch_sync.rs      # Branch-local submodule reconciliation for checkout/switch/pull
│   │       └── dispatch.rs         # Git CLI argument classifier & command router
│   └── pgit-cli/                   # Thin CLI binary (`pgit`)
│       ├── Cargo.toml
│       └── src/
│           ├── main.rs             # Transparent passthrough vs intercepted commands vs `pgit cache`
│           └── cache_cmd.rs        # `pgit cache ...` and `pgit doctor` subcommands
└── tests/
    └── integration/                # End-to-end tests with real Git repos & mock remotes
```

### Key Dependencies

- `clap` (for `pgit cache` / `pgit doctor` subcommands; raw `OsString` inspection for Git passthrough so unknown Git flags are never rejected)
- `thiserror` / `anyhow`, `serde` / `toml`, `sha2` / `hex`, `tracing` / `tracing-subscriber`
- `libc` (for POSIX `flock(2)`, `stat(2)` `st_dev`/`st_ino` checks, and `execvp` passthrough on Unix)
- `url` (RFC 3986 parsing for non-SCP locators)
- `tempfile` (atomic staging & tests)

---

## 3. On-Disk Cache Layout & Backup/Archival Design

### Cache Root Resolution (`PGIT_HOME`)

Resolved in priority order:
1. `PGIT_HOME` environment variable
2. `git config --global pgit.home`
3. `$HOME/.pgit`

> **Filesystem Alignment Note:** POSIX hardlinks require the bare cache and working tree to reside on the same filesystem (`st_dev`). Defaulting to `~/.pgit` matches standard `$HOME`-based workspaces and provides a predictable backup folder; users whose workspaces live on another mount (e.g., `/data` or `/mnt/work`) can set `PGIT_HOME=/data/.pgit` to guarantee zero-copy hardlinking.

### Directory Layout

```text
~/.pgit/
├── config.toml                         # Optional global pgit preferences
├── repos/                              # Durable bare Git repositories (clean backup/archival root)
│   ├── github.com/
│   │   └── owner/
│   │       └── repo.git/               # Standard bare Git repository
│   ├── gitlab.example.com_2222/
│   │   └── team/
│   │       └── service.git/
│   ├── local/
│   │   └── <sha256-16>-<basename>.git/ # Local filesystem remotes
│   └── _hashed/
│       └── <sha256>.git/               # Fallback for path collisions or exotic URLs
├── locks/                              # Ephemeral flock files (safe to exclude from backups)
│   └── <sha256(canonical_id)>.lock
├── tmp/                                # Atomic initialization staging dirs (excluded from backups)
│   └── init-<pid>-<rand>.git/
└── parked/                             # Optional parked dirty submodules (only if policy = park)
    └── <superproject-id>/
        └── <timestamp>-<submodule-name>/
```

Separating `repos/` from `locks/` and `tmp/` ensures backup and archival tools (`rsync`, `restic`, `borg`, `tar`) can snapshot `~/.pgit/repos/` cleanly without lockfile churn or half-initialized repositories.

### Bare Repository Configuration Invariants

When `pgit` initializes a bare cache repository, it writes the following into `<cache>/config`:

```ini
[core]
    bare = true
[gc]
    auto = 0
    autoDetach = false
[maintenance]
    auto = false
[remote "origin"]
    url = <primary-fetch-url>
    fetch = +refs/heads/*:refs/heads/*
    fetch = +refs/tags/*:refs/tags/*
    prune = true
[pgit]
    canonicalId = github.com/owner/repo
    createdAt = 2026-12-18T12:00:00Z
    lastFetchedAt = 2026-12-18T12:00:00Z
    seenUrl = git@github.com:owner/repo.git
    seenUrl = https://github.com/owner/repo.git
```

**Why these settings are critical:**
- **`gc.auto = 0`, `gc.autoDetach = false`, `maintenance.auto = false`**: Prevents Git from spawning a detached background `git gc` after `git fetch` returns and releases `pgit`'s exclusive lock—eliminating the known race where concurrent `git clone <local-cache>` fails against a live `git repack`. Maintenance runs explicitly under an exclusive lock via `pgit cache gc`.
- **Clean branch/tag refspecs (`+refs/heads/*:refs/heads/*`, `+refs/tags/*:refs/tags/*`)**: Avoids `refs/remotes/*` pollution (so local `git clone <cache> <dest>` produces standard `refs/remotes/origin/*` and `refs/tags/*`), avoids pulling massive forge-internal namespaces like `refs/pull/*` by default, and handles upstream force-pushes cleanly via `+`.
- **Metadata in `[pgit]`**: Self-contained, human-readable, backed up with the repo, and requires no external SQLite/JSON index.

---

## 4. Repository Identity & URL Canonicalization

Repository identity is the most subtle correctness boundary. `pgit` strictly separates:
- **Canonical Identity (`CanonicalId`)**: Determines *which bare cache directory* is used.
- **Fetch Locator (`FetchUrl`)**: The exact transport URL (scheme, username, port, credentials) used to contact the remote when a network fetch is actually required.

### Canonicalization Pipeline

Given a raw URL string `raw_url` (and optional `superproject_dir` when resolving a submodule):

1. **Relative Submodule URL Resolution** (when `raw_url` starts with `./` or `../`):
   - Follow Git's exact `relative_url` rules:
     1. Determine superproject's default remote: `branch.<current-branch>.remote`, falling back to `origin` (or `clone.defaultRemoteName`), falling back to the superproject's working directory path if no remotes exist.
     2. Read that remote's URL (`git config --get remote.<name>.url`).
     3. Resolve `../` and `./` as POSIX path segments relative to the superproject remote URL (preserving its transport scheme/user/host; e.g., `git@github.com:org/super.git` + `../sub.git` → `git@github.com:org/sub.git`).
2. **`url.<base>.insteadOf` Expansion**:
   - Query effective Git config (`git config --get-regexp '^url\..*\.insteadof$'`) and apply Git's longest-prefix `insteadOf` rewrite so configured aliases resolve to the same canonical repository.
3. **Locator Parsing**:
   - Support all Git locator forms:
     - Standard URLs: `https://`, `http://`, `ssh://`, `git://`, `file://`
     - SCP-like SSH syntax: `[user@]host:path` (only when no `://` and no `/` before `:`)
     - Local filesystem paths: `/abs/path`, `~/path` (canonicalized via `fs::canonicalize` when existing, mapped under `local/<sha256-16>-<name>.git`).
4. **Credential Stripping & Normalization**:
   - **Never** include `user`, `password`, or embedded tokens (`https://x-access-token:ghp_...@github.com/...`) in `CanonicalId`, cache paths, `[pgit]` metadata, or logs.
   - Normalize hostname to lowercase.
   - Strip default ports (`:443` for https, `:80` for http, `:22` for ssh, `:9418` for git); encode non-default ports as `<host>_<port>`.
   - Collapse duplicate slashes, strip leading/trailing `/`, strip trailing `.git` suffix.
   - Reject any remaining `..` or NUL/control characters in path segments.
   - Case normalization: lowercase path segments for known case-insensitive hosts (`github.com`, `gitlab.com`, `bitbucket.org`, `dev.azure.com`, plus user-configured `case_insensitive_hosts`); preserve case for unknown/self-hosted servers.
5. **Transport-Agnostic Equivalence**:
   - All of the following map to the single canonical ID `github.com/org/foo` → `~/.pgit/repos/github.com/org/foo.git`:
     - `git@github.com:org/foo.git`
     - `ssh://git@github.com/org/foo`
     - `https://github.com/org/foo.git`
     - `https://github.com/org/foo`
     - `https://user:token@github.com/org/foo.git`
6. **Cache Path Mapping & Collision Safety**:
   - Primary path: `~/.pgit/repos/<host>/<path>.git`.
   - If the target path is unsafe (too long, reserved Windows/OS segment, or a prefix collision where a directory exists where `<name>.git` is needed), fall back deterministically to `~/.pgit/repos/_hashed/<sha256(canonical_id)>.git`.
   - On cache open, verify `pgit.canonicalId` inside `<cache>/config` matches the expected `CanonicalId`; if a collision is ever detected, fall back to `_hashed/`.

### Protocol-Preserving Fetches

Because `FetchUrl` is kept distinct from `CanonicalId`, if a repo was originally cached via HTTPS and a second invocation requests it via SSH (or vice versa):
- **Cache hit (already fresh / commit present)**: Zero network traffic; materializes locally and sets the working tree's `origin` to the caller's requested `FetchUrl`.
- **Cache refresh needed**: Runs `git -C <cache> fetch <caller-fetch-url> ...` directly using the caller's transport and credentials, rather than forcing the previously recorded URL's protocol.

---

## 5. Concurrency, Locking & Atomic Cache Operations

Multiple agents or parallel submodule jobs (`-j N`) frequently hit the same repository simultaneously. Git explicitly warns that local clones (`git clone <local-path>`) can race with concurrent modification (`fetch`/`repack`/`gc`) of the source repository.

### Per-Repository RWLock (`flock(2)`)

Every cache entry is guarded by `~/.pgit/locks/<sha256(canonical_id)>.lock`:

| Operation | Lock Mode | Concurrency Behavior |
|---|---|---|
| Local materialization (`git clone <cache> <dest>`) | **Shared (`LOCK_SH`)** | Unlimited parallel clones of the same repo simultaneously |
| Local object fetch into existing submodule | **Shared (`LOCK_SH`)** | Unlimited parallel reads |
| Cold cache initialization | **Exclusive (`LOCK_EX`)** | Serialized; waiters see populated cache on acquire |
| Cache remote fetch (`git fetch`) | **Exclusive (`LOCK_EX`)** | Blocks concurrent local clones during pack/ref writes |
| Cache GC / repack (`pgit cache gc`) | **Exclusive (`LOCK_EX`)** | Safe repack without racing any clone |
| Cache removal (`pgit cache rm`) | **Exclusive (`LOCK_EX`)** | Never deletes a cache while a clone is reading it |

### Atomic Cold Initialization (Temp-Dir + Rename)

1. Acquire `LOCK_EX` on `<lockfile>`.
2. Re-check whether `~/.pgit/repos/<path>.git/HEAD` already exists (double-checked locking). If yes, downgrade to fetch/use.
3. Create staging directory `~/.pgit/tmp/init-<pid>-<rand>.git`.
4. Run `git clone --bare --no-hardlinks <fetch-url> <staging-dir>` (or `git init --bare` + `git fetch <fetch-url> +refs/heads/*:refs/heads/* +refs/tags/*:refs/tags/*` + set `HEAD` symref via `git ls-remote --symref`).
5. Apply bare cache config invariants (`gc.auto=0`, `gc.autoDetach=false`, `maintenance.auto=false`, `[pgit]` metadata).
6. Ensure parent directories under `~/.pgit/repos/` exist and atomically `rename(2)` `<staging-dir>` → `~/.pgit/repos/<path>.git`.
7. On any error/signal, remove `<staging-dir>` so no partial cache is ever visible.
8. Release `LOCK_EX`.

### Deadlock Freedom

A worker never holds two cache locks at the same time. Recursive submodule traversal acquires and releases the parent repo's lock before descending into children; parallel `-j N` workers each hold at most one lock for their current submodule.

### Freshness / TTL Policy

- Default `fetch_ttl_secs = 0` for explicit network commands (`pgit clone`, `pgit fetch`, `pgit pull`, `pgit submodule update --remote`) so users always see latest remote refs.
- **Zero-network fast path for pinned commits**: When materializing a submodule pinned to a specific gitlink commit `<oid>`, `pgit` first checks `git -C <cache> cat-file -e <oid>^{commit}` under `LOCK_SH`. If present, **no network fetch is performed at all**!
- Optional `PGIT_FETCH_TTL=<seconds>` (e.g., `60` for multi-agent swarms) skips redundant fetches if `now - pgit.lastFetchedAt < ttl`.
- Optional `PGIT_OFFLINE=1` / `--offline` forbids all network access and fails clearly if an uncached repo or missing OID is requested.

---

## 6. Materialization & Submodule Engine

### 6.1 Top-Level Materialization (`pgit clone`)

When the user runs `pgit clone [flags...] <url> [<dest>]`:

1. Parse clone flags:
   - Identify `<url>` and `<dest>` (inferring `<dest>` from repo basename if omitted, matching Git's rules).
   - Extract `--recurse-submodules` / `--recursive`, `--shallow-submodules`, `-j`/`--jobs`, `--origin`/`-o` (default `origin` or `clone.defaultRemoteName`), `--bare`, `--mirror`, `--no-checkout`/`-n`.
   - Pass through all other Git clone flags (`-b`/`--branch`, `--single-branch`, `--depth`, `--filter`, `--sparse`, `-c`, `-q`, `-v`, `--progress`, etc.).
2. Call `cache.ensure_cached(url, EnsureMode::Fresh)` (respecting TTL / offline).
3. Check `stat(cache).st_dev == stat(dest_parent).st_dev`. If different, emit a one-time diagnostic note (info/warn) that Git will copy objects locally instead of hardlinking (still zero network) and mention `PGIT_HOME`.
4. Under `LOCK_SH`:
   - Run `git -c protocol.file.allow=always clone <forwarded-flags-without-recurse> <cache-path> <dest>`.
5. Immediately restore real upstream remote inside `<dest>`:
   - `git -C <dest> remote set-url <origin-name> <original-url>`.
   - If the user passed `--mirror`, also restore `remote.<origin>.fetch` refspec appropriately.
6. If `--recurse-submodules` / `--recursive` was specified (and not `--bare`/`--no-checkout`), invoke `SubmoduleEngine::materialize_recursive(<dest>, opts)`.

### 6.2 Submodule Materialization Engine (`submodule.rs`)

`pgit` preserves Git's exact `.git/modules/<name>` absorbed layout so every materialized submodule is indistinguishable from one created by `git submodule update --init`.

#### Why Not Just `git submodule update --reference <cache>`?
- `git submodule update --reference` configures `.git/objects/info/alternates` (violating our Disposable Cache Invariant unless `--dissociate` is also passed, which copies instead of hardlinking).
- Passing `--reference` with `--recursive` passes the *same* single reference path to every nested submodule, which does not work across distinct submodule repositories.
- Driving per-submodule materialization directly lets `pgit` use per-repo bare caches, POSIX hardlinks, exact-OID zero-network checks, and parallel `-j` execution while still producing the standard `.git/modules/<name>` layout.

#### Materialization Algorithm (`materialize_submodules(superproject, opts)`)

1. **Discover Submodules**:
   - List gitlink entries (`mode 160000`) from the superproject index (`git ls-files -s` / `git ls-tree -r HEAD` filtered to `160000`).
   - Parse `.gitmodules` (`git config --file .gitmodules --list`) to map `path` ↔ `submodule.<name>.*` (`url`, `update`, `branch`, `shallow`, `ignore`, `fetchRecurseSubmodules`).
   - Overlay superproject `.git/config` overrides (`submodule.<name>.url`, `submodule.<name>.active`, `submodule.<name>.update`, `submodule.<name>.branch`).
   - Filter by any user-specified `<pathspec>...` and active status (respecting `submodule.active` rules unless `--init` was passed).
2. **For Each Target Submodule `(name, path, raw_url, gitlink_oid, update_mode)`** (in parallel up to `-j N` when requested):
   - If `update_mode == "none"` and not forced, skip (matching Git).
   - Resolve `raw_url` relative to superproject default remote, then apply `insteadOf` → `(CanonicalId, FetchUrl)`.
   - **Ensure Cache Has Target Commit**:
     - If `--remote` is set: `ensure_cached(FetchUrl, EnsureMode::Fresh)`, then resolve target OID from remote tracking branch (`submodule.<name>.branch`, defaulting to cache `HEAD`).
     - Otherwise: `ensure_cached(FetchUrl, EnsureMode::HasCommit(gitlink_oid))`:
       1. If cache exists and `git -C <cache> cat-file -e <gitlink_oid>^{commit}` succeeds → **zero network fetch**.
       2. Otherwise acquire `LOCK_EX`, run `git fetch` of branches/tags; re-check `cat-file -e`.
       3. If still missing (e.g., commit is not on any branch tip), run on-demand `git -C <cache> fetch <fetch-url> <gitlink_oid>` (supports `uploadpack.allowReachableSHA1InWant` / `allowAnySHA1InWant`).
   - **Materialize into Standard `.git/modules/<name>` Layout**:
     - Let `gitdir = <superproject_git_dir>/modules/<name>` and `worktree = <superproject>/<path>`.
     - **Case A — `gitdir` does not exist yet**:
       - Under `LOCK_SH`:
         ```bash
         git -c protocol.file.allow=always clone --no-checkout \
           --separate-git-dir <gitdir> <cache-path> <worktree>
         ```
       - Restore real remote URL: `git -C <worktree> remote set-url origin <resolved-fetch-url>`.
       - Normalize relative `gitdir:` / `core.worktree` paths via `git -C <superproject> submodule absorbgitdirs -- <path>` so the superproject remains relocatable.
       - Register `submodule.<name>.url = <resolved-fetch-url>` and `submodule.<name>.active = true` in superproject `.git/config`.
     - **Case B — `gitdir` already exists, working tree missing (e.g., returning to a branch)**:
       - Re-link `<worktree>/.git` (`gitdir: <relative-path-to-gitdir>`) and verify `core.worktree` in `<gitdir>/config`.
       - Fall through to Case C for object sync + checkout.
     - **Case C — `gitdir` and `worktree` already exist**:
       - If `<target_oid>` is not in `<worktree>`'s object DB (`git -C <worktree> cat-file -e <target_oid>^{commit}` fails):
         - Under `LOCK_SH`, run `git -C <worktree> -c protocol.file.allow=always fetch <cache-path> <target_oid>` (local-only object transfer; `origin` remains the real remote).
     - **Update Working Tree to `<target_oid>`**:
       - Apply Git's configured `update` mode (or CLI flag override):
         - `checkout` (default): `git -C <worktree> checkout --detach <target_oid>` (with `-q` / `-f` if passed).
         - `rebase`: `git -C <worktree> rebase <target_oid>`.
         - `merge`: `git -C <worktree> merge <target_oid>`.
         - `!<cmd>`: execute custom update command matching Git's contract.
3. **Recursion & Exact-Cycle Guard**:
   - If `--recursive` (or `submodule.recurse = true`), recurse into `<worktree>`.
   - Maintain an ancestor stack of `(CanonicalId, CommitOid)` pairs along the current recursion path:
     - `A@a1 → B@b7 → A@a0` is **not** a cycle (`a0 != a1`) and expands normally from cache.
     - `A@a1 → B@b7 → A@a1` is an **exact infinite cycle**: emit a clear warning naming the cycle path and stop expanding that edge rather than exhausting disk/inodes.
   - Also enforce a configurable `--max-depth` safety cap (default `64`, configurable via `pgit.maxSubmoduleDepth`).

---

## 7. Branch-Local Submodule Topology & Dirty Submodule Policy

One of `pgit`'s highest-value payoffs is fast, safe switching between branches with completely different submodule topologies (`main` has `libs/B`; `feature` has `libs/C` and `tools/D`).

### Dirty Submodule Definition (`dirty.rs`)

A materialized submodule at `<path>` is classified as **dirty** if any of the following hold:
1. **Working-tree or index modifications**: `git -C <path> status --porcelain=v1` has any modified, staged, deleted, or unmerged tracked files.
2. **Untracked non-ignored files**: `git -C <path> status --porcelain=v1 --untracked-files=normal` reports `??` entries (conservative default; configurable via `pgit.ignoreUntrackedOnSwitch = false`).
3. **Unpushed / uncached local commits**: `HEAD` OID differs from the superproject's recorded gitlink OID **and** is not present in the bare cache (`git -C <cache> cat-file -e <head_oid>^{commit}` fails).
4. **Recursively dirty child**: Any nested submodule inside `<path>` is dirty.

### Disappearing Submodule Policy (`pgit.dirtySubmodulePolicy`)

When switching from revision `R1` to `R2` causes a submodule `S` present in `R1` to disappear in `R2`:

- **If `S` is clean**:
  - Remove `S`'s working tree directory cleanly. Keep `<superproject>/.git/modules/<name>` intact (standard Git behavior) so switching back to `R1` rematerializes `S` immediately without even re-cloning.
- **If `S` is dirty** (and `--force` was not passed):
  - `abort` (**default**): Detect dirty disappearing submodules *before* running `git checkout`/`switch` (by comparing current gitlinks against `git ls-tree -r <target-rev>`). Abort with a clear diagnostic listing the dirty submodule paths and suggesting commit/stash, `--force`, or `park`.
  - `leave`: Allow the superproject switch and leave the dirty submodule directory untouched on disk (it appears as untracked in the superproject, preserving all user work).
  - `park`: Move the dirty working tree to `~/.pgit/parked/<superproject-hash>/<branch>/<path>` with a small metadata file, proceed with the switch, and print the parked location (with `pgit cache unpark` / automatic hint on return).

### Reconciliation Flow (`branch_sync.rs`)

For `pgit checkout <target>` / `pgit switch <target>` (enabled **by default** via `pgit.autoReconcileSubmodules = true`; opt-out via `--no-recurse-submodules` or setting `pgit.autoReconcileSubmodules = false` in Git/pgit config):

1. Resolve `<target>` commit OID (`git rev-parse --verify <target>^{commit}` if switching to an existing ref/commit; skip pre-check if creating a new branch at `HEAD` with `-b`/`-c`).
2. Compare gitlinks of `HEAD` vs `<target>` to identify `disappearing`, `appearing`, and `updated` submodules.
3. Run `dirty.rs` check on all `disappearing` (and `updated`, if checkout would clobber) submodules; apply `dirtySubmodulePolicy`.
4. Execute native `git checkout` / `git switch` (stripping `--recurse-submodules` so `pgit` controls submodule materialization without Git attempting network fetches).
5. Remove clean `disappearing` submodule working trees.
6. Run `SubmoduleEngine::materialize_submodules` for all `appearing` and `updated` submodules (hitting the local bare cache with zero network traffic when OIDs are cached).

---

## 8. Command Interception Matrix

`pgit <args...>` parses global Git options (`-C <dir>`, `-c <k=v>`, `--git-dir`, `--work-tree`, `--no-pager`, etc.) before the subcommand so they are preserved accurately.

### Git Commands

| Git Command | Mode | What `pgit` Changes | What Passes Through to `git` |
|---|---|---|---|
| `clone` | **Intercepted** | Acquires/refreshes bare cache; clones locally under `LOCK_SH`; restores real `origin` URL; drives `--recurse-submodules` via cache | All non-recursive clone flags (`-b`, `-n`, `--depth`, `--filter`, `-o`, `--bare`, etc.) |
| `submodule update` | **Intercepted** | Drives `--init`, `--recursive`, `--remote`, `-j` through bare cache + local clone into `.git/modules/<name>` + cycle guard | Respects `.gitmodules` & `.git/config` (`update`, `branch`, `ignore`, `active`) |
| `submodule init` | **Intercepted (light)** | Resolves URLs identically to Git; writes `submodule.<name>.url` & `active` in `.git/config`; optionally warms cache metadata | Standard `.git/config` semantics |
| `submodule add` | **Intercepted** | Acquires bare cache for target URL; clones locally into `<path>`; absorbs gitdir into `.git/modules/<name>`; updates `.gitmodules` & index | `-b`, `-f`, `--name`, `--depth` |
| `submodule sync` / `deinit` / `status` / `foreach` / `absorbgitdirs` / `summary` | **Passthrough** | None (materializations are standard Git submodules) | Direct `exec` to `git` |
| `fetch` | **Intercepted** | For named/default remote (when not `--all`/exotic refspec): updates bare cache under `LOCK_EX`, then fetches locally from cache into working tree under `LOCK_SH`; handles `--recurse-submodules` via cache | Complex refspecs, custom URLs, `--unshallow`, etc. fall back cleanly to `git` |
| `pull` | **Intercepted** | Runs cache-backed `fetch` first, then delegates merge/rebase to native `git`; reconciles submodules if `--recurse-submodules` or `submodule.recurse=true` | All merge/rebase/ff flags |
| `checkout` / `switch` | **Intercepted (default on; opt-out)** | Enabled by default (`pgit.autoReconcileSubmodules=true`): pre-checks dirty submodules, runs native switch, reconciles branch-local submodules from cache; disable with `--no-recurse-submodules` or `pgit.autoReconcileSubmodules=false` | Plain file checkouts (`git checkout -- file.rs`) and opt-out switches pass straight through |
| `worktree add` | **Passthrough (v1) / Intercepted (optional)** | v1: passthrough; optional enhancement: materialize submodules from cache in new worktree | Direct `exec` to `git` |
| Everything else (`status`, `add`, `diff`, `log`, `blame`, `commit`, `push`, `rebase`, `merge`, `stash`, `tag`, `branch`, `rev-parse`, ...) | **Zero-overhead Passthrough** | None (`execvp("git", args)` on Unix: preserves TTY, colors, pager, signals, exit code) | 100% native `git` |

### `pgit`-Native Management Commands

Namespaced under `pgit cache` and `pgit doctor` so they never collide with Git subcommands:

- `pgit cache list [--json]` — List cached bare repos, canonical IDs, disk size, and last fetch timestamp.
- `pgit cache path <url>` — Print the canonical ID and bare cache path for a URL.
- `pgit cache fetch [<url-or-id> | --all] [-j <N>]` — Refresh one or all cached bare repos from their remotes.
- `pgit cache gc [<url-or-id> | --all]` — Run `git -c gc.autoDetach=false gc` safely under `LOCK_EX`.
- `pgit cache rm <url-or-id>` — Remove a cached bare repo under `LOCK_EX` (safe: never breaks existing working trees).
- `pgit cache prune [--older-than <days>]` — Remove stale cache entries not fetched/used within the threshold.
- `pgit cache status` — Summary of `PGIT_HOME`, repo count, total disk usage, filesystem device ID, and active locks.
- `pgit doctor` — Verify `git` version (warn if `< 2.38`), check `PGIT_HOME` vs current directory `st_dev` hardlink compatibility, verify `gc.auto=0` across caches, detect orphaned `tmp/` directories or corrupted bare caches.

### Environment Variables & Escape Hatches

- `PGIT_HOME` — Override cache root directory (default `~/.pgit`).
- `PGIT_OFFLINE=1` — Forbid network fetches; fail fast on cache miss.
- `PGIT_FETCH_TTL=<secs>` — Skip remote fetch if cache was fetched within `<secs>`.
- `PGIT_PASSTHROUGH=1` — Bypass `pgit` completely and `exec` raw `git`.
- `PGIT_TRACE=1` — Log all intercepted decisions, canonical IDs, lock acquisitions, and `git` subprocess invocations to stderr.

---

## 9. Edge Cases & Git Compatibility Details

1. **`protocol.file.allow` (Git 2.38.1+ / CVE-2022-39253)**:
   - Modern Git blocks `file://` transport in submodules by default. `pgit` passes `-c protocol.file.allow=always` **strictly on its own internal local-clone/local-fetch subprocesses** targeting `~/.pgit/repos/...`, never modifying the user's global `~/.gitconfig`.
2. **Authentication & Credentials**:
   - All network-facing `git` subprocesses inherit stdin/stdout/stderr (when interactive) and environment (`SSH_AUTH_SOCK`, `GIT_ASKPASS`, `GIT_SSH_COMMAND`, `GIT_TERMINAL_PROMPT`). Credentials are never written into `[pgit]` config or logs.
3. **Shallow (`--depth`) & Partial Clones (`--filter=blob:none`)**:
   - The bare cache defaults to a full bare clone (so any historical gitlink commit or branch switch is instant). If the user passes `--depth` to `pgit clone`, it is applied to the local materialization or skipped cleanly with a note; optional `pgit.cacheFilter = blob:none` can be added later for giant monorepos.
4. **Git LFS**:
   - Because `origin` is restored to the real upstream URL immediately after local clone, `git-lfs` smudge/clean filters work transparently against the real remote.
5. **Non-`origin` Default Remote Names**:
   - Respect `clone.defaultRemoteName` and `-o <name>` when restoring remote URLs and resolving relative submodule URLs.
6. **Submodule Name vs Path Divergence**:
   - In `.gitmodules`, `[submodule "<name>"]` does not always equal `path = <path>` (especially after `git mv`). `pgit` always keys `.git/modules/<name>` and `.git/config` entries by the `.gitmodules` `<name>`, never assuming `name == path`.
7. **Detached `HEAD` & Missing Default Branch**:
   - Empty remote repositories or remotes whose `HEAD` points to an unborn branch are handled gracefully (bare cache initialized without failing on `HEAD` symref resolution).

---

## 10. Phased Implementation Roadmap

### Phase 1: Workspace Bootstrap, Git Runner & Transparent Passthrough
- Initialize `pgit/` Cargo workspace (`pgit-core`, `pgit-cli`) and `install.sh`.
- Implement `git.rs`: structured subprocess runner with `PGIT_TRACE`, stdin/stdout/stderr inheritance, captured plumbing output, and Unix `execvp` zero-overhead passthrough.
- Implement `dispatch.rs`: parse global Git flags (`-C`, `-c`, `--git-dir`, etc.) and route unknown/non-acquisition commands directly to `git`.
- Verify `pgit status`, `pgit log`, `pgit diff`, `pgit --version` behave identically to `git`.

### Phase 2: Identity, Locking & Bare Cache Manager
- Implement `identity.rs`: locator parser (HTTPS, SSH, SCP, `git://`, `file://`, local path), relative URL resolver, `insteadOf` integration, credential stripping, and collision-safe path mapping.
- Implement `lock.rs`: POSIX `flock(2)` shared/exclusive lock manager under `~/.pgit/locks/`.
- Implement `cache.rs`: atomic `tmp/` + `rename(2)` bare repo initialization, `gc.auto=0` invariants, `[pgit]` metadata, `fetch` with TTL & `--offline`, and on-demand single-OID fetch.
- Implement `pgit cache list|path|fetch|gc|rm|prune|status` and `pgit doctor`.

### Phase 3: Top-Level `clone`, `fetch` & `pull` Interception
- Implement `materialize.rs`: local clone under `LOCK_SH`, `st_dev` hardlink check, remote URL restoration, and flag forwarding.
- Wire `pgit clone` (non-recursive first), `pgit fetch`, and `pgit pull`.
- Verify hardlinked packfile inodes (`st_ino` match) and Disposable Cache Invariant (delete `~/.pgit` → working tree passes `git fsck` and `git fetch`).

### Phase 4: Submodule Materialization Engine
- Implement `submodule.rs`: `.gitmodules` + `.git/config` + `160000` gitlink parser (handling `name != path`, relative URLs, `update` modes, `active` rules).
- Implement cache-backed materialization into standard `.git/modules/<name>` + `git submodule absorbgitdirs`.
- Wire `pgit clone --recurse-submodules`, `pgit submodule init`, `pgit submodule update [--init] [--recursive] [--remote] [-j N]`, and `pgit submodule add`.
- Add exact-cycle detection (`(CanonicalId, CommitOid)` ancestor stack) and `--max-depth` guard.

### Phase 5: Branch-Local Submodule Reconciliation & Dirty Policy
- Implement `dirty.rs`: recursive dirty/untracked/unpushed commit detector.
- Implement `branch_sync.rs`: pre-switch gitlink diff, `abort` / `leave` / `park` policy enforcement, clean disappearing-submodule cleanup, and cache-backed materialization of appearing/updated submodules.
- Wire `pgit checkout` and `pgit switch` (and `pgit pull --recurse-submodules`).

### Phase 6: Hardening, Concurrency Stress Tests & Documentation
- Concurrency stress tests (parallel agents hitting cold caches, concurrent fetch + clone + gc).
- Cross-filesystem fallback verification and clear user diagnostics.
- Benchmark suite comparing `git clone --recursive` / branch switching vs `pgit` on multi-level submodule graphs.
- Write `pgit/README.md` with installation, usage, backup/archival workflow (`~/.pgit/repos/`), and configuration reference.

---

## 11. Verification & Test Strategy

All integration tests are hermetic (no external internet required) using local bare repositories as mock remotes, plus a lightweight `GIT_TRACE_PACKET` / fetch-counter harness to **prove** network acquisition counts.

- **Unit Tests (`pgit-core`)**:
  - URL canonicalization matrix (SSH/HTTPS/SCP/tokens/ports/trailing `.git`/case sensitivity/collisions).
  - Relative submodule URL resolution (`../peer.git`, `../../other/peer.git`, `./child.git`, detached HEAD fallback to `origin`).
  - Global Git flag parsing (`pgit -C dir -c k=v clone ...` vs `pgit status`).
  - Cycle detector (`A@a1 → B@b7 → A@a0` allowed; `A@a1 → B@b7 → A@a1` stopped).
- **Integration Tests**:
  1. **Acquire-Once Proof**: Clone repo twice into two workspaces; assert remote fetch count for cold clone = 1, warm second clone with TTL/offline = 0.
  2. **Hardlink Verification**: Stat packfiles in `~/.pgit/repos/.../objects/pack/*.pack` and `<workspace>/.git/objects/pack/*.pack`; assert identical `(st_dev, st_ino)` on same filesystem.
  3. **Disposable Cache Invariant**: Delete `~/.pgit` completely; assert `git fsck --full`, `git status`, `git log`, and `git fetch` succeed in every materialized repo and submodule.
  4. **Standard Submodule Layout**: Verify materialized submodules use `<super>/.git/modules/<name>`, relative `gitdir:` files, and pass plain `git submodule status` and `git status`.
  5. **Concurrency Stress**: Spawn 16 concurrent `pgit clone --recurse-submodules` processes against a cold cache; assert zero errors, single cold initialization, and `git fsck` passes on cache and all 16 clones.
  6. **Branch-Local Topology & Dirty Policy**:
     - Switch `main` (`libs/B`) ↔ `feature` (`libs/C`, `tools/D`) repeatedly; verify zero network fetches after first acquisition.
     - Modify a file / add an unpushed commit in `libs/B`, switch to `feature`; verify `abort` blocks safely, `leave` preserves directory, and `park` relocates without data loss.
  7. **Circular & Diamond Submodule Graphs**:
     - Diamond (`A → B, C`; `B, C → D`): `D` acquired once, materialized twice locally.
     - Historical cycle (`A@a1 → B@b7 → A@a0`): expands cleanly from single `A.git` cache.
     - Infinite cycle (`A@a1 → B@b7 → A@a1`): terminates cleanly with cycle warning.

---

## 12. Confirmed Design Decisions

1. **Auto-reconcile on `checkout` / `switch`**: Enabled **by default** (`pgit.autoReconcileSubmodules = true`) so branch-local submodule topologies stay in sync automatically, with opt-out via `--no-recurse-submodules` or `pgit.autoReconcileSubmodules = false`.
2. **Default `PGIT_FETCH_TTL`**: `0` seconds (always refresh remote refs on explicit `clone`/`fetch`/`pull`; zero network traffic when a pinned submodule gitlink OID is already present in the cache). The primary goal is centralizing Git stores under `~/.pgit/repos/`.
3. **Default `pgit.dirtySubmodulePolicy`**: `abort` (safest conservative default; refuses to destroy dirty or unpushed disappearing submodules, with `leave`, `park`, and `--force` available as explicit alternatives).
4. **Target OS Scope (v1)**: POSIX-first (Linux and macOS, leveraging `flock(2)`, `execvp`, and POSIX hardlinks); Windows support deferred.
