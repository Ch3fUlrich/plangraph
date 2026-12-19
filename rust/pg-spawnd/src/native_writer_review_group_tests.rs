use super::*;
use crate::native_writer::record_review;

/// Keep the joined receipt requirement when a late review reloads its saved seat group.
#[test]
fn native_writer_reload_preserves_join_requirement_and_refuses_standalone_verdict() {
    let state = tempfile::tempdir().unwrap();
    let head = "a".repeat(40);
    let run_id = pg_worker_core::run::record::new_run_id();
    let record = crate::runs::create(
        state.path(),
        &run_id,
        "fixture",
        json!({"role":"review","head_sha":head,"exit_code":0}),
        pg_worker_core::run::record::Status::Completed,
    )
    .map_err(|error| error.into_error_data().message)
    .unwrap();
    let group_id = format!("seats-{}", "b".repeat(32));
    crate::review_split::save_seat_group(
        state.path(),
        &json!({"seat_group":group_id,"seats":[record.to_value()],"joined_review_required":true}),
    )
    .map_err(|error| error.into_error_data().message)
    .unwrap();

    let saved = json!({"seat_group":group_id,"seats":[{"run_id":run_id}]});
    let deadline = pg_worker_core::run::finalize::now() + 60.0;
    let reloaded = reload(
        state.path(),
        &saved,
        &head,
        &crate::test_python::command,
        deadline,
    )
    .unwrap();
    assert_eq!(reloaded["joined_review_required"], true);
    assert_eq!(
        verdict(state.path(), &reloaded, &head, &[], &[], None).unwrap_err(),
        "review seat group did not return complete coverage"
    );
}

#[test]
fn fixround_no_review_group_is_not_a_writer_approval() {
    let state = tempfile::tempdir().unwrap();
    let head = "a".repeat(40);
    let group = json!({"verdict":"NOREVIEW","manifest":{},"seats":[]});
    let result = verdict(state.path(), &group, &head, &[], &[], None).unwrap();
    assert_eq!(result["head"], head);
    assert_eq!(result["verdict"], "no_verdict");
    assert_eq!(result["reason"], "NOREVIEW");
    assert!(result["accepted_at"].is_null());
}

