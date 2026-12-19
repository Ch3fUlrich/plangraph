//! Native review record fields shared by legacy and batch writer execution.
use pg_worker_core::batch_steps::{
    Review, ReviewRouteCause, ReviewRouteKind, ReviewRouteStage, Verdict,
};
use serde_json::{json, Value};

/// A deferred route binds only a receipt and successful checks for the submitted head.
#[test]
fn alpha_regression_deferred_push_requires_exact_green_head() {
    for (receipt_head, checked_head, status) in [
        ("stale", "head", "passed"),
        ("head", "stale", "passed"),
        ("head", "head", "failed"),
    ] {
        let mut record = json!({"fast_checks":{"head":checked_head,"status":status}});
        let accepted = json!({"head":receipt_head,"status":super::REVIEW_DEFERRED});
        assert!(admit_batch_push(&mut record, "head", accepted).is_err());
        assert!(record["writer_checks_only"].is_null());
    }
    let mut record = json!({"fast_checks":{"head":"head","status":"passed"}});
    let accepted = json!({"head":"head","status":super::REVIEW_DEFERRED});
    assert!(admit_batch_push(&mut record, "head", accepted).is_ok());
    assert_eq!(record["writer_checks_only"]["head"], "head");
}

/// Record a check-only acceptance for a genuine empty review route at this exact head.
pub(crate) fn record_writer_checks_only(record: &mut Value, head: &str) {
    record["writer_checks_only"] = json!({
        "head": head,
        "accepted_at": pg_worker_core::run::finalize::now(),
    });
}

/// Issue a batch checkpoint for an empty review route without recording a review seat.
pub(crate) fn offer_writer_checks(
    record: &mut Value,
    head: &str,
    writer: &str,
    run: &Value,
) -> Option<Review> {
    if run["head"] != head || !checks_only_route(run) {
        return None;
    }
    record
        .as_object_mut()
        .unwrap()
        .remove("batch_deferred_review");
    record_deferred_route(record, run);
    let mut run = run.clone();
    run["run_id"] = json!(writer);
    run["verdict"] = json!("ACCEPT");
    record["batch_review_receipts"][writer] = run;
    Some(Review {
        verdict: Verdict::Accept,
        review: writer.to_owned(),
    })
}

/// Store the exact reason the launcher offered no reviewer.
pub(super) fn record_deferred_route(record: &mut Value, review: &Value) {
    clear_deferred_route(record);
    bind_deferred_route(
        record,
        review["head"].clone(),
        review["cause"]
            .get("reasons")
            .unwrap_or(&review["causes"])
            .clone(),
    );
    if let Some(reason) = review.get("deferred_reason") {
        record["review_deferred_reason"] = reason.clone();
    } else {
        record
            .as_object_mut()
            .unwrap()
            .remove("review_deferred_reason");
    }
}

/// A checks-only publication remains unseated after the push succeeds.
pub(super) fn unseated_exit(record: &Value) -> (i32, String) {
    (
        super::REVIEW_UNSEATED_EXIT,
        format!(
            "review route has no eligible seats: {}",
            record["review_causes"]
        ),
    )
}

/// Locate deferred evidence, including a checks-only receipt from an older writer.
pub(crate) fn deferred_head(record: &Value) -> Option<&str> {
    record["review_deferred_head"]
        .as_str()
        .or_else(|| record["review_deferred"]["head"].as_str())
        .or_else(|| record["writer_checks_only"]["head"].as_str())
}

/// Identify a deferred head that exhausted the in-worker verdict budget.
pub(super) fn exhausted_verdicts(record: &Value) -> bool {
    record["review_deferred_reason"] == "no_verdict"
        || record["review_deferred"]["reason"] == "no_verdict"
}

/// Remove deferred route evidence once a seat returns a verdict.
pub(super) fn clear_deferred_route(record: &mut Value) {
    if matches!(
        record["review_status"].as_str(),
        Some(super::REVIEW_DEFERRED | super::REVIEW_UNSEATED)
    ) || deferred_head(record).is_some()
    {
        for field in [
            "review_status",
            "review_alert",
            "review_deferred_head",
            "review_deferred_base",
            "review_cause",
            "review_prior_attempt",
            "review_deferred_reason",
            "review_deferred",
            "review_causes",
            "writer_checks_only",
        ] {
            record.as_object_mut().unwrap().remove(field);
        }
    }
}

/// Identify legacy empty previews eligible for the train's checks-only publication.
pub(crate) fn checks_only_route(review: &Value) -> bool {
    if review["status"] != super::REVIEW_DEFERRED {
        return false;
    }
    if review["cause"].is_null() {
        return true;
    }
    route_cause(review).is_ok_and(|cause| {
        cause.kind == ReviewRouteKind::Policy
            && cause.stage == ReviewRouteStage::RoutePreview
            && cause.reason == "no_eligible_review_route"
            && !cause.reasons.is_empty()
            && review["explicit_refusal"] != true
    })
}

/// Decode the native review transport's typed cause.
pub(crate) fn route_cause(review: &Value) -> Result<ReviewRouteCause, String> {
    serde_json::from_value::<ReviewRouteCause>(review["cause"].clone())
        .ok()
        .filter(ReviewRouteCause::valid)
        .ok_or_else(|| "deferred review did not return a valid routing cause".into())
}

