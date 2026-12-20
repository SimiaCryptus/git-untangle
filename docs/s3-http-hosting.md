# Static S3 / HTTP Repository Hosting & GitScope Mounting

> **Sync a Git repository to any static HTTP bucket with directory manifests, and mount it directly in GitScope—no Git server, no Lambda proxy, and no upfront clone.**

---

## 1. Overview & Motivation

Today, opening a remote repository in the [GitScope](../gitscope/README.md) browser PWA requires either:

1. **Cloning over Git Smart-HTTP** via the AWS Lambda CORS proxy (`/git/*`), which requires server-side compute, is restricted to allowlisted GitHub owners, and downloads the entire repository into IndexedDB before the first commit renders.
2. **Importing a `.git` ZIP archive**, which is manual and capped at 25 MiB uncompressed.

Meanwhile, `git-untangle` produces rich Git-native artifacts—untangled commit DAGs (`refs/replace/*`), Minimum Change Scripts (`refs/notes/mcs`), and code review sessions (`refs/notes/review/*`)—that are ideal for sharing as read-only snapshots (e.g., team code-review links, project documentation, release audits, or public portfolios).

This feature adds two tightly coupled, minimal pieces:

1. **GitScope HTTP Filesystem Backend (`http-fs`)**: A read-only `isomorphic-git` filesystem adapter (`gitscope/src/fs/http-adapter.ts`) that mounts any repository hosted over plain HTTP/HTTPS (such as a public AWS S3 static website bucket) using lightweight JSON directory-listing manifests.
2. **Local CLI Publisher (`git scope publish`)**: A thin CLI subcommand in `commit-untangle-cli` that is little more than **S3 rsync with manifests**—it stages/packs a clean snapshot of `.git/` (and optionally the working tree), generates directory listing manifests, and syncs them to S3 (or a local output directory) in a reader-safe order.

### Design Principles

- **Plain HTTP static files only:** Works on public S3 website buckets, CloudFront + S3 OAC, Cloudflare R2, Google Cloud Storage, GitHub Pages, or `python3 -m http.server`—no server-side code or S3-specific XML APIs required on the client.
- **Zero-404 directory & stat resolution:** Because static HTTP cannot list directories, generated listing manifests let the client answer `readdir`, `readdirWithTypes`, `stat`, `lstat`, and missing-path (`ENOENT`) checks purely in memory without probing the network.
- **Minimal CLI surface:** Following `GitCliBackend`'s philosophy of delegating to native tools rather than reimplementing protocols, the local publisher generates manifests and delegates object synchronization to `aws s3 sync` (with `--output-dir` for tool-agnostic syncing).
- **Read-only & shareable by URL:** Mounted HTTP repositories are strictly read-only (`permissionMode: "read"`) and addressable via a single shareable GitScope URL (`https://gitscope.cognotik.com/?repo=<url>&commit=<oid>`).

---

## 2. System Architecture

```mermaid
flowchart LR
    subgraph Local["Local Machine (git-untangle CLI)"]
        REPO[("Local Git Repo<br/>.git/ + worktree")]
        PUB["git scope publish<br/>1. Pack / sanitize mirror<br/>2. Generate manifests<br/>3. Two-phase aws s3 sync"]
        REPO --> PUB
    end

    subgraph S3["Static HTTP Host (Public S3 Web Bucket / CDN)"]
        OBJ[".git/objects/pack/*<br/>(immutable, 1y cache)"]
        REFS[".git/HEAD, packed-refs, refs/**<br/>(no-cache)"]
        MAN[".gitscope-manifest.json<br/>+ .gitscope-index.json<br/>(no-cache)"]
    end

    subgraph Browser["GitScope PWA (Web Worker)"]
        UI["React UI + URL State<br/>(?repo=...&commit=...)"]
        ENG["Engine + isomorphic-git<br/>(backend: 'http-fs', read-only)"]
        ADAPT["HttpFsAdapter<br/>(src/fs/http-adapter.ts)"]
        CACHE["Memory + Cache API<br/>(immutable objects cached)"]
        UI --> ENG --> ADAPT --> CACHE
    end

    PUB -- "Phase A: objects/files" --> OBJ
    PUB -- "Phase B: refs + manifests" --> REFS
    PUB -- "Phase B: manifests last" --> MAN

    ADAPT -- "HTTP GET (CORS)" --> MAN
    ADAPT -- "HTTP GET (CORS)" --> REFS
    ADAPT -- "HTTP GET (CORS)" --> OBJ
```

