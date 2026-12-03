# git-untangle

> **Make big, messy changes understandable, without changing what they do.**

Software teams record their work as a long series of changes. Sometimes a single change is enormous. It might contain a rename of hundreds of files, a formatting sweep, a new feature, a handful of bug fixes and some updated tests, all mixed together. Nobody can review that with confidence.

**git-untangle** is a small suite of tools that takes changes like this and makes them legible. It works on top of Git, the version-control system most software teams already use.

---

## The Big Idea

Think of a tangled ball of yarn. Pulling on it does not help. Careful work to separate the strands does. The result is the same yarn, but now you can see each strand.

git-untangle does this for a change. It looks at everything that was altered and sorts it into **small, single-purpose steps**. Examples of such steps are:

- "Rename these files."
- "Replace the old product name with the new one everywhere."
- "Fix the extra spaces."
- "Add the new feature."
- "Update the tests for the new feature."

It also works out **which steps must come before which**. A step that uses a new function has to come after the step that creates it. Steps that do not depend on each other stay independent, so a reader can look at them in any order.

### The promise: nothing is lost

The most important rule is that **the end result is identical to the original, byte for byte**. If you apply all the small steps, you get exactly the same files you started with. git-untangle checks this itself every time it runs. If the check ever fails, the tool treats that as a serious error and refuses to present its result as good.

Your original work is never overwritten. The untangled version is created alongside it as a new, separate line of history.

### Where AI fits in

An AI language model can optionally help with the parts that need judgement: grouping related edits and writing clear descriptions. The AI is used as an **advisor, not an authority**.

- Its suggestions are checked against firm rules before they are accepted.
- It cannot drop a change, invent a change, or create an impossible ordering.
- If it makes a mistake or is unavailable, the tool quietly falls back to its built-in logic.

There is also a **fully offline mode** with no AI and no network. It produces the same kinds of results. That matters for private code, secure environments, and anyone who wants fully repeatable output.

---

## What the Tools Do

The suite has several parts. Each one answers a different question about a body of work.

| Tool                      | The question it answers                                                                  |
| ------------------------- | ---------------------------------------------------------------------------------------- |
| **Untangle**              | "This change is huge. What is actually in it, and in what order should I read it?"       |
| **Minimum Change Script** | "Could this entire change be described by a short recipe instead of thousands of lines?" |
| **Chat**                  | "Can I just ask questions about this history, this diff, or this conflict?"              |
| **Review**                | "Can I leave comments on exact lines of code and keep them with the project?"            |
| **Scope**                 | "Can I see all of this visually instead of reading text?"                                |

### Untangle: separating the strands

Untangle recognizes several kinds of "mechanical" change automatically, because these are the ones that bury real work:

- **Moves and renames:** a file changed location, but its contents did not.
- **Whitespace-only edits:** spaces and line breaks changed, but the meaning did not.
- **Reordering:** lines were shuffled, such as a sorted list of imports.
- **Bulk replacement:** the same word was swapped for another in many places.
- **Generated files:** lock files and similar machine-made output that nobody should review by eye.

Mechanical steps are grouped together and put first, so a reviewer can glance over them and trust them. What remains is the human-authored work, grouped by what it touches and what it is about.

It can also **check that each step still works on its own**. If you give it a way to test the project, it replays the steps one at a time and confirms that every intermediate state still builds. If one step depends on another, it reorders the steps or merges them so that every stage is sound.

### Minimum Change Script: the shortest honest description

Some large changes are really a simple instruction applied many times. For example, "rename this concept everywhere" can touch ten thousand lines. The Minimum Change Script tool asks an AI to find the shortest recipe that reproduces the change, then **proves that it works**.

The recipe is a short script plus a small leftover patch. The patch holds whatever the script could not express, such as a handful of hand-made exceptions. Because the leftover is computed automatically, the combination is always exact. The tool then measures how much shorter the description became. The AI keeps proposing improvements, and only those that make the description measurably shorter are kept. Failed attempts are recorded so it does not repeat them.

The finished recipe is stored in Git's own notes. This changes nothing about your history. The recipe travels with the project and can be inspected or replayed later, for example to apply the same refactor to another branch.

### Chat: ask instead of read

The Chat tool lets you talk to an AI about your project's Git history. You can ask about the log ("When was authentication added?"), about a diff, about a merge conflict, or about a command's output. It can also draft a commit message from your staged changes. Any ordinary Git command still works exactly as normal.

### Review: comments that stay with the code

Review lets you open a named **review session**, such as "security-audit". In that session you attach comments to exact spans of code. The comments are saved inside the project's Git data, not in a separate website. They are shared, backed up and versioned together with the code, and they can be viewed by line in the visual workspace.

### Scope: seeing it all

Scope launches a visual workspace for your repository in a web browser. It runs locally, and your code does not leave your machine. See the next section.

---

## What You See: The Visual Workspace

Most of the suite works through short typed commands. The **Scope** workspace (GitScope) is the friendliest way to see the work. It is built for looking rather than typing.