#[test]
fn fix_bhxe_unknown_served_family_cannot_use_an_assigned_family() {
    let state = tempfile::tempdir().unwrap();
    let head = "a".repeat(40);
    let seats = [
        ("left", "deepseek", "deepseek-fixture", "deepseek"),
        ("right", "zhipu", "unwitnessed", "unwitnessed"),
    ]
    .map(|(id, family, model, served)| {
        let leg = json!({"id":id,"family":family,"harness":"opencode"});
        json!({"run_id":format!("run-{id}"),"host":"fixture","head_sha":head,"overflow_remote":true,
            "role":"review","status":"completed","exit_code":0,"chosen_leg":leg,
            "plan":{"legs":[leg]},"served_family":served,"served_model":model,
            "witness_kind":"native-opencode",
            "stdout_tail":format!("FILES READ: src/lib.rs:1\nHEAD: {head}\nVERDICT: ACCEPT\n")})
    });
    let mut group = json!({"seat_group":format!("seats-{}", "e".repeat(32)),"seats":seats});
    let check = |group: &Value| {
        verdict(
            state.path(),
            group,
            &head,
            &["src/lib.rs".into()],
            &["gpt".into()],
            Some(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")),
        )
    };
    assert_eq!(check(&group).unwrap()["verdict"], "ACCEPT");
    group["seats"][1]["served_family"] = json!("unregistered-fixture-family");
    let failure = check(&group).unwrap_err();
    assert!(failure.contains("unknown served family"), "{failure}");
}

/// Exercise the completed group receipt and the persisted review summary.
#[test]
fn native_writer_review_seat_witnesses_are_checked_against_all_writers() {
    let state = tempfile::tempdir().unwrap();
    let head = "a".repeat(40);
    let make_seat = |id: &str, family: &str, model: &str| {
        let leg = json!({"id": id, "family": family, "harness": "opencode"});
        json!({
            "run_id": format!("run-{id}"), "host": "fixture", "head_sha": head,
            "role": "review", "status": "completed", "exit_code": 0, "overflow_remote": true,
            "chosen_leg": leg, "plan": {"legs": [leg]},
            "served_family": family, "served_model": model, "witness_kind": "native-opencode",
            "stdout_tail": format!("FILES READ: src/lib.rs:1\nHEAD: {head}\nVERDICT: ACCEPT\n"),
        })
    };
    let mut group = json!({
        "seat_group": format!("seats-{}", "e".repeat(32)),
        "seats": [make_seat("left", "deepseek", "deepseek-fixture"),
                  make_seat("right", "zhipu", "glm-fixture")],
    });
    let check = |group: &Value| {
        verdict(
            state.path(),
            group,
            &head,
            &["src/lib.rs".into()],
            &["gpt".into(), "claude".into()],
            Some(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")),
        )
    };
    let right = &mut group["seats"][1];
    right["served_family"] = json!("unwitnessed");
    right["served_model"] = json!("unwitnessed");
    right.as_object_mut().unwrap().remove("witness_kind");
    let result = check(&group).unwrap();
    assert_eq!(result["verdict"], "ACCEPT");
    assert_eq!(result["seats"][1]["witness_kind"], "unwitnessed");
    let mut record = json!({});
    record_review(&mut record, result);
    assert_eq!(
        record["reviews"][0]["seats"][1]["witness_kind"],
        "unwitnessed"
    );

    let right = &mut group["seats"][1];
    right["served_family"] = json!("anthropic");
    right["served_model"] = json!("claude-fixture");
    right["witness_kind"] = json!("native-opencode");
    assert_eq!(
        check(&group).unwrap_err(),
        "review seat served family is a writer family"
    );

    let right = &mut group["seats"][1];
    right["served_family"] = json!("unwitnessed");
    right["served_model"] = json!("gpt-fixture");
    right["served_model_mismatch"] = json!(true);
    assert_eq!(
        check(&group).unwrap_err(),
        "review seat served model belongs to a writer family"
    );

    let right = &mut group["seats"][1];
    right["served_family"] = json!("google");
    right["served_model"] = json!("gemini-fixture");
    let result = check(&group).unwrap();
    assert_eq!(result["verdict"], "ACCEPT");
    let note = "review seat assigned to zhipu served google";
    assert_eq!(result["seats"][1]["family_note"], note);
    let mut record = json!({});
    record_review(&mut record, result);
    assert_eq!(record["reviews"][0]["seats"][1]["family_note"], note);

    for family in ["zhipu", "unwitnessed"] {
        let mut fixture = group.clone();
        fixture["seats"][1]["served_family"] = json!(family);
        fixture["seats"][1]["served_model"] = json!("deepseek-fixture");
        assert!(check(&fixture).is_err(), "{family}");
    }

    for (mode, left, right, shared) in [
        (
            "shared remapped family",
            ("google", "gemini-fixture"),
            ("gemini", "gemini-alternate"),
            "google",
        ),
        (
            "remapped to the other assignment",
            ("deepseek", "deepseek-fixture"),
            ("deepseek", "deepseek-alternate"),
            "deepseek",
        ),
        (
            "remapped to an unwitnessed assignment",
            ("unwitnessed", "unwitnessed"),
            ("deepseek", "deepseek-fixture"),
            "deepseek",
        ),
        (
            "unwitnessed assignment matches a remapped seat",
            ("zhipu", "glm-fixture"),
            ("unwitnessed", "unwitnessed"),
            "zhipu",
        ),
    ] {
        let mut fixture = group.clone();
        for (seat, (family, model)) in fixture["seats"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .zip([left, right])
        {
            seat["served_family"] = json!(family);
            seat["served_model"] = json!(model);
        }
        assert_eq!(
            check(&fixture).expect_err(mode),
            format!("review seats share reviewer family {shared}"),
            "{mode}"
        );
    }

    group["seats"][0]["served_family"] = json!("zhipu");
    group["seats"][0]["served_model"] = json!("glm-fixture");
    group["seats"][1]["served_family"] = json!("deepseek");
    group["seats"][1]["served_model"] = json!("deepseek-fixture");
    assert_eq!(check(&group).unwrap()["verdict"], "ACCEPT");
}