---

## 3. On-Bucket Layout & Manifest Specification

Static HTTP servers do not expose POSIX `readdir()` or `stat()`. To let `isomorphic-git` and GitScope's `Engine` treat an HTTP prefix as a mounted filesystem, the publisher writes a **root manifest** and **per-directory listing files**.

### 3.1 Repository Layout Modes

| Mode                         | What is synced to S3                             | Working files in GitScope                                | Best for                                                                     |
| :--------------------------- | :----------------------------------------------- | :------------------------------------------------------- | :--------------------------------------------------------------------------- |
| **`git-only`** _(default)_   | `.git/` + manifests only                         | Derived directly from `HEAD^{tree}` via `isomorphic-git` | Fastest sync, smallest bucket footprint, zero duplicate files                |
| **`full`** (`--layout full`) | `.git/` + tracked working-tree files + manifests | Read directly from HTTP paths                            | Hosting raw files alongside Git history, or publishing uncommitted snapshots |

### 3.2 Root Manifest (`.gitscope-manifest.json`)

Placed at `<repo-prefix>/.gitscope-manifest.json`. This is the single entrypoint GitScope fetches when mounting a URL.

```json
{
  "version": 1,
  "name": "git-untangle",
  "generatedAt": "2026-12-17T15:30:00Z",
  "revision": "1765985400-8f3a1c2d",
  "layout": "git-only",
  "indexFile": ".gitscope-index.json",
  "defaultBranch": "main",
  "head": "9fceb02d0ae598e95dc970b74767f19372d61af8",
  "stats": {
    "fileCount": 14,
    "totalBytes": 4821904,
    "packCount": 1,
    "looseObjectCount": 0
  },
  "inlineDirs": {
    ".": [{ "name": ".git", "type": "dir" }],
    ".git": [
      { "name": "HEAD", "type": "file", "size": 23, "mtimeMs": 1765985400000 },
      { "name": "config", "type": "file", "size": 142, "mtimeMs": 1765985400000 },
      { "name": "packed-refs", "type": "file", "size": 1840, "mtimeMs": 1765985400000 },
      { "name": "objects", "type": "dir" },
      { "name": "refs", "type": "dir" }
    ],
    ".git/objects": [{ "name": "pack", "type": "dir" }],
    ".git/objects/pack": [
      { "name": "pack-7a2b...c9.idx", "type": "file", "size": 148200, "mtimeMs": 1765985400000 },
      { "name": "pack-7a2b...c9.pack", "type": "file", "size": 4671200, "mtimeMs": 1765985400000 }
    ],
    ".git/refs": [
      { "name": "heads", "type": "dir" },
      { "name": "tags", "type": "dir" },
      { "name": "notes", "type": "dir" }
    ],
    ".git/refs/heads": [],
    ".git/refs/tags": [],
    ".git/refs/notes": []
  }
}
```

#### Key Fields

- `version`: Schema version (`1`).
- `revision`: Opaque string updated on every publish; used by the client to detect updates on Refresh and bust stale mutable-file caches.
- `layout`: `"git-only"` or `"full"`.
- `indexFile`: Filename of per-directory listing files (default `".gitscope-index.json"`).
- `inlineDirs` _(optional optimization)_: Pre-populated directory listings for `.git/` metadata directories (excluding large loose-object fanout buckets if any). When present, GitScope boots `snapshot()` without issuing separate directory-index HTTP requests for `.git`, `.git/refs/*`, or `.git/objects/pack`.

### 3.3 Per-Directory Listing File (`.gitscope-index.json`)

Every synced directory contains a `.gitscope-index.json` file listing its immediate children:

