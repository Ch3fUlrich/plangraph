use super::*;

#[test]
fn batch_driver_records_an_explicit_block_before_any_gate() {
    let temp = tempfile::tempdir().unwrap();
    let mut driver = Fake {
        statuses: vec!["DONE demo:ONE final-head\nBLOCKED dependency unavailable\n"],
        ..fake()
    };
    let record = run(
        &mut driver,
        json!({
            "item_keys": ["demo:ONE", "demo:TWO"],
            "writer_status_path": temp.path().join("status.txt"),
        }),
        "Batch writer\n# Run values\n# Items",
    );

    assert_eq!(driver.calls, [None]);
    assert!(driver.reviews.is_empty());
    assert!(driver.stamped.is_empty());
    assert!(driver.pushed.is_empty());
    assert_eq!(record["exit_code"], 7);
    assert_eq!(
        record["reason"],
        "batch blocked with demo:TWO outstanding: dependency unavailable"
    );
}

/// Run a batch that must report a key admitted after its existing commit.
pub(super) fn typed_steer_batch() -> (Fake, Value) {
    let temp = tempfile::tempdir().unwrap();
    let mut driver = Fake {
        head_script: vec!["base", "final-head"],
        statuses: vec!["", "", "DONE demo:ADMITTED final-head\n"],
        scope_addition: true,
        ..fake()
    };
    let record = run(
        &mut driver,
        json!({"writer_status_path": temp.path().join("status.txt")}),
        "Batch writer\n# Run values\n# Items",
    );
    (driver, record)
}

#[test]
fn native_defers_when_the_host_offers_no_repository_review_seat() {
    let mut driver = Fake {
        defer_review_on: Some(1),
        ..fake()
    };
    let record = run(&mut driver, json!({}), "brief");
    assert_eq!(record["exit_code"], 0);
    assert_eq!(record["status"], "completed");
    assert_eq!(record["review_status"], "deferred_to_batch_seat");
    assert_eq!(record["final_head"], "final-head");
    assert_eq!(
        record["review_causes"][0]["reason"],
        "repository_review_tools_unavailable"
    );
    assert_eq!(record["review_causes"][1]["reason"], "limited");
    assert_eq!(record["review_rounds"], 0);
    assert_eq!(driver.reviews.len(), 1);
    assert!(driver.pushed.is_empty());
}

#[test]
fn native_defers_when_no_repository_seat_remains_after_requested_changes() {
    let mut driver = Fake {
        verdicts: vec![("REQUEST_CHANGES", 1)],
        defer_review_on: Some(2),
        ..fake()
    };
    let record = run(&mut driver, json!({}), "brief");
    assert_eq!(record["exit_code"], 0);
    assert_eq!(record["status"], "completed");
    assert_eq!(record["review_status"], "deferred_to_batch_seat");
    assert_eq!(record["final_head"], "final-head-2");
    assert_eq!(record["review_rounds"], 1);
    assert_eq!(record["review"]["verdict"], "REQUEST_CHANGES");
    assert_eq!(driver.reviews.len(), 2);
    assert!(driver.pushed.is_empty());
}

#[test]
fn native_defers_on_a_retry_after_a_review_error() {
    let mut driver = Fake {
        fail_first_review: true,
        defer_review_on: Some(2),
        ..fake()
    };
    let record = run(&mut driver, json!({}), "brief");
    assert_eq!(record["status"], "completed");
    assert_eq!(record["review_status"], "deferred_to_batch_seat");
    assert_eq!(record["review_rounds"], 0);
    assert_eq!(driver.reviews.len(), 2);
    assert!(driver.pushed.is_empty());
}

/// A malformed optional handoff is recorded and the committed head proceeds to review.
#[test]
fn refused_deferred_slices_do_not_end_the_writer_run() {
    let mut driver = Fake {
        gates: true,
        stamps: true,
        disk: 80,
        slice_refusal: Some("schema refused: missing done_criteria"),
        ..Fake::default()
    };
    let record = run(&mut driver, json!({}), "brief");
    assert_eq!(record["exit_code"], 0, "{record}");
    assert_eq!(record["writer_slices"]["head"], record["final_head"]);
    assert_eq!(
        record["writer_slices"]["error"],
        "schema refused: missing done_criteria"
    );
    assert_eq!(driver.pushed.len(), 1, "{record}");
}
