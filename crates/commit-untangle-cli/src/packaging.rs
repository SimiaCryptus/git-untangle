use clap::CommandFactory;

use crate::config::CliArgs;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellKind {
    Bash,
    Zsh,
    Fish,
    PowerShell,
}

impl ShellKind {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bash" => Ok(Self::Bash),
            "zsh" => Ok(Self::Zsh),
            "fish" => Ok(Self::Fish),
            "powershell" | "pwsh" => Ok(Self::PowerShell),
            other => Err(format!(
                "unsupported shell '{other}' (expected bash, zsh, fish, or powershell)"
            )),
        }
    }
}

/// Generates shell completion scripts directly from the `clap::Command` metadata.
pub fn render_completions(shell: ShellKind) -> String {
    let cmd = CliArgs::command();
    let flags: Vec<(Option<char>, Option<String>, String)> = cmd
        .get_arguments()
        .filter(|a| !a.is_positional() && !a.is_hide_set())
        .map(|a| {
            let short = a.get_short();
            let long = a.get_long().map(|l| format!("--{l}"));
            let help = a
                .get_help()
                .map(|h| h.to_string().replace(['\'', '"', '\n'], " "))
                .unwrap_or_default();
            (short, long, help)
        })
        .collect();

    match shell {
        ShellKind::Bash => {
            let mut words = Vec::new();
            for (s, l, _) in &flags {
                if let Some(c) = s {
                    words.push(format!("-{c}"));
                }
                if let Some(long) = l {
                    words.push(long.clone());
                }
            }
            format!(
                "# Bash completion for git-untangle\n\
                 _git_untangle() {{\n\
                 \tlocal cur=\"${{COMP_WORDS[COMP_CWORD]}}\"\n\
                 \tlocal opts=\"{}\"\n\
                 \tif [[ \"$cur\" == -* ]]; then\n\
                 \t\tCOMPREPLY=( $(compgen -W \"$opts\" -- \"$cur\") )\n\
                 \telse\n\
                 \t\tlocal refs=$(git rev-parse --symbolic --branches --tags 2>/dev/null)\n\
                 \t\tCOMPREPLY=( $(compgen -W \"HEAD $refs\" -- \"$cur\") )\n\
                 \tfi\n\
                 }}\n\
                 complete -F _git_untangle git-untangle\n",
                words.join(" ")
            )
        }
        ShellKind::Zsh => {
            let mut specs = Vec::new();
            for (s, l, help) in &flags {
                match (s, l) {
                    (Some(c), Some(long)) => {
                        specs.push(format!("    '(-{c} {long})'{{-{c},{long}}}'[{help}]'"));
                    }
                    (None, Some(long)) => {
                        specs.push(format!("    '{long}[{help}]'"));
                    }
                    (Some(c), None) => {
                        specs.push(format!("    '-{c}[{help}]'"));
                    }
                    (None, None) => {}
                }
            }
            format!(
                "#compdef git-untangle\n\
                 _git_untangle() {{\n\
                 \t_arguments -s \\\n\
                 {} \\\n\
                 \t\t'1:revision:_git_revisions' \\\n\
                 \t\t'*:file:_files'\n\
                 }}\n\
                 _git_untangle \"$@\"\n",
                specs.join(" \\\n")
            )
        }
        ShellKind::Fish => {
            let mut lines = vec!["# Fish completion for git-untangle".to_owned()];
            for (s, l, help) in &flags {
                let mut line = String::from("complete -c git-untangle");
                if let Some(c) = s {
                    line.push_str(&format!(" -s {c}"));
                }
                if let Some(long) = l {
                    line.push_str(&format!(" -l {}", long.trim_start_matches("--")));
                }
                line.push_str(&format!(" -d '{help}'"));
                lines.push(line);
            }
            lines.join("\n") + "\n"
        }
        ShellKind::PowerShell => {
            let mut items = Vec::new();
            for (_, l, help) in &flags {
                if let Some(long) = l {
                    items.push(format!(
                        "        [System.Management.Automation.CompletionResult]::new('{long}', '{long}', 'ParameterName', '{help}')"
                    ));
                }
            }
            format!(
                "# PowerShell completion for git-untangle\n\
                 Register-ArgumentCompleter -Native -CommandName 'git-untangle' -ScriptBlock {{\n\
                 \tparam($wordToComplete, $commandAst, $cursorPosition)\n\
                 \t@(\n{}\n\t) | Where-Object {{ $_.CompletionText -like \"$wordToComplete*\" }}\n\
                 }}\n",
                items.join("\n")
            )
        }
    }
}