```json
{
  "version": 1,
  "dir": "src/fs",
  "entries": [
    { "name": "fsa-adapter.ts", "type": "file", "size": 10248, "mtimeMs": 1765985310000 },
    { "name": "http-adapter.ts", "type": "file", "size": 8412, "mtimeMs": 1765985400000 },
    { "name": "registry.ts", "type": "file", "size": 3790, "mtimeMs": 1765985200000 }
  ]
}
```

Why per-directory listing files (in addition to `inlineDirs` for `.git/`):

1. **Incremental rsync friendliness:** Modifying a file only changes its immediate parent's `.gitscope-index.json` and the root `.gitscope-manifest.json`; untouched directories are not re-uploaded.
2. **Lazy scaling:** Large repositories in `full` mode do not force the browser to download a massive monolithic file tree upfront—directories are listed on demand.
3. **Zero-404 `stat()` / `ENOENT`:** Once a directory's index is loaded, any lookup for a missing file in that directory (e.g., `isomorphic-git` probing loose objects, `.git/shallow`, `.gitmodules`, or `refs/notes/*`) immediately throws `ENOENT` in memory with **0 network round-trips**.

### 3.4 Optional Multi-Repo Bucket Catalog (`.gitscope-catalog.json`)

A bucket hosting multiple repositories under prefixes can optionally expose `<bucket-root>/.gitscope-catalog.json`:

```json
{
  "version": 1,
  "title": "SimiaCryptus Published Repositories",
  "repos": [
    {
      "name": "git-untangle",
      "path": "repos/git-untangle/",
      "description": "Semantic Git commit decomposition & review suite",
      "defaultBranch": "main",
      "updatedAt": "2026-12-17T15:30:00Z"
    }
  ]
}
```

GitScope can point its repository browser at a catalog URL in addition to mounting individual repository URLs directly.

---

## 4. GitScope Client Design (`gitscope/`)

### 4.1 Workspace Backend & Registry (`src/types.ts`, `src/fs/registry.ts`)

Extend `WorkspaceBackendKind` and `WorkspaceRecord`:

```ts
// src/types.ts
export type WorkspaceBackendKind = 'idb' | 'local-fs' | 'http-fs' | 'server';

export type HttpMountInfo = {
  url: string; // Normalized base URL (trailing slash stripped)
  layout: 'git-only' | 'full';
  revision?: string;
};
```

- `WorkspaceRecord` (in `src/fs/registry.ts`) adds `httpMount?: HttpMountInfo`.
- `WorkspaceSummary` and `Snapshot` carry `httpMount?: HttpMountInfo` and `permissionMode: "read"`.
- Opening the same HTTP URL reuses its existing `WorkspaceRecord` (deduplicated by normalized `httpMount.url`), mirroring how `openLocalDirectory` deduplicates by `FileSystemDirectoryHandle.isSameEntry`.

### 4.2 HTTP Filesystem Adapter (`src/fs/http-adapter.ts`)

Implements the same Node-style `{ promises, clearCache }` interface as `createFsaAdapter` (`src/fs/fsa-adapter.ts`), compatible with `isomorphic-git`:

```ts
export interface HttpFsAdapter {
  promises: {
    readFile(path: string, options?: string | { encoding?: string }): Promise<Uint8Array | string>;
    writeFile(path: string, data: Uint8Array | string, options?: any): Promise<void>;
    unlink(path: string): Promise<void>;
    readdir(path: string): Promise<string[]>;
    readdirWithTypes(path: string): Promise<{ name: string; isDirectory: boolean }[]>;
    mkdir(path: string, options?: any): Promise<void>;
    rmdir(path: string): Promise<void>;
    stat(path: string): Promise<FsaStat>;
    lstat(path: string): Promise<FsaStat>;
    chmod(path: string, mode: number): Promise<void>;
    readlink(path: string): Promise<string>;
    symlink(target: string, path: string): Promise<void>;
    flush(): Promise<void>;
  };
  manifest: HttpRepoManifest;
  clearCache(): void;
  reloadManifest(): Promise<HttpRepoManifest>;
}
```

