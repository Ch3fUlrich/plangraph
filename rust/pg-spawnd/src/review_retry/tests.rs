//! Review retry ordering, attempt ownership and reservation tests.

use super::*;
use pg_worker_core::run::record::new_run_id;

#[test]
fn retries_admit_a_deferred_mimo_after_the_last_non_mimo_attempt() {
    let state = tempfile::tempdir().unwrap();
    let first = json!({"id":"primary"});
    let mimo = json!({"id":"mimo","model":"mimo-v2.6-pro"});
    let last = json!({"id":"last"});
    let policy = json!({"legs":{"mimo":1},"queue_wait_seconds":0.0});
    // A held reservation lets the real dispatcher record its choice without launching a seat.
    let _held = crate::seat_admission::reserve_now(state.path(), &mimo, &policy)
        .ok()
        .flatten()
        .unwrap();
    let mut record = runs::create(
        state.path(),
        &new_run_id(),
        "fixture",
        json!({
            "role":"review","cwd":state.path(),
            "plan":{"first_leg":first,"legs":[first,mimo,last],"seat_admission":policy},
            "attempts":[{"leg":first,"status":"failed"},{"leg":last,"status":"failed"}],
        }),
        Status::Failed,
    )
    .ok()
    .unwrap();
    assert!(next(&mut record, Args::new(), &last, 2, None, &mut None).is_none());
    let record = record.to_value();
    assert_eq!(record["attempts"][2]["leg"]["id"], "mimo");
    assert_eq!(record["attempts"][2]["status"], "skipped");
}

#[test]
fn fixround_transport_retry_budget_counts_only_launches_on_this_leg() {
    let mut attempts = json!([
        {"leg":{"id":"other"},"status":"failed"},
        {"leg":{"id":"current"},"status":"skipped"},
        {"leg":{"id":"current"},"status":"failed"},
    ]);
    for wait in [Some(1), Some(2), Some(4), None] {
        assert_eq!(
            transport_retry_delay(Some(&attempts), &json!("current")).map(|delay| delay.as_secs()),
            wait
        );
        attempts
            .as_array_mut()
            .unwrap()
            .push(json!({"leg":{"id":"current"},"status":"failed"}));
    }
}

#[test]
fn fixround_missing_verdict_applies_only_to_review_runs() {
    let state = tempfile::tempdir().unwrap();
    let leg = json!({"id":"fixture","harness":"opencode"});
    for (role, review) in [("implement", false), ("research", false), ("review", true)] {
        let mut record = runs::create(
            state.path(),
            &new_run_id(),
            "fixture",
            json!({"role":role,"cwd":state.path(),"exit_code":0,
                "attempts":[{"leg":leg,"status":"running"}]}),
            Status::Running,
        )
        .ok()
        .unwrap();
        let finish = hook_with_group(
            Args::new(),
            leg.clone(),
            1,
            None,
            BTreeSet::new(),
            None,
            None,
        );
        assert!(finish.run(&mut record, Status::Completed).is_none());
        assert_eq!(
            record.status(),
            Some(if review {
                Status::Failed
            } else {
                Status::Running
            }),
            "{role}"
        );
        assert_eq!(
            record.get("exit_code"),
            Some(&json!(if review { 6 } else { 0 }))
        );
        assert_eq!(
            record.get("chosen_leg"),
            Some(if review { &Value::Null } else { &leg })
        );
    }
}

#[test]
fn non_cli_fallthrough_clears_previous_diff_binding() {
    let state = tempfile::tempdir().unwrap();
    let run_id = new_run_id();
    let base = "a".repeat(40);
    let head = "b".repeat(40);
    let previous =
        json!({"id":"agy-gemini-4-hydrogen-high","harness":"agy","model":"gemini-4-hydrogen-high"});
    let leg = json!({"id":"fixture-fallback","harness":"opencode"});
    let mut record = runs::create(
        state.path(),
        &run_id,
        "fixture",
        json!({
            "role":"review",
            "cwd":state.path(),
            "head_sha":head,
            "review_base":base,
            "review_binding":{"base_sha":base,"head_sha":head,"diff_sha256":"c".repeat(64)},
            "attempts":[{"leg":previous,"status":"failed","skip_reason":"quota"}],
        }),
        Status::Failed,
    )
    .ok()
    .unwrap();
    let args = json!({"role":"review","card":{}});
    let args = args.as_object().unwrap().clone();
    let mut launch = crate::launch::LaunchSpec {
        max_request_tokens: None,
        split_inline_diff: false,
        argv: vec!["opencode".into()],
        cwd: state.path().into(),
        env: Default::default(),
        stdin: Some("review".into()),
        prompt: Some("review".into()),
        events: None,
        warnings: None,
    };
    let review = crate::prompt::prepare_launch(&args, &leg, &mut launch, false)
        .ok()
        .unwrap();
    assert!(review.is_none());
    assert!(advance(
        &mut record,
        args,
        &previous,
        1,
        leg.clone(),
        (new_job_id(), launch, review, None),
        None,
        None,
        &mut None,
    )
    .is_ok());
    let saved = crate::records::read_record(state.path(), &json!(run_id))
        .ok()
        .unwrap();
    assert_eq!(saved["attempts"][1]["leg"], leg);
    assert_eq!(saved["head_sha"], head);
    assert!(saved["review_binding"].is_null());
    assert!(saved["review_base"].is_null());
}

