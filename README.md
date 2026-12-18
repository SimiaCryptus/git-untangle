# `git-untangle`

[![CI](https://github.com/SimiaCryptus/git-untangle/actions/workflows/ci.yml/badge.svg)](https://github.com/SimiaCryptus/git-untangle/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](Cargo.toml)
[![GitScope Web App](https://img.shields.io/badge/app-gitscope.cognotik.com-0ea5e9.svg)](https://gitscope.cognotik.com/)

> **Git is the execution substrate, Rust owns the invariants, and the LLM proposes semantic graph edits.**

`git-untangle` decomposes a large or tangled Git commit—or a multi-commit range (`A..B`, `A...B`)—into an ordered DAG of coherent, atomic operations, optionally refined by an LLM and verified via intermediate builds, while guaranteeing byte-for-byte final tree equivalence (`HEAD^{tree} == tip^{tree}`).

For a non-technical overview and visual walkthrough, see [COGNOTIK.md](COGNOTIK.md) or launch [GitScope](https://gitscope.cognotik.com/).

## Architecture

- `crates/commit-untangle-core`: Pure deterministic engine (zero-context hunk algebra, mechanical detectors, TF-bounded Jaccard + Union-Find clustering, Tarjan SCC contraction, MDL scoring, review note schemas).
- `crates/commit-untangle-git`: Git execution substrate (diff extraction, worktree isolation, DAG commit materialization, Git notes, restricted-`PATH` MCS runner).
- `crates/commit-untangle-llm`: Multi-provider LLM client (Anthropic, Gemini, OpenAI, OpenRouter, Ollama) with JSONL cassette record/replay.
- `crates/commit-untangle-cli`: CLI binaries (`git-untangle`, `git-chat`, `git-mcs`, `git-review`, `git-scope`, `git-mcp`) and embedded GitScope HTTP server.
- `pgit/`: Central bare-repository cache and acquisition-interposition wrapper (`pgit`) for fast, hardlink-backed clones and recursive/branch-local submodule materialization (see [pgit/README.md](pgit/README.md)).
- `gitscope/`: Local-first React/TypeScript/Vite visual Git PWA & embedded server UI.

## Installation

### Prebuilt Release (Linux, macOS, Windows / Git Bash)

```bash
curl -fsSL https://raw.githubusercontent.com/SimiaCryptus/git-untangle/main/install.sh | sh
```

The installer detects your OS and CPU architecture, downloads the latest GitHub release, verifies its SHA-256 checksum, and installs the binaries into `~/.local/bin` (override with `GIT_UNTANGLE_INSTALL_DIR` or pin a release with `GIT_UNTANGLE_VERSION=v0.1.0`).

It is also safe to source directly in `bash` or `zsh` so `~/.local/bin` is added to your current shell's `PATH` immediately:

```bash
source <(curl -fsSL https://raw.githubusercontent.com/SimiaCryptus/git-untangle/main/install.sh)
```

### From Source (Local Installer / Cargo)

```bash
# Ensure submodules (gitscope, git-fs-watcher) are initialized
git submodule update --init --recursive

# Optional: build the embedded GitScope server UI bundle before installing (see https://github.com/SimiaCryptus/gitscope)
(cd gitscope && npm ci && npm run build:server)

# Build and install all binaries (including git-fs-watcher and git-watch on Linux) into ~/.local/bin
./install.sh --local

# Or install the core Rust CLI crates directly via Cargo
cargo install --path crates/commit-untangle-cli
```

This installs `git-untangle`, `git-chat`, `git-mcs`, `git-review`, `git-scope`, and `pgit` onto `PATH` (plus `git-fs-watcher` and `git-watch` on Linux via `./install.sh`). Because Git automatically discovers `git-*` executables on `PATH`, you can invoke them immediately as Git subcommands:

```bash
git untangle HEAD --no-llm
git mcs HEAD --model anthropic::claude-sonnet-4-5
git review start security-audit
git scope
git chat untangle main...feature --no-llm
git chat status   # ordinary Git commands forward transparently to `git`
```

### Shell Completions & Manpages

```bash
# Bash
git-untangle --generate-completions bash > ~/.local/share/bash-completion/completions/git-untangle

# Zsh
git-untangle --generate-completions zsh > ~/.zfunc/_git-untangle

# Fish
git-untangle --generate-completions fish > ~/.config/fish/completions/git-untangle.fish

# Manpages
git-untangle --generate-manpage > /usr/local/share/man/man1/git-untangle.1
git-chat --generate-manpage > /usr/local/share/man/man1/git-chat.1
git-mcs --generate-manpage > /usr/local/share/man/man1/git-mcs.1
git-review --generate-manpage > /usr/local/share/man/man1/git-review.1
git-scope --generate-manpage > /usr/local/share/man/man1/git-scope.1
```

## Quick Start

```bash
# Pure deterministic decomposition (no network / no API keys)
git untangle HEAD --no-llm

# Decompose a diverged branch range restricted to src/
git untangle main...HEAD --no-llm -- src/

# Explode each commit in a range individually in chronological order (without squashing)
# and install `git replace` references (`refs/replace/<oid>`) for each commit
git untangle main..HEAD --per-commit --replace --no-llm

# Install `git replace` references (`refs/replace/<oid>`) for an untangled commit
git untangle HEAD --no-llm --replace

# Verify every intermediate operation builds and auto-repair dependency order
git untangle HEAD --no-llm --verify "cargo check --quiet"

# Refine clusters, dependencies, and write commit messages with an LLM
export ANTHROPIC_API_KEY="sk-ant-..."
git untangle HEAD --model anthropic::claude-sonnet-4-5 --verify "cargo check --quiet"

# General interactive Git chat backed by an MCP Git-command dispatch server (`git_run`)
git chat --model anthropic::claude-sonnet-4-5

# Interactive chat about revision history backed by an MCP tool server (including Git notes)
git chat --model anthropic::claude-sonnet-4-5 log
git chat --model anthropic::claude-sonnet-4-5 --prompt "When was auth added?" log

# Interactive chat about a diff backed by a scoped MCP diff tool server (with volume-limited overview & Git notes)
git chat --model anthropic::claude-sonnet-4-5 diff main..HEAD -- src/
git chat --model anthropic::claude-sonnet-4-5 diff --cached

# Interactive MCP-driven merge conflict resolution
git chat --model anthropic::claude-sonnet-4-5 mergetool

# Autogenerate a commit message from staged changes and commit
git chat --model anthropic::claude-sonnet-4-5 commit
git chat --model anthropic::claude-sonnet-4-5 commit --dry-run

# Interactive chat about any other Git command (direct output captured up to 20 KiB by default)
git chat --model anthropic::claude-sonnet-4-5 status

# Configure default chat byte limit in Git config (or GIT_CHAT_MAX_BYTES)
git config untangle.model anthropic::claude-haiku-5-5
git config untangle.chatMaxBytes 20480

# Record and replay LLM responses deterministically for CI / offline testing
git untangle HEAD --model gemini::gemini-2.5-pro --record-llm cassette.jsonl
git untangle HEAD --replay-llm cassette.jsonl

# Derive, verify, inspect, and replay Minimum Change Scripts (stored in refs/notes/mcs)
git mcs HEAD --model anthropic::claude-sonnet-4-5 --allow-tool ast-grep
git mcs -n 5 --model anthropic::claude-sonnet-4-5          # last 5 commits
git mcs -n inf --model anthropic::claude-sonnet-4-5        # entire history (confirms if > 10 commits)
git mcs --all --model anthropic::claude-sonnet-4-5         # all commits across all branches
git mcs --verify -n 5                                      # list and validate MCS notes across last 5 commits
git mcs --prune --all                                      # remove invalid or non-compressing MCS notes across all branches
git mcs --split -n 5                                       # explode commits into mcs:body + mcs:residual via git replace
git mcs show HEAD --stats
git mcs verify HEAD
git mcs apply HEAD --body-only   # replay only the scripted refactor onto another branch
git mcs list
git push origin refs/notes/mcs   # share MCS notes with collaborators

# Manage named code review sessions stored in refs/notes/review/<name>.json
git review start security-audit
git review add -p src/config.ts --span 1:1-3:3 -m "Verify default theme fallback."
git review show HEAD
git review list --all
git review edit <comment-id> -m "Updated comment body."
git review rm <comment-id>
git review verify
git review end

# Launch the embedded GitScope visual Git UI for the current repository
git scope
git scope --port 7878 --no-open

# Run the Playwright E2E demo of `git scope` (exercises `git untangle`, `git mcs`, `git mcs split`, `git review`, and `git chat review` on an isolated worktree and records `demo/demo.mp4` with TTS narration + subtitles alongside `demo/index.html` and screenshots, styled by the persistent `demo/demo.css`)
(cd gitscope && npm ci && npm run build:server)
cargo build --bins
npm --prefix e2e run demo:video

# Record the full 8-episode narrated demo video series into `demo/series/index.html` (see docs/demo-video-series-plan.md)
npm --prefix e2e run demo:series

# Record a single episode, or run all episodes fast without video/narration pacing
npm --prefix e2e run demo:ep -- demos/03-git-mcs.spec.ts
npm --prefix e2e run demo:series:fast

# Fast E2E run of the overview without video/narration pacing (still captures screenshots + demo/index.html)
npm --prefix e2e run test:e2e:fast

# Optional narration overrides:
#   ELEVENLABS_API_KEY + ELEVENLABS_VOICE_ID (+ optional ELEVENLABS_MODEL_ID, default eleven_multilingual_v2)
#     -> automatically prerenders all narrative lines via ElevenLabs and caches them in e2e/.tts-cache/
#   DEMO_TTS_PROVIDER=auto|elevenlabs|edge-tts|piper|openai|say|espeak-ng|espeak|ffmpeg-flite
#   DEMO_TTS_VOICE=<voice-name-or-id>
#   DEMO_TTS_MODEL=<model-id>
#   DEMO_TTS_CACHE=1|0  (override dir with DEMO_TTS_CACHE_DIR)
#   DEMO_THEME=<gitscope-theme-id>  (optional theme override; defaults to git config gitscope.theme)
#   DEMO_BURN_SUBTITLES=0|1  (default 0: soft subtitles embedded in MP4 + .srt/.vtt sidecars)
```

## Supported LLM Providers

Credentials are read strictly from environment variables (never `.git/config` or `config.toml`):

| Provider       | Model Specifier                         | Environment Variable                | Optional Base URL     |
| -------------- | --------------------------------------- | ----------------------------------- | --------------------- |
| Anthropic      | `anthropic::claude-sonnet-4-5`          | `ANTHROPIC_API_KEY`                 | `ANTHROPIC_BASE_URL`  |
| Google Gemini  | `gemini::gemini-2.5-pro`                | `GEMINI_API_KEY` / `GOOGLE_API_KEY` | `GEMINI_BASE_URL`     |
| OpenAI         | `openai::gpt-4.1`                       | `OPENAI_API_KEY`                    | `OPENAI_BASE_URL`     |
| OpenRouter     | `openrouter::anthropic/claude-sonnet-4` | `OPENROUTER_API_KEY`                | `OPENROUTER_BASE_URL` |
| Ollama (local) | `ollama::qwen2.5-coder:32b`             | _(none)_                            | `OLLAMA_HOST`         |

## Configuration Precedence

1. CLI flags (`--model`, `--verify`, `--similarity`, `--emit`, ...)
2. Repository `.git/config` (`git config untangle.verifyCommand "cargo check"`)
3. User global `~/.gitconfig` (`git config --global untangle.model gemini::gemini-2.5-pro`)
4. XDG tool config (`$XDG_CONFIG_HOME/git-untangle/config.toml`)
5. Built-in defaults

## Documentation

### Guides

- [How `git-untangle` and `git-mcs` Work](docs/how-it-works.md) — A developer-friendly walkthrough of the commit decomposition and Minimum Change Script algorithms, why they work, and when to use each.

### Command Reference

- [`git-untangle`](docs/commands/git-untangle.md) — Decompose a commit or range into an ordered DAG of atomic operations.
- [`git-chat`](docs/commands/git-chat.md) — Interactive MCP-powered Git wrapper (`log`, `diff`, `mergetool`, `commit`, and suite dispatch).
- [`git-mcs`](docs/commands/git-mcs.md) — Derive, verify, inspect, apply, and split Minimum Change Scripts (`refs/notes/mcs`).
- [`git-review`](docs/commands/git-review.md) — Manage named code review sessions and span-anchored comments (`refs/notes/review/*.json`).
- [`git-scope` / GitScope](https://github.com/SimiaCryptus/gitscope) — Local-first visual Git workspace (D3 commit DAG, Monaco diff/editor, branch comparison, and review sessions) embedded into `git-scope` via `gitscope/dist-server` or runnable standalone as a browser PWA.
- [`git-fs-watcher` / `git-watch`](https://github.com/acharneski/git-fs-watcher) — Linux inotify-backed hardlink mirror daemon and `git watch` convenience wrapper (bundled on Linux releases and `--local` builds).

### Specifications & Standards

- [Model & Algorithm Specification](docs/model.md) — Non-code, non-UX domain model, formal invariants, decomposition pipeline, and MCS MDL formulation.
- [Data, Schema & Configuration Formats](docs/format.md) — `*_graph.json` schema, `refs/notes/mcs`, `refs/notes/review/*.json`, MCP toolsets/config, LLM cassettes, and `config.toml`.
- [Command Documentation Standard & Quality Rubric](docs/COMMAND_DOC_STANDARD.md) — Standard format, required sections, and 24-point quality rubric for command docs.
- [Full Algorithm Specification](algorithm.md) — Extended mathematical invariants, zero-context hunk algebra, clustering, SCC contraction, repair cascade, and DAG emission.
- [Software Design & Architecture](design.md) — 4-crate workspace layout, proposal algebra, and implementation milestones.
- [Minimum Change Script (`git mcs`) Plan](MCS-plan.md) — Iterative MDL script derivation, restricted-`PATH` sandbox, heredoc residuals, and Git notes storage.
- [Code Review Sessions](code-review.md) — Git notes schema and UI/CLI behavior for `refs/notes/review/<name>.json`.

## License

Dual-licensed under **MIT OR Apache-2.0** (see `Cargo.toml`). The embedded `gitscope/` workspace is licensed under the [MIT License](gitscope/LICENSE).
