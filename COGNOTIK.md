# Git Untangle

> **Make big, messy changes understandable—without changing what they do.**

Software teams record their work as a long series of changes. Sometimes a single change is enormous: a rename of hundreds of files, a formatting sweep, a new feature, a handful of bug fixes, and updated tests all mixed together. Nobody can review that with confidence.

**Git Untangle** is a suite of tools built on top of Git that takes tangled changes and turns them into clear, verifiable stories—paired with **GitScope**, a local-first visual Git workspace in your browser.

---

## The Big Idea

Think of a tangled ball of yarn. Pulling on it only makes it tighter; carefully separating the strands reveals how everything fits together. The yarn itself does not change, but now you can see every strand on its own.

Git Untangle does this for a software change. It inspects everything that was altered and sorts it into **small, single-purpose steps**:

- "Rename these files."
- "Replace the old product name with the new one everywhere."
- "Fix the extra whitespace."
- "Add the new feature."
- "Update the tests for the new feature."

It also works out **which steps must come before which**. A step that uses a new function comes after the step that creates it, while steps that do not depend on each other stay independent so reviewers can read them in any order.

### The Promise: Nothing Is Lost

The most important rule is that **the end result is identical to the original, byte for byte**. Applying all the small steps reproduces the exact files you started with. Git Untangle checks this automatically on every run; if the check ever fails, the tool refuses to present the result as valid.

Your original work is never overwritten. The untangled version is created alongside it as a separate, non-destructive view of history.

### Where AI Fits In

An AI language model can optionally assist with the parts that benefit from judgement—grouping related edits and writing clear summaries. The AI acts as an **advisor, not an authority**:

- Every suggestion is checked against firm structural rules before it is accepted.
- It cannot drop a change, invent a change, or create an impossible ordering.
- If it makes a mistake or is unavailable, the tool falls back cleanly to its built-in deterministic logic.

A **fully offline mode** requires no AI and no network access, making it suitable for private codebases, regulated environments, and reproducible workflows.

---

## What the Suite Does

Each tool in the suite answers a different question about a body of work:

| Tool | The question it answers |
| :--- | :--- |
| **Untangle** (`git untangle`) | "This change is huge. What is actually in it, and in what order should I read it?" |
| **Minimum Change Script** (`git mcs`) | "Could this entire change be described by a short recipe instead of thousands of lines?" |
| **Chat** (`git chat`) | "Can I ask questions about this history, diff, review session, or merge conflict?" |
| **Review** (`git review`) | "Can I leave comments on exact spans of code and store them right inside the repository?" |
| **GitScope** (`git scope`) | "Can I explore all of this visually in an interactive workspace?" |

### Untangle: Separating the Strands

Untangle automatically identifies common kinds of mechanical churn that tend to bury real decisions:

- **Moves and renames:** a file changed location without changing content.
- **Whitespace-only edits:** indentation or line breaks changed without altering meaning.
- **Reordering:** lines were permuted, such as sorting an import block.
- **Bulk replacement:** the same identifier was swapped for another across many locations.
- **Generated files:** lock files and machine-generated output that reviewers rarely need to read line by line.

Mechanical steps are isolated so reviewers can glance over them and spend their attention on human-authored logic. When given a build or test command, Untangle can also verify every intermediate step in isolation and automatically repair ordering or merge interdependent steps so every stage builds cleanly.

### Minimum Change Script: The Shortest Honest Description

Some large changes are really a simple instruction applied many times—renaming a concept across ten thousand lines, for example. The **Minimum Change Script** tool derives a short, runnable recipe plus an automatically computed residual patch for any hand-written exceptions. Because the residual is computed mechanically, the combination is always exact. Only revisions that make the total description measurably shorter are kept, and the finished recipe is stored in Git notes so it travels with the repository without rewriting commit history.

### Chat & Review: Context That Stays With the Code

- **Chat** lets you ask plain-language questions about commit logs, diffs, merge conflicts, or review sessions, and can draft commit messages from staged work.
- **Review** opens named review sessions (such as `security-audit`) where comments attach to exact line-and-column spans and live inside Git notes—versioned, shareable, and visible inline in GitScope without any external SaaS database.