/// A retry into a leg that has no free seat skips that leg and starts nothing there.
#[test]
fn a_retry_into_a_saturated_leg_is_skipped_and_a_free_leg_keeps_its_slot_on_the_record() {
    let state = tempfile::tempdir().unwrap();
    let hydrogen =
        json!({"id":"agy-gemini-4-hydrogen-high","harness":"agy","model":"gemini-4-hydrogen-high"});
    let weak = json!({"id":"opencode-go-deepseek-v4-flash","harness":"opencode"});
    let policy = json!({"legs":{"agy-gemini-4-hydrogen-high":1},"queue_wait_seconds":900.0});
    // Another seat holds the one hydrogen slot.
    let held = crate::seat_admission::reserve_now(state.path(), &hydrogen, &policy)
        .ok()
        .unwrap()
        .unwrap();
    let run_id = new_run_id();
    let mut record = runs::create(
        state.path(),
        &run_id,
        "fixture",
        json!({
            "role":"review","cwd":state.path(),
            "plan":{"first_leg":weak,"legs":[weak,hydrogen],"seat_admission":policy},
            "attempts":[{"leg":weak,"status":"failed","skip_reason":"quota"}],
        }),
        Status::Failed,
    )
    .ok()
    .unwrap();
    let args = json!({"role":"review","card":{}})
        .as_object()
        .unwrap()
        .clone();
    assert!(next(&mut record, args, &weak, 1, None, &mut None).is_none());
    let saved = record.to_value();
    let skipped = &saved["attempts"][1];
    assert_eq!(skipped["leg"]["id"], "agy-gemini-4-hydrogen-high");
    assert_eq!(skipped["status"], "skipped");
    assert!(skipped["skip_reason"]
        .as_str()
        .unwrap()
        .starts_with("seat_queue_timeout:"));
    // The occupant still holds its slot: the refused retry took none.
    drop(held);
    assert!(
        crate::seat_admission::reserve_now(state.path(), &hydrogen, &policy)
            .ok()
            .unwrap()
            .is_some()
    );
}

/// Runs `advance` into a leg bounded to one seat, holding that seat; `break_save` makes the save fail.
fn advance_with_slot(break_save: bool) -> (tempfile::TempDir, Value, bool) {
    let state = tempfile::tempdir().unwrap();
    let run_id = new_run_id();
    let previous = json!({"id":"first","harness":"opencode"});
    let leg = json!({"id":"fixture-fallback","harness":"opencode"});
    let policy = json!({"legs":{"fixture-fallback":1},"queue_wait_seconds":0.0});
    let mut record = runs::create(
        state.path(),
        &run_id,
        "fixture",
        json!({"role":"review","cwd":state.path(),
            "plan":{"first_leg":previous,"legs":[previous,leg],"seat_admission":policy},
            "attempts":[{"leg":previous,"status":"failed","skip_reason":"quota"}]}),
        Status::Failed,
    )
    .ok()
    .unwrap();
    let args = json!({"role":"review","card":{}})
        .as_object()
        .unwrap()
        .clone();
    let mut launch = crate::launch::LaunchSpec {
        max_request_tokens: None,
        split_inline_diff: false,
        argv: vec!["opencode".into()],
        cwd: state.path().into(),
        env: Default::default(),
        stdin: Some("review".into()),
        prompt: Some("review".into()),
        events: None,
        warnings: None,
    };
    let review = crate::prompt::prepare_launch(&args, &leg, &mut launch, false)
        .ok()
        .unwrap();
    let slot = crate::seat_admission::reserve_now(state.path(), &leg, &policy)
        .ok()
        .unwrap();
    let slot_file = state
        .path()
        .join("seat-slots/fixture-fallback")
        .join(slot.as_ref().unwrap().token());
    if break_save {
        // A non-empty directory where the record file goes: the atomic save cannot replace it.
        let file = record.path().to_owned();
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir_all(file.join("blocker")).unwrap();
    }
    let advanced = advance(
        &mut record,
        args,
        &previous,
        1,
        leg.clone(),
        (new_job_id(), launch, review, None),
        None,
        slot,
        &mut None,
    )
    .is_ok();
    let held = slot_file.exists();
    (state, json!(held), advanced)
}

#[test]
fn a_saved_retry_keeps_its_slot_and_a_failed_save_frees_it() {
    let (_state, held, advanced) = advance_with_slot(false);
    assert!(advanced);
    assert_eq!(held, json!(true), "the saved record holds the slot");
    let (_state, held, advanced) = advance_with_slot(true);
    assert!(!advanced, "the save failed");
    assert_eq!(
        held,
        json!(false),
        "a failed save must not leave the slot occupied"
    );
}
