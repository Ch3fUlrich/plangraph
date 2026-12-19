use super::*;

#[test]
fn reopening_pending_publication_preserves_the_exhaustion_marker() {
    let exhausted = json!({
        "push_pending":"final-head",
        "review_deferred_head":"final-head",
        "review_deferred_reason":"no_verdict",
        "writer_checks_only":{"head":"final-head","accepted_at":1},
        "fast_checks":{"head":"final-head","status":"passed"},
    });
    assert!(review_record::exhausted_verdicts(&exhausted));
    for fields in [SAVED_REOPEN_FIELDS, RESUME_REOPEN_FIELDS] {
        let mut reopened = exhausted.clone();
        clear_ended(&mut reopened, fields);
        assert!(review_record::exhausted_verdicts(&reopened));
        assert_eq!(review_record::deferred_head(&reopened), Some("final-head"));
        let mut driver = Fake {
            stamped: vec!["final-head".into()],
            ..fake()
        };
        crate::native_writer::push::accepted(&mut driver, &mut reopened, "final-head").unwrap();
        assert_eq!(reopened["status_line"], "DEFERRED");
    }
    let mut reopened = exhausted;
    reopened["push_pending"] = Value::Null;
    clear_ended(&mut reopened, SAVED_REOPEN_FIELDS);
    assert!(!review_record::exhausted_verdicts(&reopened));
}

/// Retrying publication keeps the checks-only result and its exact head.
#[test]
fn alpha_regression_push_retry_does_not_promote_a_deferred_head() {
    let mut driver = Fake {
        defer_review_on: Some(1),
        push_failures: 1,
        push_error: Some("cargo push preflight: fixture lease held"),
        ..fake()
    };
    let blocked = run(&mut driver, json!({}), "brief");
    assert_eq!(blocked["push_pending"], "final-head");
    let resumed = run_resume(&mut driver, blocked, "same-session", "retry");
    assert_eq!(resumed["status"], "review_unseated");
    assert_eq!(resumed["writer_checks_only"]["head"], "final-head");
    assert_eq!(resumed["pushed"], "refs/heads/lane/fixture");
    assert_eq!(driver.reviews.len(), 1);
}

/// A seat verdict becomes head acceptance only when fast checks stamp that head.
#[test]
fn native_head_acceptance_requires_its_own_passing_stamp() {
    let mut unstamped = Fake {
        stamps: false,
        stamped: vec!["another-head".into()],
        ..fake()
    };
    let record = run(&mut unstamped, json!({}), "brief");
    assert_eq!(record["reviews"][0]["verdict"], "needs-check");
    assert!(record["reviews"][0]["head_acceptance"].is_null());
    assert!(unstamped.pushed.is_empty());

    let record = run(&mut fake(), json!({}), "brief");
    let review = &record["reviews"][0];
    assert_eq!(review["verdict"], "ACCEPT");
    assert_eq!(
        review["head_acceptance"]["fast_checks"],
        record["fast_checks"]
    );
    assert_eq!(review["head_acceptance"]["head"], record["final_head"]);
}

/// Stale acceptance and checks-only receipts confer no authority on a deferred head.
#[test]
fn deferred_green_head_cannot_publish() {
    let mut writer = fake();
    let mut saved = run(&mut writer, json!({}), "brief");
    saved["review_status"] = json!("deferred_to_batch_seat");
    saved["review_deferred_head"] = json!("final-head");
    saved["writer_checks_only"] = json!({"head":"final-head"});
    saved["push_pending"] = json!("final-head");
    let saved: Value = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
    writer.pushed.clear();
    let refused = run_resume(&mut writer, saved.clone(), "same-session", "retry push");
    assert_eq!(refused["exit_code"], 7, "{refused:#}");
    assert!(writer.pushed.is_empty());

    use pg_worker_core::batch_steps::{ReviewRouteCause, ReviewRouteKind, ReviewRouteStage};
    let mut parked = saved;
    super::review_record::record_deferral(
        &mut parked,
        "final-head",
        &ReviewRouteCause::new(
            ReviewRouteKind::Policy,
            ReviewRouteStage::SplitDispatch,
            "required_review_family_unavailable",
        ),
    );
    assert_eq!(
        parked["review_status"], "deferred_to_batch_seat",
        "{parked:#}"
    );
    assert!(parked["push_pending"].is_null());
    assert!(parked["review"].is_null());
    assert!(parked["reviews"][0]["head_acceptance"].is_null());
    assert!(writer.pushed.is_empty());

    let reviewed = run_recheck(&mut writer, parked);
    assert_eq!(reviewed["review"]["verdict"], "ACCEPT", "{reviewed:#}");
    assert!(reviewed["review_deferred_head"].is_null());
    assert_eq!(writer.pushed, ["final-head"]);
}