/// Generates a troff/roff manpage (`git-untangle.1`) from `CliArgs`.
pub fn render_manpage_untangle() -> String {
    let cmd = CliArgs::command();
    let version = env!("CARGO_PKG_VERSION");
    let mut out = format!(
        ".TH GIT-UNTANGLE 1 \"2026-11-27\" \"git-untangle {version}\" \"Git Manual\"\n\
         .SH NAME\n\
         git-untangle \\- decompose a commit or commit range into an ordered DAG of atomic operations\n\
         .SH SYNOPSIS\n\
         .B git untangle\n\
         [\\fIOPTIONS\\fR] [\\fIREVISION_OR_RANGE\\fR] [\\fB--\\fR \\fIPATHSPECS\\fR...]\n\
         .SH DESCRIPTION\n\
         \\fBgit-untangle\\fR analyzes the net tree delta of a commit (or range \\fIA..B\\fR / \\fIA...B\\fR), \
         separates mechanical edits (moves, file mode changes, whitespace, line reorders, bulk replacements) \
         and generated files from semantic hunks, clusters related changes, infers syntactic and optional LLM \
         semantic dependencies, optionally verifies intermediate builds with automatic graph repair, and \
         materializes a Git commit DAG whose final tree matches the original target byte-for-byte.\n\
         .SH OPTIONS\n"
    );

    for arg in cmd.get_arguments() {
        if arg.is_positional() || arg.is_hide_set() {
            continue;
        }
        let mut names = Vec::new();
        if let Some(s) = arg.get_short() {
            names.push(format!("\\fB\\-{s}\\fR"));
        }
        if let Some(l) = arg.get_long() {
            let escaped = l.replace('-', "\\-");
            names.push(format!("\\fB\\-\\-{escaped}\\fR"));
        }
        if names.is_empty() {
            continue;
        }
        let help = arg
            .get_help()
            .map(|h| h.to_string().replace('-', "\\-"))
            .unwrap_or_default();
        out.push_str(".TP\n");
        out.push_str(&names.join(", "));
        out.push('\n');
        out.push_str(&help);
        out.push('\n');
    }

    out.push_str(
        ".SH EXIT STATUS\n\
         .TP\n.B 0\nSuccess; byte-exact reconstruction verified.\n\
         .TP\n.B 2\nInvalid CLI usage, revision syntax, or configuration.\n\
         .TP\n.B 3\nRepository precondition failure.\n\
         .TP\n.B 4\nBuild verification retry budget exhausted (partial verification).\n\
         .TP\n.B 5\nInternal reconstruction invariant violation.\n\
         .SH CONFIGURATION\n\
         Settings resolve in order: CLI flags > repo .git/config (untangle.*) > global ~/.gitconfig > \
         $XDG_CONFIG_HOME/git-untangle/config.toml > defaults. API keys are read exclusively from environment variables.\n",
    );
    out
}

