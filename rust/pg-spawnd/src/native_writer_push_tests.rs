use super::*;

/// A host cache refusal leaves the accepted head eligible for push-only resume.
#[test]
fn accepted_head_retries_host_cargo_preflight_without_a_writer_or_review() {
    let mut driver = Fake {
        push_failures: 1,
        push_error: Some("cargo push preflight: cache lease held"),
        ..fake()
    };
    let blocked = run(&mut driver, json!({}), "brief");
    assert_eq!(blocked["push_pending"], "final-head", "{blocked}");
    assert_eq!(driver.calls, [None]);
    assert_eq!(driver.reviews.len(), 1);

    let mut stale = blocked.clone();
    stale["push_pending"] = json!("other-head");
    let refused = run_resume(&mut driver, stale, "same-session", "retry");
    assert_eq!(refused["status"], "failed", "{refused}");
    assert_eq!(driver.pushed, ["final-head"]);
    assert_eq!(driver.calls, [None]);

    let done = run_resume(&mut driver, blocked, "same-session", "retry");
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(done["pushed"], "refs/heads/lane/fixture");
    assert!(done["push_pending"].is_null());
    assert_eq!(driver.pushed, ["final-head", "final-head"]);
    assert_eq!(driver.calls, [None]);
    assert_eq!(driver.reviews.len(), 1);
}

#[test]
fn push_gate_fix_turn_without_new_commit_keeps_the_refusal() {
    let mut driver = Fake {
        push_failures: 1,
        head_script: vec!["base", "final-head"],
        ..fake()
    };

    let record = run(&mut driver, json!({}), "brief");

    assert_eq!(record["status"], "failed", "{record}");
    assert_eq!(driver.pushed, ["final-head"]);
    assert_eq!(driver.reviews.len(), 1);
    assert_eq!(record["resumes"], 1);
    let reason = record["reason"].as_str().unwrap();
    assert!(reason.contains("no_commit"));
    assert!(reason.contains("pre-push: fixture scrub hit"));
}

#[test]
fn push_gate_fix_turn_reviews_and_pushes_the_new_commit() {
    let mut driver = Fake {
        push_failures: 1,
        ..fake()
    };

    let record = run(&mut driver, json!({}), "brief");

    assert_eq!(record["status"], "completed", "{record}");
    assert_eq!(driver.calls, [None, Some("same-session".into())]);
    assert!(driver.prompts[1].contains("pre-push: fixture scrub hit"));
    assert_eq!(driver.pushed, ["final-head", "final-head-2"]);
    assert_eq!(driver.stamped, driver.pushed);
    assert_eq!(record["review"]["head"], "final-head-2");
    assert_eq!(record["pushed"], "refs/heads/lane/fixture");
    assert_eq!(
        record["push_failures"][0]["output"],
        "pre-push: fixture scrub hit"
    );
}

#[test]
fn push_gate_fix_turn_stops_with_gate_output_when_the_budget_is_exhausted() {
    let mut driver = Fake {
        push_failures: 99,
        ..fake()
    };

    let record = run(&mut driver, json!({}), "brief");

    assert_eq!(driver.pushed.len(), 3);
    assert_eq!(record["status"], "failed");
    assert_eq!(record["exit_code"], 7);
    assert!(record["reason"]
        .as_str()
        .unwrap()
        .contains("pre-push: fixture scrub hit"));
    assert_eq!(record["push_failures"].as_array().unwrap().len(), 3);
    assert_eq!(record["final_head"], "final-head-3");
    assert!(record["pushed"].is_null());
}