- **A map of history.** Every change appears as a node in a branching graph. You can see where work diverged, where it came together, and which changes carry labels and tags.
- **A change inspector.** Click any node to see its description, the files it touched, and any attached notes. Two panes show the text before and after, side by side.
- **Branch comparison.** Pick two lines of work and see how far they have drifted apart, what each side has that the other lacks, and where they last agreed.
- **Working files.** A familiar file tree shows what is modified or ready to save. You can edit files, view differences from the last saved state, and record a new change.
- **Review comments in place.** Highlight any passage of code and leave a comment. Comments appear right next to the code and are grouped by session.
- **A flexible layout.** Panels can be resized, rearranged, floated or hidden, and the layout is remembered.

Untangle can also produce a **self-contained report and interactive viewer**. They show the original change next to its decomposition: which steps exist, how they depend on one another, which ones are mechanical, and which ones the tool flags as suspicious. They are designed to be opened and read by someone who did not run the tool.

---

## A Little Background

Version control records the history of how a body of work changed. Over time, good teams have developed norms about it. Each recorded change should do one thing, have a clear explanation, and be easy to undo. In practice those norms often slip. People work quickly, mix concerns, run an automatic formatter across everything, and save the result as one large lump.

The lump is a problem later. Reviewers skim or approve it because it is too big to read. Finding the change that caused a bug is hard, because the culprit is hidden inside a giant bundle. Copying one good idea to another branch means copying everything with it.

Cleaning up a tangled change by hand is skilled, tedious and error-prone. One slip can quietly alter what the software does. The idea behind this project is to automate the tedious, mechanical part with firm guarantees, and to use AI only for the judgement calls.

The project's guiding slogan is: _the version-control system does the heavy lifting, the program owns the rules that must never be broken, and the AI only suggests._

---

## Why It Is Interesting

- **It turns an AI's weakness into a strength.** AI models can be confidently wrong. Here, every suggestion is checked against exact rules that the tool enforces independently. The AI can make the result better, but it cannot make it incorrect.
- **Proof instead of trust.** The final result is compared with the original down to the last byte. That is a stronger promise than "it looks right."
- **Compression as a measure of understanding.** The Minimum Change Script idea borrows from information theory. If you can describe a change much more briefly than the change itself, you have understood it. The size of the description becomes an objective score for how well it is understood.
- **Reading order matters.** Dependencies between steps are tracked, so a reader meets the foundations before the things that rest on them.
- **It respects your data.** It has a no-AI mode, it never overwrites your work, and it keeps credentials out of project files. Everything stays in standard Git, so there is no new database or service to depend on.
- **History becomes a communication tool.** A clean sequence of small, explained steps tells a story. It is useful long after the change is made.

---

## Who Might Find It Useful

**Code reviewers and tech leads.** Review a 5,000-line change as ten clear steps. Skim the mechanical ones and spend your attention on the real decisions.

**Engineering managers and team leads.** Understand what a large piece of work actually contained. Encourage readable history without asking everyone to redo their habits.

**Auditors, security reviewers and compliance teams.** Separate the harmless, mechanical churn from the behavior-changing edits. The step-by-step flags highlight edits that look suspicious or unrelated. Review comments are stored with the code for a lasting record.

**Open-source maintainers.** Contributors sometimes submit one huge pull request. Untangling it lets maintainers evaluate the idea without asking for a rewrite.

**Teams doing large migrations.** If you are renaming an interface, upgrading a library or reformatting an entire codebase, the Minimum Change Script gives you a short, replayable recipe. You can run it on other branches and check it, instead of redoing the work by hand.

**Technical writers, release managers and product people.** Get a plain-language breakdown of what changed and why, without reading the code. This helps with release notes and change summaries.

**Educators and students.** See how real-world changes are structured. A clean series of steps is a good teaching example of how experienced engineers think.

**Anyone working with confidential code.** The offline mode gives you the full benefit without sending anything over a network.

---

## Getting Started

The tools are used from within an ordinary Git project. They install as extra Git commands, so they feel like part of Git itself. Installation steps, every option and worked examples live in the command documentation linked below.

## Go Deeper

- [Command documentation for untangle](docs/commands/git-untangle.md): how to run the decomposition and what each option does.
- [Command documentation for chat](docs/commands/git-chat.md): the interactive Git assistant.
- [Command documentation for the Minimum Change Script](docs/commands/git-mcs.md): deriving, checking and replaying short recipes.
- [Command documentation for review](docs/commands/git-review.md): review sessions and span-anchored comments.
- [GitScope, the visual workspace](https://github.com/SimiaCryptus/gitscope): the browser-based view of your repository.
- [The algorithm, in detail](algorithm.md): the exact rules and guarantees, written for specialists.
- [Software design](design.md): how the system is built.
- [Minimum Change Script plan](MCS-plan.md): the theory and design of the shortest-description approach.
- [Code review sessions](code-review.md): how review comments are stored and displayed.
- [Documentation standard](docs/COMMAND_DOC_STANDARD.md): the quality rubric for the command pages.