/// Rechecking an accepted head replaces the queued authority for that head.
#[test]
fn review_fix_recheck_discards_same_head_publication_intent() {
    let mut writer = fake();
    let mut saved = run(&mut writer, json!({}), "brief");
    saved["push_pending"] = json!("final-head");
    saved["push_publication_request"] = json!({"head":"final-head", "retry":true});
    saved["push_publication"] = json!({
        "authority":{"head":"final-head","target":"refs/heads/lane/fixture","session":"same-session"},
        "pending":{"entered_git":true},
    });
    let reviewed = run_recheck(&mut writer, saved);
    assert_eq!(reviewed["exit_code"], 0, "{reviewed}");
    assert!(reviewed["push_publication"].is_null(), "{reviewed}");
    assert_eq!(reviewed["admitted_push_ref"], "refs/heads/lane/fixture");
}

/// Acceptance releases the writer slot and keeps the exact session and checkout for a fix.
#[test]
fn accepted_batch_releases_capacity_and_preserves_its_resume_identity() {
    let checkout = tempfile::tempdir().unwrap();
    let mut driver = fake();
    let record = run(&mut driver, json!({"cwd": checkout.path()}), "brief");

    assert_eq!(record["status"], "completed");
    assert!(record["ended"].is_number());
    assert!(pg_worker_core::run_finished(&record).unwrap());
    assert_eq!(driver.calls, [None]);
    let acceptance = &record["reviews"][0]["head_acceptance"];
    assert_eq!(acceptance["head"], record["final_head"]);
    assert_eq!(acceptance["writer"]["session_id"], "same-session");
    assert_eq!(acceptance["writer"]["cwd"], json!(checkout.path()));

    let session = acceptance["writer"]["session_id"].as_str().unwrap();
    let resumed = run_resume(&mut driver, record.clone(), session, "fix a landing issue");
    assert_eq!(driver.calls, [None, Some("same-session".into())]);
    assert_eq!(resumed["cwd"], record["cwd"]);
    assert_eq!(resumed["final_head"], "final-head-2");
    assert_eq!(resumed["reviews"][0]["head_acceptance"], *acceptance);
}

/// A host cache refusal leaves the accepted head eligible for push-only resume.
#[test]
fn accepted_head_retries_host_cargo_preflight_without_a_writer_or_review() {
    let mut driver = Fake {
        push_failures: 1,
        push_error: Some(concat!(
            "command failed (exit status: 1):\n",
            "  pg-policy build: cargo lease unavailable: OSError: [Errno 30] ",
            "Read-only file system: '/readonly/plangraph/cargo-target.plangraph-lock'\n",
            "error: failed to push some refs"
        )),
        ..fake()
    };
    let blocked = run(&mut driver, json!({}), "brief");
    assert_eq!(blocked["push_pending"], "final-head", "{blocked}");
    assert_eq!(driver.calls, [None]);
    assert_eq!(driver.reviews.len(), 1);

    let mut stale = blocked.clone();
    stale["push_pending"] = json!("other-head");
    let refused = run_resume(&mut driver, stale, "same-session", "retry");
    assert_eq!(refused["status"], "failed", "{refused}");
    assert_eq!(driver.pushed, ["final-head"]);
    assert_eq!(driver.calls, [None]);

    let done = run_resume(&mut driver, blocked, "same-session", "retry");
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(done["pushed"], "refs/heads/lane/fixture");
    assert!(done["push_pending"].is_null());
    assert_eq!(driver.pushed, ["final-head", "final-head"]);
    assert_eq!(driver.calls, [None]);
    assert_eq!(driver.reviews.len(), 1);
}

/// Recover a legacy marker only with exact checks and seats for the admitted writer.
#[test]
fn follow_up_push_retry_recovers_a_legacy_seated_head() {
    let mut driver = Fake {
        push_failures: 1,
        push_error: Some("cargo push preflight: fixture lease held"),
        ..fake()
    };
    let mut blocked = run(&mut driver, json!({"cwd":"/fixture/worktree"}), "brief");
    assert_eq!(blocked["push_pending"], "final-head");
    blocked["review_status"] = json!(REVIEW_DEFERRED);
    blocked["reviews"][0]["head_acceptance"]["fast_checks"] = blocked["fast_checks"].clone();

    for changed in ["receipt", "seat", "session", "deferred", "checks-only"] {
        let mut unproven = blocked.clone();
        match changed {
            "receipt" => unproven["reviews"][0]["head_acceptance"] = Value::Null,
            "seat" => unproven["reviews"][0]["head_acceptance"]["seat_runs"] = json!([""]),
            "session" => {
                unproven["reviews"][0]["head_acceptance"]["writer"]["session_id"] =
                    json!("another-session")
            }
            "deferred" => unproven["review_deferred_head"] = json!("final-head"),
            "checks-only" => unproven["writer_checks_only"] = json!({"head":"final-head"}),
            _ => unreachable!(),
        }
        clear_ended(&mut unproven, RESUME_REOPEN_FIELDS);
        let refused = run_resume(&mut driver, unproven, "same-session", "retry");
        assert_eq!(refused["status"], "failed", "{changed}: {refused}");
        assert_eq!(driver.pushed, ["final-head"]);
    }

    let resumed = run_resume(&mut driver, blocked, "same-session", "retry");
    assert_eq!(resumed["status"], "completed", "{resumed}");
    assert!(resumed["review_status"].is_null());
    assert_eq!(resumed["pushed"], "refs/heads/lane/fixture");
    assert_eq!(driver.calls, [None]);
    assert_eq!(driver.reviews.len(), 1);
}

