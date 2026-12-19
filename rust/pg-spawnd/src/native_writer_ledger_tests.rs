//! Exercise mixed native fix failures through the writer lifecycle and shared history.
use super::*;

const PR: &str = "https://forge/p/1";

/// A same-session stop retains the original PR-less claims even after several fix rounds.
#[test]
fn prless_fix_round_stop_keeps_the_initial_native_claim_owner() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let mut driver = Fake {
        round_state: Some(state.into()),
        ..fake()
    };
    let mut record = initial(state, "run-claimowner");
    record["round_pr"] = Value::Null;
    for head in ["first", "second", "third"] {
        rounds::observe(&mut driver, &mut record, head, "fast_check", 1, "fixture").unwrap();
    }
    let job = std::fs::read_dir(state.join("replans"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    let job = crate::round_progress::read_json(&job).ok().unwrap();
    assert_eq!(job["kind"], "return");
    assert_eq!(job["origin_run_id"], record["run_id"]);
    assert_eq!(record["round_cause"], "initial");
    assert_eq!(record["native_fix_rounds"][2]["round_cause"], "fast_check");
}

fn save_record(state: &std::path::Path, record: &Value) {
    let dir =
        pg_worker_core::run::record::run_dir(state, record["run_id"].as_str().unwrap()).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("record.json"), record.to_string()).unwrap();
}

fn initial(state: &std::path::Path, id: &str) -> Value {
    let mut record = json!({
        "run_id": id, "run_kind": "native-codex", "role": "implement",
        "status": "running", "item_key": "p:I", "host": "fixture"
    });
    let args = json!({"role":"implement","card":{
        "item_key":"p:I","batch_key":"p:B","pr":PR
    }});
    let admitted = crate::round_progress::admit(state, args.as_object().unwrap())
        .ok()
        .unwrap();
    record
        .as_object_mut()
        .unwrap()
        .extend(admitted.fields.as_object().unwrap().clone());
    record["round_pr"] = json!(PR);
    save_record(state, &record);
    record
}