/// Bind the reason to the current head and clear any authority to publish it.
pub(crate) fn record_deferral(record: &mut Value, head: &str, cause: &ReviewRouteCause) {
    bind_deferred_route(record, json!(head), json!(cause.reasons));
    record["review_deferred_base"] = record["review_base"].clone();
    record["review_cause"] = json!(cause);
    record["status_line"] = json!("DEFERRED");
    super::push::retire_intent(record);
    let remove_review = record["review"]["head"] == head || record["review"]["verdict"] == "ACCEPT";
    let fields = record.as_object_mut().expect("native writer record");
    for field in [
        "check_fix_from",
        "accepted_check_fix",
        "review_deferred_reason",
        "review_deferred",
        "writer_checks_only",
        "review_test_status",
        "pushed",
    ] {
        fields.remove(field);
    }
    if remove_review {
        fields.remove("review");
    }
    for review in record["reviews"].as_array_mut().into_iter().flatten() {
        if review["head_acceptance"]["head"] == head {
            if let Some(fields) = review.as_object_mut() {
                fields.remove("head_acceptance");
            }
        }
    }
}

/// Bind the diagnostic evidence shared by both review deferral outcomes.
fn bind_deferred_route(record: &mut Value, head: Value, reasons: Value) {
    record["review_status"] = json!(super::REVIEW_DEFERRED);
    record["review_deferred_head"] = head;
    record["review_causes"] = reasons;
}

/// Test the fast-check result against the accepted or deferred head.
fn passed_checks(record: &Value, head: &str) -> bool {
    record["fast_checks"]["head"] == head && record["fast_checks"]["status"] == "passed"
}

/// Bind the checked batch head to either a reviewed acceptance or its deferred route.
pub(crate) fn admit_batch_push(
    record: &mut Value,
    head: &str,
    accepted: Value,
) -> Result<(), String> {
    if !record["review_cause"].is_null() && deferred_head(record) == Some(head) {
        return Err(format!("push requires a reviewed head: {head}"));
    }
    if accepted["status"] == super::REVIEW_DEFERRED {
        if !checks_only_route(&accepted) || accepted["head"] != head || !passed_checks(record, head)
        {
            return Err(
                "deferred head requires its matching receipt and passed fast checks".into(),
            );
        }
        record_deferred_route(record, &accepted);
        record_writer_checks_only(record, head);
    } else {
        record["review"] = accepted;
        if !record_head_acceptance(record, head) {
            return Err("accepted head has no native review seat evidence".into());
        }
        clear_deferred_route(record);
    }
    Ok(())
}

/// Keep the seat decision available to schedule checks and record a provisional round verdict.
pub(crate) fn record_review(record: &mut Value, review: Value) {
    clear_deferred_route(record);
    record["review_rounds"] = json!(record["review_rounds"].as_u64().unwrap_or(0) + 1);
    let verdict = if review["verdict"] == "ACCEPT" {
        json!("needs-check")
    } else {
        review["verdict"].clone()
    };
    let mut summary = json!({"head":review["head"], "run_id":review["run_id"], "verdict":verdict,
        "host":review["host"], "leg":review["leg"], "harness":review["harness"],
        "review_base":record["review_base"], "accepted_at":review["accepted_at"]});
    if let Some(text) = review["text"].as_str() {
        summary["high_med"] = json!(super::high_med(text));
    }
    if let Some(group) = review.get("seat_group") {
        summary["seat_group"] = group.clone();
        summary["seat_run_ids"] = review["seat_run_ids"].clone();
        if let Some(seats) = review["seats"].as_array() {
            summary["seats"] = json!(seats
                .iter()
                .map(|seat| {
                    let mut summary = json!({
                        "run_id":seat["run_id"], "leg":seat["leg"], "host":seat["host"],
                        "verdict":seat["verdict"], "accepted_at":seat["accepted_at"],
                        "witness_kind":seat["witness_kind"],
                    });
                    if let Some(note) = seat.get("family_note") {
                        summary["family_note"] = note.clone();
                    }
                    summary
                })
                .collect::<Vec<_>>());
        }
        if let Some(replaced) = review.get("replaced_run") {
            summary["replaced_run"] = replaced.clone();
        }
    }
    record["review"] = review;
    if record["reviews"].as_array().is_none() {
        record["reviews"] = json!([]);
    }
    record["reviews"].as_array_mut().unwrap().push(summary);
}

/// Bind an ACCEPT to the exact head's validated check result and preserve the seat evidence.
pub(crate) fn record_head_acceptance(record: &mut Value, head: &str) -> bool {
    let review = &record["review"];
    let checks = &record["fast_checks"];
    if review["verdict"] != "ACCEPT"
        || review["head"] != head
        || !passed_checks(record, head)
        || deferred_head(record) == Some(head)
    {
        return false;
    }
    let seat_runs = if review["seat_group"].is_string() {
        crate::native_writer_host::review_group::run_ids(review).ok()
    } else {
        review["run_id"]
            .as_str()
            .filter(|id| pg_worker_core::run::record::valid_run_id(id))
            .map(|id| vec![id.to_owned()])
    };
    if let Some(seat_runs) = seat_runs {
        let accepted_at = pg_worker_core::run::finalize::now();
        let mut acceptance = json!({
            "head":head, "accepted_at":accepted_at, "seat_runs":seat_runs, "fast_checks":checks,
        });
        if let (Some(session_id), Some(cwd)) =
            (record["session_id"].as_str(), record["cwd"].as_str())
        {
            acceptance["writer"] = json!({"session_id":session_id, "cwd":cwd});
        }
        let Some(summary) = record["reviews"]
            .as_array_mut()
            .and_then(|rows| rows.last_mut())
            .filter(|row| row["head"] == head)
        else {
            return false;
        };
        summary["verdict"] = json!("ACCEPT");
        summary["head_acceptance"] = acceptance;
        return true;
    }
    false
}
