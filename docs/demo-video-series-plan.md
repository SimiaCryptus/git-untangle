# Demo Video Series Plan

A blueprint for a series of short, focused, narrated Playwright demo videos covering every major capability of the `git-untangle` suite (`git untangle`, `git mcs`, `git review`, `git chat`, `git mcp`, and `git scope`).

Each video is designed to stand on its own as a **45–80 second** walkthrough that starts with a concrete developer pain point, demonstrates the workflow live in an isolated worktree, and lands on a clear visual payoff.

---

## 1. Series Goals & Production Standards

### Editorial Principles

- **One problem, one episode:** Each episode spotlights a single capability rather than trying to tour the whole suite. Viewers can watch Episode 3 (`git mcs`) without having seen Episode 2 (`git untangle`).
- **Show, don't lecture:** Every spoken sentence accompanies a live UI or terminal action (`narrator.speakDuring`), keeping visual motion and narration tightly synchronized.
- **Deterministic & reproducible:** Every episode runs on a freshly prepared isolated linked git worktree (`e2e/fixtures/`) with deterministic local mock LLM / cassette responses by default, so any episode can be re-recorded cleanly after UI changes or run fast in CI with `DEMO_VIDEO=0`.
- **Consistent narrator voice:** All episodes use the shared `DemoNarrator` pipeline (`e2e/narrator.ts`) with upfront prerendering and SHA-256 disk caching (`e2e/.tts-cache/`). When `ELEVENLABS_API_KEY` and `ELEVENLABS_VOICE_ID` are set, only edited lines are re-synthesized across runs.

### Technical Standards

| Setting       | Standard                                                                                             |
| ------------- | ---------------------------------------------------------------------------------------------------- |
| Resolution    | `1440×1000` (H.264 `yuv420p`, CRF 22, `+faststart`)                                                  |
| Audio         | `44.1 kHz` mono AAC (`128 kbps`), normalized via `amix=normalize=0`                                  |
| Subtitles     | Burned-in captions (`DEMO_BURN_SUBTITLES=1`) + embedded `mov_text` + `.srt` & `.vtt` sidecars        |
| Pacing        | 15–28 words per cue (~5–10s), `250ms` minimum gap, `450ms` breathing pad                             |
| Target length | `45–80s` per focused episode (`~120s` for the full-suite overview)                                   |
| Output layout | `demo/series/<slug>/{video.mp4,video.srt,video.vtt,report.md,screenshots/}` + `demo/series/index.md` |

---

## 2. Episode Map

| #   | Slug                  | Title                                                                    | Target Length | Primary Surface                              | Core Commands / Features                                                                        |
| --- | --------------------- | ------------------------------------------------------------------------ | ------------- | -------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| 0   | `suite-overview`      | **Suite Overview: Everything in 2 Minutes** _(existing `demo/demo.mp4`)_ | ~120s         | GitScope + Terminal + Chat + Reviews         | End-to-end tour across all tools                                                                |
| 1   | `gitscope-workspace`  | **Meet GitScope: Dockable Visual Git Inspection**                        | ~60s          | GitScope History, Diff, Blame, Working Files | `git scope`, dockable/floating panels, branch compare, file history focus, blame                |
| 2   | `git-untangle`        | **Untangling a Monster Commit**                                          | ~70s          | Terminal / Untangle Modal + History          | `git untangle`, `--no-llm`, `--verify`, `--emit branch,replace`, `refs/replace/` DAG            |
| 3   | `git-mcs`             | **Compressing Bulk Refactors with Minimum Change Scripts**               | ~75s          | Terminal / MCS Modal + History Notes         | `git mcs`, `show --stats`, `verify`, `split` (`mcs:body` / `mcs:residual`), `apply --body-only` |
| 4   | `git-review`          | **Git-Native Code Reviews Stored in Git Notes**                          | ~65s          | Terminal + Reviews Tab + History             | `git review start/add/show/verify`, `refs/notes/review/*.json`, inline previews, Recollect      |
| 5   | `ai-code-review`      | **AI Code Reviews & Full-Codebase Audits**                               | ~75s          | GitScope Chat + Reviews Tab                  | `git chat review`, `--full` snapshot mode, rubrics, MCP review tools, "Chat about this review"  |
| 6   | `git-chat-workflows`  | **Everyday AI Git Workflows: Log, Diff, Commit & Mergetool**             | ~75s          | GitScope Chat + Terminal                     | `git chat log`, `git chat diff`, `git chat commit`, `git chat mergetool`                        |
| 7   | `git-mcp`             | **Connecting Any AI Agent to Your Repo with `git mcp`**                  | ~55s          | Terminal (CLI)                               | `git mcp tools`, `git mcp config`, `git mcp serve --toolset ... --read-only`                    |
| 8   | `config-hooks-replay` | **Workspace Config, Hooks & Deterministic LLM Replay**                   | ~55s          | GitScope Config + Terminal                   | Config UI (`untangle.*`, MCS allowlist, Hooks), `--record-llm` / `--replay-llm`                 |

