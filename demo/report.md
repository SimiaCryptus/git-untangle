# git-scope Playwright E2E Demo Report

- **Generated:** 2026-11-30T02:35:57.740Z
- **Tests:** 1/1 passed
- **Screenshots:** 11

## 1. git scope end-to-end demo: untangle, mcs, mcs split, and review on an isolated worktree

**Status:** PASS (10.5s)

- Prepared isolated linked git worktree on branch `demo/scope-case-study` based on `41348cd`.
- Added case-study commits: tangled multi-concern commit `8d89e3e` and sed-compressible bulk rename `7702771`.

### Initial git-scope History UI on the prepared worktree showing the tangled commit and sed-generated bulk-rename commit.

![Initial git-scope History UI on the prepared worktree showing the tangled commit and sed-generated bulk-rename commit.](screenshots/01-initial-history.png)

- Executed in GitScope terminal: `git untangle HEAD~1 --no-llm --emit branch,replace`

  ```text
  [git-untangle] Analyzing 8d89e3e193 (41348cd3b6..8d89e3e193)
  [git-untangle] Stage 1: parsed 3 file(s) into 3 change item(s)
  [git-untangle] Stage 2-3: built DAG with 3 operation(s) and 0 dependency edge(s)
  [git-untangle] Created branch `untangle/8d89e3e193` (3 item commit(s), 1 merge commit(s))
  [git-untangle] Installed replace ref `refs/replace/8d89e3e193ae8ce1c9f406c79a0afabbde9d99ba` -> 31b5fa604c
  ```

### GitScope Terminal after running `git untangle HEAD~1 --no-llm --emit branch,replace` to decompose the tangled commit.

![GitScope Terminal after running `git untangle HEAD~1 --no-llm --emit branch,replace` to decompose the tangled commit.](screenshots/02-terminal-git-untangle.png)

- History UI refreshed after `git untangle`: visible commits grew from 91 to 95 via `refs/replace/` and the emitted untangle branch.
- Selected untangled atomic commit `Add demo_telemetry.rs` in History UI and verified its isolated diff in Monaco.

### History UI after `git untangle`, displaying the exploded atomic commits in the DAG and inspecting an atomic diff.

![History UI after `git untangle`, displaying the exploded atomic commits in the DAG and inspecting an atomic diff.](screenshots/03-history-after-untangle.png)

- Executed in GitScope terminal: `git mcs HEAD --model openai::demo-mcs`

  ```text
  [git-mcs] 770277118a (8d89e3e193..770277118a): baseline=16277 -> body=162 + residual=133 = total=295 (1.8%) [verified]
  ```
- Executed in GitScope terminal: `git mcs show HEAD --stats`

  ```text
  commit:   770277118ad4755b964a6c069802d1e5b592a4aa
  base:     8d89e3e193ae8ce1c9f406c79a0afabbde9d99ba
  metric:   bytes
  baseline: 16277
  body:     162
  residual: 133
  total:    295
  ratio:    0.0181
  tools:    sed,mv
  model:    openai::demo-mcs
  ```
- Executed in GitScope terminal: `git mcs verify HEAD`

  ```text
  OK: MCS note for 770277118a verified exact tree 38838c40f8
  ```

### GitScope Terminal after deriving, inspecting stats for, and verifying the Minimum Change Script (`git mcs`) on the sed-generated commit.

![GitScope Terminal after deriving, inspecting stats for, and verifying the Minimum Change Script (`git mcs`) on the sed-generated commit.](screenshots/04-terminal-git-mcs.png)

- Verified History UI displays `MCS 98.2%` compression badge on the commit row, Commit Inspector pill, and syntax-highlighted shell script in the Notes tab.

### History UI showing the `MCS 98.2%` badge and syntax-highlighted MCS script (sed body + residual) in the Commit Inspector Notes tab.

![History UI showing the `MCS 98.2%` badge and syntax-highlighted MCS script (sed body + residual) in the Commit Inspector Notes tab.](screenshots/05-history-mcs-badge-and-note.png)

- Executed in GitScope terminal: `git mcs split HEAD`

  ```text
  770277118a  SPLIT    body=a521bc7e16 -> residual=1a2d439173  Bulk rename git-untangle to git-untangle-suite across docs
  ```

### GitScope Terminal after running `git mcs split HEAD` to separate the mechanical `sed` body from the hand-edited residual.

![GitScope Terminal after running `git mcs split HEAD` to separate the mechanical `sed` body from the hand-edited residual.](screenshots/06-terminal-git-mcs-split.png)

- Verified `git mcs split` produced `mcs:body` (mechanical sed rename) and `mcs:residual` (hand-edited README note) in the History UI.

### History UI after `git mcs split`, showing `mcs:residual` and `mcs:body` commits with the isolated hand-edited residual diff.

![History UI after `git mcs split`, showing `mcs:residual` and `mcs:body` commits with the isolated hand-edited residual diff.](screenshots/07-history-after-mcs-split.png)

- Executed in GitScope terminal: `git review start scope-demo`

  ```text
  Started review session 'scope-demo' (refs/notes/review/scope-demo.json) at 770277118ad4
  Active review session: scope-demo
  ```
- Executed in GitScope terminal: `git review add -p README.md --span 1:1-3:1 -m "Verified suite branding migration and clean MCS residual."`

  ```text
  Added comment 3eed4bb6-3e15-45f4-902e-68deebc5f53b in session 'scope-demo' on 770277118ad4 README.md:L1:1–L3:1 (modified)
  ```
- Executed in GitScope terminal: `git review show HEAD`

  ```text
  commit 770277118ad4  Bulk rename git-untangle to git-untangle-suite across docs
  
  [3eed4bb6-3e15-45f4-902e-68deebc5f53b] session=scope-demo  README.md:L1:1–L3:1 (modified)  by GitScope Demo
    | # `git-untangle-suite`
    | 
    > Verified suite branding migration and clean MCS residual.
  ```

### GitScope Terminal after starting review session `scope-demo` and attaching a span-anchored comment via `git review`.

![GitScope Terminal after starting review session `scope-demo` and attaching a span-anchored comment via `git review`.](screenshots/08-terminal-git-review.png)

- Activated `scope-demo` review session in History UI and verified the span-anchored review comment persisted at `refs/notes/review/scope-demo.json`.

### History UI with the active `scope-demo` review session showing the review comment created from the terminal via `git review`.

![History UI with the active `scope-demo` review session showing the review comment created from the terminal via `git review`.](screenshots/09-history-review-session.png)

- Launched `git chat review` in the Chat tab, ran MCP review tools (`review_start_session` and `review_add_comment`), and generated the `ai-code-review` session on `HEAD`.

### GitScope Chat in `git chat review` mode performing an MCP-backed code review and persisting inline comments into `refs/notes/review/ai-code-review.json`.

![GitScope Chat in `git chat review` mode performing an MCP-backed code review and persisting inline comments into `refs/notes/review/ai-code-review.json`.](screenshots/10-chat-code-review.png)

- Opened the dedicated Reviews tab, selected `ai-code-review`, browsed both AI-authored inline comments with live Monaco code previews, and verified the Recollect and embedded Chat quick link controls.

### Dedicated Reviews tab browsing the `ai-code-review` session created via Chat, showing inline comment cards, Monaco file preview, Recollect control, and the quick link to chat about the review.

![Dedicated Reviews tab browsing the `ai-code-review` session created via Chat, showing inline comment cards, Monaco file preview, Recollect control, and the quick link to chat about the review.](screenshots/11-reviews-tab-browse.png)