/// Generates a troff/roff manpage (`git-chat.1`).
pub fn render_manpage_chat() -> String {
    let version = env!("CARGO_PKG_VERSION");
    format!(
        ".TH GIT-CHAT 1 \"2026-11-27\" \"git-chat {version}\" \"Git Manual\"\n\
         .SH NAME\n\
         git-chat \\- interactive Git wrapper with semantic subcommands\n\
         .SH SYNOPSIS\n\
         .B git chat\n\
         [\\fICHAT_OPTIONS\\fR] \\fI<git-command | untangle>\\fR [\\fIARGS\\fR...]\n\
         .SH DESCRIPTION\n\
         \\fBgit-chat\\fR runs standard Git commands, echoes their direct output, and opens an interactive chat session \
         informed by that output (self-limited to 20480 bytes by default; configurable via \\fB\\-\\-max\\-bytes\\fR, \
         \\fBgit config untangle.chatMaxBytes\\fR, or \\fBGIT_CHAT_MAX_BYTES\\fR). \
         Bare \\fBgit chat\\fR opens a general interactive Git session connected to an MCP command-dispatch server (\\fBgit_run\\fR). \
         \\fBgit chat log\\fR opens an interactive session connected to an MCP revision-history tool server for navigating, \
         searching, diffing, blaming, inspecting commits, and reading Git notes. \
         \\fBgit chat diff\\fR pre-feeds a volume-limited diff overview and opens an interactive session connected to a \
         scoped MCP diff tool server (stats, patches, pickaxe search, before/after files, commits, and Git notes). \
         \\fBgit chat mergetool\\fR opens an interactive session connected to an MCP merge-conflict resolution server. \
         \\fBgit chat commit\\fR autogenerates a commit message from staged changes and creates the commit. \
         It also dispatches semantic subcommands such as \\fBgit chat untangle\\fR and exposes \
         \\fB\\-\\-mcp\\-git\\-server\\fR, \\fB\\-\\-mcp\\-log\\-server\\fR, \\fB\\-\\-mcp\\-diff\\-server\\fR, and \\fB\\-\\-mcp\\-mergetool\\-server\\fR.\n\
         .SH OPTIONS\n\
         .TP\n\\fB\\-m\\fR, \\fB\\-\\-model\\fR \\fIPROVIDER::ID\\fR\nLLM provider and model.\n\
         .TP\n\\fB\\-\\-max\\-bytes\\fR \\fIN\\fR\nMaximum bytes of captured Git output passed into chat context (default: 20480).\n\
         .TP\n\\fB\\-p\\fR, \\fB\\-\\-prompt\\fR \\fIQUESTION\\fR\nAsk an initial question about the command output.\n\
         .TP\n\\fB\\-\\-one\\-shot\\fR\nExit after answering \\fB\\-\\-prompt\\fR.\n\
         .TP\n\\fB\\-\\-no\\-chat\\fR\nRun the Git command directly without starting a chat session.\n\
         .SH SEE ALSO\n\
         \\fBgit-untangle\\fR(1), \\fBgit\\fR(1)\n"
    )
}