---

## 3. Episode Storyboards

### Episode 1 — Meet GitScope: Dockable Visual Git Inspection

- **Slug:** `gitscope-workspace` | **Target:** ~60s
- **Hook:** _"Git history is a graph, not a wall of terminal text—here is how GitScope turns any repository into a dockable inspection workspace."_
- **Fixture:** Isolated worktree with 2 branches (`main` and `feature/telemetry`), 6 commits across `src/` and `docs/`, and 1 unstaged working-tree edit.
- **Storyboard:**
  1. **Intro & Graph Overview (8s)** — Open `git scope` on History. Point out the Commit Graph, Commit Inspector, and Monaco diff editor.
  2. **Dockable Layouts & Floating Panels (12s)** — Switch layout preset (`Columns` → `Default`), pop out the Commit Inspector (`Float Commit inspector`), then dock it back.
  3. **Diff, File, Blame & History Focus (16s)** — Step through hunks (`Next change`), toggle `Diff` ↔ `File`, turn on Git Blame annotations, and click `Focus file history` to filter commits to a single file.
  4. **Compare Branches (12s)** — Switch History mode to `Compare branches`, select `main` vs `feature/telemetry`, and inspect the summary diff.
  5. **Working Files & Outro (12s)** — Open `Working files` from the floating nav to inspect the live unstaged edit, then close with a summary beat.

---

### Episode 2 — Untangling a Monster Commit

- **Slug:** `git-untangle` | **Target:** ~70s
- **Hook:** _"Ever inherit a 400-line commit that mixes a feature, a refactor, and docs? `git untangle` explodes it into verified atomic commits without losing a single byte."_
- **Fixture:** Isolated worktree with a single tangled commit mixing 3 independent concerns (`docs/scope-walkthrough.md`, `config/demo.toml`, `src/demo_telemetry.rs`) plus a 2-hunk interdependent edit that exercises dependency ordering.
- **Storyboard:**
  1. **The Problem (10s)** — Show the tangled commit in GitScope History with 3 unrelated files mixed in one diff.
  2. **Deterministic Untangle (12s)** — Open the `Untangle / Rebase` modal (or integrated Terminal) and run `git untangle HEAD --no-llm --emit branch,replace`.
  3. **Build Verification Callout (10s)** — Highlight the stage summary (parsed items, dependency DAG, tree-equivalence check, and `--verify` build gate support).
  4. **Inspecting the Exploded DAG (16s)** — Return to History: the single tangled commit is transparently expanded via `refs/replace/` into atomic commits. Click `Add demo_telemetry.rs` and show its isolated Monaco diff.
  5. **Branch vs Replace Refs & Outro (12s)** — Point out the emitted `untangle/<sha>` branch alongside `refs/replace/`, noting original history remains non-destructive and reversible.

---

### Episode 3 — Compressing Bulk Refactors with Minimum Change Scripts (`git mcs`)

