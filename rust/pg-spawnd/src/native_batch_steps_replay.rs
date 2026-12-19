//! Bind native review outcomes and restore exact evidence from saved batch rows.
use super::{native_writer, Actions, Driver};
use pg_worker_core::batch_steps::{
    BatchSteps, CiClass, Claim, Classification, ResultOf, Review, ReviewOutcome, ReviewRouteCause,
    Step, Verdict,
};
use pg_worker_core::run::record::valid_run_id;
use serde_json::{json, Value};

impl Actions {
    /// Save the verified review outcome before the runner publishes its checkpoint row.
    pub(super) fn record_review_outcome(
        &mut self,
        run: Value,
        head: &str,
        stamp: &str,
        step_index: usize,
        attempt: u32,
    ) -> Result<ReviewOutcome, String> {
        if run["head"] != head {
            return Err("native review returned another head".into());
        }
        if run["status"] == native_writer::REVIEW_DEFERRED {
            let cause = native_writer::review_record::route_cause(&run)?;
            native_writer::review_record::record_deferral(&mut self.record, head, &cause);
            self.record["batch_deferred_review"] = json!({
                "head":head, "stamp":stamp, "cause":cause, "step_index":step_index,
                "attempt":attempt, "run_id":self.host.run_id,
                "basis":self.record["review_base"], "session":self.record["session_id"],
                "claim":self.claim.as_ref().map(|claim| &claim.claim),
            });
            self.host.save(&self.record)?;
            return Ok(ReviewOutcome::deferred(cause));
        }
        let id = run["run_id"]
            .as_str()
            .filter(|id| valid_run_id(id))
            .ok_or("native review did not return a run receipt")?
            .to_owned();
        let verdict = match run["verdict"].as_str() {
            Some("ACCEPT") => Verdict::Accept,
            Some("REQUEST_CHANGES")
                if run["text"]
                    .as_str()
                    .is_some_and(|text| !text.trim().is_empty()) =>
            {
                Verdict::RequestChanges
            }
            _ => return Err("native reviewer did not provide an exact, actionable verdict".into()),
        };
        self.record["batch_review_receipts"][&id] = run.clone();
        self.save_review(run, verdict);
        self.record
            .as_object_mut()
            .expect("native batch record")
            .remove("batch_deferred_review");
        self.host.save(&self.record)?;
        Ok(ReviewOutcome::Verdict(Review {
            verdict,
            review: id,
        }))
    }

    /// Prove the saved disposition still belongs to the current claim, session and checked head.
    pub(super) fn recover_deferral(
        &mut self,
        steps: &BatchSteps,
        head: &str,
        stamp: &str,
        index: usize,
        attempt: u32,
    ) -> Result<Option<ReviewRouteCause>, String> {
        let pending = &self.record["batch_deferred_review"];
        if pending["step_index"] != index || pending["attempt"] != attempt {
            return Ok(None);
        }
        let claim = steps
            .rows
            .iter()
            .find_map(|row| match &row.step {
                Step::Claim {
                    result: ResultOf::Completed { output },
                    ..
                } => Some(&output.claim),
                _ => None,
            })
            .ok_or("deferred review has no bound Keeper claim")?;
        if pending["head"] != head
            || pending["stamp"] != stamp
            || pending["run_id"] != self.host.run_id
            || pending["claim"] != *claim
            || pending["session"] != self.record["session_id"]
            || pending["basis"] != self.record["review_base"]
            || pending["basis"]["head"] != head
            || pending["cause"] != self.record["review_cause"]
            || native_writer::review_record::deferred_head(&self.record) != Some(head)
        {
            return Err("native review deferral differs from the bound review intent".into());
        }
        let cause: ReviewRouteCause = serde_json::from_value(pending["cause"].clone())
            .map_err(|error| format!("invalid saved review cause: {error}"))?;
        if !cause.valid() {
            return Err("invalid saved review cause".into());
        }
        self.claim = Some(Claim {
            claim: claim.clone(),
        });
        self.renew()?;
        self.clean_head(Some(head))?;
        self.stamp(head, Some(stamp))?;
        Ok(Some(cause))
    }