/// Generates shell completion scripts for `git-mcs`.
pub fn render_completions_mcs(shell: ShellKind) -> String {
    let subcommands = "derive show verify apply list split rm";
    let flags = "-C --repo --notes-ref --cost-report -n --max-count --all -y --yes --verify --prune --split --base --min-savings-bytes --min-compression-percent -m --model --no-llm --allow-tool --tools --no-default-tools --shell --metric --max-iterations --max-stalls --timeout --no-note -o --output -f --force --check-determinism --record-llm --replay-llm --json --body-only --residual-only --stats --allow-dirty --dry-run -q --quiet --generate-completions --generate-manpage";
    match shell {
        ShellKind::Bash => format!(
            "# Bash completion for git-mcs\n\
             _git_mcs() {{\n\
             \tlocal cur=\"${{COMP_WORDS[COMP_CWORD]}}\"\n\
             \tif [[ $COMP_CWORD -eq 1 ]]; then\n\
             \t\tCOMPREPLY=( $(compgen -W \"{subcommands} {flags}\" -- \"$cur\") )\n\
             \telif [[ \"$cur\" == -* ]]; then\n\
             \t\tCOMPREPLY=( $(compgen -W \"{flags}\" -- \"$cur\") )\n\
             \telse\n\
             \t\tlocal refs=$(git rev-parse --symbolic --branches --tags 2>/dev/null)\n\
             \t\tCOMPREPLY=( $(compgen -W \"HEAD $refs\" -- \"$cur\") )\n\
             \tfi\n\
             }}\n\
             complete -F _git_mcs git-mcs\n"
        ),
        ShellKind::Zsh => "#compdef git-mcs\n\
             _git_mcs() {\n\
             \tlocal -a subcmds\n\
             \tsubcmds=(\n\
             \t\t'derive:Derive and store a Minimum Change Script in Git notes'\n\
             \t\t'show:Display the stored MCS note for a revision'\n\
             \t\t'verify:Re-execute and verify a stored MCS note against its tip tree'\n\
             \t\t'apply:Execute a stored MCS script in the current working tree'\n\
             \t\t'list:List commits with stored MCS notes'\n\
             \t\t'rm:Remove the stored MCS note from a revision'\n\
             \t)\n\
             \t_describe 'command' subcmds\n\
             }\n\
             _git_mcs \"$@\"\n"
        .to_string(),
        ShellKind::Fish => "\
# Fish completion for git-mcs
complete -c git-mcs -n '__fish_use_subcommand' -a derive -d 'Derive and store a Minimum Change Script'
complete -c git-mcs -n '__fish_use_subcommand' -a show -d 'Display a stored MCS note'
complete -c git-mcs -n '__fish_use_subcommand' -a verify -d 'Verify a stored MCS note'
complete -c git-mcs -n '__fish_use_subcommand' -a apply -d 'Apply a stored MCS script to the working tree'
complete -c git-mcs -n '__fish_use_subcommand' -a list -d 'List commits with MCS notes'
complete -c git-mcs -n '__fish_use_subcommand' -a rm -d 'Remove an MCS note'
"
        .to_owned(),
        ShellKind::PowerShell => "# PowerShell completion for git-mcs\n\
             Register-ArgumentCompleter -Native -CommandName 'git-mcs' -ScriptBlock {\n\
             \tparam($wordToComplete, $commandAst, $cursorPosition)\n\
             \t@('derive','show','verify','apply','list','rm') | Where-Object { $_ -like \"$wordToComplete*\" } | ForEach-Object {\n\
             \t\t[System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)\n\
             \t}\n\
             }\n"
        .to_string(),
    }
}