/// Observing the exact ref update after a lost reply leaves no push for a retry.
#[test]
#[cfg(unix)]
fn accepted_head_push_hooks_once() {
    crate::native_writer_host::check_host_publication_retry();
}

/// Reopening an accepted request preserves it through a missing stamp and another cap refusal.
#[test]
fn saved_push_retry_requires_the_stamp_and_preserves_the_accepted_head() {
    let mut driver = Fake {
        push_failures: 2,
        push_error: Some("protected push refused:\n  cargo_target_cap: fixture cache is full"),
        ..fake()
    };
    let blocked = run(&mut driver, json!({}), "brief");
    assert_eq!(blocked["push_pending"], "final-head", "{blocked}");
    let review = blocked["review"].clone();

    let stamps = std::mem::take(&mut driver.stamped);
    let unstamped = run(&mut driver, blocked, "retry");
    assert_eq!(unstamped["status"], "failed", "{unstamped}");
    assert_eq!(unstamped["push_pending"], "final-head");
    assert!(unstamped["reason"]
        .as_str()
        .unwrap()
        .contains("green stamp"));
    assert_eq!(driver.pushed, ["final-head"]);

    driver.stamped = stamps;
    let still_blocked = run(&mut driver, unstamped, "retry");
    assert_eq!(
        still_blocked["push_pending"], "final-head",
        "{still_blocked}"
    );
    assert_eq!(still_blocked["review"], review);
    assert_eq!(still_blocked["push_failures"].as_array().unwrap().len(), 2);
    assert!(still_blocked["reason"]
        .as_str()
        .unwrap()
        .contains("cargo_target_cap"));

    let done = run(&mut driver, still_blocked, "retry");
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(done["pushed"], "refs/heads/lane/fixture");
    assert_eq!(done["review"], review);
    assert!(done["push_pending"].is_null());
    assert_eq!(driver.pushed, ["final-head"; 3]);
    assert_eq!(driver.calls, [None]);
    assert_eq!(driver.reviews.len(), 1);
}

#[test]
fn push_gate_fix_turn_without_new_commit_keeps_the_refusal() {
    let mut driver = Fake {
        push_failures: 1,
        head_script: vec!["base", "final-head"],
        ..fake()
    };

    let record = run(&mut driver, json!({}), "brief");

    assert_eq!(record["status"], "failed", "{record}");
    assert_eq!(driver.pushed, ["final-head"]);
    assert_eq!(driver.reviews.len(), 1);
    assert_eq!(record["resumes"], 1);
    let reason = record["reason"].as_str().unwrap();
    assert!(reason.contains("no_commit"));
    assert!(reason.contains("pre-push: fixture scrub hit"));
}

#[test]
fn push_gate_fix_turn_reviews_and_pushes_the_new_commit() {
    let mut driver = Fake {
        push_failures: 1,
        ..fake()
    };

    let record = run(&mut driver, json!({}), "brief");

    assert_eq!(record["status"], "completed", "{record}");
    assert_eq!(driver.calls, [None, Some("same-session".into())]);
    assert!(driver.prompts[1].contains("pre-push: fixture scrub hit"));
    assert_eq!(driver.pushed, ["final-head", "final-head-2"]);
    assert_eq!(driver.stamped, driver.pushed);
    assert_eq!(record["review"]["head"], "final-head-2");
    assert_eq!(record["pushed"], "refs/heads/lane/fixture");
    assert_eq!(
        record["push_failures"][0]["output"],
        "pre-push: fixture scrub hit"
    );
}

#[test]
fn push_gate_fix_turn_stops_with_gate_output_when_the_budget_is_exhausted() {
    let mut driver = Fake {
        push_failures: 99,
        ..fake()
    };

    let record = run(&mut driver, json!({}), "brief");

    assert_eq!(driver.pushed.len(), 3);
    assert_eq!(record["status"], "failed");
    assert_eq!(record["exit_code"], 7);
    assert!(record["reason"]
        .as_str()
        .unwrap()
        .contains("pre-push: fixture scrub hit"));
    assert_eq!(record["push_failures"].as_array().unwrap().len(), 3);
    assert_eq!(record["final_head"], "final-head-3");
    assert!(record["pushed"].is_null());
}

/// An explicit reopen retains incident history and gives the new attempt a fresh budget.
#[test]
fn reopening_preserves_push_refusals_and_resets_the_retry_budget() {
    let mut record = json!({});
    for _ in 0..3 {
        push_failure(&mut record, "old", "refused");
    }
    clear_ended(&mut record, RESUME_REOPEN_FIELDS);
    assert_eq!(record["push_failures"].as_array().unwrap().len(), 3);
    assert_eq!(push_failure(&mut record, "new", "refused again"), 1);
    assert_eq!(record["push_failures"].as_array().unwrap().len(), 4);
}