    pub(super) fn restore_checkpoint(&mut self, steps: &BatchSteps) -> Result<(), String> {
        let mut latest_review = None;
        let mut saved_deferral = None;
        for row in &steps.rows {
            match &row.step {
                Step::Claim {
                    result: ResultOf::Completed { output },
                    ..
                } => {
                    self.claim = Some(Claim {
                        claim: output.claim.clone(),
                    });
                }
                Step::Worktree {
                    result: ResultOf::Completed { .. },
                    ..
                } => {
                    self.record["base_admitted"] = json!(true);
                }
                Step::Write {
                    result: ResultOf::Completed { output },
                    ..
                } if self.record["session_id"] != output.session => {
                    return Err("native writer session differs from the batch checkpoint".into());
                }
                Step::Review {
                    head,
                    result:
                        ResultOf::Completed {
                            output: ReviewOutcome::Verdict(output),
                        },
                    ..
                } => {
                    let receipt = self.load_review(head, &output.review, output.verdict)?;
                    if matches!(output.verdict, Verdict::RequestChanges) {
                        self.counts.push(native_writer::high_med(
                            receipt["text"].as_str().unwrap_or(""),
                        ));
                        self.previous_review = Some(receipt.clone());
                    } else {
                        self.previous_review = None;
                    }
                    latest_review = Some(receipt);
                }
                Step::Review {
                    head,
                    result:
                        ResultOf::Completed {
                            output: ReviewOutcome::Deferred(deferred),
                        },
                    ..
                } => {
                    latest_review = None;
                    if steps
                        .rows
                        .last()
                        .is_some_and(|latest| std::ptr::eq(row, latest))
                    {
                        saved_deferral = Some((head.as_str(), &deferred.cause));
                    }
                }
                Step::CiClass {
                    head,
                    pr,
                    result: ResultOf::Completed { output },
                    ..
                } => {
                    self.green = Some((
                        head.clone(),
                        *pr,
                        CiClass {
                            classification: output.classification,
                            run: output.run,
                            attempt: output.attempt,
                        },
                    ));
                    self.terminal_replay = matches!(output.classification, Classification::Red);
                }
                Step::TrainJoin {
                    result: ResultOf::Completed { .. },
                    ..
                } => self.terminal_replay = true,
                _ => {}
            }
        }
        if self.terminal_replay {
            return Ok(());
        }
        crate::writer_control::require_clear_recovery(&self.record)?;
        if let Some(review) = latest_review {
            self.record["review"] = review;
        }
        let _guard = crate::writer_control::mutation_guard(&self.host.record_path)?;
        self.activate(saved_deferral)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_writer_host::{batch_services::Services, Host};
    use pg_spawnd::batch_steps_cli::Args;
    use std::fs;

    #[test]
    fn native_review_replay_keeps_the_original_session_and_refuses_a_different_receipt() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("runs/run-fixture");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("record.json");
        let steps = directory.join("steps.json");
        let cwd = directory.join("worktree");
        let base = "1".repeat(40);
        let head = "2".repeat(40);
        let brief = root.path().join("brief.md");
        let receipt = json!({"run_id":"run-review","head":head,"verdict":"REQUEST_CHANGES",
            "text":"HIGH fixture.rs:1 - retain the original writer session"});
        let record = json!({"run_id":"run-fixture","run_kind":"native-codex","host":"fixture",
            "status":"running","role":"implement","repo":root.path(),"cwd":cwd,"tool_path":"/usr/bin:/bin",
            "base_ref":"refs/heads/main","batch_steps_file":steps,"session_id":"writer-session",
            "batch_review_receipts":{"run-review":receipt}});
        let host = Host::from_request(&json!({"prompt":"fixture"}), &record, path).unwrap();
        let args = Args {
            repo: root.path().into(),
            batch_key: "fixture".into(),
            items: vec!["demo:ONE".into()],
            base: base.clone(),
            brief: brief.clone(),
            steps,
            request: directory.join("native-request.json"),
            ci_class_command: root.path().join("ci"),
            train_join_command: root.path().join("train"),
        };
        let services = Services {
            repo: "demo/repo".into(),
            batch: args.batch_key.clone(),
            base: base.clone(),
            run_id: "run-fixture".into(),
            repo_dir: args.repo.clone(),
            tool_path: "/usr/bin:/bin".into(),
            claim_path: directory.join("claim.json"),
            ci: args.ci_class_command.clone(),
            train: args.train_join_command.clone(),
            adoption: None,
        };
        let mut actions = Actions::new(host, record, services, &args, "lane/fixture".into());
        let done = |payload| json!({"status":"completed","output":payload});
        let rows = [
            json!({"type":"claim","items":args.items,"result":done(json!({"claim":"claim-fixture"}))}),
            json!({"type":"worktree","claim":"claim-fixture","base":base,"result":done(json!({"worktree":cwd}))}),
            json!({"type":"write","worktree":cwd,"brief":brief,"result":done(json!({"head":head,"session":"writer-session"}))}),
            json!({"type":"fast_checks","head":head,"result":done(json!({"stamp":"stamp-fixture"}))}),
            json!({"type":"review","head":head,"stamp":"stamp-fixture","result":done(json!({"verdict":"request_changes","review":"run-review"}))}),
        ].into_iter().enumerate().map(|(index, step)| json!({"step":step,"stage":{
            "step_index":index,"attempt":1,"started_at_ms":index,"ended_at_ms":index}})).collect::<Vec<_>>();
        let saved: BatchSteps = serde_json::from_value(
            json!({"version":1,"repo":"demo/repo","batch_key":"fixture","rows":rows}),
        )
        .unwrap();
        saved.validate().unwrap();
        actions.restore_checkpoint(&saved).unwrap();
        assert_eq!(actions.record["session_id"], "writer-session");
        assert_eq!(actions.previous_review, Some(receipt));
        assert_eq!(actions.counts, [1]);

        actions.record["batch_review_receipts"]["run-review"]["head"] = json!(base);
        assert!(actions
            .restore_checkpoint(&saved)
            .unwrap_err()
            .contains("review receipt differs"));
        actions.record["session_id"] = json!("other-session");
        assert!(actions
            .restore_checkpoint(&saved)
            .unwrap_err()
            .contains("session differs"));
    }
}
