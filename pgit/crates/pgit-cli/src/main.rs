mod cache_cmd;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use pgit_core::branch_sync::execute_checkout_or_switch;
use pgit_core::dispatch::{classify, DispatchAction};
use pgit_core::materialize::{execute_clone, execute_fetch, execute_pull};
use pgit_core::submodule::{
    execute_submodule_command, materialize_submodules, SubmoduleUpdateOpts,
};
use pgit_core::{GitRunner, PgitConfig};

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();

    let cfg = match PgitConfig::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("pgit: error: {e}");
            return ExitCode::from(1);
        }
    };

    let git = GitRunner::new(&cfg.git_bin, cfg.trace);

    if cfg.passthrough {
        return run_passthrough(&git, &args);
    }

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    match classify(&args, cwd.clone()) {
        DispatchAction::CacheCmd(sub_args) => {
            handle_result(cache_cmd::run_cache_cmd(&cfg, &git, &cwd, &sub_args))
        }
        DispatchAction::Doctor(sub_args) => {
            handle_result(cache_cmd::run_doctor(&cfg, &git, &cwd, &sub_args))
        }
        DispatchAction::Clone {
            effective_cwd,
            sub_args,
            ..
        } => {
            let res = execute_clone(&cfg, &git, &effective_cwd, &sub_args).and_then(
                |(dest_abs, parsed)| {
                    if parsed.recurse_submodules && !parsed.bare && !parsed.no_checkout {
                        let opts = SubmoduleUpdateOpts {
                            init: true,
                            recursive: true,
                            jobs: parsed.jobs.unwrap_or(1),
                            ..Default::default()
                        };
                        materialize_submodules(&cfg, &git, &dest_abs, &opts)?;
                    }
                    Ok(())
                },
            );
            handle_result(res)
        }
        DispatchAction::Submodule {
            effective_cwd,
            sub_args,
            ..
        } => match execute_submodule_command(&cfg, &git, &effective_cwd, &sub_args) {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => run_passthrough(&git, &args),
            Err(e) => {
                print_error(&e);
                ExitCode::from(1)
            }
        },
        DispatchAction::Fetch {
            effective_cwd,
            sub_args,
            ..
        } => match execute_fetch(&cfg, &git, &effective_cwd, &sub_args) {
            Ok(Some(recurse)) => {
                if recurse {
                    if let Ok(toplevel) = git.rev_parse_toplevel(&effective_cwd) {
                        let opts = SubmoduleUpdateOpts {
                            init: false,
                            recursive: true,
                            ..Default::default()
                        };
                        if let Err(e) = materialize_submodules(&cfg, &git, &toplevel, &opts) {
                            print_error(&e);
                            return ExitCode::from(1);
                        }
                    }
                }
                ExitCode::SUCCESS
            }
            Ok(None) => run_passthrough(&git, &args),
            Err(e) => {
                print_error(&e);
                ExitCode::from(1)
            }
        },
        DispatchAction::Pull {
            effective_cwd,
            sub_args,
            ..
        } => match execute_pull(&cfg, &git, &effective_cwd, &sub_args) {
            Ok(Some((toplevel, recurse))) => {
                if recurse {
                    let opts = SubmoduleUpdateOpts {
                        init: true,
                        recursive: true,
                        ..Default::default()
                    };
                    if let Err(e) = materialize_submodules(&cfg, &git, &toplevel, &opts) {
                        print_error(&e);
                        return ExitCode::from(1);
                    }
                }
                ExitCode::SUCCESS
            }
            Ok(None) => run_passthrough(&git, &args),
            Err(e) => {
                print_error(&e);
                ExitCode::from(1)
            }
        },
        DispatchAction::Checkout {
            effective_cwd,
            sub_args,
            ..
        } => match execute_checkout_or_switch(&cfg, &git, &effective_cwd, false, &sub_args) {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => run_passthrough(&git, &args),
            Err(e) => {
                print_error(&e);
                ExitCode::from(1)
            }
        },
        DispatchAction::Switch {
            effective_cwd,
            sub_args,
            ..
        } => match execute_checkout_or_switch(&cfg, &git, &effective_cwd, true, &sub_args) {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => run_passthrough(&git, &args),
            Err(e) => {
                print_error(&e);
                ExitCode::from(1)
            }
        },
        DispatchAction::Passthrough => run_passthrough(&git, &args),
    }
}

fn handle_result(res: pgit_core::Result<()>) -> ExitCode {
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            print_error(&e);
            ExitCode::from(1)
        }
    }
}

fn print_error(e: &pgit_core::PgitError) {
    let msg = e.to_string();
    if !msg.is_empty() {
        eprintln!("pgit: error: {msg}");
    }
}

fn run_passthrough(git: &GitRunner, args: &[OsString]) -> ExitCode {
    match git.exec_passthrough(args) {
        Ok(code) => ExitCode::from(code as u8),
        Err(e) => {
            eprintln!("pgit: failed to exec git: {e}");
            ExitCode::from(127)
        }
    }
}
