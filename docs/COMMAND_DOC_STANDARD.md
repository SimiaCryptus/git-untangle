# Command Documentation Standard & Quality Rubric

This document defines the **standard markdown format** and **quality rubric** for all per-command documentation in `git-untangle`. Every CLI binary (`git-untangle`, `git-chat`, `git-mcs`, `git-review`) must have a dedicated markdown file under `docs/commands/<command>.md` that conforms to this specification and links from the root [README](../README.md).

---

## 1. Standard Document Format

Every command document **must** use the following section structure in order. Optional sections may be omitted only if genuinely not applicable to the command (for example, `Subcommands` for a single-action command without subcommands, or `Git Storage & Refs` if the command writes no Git refs), and if omitted, should not leave empty placeholder headings.

### 1.1 Required Sections (In Order)

1. **Title & One-Line Summary (`# <command>`)**
   - H1 heading with the backticked binary name and Git subcommand alias, e.g., ``# `git-untangle` (`git untangle`)``.
   - A concise 1–3 sentence overview stating what the command does, its core guarantee or storage mechanism, and how it fits into the `git-untangle` suite.
2. **Synopsis (`## Synopsis`)**
   - Fenced `text` or `bash` code block showing every primary invocation pattern, including both `git <subcommand>` and `git-<subcommand>` forms, global/utility flags (`--help`, `--version`, `--generate-completions`, `--generate-manpage`), and subcommands if applicable.
3. **Description (`## Description`)**
   - Clear explanation of how the command works end-to-end: execution pipeline, modes (e.g., deterministic vs. LLM, interactive vs. one-shot), and key invariants or safety guarantees.
4. **Subcommands (`## Subcommands`)** _(required if the command has subcommands)_
   - A summary table of all subcommands (name, aliases, purpose) followed by a `### <subcommand>` subsection for each subcommand with its own usage synopsis, arguments, options table, and behavioral notes.
5. **Options & Arguments (`## Options & Arguments`)**
   - Structured Markdown tables grouping **Positional Arguments**, **Global / Common Options**, and **Command-Specific Options** (or organized by mode).
   - Every option table must include columns: `Flag` (short & long forms), `Argument` (value placeholder or `—`), `Default`, and `Description`.
   - Must document all flags exposed by the CLI parser, including `--generate-completions` and `--generate-manpage` where supported.
6. **Configuration & Environment (`## Configuration & Environment`)**
   - Configuration precedence order (e.g., CLI flags > `.git/config` > `~/.gitconfig` > `$XDG_CONFIG_HOME/git-untangle/config.toml` > defaults).
   - Table of supported Git config keys, TOML keys, and environment variables (including LLM provider keys where applicable).
7. **Outputs, Side Effects & Storage (`## Outputs, Side Effects & Storage`)**
   - Exact description of stdout/stderr output (including `--json` schemas or modes), files written, Git branches/notes/replace refs created or modified, and any sandboxing or working-tree preconditions.
8. **Exit Codes (`## Exit Codes`)**
   - Markdown table mapping every exit code to its symbolic constant (if applicable) and exact meaning.
9. **Examples (`## Examples`)**
   - Practical, copy-pasteable `bash` examples covering common workflows, deterministic/offline usage, LLM usage (if applicable), and automation/JSON usage.
10. **See Also (`## See Also`)**
    - Relative links back to [README](../README.md) (written as `[README](../../README.md)` from `docs/commands/`), sibling command docs, and relevant architecture/specification docs (`algorithm.md`, `design.md`, `MCS-plan.md`, `code-review.md`).

---

## 2. Formatting & Style Conventions

- **Code & Identifiers**: Wrap command names, flags, config keys, environment variables, ref paths (`refs/notes/...`), and file paths in backticks.
- **Tables**: Use GitHub-Flavored Markdown tables with aligned/readable columns. Never leave cells blank—use `—` for "not applicable" or "none".
- **Relative Links**: Use relative paths between repository markdown files (e.g., `[README](../../README.md)`, `[git-mcs](git-mcs.md)`) so links work both on GitHub and in local editors.
- **No Unverified Claims**: Every flag name, default value, config key, environment variable, exit code, and ref path must match the actual Rust implementation in `crates/`.

---

## 3. Quality Rubric

Use the rubric below to evaluate any command document before considering it complete. A document passes when it scores **24/24** (or **21/21** if `Subcommands` is not applicable) with zero critical accuracy defects.

| Criterion                              | Weight | Pass Criteria (Full Marks = 3)                                                                                    | Partial (1–2)                                          | Fail (0)                                         |
| -------------------------------------- | ------ | ----------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------ | ------------------------------------------------ |
| **1. Structural Conformance**          | 3      | Follows all required sections in exact order; uses standard table schemas.                                        | Minor ordering or table column deviation.              | Missing required sections or unstructured prose. |
| **2. Flag & Argument Completeness**    | 3      | 100% of CLI flags, aliases, positional args, and defaults match source code.                                      | 1–2 minor flags missing or default omitted.            | Major flags missing or inaccurate signatures.    |
| **3. Behavioral Accuracy**             | 3      | Execution pipeline, modes, invariants, and edge cases accurately reflect implementation.                          | Mostly accurate with minor ambiguity.                  | Contradicts implementation or invents behavior.  |
| **4. Configuration & Env Coverage**    | 3      | Precedence rules, all `git config` keys, TOML keys, and env vars documented.                                      | Missing some config keys or precedence details.        | Omits configuration or env vars entirely.        |
| **5. Storage, Outputs & Side Effects** | 3      | Clearly documents stdout/stderr, `--json`, files, Git refs (`refs/notes/*`, `refs/replace/*`), and preconditions. | Mentions outputs but omits ref paths or preconditions. | Side effects or storage format undocumented.     |
| **6. Exit Codes**                      | 3      | Every exit code returned by the binary is listed with its trigger condition.                                      | Lists `0` and non-zero generically without specifics.  | Exit codes omitted.                              |
| **7. Examples & Actionability**        | 3      | Realistic, copy-pasteable examples covering basic, advanced, and offline/JSON workflows.                          | Only trivial `--help`-level examples.                  | No examples or broken syntax.                    |
| **8. Cross-Linking & Readability**     | 3      | Linked from `README.md`, valid relative links in `See Also`, concise and scannable Markdown.                      | Broken link or missing `See Also` entry.               | Orphaned document not linked from `README.md`.   |

### Review Checklist

Before finalizing a command doc, verify:

- [ ] Every flag in `crates/commit-untangle-cli/src/` for that command is present in the Options tables.
- [ ] Default values, ranges/clamps, and environment variables match `config.rs` / `provider.rs` / command source.
- [ ] All relative markdown links resolve to existing files.
- [ ] The command is linked in the `## Documentation` section of `README.md`.
