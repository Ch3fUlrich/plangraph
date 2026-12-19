use super::*;
use serde_json::json;

/// An expired writer can leave the receipt to the detached finisher.
#[test]
fn expired_review_budget_stops_receipt_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let pending = dir.path().join("review-abc.json");
    save_pending(&pending, &json!({"head":"abc","run_id":"run-fixture"})).unwrap();
    let _finisher = receipt_lock(&pending, None).unwrap();
    let result = recover_before(dir.path(), &pending, "abc", now() + 0.05);
    assert!(result.unwrap_err().starts_with("review_deadline:"));
    assert!(pending.exists());
}

#[test]
fn delayed_completion_writes_the_verdict_bound_to_its_head() {
    let dir = tempfile::tempdir().unwrap();
    let pending = dir.path().join("review-abc.pending.json");
    let request = json!({"head":"abc","run_id":"run-fixture","expected_end":3600,
        "changed_paths":["src/lib.rs"]});
    save_pending(&pending, &request).unwrap();
    let mut record = json!({"run_id":"run-fixture","head_sha":"abc","host":"fixture-worker","status":"running","started":0,
        "stdout_tail":"FILES READ: src/lib.rs\nVERDICT: ACCEPT"});
    assert!(publish(dir.path(), &pending, &request, &record)
        .unwrap()
        .is_none());
    assert!(!pending.with_extension("txt").exists());
    record["status"] = json!("completed");
    let result = publish(dir.path(), &pending, &request, &record)
        .unwrap()
        .unwrap();
    assert_eq!(result["head"], "abc");
    assert_eq!(result["verdict"], "ACCEPT");
    let text = std::fs::read_to_string(result["path"].as_str().unwrap()).unwrap();
    assert!(text.contains("HEAD: abc\n"));
    assert!(text.contains("VERDICT: ACCEPT"));
}
#[test]
fn finisher_retires_pending_receipt_and_keeps_completion_recoverable() {
    let dir = tempfile::tempdir().unwrap();
    let pending = dir.path().join("review-receipt.json");
    let request = json!({"head":"abc","run_id":"run-fixture","expected_end":now()+10.0,
        "changed_paths":["src/lib.rs"]});
    save_pending(&pending, &request).unwrap();
    let run = dir.path().join("runs/run-fixture/record.json");
    save_pending(
        &run,
        &json!({"run_id":"run-fixture","head_sha":"abc","host":"fixture-worker","status":"completed",
        "stdout_tail":"FILES READ: src/lib.rs\nVERDICT: ACCEPT"}),
    )
    .unwrap();
    execute(vec![
        dir.path().display().to_string(),
        pending.display().to_string(),
    ])
    .unwrap();
    assert!(pending.with_extension("txt").is_file());
    assert!(!pending.exists());
    fs::remove_file(run).unwrap();
    let result = recover_before(dir.path(), &pending, "abc", now() + 60.0)
        .unwrap()
        .unwrap();
    assert_eq!(result["run_id"], "run-fixture");
    assert_eq!(result["verdict"], "ACCEPT");
    assert!(recover_before(dir.path(), &pending, "abc", now() + 60.0)
        .unwrap()
        .is_none());
}
#[test]
fn failed_run_with_accept_text_retires_without_a_verdict() {
    check_retired("failed", json!(["src/lib.rs"]));
}

#[test]
fn unreadable_review_retires_and_allows_retry() {
    check_retired("completed", json!("not a path list"));
}

fn check_retired(status: &str, paths: Value) {
    for background in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let pending = dir.path().join("review-receipt.json");
        let checkout = dir.path().join("checkout-fixture");
        fs::create_dir(&checkout).unwrap();
        save_pending(
            &pending,
            &json!({"head":"abc","run_id":"run-fixture",
            "expected_end":now()+10.0,"changed_paths":paths,"checkout":checkout}),
        )
        .unwrap();
        save_pending(
            &dir.path().join("runs/run-fixture/record.json"),
            &json!({"run_id":"run-fixture","head_sha":"abc","host":"fixture-worker","status":status,
                "stdout_tail":"FILES READ: src/lib.rs\nVERDICT: ACCEPT"}),
        )
        .unwrap();
        if background {
            execute(vec![
                dir.path().display().to_string(),
                pending.display().to_string(),
            ])
            .unwrap();
        } else {
            assert!(recover_before(dir.path(), &pending, "abc", now() + 60.0)
                .unwrap()
                .is_none());
        }
        assert!(!pending.exists());
        assert!(!checkout.exists());
        let journal = fs::read_to_string(dir.path().join("cleanup.ndjson")).unwrap();
        let completed: Value = serde_json::from_str(journal.lines().last().unwrap()).unwrap();
        assert_eq!(completed["event"], "removed");
        assert_eq!(completed["rule"], "late-review-checkout");
        assert_eq!(completed["path"].as_str(), checkout.to_str());
        assert!(!pending.with_extension("txt").exists());
        assert!(!pending.with_extension("ready.json").exists());
        assert!(recover_before(dir.path(), &pending, "abc", now() + 60.0)
            .unwrap()
            .is_none());
    }
}

#[test]
fn weak_late_review_artifact_ends_with_the_validated_result() {
    let dir = tempfile::tempdir().unwrap();
    let pending = dir.path().join("review-receipt.json");
    let request = json!({"head":"abc","run_id":"run-fixture","changed_paths":["src/lib.rs"]});
    let record = json!({"run_id":"run-fixture","head_sha":"abc","host":"fixture-worker","status":"completed","stdout_tail":"VERDICT: ACCEPT"});
    let result = publish(dir.path(), &pending, &request, &record)
        .unwrap()
        .unwrap();
    assert_eq!(result["verdict"], "no_verdict");
    let text = fs::read_to_string(pending.with_extension("txt")).unwrap();
    assert!(text.ends_with("VERDICT: NO_VERDICT\n"), "{text}");
    assert!(!text.starts_with("HEAD: abc\n"), "{text}");
}
