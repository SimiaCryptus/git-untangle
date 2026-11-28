use anyhow::{bail, Result};
use commit_untangle_core::mcs::{
    apply_proposal_body, lint_script, score_mdl, LessonEntry, LessonOutcome, McsActionMode,
    McsIterationRecord, McsMetadata, McsMetric, McsProposal, McsRunReport, McsScript, McsShell,
    DEFAULT_ALLOWED_TOOLS, MCS_FORMAT_VERSION,
};
use commit_untangle_git::mcs_runner::{McsWorktreeEvaluator, ToolSandbox};
use commit_untangle_git::GitCliBackend;
use commit_untangle_llm::prompts::{build_mcs_iteration_prompt, McsPromptContext};
use commit_untangle_llm::{generate_typed, SemanticModel};

#[derive(Clone, Debug)]
pub struct McsDeriveOptions {
    pub shell: McsShell,
    pub metric: McsMetric,
    pub max_iterations: usize,
    pub max_stalls: usize,
    pub min_improvement: usize,
    pub timeout_secs: u64,
    pub allow_tools: Vec<String>,
    pub use_default_tools: bool,
    pub model_name: Option<String>,
    pub notes_ref: Option<String>,
    pub check_determinism: bool,
    pub quiet: bool,
}

impl Default for McsDeriveOptions {
    fn default() -> Self {
        Self {
            shell: McsShell::Bash,
            metric: McsMetric::Bytes,
            max_iterations: 8,
            max_stalls: 3,
            min_improvement: 1,
            timeout_secs: 30,
            allow_tools: Vec::new(),
            use_default_tools: true,
            model_name: None,
            notes_ref: None,
            check_determinism: false,
            quiet: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct McsDeriveOutput {
    pub script: McsScript,
    pub report: McsRunReport,
    pub lessons: Vec<LessonEntry>,
}

/// Runs the iterative MCS derivation and verification loop between `base` and `tip`.
///
/// When `model` is `None` (`--no-llm`), produces a verified baseline MCS (empty body + exact
/// binary-safe residual heredoc). When `model` is `Some`, iteratively asks the LLM to `replace`
/// or `append` to the script body, accepting only candidates that pass linting, syntax checks,
/// sandboxed execution, exact residual round-trip verification, and strict MDL improvement.
pub async fn derive_mcs(
    backend: &GitCliBackend,
    base: &str,
    tip: &str,
    pathspecs: &[String],
    model: Option<&dyn SemanticModel>,
    opts: &McsDeriveOptions,
) -> Result<McsDeriveOutput> {
    let base_tree = backend.resolve_tree_oid(base)?;
    let tip_tree = backend.resolve_tree_oid(tip)?;

    let baseline_residual = backend.binary_diff_trees(&base_tree, &tip_tree, pathspecs)?;
    let baseline_score = score_mdl("", baseline_residual.as_slice(), opts.metric);

    let default_tools: &[&str] = if opts.use_default_tools {
        DEFAULT_ALLOWED_TOOLS
    } else {
        &[]
    };
    let sandbox = ToolSandbox::new(default_tools, &opts.allow_tools)?;
    let evaluator = McsWorktreeEvaluator::open(backend.root(), base)?;

    let mut best_body = String::new();
    let mut best_residual = baseline_residual;
    let mut best_score = baseline_score;
    let mut lessons: Vec<LessonEntry> = Vec::new();
    let mut iterations: Vec<McsIterationRecord> = Vec::new();
    let mut stalls: usize = 0;

    if let Some(llm) = model {
        for iter in 1..=opts.max_iterations {
            if best_residual.is_empty() || stalls >= opts.max_stalls {
                break;
            }

            let prompt_ctx = McsPromptContext {
                iteration: iter,
                max_iterations: opts.max_iterations,
                shell: opts.shell,
                metric: opts.metric,
                available_tools: sandbox.available_tools(),
                sed_flavor_hint: sandbox.sed_flavor().as_hint(),
                baseline_cost: baseline_score.total_cost,
                current_score: best_score,
                current_body: &best_body,
                residual_bytes: best_residual.as_slice(),
                residual_stat: None,
                pattern_hints: &[],
                lessons: &lessons,
            };
            let req = build_mcs_iteration_prompt(&prompt_ctx);

            let proposal: McsProposal = match generate_typed(llm, req).await {
                Ok(p) => p,
                Err(err) if err.is_fatal_config_or_auth() => {
                    return Err(err.into());
                }
                Err(err) => {
                    let msg = format!("LLM response error: {err}");
                    lessons.push(LessonEntry {
                        iteration: iter,
                        mode: McsActionMode::Replace,
                        hypothesis: "invalid LLM response".to_owned(),
                        outcome: LessonOutcome::RejectedLint {
                            reason: msg.clone(),
                        },
                    });
                    iterations.push(McsIterationRecord {
                        iteration: iter,
                        mode: McsActionMode::Replace,
                        hypothesis: "invalid LLM response".to_owned(),
                        accepted: false,
                        body_cost: None,
                        residual_cost: None,
                        total_cost: None,
                        detail: msg,
                    });
                    stalls += 1;
                    continue;
                }
            };

            if proposal.mode == McsActionMode::Done {
                iterations.push(McsIterationRecord {
                    iteration: iter,
                    mode: McsActionMode::Done,
                    hypothesis: proposal.hypothesis.clone(),
                    accepted: true,
                    body_cost: Some(best_score.body_cost),
                    residual_cost: Some(best_score.residual_cost),
                    total_cost: Some(best_score.total_cost),
                    detail: "model signalled done".to_owned(),
                });
                break;
            }

            let candidate_body = apply_proposal_body(&best_body, &proposal).unwrap_or_default();

            // 1. Static lint + shell syntax check
            if let Err(reason) = lint_script(&candidate_body, sandbox.available_tools())
                .and_then(|()| evaluator.syntax_check(opts.shell, &candidate_body, &sandbox))
            {
                lessons.push(LessonEntry {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis.clone(),
                    outcome: LessonOutcome::RejectedLint {
                        reason: reason.clone(),
                    },
                });
                iterations.push(McsIterationRecord {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis,
                    accepted: false,
                    body_cost: None,
                    residual_cost: None,
                    total_cost: None,
                    detail: format!("lint/syntax failed: {reason}"),
                });
                stalls += 1;
                continue;
            }

            // 2. Sandboxed execution & residual computation
            let eval = evaluator.evaluate_body(
                opts.shell,
                &candidate_body,
                &tip_tree,
                &sandbox,
                opts.timeout_secs,
            )?;

            if !eval.success {
                let stderr_tail = eval.stderr_tail.clone();
                lessons.push(LessonEntry {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis.clone(),
                    outcome: LessonOutcome::RejectedRuntime {
                        exit_code: eval.exit_code,
                        timed_out: eval.timed_out,
                        stderr_tail: stderr_tail.clone(),
                    },
                });
                iterations.push(McsIterationRecord {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis,
                    accepted: false,
                    body_cost: None,
                    residual_cost: None,
                    total_cost: None,
                    detail: format!(
                        "runtime failed (exit={:?}, timed_out={}): {}",
                        eval.exit_code,
                        eval.timed_out,
                        stderr_tail.lines().next().unwrap_or("")
                    ),
                });
                stalls += 1;
                continue;
            }

            if !eval.roundtrip_verified {
                let reason = eval
                    .verify_error
                    .unwrap_or_else(|| "round-trip verification failed".to_owned());
                lessons.push(LessonEntry {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis.clone(),
                    outcome: LessonOutcome::RejectedVerify {
                        reason: reason.clone(),
                    },
                });
                iterations.push(McsIterationRecord {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis,
                    accepted: false,
                    body_cost: None,
                    residual_cost: None,
                    total_cost: None,
                    detail: reason,
                });
                stalls += 1;
                continue;
            }

            // 3. MDL comparison
            let cand_score = score_mdl(&candidate_body, eval.residual.as_slice(), opts.metric);
            if cand_score.is_strictly_better_than(&best_score, opts.min_improvement) {
                let prev_total = best_score.total_cost;
                let delta = cand_score.total_cost as isize - prev_total as isize;
                best_body = candidate_body;
                best_residual = eval.residual;
                best_score = cand_score;
                stalls = 0;

                lessons.push(LessonEntry {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis.clone(),
                    outcome: LessonOutcome::Accepted {
                        prev_total,
                        new_total: cand_score.total_cost,
                        body_cost: cand_score.body_cost,
                        residual_cost: cand_score.residual_cost,
                        delta,
                    },
                });
                iterations.push(McsIterationRecord {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis,
                    accepted: true,
                    body_cost: Some(cand_score.body_cost),
                    residual_cost: Some(cand_score.residual_cost),
                    total_cost: Some(cand_score.total_cost),
                    detail: format!("accepted ({prev_total} -> {}, delta {delta})", cand_score.total_cost),
                });
            } else {
                let note = if eval.residual.as_slice() == best_residual.as_slice() {
                    "script had no effect on the residual".to_owned()
                } else if cand_score.residual_cost > best_score.residual_cost {
                    format!(
                        "residual grew from {} to {} (script over-matched or introduced unintended diffs)",
                        best_score.residual_cost, cand_score.residual_cost
                    )
                } else {
                    format!(
                        "body cost ({}) outweighed residual savings ({} -> {})",
                        cand_score.body_cost, best_score.residual_cost, cand_score.residual_cost
                    )
                };

                lessons.push(LessonEntry {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis.clone(),
                    outcome: LessonOutcome::RejectedNoImprovement {
                        best_total: best_score.total_cost,
                        candidate_total: cand_score.total_cost,
                        body_cost: cand_score.body_cost,
                        residual_cost: cand_score.residual_cost,
                        note: note.clone(),
                    },
                });
                iterations.push(McsIterationRecord {
                    iteration: iter,
                    mode: proposal.mode,
                    hypothesis: proposal.hypothesis,
                    accepted: false,
                    body_cost: Some(cand_score.body_cost),
                    residual_cost: Some(cand_score.residual_cost),
                    total_cost: Some(cand_score.total_cost),
                    detail: format!("rejected: {note}"),
                });
                stalls += 1;
            }
        }
    }

    if opts.check_determinism && !best_body.is_empty() {
        let first = evaluator.evaluate_body(
            opts.shell,
            &best_body,
            &tip_tree,
            &sandbox,
            opts.timeout_secs,
        )?;
        let second = evaluator.evaluate_body(
            opts.shell,
            &best_body,
            &tip_tree,
            &sandbox,
            opts.timeout_secs,
        )?;
        if first.mid_tree != second.mid_tree {
            bail!(
                "non-deterministic MCS body detected: run 1 produced {:?}, run 2 produced {:?}",
                first.mid_tree,
                second.mid_tree
            );
        }
    }

    let script = McsScript {
        metadata: McsMetadata {
            version: MCS_FORMAT_VERSION,
            shell: opts.shell,
            base: base.to_owned(),
            tip: tip.to_owned(),
            base_tree: base_tree.clone(),
            tip_tree: tip_tree.clone(),
            metric: opts.metric,
            baseline_cost: baseline_score.total_cost,
            body_cost: best_score.body_cost,
            residual_cost: best_score.residual_cost,
            total_cost: best_score.total_cost,
            tools: referenced_tools(&best_body, sandbox.available_tools()),
            model: opts.model_name.clone(),
        },
        body: best_body,
        residual: best_residual,
    };

    let rendered = script.render();
    let verified = evaluator.verify_full_script(
        rendered.as_slice(),
        opts.shell,
        &tip_tree,
        &sandbox,
        opts.timeout_secs,
    )?;
    if !verified {
        bail!("final clean-room verification of rendered MCS script failed to match tip tree {tip_tree}");
    }

    let report = McsRunReport {
        base: base.to_owned(),
        tip: tip.to_owned(),
        base_tree,
        tip_tree,
        notes_ref: opts.notes_ref.clone(),
        metric: opts.metric,
        baseline_cost: baseline_score.total_cost,
        final_body_cost: best_score.body_cost,
        final_residual_cost: best_score.residual_cost,
        final_total_cost: best_score.total_cost,
        compression_ratio: best_score.ratio_against(baseline_score.total_cost),
        verified,
        iterations,
    };

    Ok(McsDeriveOutput {
        script,
        report,
        lessons,
    })
}

fn referenced_tools(body: &str, available_tools: &[String]) -> Vec<String> {
    if body.trim().is_empty() {
        return Vec::new();
    }
    let tokens: std::collections::BTreeSet<&str> = body
        .split(|c: char| c.is_whitespace() || matches!(c, '|' | ';' | '&' | '(' | ')' | '\'' | '"'))
        .filter(|t| !t.is_empty())
        .collect();
    available_tools
        .iter()
        .filter(|t| tokens.contains(t.as_str()))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use commit_untangle_git::tempdir::TempDir;
    use commit_untangle_llm::{MockModel, RecordingModel, ReplayModel};
    use serde_json::json;

    use super::*;

    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git invocation");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn setup_bulk_rename_repo() -> (TempDir, GitCliBackend, String, String) {
        let dir = TempDir::new("git-mcs-derive-test").unwrap();
        let root = dir.path();
        git(root, &["init", "-q"]);
        git(root, &["config", "user.name", "Test"]);
        git(root, &["config", "user.email", "test@example.com"]);

        fs::create_dir_all(root.join("src")).unwrap();
        for i in 1..=6 {
            fs::write(
                root.join(format!("src/mod{i}.rs")),
                format!(
                    "pub fn call_{i}(c: &LegacyClient) -> usize {{\n    c.send_legacy({i})\n}}\n"
                ),
            )
            .unwrap();
        }
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "base"]);
        let base = git(root, &["rev-parse", "HEAD"]);

        for i in 1..=6 {
            let mut content = format!(
                "pub fn call_{i}(c: &HttpClient) -> usize {{\n    c.send_http({i})\n}}\n"
            );
            if i == 1 {
                content.push_str("// manual note\n");
            }
            fs::write(root.join(format!("src/mod{i}.rs")), content).unwrap();
        }
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "rename client and method"]);
        let tip = git(root, &["rev-parse", "HEAD"]);

        let (backend, _) = GitCliBackend::discover(root).unwrap();
        (dir, backend, base, tip)
    }

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime")
            .block_on(fut)
    }

    #[test]
    fn iterative_replace_append_done_and_cassette_replay() {
        block_on(async {
        let (_dir, backend, base, tip) = setup_bulk_rename_repo();
        let cassette_dir = TempDir::new("git-mcs-cassette").unwrap();
        let cassette_path = cassette_dir.path().join("mcs.jsonl");

        let mock = MockModel::with_responses(vec![
            json!({
                "mode": "replace",
                "script": "find src -name '*.rs' -exec sed -i 's/LegacyClient/HttpClient/g' {} +",
                "hypothesis": "rename LegacyClient to HttpClient across src/*.rs"
            }),
            json!({
                "mode": "append",
                "script": "find src -name '*.rs' -exec sed -i 's/send_legacy/send_http/g' {} +",
                "hypothesis": "rename send_legacy to send_http across src/*.rs"
            }),
            json!({
                "mode": "done",
                "script": "",
                "hypothesis": "only single manual comment remains in residual"
            }),
        ]);
        let recording = RecordingModel::new(mock, &cassette_path);

        let opts = McsDeriveOptions {
            max_iterations: 6,
            max_stalls: 3,
            check_determinism: true,
            ..Default::default()
        };

        let out = derive_mcs(&backend, &base, &tip, &[], Some(&recording), &opts)
            .await
            .expect("derive_mcs should succeed");

        assert!(out.report.verified);
        assert!(
            out.report.final_total_cost < out.report.baseline_cost,
            "expected MDL reduction: {} < {}",
            out.report.final_total_cost,
            out.report.baseline_cost
        );
        assert_eq!(out.report.iterations.len(), 3);
        assert!(out.report.iterations.iter().all(|it| it.accepted));
        assert!(out.script.body.contains("LegacyClient"));
        assert!(out.script.body.contains("send_legacy"));

        // Replay the exact same run offline from the recorded JSONL cassette
        let replay = ReplayModel::from_jsonl_file(&cassette_path).unwrap();
        let replayed = derive_mcs(&backend, &base, &tip, &[], Some(&replay), &opts)
            .await
            .expect("replay derive_mcs should succeed");
        assert_eq!(replayed.script, out.script);
        assert_eq!(replayed.report.final_total_cost, out.report.final_total_cost);
        });
    }

    #[test]
    fn recovers_from_runtime_error_and_mdl_regression_via_lessons_log() {
        block_on(async {
        let (_dir, backend, base, tip) = setup_bulk_rename_repo();

        let mock = MockModel::with_responses(vec![
            // Iter 1: runtime failure (non-zero exit)
            json!({
                "mode": "replace",
                "script": "false",
                "hypothesis": "bad command that exits 1"
            }),
            // Iter 2: no-op script that increases total cost (body > 0, residual unchanged)
            json!({
                "mode": "replace",
                "script": "find src -name '*.rs' -exec sed -i 's/NO_SUCH_TOKEN/X/g' {} +",
                "hypothesis": "wrong token pattern"
            }),
            // Iter 3: real fix that reduces MDL dramatically
            json!({
                "mode": "replace",
                "script": "find src -name '*.rs' -exec sed -i -e 's/LegacyClient/HttpClient/g' -e 's/send_legacy/send_http/g' {} +",
                "hypothesis": "rename both symbols in one pass"
            }),
            json!({
                "mode": "done",
                "script": "",
                "hypothesis": "done"
            }),
        ]);

        let opts = McsDeriveOptions {
            max_iterations: 6,
            max_stalls: 3,
            ..Default::default()
        };

        let out = derive_mcs(&backend, &base, &tip, &[], Some(&mock), &opts)
            .await
            .expect("derive_mcs should recover");

        assert!(out.report.verified);
        assert_eq!(out.lessons.len(), 3);
        assert!(matches!(
            out.lessons[0].outcome,
            LessonOutcome::RejectedRuntime { .. }
        ));
        assert!(matches!(
            out.lessons[1].outcome,
            LessonOutcome::RejectedNoImprovement { .. }
        ));
        assert!(matches!(
            out.lessons[2].outcome,
            LessonOutcome::Accepted { .. }
        ));
        assert!(out.report.final_total_cost < out.report.baseline_cost);
        });
    }

    #[test]
    fn stops_early_after_max_stalls() {
        block_on(async {
        let (_dir, backend, base, tip) = setup_bulk_rename_repo();

        let mock = MockModel::with_responses(vec![
            json!({ "mode": "replace", "script": "true", "hypothesis": "noop 1" }),
            json!({ "mode": "replace", "script": "true", "hypothesis": "noop 2" }),
            json!({ "mode": "replace", "script": "true", "hypothesis": "should not be called" }),
        ]);

        let opts = McsDeriveOptions {
            max_iterations: 5,
            max_stalls: 2,
            ..Default::default()
        };

        let out = derive_mcs(&backend, &base, &tip, &[], Some(&mock), &opts)
            .await
            .expect("derive_mcs should stop cleanly after max_stalls");

        assert!(out.report.verified);
        assert_eq!(out.report.iterations.len(), 2);
        assert_eq!(out.report.final_total_cost, out.report.baseline_cost);
        assert!(out.script.body.is_empty());
        });
    }
}