#### Behavioral Details

1. **Manifest Filtering:** `readdir` and `readdirWithTypes` strip `.gitscope-manifest.json` and `.gitscope-index.json` so neither `isomorphic-git` nor `Engine.walk()` ever treats manifest files as repository files.
2. **Manifest-Backed `stat` / `lstat`:** Look up the path in its parent directory's cached listing. If the parent directory does not exist in its own parent's listing, throw `ENOENT` immediately—no HTTP `HEAD` or `GET` is issued for non-existent paths.
3. **Request Deduplication & URL Encoding:** Encode each path segment with `encodeURIComponent` (handling spaces, `#`, `%`, `?`). Coalesce concurrent `fetch` calls for the same path via an in-flight `Map<string, Promise<Uint8Array>>`.
4. **Tiered Caching:**
   - **Immutable Git objects** (`.git/objects/pack/*.pack`, `.git/objects/pack/*.idx`, `.git/objects/[0-9a-f]{2}/[0-9a-f]{38}`): Cached in an in-memory LRU and optionally in the browser `Cache` API (`caches.open("gitscope-http-objects-v1")`), keyed by URL. Repeat visits and refreshes reuse cached packfiles instantly.
   - **Mutable metadata** (`.gitscope-manifest.json`, `.gitscope-index.json`, `.git/HEAD`, `.git/packed-refs`, `.git/refs/**`): Fetched with `cache: "no-cache"` (or `?rev=<manifest.revision>` after root manifest fetch) and cleared on `clearCache()` / `reloadManifest()`.
5. **Strict Read-Only Enforcement:** `writeFile`, `unlink`, `mkdir`, `rmdir`, `chmod`, and `symlink` throw a POSIX `EROFS` error (`EROFS: read-only file system`). `readlink` throws `EINVAL` (matching `fsa-adapter.ts`). `flush()` is a no-op.

### 4.3 Engine & Worker Integration (`src/engine.ts`, `src/git.worker.ts`)

1. **New RPC Method `openHttpRepo(url: string, name?: string)`:**
   - Normalizes and validates the URL (`http:` or `https:` only).
   - Fetches `<url>/.gitscope-manifest.json` via `this.fetchImpl` and validates `version === 1`.
   - Instantiates `createHttpFsAdapter(url, manifest, this.fetchImpl)`.
   - Persists/updates the `WorkspaceRecord` in `WorkspaceRegistry` with `backend: "http-fs"`, `permissionMode: "read"`, and `httpMount`.
   - Sets `this.backend = "http-fs"`, `this.fs = adapter`, `this.dir = "/"`, and returns `this.snapshot()`.
2. **`openWorkspace(id)`:**
   - When `record.backend === "http-fs"`, instantiates `createHttpFsAdapter` and fetches the latest root manifest.
3. **Critical `snapshot()` Optimization for `http-fs`:**
   - **Skip `git.statusMatrix()`:** `Engine.snapshot()` currently runs `git.statusMatrix()` across the working tree, which would force HTTP `GET`s for every working file. For `this.backend === "http-fs"`, return `status: []` directly.
   - **`git-only` File Listing:** When `httpMount.layout === "git-only"`, derive `snapshot.files` from `HEAD^{tree}` (via `git.listFiles({ ...this.ctx, ref: "HEAD" })` or tree walk over already-cached packfiles) instead of calling `this.walk(this.dir)` over HTTP. Serve `file(path)` via `fileAtCommit(head, path)`.
4. **Refresh Semantics:**
   - `Engine.refresh()` calls `adapter.reloadManifest()` and `this.resetCaches()`, re-reading mutable refs/manifests while keeping immutable packfile caches warm.
5. **Read-Only Guardrails:**
   - Mutating `Engine` methods (`saveFile`, `deleteFile`, `stage`, `commit`, `checkout`, `merge`, `cherryPick`, `createBranch`, `addReviewComment`, `saveHook`, etc.) check `if (this.backend === "http-fs") throw Error("This HTTP repository is mounted read-only.");`.
   - In `git.worker.ts`, add `openHttpRepo` to the RPC dispatch table; read-only operations continue to run under shared Web Locks.

