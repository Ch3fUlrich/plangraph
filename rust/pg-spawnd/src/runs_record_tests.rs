use super::*;

#[test]
fn spawned_writer_and_seat_publish_effort_and_route() {
    use pg_worker_core::run::{group::Confinement, supervise::Config, supervisor::SupervisorCfg};
    let state = tempfile::tempdir().unwrap();
    let supervisor = Supervisor::new(SupervisorCfg::new(Config {
        state_dir: state.path().to_path_buf(),
        host: "fixture-host".into(),
        confinement: Confinement::Plain,
        ..Config::default()
    }))
    .unwrap();
    let runs = Runs::new(Arc::new(supervisor));
    for (role, item, expected) in [
        ("implement", Some("demo:CHANGE"), "demo:CHANGE"),
        ("review", Some("demo:CHANGE"), "demo:CHANGE"),
        ("review", None, "adhoc"),
    ] {
        let leg =
            json!({"id":"fixture","harness":"fixture","model":"requested","family":"fixture"});
        let args = json!({"role":role,"prompt":"fixture","writer_families":["openai"],
            "card":{"item_key":item,"effort_decision":"D-6804"}});
        let result = runs
            .spawn_using(
                state.path(),
                args.as_object().unwrap(),
                "fixture-host",
                json!(role),
                json!({"first_leg":leg,"legs":[leg],"static_v0":"fixture",
                    "candidates":[{"leg":"fixture","intelligence":50.0,"cost_per_task":0.2}],
                    "skipped":[{"leg":"other","reason":"quota"}],
                    "effort":{"level":"L3","reason":"high_risk","lowered":"L0",
                    "task_class":"small_change","bucket":"S1","risk_band":"high"}}),
                |_, _| {
                    Ok(crate::launch::LaunchSpec {
                        max_request_tokens: None,
                        split_inline_diff: false,
                        argv: vec!["/bin/cat".into()],
                        cwd: state.path().to_path_buf(),
                        env: BTreeMap::new(),
                        stdin: Some("fixture".into()),
                        prompt: Some("fixture".into()),
                        warnings: None,
                        events: None,
                    })
                },
            )
            .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
        assert_ne!(result["status"], "refused", "{}", result["reason"]);
        let run_id = result["run_id"].as_str().unwrap();
        assert!(runs
            .supervisor
            .wait_finished(run_id, Duration::from_secs(5)));
        let record = crate::records::read_record(state.path(), &result["run_id"])
            .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
        assert_eq!(record["effort_decision"], "D-6804");
        if role == "review" {
            assert_eq!(record["given_writer_families"], json!(["openai"]));
        }
        let lowered = record["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["event"] == "effort_level_lowered")
            .unwrap();
        assert!(lowered["ts"].is_number());
        assert_eq!(lowered["item"], expected);
        assert_eq!(lowered["assigned"], "L0");
        assert_eq!(lowered["reason"], "high_risk");
        let row = crate::attempt_outcome::project(record).unwrap();
        assert_eq!(row["attempt_id"], run_id);
        assert_eq!(row["role"], role);
        assert_eq!(row["host"], "fixture-host");
        assert_eq!(row["card_key"], json!(item));
        assert_eq!(row["level"], "L3");
        assert_eq!(row["level_reason"], "high_risk");
        assert_eq!(row["task_class"], "small_change");
        assert_eq!(row["bucket"], "S1");
        assert_eq!(row["risk_band"], "high");
        assert_eq!(
            row["route"]["baselines"],
            json!({"static_v0":"fixture","strongest":"fixture","cheapest":"fixture"})
        );
    }
}

#[test]
fn queue_refusal_preserves_missing_seat_events() {
    for role in ["review", "judge"] {
        for dry in [false, true] {
            missing_seat_events(role, dry, false);
        }
    }
    missing_seat_events("judge", false, true);
}

// Judge is not admitted by the public routing API; exercise its run-record path.
fn missing_seat_events(role: &str, dry: bool, capture_refused: bool) {
    use pg_worker_core::run::{group::Confinement, supervise::Config, supervisor::SupervisorCfg};
    let dir = std::env::temp_dir().join(new_run_id());
    std::fs::create_dir(&dir).unwrap();
    if capture_refused {
        std::os::unix::fs::symlink(&dir, dir.join(".git")).unwrap();
    }
    let mut cfg = SupervisorCfg::new(Config {
        state_dir: dir.clone(),
        confinement: Confinement::Plain,
        ..Config::default()
    });
    cfg.max_runs = 1;
    cfg.max_queued = 0;
    let runs = Runs::new(Arc::new(Supervisor::new(cfg).unwrap()));
    let held = new_run_id();
    runs.supervisor
        .start(RunSpec {
            run_id: held.clone(),
            job_id: new_job_id(),
            program: "/bin/sleep".into(),
            args: vec!["60".into()],
            cwd: dir.clone(),
            env: vec![],
            stdin: None,
            base: Default::default(),
            events: vec![],
            finish: None,
            allow_shas: Default::default(),
        })
        .unwrap();
    let writer = new_run_id();
    create(
        &dir,
        &writer,
        "fixture",
        json!({"role":"implement","writer_family":"anthropic"}),
        Status::Completed,
    )
    .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    let args = json!({"prompt":"p","card":{"item_key":"invalid"},"dry_run":dry,
        "writer_families":["openai"],"review_of":writer});
    let expected = json!({"event":"seat_item_missing","level":"warning"});
    let existing = json!({"event":"existing"});
    let result = runs.spawn_using(
        &dir,
        args.as_object().unwrap(),
        "fixture",
        json!(role),
        json!({"first_leg":{"family":"f"}}),
        |state, request| {
            assert_eq!(request["writer_families"], json!(["openai"]));
            assert_eq!(request["review_of"], writer);
            if role == "review" {
                request["writer_families"] =
                    crate::launch::review_writers(state, request.as_object().unwrap())?;
            }
            Ok(crate::launch::LaunchSpec {
                max_request_tokens: None,
                split_inline_diff: false,
                argv: vec!["/bin/true".into()],
                cwd: dir.clone(),
                env: BTreeMap::new(),
                stdin: Some("p".into()),
                prompt: Some("p".into()),
                warnings: None,
                events: Some(vec![existing.as_object().unwrap().clone()]),
            })
        },
    );
    runs.supervisor.cancel(&held);
    assert!(runs
        .supervisor
        .wait_finished(&held, Duration::from_secs(15)));
    let result = result.unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    assert_eq!(result["status"], if dry { "dry_run" } else { "refused" });
    if !dry {
        if capture_refused {
            assert_eq!(result["reason"], "gitconfig_capture_refused");
        } else {
            assert_eq!(result["refusal"], "QueueFull");
        }
    }
    assert_eq!(result["item_key"], Value::Null);
    assert_eq!(result["events"], json!([existing, expected]));
    let saved = crate::records::read_record(&dir, &result["run_id"])
        .unwrap_or_else(|_| panic!("missing refusal record"));
    assert_eq!(saved["events"], result["events"]);
    if role == "review" {
        assert_eq!(
            saved["given_writer_families"],
            json!(["openai", "anthropic"])
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn launch_booking_carries_later_id_into_finish() {
    let dir = std::env::temp_dir().join(new_run_id());
    let prior = json!({"status":"failed","exit_code":7});
    let mut base = json!({"attempts":[prior]});
    let leg = json!({"model":"retry"});
    let id = book_attempt(&mut base, &leg);
    assert_eq!(id, 2);
    let mut record = create(&dir, "run-retry", "fixture", base, Status::Running)
        .unwrap_or_else(|_| panic!("fixture creation failed"));
    finish(&mut record, Status::Completed, &leg, id);
    assert_eq!(record.get("attempts").unwrap()[0], prior);
    assert_eq!(record.get("attempts").unwrap()[1]["status"], "completed");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn finish_reports_malformed_attempts_without_dropping_them() {
    let dir = std::env::temp_dir().join(new_run_id());
    let mut record = create(
        &dir,
        "run-invalid",
        "fixture",
        json!({"attempts":{"invalid":true}}),
        Status::Running,
    )
    .unwrap_or_else(|_| panic!("fixture record creation failed"));
    finish(&mut record, Status::Failed, &json!({}), 1);
    assert_eq!(record.get("attempts"), Some(&json!({"invalid":true})));
    assert_eq!(
        record.get("attempts_error"),
        Some(&json!("attempts must be an array"))
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn finish_preserves_proc_and_outcome() {
    let dir = std::env::temp_dir().join(new_run_id());
    let prior = json!({"status":"failed", "outcome":{"how":"prior"}});
    let proc = json!({"pid":42,"start_time":17,"group":null});
    let outcome = json!({"how":"fixture"});
    let mut record = create(
        &dir,
        "run-bridge",
        "fixture",
        json!({
            "proc":proc,"started":12,"max_s":1800,
            "attempts":[prior,{"outcome":outcome,"custom":true,"started":13,"proc":proc,"max_s":1800}]
        }),
        Status::Running,
    )
    .unwrap_or_else(|_| panic!("fixture record creation failed"));
    finish(
        &mut record,
        Status::Failed,
        &json!({"model":"fixture","family":"fixture"}),
        2,
    );
    let attempts = record.get("attempts").unwrap().as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0], prior);
    assert_eq!(attempts[1]["proc"], proc);
    assert_eq!(attempts[1]["started"], 13);
    assert_eq!(attempts[1]["max_s"], 1800);
    assert_eq!(attempts[1]["outcome"], outcome);
    assert_eq!(attempts[1]["custom"], true);
    assert_eq!(attempts[1]["status"], "failed");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn finish_settles_non_last_attempt_and_rejects_unknown_ids() {
    let dir = std::env::temp_dir().join(new_run_id());
    let first = json!({"status":"running","exit_code":7,"custom":"first"});
    let last = json!({"status":"running","exit_code":19,"custom":"last"});
    let mut record = create(
        &dir,
        "run-orphan",
        "fixture",
        json!({"attempts":[first,last]}),
        Status::Running,
    )
    .unwrap_or_else(|_| panic!("fixture record creation failed"));
    finish(&mut record, Status::Orphaned, &json!({"exit_code":3}), 1);
    let attempts = record.get("attempts").unwrap().clone();
    assert_eq!(attempts[0]["status"], "orphaned");
    assert_eq!(attempts[0]["exit_code"], 7);
    assert_eq!(attempts[0]["leg"]["exit_code"], 3);
    assert_eq!(attempts[0]["custom"], "first");
    assert_eq!(attempts[1], last);
    for id in [0, 3] {
        finish(&mut record, Status::Failed, &json!({}), id);
        assert_eq!(record.get("attempts"), Some(&attempts));
        assert_eq!(
            record.get("attempts_error"),
            Some(&json!("unknown or invalid attempt id"))
        );
    }
    finish(&mut record, Status::Failed, &json!({}), 1);
    assert_eq!(record.get("attempts_error"), Some(&Value::Null));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn finish_rejects_non_object_entries_without_appending() {
    let dir = std::env::temp_dir().join(new_run_id());
    for attempts in [json!([]), json!([null]), json!([7])] {
        let mut record = create(
            &dir,
            "run-invalid",
            "fixture",
            json!({"attempts":attempts}),
            Status::Running,
        )
        .unwrap_or_else(|_| panic!("fixture record creation failed"));
        let mut expected = record.to_value();
        expected["attempts_error"] = json!("unknown or invalid attempt id");
        finish(&mut record, Status::Failed, &json!({}), 1);
        assert_eq!(record.to_value(), expected);
        assert_eq!(record.get("attempts"), Some(&attempts));
        assert_eq!(
            record.get("attempts_error"),
            Some(&json!("unknown or invalid attempt id"))
        );
        // The supervisor owns the terminal transition after the finish hook.
        record.transition(Status::Failed, 10.0).unwrap();
        assert_eq!(record.status(), Some(Status::Failed));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn gateway_attempt_reports_missing_call_log_integration() {
    let dir = std::env::temp_dir().join(new_run_id());
    for model in [
        "omniroute-agy-gemini-3.8-flash",
        "omniroute-agy-x",
        "omniroute/agy/gemini-3.8-flash-high",
        "agy/gemini-3.8-flash-high",
        "native/model",
        "mimo/mimo-v2.6-pro",
    ] {
        let leg = json!({"model":model,"family":"gemini"});
        let mut record = create(
            &dir,
            "run-gateway",
            "fixture",
            json!({"attempts":[{}]}),
            Status::Running,
        )
        .unwrap_or_else(|_| panic!("fixture record creation failed"));
        finish(&mut record, Status::Failed, &leg, 1);
        let value = record.to_value();
        assert!(value["attempts_error"].is_null());
        assert_eq!(value["attempts"][0]["status"], "failed");
        assert_eq!(value["attempts"][0]["leg"], leg);
        assert_eq!(value["attempts"][0]["served_model"], "unwitnessed");
        assert_eq!(
            value["attempts"][0]["served_witness_reason"],
            if model == "omniroute/agy/gemini-3.8-flash-high" {
                "pg-spawnd gateway call-log witness integration unavailable"
            } else {
                "no authenticated harness telemetry; skipped or unobserved leg"
            }
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn orphan_settle_selects_non_last_non_first_attempt() {
    let dir = std::env::temp_dir().join(new_run_id());
    let first = json!({"status":"failed","exit_code":3});
    let last = json!({"status":"running","exit_code":19});
    let mut record = create(
        &dir,
        "run-orphan",
        "fixture",
        json!({
            "role":"implement", "attempts":[first,
                {"status":"running","started":1,"exit_code":7,
                 "leg":{}}, last]
        }),
        Status::Running,
    )
    .unwrap_or_else(|_| panic!("fixture record creation failed"));
    crate::reconcile_store::settle(&dir, &mut record, 2, "gone", 2000).unwrap();
    let saved = RunRecord::read(&dir, "run-orphan").unwrap();
    let attempts = saved.get("attempts").unwrap();
    assert_eq!(attempts[0], first);
    assert_eq!(attempts[1]["status"], "orphaned");
    // Unlike the spawn hook, recovery never observed the exit: keep the old
    // code separately, rather than presenting it as this orphan's exit code.
    assert_eq!(attempts[1]["exit_code"], Value::Null);
    assert_eq!(attempts[1]["prior_exit_code"], 7);
    assert_eq!(attempts[1]["outcome_skip_reason"], "leg_key unavailable");
    assert_eq!(attempts[1]["served_model"], "unwitnessed");
    assert_eq!(attempts[2], last);
    assert_eq!(saved.status(), Some(Status::Orphaned));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn orphan_settle_with_valid_attribution_preserves_prior_code() {
    let dir = std::env::temp_dir().join(new_run_id());
    let leg = json!({"leg_key":"leg","route_key":"route","model":"fixture"});
    let mut record = create(
        &dir,
        "run-valid",
        "fixture",
        json!({"role":"implement","attempts":[
            {"status":"running","started":1,"exit_code":7,"leg":leg}]}),
        Status::Running,
    )
    .unwrap_or_else(|_| panic!("fixture creation failed"));
    crate::reconcile_store::settle(&dir, &mut record, 1, "gone", 2000).unwrap();
    let saved = RunRecord::read(&dir, "run-valid").unwrap();
    let attempt = &saved.get("attempts").unwrap()[0];
    assert_eq!(saved.status(), Some(Status::Orphaned));
    assert_eq!(attempt["exit_code"], Value::Null);
    assert_eq!(attempt["prior_exit_code"], 7);
    assert_eq!(attempt["outcome"]["leg_key"], "leg");
    assert_eq!(crate::evidence_row::adapted(&saved.to_value()).0.len(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn finish_normalizes_legacy_unbooked_first_attempt_only() {
    let dir = std::env::temp_dir().join(new_run_id());
    let record = create(&dir, "run-legacy", "fixture", json!({}), Status::Running)
        .unwrap_or_else(|_| panic!("fixture record creation failed"));
    // create supplies []; only a persisted pre-upgrade record lacks the key.
    assert_eq!(record.get("attempts"), Some(&json!([])));
    let mut legacy = record.to_value();
    legacy.as_object_mut().unwrap().remove("attempts");
    std::fs::write(record.path(), serde_json::to_vec(&legacy).unwrap()).unwrap();
    // Compare against the persisted bytes: f64 fields need not round-trip exactly.
    legacy = serde_json::from_slice(&std::fs::read(record.path()).unwrap()).unwrap();
    let mut record = RunRecord::read(&dir, "run-legacy").unwrap();
    finish(&mut record, Status::Completed, &json!({}), 2);
    assert_eq!(record.get("attempts"), None);
    assert_eq!(
        record.get("attempts_error"),
        Some(&json!("unknown or invalid attempt id"))
    );
    legacy["attempts_error"] = json!("unknown or invalid attempt id");
    assert_eq!(record.to_value(), legacy);
    finish(
        &mut record,
        Status::Completed,
        &json!({"model":"legacy"}),
        1,
    );
    let attempts = record.get("attempts").unwrap().as_array().unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["status"], "completed");
    assert_eq!(attempts[0]["leg"]["model"], "legacy");
    assert_eq!(attempts[0]["legacy_normalized"], true);
    assert_eq!(record.get("attempts_error"), Some(&Value::Null));
    record.transition(Status::Completed, 10.0).unwrap();
    assert_eq!(record.status(), Some(Status::Completed));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn empty_prompt_and_metadata() {
    let dir = std::env::temp_dir().join(new_run_id());
    let secret = format!("sk-{}", "a".repeat(24));
    let mut launch = crate::launch::LaunchSpec {
        max_request_tokens: None,
        split_inline_diff: false,
        argv: vec!["fake".into()],
        cwd: dir.clone(),
        env: BTreeMap::new(),
        stdin: None,
        prompt: Some(String::new()),
        warnings: Some(vec![format!("warning {secret}")]),
        events: Some(vec![json!({"message":secret}).as_object().unwrap().clone()]),
    };
    let id = new_run_id();
    assert!(store_prompt(
        &dir,
        &id,
        &mut launch,
        &mut json!({}),
        false,
        &Default::default()
    )
    .is_ok());
    assert_eq!(launch.argv, ["fake"]);
    assert_eq!(launch.prompt.as_deref(), Some(""));
    assert_eq!(
        std::fs::read(dir.join("runs").join(id).join("prompt.txt")).unwrap(),
        b""
    );
    assert!(!serde_json::to_string(&launch.warnings)
        .unwrap()
        .contains(&secret));
    assert!(!serde_json::to_string(&launch.events)
        .unwrap()
        .contains(&secret));
    std::fs::remove_dir_all(dir).unwrap();
}
