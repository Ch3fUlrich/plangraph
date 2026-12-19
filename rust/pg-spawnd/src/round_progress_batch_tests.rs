use super::*;
use pg_worker_core::run::record::Status;

const PR: &str = "https://forge/p/1";

/// A delivered replan starts the file comparison at the next review round.
#[test]
fn alpha_regression_acknowledged_replan_resets_high_file_churn() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let args = card("p:A", json!({"pr":PR, "round_cause":REVIEW}));
    for (index, blockers) in [8, 4, 2].into_iter().enumerate() {
        let fields = json!({"writer_round":index+1,"batch_key":"p:BATCH","round_pr":PR,
            "round_cause":REVIEW,"native_round":true,"round_blockers":blockers,
            "round_high_files":["src/fixture.rs"]});
        save_run(
            state,
            &format!("run-churn{index}"),
            "p:A",
            &fields,
            Status::Completed,
        );
    }
    let stopped = admit(state, &args).err().unwrap();
    assert!(stopped
        .into_error_data()
        .message
        .starts_with(HIGH_FILE_CHURN));
    crate::round_replan::enqueue_stall(state, "p:BATCH", "p:A", PR, 1, "no_progress")
        .ok()
        .unwrap();
    let job = std::fs::read_dir(state.join("replans"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    let mut saved = read_json(&job).ok().unwrap();
    saved["plan"] = json!({"slices":[]});
    saved["report"] = json!("sent");
    std::fs::write(job, saved.to_string()).unwrap();
    let admitted = admit(state, &args)
        .map_err(|error| error.into_error_data().message)
        .unwrap();
    assert_eq!(admitted.fields["round_progress_since"], 3);
}

fn card(item: &str, fields: Value) -> Args {
    let mut fields = fields.as_object().unwrap().clone();
    fields.insert("item_key".into(), json!(item));
    fields.insert("batch_key".into(), json!("p:BATCH"));
    json!({"card": fields}).as_object().unwrap().clone()
}

fn save_run(state: &Path, id: &str, item: &str, fields: &Value, status: Status) {
    let mut record = fields.clone();
    record["role"] = json!("implement");
    record["item_key"] = json!(item);
    crate::runs::create(state, id, "fixture", record, status)
        .ok()
        .unwrap();
}

#[test]
fn an_initial_batch_holds_all_members_and_does_not_consume_fix_round_one() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let initial = admit(state, &card("p:A", json!({}))).ok().unwrap();
    assert_eq!(initial.fields["round_cause"], "initial");
    assert!(initial.fields["writer_round"].is_null());
    save_run(
        state,
        "run-initial",
        "p:A",
        &initial.fields,
        Status::Running,
    );
    drop(initial);
    let fix = card("p:B", json!({"round_cause":"red_ci","failing_checks":5}));
    assert!(admit(state, &fix)
        .err()
        .unwrap()
        .into_error_data()
        .message
        .starts_with("round_in_flight"));
    let path = state.join("runs/run-initial/record.json");
    let mut record = read_json(&path).ok().unwrap();
    record["status"] = json!("completed");
    std::fs::write(path, record.to_string()).unwrap();
    let first_fix = admit(state, &fix).ok().unwrap();
    assert_eq!(first_fix.fields["writer_round"], 1);
    assert_eq!(first_fix.fields["round_cause"], "red_ci");
    assert_eq!(first_fix.fields["batch_key"], "p:BATCH");
}

#[test]
fn production_typed_batch_input_needs_no_explicit_initial_cause() {
    let dir = tempfile::tempdir().unwrap();
    let prompt = include_str!("../tests/fixtures/feeder-batch-input.txt");
    let seed = pg_spawnd::batch_writer_brief::typed_keys(prompt)
        .unwrap()
        .unwrap();
    let args = json!({"prompt":prompt,"card":{"item_key":seed[0]}});
    let run = admit(dir.path(), args.as_object().unwrap()).ok().unwrap();
    assert_eq!(run.fields["batch_key"], seed[0]);
    assert_eq!(run.fields["round_cause"], "initial");
    assert!(run.fields["writer_round"].is_null());
}