### 4.4 URL State & UI (`src/urlState.ts`, `src/main.tsx`)

1. **Direct URL Mounting (`?repo=`):**
   - Add `repo?: string` to `UrlState` in `src/urlState.ts` (parsed and preserved alongside `commit`, `view`, `base`, `head`, `path`, `file`, `q`).
   - On app bootstrap, if `?repo=<url>` is present, automatically call `openHttpRepo(url)` before resolving `commit` / `view` / `file`.
   - Example shareable link:
     ```text
     https://gitscope.cognotik.com/?repo=https://repos.example.com/git-untangle/&commit=9fceb02&view=reviews
     ```
2. **Workspace Switcher & Mount Dialog (`src/main.tsx`):**
   - Add a **Mount HTTP / S3 URL** option alongside **Open local folder** and **Clone remote** (or as a tab in the Clone/Open modal).
   - Display a `HTTP (read-only)` badge in the workspace header and sidebar list.
   - Expose the **Refresh** button (already enabled for `local-fs` and `server`) for `http-fs` so users can pull newly published commits.
   - Disable or hide write-only UI controls (working-file editing/saving, staging, committing, hook editing, submodule mutation) when `snapshot.backend === "http-fs"`.
   - _(Optional follow-up)_ Add a **"Copy to local browser workspace"** action that materializes the mounted HTTP repo into IndexedDB if the user wants to experiment locally.

---

## 5. Local CLI Publisher (`git-untangle`)

Because GitScope handles Git object parsing in the browser, the local tool's job is intentionally small: **prepare a clean, packed snapshot, write the JSON manifests, and rsync it to S3**.

### 5.1 Command Interface

Add a `publish` subcommand to `git-scope` (`crates/commit-untangle-cli/src/scope_publish.rs`), invoked via Git's standard subcommand discovery as `git scope publish`:

```bash
# Publish the current repository to a public S3 bucket prefix
git scope publish s3://my-public-repos/git-untangle

# Publish and print a ready-to-open GitScope URL
git scope publish s3://my-public-repos/git-untangle \
  --public-url https://my-public-repos.s3-website-us-east-1.amazonaws.com/git-untangle

# Publish to Cloudflare R2 / MinIO / S3-compatible endpoint
git scope publish s3://my-bucket/my-repo \
  --endpoint-url https://<account>.r2.cloudflarestorage.com

# Include working-tree files in addition to .git/
git scope publish s3://my-public-repos/my-repo --layout full

# Generate staged mirror + manifests locally (for preview, rsync, or GitHub Pages)
git scope publish --output-dir ./dist-repo

# Preview files and sync commands without uploading
git scope publish s3://my-public-repos/git-untangle --dry-run
```

#### Options & Git Config Defaults

| Flag                   | Git Config Key              | Default                            | Description                                                                                               |
| :--------------------- | :-------------------------- | :--------------------------------- | :-------------------------------------------------------------------------------------------------------- |
| `<TARGET>`             | `gitscope.publishTarget`    | _(required unless `--output-dir`)_ | S3 destination URI (`s3://bucket/prefix`)                                                                 |
| `--output-dir <PATH>`  | —                           | _(temp dir)_                       | Write staged repo + manifests to a local directory (skips S3 upload when `<TARGET>` is omitted)           |
| `--layout <MODE>`      | `gitscope.publishLayout`    | `git-only`                         | `git-only` (`.git/` only) or `full` (`.git/` + tracked working files)                                     |
| `--no-pack`            | —                           | `false`                            | Sync existing `.git/objects/` as-is instead of packing into a consolidated `.pack`/`.idx` + `packed-refs` |
| `--include-hooks`      | —                           | `false`                            | Include `.git/hooks/` (excluded by default for safety)                                                    |
| `--no-delete`          | —                           | `false`                            | Do not delete stale remote files removed from the local mirror                                            |
| `--public-url <URL>`   | `gitscope.publishPublicUrl` | _(derived if possible)_            | Public HTTP(S) base URL corresponding to `<TARGET>`, used to print the shareable GitScope link            |
| `--gitscope-url <URL>` | `gitscope.url`              | `https://gitscope.cognotik.com`    | GitScope web app base URL for the printed link                                                            |
| `--profile <NAME>`     | `gitscope.awsProfile`       | _(env default)_                    | AWS CLI profile passed to `aws s3 sync`                                                                   |
| `--endpoint-url <URL>` | `gitscope.s3EndpointUrl`    | _(AWS default)_                    | Custom S3-compatible endpoint (R2, MinIO, DigitalOcean Spaces)                                            |
| `--dry-run`            | —                           | `false`                            | Print manifest stats and exact sync operations without modifying S3                                       |

