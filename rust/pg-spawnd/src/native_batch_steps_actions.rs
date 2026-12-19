//! Adapt the native writer and review seat to the saved batch runner.
#[path = "native_batch_steps_replay.rs"]
mod replay;

use super::{
    batch_services::Services,
    native_writer::{self, Driver},
    Host,
};
use pg_spawnd::{
    batch_steps_cli::Args,
    step_runner::StepActions,
    step_runner_shell::{CommandRunner, ShellConfig, ShellSteps},
};
use pg_worker_core::batch_steps::{
    BatchSteps, CiClass, Claim, FastChecks, Fix, Push, Review, ReviewOutcome, ReviewRouteCause,
    ReviewRouteKind, ReviewRouteStage, TrainJoin, Verdict, Worktree, Write,
};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

struct AdmittedTools {
    path: String,
}

impl CommandRunner for AdmittedTools {
    fn run(&mut self, dir: &Path, argv: &[String]) -> Result<String, String> {
        let (program, args) = argv.split_first().ok_or("empty batch command")?;
        let mut cmd = Command::new(program);
        cmd.current_dir(dir)
            .args(args)
            .env("PATH", &self.path)
            .env_remove("GH_REPO")
            .env_remove("PLANGRAPH_WRITER_LAUNCH_BASE");
        let (code, stdout, stderr) = crate::adapter::run_command(cmd, Duration::from_secs(120))
            .map_err(|error| error.into_error_data().message.into_owned())?;
        if code != 0 {
            return Err(format!("{program} exited {code}: {stderr}"));
        }
        String::from_utf8(stdout).map_err(|error| error.to_string())
    }
}

pub(super) struct Actions {
    pub(super) _checkout_owner: Option<pg_worker_core::lockfile::LockGuard>,
    host: Host,
    record: Value,
    services: Services,
    shell: ShellSteps<AdmittedTools>,
    steps: PathBuf,
    items: Vec<String>,
    claim: Option<Claim>,
    previous_review: Option<Value>,
    counts: Vec<u64>,
    green: Option<(String, u64, CiClass)>,
    terminal_replay: bool,
}

impl Actions {
    pub(super) fn new(
        host: Host,
        mut record: Value,
        services: Services,
        args: &Args,
        branch: String,
    ) -> Self {
        // A restart reports its own terminal row: advance the resume number exactly as
        // `native_writer_commands::reopen` does, so the writer ledger accepts the new row.
        if record["batch_steps_file"].is_string() {
            let next = record["resume_number"]
                .as_u64()
                .unwrap_or(0)
                .saturating_add(1);
            record["resume_number"] = json!(next);
        }
        let shell = ShellSteps {
            config: ShellConfig {
                repo_dir: host.repo.clone(),
                worktree_dir: host.cwd.clone(),
                branch,
                checks: Vec::new(),
                pr_title: args.batch_key.clone(),
                pr_body: format!("Items: {}", args.items.join(", ")),
            },
            runner: AdmittedTools {
                path: host.tool_path.clone(),
            },
        };
        Self {
            _checkout_owner: None,
            host,
            record,
            services,
            shell,
            steps: args.steps.clone(),
            items: args.items.clone(),
            claim: None,
            previous_review: None,
            counts: Vec::new(),
            green: None,
            terminal_replay: false,
        }
    }

    fn renew(&self) -> Result<(), String> {
        self.services.renew(
            &self.items,
            self.claim.as_ref().ok_or("batch claim unavailable")?,
        )
    }

    fn clean_head(&mut self, expected: Option<&str>) -> Result<String, String> {
        let head = self.host.head()?;
        if expected.is_some_and(|expected| expected != head)
            || !self
                .host
                .git(&["status", "--porcelain", "--untracked-files=all"])?
                .is_empty()
        {
            return Err("native worktree differs from the clean batch head".into());
        }
        Ok(head)
    }

