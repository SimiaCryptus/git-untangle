use std::ffi::OsString;
use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{json, Value};

use crate::mcp_commit::CommitScope;
use crate::mcp_diff::DiffScope;
use crate::mcp_log::{run_mcp_stdio_server_for, McpBundle, McpToolset};
use crate::mcp_review::ReviewChatScope;
use crate::{EXIT_OK, EXIT_PRECONDITION, EXIT_USAGE_OR_CONFIG};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum McpToolsetKind {
    /// All MCP toolsets combined (log, diff, review, commit, mergetool, git_run)
    All,
    /// Revision-history navigation, search, blame, refs, notes (`git chat log`)
    Log,
    /// Scoped diff stat, patch, pickaxe search, before/after files (`git chat diff`)
    Diff,
    /// Code review sessions, comments, code-quoted listing, rubric, recollection (`git chat review`)
    Review,
    /// Pending commit inspection, commit prompt, and `commit` action (`git chat commit`)
    Commit,
    /// 3-way merge conflict inspection and resolution (`git chat mergetool`)
    Mergetool,
    /// General Git command dispatch (`git_run`)
    Git,
}

#[derive(Debug, Parser)]
#[command(
    name = "git-mcp",
    version,
    about = "Expose git-untangle's Git, diff, log, review, commit, and mergetool MCP tools to other sessions"
)]
pub struct McpCli {
    /// Run as if started in <REPO> instead of the current working directory
    #[arg(short = 'C', long = "repo", global = true)]
    pub repo: Option<PathBuf>,

    #[command(subcommand)]
    pub command: McpCommand,
}

#[derive(Debug, Subcommand)]
pub enum McpCommand {
    /// Start an MCP JSON-RPC 2.0 server over stdio
    Serve(McpServeArgs),
    /// List the MCP tools that would be exposed for the chosen toolset(s)
    Tools(McpToolsArgs),
    /// Print a ready-to-paste MCP client configuration snippet (`mcpServers` JSON)
    Config(McpConfigArgs),
}

#[derive(Debug, Args, Clone)]
pub struct McpServeArgs {
    /// Toolset(s) to expose (comma-separated or repeatable; default: all)
    #[arg(
        short = 't',
        long = "toolset",
        value_enum,
        value_delimiter = ',',
        default_values_t = [McpToolsetKind::All]
    )]
    pub toolsets: Vec<McpToolsetKind>,

    /// Disable all mutating MCP tools (git_run, commit, review writes, mergetool writes)
    #[arg(long = "read-only")]
    pub read_only: bool,

    /// Default review session name for review tools
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,

    /// Default commit revision for review tools
    #[arg(short = 'r', long = "rev")]
    pub rev: Option<String>,

    /// Optional extra arguments scoped to diff or commit toolsets (pass after `--`)
    #[arg(last = true, value_name = "ARGS")]
    pub extra_args: Vec<OsString>,
}

#[derive(Debug, Args, Clone)]
pub struct McpToolsArgs {
    /// Toolset(s) to inspect (comma-separated or repeatable; default: all)
    #[arg(
        short = 't',
        long = "toolset",
        value_enum,
        value_delimiter = ',',
        default_values_t = [McpToolsetKind::All]
    )]
    pub toolsets: Vec<McpToolsetKind>,

    /// Show only read-only tools
    #[arg(long = "read-only")]
    pub read_only: bool,

    /// Emit full MCP tool JSON schemas
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(Debug, Args, Clone)]
pub struct McpConfigArgs {
    /// Server key name in the generated `mcpServers` JSON [default: git-mcp]
    #[arg(long = "name", default_value = "git-mcp")]
    pub name: String,

    /// Toolset(s) to configure (comma-separated or repeatable; default: all)
    #[arg(
        short = 't',
        long = "toolset",
        value_enum,
        value_delimiter = ',',
        default_values_t = [McpToolsetKind::All]
    )]
    pub toolsets: Vec<McpToolsetKind>,

    /// Configure the server in --read-only mode
    #[arg(long = "read-only")]
    pub read_only: bool,
}

fn build_toolset_for_kind(
    kind: McpToolsetKind,
    repo_dir: &Path,
    session: Option<&str>,
    rev: Option<&str>,
    extra_args: &[OsString],
) -> Vec<McpToolset> {
    match kind {
        McpToolsetKind::All => vec![
            McpToolset::Log,
            McpToolset::Diff(DiffScope::from_diff_args(repo_dir, extra_args)),
            McpToolset::Review(ReviewChatScope {
                session: session.map(str::to_owned),
                rev: rev.map(str::to_owned),
            }),
            build_commit_toolset(extra_args),
            McpToolset::Mergetool,
            McpToolset::GitDispatch,
        ],
        McpToolsetKind::Log => vec![McpToolset::Log],
        McpToolsetKind::Diff => vec![McpToolset::Diff(DiffScope::from_diff_args(
            repo_dir, extra_args,
        ))],
        McpToolsetKind::Review => vec![McpToolset::Review(ReviewChatScope {
            session: session.map(str::to_owned),
            rev: rev.map(str::to_owned),
        })],
        McpToolsetKind::Commit => vec![build_commit_toolset(extra_args)],
        McpToolsetKind::Mergetool => vec![McpToolset::Mergetool],
        McpToolsetKind::Git => vec![McpToolset::GitDispatch],
    }
}