### 5.2 Staging, Packing & Sanitization Pipeline

The publisher **never mutates the user's local `.git` directory**:

1. **Create a Clean Staging Mirror (Temp Dir or `--output-dir`):**
   - For `git-only` (default): run `git clone --mirror --no-hardlinks` (or `git clone --bare`) into `<stage>/.git`, then run `git -C <stage>/.git pack-refs --all` and `git -C <stage>/.git repack -ad` (unless `--no-pack`).
   - Verify that custom ref namespaces used by `git-untangle`—specifically `refs/notes/*` (`refs/notes/mcs`, `refs/notes/review/*`) and `refs/replace/*`—are included in the mirror (`--mirror` copies all `refs/*`).
   - For `full`: additionally copy tracked working-tree files (`git ls-files -z`) into `<stage>/`, skipping `PRUNED_DIRS` and untracked/ignored files so secrets like `.env` are never leaked.
2. **Sanitize `.git/` Before Publishing:**
   - Remove volatile/local-only files: `logs/`, `COMMIT_EDITMSG`, `FETCH_HEAD`, `ORIG_HEAD`, `index.lock`, `packed-refs.lock`, and `hooks/` (unless `--include-hooks`).
   - Scrub `.git/config`: strip embedded credentials (`https://user:token@host/...` -> `https://host/...`), drop `credential.*` and `http.extraHeader` entries, and emit a warning if any credential pattern was redacted.
   - Ensure `bare = false` is not required by `isomorphic-git` (keep standard `.git/` subdirectory layout so `Engine` mounts `/` with `.git` inside it uniformly across `git-only` and `full` layouts).
3. **Generate Manifests:**
   - Walk `<stage>` bottom-up and write `.gitscope-index.json` into every directory (sorted lexicographically by `name` for deterministic diffs).
   - Write `<stage>/.gitscope-manifest.json` with `stats`, `head`, `defaultBranch`, `revision`, and `inlineDirs` for `.git/` metadata directories.

### 5.3 Two-Phase Atomic S3 Sync

To prevent a browser reading mid-sync from seeing a manifest or ref that points to an object not yet uploaded, the publisher invokes `aws s3 sync` in two ordered passes:

```bash
# Phase A: Upload immutable Git objects & working files first (no --delete yet)
aws s3 sync "<stage>/.git/objects" "s3://<bucket>/<prefix>/.git/objects" \
  --cache-control "public, max-age=31536000, immutable"

# (If layout == full, sync working tree files excluding manifests and .git/)
aws s3 sync "<stage>" "s3://<bucket>/<prefix>" \
  --exclude ".git/*" \
  --exclude ".gitscope-manifest.json" \
  --exclude "*/.gitscope-index.json" \
  --exclude ".gitscope-index.json" \
  --cache-control "public, max-age=300"

# Phase B: Upload mutable refs, HEAD, config, and directory manifests last (with --delete)
aws s3 sync "<stage>" "s3://<bucket>/<prefix>" \
  --exclude ".git/objects/*" \
  --cache-control "no-cache, must-revalidate" \
  --delete

# Optional Phase C: Prune old packfiles after refs & manifests point to the new pack
aws s3 sync "<stage>/.git/objects" "s3://<bucket>/<prefix>/.git/objects" \
  --cache-control "public, max-age=31536000, immutable" \
  --delete
```

