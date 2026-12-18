# pgit

> **pgit** makes repository acquisition persistent and repository materialization cheap, then lets Git remain Git.

`pgit` is a drop-in CLI wrapper around `git` that maintains one durable, central bare copy of every repository under `~/.pgit/repos/` and materializes ordinary, independent Git working trees via Git's native local-clone hardlink mechanism—including recursively and branch-locally across submodule graphs.

## Key Properties

- **Acquire Once**: Every remote repository is fetched into `~/.pgit/repos/...` once. Repeated clones, nested diamond/cyclic submodules, and branch switches materialize locally with POSIX hardlinks.
- **Boring Git Materializations**: Every checkout and submodule uses standard Git layout (`.git/modules/<name>` and real `origin` URLs). Plain `git`, IDEs, hooks, and `git-lfs` work without knowing `pgit` exists.
- **Disposable Cache Invariant**: Because `pgit` uses standard local clones (object hardlinks) instead of `--shared` alternates, deleting `~/.pgit` never corrupts any existing working tree.
- **Central Backup & Archival Store**: `~/.pgit/repos/` contains only self-contained bare Git repositories (locks and temp staging live separately in `~/.pgit/locks/` and `~/.pgit/tmp/`), making it an ideal single directory to back up with `rsync`, `restic`, `borg`, or `tar`.
- **Safe Branch-Local Submodules**: `pgit switch` and `pgit checkout` automatically reconcile branch-local submodule topologies by default, while refusing to destroy dirty or unpushed submodules (`abort` by default).

## Install

`pgit` is bundled with the `git-untangle` workspace and installer:

```bash
# From the git-untangle repository root (builds and installs all tools including pgit)
./install.sh --local

# Or install only pgit via Cargo
cargo install --path pgit/crates/pgit-cli
```

## Quick Start

Use `pgit` anywhere you would use `git`:

```bash
# Acquire into ~/.pgit/repos/ and materialize locally via hardlinks
pgit clone --recurse-submodules git@github.com:org/superproject.git

# Switch between branches with different submodule layouts (auto-reconciles from cache)
pgit switch feature-branch

# Disable auto-reconcile for a single switch if desired
pgit switch --no-recurse-submodules other-branch

# Cache-backed fetch / pull / submodule operations
pgit pull
pgit submodule update --init --recursive -j 4
pgit submodule add https://github.com/org/lib.git libs/lib

# All other Git commands pass straight through via execvp
pgit status
pgit diff
pgit commit -m "work"
pgit push
```

## Cache Management & Diagnostics

```bash
pgit cache list [--json]            # List cached bare repositories
pgit cache path <url>               # Print canonical bare cache path for a URL
pgit cache fetch [<url-or-id>|--all]# Refresh one or all cached bare repos
pgit cache gc [<url-or-id>|--all]   # Run `git gc` safely under exclusive flock
pgit cache rm <url-or-id>           # Remove a cached bare repo
pgit cache prune --older-than 90    # Prune caches not fetched in 90+ days
pgit cache status [--json]          # Show cache root, size, and hardlink FS status
pgit doctor [--json]                # Check git version, hardlink FS, and invariants
```

## Configuration

### Environment Variables

| Variable | Default | Description |
|---|---|---|
| `PGIT_HOME` | `~/.pgit` | Central cache root directory (place on same filesystem as workspaces for zero-copy hardlinks) |
| `PGIT_FETCH_TTL` | `0` | Seconds to consider cached refs fresh before re-fetching on `clone`/`fetch`/`pull` |
| `PGIT_OFFLINE` | `0` | Set to `1` to forbid all network fetches (fail fast on cache miss) |
| `PGIT_DIRTY_SUBMODULE_POLICY` | `abort` | Policy for dirty disappearing submodules on branch switch: `abort`, `leave`, or `park` |
| `PGIT_AUTO_RECONCILE` | `true` | Auto-reconcile branch-local submodules on `checkout`/`switch` |
| `PGIT_PASSTHROUGH` | `0` | Set to `1` to bypass `pgit` completely and exec raw `git` |
| `PGIT_TRACE` | `0` | Set to `1` to trace all intercepted `git` invocations to stderr |

### Git Config & `~/.pgit/config.toml`

Equivalent settings can be stored in `~/.pgit/config.toml` or Git config (`pgit.home`, `pgit.autoReconcileSubmodules`, `pgit.dirtySubmodulePolicy`, `pgit.ignoreUntrackedOnSwitch`, `pgit.maxSubmoduleDepth`, `pgit.fetchTtl`):

```toml
fetch_ttl_secs = 0
auto_reconcile_submodules = true
dirty_submodule_policy = "abort"
ignore_untracked_on_switch = false
max_submodule_depth = 64
```

## Backing Up `~/.pgit/repos/`

Because every bare repository in `~/.pgit/repos/` has `gc.auto = 0` and lockfiles live in `~/.pgit/locks/`, you can snapshot all your repositories cleanly:

```bash
restic backup ~/.pgit/repos
# or:
rsync -a --delete ~/.pgit/repos/ /mnt/backup/pgit-repos/
```
