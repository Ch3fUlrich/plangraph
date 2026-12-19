use crate::test_python;

use super::*;
use std::fs;

/// The final review artifact cannot inherit the prior GPT attempt's display identity.
#[test]
fn alpha_regression_review_artifacts_clear_stale_reviewer_attribution() {
    let state = tempfile::tempdir().unwrap();
    let mut record = crate::runs::create(
        state.path(),
        "run-attribution",
        "fixture",
        json!({
            "role":"review", "reviewer":"previous-gpt", "served_model":"fixture-claude",
            "chosen_leg":{"id":"fixture-leg", "family":"anthropic", "harness":"claude"}
        }),
        Status::Running,
    )
    .ok()
    .unwrap();
    publish(state.path(), &mut record, Status::Failed, &BTreeSet::new());
    assert!(record.to_value()["reviewer"].is_null());
}

/// The evidence keeps the display identity separate from the model witness used to count a seat.
#[test]
fn gpt_reviewer_attribution_keeps_the_model_witness() {
    let state = tempfile::tempdir().unwrap();
    for (model, reviewer) in [
        ("gpt-6.1-sol-medium", "gpt-6.1-sol-medium"),
        ("unwitnessed", "codex"),
    ] {
        let record = json!({"run_id":"run-test","served_model":model,
            "chosen_leg":{"family":"gpt","harness":"codex"}});
        write_review_artifacts(state.path(), &record, "VERDICT: HALT").unwrap();
        let evidence: Value = serde_json::from_slice(
            &fs::read(state.path().join("runs/run-test/seat/evidence.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(evidence["reviewer"], reviewer);
        assert_eq!(evidence["served_model"], model);
    }
}

#[test]
fn actual_seat_verdict_dry_run_reads_pair() {
    let state = std::env::temp_dir().join(pg_worker_core::run::record::new_run_id());
    let base = json!({"run_id":"run-test","served_model":"gpt-5","witness_kind":"response",
        "finish_reason":"stop","test_gaming":"no","verdict":"PASS"});
    for (body, pass) in [
        ("analysis\nVERDICT: HALT", false),
        ("analysis\nverdict: halt", false),
        ("", false),
        ("  \n", false),
        ("analysis only", false),
        ("VERDICT: pass | fix", false),
        ("quoted \"VERDICT: HALT\"\n**Verdict**: ACCEPT", false),
        ("FILES READ: src/lib.rs\nVERDICT: PASS", true),
        ("analysis\nVERDICT: PASS", false),
        ("FILES READ: diff only\nVERDICT: PASS", false),
        ("FILES READ: none (inline diff only)\nVERDICT: PASS", false),
        ("```\nFILES READ: src/lib.rs\n```\nVERDICT: PASS", false),
        ("approve", false),
        ("VERDICT: pass - fix", false),
        ("verdict: pass-through", false),
        ("verdict: accept-all", false),
        ("VERDICT: PASS\nVERDICT: unknown", false),
        ("VERDICT: ACCEPT\nVERDICT: unknown", false),
    ] {
        write_review_artifacts(&state, &base, body).unwrap();
        let seat = state.join("runs/run-test/seat");
        let evidence: Value =
            serde_json::from_slice(&fs::read(seat.join("evidence.json")).unwrap()).unwrap();
        assert_eq!(
            evidence["verdict"],
            if pass { "PASS" } else { "HALT" },
            "{body}"
        );
        assert_eq!(fs::read_to_string(seat.join("review.txt")).unwrap(), body);
        if pass || body.contains("quoted") || body == "analysis\nVERDICT: HALT" {
            let output = test_python::command()
                .arg(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../../tools/seat_verdict.py"
                ))
                .args([
                    "--dry-run",
                    "--key",
                    "test",
                    "--writer-family",
                    "meta",
                    "--token-dir",
                ])
                .arg(&state)
                .arg("--seat-dir")
                .arg(&seat)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let payload: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(
                payload["body"]["ok"],
                pass || body.contains("quoted"),
                "{body}"
            );
        }
    }
    let mut incomplete = base;
    incomplete["finish_reason"] = Value::Null;
    write_review_artifacts(&state, &incomplete, "analysis\nVERDICT: HALT").unwrap();
    assert_eq!(
        fs::read_to_string(state.join("runs/run-test/seat/review.txt")).unwrap(),
        "analysis\nVERDICT: HALT"
    );
    fs::remove_dir_all(state).unwrap();
}

#[test]
fn seat_verdict_artifact_reports_test_evidence() {
    let state = tempfile::tempdir().unwrap();
    let mut record = json!({"run_id":"run-test","served_model":"gpt-5","witness_kind":"response",
        "finish_reason":"stop","test_gaming":"no","verdict":"PASS"});
    for (tests, expected) in [
        ("", false),
        ("TESTS: none: shell denied\n", false),
        ("TESTS: cargo test -p fixture — passed\n", true),
    ] {
        write_review_artifacts(
            state.path(),
            &record,
            &format!("FILES READ: src/lib.rs\n{tests}VERDICT: PASS"),
        )
        .unwrap();
        let evidence: Value = serde_json::from_slice(
            &fs::read(state.path().join("runs/run-test/seat/evidence.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(evidence["verdict"], "PASS");
        assert_eq!(evidence["tested"], expected);
    }
    record["served_model"] = json!("claude-sonnet-5-5");
    record["chosen_leg"] = json!({"harness":"claude","model":"claude-sonnet-5-5-high"});
    for (summary, expected) in [("permission denied", "HALT"), ("1 passed in 0.1s", "PASS")] {
        let text = format!("FILES READ: src/lib.rs\nTESTS: pytest -q tests/test_fixture.py — {summary}\nVERDICT: PASS");
        write_review_artifacts(state.path(), &record, &text).unwrap();
        let evidence: Value = serde_json::from_slice(
            &fs::read(state.path().join("runs/run-test/seat/evidence.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(evidence["verdict"], expected);
    }
}
#[test]
fn missing_witness_or_finish_never_pass() {
    let state = std::env::temp_dir().join(pg_worker_core::run::record::new_run_id());
    let base = json!({"run_id":"run-test","served_model":"model","witness_kind":"response",
        "finish_reason":"stop","test_gaming":false,"verdict":"PASS"});
    for key in [
        "finish_reason",
        "test_gaming",
        "served_model",
        "witness_kind",
    ] {
        for missing in [Value::Null, json!("unsure")] {
            let mut record = base.clone();
            record[key] = missing;
            write_review_artifacts(&state, &record, "VERDICT: PASS\nnotes").unwrap();
            let seat = state.join("runs/run-test/seat");
            assert_eq!(
                fs::read_to_string(seat.join("review.txt")).unwrap(),
                "VERDICT: PASS\nnotes"
            );
            let evidence: Value =
                serde_json::from_slice(&fs::read(seat.join("evidence.json")).unwrap()).unwrap();
            assert_eq!(evidence["verdict"], "HALT");
        }
    }
    let mut incomplete = base.clone();
    incomplete["finish_reason"] = Value::Null;
    write_review_artifacts(&state, &incomplete, "VERDICT: ACCEPT\nnotes").unwrap();
    assert_eq!(
        fs::read_to_string(state.join("runs/run-test/seat/review.txt")).unwrap(),
        "VERDICT: ACCEPT\nnotes"
    );
    write_review_artifacts(&state, &base, "VERDICT: ACCEPT").unwrap();
    assert_eq!(
        fs::read_to_string(state.join("runs/run-test/seat/review.txt")).unwrap(),
        "VERDICT: ACCEPT"
    );
    fs::remove_dir_all(state).unwrap();
}
#[test]
fn full_text_not_tail_and_unknown_format_nonpassing() {
    let state = std::env::temp_dir().join(pg_worker_core::run::record::new_run_id());
    let dir = state.join("runs/run-test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("live.log");
    let record = json!({"run_id":"run-test","live_log":path,"stdout_tail":"VERDICT: ACCEPT"});
    let full = format!("{}\nVERDICT: ACCEPT", "detail ".repeat(10000));
    fs::write(
        &path,
        format!(
            "{}\n",
            json!({"type":"result","is_error":false,"result":full})
        ),
    )
    .unwrap();
    assert_eq!(review_text(&state, &record).unwrap(), full);
    fs::write(&path, "unknown\n").unwrap();
    assert!(review_text(&state, &record)
        .unwrap()
        .contains("VERDICT: HALT"));
    fs::remove_dir_all(state).unwrap();
}
#[test]
fn sandbox_fallback_records_why_tests_did_not_run() {
    let state = tempfile::tempdir().unwrap();
    let dir = state.path().join("runs/run-fixture");
    fs::create_dir_all(&dir).unwrap();
    fs::create_dir(dir.join("seat")).unwrap();
    let path = dir.join("live.log");
    let mut record = json!({"run_id":"run-fixture","live_log":path,"events":[
        {"event":"sandbox_unavailable","host":"fixture-host","python_job_id":"fixture"},
        {"event":"launch_spec","python_job_id":"fixture"},
    ]});
    for supplied in [
        "",
        "TESTS: pytest fixture.py passed\n",
        "TESTS: none: sandbox unavailable on fixture-host\n",
    ] {
        let result = format!("FILES READ: fixture.py\n{supplied}VERDICT: PASS\nTEST_GAMING: no");
        fs::write(
            &path,
            format!(
                "{}\n",
                json!({"type":"result","is_error":false,"result":result})
            ),
        )
        .unwrap();
        let review = review_text(state.path(), &record).unwrap();
        assert_eq!(review.matches("TESTS: ").count(), 1, "{review}");
        assert_eq!(
            crate::review_test_evidence::tests_line(&review),
            Some("none: sandbox unavailable on fixture-host")
        );
        write_review_artifacts(state.path(), &record, &review).unwrap();
        let evidence: Value =
            serde_json::from_slice(&fs::read(dir.join("seat/evidence.json")).unwrap()).unwrap();
        assert_eq!(evidence["tested"], false);
    }
    record["events"]
        .as_array_mut()
        .unwrap()
        .push(json!({"event":"launch_spec","python_job_id":"retry"}));
    let result = "TESTS: pytest fixture.py passed\nVERDICT: FAIL";
    fs::write(
        &path,
        format!(
            "{}\n",
            json!({"type":"result","is_error":false,"result":result})
        ),
    )
    .unwrap();
    assert_eq!(review_text(state.path(), &record).unwrap(), result);
}

#[test]
fn traversal_run_id_refused() {
    assert!(write_review_artifacts(
        Path::new("unused"),
        &json!({"run_id":"../escape"}),
        "VERDICT: ACCEPT"
    )
    .is_err());
}
#[test]
fn switch_off_still_artifacts() {
    let state = std::env::temp_dir().join(pg_worker_core::run::record::new_run_id());
    let mut record = crate::runs::create(
        &state,
        "run-test",
        "local",
        json!({"role":"review","attempts":[{}]}),
        pg_worker_core::run::record::Status::Completed,
    )
    .ok()
    .unwrap();
    let log = record.path().with_file_name("live.log");
    std::fs::write(&log, [0xff, b'\n']).unwrap();
    record.set("live_log", json!(log));
    assert!(crate::review_artifacts::review_text(&state, &record.to_value()).is_err());
    crate::runs::finish(
        &mut record,
        pg_worker_core::run::record::Status::Completed,
        &json!({}),
        1,
    );
    assert!(!state.join("evidence").exists());
    assert_eq!(record.to_value()["evidence_unclassified_attempts"], 1);
    let seat = record.path().with_file_name("seat");
    assert!(std::fs::read_to_string(seat.join("review.txt"))
        .unwrap()
        .contains("VERDICT: HALT"));
    let evidence: Value =
        serde_json::from_slice(&std::fs::read(seat.join("evidence.json")).unwrap()).unwrap();
    assert_eq!(evidence["verdict"], "HALT");
    std::fs::remove_dir_all(state).unwrap();
}

#[test]
fn codex_terminal_review_is_rendered_from_the_final_answer() {
    let state = tempfile::tempdir().unwrap();
    let run = state.path().join("runs/run-codex");
    fs::create_dir_all(&run).unwrap();
    let log = run.join("live.log");
    let answer = "MED src/lib.rs:1 - fixture finding\nVERDICT: REQUEST_CHANGES";
    fs::write(&log, format!("OpenAI Codex v1\nexec\n42\nVERDICT: PASS\ncodex\n{answer}\ntokens used\n123\n{answer}\n")).unwrap();
    let record = json!({"role":"review","run_id":"run-codex","status":"completed",
        "live_log":log,"chosen_leg":{"id":"fixture-codex","harness":"codex"}});
    assert_eq!(review_text(state.path(), &record).unwrap(), answer);
    fs::write(run.join("record.json"), record.to_string()).unwrap();
    let mut saved = RunRecord::read(state.path(), "run-codex").unwrap();
    publish(
        state.path(),
        &mut saved,
        Status::Completed,
        &Default::default(),
    );
    assert_eq!(saved.get("review_verdict"), Some(&json!("REQUEST_CHANGES")));
}