---

## The Visual Workspace: GitScope

While the CLI tools operate from the terminal, **GitScope** brings your repository into an interactive browser workspace:

- **Interactive Commit Graph:** Every change appears as a node in a branching DAG showing divergence, merges, branches, tags, and notes.
- **Side-by-Side Diff & Code Inspector:** Click any commit to inspect its message, changed files, attached notes, and side-by-side diffs powered by Monaco Editor.
- **Branch Comparison:** Pick two branches to see how far they have drifted, what each side introduces, and where they last agreed.
- **Working Files & Editor:** Browse modified and staged files, edit directly, inspect diffs against the last commit, and create commits.
- **Inline Code Review:** Highlight any span of code to attach or browse review comments grouped by session.
- **Dockable Layout & Themes:** Resize, rearrange, or float panels, and switch across 13 WCAG-verified OKLCH themes.

Untangle can also emit a **self-contained HTML viewer and Markdown report** showing the decomposition graph, mechanical classifications, and flagged anomalies for anyone who wants to review the breakdown without running the CLI.

---

## Conceptual Background

Good version-control hygiene asks for every commit to do one thing, carry a clear explanation, and be easy to bisect or revert. In practice, real development mixes refactoring, formatting, renames, and features into monolithic commits. Splitting those by hand is tedious and risky: a single slip can subtly alter program behavior.

Git Untangle separates the problem into two layers:

1. **Deterministic structural algebra** guarantees that splitting, reordering, and replaying hunks never produces merge conflicts or loses a single byte.
2. **Optional AI judgment** refines semantic grouping, dependency edges, and descriptions—always inside hard invariants enforced by the core engine.

> _Git is the execution substrate, the deterministic engine owns the invariants, and AI only proposes._

---

## Privacy & Local-First Operation

- **100% local by default:** GitScope runs real Git operations locally in your browser (via IndexedDB, local folder access, or the local `git scope` server). No repository files are uploaded to Cognotik servers.
- **Offline-capable PWA:** GitScope installs as a Progressive Web App and works offline once cached.
- **Strict opt-in AI:** AI features only run when you explicitly configure a model provider and API key in your local environment (or point to a local Ollama instance). Credentials are never stored in repository config files.

---

## Who Finds It Useful

- **Code reviewers and tech leads:** Turn a 5,000-line pull request into a small sequence of clear steps—skim mechanical churn and focus on design decisions.
- **Security auditors and compliance teams:** Separate harmless formatting from behavior-changing edits, review flagged anomalies, and keep audit comments permanently attached to Git history.
- **Open-source maintainers:** Understand large external contributions without asking contributors to manually rebase from scratch.
- **Teams running large migrations:** Capture repetitive refactors as replayable Minimum Change Scripts that can be verified and reapplied across branches.
- **Engineering managers, technical writers, and educators:** Read plain-language breakdowns of complex changes for release notes, architecture walkthroughs, or teaching clean commit craft.

---

## Launch & Explore

- **Launch GitScope Web App:** [gitscope.cognotik.com](https://gitscope.cognotik.com/)
- **Watch the 8-Episode Narrated Demo Series:** [Git Untangle Demo Gallery](https://tools.cognotik.com/tools/git-untangle/demo/series/)
- **Explore All Cognotik Tools:** [tools.cognotik.com](https://tools.cognotik.com/)
- **Source Code & Documentation:** [github.com/SimiaCryptus/git-untangle](https://github.com/SimiaCryptus/git-untangle)
  - [Model & Algorithm Specification](https://github.com/SimiaCryptus/git-untangle/blob/main/docs/model.md)
  - [Data, Schema & Configuration Formats](https://github.com/SimiaCryptus/git-untangle/blob/main/docs/format.md)
  - [How `git-untangle` and `git-mcs` Work](https://github.com/SimiaCryptus/git-untangle/blob/main/docs/how-it-works.md)
  - [GitScope Standalone Repository](https://github.com/SimiaCryptus/gitscope)