#[test]
fn the_saved_replan_holds_a_retry_with_fewer_failing_checks_until_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let mut args = card(
        "p:A",
        json!({"pr":PR,"round_cause":"fast_check","failing_checks":5}),
    );
    for i in 1..=3 {
        let admitted = admit(state, &args).ok().unwrap();
        assert_eq!(admitted.fields["writer_round"], i);
        save_run(
            state,
            &format!("run-fix{i}"),
            "p:A",
            &admitted.fields,
            Status::Completed,
        );
    }
    let stopped = admit(state, &args)
        .err()
        .expect("three equal rounds must stop");
    assert!(stopped
        .into_error_data()
        .message
        .starts_with("round_replan_pending"));
    args["card"]["failing_checks"] = json!(2);
    args["card"]["item_key"] = json!("p:B");
    let stopped = admit(state, &args)
        .err()
        .expect("a lower count must wait for the report");
    assert!(stopped
        .into_error_data()
        .message
        .starts_with("round_replan_pending"));
    let job = std::fs::read_dir(state.join("replans"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    let mut saved = read_json(&job).ok().unwrap();
    saved["report"] = json!("sending");
    std::fs::write(&job, saved.to_string()).unwrap();
    assert!(admit(state, &args).is_err());
    saved["plan"] = json!({"slices":[]});
    saved["report"] = json!("sent");
    std::fs::write(job, saved.to_string()).unwrap();
    let resumed = admit(state, &args).ok().unwrap();
    assert_eq!(resumed.fields["writer_round"], 4);
    assert_eq!(resumed.fields["round_escalation"], 1);
}

#[test]
fn a_review_snapshot_is_validated_against_the_member_that_earned_it() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let source = state.join("verdict.json");
    std::fs::write(
        &source,
        json!({"writer_run_id":"run-reviewfix","item_key":"p:A",
        "pr":null,"verdict":"REQUEST_CHANGES","findings":[]})
        .to_string(),
    )
    .unwrap();
    let a = card(
        "p:A",
        json!({"round_cause":"review_finding","round_verdict_file":source}),
    );
    let admitted = admit(state, &a).ok().unwrap();
    save_run(
        state,
        "run-reviewfix",
        "p:A",
        &admitted.fields,
        Status::Completed,
    );
    drop(admitted);
    let b = card(
        "p:B",
        json!({"pr":PR,"round_cause":"rebase_main","failing_checks":1}),
    );
    assert_eq!(admit(state, &b).ok().unwrap().fields["writer_round"], 2);
}

/// A synthetic round with missing parent identity must produce a typed refusal.
#[test]
fn alpha_regression_malformed_native_round_returns_invalid_history() {
    let state = tempfile::tempdir().unwrap();
    let path = state.path().join("runs/run-native/record.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, json!({"run_kind":"native-codex","batch_key":"p:BATCH",
        "role":"implement","status":"completed","ended":3,
        "native_fix_rounds":[{"writer_round":1,"round_cause":"review_finding","round_blockers":2}]
    }).to_string()).unwrap();
    let error = admit(state.path(), &card("p:A", json!({}))).err().unwrap();
    assert!(error
        .into_error_data()
        .message
        .starts_with("round_history_invalid"));
}

/// A continued writer gets the shared round baseline without copying the old rows.
#[test]
fn alpha_regression_native_continuation_reuses_the_shared_round_count() {
    let state = tempfile::tempdir().unwrap();
    let args = card("p:A", json!({}));
    for (index, count) in [8, 4].into_iter().enumerate() {
        save_run(
            state.path(),
            &format!("run-{index}"),
            "p:A",
            &json!({
                "writer_round":index+1, "batch_key":"p:BATCH","round_cause":REVIEW,
                "native_round":true,"round_blockers":count,"round_high_files":["src/fixture.rs"]
            }),
            Status::Completed,
        );
    }
    let admission = admit_continuation(state.path(), &args).ok().unwrap();
    assert!(admission.fields["writer_round"].is_null());
    assert_eq!(admission.fields["previous_writer_round"], 2);
    assert_eq!(
        admission.fields["previous_confirmed_blockers"],
        json!([8, 4])
    );
    assert_eq!(
        admission.fields["previous_review_high_files"],
        json!([["src/fixture.rs"], ["src/fixture.rs"]])
    );
}