/// Generates a troff/roff manpage (`git-mcs.1`).
pub fn render_manpage_mcs() -> String {
    let version = env!("CARGO_PKG_VERSION");
    format!(
        ".TH GIT-MCS 1 \"2026-11-28\" \"git-mcs {version}\" \"Git Manual\"\n\
         .SH NAME\n\
         git-mcs \\- derive, verify, and manage Minimum Change Scripts stored in Git notes\n\
         .SH SYNOPSIS\n\
         .B git mcs\n\
         [\\fBderive\\fR] [\\fIOPTIONS\\fR] [\\fIREVISION_OR_RANGE\\fR] [\\fB--\\fR \\fIPATHSPECS\\fR...]\n\
         .br\n\
         .B git mcs\n\
         \\fBshow\\fR|\\fBverify\\fR|\\fBapply\\fR|\\fBlist\\fR|\\fBrm\\fR [\\fIOPTIONS\\fR] [\\fIREV\\fR]\n\
         .SH DESCRIPTION\n\
         \\fBgit-mcs\\fR uses an iterative, verified agentic loop to derive a concise executable shell script \
         (plus an optional auto-appended \\fBgit apply --binary\\fR heredoc residual) that transforms \\fIbase\\fR \
         into \\fItip\\fR with exact tree equivalence, and stores it in Git notes (\\fBrefs/notes/mcs\\fR by default) \
         without mutating commit history.\n\
         .SH SUBCOMMANDS\n\
         .TP\n\\fBderive\\fR [\\fIREVISION_OR_RANGE\\fR] [\\fB-n\\fR \\fIN|inf\\fR] [\\fB--all\\fR] [\\fB--verify\\fR] [\\fB--prune\\fR]\nDerive, verify, and store an MCS note (default subcommand). Use \\fB-n N\\fR / \\fB-n inf\\fR / \\fB--all\\fR for batch history processing (confirms when > 10 commits unless \\fB--yes\\fR is passed). Rejects scripts that do not meet \\fB--min-savings-bytes\\fR (default 1024) or \\fB--min-compression-percent\\fR (default 10%). Pass \\fB--verify\\fR to list and validate existing MCS notes, or \\fB--prune\\fR to remove invalid or non-compressing MCS notes.\n\
         .TP\n\\fBshow\\fR [\\fIREV\\fR]\nPrint the stored MCS note (supports \\fB--body-only\\fR, \\fB--residual-only\\fR, \\fB--stats\\fR, \\fB--json\\fR).\n\
         .TP\n\\fBverify\\fR [\\fIREV\\fR] [\\fB-n\\fR \\fIN|inf\\fR] [\\fB--all\\fR] [\\fB--prune\\fR]\nRe-execute and verify stored MCS note(s) in a clean scratch worktree and assert exact tree equivalence (pass \\fB--prune\\fR to remove invalid or non-compressing notes).\n\
         .TP\n\\fBapply\\fR [\\fIREV\\fR]\nExecute the stored MCS script in the current working tree (use \\fB--body-only\\fR to replay only the scripted transformation).\n\
         .TP\n\\fBlist\\fR\nList commits that have stored MCS notes and their compression ratios.\n\
         .TP\n\\fBsplit\\fR [\\fIREV\\fR] [\\fB-n\\fR \\fIN|inf\\fR] [\\fB--all\\fR]\nExplode commits with stored MCS notes into separate \\fB[mcs:body]\\fR and \\fB[mcs:residual]\\fR commits linked non-destructively via \\fBgit replace\\fR (also available as \\fBgit mcs --split\\fR).\n\
         .TP\n\\fBrm\\fR [\\fIREV\\fR]\nRemove the MCS note from \\fIREV\\fR.\n\
         .SH CONFIGURATION\n\
         Settings resolve in order: CLI flags > repo .git/config (mcs.*) > global ~/.gitconfig > \
         $XDG_CONFIG_HOME/git-untangle/config.toml ([mcs]) > defaults.\n\
         .SH SEE ALSO\n\
         \\fBgit-untangle\\fR(1), \\fBgit-notes\\fR(1), \\fBgit\\fR(1)\n"
    )
}