> [!TIP]
> Because `.git/objects/pack/pack-<hash>.pack` filenames are content-addressed, unchanged packfiles are skipped by `aws s3 sync` automatically. Running Phase C _after_ Phase B ensures readers never hit a missing packfile during a repack.

---

## 6. S3 Bucket & Static Hosting Setup

### 6.1 Required CORS Configuration

Because GitScope runs in the browser at `https://gitscope.cognotik.com` (or `http://127.0.0.1:5175` in dev) and fetches cross-origin from the bucket, the S3 bucket **must** allow `GET` and `HEAD` via CORS:

```json
[
  {
    "AllowedOrigins": ["https://gitscope.cognotik.com", "http://127.0.0.1:5175"],
    "AllowedMethods": ["GET", "HEAD"],
    "AllowedHeaders": ["*"],
    "ExposeHeaders": ["ETag", "Content-Length"],
    "MaxAgeSeconds": 3600
  }
]
```

_(Use `"AllowedOrigins": ["*"]` if you want any self-hosted GitScope instance to mount the bucket.)_

### 6.2 Public S3 Static Website Bucket Policy

For a public S3 website bucket (note that S3 website endpoints are HTTP-only unless fronted by CloudFront; browsers may block mixed-content `http://` fetches from `https://gitscope.cognotik.com`, so **HTTPS via S3 REST endpoint or CloudFront is strongly recommended**):

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Sid": "PublicReadGitScopeRepos",
      "Effect": "Allow",
      "Principal": "*",
      "Action": "s3:GetObject",
      "Resource": "arn:aws:s3:::my-public-repos/*"
    }
  ]
}
```

> [!IMPORTANT]
> **HTTPS & Mixed Content:** When GitScope is served over `https://gitscope.cognotik.com`, browsers block `fetch()` to plain `http://` S3 website URLs (`http://<bucket>.s3-website-<region>.amazonaws.com/...`). Use either:
>
> - The bucket's HTTPS virtual-hosted REST URL (`https://<bucket>.s3.<region>.amazonaws.com/<prefix>`), which supports public `GetObject` + CORS over HTTPS with zero extra infrastructure, **or**
> - A CloudFront distribution with OAC + a CORS Response Headers Policy (matching `gitscope/terraform/s3.tf` and `cloudfront.tf`), which also adds automatic Brotli/Gzip compression for JSON manifests and packfiles.

### 6.3 Cache-Control Summary

| Path Pattern                                         | `Cache-Control`                       | Rationale                                                                    |
| :--------------------------------------------------- | :------------------------------------ | :--------------------------------------------------------------------------- |
| `.git/objects/**`                                    | `public, max-age=31536000, immutable` | Packfiles and loose objects are content-addressed and never mutated in place |
| `.git/HEAD`, `.git/packed-refs`, `.git/refs/**`      | `no-cache, must-revalidate`           | Branches, tags, and notes move on every publish                              |
| `.gitscope-manifest.json`, `**/.gitscope-index.json` | `no-cache, must-revalidate`           | Must reflect newly added/removed files immediately on Refresh                |
| Working-tree files (`full` mode)                     | `public, max-age=300` (or `no-cache`) | Short cache or ETag revalidation                                             |

---

## 7. Security, Limits & Edge Cases

- **Public Bucket Exposure:** Everything synced to a public bucket is world-readable. `git scope publish` defaults to `git-only` (tracked history only), excludes `hooks/` and reflogs, and scrubs URL credentials from `.git/config`. Users should still avoid publishing repositories containing secrets in Git history.
- **Packfile Memory & Size Limits:** `isomorphic-git` reads entire `.pack` files via `fs.promises.readFile()`. Practical browser performance is best for repositories with packfiles under ~50–100 MiB. (A future optimization can add HTTP `Range` request support or split packfiles via `git repack --max-pack-size=10m`.)
- **Submodules (`160000` gitlinks):** GitScope displays submodule entries from `.gitmodules` and tree gitlinks read-only. Browsing into a submodule requires that submodule to be separately mounted or published.
- **Symlinks (`120000`):** Handled identically to `fsa-adapter.ts` (`readlink` throws `EINVAL`; GitScope tolerates symlinks in trees as non-editable entries).
- **Special Characters in Filenames:** `HttpFsAdapter` encodes each path segment individually (`encodeURIComponent`) so files containing spaces, `#`, `%`, or `?` resolve cleanly against S3 keys.
- **CORS & Auth Errors:** `HttpFsAdapter` distinguishes network/CORS failures (`TypeError: Failed to fetch`) from HTTP `403`/`404` and surfaces actionable diagnostics in GitScope (e.g., _"Failed to fetch `.gitscope-manifest.json` — verify HTTPS and S3 bucket CORS configuration"_).