    fn stamp(&mut self, head: &str, claimed: Option<&str>) -> Result<String, String> {
        let path = pg_worker_core::worktree::fast_check_stamp(&self.host.cwd, head)
            .map_err(|error| error.to_string())?;
        let green = std::fs::read_to_string(&path)
            .is_ok_and(|text| pg_worker_core::fast_check_stamp::text_is_green(&text, head));
        if claimed.is_some_and(|value| Path::new(value) != path)
            || !green
            || !self.host.stamped(head)
        {
            return Err("batch head has no matching green fast-check stamp".into());
        }
        path.into_os_string()
            .into_string()
            .map_err(|_| "fast-check stamp path is not UTF-8".into())
    }

    fn turn(&mut self, session: Option<&str>, prompt: &str) -> Result<(String, String), String> {
        let actual = native_writer::batch_turn(&mut self.host, &mut self.record, session, prompt)
            .map_err(|(_, reason)| reason)?;
        let head = self.clean_head(None)?;
        if actual.is_empty()
            || session.is_some_and(|expected| actual != expected)
            || !self.host.has_commits_beyond(&self.services.base, &head)?
        {
            return Err(
                "native turn failed to return the bound session and a committed head".into(),
            );
        }
        self.record["session_id"] = json!(actual);
        self.record["final_head"] = json!(head);
        self.host.save(&self.record)?;
        Ok((actual, head))
    }

    fn load_review(&self, head: &str, id: &str, verdict: Verdict) -> Result<Value, String> {
        let receipt = &self.record["batch_review_receipts"][id];
        let expected = match verdict {
            Verdict::Accept => "ACCEPT",
            Verdict::RequestChanges => "REQUEST_CHANGES",
        };
        if receipt["run_id"] != id || receipt["head"] != head || receipt["verdict"] != expected {
            return Err("native review receipt differs from the batch checkpoint".into());
        }
        Ok(receipt.clone())
    }

    fn save_review(&mut self, run: Value, verdict: Verdict) {
        if matches!(verdict, Verdict::RequestChanges) {
            self.counts
                .push(native_writer::high_med(run["text"].as_str().unwrap_or("")));
            self.previous_review = Some(run.clone());
        } else {
            self.previous_review = None;
        }
        native_writer::record_review(&mut self.record, run);
    }

    /// One review run. `base_stale` means `origin/main` (or the review basis) moved after the
    /// saved fast checks; re-run fast checks to publish a new stamp and basis, then retry,
    /// as `native_writer::writer_attempt`'s base retry does. The first run plus these retries
    /// stay within `REVIEW_TRIES` reviews in total, and every stale report is saved as
    /// `review_base_retry`.
    fn review_run(&mut self, head: &str, stamp: &str) -> Result<Value, String> {
        let deadline = native_writer::flow::phase_review_deadline(&mut self.record, head);
        self.host.save(&self.record)?;
        let expired = || pg_worker_core::run::finalize::now() >= deadline;
        let defer = || {
            super::review_route::deferred(
                head,
                ReviewRouteCause::new(
                    ReviewRouteKind::RoutingInfrastructure,
                    ReviewRouteStage::SeatLaunch,
                    "review_deadline",
                ),
            )
        };
        let result = self.review_on_admission(head);
        let mut run = match result {
            Err(error) if expired() && error.starts_with("review_deadline:") => return Ok(defer()),
            result => result?,
        };
        for _ in 1..native_writer::REVIEW_TRIES {
            if run["status"] != "base_stale" {
                return Ok(run);
            }
            self.record["review_base_retry"] = run.clone();
            let refreshed = self.fast_checks(head)?.stamp;
            if refreshed != stamp {
                return Err("base_stale retry moved the fast-check stamp".into());
            }
            self.stamp(head, Some(stamp))?;
            run = match self.review_on_admission(head) {
                Err(error) if expired() && error.starts_with("review_deadline:") => {
                    return Ok(defer())
                }
                result => result?,
            };
        }
        if run["status"] == "base_stale" {
            self.record["review_base_retry"] = run.clone();
            return Err(run["reason"]
                .as_str()
                .unwrap_or("base_stale: native review basis changed after fast checks")
                .to_owned());
        }
        Ok(run)
    }