/// Generates shell completion scripts for `git-review`.
pub fn render_completions_review(shell: ShellKind) -> String {
    let subcommands = "start use end status sessions drop add edit rm list show verify";
    let flags = "-C --repo -s --session -r --rev -p --path -l --span --lines --start-line --start-col --end-line --end-col --side -m --message --body --author --selected-text --no-selected-text --no-activate --all --include-parent --raw --json --generate-completions --generate-manpage";
    match shell {
        ShellKind::Bash => format!(
            "# Bash completion for git-review\n\
             _git_review() {{\n\
             \tlocal cur=\"${{COMP_WORDS[COMP_CWORD]}}\"\n\
             \tif [[ $COMP_CWORD -eq 1 ]]; then\n\
             \t\tCOMPREPLY=( $(compgen -W \"{subcommands} {flags}\" -- \"$cur\") )\n\
             \telif [[ \"$cur\" == -* ]]; then\n\
             \t\tCOMPREPLY=( $(compgen -W \"{flags}\" -- \"$cur\") )\n\
             \telse\n\
             \t\tlocal refs=$(git rev-parse --symbolic --branches --tags 2>/dev/null)\n\
             \t\tCOMPREPLY=( $(compgen -W \"HEAD $refs\" -- \"$cur\") )\n\
             \tfi\n\
             }}\n\
             complete -F _git_review git-review\n"
        ),
        ShellKind::Zsh => "\
#compdef git-review
_git_review() {
\tlocal -a subcmds
\tsubcmds=(
\t\t'start:Start or resume a named review session'
\t\t'use:Switch the active review session'
\t\t'end:End the active review session without deleting notes'
\t\t'status:Show the active review session and summary'
\t\t'sessions:List all discovered review sessions'
\t\t'drop:Delete a review session notes ref'
\t\t'add:Attach a review comment to a commit, file, and span'
\t\t'edit:Edit an existing review comment body'
\t\t'rm:Remove a review comment while preserving the session note'
\t\t'list:List review comments'
\t\t'show:Display review comments for a commit'
\t\t'verify:Validate review notes against the schema'
\t)
\t_describe 'command' subcmds
}
_git_review \"$@\"
"
        .to_owned(),
        ShellKind::Fish => "\
# Fish completion for git-review
complete -c git-review -n '__fish_use_subcommand' -a start -d 'Start or resume a named review session'
complete -c git-review -n '__fish_use_subcommand' -a use -d 'Switch the active review session'
complete -c git-review -n '__fish_use_subcommand' -a end -d 'End the active review session'
complete -c git-review -n '__fish_use_subcommand' -a status -d 'Show active review session and summary'
complete -c git-review -n '__fish_use_subcommand' -a sessions -d 'List all discovered review sessions'
complete -c git-review -n '__fish_use_subcommand' -a drop -d 'Delete a review session notes ref'
complete -c git-review -n '__fish_use_subcommand' -a add -d 'Attach a review comment'
complete -c git-review -n '__fish_use_subcommand' -a edit -d 'Edit an existing review comment'
complete -c git-review -n '__fish_use_subcommand' -a rm -d 'Remove a review comment'
complete -c git-review -n '__fish_use_subcommand' -a list -d 'List review comments'
complete -c git-review -n '__fish_use_subcommand' -a show -d 'Show review comments for a commit'
complete -c git-review -n '__fish_use_subcommand' -a verify -d 'Validate review notes against schema'
"
        .to_owned(),
        ShellKind::PowerShell => "\
# PowerShell completion for git-review
Register-ArgumentCompleter -Native -CommandName 'git-review' -ScriptBlock {
\tparam($wordToComplete, $commandAst, $cursorPosition)
\t@('start','use','end','status','sessions','drop','add','edit','rm','list','show','verify') | Where-Object { $_ -like \"$wordToComplete*\" } | ForEach-Object {
\t\t[System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)
\t}
}
"
        .to_owned(),
    }
}

/// Generates a troff/roff manpage (`git-review.1`).
pub fn render_manpage_review() -> String {
    let version = env!("CARGO_PKG_VERSION");
    format!(
        ".TH GIT-REVIEW 1 \"2026-11-28\" \"git-review {version}\" \"Git Manual\"\n\
         .SH NAME\n\
         git-review \\- manage named code review sessions and inline comments stored in Git notes\n\
         .SH SYNOPSIS\n\
         .B git review\n\
         \\fI<start|use|end|status|sessions|drop|add|edit|rm|list|show|verify>\\fR [\\fIOPTIONS\\fR]\n\
         .SH DESCRIPTION\n\
         \\fBgit-review\\fR creates, inspects, edits, and validates named code review sessions stored natively \
         as UTF-8 JSON Git notes under \\fBrefs/notes/review/<name>.json\\fR (schema version 1).\n\
         .SH SUBCOMMANDS\n\
         .TP\n\\fBstart\\fR \\fISESSION\\fR [\\fB--rev\\fR \\fIREV\\fR]\nInitialize \\fBrefs/notes/review/<name>.json\\fR on \\fIREV\\fR (default \\fBHEAD\\fR) and activate the session.\n\
         .TP\n\\fBuse\\fR \\fISESSION\\fR\nSwitch the active review session in repository-local git config.\n\
         .TP\n\\fBend\\fR\nClear the active review session without deleting any notes.\n\
         .TP\n\\fBstatus\\fR\nDisplay the active review session and all discovered sessions.\n\
         .TP\n\\fBsessions\\fR\nList all sessions under \\fBrefs/notes/review/*.json\\fR with ref paths and comment counts.\n\
         .TP\n\\fBdrop\\fR \\fISESSION\\fR\nDelete \\fBrefs/notes/review/<name>.json\\fR.\n\
         .TP\n\\fBadd\\fR \\fB-p\\fR \\fIPATH\\fR \\fB--span\\fR \\fISPAN\\fR \\fB-m\\fR \\fIBODY\\fR\nAttach a review comment to a commit, file path, and 1-based code span.\n\
         .TP\n\\fBedit\\fR \\fIID\\fR \\fB-m\\fR \\fIBODY\\fR\nUpdate an existing comment body and record \\fBupdatedAt\\fR.\n\
         .TP\n\\fBrm\\fR \\fIID\\fR\nRemove a comment while preserving the session note.\n\
         .TP\n\\fBlist\\fR [\\fB-s\\fR \\fISESSION\\fR] [\\fB-r\\fR \\fIREV\\fR] [\\fB-p\\fR \\fIPATH\\fR]\nList review comments.\n\
         .TP\n\\fBshow\\fR [\\fIREV\\fR] [\\fB--raw\\fR]\nShow review comments (or raw JSON note payload) attached to \\fIREV\\fR.\n\
         .TP\n\\fBverify\\fR [\\fB-s\\fR \\fISESSION\\fR]\nValidate review notes strictly against the schema.\n\
         .SH SEE ALSO\n\
         \\fBgit-untangle\\fR(1), \\fBgit-mcs\\fR(1), \\fBgit-notes\\fR(1), \\fBgit\\fR(1)\n"
    )
}

