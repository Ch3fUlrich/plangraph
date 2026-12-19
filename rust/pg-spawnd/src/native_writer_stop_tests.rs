use super::*;

#[test]
fn native_writer_stop_during_fast_checks_preserves_the_session_without_another_fix_turn() {
    for fast_failures in [0, FAST_CHECK_FIXES] {
        let mut driver = Fake {
            fast_failures,
            stop_on_fast_checks: true,
            ..fake()
        };
        let record = run(&mut driver, json!({}), "brief");
        assert_eq!(record["status"], "stopped");
        assert_eq!(record["exit_code"], 10);
        assert_eq!(record["reason"], crate::writer_control::STOPPED);
        assert_eq!(record["session_id"], "same-session");
        assert!(record["result"].is_null());
        assert_ne!(
            record["fast_checks"]["output"],
            crate::writer_control::STOPPED
        );
        assert_eq!(driver.calls.len(), fast_failures + 1);
        assert_eq!(driver.reviews.len(), fast_failures + 1);
        assert_eq!(record["review"]["verdict"], "ACCEPT");
        assert!(driver.pushed.is_empty());
    }
}

#[test]
fn native_writer_stop_during_base_refresh_is_not_blocked() {
    let mut driver = Fake {
        failures: 1,
        stop_on_refresh: true,
        ..fake()
    };
    let record = run(
        &mut driver,
        json!({"landing_resume": true, "session_id": "saved-session"}),
        "brief",
    );
    assert_eq!(record["status"], "stopped");
    assert_eq!(record["exit_code"], 10);
    assert_eq!(record["reason"], crate::writer_control::STOPPED);
    assert_eq!(record["session_id"], "saved-session");
    assert!(record["result"].is_null());
    assert_eq!(driver.refreshes, 1);
    assert_eq!(driver.calls, vec![Some("saved-session".into())]);
}

#[test]
fn round_stop_is_the_round_progress_rule_capped_at_max_rounds() {
    assert_eq!(round_stop(&[3]), None);
    assert_eq!(round_stop(&[3, 2, 1, 0]), None);
    assert_eq!(round_stop(&[3, 3, 3]), Some("no_progress"));
    assert_eq!(round_stop(&[5, 4, 3, 2, 1]), None);
    assert_eq!(round_stop(&[16, 8, 7, 6, 5, 4, 3, 2]), Some("round_cap"));
    assert_eq!(
        high_med("HIGH a.rs:1 x\n- MED b.rs:2 y\nLOW c\nVERDICT: REQUEST_CHANGES\n"),
        2
    );
}

/// A delayed supervisor cannot reopen a run already cancelled before it acquired the run lock.
#[cfg(target_os = "linux")]
#[test]
fn native_writer_never_reopens_cancelled_launch() {
    let state = tempfile::tempdir().unwrap();
    let run = state.path().join("runs/run-cancelled");
    std::fs::create_dir_all(&run).unwrap();
    let record = run.join("record.json");
    let request = run.join("native-request.json");
    let cancelled = json!({"run_id":"run-cancelled","run_kind":"native-codex",
        "role":"implement","status":"cancelled","ended":1});
    std::fs::write(&record, cancelled.to_string()).unwrap();
    std::fs::write(
        &request,
        json!({
            "record_path":record,"record":{"run_id":"run-cancelled","status":"running"},
            "card":{"sandbox":"danger-full-access"}
        })
        .to_string(),
    )
    .unwrap();

    crate::native_writer_host::execute(vec![request.to_str().unwrap().to_owned()]).unwrap();
    let after: serde_json::Value = serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
    assert_eq!(after, cancelled);
}