    /// Retain the exact epoch grant during capacity waits and return explicit empty routes.
    fn review_on_admission(&mut self, head: &str) -> Result<Value, String> {
        let deadline = self.record["review_deadline_unix"]
            .as_f64()
            .ok_or("missing review phase deadline")?;
        let services = &self.services;
        let items = &self.items;
        let claim = self.claim.as_ref().ok_or("batch claim unavailable")?;
        native_writer::wait::review(
            &mut self.host,
            &mut self.record,
            head,
            self.previous_review.as_ref(),
            false,
            || {
                if pg_worker_core::run::finalize::now() >= deadline {
                    return Err("review_deadline: batch review phase expired".into());
                }
                services.renew(items, claim)
            },
        )
    }

    /// Save the admitted batch brief and mark this attempt running.
    fn activate(&mut self, deferral: Option<(&str, &ReviewRouteCause)>) -> Result<(), String> {
        self.host
            .activate_batch(&mut self.record, &self.steps, &self.services.base, deferral)
    }
}

impl StepActions for Actions {
    fn restore(&mut self, steps: &BatchSteps) -> Result<(), String> {
        self.restore_checkpoint(steps)
    }

    /// Save the final outcome before releasing the private Cargo target.
    fn finish(&mut self, code: i32) -> Result<i32, String> {
        if self.terminal_replay {
            if let Some(saved) = self.record["exit_code"]
                .as_i64()
                .and_then(|exit| i32::try_from(exit).ok())
            {
                return Ok(saved);
            }
        }
        let terminal_error = if let Some(reason) = self.record["gitconfig_gate_failure"].as_str() {
            Some(reason.to_owned())
        } else {
            match self.host.head() {
                Ok(head) => {
                    self.record["final_head"] = json!(head);
                    let outcome = native_writer::preserve_dirty_terminal(
                        &mut self.host,
                        &mut self.record,
                        &head,
                    );
                    if matches!(outcome, Ok(false))
                        && code != pg_worker_core::run::record::REVIEW_UNSEATED_EXIT
                        && self.record["review_cause"].is_null()
                    {
                        native_writer::collect_terminal_head(
                            &mut self.host,
                            &mut self.record,
                            &head,
                        );
                    }
                    match outcome {
                        Ok(false) => None,
                        Ok(true) => Some("uncommitted_edits".to_owned()),
                        Err(error) => Some(error),
                    }
                }
                Err(error) => Some(format!("cannot verify final HEAD: {error}")),
            }
        };
        if let Some(reason) = &terminal_error {
            self.record["reason"] = json!(reason);
        }
        let exit = if terminal_error.is_some()
            && matches!(code, 0 | pg_worker_core::run::record::REVIEW_UNSEATED_EXIT)
        {
            7
        } else {
            code
        };
        self.record["exit_code"] = json!(exit);
        self.record["status"] = json!(match exit {
            0 => "completed",
            pg_worker_core::run::record::REVIEW_UNSEATED_EXIT =>
                pg_worker_core::run::record::REVIEW_UNSEATED,
            _ => "failed",
        });
        self.record["ended"] = json!(pg_worker_core::run::finalize::now());
        let saved = self.host.save(&self.record);
        self.host.end_cargo_target(saved.is_ok());
        saved?;
        Ok(exit)
    }

    fn claim(&mut self, items: &[String]) -> Result<Claim, String> {
        let claim = self.services.claim(items)?;
        self.claim = Some(Claim {
            claim: claim.claim.clone(),
        });
        Ok(claim)
    }

    /// Use the live disk guard for both admission checks in the production step.
    fn worktree(&mut self, claim: &str, base: &str) -> Result<Worktree, String> {
        if self.claim.as_ref().is_none_or(|saved| saved.claim != claim) {
            return Err("worktree step requested another batch claim".into());
        }
        self.renew()?;
        native_writer::admit_disk(&mut self.host, &mut self.record)
            .map_err(|(_, reason)| reason)?;
        let _guard = crate::writer_control::mutation_guard(&self.host.record_path)?;
        self.host.prepare_at(Some(base))?;
        // Worktree creation can consume disk after admission, exactly as in the native driver.
        native_writer::admit_disk(&mut self.host, &mut self.record)
            .map_err(|(_, reason)| reason)?;
        self.record["base_admitted"] = json!(true);
        self.record["admitted_base_sha"] = json!(base);
        self.host.save(&self.record)?;
        Ok(Worktree {
            worktree: self
                .host
                .cwd
                .to_str()
                .ok_or("worktree path is not UTF-8")?
                .into(),
        })
    }