/// Generates a troff/roff manpage (`git-scope.1`).
pub fn render_manpage_scope() -> String {
    let version = env!("CARGO_PKG_VERSION");
    format!(
        ".TH GIT-SCOPE 1 \"2026-11-28\" \"git-scope {version}\" \"Git Manual\"\n\
         .SH NAME\n\
         git-scope \\- launch the embedded GitScope visual Git workspace for the current repository\n\
         .SH SYNOPSIS\n\
         .B git scope\n\
         [\\fB-C\\fR \\fIDIR\\fR] [\\fB--host\\fR \\fIHOST\\fR] [\\fB-p\\fR \\fIPORT\\fR] [\\fB--no-open\\fR] [\\fB--assets-dir\\fR \\fIDIR\\fR] [\\fB--limit\\fR \\fIN\\fR]\n\
         .SH DESCRIPTION\n\
         \\fBgit-scope\\fR starts a local HTTP server serving the embedded GitScope visual Git workspace \
         automatically bound to the current Git repository, backed by native Git operations for fast history, \
         diff, blame, branch comparison, path filtering, MCS metadata, and code review sessions. \
         Access is protected by a single-use random OTP in the startup URL that exchanges for an HttpOnly SameSite=Strict session cookie.\n\
         .SH OPTIONS\n\
         .TP\n\\fB-C\\fR, \\fB--repo\\fR \\fIDIR\\fR\nRepository directory (defaults to current working directory).\n\
         .TP\n\\fB--host\\fR \\fIHOST\\fR\nBind address for the local HTTP server (default: \\fB127.0.0.1\\fR).\n\
         .TP\n\\fB-p\\fR, \\fB--port\\fR \\fIPORT\\fR\nPort to listen on (0 for an OS-assigned ephemeral port).\n\
         .TP\n\\fB--no-open\\fR\nDo not automatically open the browser.\n\
         .TP\n\\fB--assets-dir\\fR \\fIDIR\\fR\nServe UI assets from a directory on disk instead of the embedded bundle.\n\
         .TP\n\\fB--limit\\fR \\fIN\\fR\nInitial commit limit for history snapshots (default: 500).\n\
         .TP\n\\fB--generate-manpage\\fR\nPrint this manpage and exit.\n\
         .SH SEE ALSO\n\
         \\fBgit-untangle\\fR(1), \\fBgit-review\\fR(1), \\fBgit-mcs\\fR(1), \\fBgit-chat\\fR(1), \\fBgit\\fR(1)\n"
    )
}