/// Two affected-check repairs and a review finding share the same progress window.
#[test]
fn mixed_native_failures_consume_the_same_round_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let mut driver = Fake {
        fast_failures: 2,
        verdicts: vec![("ACCEPT", 0), ("ACCEPT", 0), ("REQUEST_CHANGES", 1)],
        round_state: Some(dir.path().into()),
        ..fake()
    };
    let record = run(&mut driver, initial(dir.path(), "run-mixed"), "fixture");
    save_record(dir.path(), &record);
    let rounds = crate::round_progress::round_history(dir.path(), "p:B")
        .ok()
        .unwrap();
    assert_eq!(
        rounds
            .iter()
            .map(|round| round["round_cause"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["fast_check", "fast_check", "review_finding"],
    );
    assert_eq!(rounds[2]["writer_round"], 3);
    assert_eq!(record["round_stop"], "no_progress");
    assert_eq!(driver.calls.len(), 3);
    assert_eq!(
        crate::round_replan::stall_status(dir.path(), "p:B", PR, 1).ok(),
        Some(Some(false)),
    );
}

/// The next writer sees the native session's eight numbered failures.
#[test]
fn an_external_writer_cannot_bypass_the_native_round_ceiling() {
    let dir = tempfile::tempdir().unwrap();
    let mut driver = Fake {
        verdicts: [20, 15, 9, 8, 7, 6, 5, 4]
            .map(|count| ("REQUEST_CHANGES", count))
            .to_vec(),
        distinct_review_paths: true,
        round_state: Some(dir.path().into()),
        ..fake()
    };
    let record = run(&mut driver, initial(dir.path(), "run-eight"), "fixture");
    save_record(dir.path(), &record);
    assert_eq!(record["round_stop"], "round_cap");
    assert_eq!(driver.calls.len(), 8);
    let args = json!({"card":{"item_key":"p:I","batch_key":"p:B","pr":PR,
        "round_cause":"fast_check","failing_checks":1}});
    let refusal = crate::round_progress::admit(dir.path(), args.as_object().unwrap())
        .err()
        .expect("ninth round refused");
    assert!(refusal.into_error_data().message.starts_with("round_cap:"));
}

/// Repeated HIGH files stop the lane and produce scoped slices for the feeder.
#[test]
fn consecutive_high_file_churn_queues_the_replan() {
    let dir = tempfile::tempdir().unwrap();
    let mut driver = Fake {
        round_state: Some(dir.path().into()),
        ..fake()
    };
    let mut record = initial(dir.path(), "run-churn");
    for (head, text) in [
        ("a", "HIGH src/lib.rs:10 - first"),
        ("b", "HIGH src/lib.rs:20 - second"),
    ] {
        assert_eq!(
            rounds::review_stop(&mut driver, &mut record, head, text).unwrap(),
            None
        );
    }
    assert_eq!(
        rounds::review_stop(&mut driver, &mut record, "c", "HIGH src/lib.rs:30 - third").unwrap(),
        Some("high_file_churn")
    );
    assert_eq!(record["replan"], "queued");
    let directory = dir.path().join("replans");
    let mut jobs = std::fs::read_dir(directory).unwrap();
    let job = jobs.next().unwrap().unwrap().path();
    assert!(jobs.next().is_none());
    let plan = crate::round_progress::read_json(&job).ok().unwrap();
    assert_eq!(plan["reason"], "high_file_churn");
    assert_eq!(plan["pr"], PR);
    assert!(
        plan["kind"].is_null(),
        "a terminal replan defines its slices"
    );
    save_record(dir.path(), &record);
    let ports = crate::round_replan_ports::tests::fixture::Recorder::default();
    assert_eq!(
        crate::round_replan_ports::pass(dir.path(), &ports)[0].1,
        "done"
    );
    assert_eq!(ports.count("Spawner spawn --role orchestrate"), 1);
    let items = ports.defined.borrow();
    assert_eq!(items.len(), 2);
    for (item, expected) in items.iter().zip(["a/one.rs", "a/two.rs"]) {
        assert_eq!(item["files"], json!([expected]));
        #[cfg(unix)]
        {
            use plangraph_cli::feeder::{card, pick, Policy};
            let key = format!("p:{}", item["id"].as_str().unwrap());
            let note = format!("files: {}", item["files"]);
            let ready = json!({"items":[{"key":key, "state":"open", "note":note}]});
            let policy = Policy::default();
            let task = pick(&ready, &[], &policy).unwrap();
            let launch = card(&task, "fixture", "reviews", &policy);
            assert_eq!(launch["item_key"], key);
            assert_eq!(launch["files"], json!([expected]));
        }
    }
    assert_eq!(ports.count("Gh pr close"), 1);
}

/// Class reports must identify each finding on the reviewed commit exactly once.
#[test]
fn review_fix_refuses_a_missing_class_report_row() {
    let dir = tempfile::tempdir().unwrap();
    let status = dir.path().join("status.txt");
    let mut record = json!({
        "writer_status_path": status,
        "manifest":{"brief":"# Items\n### p:I\n\n# Run values"},
        "review": {"text":"HIGH src/lib.rs:10 - first\nMED src/lib.rs:20 - second"}
    });
    super::begin_fix_round(&mut record, "session", "reviewed");
    std::fs::write(
        &status,
        "CLASS reviewed/1 | lock lifetime | searched: src/lib.rs::open | none\n",
    )
    .unwrap();
    let error = super::complete_fix_round(&mut record, "fixed").unwrap_err();
    assert!(error.contains("reviewed/2"), "{error}");
    assert_eq!(record["writer_fix_round"]["status"], "running");
    std::fs::write(
        &status,
        concat!(
            "CLASS reviewed/1 | lock lifetime | searched: src/lib.rs::open | none\n",
            "CLASS reviewed/2 | lock lifetime | searched: src/lib.rs::close | none\n"
        ),
    )
    .unwrap();
    super::complete_fix_round(&mut record, "fixed").unwrap();
    assert_eq!(record["writer_fix_round"]["status"], "completed");
}

/// Group findings by the path they cite while preserving their class-report numbers.
#[cfg(target_os = "linux")]
#[test]
fn fix_prompt_groups_findings_by_file_in_original_review_order() {
    let text = "HIGH src/lib.rs:12 - first - ENTRY POINT src/main.rs:1\n\
                MED src/main.rs:7 - second - ENTRY POINT src/lib.rs:5\n\
                3. **MED** `src/lib.rs:18` - third - ENTRY POINT src/main.rs:1\n\
                HIGH: uncited\nVERDICT: REQUEST_CHANGES";
    let prompt = super::fix_prompt("reviewed", text);
    assert!(prompt.contains("src/lib.rs: findings 1, 3"), "{prompt}");
    assert!(prompt.contains("src/main.rs: finding 2"), "{prompt}");
    assert!(prompt.contains("No file cited: finding 4"), "{prompt}");
    assert!(prompt.contains(text), "{prompt}");
}