- **Slug:** `git-mcs` | **Target:** ~75s
- **Hook:** _"Reviewing a 16-kilobyte bulk rename hides the one hand-written line that actually matters. Minimum Change Scripts separate the mechanical refactor from the human edit."_
- **Fixture:** Isolated worktree with a bulk `sed` rename across 8 documentation files plus 1 hand-written paragraph appended to `README.md`, and a second branch `release/v1` ready for `git mcs apply --body-only`.
- **Storyboard:**
  1. **The Problem (10s)** — Show the noisy 8-file diff in History where the 1 hand-written edit is buried.
  2. **Derive, Stats & Verify (15s)** — Run `git mcs HEAD`, `git mcs show HEAD --stats`, and `git mcs verify HEAD` in Terminal; highlight the ~98% compression ratio and exact tree verification.
  3. **MCS Badge & Script Inspector (14s)** — Switch to History: point out the `MCS 1.8%` badge on the commit row and open the Commit Inspector `Notes` tab to view the syntax-highlighted `sed` script body and tiny residual.
  4. **Split Body vs Residual (18s)** — Run `git mcs split HEAD`, return to History, and inspect `[mcs:body]` vs `[mcs:residual]`—jumping straight to the single hand-edited hunk in `README.md` with `Next change`.
  5. **Replay & Share + Outro (14s)** — Show `git mcs apply HEAD --body-only` concept / `refs/notes/mcs` pushability and close.

---

### Episode 4 — Git-Native Code Reviews Stored in Git Notes (`git review`)

- **Slug:** `git-review` | **Target:** ~65s
- **Hook:** _"Keep code reviews inside Git itself—portable, offline, span-anchored, and stored as JSON notes that travel with your commits."_
- **Fixture:** Isolated worktree with 2 clean commits ready for review.
- **Storyboard:**
  1. **Start & Annotate from CLI (14s)** — In Terminal, run `git review start api-audit`, attach two span-anchored comments (`git review add -p ... --span ... -m ...`), and run `git review show HEAD`.
  2. **Verify Span Integrity (8s)** — Run `git review verify` to prove every comment's line/column span resolves cleanly against the target commit.
  3. **Browse in GitScope Reviews Tab (16s)** — Open `Reviews`, select `api-audit`, browse grouped comments with live Monaco previews, and edit a comment inline.
  4. **Active Review Overlay in History (15s)** — Click `Activate`, switch to `History`, show the active `refs/notes/review/api-audit.json` banner and Commit Inspector `Notes` tab.
  5. **Recollect into Commit & Outro (12s)** — Return to `Reviews`, highlight `Recollect into commit` (converting review notes into a dedicated commit/summary), and wrap up.

---

### Episode 5 — AI Code Reviews & Full-Codebase Audits (`git chat review`)

- **Slug:** `ai-code-review` | **Target:** ~75s
- **Hook:** _"Run an AI reviewer that reads your diff—or your entire codebase—against your team's rubric and writes real span-anchored Git review notes."_
- **Fixture:** Isolated worktree with a configured `untangle.reviewRubric` and deterministic mock LLM server returning MCP tool calls (`review_get_rubric`, `review_start_session`, `review_add_comment`).
- **Storyboard:**
  1. **Configure & Launch Code Review Chat (14s)** — Open `Chat`, pick the `Code Review` card, enter session `ai-code-review`, target `HEAD`, and start the session.
  2. **MCP Tool Execution Live (16s)** — Watch the assistant invoke MCP review tools (`review_start_session`, `review_add_comment`) rendered as expandable tool cards in the Chat transcript.
  3. **Browse Findings in Reviews Tab (16s)** — Switch to `Reviews`, open `ai-code-review`, click through the inline comment cards, and inspect the highlighted code spans in Monaco.
  4. **Follow-Up Chat & Full-Codebase Mode (16s)** — Click `Chat about this review` to show seamless handoff back to Chat, and briefly demonstrate `git chat review --full` in Terminal for whole-repo snapshot audits.
  5. **Outro (10s)** — Recap how human and AI comments share the exact same `refs/notes/review/*.json` format.