    fn write(&mut self, worktree: &str, _: &str) -> Result<Write, String> {
        self.renew()?;
        let base = self.services.base.clone();
        if Path::new(worktree) != self.host.cwd {
            return Err("write requested another worktree".into());
        }
        self.clean_head(Some(&base))?;
        let brief = self.host.brief.clone();
        let skill = self.host.skill(crate::role_header::skill_name(&brief)).ok();
        let prompt = crate::role_header::compose("codex", &brief, skill.as_deref());
        let (session, head) = self.turn(None, &prompt)?;
        Ok(Write { head, session })
    }

    fn fast_checks(&mut self, head: &str) -> Result<FastChecks, String> {
        self.renew()?;
        self.clean_head(Some(head))?;
        let basis = self
            .host
            .prepare_review(head)?
            .ok_or("native review basis unavailable")?;
        if basis.base != self.services.base
            || basis.head != head
            || basis.already_on_main
            || basis.mode == "conflict"
        {
            return Err("native review basis differs from the active batch".into());
        }
        let services = &self.services;
        let items = &self.items;
        let claim = self.claim.as_ref().ok_or("batch claim unavailable")?;
        native_writer::wait::retry(
            &mut self.host,
            &mut self.record,
            "fast-checks",
            native_writer::wait::check_capacity,
            |host| {
                services.renew(items, claim)?;
                host.fast_checks(head)
            },
        )?;
        let stamp = self.stamp(head, None)?;
        self.record["review_base"] = json!(basis);
        self.record["final_head"] = json!(head);
        self.record["fast_checks"] = json!({"head":head,"status":"passed","review_base":basis});
        self.host.save(&self.record)?;
        Ok(FastChecks { stamp })
    }

    fn review(&mut self, head: &str, stamp: &str) -> Result<Review, String> {
        match self.review_outcome(head, stamp, 0, 0)? {
            ReviewOutcome::Verdict(review) => Ok(review),
            ReviewOutcome::Deferred(deferred) => Err(deferred.cause.reason),
        }
    }

    /// Bind a route deferral before extracting seat evidence from an ordinary review result.
    fn review_outcome(
        &mut self,
        head: &str,
        stamp: &str,
        step_index: usize,
        attempt: u32,
    ) -> Result<ReviewOutcome, String> {
        self.renew()?;
        self.clean_head(Some(head))?;
        self.stamp(head, Some(stamp))?;
        native_writer::stage::review_started(&mut self.record);
        self.host.save(&self.record)?;
        let run = self.review_run(head, stamp);
        native_writer::stage::review_finished(&mut self.record);
        self.host.save(&self.record)?;
        let run = run?;
        if let Some(review) =
            native_writer::offer_writer_checks(&mut self.record, head, &self.host.run_id, &run)
        {
            self.host.save(&self.record)?;
            return Ok(ReviewOutcome::Verdict(review));
        }
        let outcome = self.record_review_outcome(run, head, stamp, step_index, attempt)?;
        if let ReviewOutcome::Verdict(Review {
            verdict: Verdict::RequestChanges,
            ..
        }) = &outcome
        {
            let text = self.record["review"]["text"]
                .as_str()
                .ok_or("missing review findings")?
                .to_owned();
            native_writer::rounds::observe(
                &mut self.host,
                &mut self.record,
                head,
                "review_finding",
                native_writer::high_med(&text),
                &text,
            )?;
            self.host.save(&self.record)?;
        }
        Ok(outcome)
    }

    /// Verify that the retained review intent has the matching terminal route disposition.
    fn recover_review_deferral(
        &mut self,
        steps: &BatchSteps,
        head: &str,
        stamp: &str,
        index: usize,
        attempt: u32,
    ) -> Result<Option<pg_worker_core::batch_steps::ReviewRouteCause>, String> {
        self.recover_deferral(steps, head, stamp, index, attempt)
    }

