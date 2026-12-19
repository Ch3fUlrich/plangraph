use super::*;
use serde_json::json;
use std::fs;

/// Consult Keeper for the same keys the local guard found free, and report its refusal.
#[test]
fn keeper_checks_free_keys_only_after_local_admission() {
    let state = tempfile::tempdir().unwrap();
    let args = json!({"prompt":"### demo:FREE | fixture\n", "card":{}});
    let args = args.as_object().unwrap();
    let result = admit_with(
        state.path(),
        args,
        Some("demo:EXTRA".into()),
        |keys, _, _| {
            assert_eq!(keys, ["demo:FREE", "demo:EXTRA"]);
            Err(pg_spawnd::lane_guard::Refusal {
                code: "keeper_lanes_unknown",
                message: "keeper_lanes_unknown: fixture unavailable".into(),
            })
        },
    );
    let error = result.unwrap_err().into_error_data();
    assert_eq!(error.data.unwrap()["reason"], "keeper_lanes_unknown");

    let run = state.path().join("runs/run-held");
    fs::create_dir_all(&run).unwrap();
    fs::write(
        run.join("record.json"),
        json!({"run_id":"run-held","status":"running","role":"implement","item_key":"demo:FREE"})
            .to_string(),
    )
    .unwrap();
    let result = admit_with(state.path(), args, None, |_, _, _| {
        panic!("local collision must stop before consulting Keeper")
    });
    let error = result.unwrap_err().into_error_data();
    assert_eq!(error.data.unwrap()["reason"], "lane_collision");
}

#[test]
fn matching_push_destination_does_not_authorize_a_legacy_held_lane() {
    let state = tempfile::tempdir().unwrap();
    let branch = "refs/heads/lane/fixture";
    let prompt = include_str!("../tests/fixtures/feeder-batch-input.txt");
    let members = pg_spawnd::batch_writer_brief::typed_keys(prompt)
        .unwrap()
        .unwrap();
    let run = state.path().join("runs/run-legacy");
    fs::create_dir_all(&run).unwrap();
    let record = run.join("record.json");
    let saved = json!({"status":"unknown", "role":"implement", "item_key":members[0],
        "push_ref":branch})
    .to_string();
    fs::write(&record, &saved).unwrap();

    let cli = ["--state".into(), state.path().to_str().unwrap().into()];
    let card = json!({"push_ref":branch, "lane_override_reason":"previously held branch",
        "lane_admitted":true, "item_keys":[]});
    let admit = |prompt| {
        let request = json!({"prompt":prompt, "card":card}).to_string();
        let mut out = Vec::new();
        execute_with(&cli, request.as_bytes(), &mut out, admit_fixture)?;
        Ok::<Value, String>(serde_json::from_slice(&out).unwrap())
    };
    let error = admit(prompt).unwrap_err();
    assert!(error.starts_with(&format!(
        "lane_collision: {} is held by live lane run-legacy",
        members[0]
    )));
    let free = admit("### demo:FREE | fixture\n").unwrap();
    assert!(free["item_keys"]
        .as_array()
        .unwrap()
        .contains(&json!("demo:FREE")));
    let args = json!({"card":{"item_key":"demo:FREE"}});
    assert!(crate::round_progress::admit(state.path(), args.as_object().unwrap()).is_ok());
    assert_eq!(fs::read_to_string(record).unwrap(), saved);
    assert_eq!(fs::read_dir(state.path().join("runs")).unwrap().count(), 1);
}

#[test]
fn native_submit_requires_and_keeps_an_explicit_keeper_lane_override() {
    let state = tempfile::tempdir().unwrap();
    let args = |card| json!({"prompt":"### demo:ONE | fixture", "card":card});
    let admit = |args: Value| {
        admit_with(
            state.path(),
            args.as_object().unwrap(),
            None,
            |_, _, reason| {
                if reason == Some("approved parallel repair") {
                    return Ok(true);
                }
                Err(pg_spawnd::lane_guard::Refusal {
                    code: "lane_collision",
                    message: "lane_collision: demo:ONE is held by live lane lane/held".into(),
                })
            },
        )
    };
    let unapproved = args(json!({"lane_override":"forged reason"}));
    let error = admit(unapproved).unwrap_err().into_error_data();
    assert!(error.message.contains("live lane lane/held"));
    let blank = args(json!({"lane_override_reason":"  "}));
    let error = admit(blank).unwrap_err().into_error_data();
    assert!(error
        .message
        .contains("requires a nonblank single-line reason"));
    let approved = args(json!({"lane_override_reason":"approved parallel repair"}));
    let admitted = admit(approved).unwrap_or_else(|error| {
        panic!("override was refused: {}", error.into_error_data().message);
    });
    let mut record = json!({});
    pg_spawnd::lane_guard::publish_marker(&json!(admitted), &mut record);
    assert_eq!(record["lane_override"], "approved parallel repair");
}

