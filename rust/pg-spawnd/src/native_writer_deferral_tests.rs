use super::*;

/// A deferred head keeps its route when applying a steer that leaves HEAD unchanged.
#[test]
fn native_deferred_route_survives_a_steer_at_the_same_head() {
    let mut driver = Fake {
        defer_review_on: Some(1),
        steer_after_review: true,
        head_script: vec!["base", "final-head", "final-head"],
        ..fake()
    };
    let record = run(&mut driver, json!({}), "brief");
    assert_eq!(record["status"], "review_unseated", "{record}");
    assert_eq!(record["writer_checks_only"]["head"], "final-head");
    assert_eq!(driver.reviews.len(), 1);
    assert_eq!(driver.pushed, ["final-head"]);
}

/// A check-fix descendant of a deferred head must seek its own review route.
#[test]
fn alpha_regression_deferred_check_repairs_cannot_reuse_a_stale_acceptance() {
    let mut driver = Fake {
        defer_review_on: Some(1),
        fast_failures: 1,
        check_fix_lines: 10,
        ..fake()
    };
    let record = run(
        &mut driver,
        json!({"review":{"head":"previous-head","verdict":"ACCEPT"}}),
        "brief",
    );
    assert_eq!(driver.reviews.len(), 2);
    assert_eq!(record["writer_checks_only"]["head"], "final-head-2");
    assert_eq!(record["exit_code"], REVIEW_UNSEATED_EXIT);
}

/// In-flight seat results and a cooperative stop take priority over retry expiry.
#[test]
fn alpha_regression_review_deadline_preserves_a_finished_wait_result() {
    for refusal in [None, Some(STOPPED)] {
        let mut driver = Fake {
            review_delay: std::time::Duration::from_millis(500),
            review_refusal: refusal,
            ..fake()
        };
        let deadline = pg_worker_core::run::finalize::now() + 0.3;
        let result = review_round(&mut driver, &mut json!({}), "head", None, deadline);
        if refusal.is_some() {
            assert_eq!(result.unwrap_err(), (10, STOPPED.to_owned()));
        } else {
            assert!(
                matches!(result.unwrap(), ReviewRound::Report(review) if review["verdict"] == "ACCEPT")
            );
        }
    }
}

/// Batch completion refuses interactive commands before review or affected checks.
#[test]
fn batch_report_command_blocks_require_unattended_arguments() {
    for (status, refusal) in [
        (
            "DONE demo:ONE final-head\n```powershell\n$root = Read-Host 'Corpus root'\n```\n",
            Some("Read-Host"),
        ),
        (
            "DONE demo:ONE final-head\n~~~sh\nread -r root\n~~~\n",
            Some("read"),
        ),
        (
            "DONE demo:ONE final-head\n```sh\ninspect --root <corpus root>\n```\n",
            Some("placeholder"),
        ),
        (
            "DONE demo:ONE final-head\n```sh\ninspect --config config.toml\n```\n",
            None,
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let mut driver = Fake {
            statuses: vec![status],
            ..fake()
        };
        let record = run(
            &mut driver,
            json!({
                "item_keys": ["demo:ONE"],
                "writer_status_path": temp.path().join("status.txt"),
            }),
            "Batch writer\n# Run values\n# Items",
        );
        if let Some(refusal) = refusal {
            assert_eq!(record["exit_code"], 7, "{status}");
            assert!(record["reason"].as_str().unwrap().contains(refusal));
            assert!(driver.reviews.is_empty());
            assert!(driver.stamped.is_empty());
        } else {
            assert_eq!(record["exit_code"], 0, "{status}");
            assert_eq!(driver.reviews.len(), 1);
        }
    }
}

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
    assert_eq!(record["exit_code"], REVIEW_UNSEATED_EXIT);
    assert_eq!(record["status"], "review_unseated");
    assert_eq!(record["review_status"], "review_unseated");
    assert_eq!(record["final_head"], "final-head");
    assert_eq!(record["review_deferred_head"], record["final_head"]);
    assert_eq!(
        record["review_causes"][0]["reason"],
        "repository_review_tools_unavailable"
    );
    assert_eq!(record["review_causes"][1]["reason"], "limited");
    assert_eq!(record["review_rounds"], 0);
    assert_eq!(driver.reviews.len(), 1);
    assert_eq!(driver.pushed, ["final-head"]);
    assert_eq!(record["writer_checks_only"]["head"], "final-head");
    assert_eq!(record["fast_checks"]["status"], "passed");
}

#[test]
fn native_defers_when_no_repository_seat_remains_after_requested_changes() {
    let mut driver = Fake {
        verdicts: vec![("REQUEST_CHANGES", 1)],
        defer_review_on: Some(2),
        ..fake()
    };
    let record = run(&mut driver, json!({}), "brief");
    assert_eq!(record["exit_code"], REVIEW_UNSEATED_EXIT);
    assert_eq!(record["status"], "review_unseated");
    assert_eq!(record["review_status"], "review_unseated");
    assert_eq!(record["final_head"], "final-head-2");
    assert_eq!(record["review_rounds"], 1);
    assert_eq!(record["review"]["verdict"], "REQUEST_CHANGES");
    assert_eq!(driver.reviews.len(), 2);
    assert_eq!(driver.pushed, ["final-head-2"]);
}