---

## 8. Verification & Testing Plan

1. **GitScope Adapter Unit Tests (`gitscope/tests/http-adapter.test.ts`):**
   - Mock `fetchImpl` backed by an in-memory directory tree + generated `.gitscope-manifest.json` and `.gitscope-index.json`.
   - Verify `readdir`, `readdirWithTypes` (manifest files hidden), `stat`, `lstat`, `readFile` (binary & UTF-8), segment URL-encoding, in-flight request deduplication, zero-network `ENOENT` on missing paths, and `EROFS` on all write methods.
2. **GitScope Engine & URL State Tests (`gitscope/tests/engine.test.ts`, `gitscope/tests/url-state.test.ts`):**
   - Mount a real packed Git fixture (with branches, tags, `refs/notes/mcs`, and `refs/notes/review/*`) via `openHttpRepo` in both `git-only` and `full` layouts.
   - Verify `snapshot()` skips `statusMatrix`, loads commits/diffs/notes/blame, and rejects mutating RPCs with read-only errors.
   - Verify `?repo=...` parsing, serialization, and preservation in `urlState.ts`.
3. **CLI Unit & Integration Tests (`crates/commit-untangle-cli/tests/`):**
   - Run `git scope publish --output-dir <tmp>` on a fixture repo with `refs/notes/mcs`, `refs/notes/review/*`, `refs/replace/*`, hooks, reflogs, and a `.git/config` containing `https://user:secret@github.com/org/repo.git`.
   - Assert manifest JSON validity, sorted entries, `inlineDirs` completeness, credential redaction, exclusion of hooks/reflogs/locks, and expected two-phase `aws s3 sync` arguments under `--dry-run`.
4. **End-to-End Playwright Test (`e2e/`):**
   - Publish a fixture repo with `git scope publish --output-dir <tmp>`.
   - Serve `<tmp>` over a local static HTTP server with CORS headers.
   - Open GitScope at `/?repo=http://127.0.0.1:<port>/` and assert commit DAG rendering, diff viewer, Git notes/reviews inspection, Refresh after a second publish, and disabled write controls.

---

## 9. Implementation Roadmap

| Phase       | Scope                                         | Key Deliverables                                                                                                                                                             |
| :---------- | :-------------------------------------------- | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Phase 1** | **Manifest Contract & `HttpFsAdapter`**       | Define `HttpRepoManifest` / `HttpDirIndex` types; implement `gitscope/src/fs/http-adapter.ts` + unit tests; extend `WorkspaceBackendKind` and `WorkspaceRegistry`.           |
| **Phase 2** | **GitScope Engine, URL State & UI**           | Add `openHttpRepo`, `snapshot()` `git-only` fast path, read-only guards, `?repo=` URL mounting, and "Mount HTTP / S3 URL" UI in `gitscope/src/main.tsx`.                     |
| **Phase 3** | **Local CLI Publisher (`git scope publish`)** | Implement `crates/commit-untangle-cli/src/scope_publish.rs` (staging/packing, `.git/config` sanitization, manifest generation, `--output-dir`, and two-phase `aws s3 sync`). |
| **Phase 4** | **E2E Verification & Hosting Docs**           | Add Playwright static-HTTP E2E test, optional `.gitscope-catalog.json` browser support, and Terraform/AWS S3 CORS example snippets.                                          |