---

### Episode 6 — Everyday AI Git Workflows: `log`, `diff`, `commit`, and `mergetool`

- **Slug:** `git-chat-workflows` | **Target:** ~75s
- **Hook:** _"Beyond code review, `git chat` gives you purpose-built MCP assistants for history archaeology, diff explanations, smart commits, and merge conflicts."_
- **Fixture:** Isolated worktree with (a) multi-commit history for `log`/`diff`, (b) a staged change for `commit --dry-run`, and (c) an intentional 2-branch merge conflict for `mergetool`, backed by deterministic mock LLM responses.
- **Storyboard:**
  1. **History Archaeology (`git chat log`) (16s)** — Ask _"When was telemetry added and why?"_; show MCP log tool calls returning exact commits and Git notes.
  2. **Scoped Diff Q&A (`git chat diff`) (15s)** — Run `git chat diff main..HEAD -- src/` to get a concise risk summary without flooding context.
  3. **Smart Commit Messages (`git chat commit`) (16s)** — Show staged changes and run `git chat commit --dry-run` using the commit MCP server (`commit_get_prompt`).
  4. **Guided Conflict Resolution (`git chat mergetool`) (18s)** — Trigger a real merge conflict, run `git chat mergetool`, and show the assistant inspecting both sides and writing a clean resolution.
  5. **Outro (10s)** — Summarize how every subcommand uses a narrow, purpose-built MCP toolset.

---

### Episode 7 — Connecting Any AI Agent to Your Repo with `git mcp`

- **Slug:** `git-mcp` | **Target:** ~55s
- **Hook:** _"Want Claude, Cursor, or your own agent to safely query your repo's history, diffs, and reviews? `git mcp` bundles every toolset into one stdio server."_
- **Fixture:** Isolated worktree with existing MCS and review notes.
- **Storyboard:**
  1. **Inspect Available Toolsets (12s)** — Run `git mcp tools` in Terminal to list bundled toolsets (`log`, `diff`, `review`, `commit`, `mergetool`, `git`).
  2. **Scoped & Read-Only Mode (16s)** — Run `git mcp tools --toolset log,diff,review --read-only` and highlight how mutating tools (`git_run`, `commit`, `review_add_comment`, `mergetool`) are automatically hidden and rejected.
  3. **Instant Client Config (14s)** — Run `git mcp config --toolset log,diff,review --read-only` to print a ready-to-paste `mcpServers` JSON snippet.
  4. **Outro (12s)** — Recap safe read-only agent integration vs full read-write automation.

---

### Episode 8 — Workspace Config, Hooks & Deterministic LLM Replay

- **Slug:** `config-hooks-replay` | **Target:** ~55s
- **Hook:** _"Configure models, tool allowlists, and Git hooks visually in GitScope—and record LLM cassettes for zero-flake CI."_
- **Fixture:** Isolated worktree with sample `.git/hooks/pre-commit`, local `untangle.*` config keys, and a recorded cassette file.
- **Storyboard:**
  1. **GitScope Config View (16s)** — Open `Config` from the nav, browse `untangle.*` settings (model, verify command, MCS allowed tools, review rubric), and save a local repo setting.
  2. **Git Hooks Manager (14s)** — Switch to the Hooks section inside Config, inspect the sample `pre-commit` hook, and show how GitScope surfaces active hooks cleanly.
  3. **Deterministic LLM Cassettes (15s)** — In Terminal, show `git untangle HEAD --replay-llm cassette.jsonl` reproducing an LLM-refined untangle with zero network calls.
  4. **Outro (10s)** — Highlight config precedence (CLI flags → repo `.git/config` → `~/.gitconfig`) and safe credential isolation (env vars only).

---

## 4. Technical Architecture for the Series

To keep all 8 episodes maintainable and fast to iterate on, refactor `e2e/` into a shared harness plus one small spec file per episode:

