use super::*;

#[test]
fn usage_limit_turn_pushes_the_committed_head_without_relaunching() {
    // Keep the committed head when repairing a check fails on quota.
    let mut driver = Fake {
        quota_from: Some(2),
        fast_failures: 1,
        ..fake()
    };

    let record = run(&mut driver, json!({}), "brief");

    assert_eq!(driver.calls.len(), 2, "no relaunch after the quota turn");
    assert_eq!(record["status"], "failed", "{record}");
    assert_eq!(record["exit_code"], 11);
    assert_eq!(record["result"], "QUOTA");
    assert!(record["reason"]
        .as_str()
        .unwrap()
        .starts_with("quota_limited:"));
    assert_eq!(record["quota_limited"]["reset"], "Nov 27th, 2026 8:24 PM");
    assert!(record["status_line"]
        .as_str()
        .unwrap()
        .starts_with("QUOTA 2026-11-2"));
    assert_eq!(driver.quota_booked.len(), 1);
    assert_eq!(driver.pushed, ["final-head-2"]);
    assert_eq!(record["pushed"], "refs/heads/lane/fixture");
    assert_eq!(record["final_head"], "final-head-2");
    assert_eq!(driver.refreshes, 0);
}

#[test]
fn usage_limit_on_the_first_turn_pushes_nothing() {
    let mut driver = Fake {
        quota_from: Some(1),
        uncommitted_turns: 1,
        ..fake()
    };

    let record = run(&mut driver, json!({}), "brief");

    assert_eq!(driver.calls.len(), 1);
    assert_eq!(record["exit_code"], 11);
    assert!(driver.pushed.is_empty());
    assert_eq!(driver.quota_booked.len(), 1);
    assert!(record["status_line"]
        .as_str()
        .unwrap()
        .starts_with("QUOTA "));
}

#[test]
fn usage_limit_with_a_refused_push_names_the_head() {
    let mut driver = Fake {
        quota_from: Some(2),
        fast_failures: 1,
        push_failures: 1,
        ..fake()
    };

    let record = run(&mut driver, json!({}), "brief");

    assert_eq!(record["exit_code"], 11);
    let reason = record["reason"].as_str().unwrap();
    assert!(reason.contains("push of final-head-2 refused"), "{reason}");
    assert!(reason.contains("pre-push: fixture scrub hit"), "{reason}");
    assert_eq!(record["final_head"], "final-head-2");
    assert!(record["pushed"].is_null());
}

/// A stale writer footer must not release a fix turn that ended before completion.
#[test]
fn usage_limit_in_review_fix_does_not_publish_a_mid_round_commit() {
    let dir = tempfile::tempdir().unwrap();
    let status = dir.path().join("status.txt");
    let mut driver = Fake {
        statuses: vec!["DONE demo:FIX final-head\nlane DONE\nHEAD: final-head\n"],
        quota_from: Some(2),
        verdicts: vec![("REQUEST_CHANGES", 1)],
        ..fake()
    };

    let record = run(
        &mut driver,
        json!({"item_keys":["demo:FIX"], "writer_status_path": status}),
        "Batch writer\n# Run values\n# Items",
    );

    assert_eq!(record["exit_code"], 11);
    assert_eq!(record["final_head"], "final-head-2");
    assert_eq!(driver.reviews.len(), 1);
    assert!(driver.pushed.is_empty());
    assert!(driver.alpha_heads.is_empty());
    assert_eq!(record["writer_fix_round"]["status"], "running");
}

#[test]
fn usage_limit_on_a_saved_session_resume_is_a_quota_stop() {
    let mut driver = Fake {
        quota_from: Some(1),
        head_script: vec!["final-head"],
        ..fake()
    };

    let record = run_resume(&mut driver, json!({"base_sha":"base"}), "saved", "go on");

    assert_eq!(record["exit_code"], 11);
    assert_eq!(driver.pushed, ["final-head"]);
    assert_eq!(driver.quota_booked.len(), 1);
}

#[test]
fn a_resumed_quota_stop_completes_without_the_stop_fields() {
    // Both production reopen paths (`pg-spawnd resume` and the saved-request resume) reset
    // the ended run through `clear_ended` with their own field list.
    for fields in [RESUME_REOPEN_FIELDS, SAVED_REOPEN_FIELDS] {
        let mut driver = Fake {
            quota_from: Some(1),
            ..fake()
        };
        let mut stopped = run(&mut driver, json!({}), "brief");
        assert!(stopped["quota_limited"].is_object());
        assert!(stopped["status_line"]
            .as_str()
            .unwrap()
            .starts_with("QUOTA "));
        stopped["quota_record_error"] = json!(true);
        clear_ended(&mut stopped, fields);
        for gone in [
            "quota_limited",
            "quota_record_error",
            "status_line",
            "exit_code",
        ] {
            assert!(stopped.get(gone).is_none(), "{gone}");
        }
        stopped["session_id"] = json!("same-session");
        let mut driver = fake();
        let record = run_resume(&mut driver, stopped, "same-session", "go on");
        assert_eq!(record["status"], "completed", "{record}");
        assert!(record["quota_limited"].is_null() && record["quota_record_error"].is_null());
        assert_eq!(record["status_line"], "DONE");
    }
}
