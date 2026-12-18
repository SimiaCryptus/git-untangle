use std::ffi::OsString;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchAction {
    /// `pgit cache ...` management command
    CacheCmd(Vec<OsString>),
    /// `pgit doctor`
    Doctor(Vec<OsString>),
    /// Intercepted Git acquisition/materialization commands
    Clone {
        global_args: Vec<OsString>,
        effective_cwd: PathBuf,
        sub_args: Vec<OsString>,
    },
    Submodule {
        global_args: Vec<OsString>,
        effective_cwd: PathBuf,
        sub_args: Vec<OsString>,
    },
    Fetch {
        global_args: Vec<OsString>,
        effective_cwd: PathBuf,
        sub_args: Vec<OsString>,
    },
    Pull {
        global_args: Vec<OsString>,
        effective_cwd: PathBuf,
        sub_args: Vec<OsString>,
    },
    Checkout {
        global_args: Vec<OsString>,
        effective_cwd: PathBuf,
        sub_args: Vec<OsString>,
    },
    Switch {
        global_args: Vec<OsString>,
        effective_cwd: PathBuf,
        sub_args: Vec<OsString>,
    },
    /// Pass directly through to `git` untouched
    Passthrough,
}

/// Global git options that consume a separate following argument.
fn is_global_opt_with_value(arg: &str) -> bool {
    matches!(
        arg,
        "-C" | "-c"
            | "--git-dir"
            | "--work-tree"
            | "--namespace"
            | "--super-prefix"
            | "--config-env"
            | "--list-cmds"
    )
}

/// Global git options that do NOT consume a separate following argument.
fn is_global_flag(arg: &str) -> bool {
    if matches!(
        arg,
        "-v" | "--version"
            | "-h"
            | "--help"
            | "--html-path"
            | "--man-path"
            | "--info-path"
            | "-p"
            | "--paginate"
            | "-P"
            | "--no-pager"
            | "--no-replace-objects"
            | "--bare"
            | "--literal-pathspecs"
            | "--glob-pathspecs"
            | "--noglob-pathspecs"
            | "--icase-pathspecs"
            | "--no-optional-locks"
            | "--no-lazy-fetch"
    ) {
        return true;
    }
    arg.starts_with("--git-dir=")
        || arg.starts_with("--work-tree=")
        || arg.starts_with("--namespace=")
        || arg.starts_with("--super-prefix=")
        || arg.starts_with("--config-env=")
        || arg.starts_with("--list-cmds=")
        || arg.starts_with("--exec-path")
}

/// Classify `pgit <args...>` (excluding argv[0]) into an action.
pub fn classify(args: &[OsString], initial_cwd: PathBuf) -> DispatchAction {
    if args.is_empty() {
        return DispatchAction::Passthrough;
    }

    // Check pgit-native subcommands first (must be first positional token)
    if let Some(first) = args[0].to_str() {
        if first == "cache" {
            return DispatchAction::CacheCmd(args[1..].to_vec());
        }
        if first == "doctor" {
            return DispatchAction::Doctor(args[1..].to_vec());
        }
    }

    let mut global_args = Vec::new();
    let mut effective_cwd = initial_cwd;
    let mut i = 0;

    while i < args.len() {
        let Some(s) = args[i].to_str() else {
            return DispatchAction::Passthrough;
        };

        if !s.starts_with('-') {
            break;
        }

        if s == "--" {
            return DispatchAction::Passthrough;
        }

        if is_global_opt_with_value(s) {
            if i + 1 >= args.len() {
                return DispatchAction::Passthrough;
            }
            if s == "-C" {
                let next_path = PathBuf::from(&args[i + 1]);
                if next_path.is_absolute() {
                    effective_cwd = next_path;
                } else {
                    effective_cwd = effective_cwd.join(next_path);
                }
            }
            global_args.push(args[i].clone());
            global_args.push(args[i + 1].clone());
            i += 2;
            continue;
        }

        if is_global_flag(s) {
            // If `--help` or `--version` is asked globally, passthrough to git
            if matches!(s, "-h" | "--help" | "-v" | "--version") {
                return DispatchAction::Passthrough;
            }
            global_args.push(args[i].clone());
            i += 1;
            continue;
        }

        // Unknown global option -> passthrough safely
        return DispatchAction::Passthrough;
    }

    if i >= args.len() {
        return DispatchAction::Passthrough;
    }

    let Some(subcmd) = args[i].to_str() else {
        return DispatchAction::Passthrough;
    };
    let sub_args = args[i + 1..].to_vec();

    // If user asked for `--help` / `-h` on any git subcommand, let git show its manpage/help
    if sub_args.iter().any(|a| {
        a.to_str()
            .map(|s| s == "-h" || s == "--help")
            .unwrap_or(false)
    }) {
        return DispatchAction::Passthrough;
    }

    match subcmd {
        "clone" => DispatchAction::Clone {
            global_args,
            effective_cwd,
            sub_args,
        },
        "submodule" => DispatchAction::Submodule {
            global_args,
            effective_cwd,
            sub_args,
        },
        "fetch" => DispatchAction::Fetch {
            global_args,
            effective_cwd,
            sub_args,
        },
        "pull" => DispatchAction::Pull {
            global_args,
            effective_cwd,
            sub_args,
        },
        "checkout" => DispatchAction::Checkout {
            global_args,
            effective_cwd,
            sub_args,
        },
        "switch" => DispatchAction::Switch {
            global_args,
            effective_cwd,
            sub_args,
        },
        _ => DispatchAction::Passthrough,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn classifies_passthrough_commands() {
        assert_eq!(
            classify(&os(&["status", "-s"]), PathBuf::from("/tmp")),
            DispatchAction::Passthrough
        );
        assert_eq!(
            classify(&os(&["--version"]), PathBuf::from("/tmp")),
            DispatchAction::Passthrough
        );
        assert_eq!(
            classify(&os(&["clone", "--help"]), PathBuf::from("/tmp")),
            DispatchAction::Passthrough
        );
    }

    #[test]
    fn classifies_clone_with_global_c_flags() {
        let action = classify(
            &os(&[
                "-C",
                "sub",
                "-c",
                "core.autocrlf=false",
                "clone",
                "https://example.com/a/b.git",
            ]),
            PathBuf::from("/work"),
        );
        match action {
            DispatchAction::Clone {
                global_args,
                effective_cwd,
                sub_args,
            } => {
                assert_eq!(effective_cwd, PathBuf::from("/work/sub"));
                assert_eq!(global_args, os(&["-C", "sub", "-c", "core.autocrlf=false"]));
                assert_eq!(sub_args, os(&["https://example.com/a/b.git"]));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn classifies_pgit_native_commands() {
        assert_eq!(
            classify(&os(&["cache", "list"]), PathBuf::from("/tmp")),
            DispatchAction::CacheCmd(os(&["list"]))
        );
        assert_eq!(
            classify(&os(&["doctor"]), PathBuf::from("/tmp")),
            DispatchAction::Doctor(os(&[]))
        );
    }
}