    fn fix(&mut self, head: &str, session: &str, review: &str) -> Result<Fix, String> {
        self.renew()?;
        native_writer::verify_round_head(&mut self.host, &self.record, session, head)
            .map_err(|(_, reason)| reason)?;
        self.clean_head(Some(head))?;
        if self.record["session_id"] != session {
            return Err("fix requested another writer session".into());
        }
        let stop = if native_writer::rounds::tracked(&self.record) {
            self.record["round_stop"].as_str()
        } else {
            native_writer::round_stop(&self.counts)
        };
        if let Some(reason) = stop {
            return Err(format!("round_stop: {reason}"));
        }
        let receipt = self.load_review(head, review, Verdict::RequestChanges)?;
        let text = receipt["text"].as_str().ok_or("missing review findings")?;
        let prompt = native_writer::fix_prompt(head, text);
        self.host.bind_writer_artifact_paths(&mut self.record);
        native_writer::begin_fix_round(&mut self.record, session, head);
        let (_, fixed) = self.turn(Some(session), &prompt)?;
        native_writer::settle_fix_progress(&mut self.host, &mut self.record, &fixed, true)
            .map_err(|(_, reason)| reason)?;
        Ok(Fix { head: fixed })
    }

    /// Settle the checked batch head through the owning host and the saved step intent.
    fn push_attempt(
        &mut self,
        head: &str,
        stamp: &str,
        review: &str,
        sink: &mut dyn pg_spawnd::step_runner::StageSink,
    ) -> Result<Result<Push, String>, String> {
        let saved = sink.publication(None)?;
        let prepare = (|| {
            self.renew()?;
            self.stamp(head, Some(stamp))?;
            let accepted = self.load_review(head, review, Verdict::Accept)?;
            if saved.is_none() {
                self.host.gates()?;
            }
            let guard = crate::writer_control::mutation_guard(&self.host.record_path)?;
            self.clean_head(Some(head))?;
            let authorization = json!({
                "session":self.record["session_id"], "review":accepted,
                "stamp":stamp, "claim":self.claim.as_ref().map(|claim| &claim.claim),
            });
            native_writer::admit_batch_push(&mut self.record, head, accepted)?;
            self.host.save(&self.record)?;
            Ok((guard, authorization))
        })();
        let (_guard, authorization) = match prepare {
            Ok(prepared) => prepared,
            Err(reason) if saved.is_none() => return Ok(Err(reason)),
            Err(reason) => return Err(reason),
        };
        let repository =
            self.host
                .publish_batch(head, &self.services.repo, authorization, saved, sink)?;
        let pr = self.shell.publication_pr(head, &repository, None)?;
        Ok(Ok(Push { pr }))
    }

    fn ci_class(&mut self, head: &str, pr: u64) -> Result<CiClass, String> {
        let services = &self.services;
        let items = &self.items;
        let claim = self.claim.as_ref().ok_or("batch claim unavailable")?;
        let output = native_writer::wait::retry(
            &mut self.host,
            &mut self.record,
            "ci",
            |reason| reason.starts_with("ci_pending:"),
            |_| {
                services.renew(items, claim)?;
                services.ci_class(head, pr)
            },
        )?;
        self.green = Some((
            head.into(),
            pr,
            CiClass {
                classification: output.classification,
                run: output.run,
                attempt: output.attempt,
            },
        ));
        Ok(output)
    }

    fn train_join(
        &mut self,
        head: &str,
        pr: u64,
        run: u64,
        attempt: u32,
    ) -> Result<TrainJoin, String> {
        self.renew()?;
        let Some((saved_head, saved_pr, ci)) = &self.green else {
            return Err("recorded CI evidence unavailable".into());
        };
        if (saved_head.as_str(), *saved_pr, ci.run, ci.attempt) != (head, pr, run, attempt) {
            return Err("train join differs from the recorded CI attempt".into());
        }
        self.services.train_join(head, pr, ci)
    }
}

#[cfg(test)]
#[path = "native_batch_publication_tests.rs"]
mod publication_tests;

#[cfg(test)]
#[path = "native_batch_steps_actions_tests.rs"]
mod tests;