```text
e2e/
├── narrator.ts                 # Existing TTS + ElevenLabs prerender + SHA-256 cache + ffmpeg muxer
├── demoReport.ts               # Report generator (supports per-episode output dirs)
├── fixtures/
│   ├── worktreeBase.ts         # Shared bare-clone + linked worktree + git-scope server launcher
│   ├── mockLlm.ts              # Scenario-driven mock OpenAI/Anthropic server (mcs, review, log, diff, commit, mergetool)
│   └── scenarios.ts            # Named worktree builders (tangled, sedRefactor, mergeConflict, hooksAndConfig)
├── demos/
│   ├── 01-gitscope-workspace.spec.ts
│   ├── 02-git-untangle.spec.ts
│   ├── 03-git-mcs.spec.ts
│   ├── 04-git-review.spec.ts
│   ├── 05-ai-code-review.spec.ts
│   ├── 06-git-chat-workflows.spec.ts
│   ├── 07-git-mcp.spec.ts
│   └── 08-config-hooks-replay.spec.ts
├── buildSeriesIndex.ts         # Generates demo/series/index.md with embedded players & episode table
└── scope.spec.ts               # Existing full-suite overview (Episode 0)
```

### Shared Conventions Across Episodes

1. **Upfront `NARRATION` map:** Every spec defines `const NARRATION = { ... } as const;` and calls `await narrator.prerender(Object.values(NARRATION))` in `test.beforeAll`.
2. **Unified TTS cache:** All episodes share `e2e/.tts-cache/`, so common transitions or unchanged lines are never re-synthesized across runs.
3. **Selective execution via npm scripts:**
   ```json
   {
     "scripts": {
       "demo:video": "DEMO_VIDEO=1 playwright test --config ./playwright.config.ts scope.spec.ts",
       "demo:series": "DEMO_VIDEO=1 playwright test --config ./playwright.config.ts demos/ && node --experimental-strip-types buildSeriesIndex.ts",
       "demo:series:fast": "DEMO_VIDEO=0 playwright test --config ./playwright.config.ts demos/",
       "demo:ep": "DEMO_VIDEO=1 playwright test --config ./playwright.config.ts"
     }
   }
   ```
   Single-episode re-recording:
   ```bash
   ELEVENLABS_API_KEY=... ELEVENLABS_VOICE_ID=... npm --prefix e2e run demo:ep -- demos/03-git-mcs.spec.ts
   ```
4. **Optional visual polish enhancements (easy follow-ups in `narrator.ts`):**
   - **Title card / intro slate (1.5s):** Optional ffmpeg-generated dark title card with episode number + title before the browser footage begins.
   - **Chapter markers in MP4:** Embed ffmpeg `FFMETADATA1` chapter timestamps so players (VLC, QuickTime, YouTube) show clickable chapter scrubber segments automatically.
   - **Smooth cursor / click highlight:** Optional lightweight Playwright helper that highlights clicked buttons briefly during recording so viewers can track pointer movement without cluttering screenshots.

---

## 5. Rollout Plan

| Phase                               | Scope                                                                                                                                                                   | Deliverable                                                     |
| ----------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------- |
| **Phase 1 — Harness & Core Trio**   | Extract `e2e/fixtures/` from `worktreeDemo.ts`; implement Episodes 1 (`gitscope-workspace`), 2 (`git-untangle`), and 3 (`git-mcs`)                                      | 3 standalone narrated MP4s + shared fixture library             |
| **Phase 2 — Reviews & AI Chat**     | Extend `mockLlm.ts` for `log`, `diff`, `commit`, `mergetool`, and rubric tools; implement Episodes 4 (`git-review`), 5 (`ai-code-review`), and 6 (`git-chat-workflows`) | 3 standalone narrated MP4s covering all review & chat workflows |
| **Phase 3 — MCP, Config & Catalog** | Implement Episodes 7 (`git-mcp`) and 8 (`config-hooks-replay`); add `buildSeriesIndex.ts` + MP4 chapter metadata; wire `demo:series:fast` into CI                       | Complete 8-episode series + `demo/series/index.md` catalog      |