fn build_commit_toolset(extra_args: &[OsString]) -> McpToolset {
    let commit_args_strings: Vec<String> = extra_args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let all_flag = commit_args_strings
        .iter()
        .any(|a| a == "-a" || a == "--all");
    let dry_run = commit_args_strings.iter().any(|a| a == "--dry-run");
    let diff_scope = DiffScope {
        command_display: if all_flag {
            "git commit -a".to_owned()
        } else {
            "git commit".to_owned()
        },
        cached: !all_flag,
        merge_base: false,
        revs: if all_flag {
            vec!["HEAD".to_owned()]
        } else {
            Vec::new()
        },
        diff_flags: Vec::new(),
        pathspecs: Vec::new(),
        user_requested_summary_only: false,
    };
    McpToolset::Commit(CommitScope::new(
        diff_scope,
        "HEAD".to_owned(),
        commit_args_strings,
        dry_run,
        false,
    ))
}

pub fn build_mcp_bundle(
    repo_dir: &Path,
    kinds: &[McpToolsetKind],
    read_only: bool,
    session: Option<&str>,
    rev: Option<&str>,
    extra_args: &[OsString],
) -> McpToolset {
    let effective_kinds = if kinds.is_empty() {
        &[McpToolsetKind::All][..]
    } else {
        kinds
    };

    // Single non-All toolset without read-only filter can use the bundle too so server_name is
    // consistently `git-mcp` and read_only / deduplication behave uniformly.
    let mut toolsets = Vec::new();
    for kind in effective_kinds {
        toolsets.extend(build_toolset_for_kind(
            *kind, repo_dir, session, rev, extra_args,
        ));
    }

    McpToolset::Bundle(McpBundle {
        toolsets,
        read_only,
    })
}

fn kind_cli_name(k: McpToolsetKind) -> &'static str {
    match k {
        McpToolsetKind::All => "all",
        McpToolsetKind::Log => "log",
        McpToolsetKind::Diff => "diff",
        McpToolsetKind::Review => "review",
        McpToolsetKind::Commit => "commit",
        McpToolsetKind::Mergetool => "mergetool",
        McpToolsetKind::Git => "git",
    }
}

/// Entry point for the `git-mcp` binary (`git mcp serve | tools | config`).
pub fn entrypoint_mcp<I, T>(args: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let collected: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let cli = match McpCli::try_parse_from(collected) {
        Ok(c) => c,
        Err(e) => {
            let kind = e.kind();
            let _ = e.print();
            return match kind {
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                    EXIT_OK
                }
                _ => EXIT_USAGE_OR_CONFIG,
            };
        }
    };

    let repo_dir = match cli.repo {
        Some(ref p) => p.clone(),
        None => match std::env::current_dir() {
            Ok(d) => d,
            Err(e) => {
                eprintln!("error: failed to read current directory: {e}");
                return EXIT_PRECONDITION;
            }
        },
    };

    match cli.command {
        McpCommand::Serve(args) => {
            let toolset = build_mcp_bundle(
                &repo_dir,
                &args.toolsets,
                args.read_only,
                args.session.as_deref(),
                args.rev.as_deref(),
                &args.extra_args,
            );
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("error: failed to initialize runtime: {e}");
                    return EXIT_PRECONDITION;
                }
            };
            match rt.block_on(run_mcp_stdio_server_for(repo_dir, toolset)) {
                Ok(()) => EXIT_OK,
                Err(e) => {
                    eprintln!("error: {e}");
                    EXIT_PRECONDITION
                }
            }
        }
        McpCommand::Tools(args) => {
            let toolset =
                build_mcp_bundle(&repo_dir, &args.toolsets, args.read_only, None, None, &[]);
            let schemas = toolset.tool_schemas();
            if args.json {
                match serde_json::to_string_pretty(&schemas) {
                    Ok(s) => println!("{s}"),
                    Err(e) => {
                        eprintln!("error: failed to serialize tools: {e}");
                        return EXIT_PRECONDITION;
                    }
                }
            } else {
                for s in &schemas {
                    let name = s.get("name").and_then(Value::as_str).unwrap_or("");
                    let desc = s.get("description").and_then(Value::as_str).unwrap_or("");
                    println!("{name}\t{desc}");
                }
            }
            EXIT_OK
        }
        McpCommand::Config(args) => {
            let mut serve_args: Vec<String> = vec!["mcp".to_owned(), "serve".to_owned()];
            if let Some(ref r) = cli.repo {
                serve_args.push("--repo".to_owned());
                serve_args.push(r.display().to_string());
            }
            if !(args.toolsets.len() == 1 && args.toolsets[0] == McpToolsetKind::All) {
                let joined: Vec<&str> = args.toolsets.iter().map(|k| kind_cli_name(*k)).collect();
                serve_args.push("--toolset".to_owned());
                serve_args.push(joined.join(","));
            }
            if args.read_only {
                serve_args.push("--read-only".to_owned());
            }
            let snippet = json!({
                "mcpServers": {
                    args.name: {
                        "command": "git",
                        "args": serve_args
                    }
                }
            });
            match serde_json::to_string_pretty(&snippet) {
                Ok(s) => println!("{s}"),
                Err(e) => {
                    eprintln!("error: failed to serialize config: {e}");
                    return EXIT_PRECONDITION;
                }
            }
            EXIT_OK
        }
    }
}
