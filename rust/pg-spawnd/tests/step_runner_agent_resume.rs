use pg_spawnd::step_runner::{step_name, Inputs, Limits, Outcome, Runner, StageSink, StepActions};
use pg_spawnd::step_runner_log::StepLog;
use pg_worker_core::batch_steps::{
    BatchSteps, CiClass, Claim, Classification, FastChecks, Fix, Push, Review, TrainJoin, Verdict,
    Worktree, Write,
};
use std::{fs, path::Path};

const BASE: &str = "0000000000000000000000000000000000000000";
const WRITTEN: &str = "1111111111111111111111111111111111111111";
const FIXED: &str = "2222222222222222222222222222222222222222";

#[derive(Default)]
struct Agent {
    calls: Vec<&'static str>,
}

impl StepActions for Agent {
    fn claim(&mut self, items: &[String]) -> Result<Claim, String> {
        assert_eq!(items, ["demo:ITEM"]);
        Ok(Claim {
            claim: "receipt".into(),
        })
    }

    fn worktree(&mut self, claim: &str, base: &str) -> Result<Worktree, String> {
        assert_eq!((claim, base), ("receipt", BASE));
        Ok(Worktree {
            worktree: "fixture-worktree".into(),
        })
    }

    fn write(&mut self, worktree: &str, brief: &str) -> Result<Write, String> {
        assert_eq!((worktree, brief), ("fixture-worktree", "fixture-brief"));
        self.calls.push("write");
        Ok(Write {
            head: WRITTEN.into(),
            session: "writer-session".into(),
        })
    }

    fn fast_checks(&mut self, head: &str) -> Result<FastChecks, String> {
        Ok(FastChecks {
            stamp: format!("stamp-{head}"),
        })
    }

    fn review(&mut self, head: &str, stamp: &str) -> Result<Review, String> {
        self.calls.push("review");
        assert_eq!(stamp, format!("stamp-{head}"));
        let (verdict, review) = match head {
            WRITTEN => (Verdict::RequestChanges, "review-written"),
            FIXED => (Verdict::Accept, "review-fixed"),
            _ => panic!("unexpected review head {head}"),
        };
        Ok(Review {
            verdict,
            review: review.into(),
        })
    }

    fn fix(&mut self, head: &str, session: &str, review: &str) -> Result<Fix, String> {
        assert_eq!(
            (head, session, review),
            (WRITTEN, "writer-session", "review-written")
        );
        self.calls.push("fix");
        Ok(Fix { head: FIXED.into() })
    }

    fn push_attempt(
        &mut self,
        head: &str,
        stamp: &str,
        review: &str,
        _: &mut dyn StageSink,
    ) -> Result<Result<Push, String>, String> {
        assert_eq!((head, review), (FIXED, "review-fixed"));
        assert_eq!(stamp, format!("stamp-{FIXED}"));
        Ok(Ok(Push { pr: 7 }))
    }

    fn ci_class(&mut self, _: &str, _: u64) -> Result<CiClass, String> {
        Ok(CiClass {
            classification: Classification::Green,
            run: 9,
            attempt: 1,
        })
    }

    fn train_join(&mut self, _: &str, _: u64, _: u64, _: u32) -> Result<TrainJoin, String> {
        Ok(TrainJoin {
            train: "fixture-train".into(),
            manifest: "fixture-manifest".into(),
        })
    }
}

struct StopAfterReview(StepLog);

impl StageSink for StopAfterReview {
    fn record(&mut self, steps: &BatchSteps) -> Result<(), String> {
        self.0.record(steps)?;
        if step_name(&steps.rows.last().unwrap().step) == "review" {
            return Err("fixture exits after saving the first review".into());
        }
        Ok(())
    }
}

fn fixture_inputs() -> Inputs {
    Inputs {
        repo: "demo/repo".into(),
        batch_key: "fixture-batch".into(),
        items: vec!["demo:ITEM".into()],
        base: BASE.into(),
        brief: "fixture-brief".into(),
    }
}

fn save_first_review(dir: &Path, inputs: &Inputs) -> StepLog {
    let mut sink = StopAfterReview(StepLog {
        path: dir.join("steps.json"),
        journal_repo: None,
        item_keys: inputs.items.clone(),
        base: inputs.base.clone(),
    });
    let mut first = Agent::default();
    let mut runner = Runner::new(inputs.clone(), Limits::default());
    assert!(matches!(
        runner.run(&mut first, &mut sink, &mut || 10),
        Outcome::NotSaved { step_index: 4, .. }
    ));
    assert_eq!(first.calls, ["write", "review"]);
    sink.0
}

#[test]
fn resumes_from_disk_into_the_same_writer_session_after_review() {
    let dir = tempfile::tempdir().unwrap();
    let inputs = fixture_inputs();
    let mut log = save_first_review(dir.path(), &inputs);
    let saved = serde_json::from_slice(&fs::read(&log.path).unwrap()).unwrap();
    let mut resumed = Runner::resume(inputs, Limits::default(), saved).unwrap();
    let mut successor = Agent::default();
    assert_eq!(
        resumed.run(&mut successor, &mut log, &mut || 20),
        Outcome::Joined {
            train: "fixture-train".into(),
            manifest: "fixture-manifest".into(),
        }
    );
    assert_eq!(successor.calls, ["fix", "review"]);
}

#[test]
fn resume_rejects_inputs_that_disagree_with_the_saved_steps() {
    let inputs = fixture_inputs();
    let dir = tempfile::tempdir().unwrap();
    let log = save_first_review(dir.path(), &inputs);
    let bytes = fs::read(&log.path).unwrap();

    for (field, changed) in [
        (
            "items",
            Inputs {
                items: vec!["demo:OTHER".into()],
                ..inputs.clone()
            },
        ),
        (
            "base",
            Inputs {
                base: WRITTEN.into(),
                ..inputs.clone()
            },
        ),
        (
            "brief",
            Inputs {
                brief: "other-brief".into(),
                ..inputs
            },
        ),
    ] {
        let saved = serde_json::from_slice(&bytes).unwrap();
        let error = Runner::resume(changed, Limits::default(), saved)
            .err()
            .unwrap_or_else(|| panic!("resumed using different {field}"));
        assert!(error.contains(field), "{error}");
    }
}
