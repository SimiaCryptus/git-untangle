# git-scope Playwright E2E Demo Report

- **Generated:** 2026-11-29T22:24:13.544Z
- **Tests:** 1/1 passed
- **Screenshots:** 9

## 1. git scope end-to-end demo: untangle, mcs, mcs split, and review on an isolated worktree

**Status:** PASS (10.0s)

- Prepared isolated linked git worktree on branch `demo/scope-case-study` based on `27c6583`.
- Added case-study commits: tangled multi-concern commit `f7afffa` and sed-compressible bulk rename `906b50e`.

### Initial git-scope History UI on the prepared worktree showing the tangled commit and sed-generated bulk-rename commit.

![Initial git-scope History UI on the prepared worktree showing the tangled commit and sed-generated bulk-rename commit.](screenshots/01-initial-history.png)

- Executed in GitScope terminal: `git untangle HEAD~1 --no-llm --emit branch,replace`

  ```text
  [git-untangle] Analyzing f7afffa1c4 (27c6583829..f7afffa1c4)
  [git-untangle] Stage 1: parsed 3 file(s) into 3 change item(s)
  [git-untangle] Stage 2-3: built DAG with 3 operation(s) and 0 dependency edge(s)
  [git-untangle] Created branch `untangle/f7afffa1c4` (3 item commit(s), 1 merge commit(s))
  [git-untangle] Installed replace ref `refs/replace/f7afffa1c49f2b8847a6558fa233a4fe4972dd75` -> 69d6ef71eb
  ```

### GitScope Terminal after running `git untangle HEAD~1 --no-llm --emit branch,replace` to decompose the tangled commit.

![GitScope Terminal after running `git untangle HEAD~1 --no-llm --emit branch,replace` to decompose the tangled commit.](screenshots/02-terminal-git-untangle.png)

- History UI refreshed after `git untangle`: visible commits grew from 85 to 89 via `refs/replace/` and the emitted untangle branch.
- Selected untangled atomic commit `Add demo_telemetry.rs` in History UI and verified its isolated diff in Monaco.

### History UI after `git untangle`, displaying the exploded atomic commits in the DAG and inspecting an atomic diff.

![History UI after `git untangle`, displaying the exploded atomic commits in the DAG and inspecting an atomic diff.](screenshots/03-history-after-untangle.png)

- Executed in GitScope terminal: `git mcs HEAD --model openai::demo-mcs`

  ```text
  [git-mcs] 906b50e4ea (f7afffa1c4..906b50e4ea): baseline=19260 -> body=162 + residual=345 = total=507 (2.6%) [verified]
  ```
- Executed in GitScope terminal: `git mcs show HEAD --stats`

  ```text
  commit:   906b50e4eaff255fa595d18c1040eec7d9266832
  base:     f7afffa1c49f2b8847a6558fa233a4fe4972dd75
  metric:   bytes
  baseline: 19260
  body:     162
  residual: 345
  total:    507
  ratio:    0.0263
  tools:    sed,mv
  model:    openai::demo-mcs
  ```
- Executed in GitScope terminal: `git mcs verify HEAD`

  ```text
  OK: MCS note for 906b50e4ea verified exact tree b9f4d48502
  ```

### GitScope Terminal after deriving, inspecting stats for, and verifying the Minimum Change Script (`git mcs`) on the sed-generated commit.

![GitScope Terminal after deriving, inspecting stats for, and verifying the Minimum Change Script (`git mcs`) on the sed-generated commit.](screenshots/04-terminal-git-mcs.png)

- Verified History UI displays `MCS 97.4%` compression badge on the commit row, Commit Inspector pill, and syntax-highlighted shell script in the Notes tab.

### History UI showing the `MCS 97.4%` badge and syntax-highlighted MCS script (sed body + residual) in the Commit Inspector Notes tab.

![History UI showing the `MCS 97.4%` badge and syntax-highlighted MCS script (sed body + residual) in the Commit Inspector Notes tab.](screenshots/05-history-mcs-badge-and-note.png)

- Executed in GitScope terminal: `git mcs split HEAD`

  ```text
  906b50e4ea  SPLIT    body=edad1d8ac4 -> residual=3e76e1cb6d  Bulk rename git-untangle to git-untangle-suite across docs
  ```

### GitScope Terminal after running `git mcs split HEAD` to separate the mechanical `sed` body from the hand-edited residual.

![GitScope Terminal after running `git mcs split HEAD` to separate the mechanical `sed` body from the hand-edited residual.](screenshots/06-terminal-git-mcs-split.png)

- Verified `git mcs split` produced `mcs:body` (mechanical sed rename) and `mcs:residual` (hand-edited README note) in the History UI.

### History UI after `git mcs split`, showing `mcs:residual` and `mcs:body` commits with the isolated hand-edited residual diff.

![History UI after `git mcs split`, showing `mcs:residual` and `mcs:body` commits with the isolated hand-edited residual diff.](screenshots/07-history-after-mcs-split.png)

- Executed in GitScope terminal: `git review start scope-demo`

  ```text
  Started review session 'scope-demo' (refs/notes/review/scope-demo.json) at 906b50e4eaff
  Active review session: scope-demo
  ```
- Executed in GitScope terminal: `git review add -p README.md --span 1:1-3:1 -m "Verified suite branding migration and clean MCS residual."`

  ```text
  Added comment e369360d-04d1-4028-8a09-9802ef4337ba in session 'scope-demo' on 906b50e4eaff README.md:L1:1–L3:1 (modified)
  ```
- Executed in GitScope terminal: `git review show HEAD`

  ```text
  commit 906b50e4eaff  Bulk rename git-untangle to git-untangle-suite across docs
  
  [e369360d-04d1-4028-8a09-9802ef4337ba] session=scope-demo  README.md:L1:1–L3:1 (modified)  by GitScope Demo
    | # `git-untangle-suite`
    | 
    > Verified suite branding migration and clean MCS residual.
  ```

### GitScope Terminal after starting review session `scope-demo` and attaching a span-anchored comment via `git review`.

![GitScope Terminal after starting review session `scope-demo` and attaching a span-anchored comment via `git review`.](screenshots/08-terminal-git-review.png)

- Activated `scope-demo` review session in History UI and verified the span-anchored review comment persisted at `refs/notes/review/scope-demo.json`.

### History UI with the active `scope-demo` review session showing the review comment created from the terminal via `git review`.

![History UI with the active `scope-demo` review session showing the review comment created from the terminal via `git review`.](screenshots/09-history-review-session.png)