#[test]
fn native_defers_on_a_retry_after_a_review_error() {
    let mut driver = Fake {
        fail_first_review: true,
        defer_review_on: Some(2),
        ..fake()
    };
    let record = run(&mut driver, json!({}), "brief");
    assert_eq!(record["status"], "review_unseated");
    assert_eq!(record["review_status"], "review_unseated");
    assert_eq!(record["review_rounds"], 0);
    assert_eq!(driver.reviews.len(), 2);
    assert_eq!(driver.pushed, ["final-head"]);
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

/// A saved deadline in the past refuses review before asking a seat to run.
#[test]
fn expired_review_deadline_does_not_request_a_seat() {
    let mut driver = fake();
    let result = review_round(&mut driver, &mut json!({}), "final-head", None, 0.0);
    let (exit, reason) = result.unwrap_err();
    assert_eq!(exit, REVIEW_UNSEATED_EXIT);
    assert!(reason.starts_with("review_deadline:"));
    assert!(driver.reviews.is_empty());
}

/// Admission refusals and expired review budgets release the writer without retrying.
#[test]
fn native_review_unseated_releases_the_writer_and_keeps_the_head() {
    for reason in [
        "two distinct review families unavailable: missing fixture-family",
        "seat_queue_timeout: fixture-family",
        "review_deadline: missing verdicts",
    ] {
        let mut driver = Fake {
            review_refusal: Some(reason),
            ..fake()
        };
        let live = json!({"status":"running","run_kind":"native-codex","role":"implement"});
        assert!(crate::native_writer_policy::live_writer(&live));
        let record = run(&mut driver, live, "brief");
        assert_eq!(record["status"], "review_unseated", "{record}");
        assert!(record["ended"].is_number());
        assert!(!crate::native_writer_policy::live_writer(&record));
        assert!(pg_worker_core::run_finished(&record).unwrap());
        assert_eq!(record["final_head"], "final-head");
        assert_eq!(record["alpha"]["writer"], "final-head");
        assert!(record["reason"].as_str().unwrap().contains(reason));
        assert_eq!(driver.reviews.len(), 1);
        assert!(driver.pushed.is_empty());
    }
}

/// Exhausted seats publish a checked head for independent review without a third attempt.
#[test]
fn native_defers_and_publishes_after_two_no_verdict_seats() {
    let mut driver = Fake {
        verdicts: vec![("no_verdict", 0), ("no_verdict", 0), ("ACCEPT", 0)],
        ..fake()
    };
    let record = run(&mut driver, json!({}), "brief");
    assert_eq!(driver.reviews.len(), 2);
    assert_eq!(record["exit_code"], 0, "{record}");
    assert_eq!(record["review_status"], "deferred_to_batch_seat");
    assert_eq!(record["review_deferred_head"], record["final_head"]);
    assert_eq!(record["review_deferred_reason"], "no_verdict");
    assert_eq!(record["status_line"], "DEFERRED");
    assert_eq!(driver.stamped, ["final-head"]);
    assert_eq!(driver.pushed, ["final-head"]);
    assert!(record["review"]["verdict"].is_null());
}

/// A red exact head stays local when its reviewers return no verdict.
#[test]
fn native_does_not_publish_an_unchecked_deferred_head() {
    let mut driver = Fake {
        verdicts: vec![("no_verdict", 0), ("no_verdict", 0), ("ACCEPT", 0)],
        fast_failures: 1,
        ..fake()
    };
    let record = run(&mut driver, json!({}), "brief");
    assert_eq!(driver.reviews.len(), 2);
    assert_eq!(record["exit_code"], 7, "{record}");
    assert_eq!(record["review_deferred_head"], record["final_head"]);
    assert!(driver.pushed.is_empty());
}

/// A previous unseated outcome cannot make an accepted resume defer alpha intake.
#[test]
fn alpha_regression_seated_resume_clears_terminal_review_fields() {
    let mut record = json!({"review_status":"review_unseated","review_alert":{"reason":"seat unavailable"},
        "terminal_error":"old","admission_step":"old","ended":42});
    clear_ended(&mut record, RESUME_REOPEN_FIELDS);
    assert!(record["review_status"].is_null());
    assert!(record["review_alert"].is_null());
    assert!(record["terminal_error"].is_null());
    assert!(record["admission_step"].is_null());

    let mut record =
        json!({"review_status":"review_unseated","review_alert":{"reason":"seat unavailable"}});
    record_review(&mut record, json!({"head":"head","verdict":"ACCEPT"}));
    assert!(record["review_status"].is_null());
    assert!(record["review_alert"].is_null());
}
