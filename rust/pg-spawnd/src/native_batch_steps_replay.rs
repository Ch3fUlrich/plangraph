//! Restore exact native evidence from successfully saved batch rows.
use super::{native_writer, Actions};
use pg_worker_core::batch_steps::{
    BatchSteps, CiClass, Claim, Classification, ResultOf, Step, Verdict,
};
use serde_json::json;

impl Actions {
    pub(super) fn restore_checkpoint(&mut self, steps: &BatchSteps) -> Result<(), String> {
        let mut latest_review = None;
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
                    result: ResultOf::Completed { output },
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
        if let Some(review) = latest_review {
            self.record["review"] = review;
        }
        let _guard = crate::writer_control::mutation_guard(&self.host.record_path)?;
        self.activate()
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