/// A native card cannot share a push ref or any item with an active writer on another host.
#[test]
fn duplicate_batch_refuses_live_queued_and_starting_native_runs() {
    let state = tempfile::tempdir().unwrap();
    let run = state.path().join("runs/run-existing");
    fs::create_dir_all(&run).unwrap();
    for status in ["running", "queued", "starting"] {
        fs::write(
            run.join("record.json"),
            json!({
                "run_id":"run-existing", "run_kind":"native-codex",
                "role":"implement", "host":"fixture-worker", "overflow_remote":true,
                "status":status, "push_ref":"refs/heads/lane/shared",
                "item_keys":["demo:FIRST","demo:SHARED"]
            })
            .to_string(),
        )
        .unwrap();
        for card in [
            json!({"push_ref":"refs/heads/lane/shared","item_keys":["demo:OTHER"]}),
            json!({"push_ref":"refs/heads/lane/other","item_keys":["demo:SHARED"]}),
        ] {
            let args = json!({"card":card,"prompt":"fixture"});
            let error = admit_fixture(state.path(), args.as_object().unwrap())
                .unwrap_err()
                .into_error_data();
            assert_eq!(error.message, "duplicate_batch: run-existing");
            assert_eq!(error.data.unwrap()["reason"], "duplicate_batch");
        }
    }
}

/// Reject an unrecognized item statement before consulting live lanes or Keeper.
#[test]
fn native_launch_requires_admitted_items() {
    let state = tempfile::tempdir().unwrap();
    let args = json!({"prompt":"Item: demo:ONE", "card":{}});
    let err = admit_fixture(state.path(), args.as_object().unwrap())
        .unwrap_err()
        .into_error_data();
    assert_eq!(err.data.unwrap()["reason"], "no_admitted_item");
    assert!(err
        .message
        .contains("no admitted item: use Plan item: <key> lines"));
}

/// Card membership supplies the full assignment without duplicating it in the brief.
#[test]
fn native_launch_admits_all_card_items() {
    let state = tempfile::tempdir().unwrap();
    let args = json!({"prompt":"Implement the assigned items.", "card":{
        "item_keys":["demo:ONE","demo:TWO"]
    }});
    let admitted = admit_fixture(state.path(), args.as_object().unwrap())
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    assert_eq!(
        admitted["card"]["item_keys"],
        json!(["demo:ONE", "demo:TWO"])
    );
}

/// A live run reserves its explicit review directory independently of item ownership.
#[test]
fn native_launch_refuses_live_review_directory() {
    let state = tempfile::tempdir().unwrap();
    let reviews = state.path().join("reviews");
    let run = state.path().join("runs/run-held");
    fs::create_dir_all(&run).unwrap();
    let saved = json!({"run_id":"run-held","status":"running","role":"implement",
        "item_key":"demo:OTHER","review_dir":reviews});
    fs::write(run.join("record.json"), saved.to_string()).unwrap();
    let args = json!({"prompt":"Plan item: demo:ONE", "card":{
        "review_dir":state.path().join("./reviews")
    }});
    let err = admit_fixture(state.path(), args.as_object().unwrap())
        .unwrap_err()
        .into_error_data();
    assert_eq!(err.data.unwrap()["reason"], "review_dir_in_use");
    assert!(err.message.contains("is used by live run run-held"));
    fs::write(
        run.join("record.json"),
        json!({ "status":"completed","role":"implement",
        "review_dir":reviews })
        .to_string(),
    )
    .unwrap();
    assert!(admit_fixture(state.path(), args.as_object().unwrap()).is_ok());
}
