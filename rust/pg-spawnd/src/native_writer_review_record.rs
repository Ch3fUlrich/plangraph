//! Native review record fields shared by legacy and batch writer execution.
use serde_json::{json, Value};

pub(crate) fn record_review(record: &mut Value, review: Value) {
    record["review_rounds"] = json!(record["review_rounds"].as_u64().unwrap_or(0) + 1);
    let mut summary = json!({"head":review["head"], "run_id":review["run_id"], "verdict":review["verdict"],
        "host":review["host"], "leg":review["leg"], "harness":review["harness"],
        "review_base":record["review_base"], "accepted_at":review["accepted_at"]});
    if let Some(group) = review.get("seat_group") {
        summary["seat_group"] = group.clone();
        summary["seat_run_ids"] = review["seat_run_ids"].clone();
        if let Some(seats) = review["seats"].as_array() {
            summary["seats"] = json!(seats
                .iter()
                .map(|seat| json!({
                    "run_id":seat["run_id"], "leg":seat["leg"], "host":seat["host"],
                    "verdict":seat["verdict"], "accepted_at":seat["accepted_at"],
                }))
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

/// Preserve the seat evidence and writer identity for the exact accepted head.
pub(crate) fn record_head_acceptance(record: &mut Value, head: &str) -> bool {
    let review = &record["review"];
    let seat_runs = if review["seat_group"].is_string() {
        crate::native_writer_host::review_group::run_ids(review).ok()
    } else {
        review["run_id"]
            .as_str()
            .filter(|id| pg_worker_core::run::record::valid_run_id(id))
            .map(|id| vec![id.to_owned()])
    };
    if let Some(seat_runs) = seat_runs.filter(|_| review["head"] == head) {
        let accepted_at = pg_worker_core::run::finalize::now();
        let mut acceptance = json!({"head":head, "accepted_at":accepted_at, "seat_runs":seat_runs});
        if let (Some(session_id), Some(cwd)) =
            (record["session_id"].as_str(), record["cwd"].as_str())
        {
            acceptance["writer"] = json!({"session_id":session_id, "cwd":cwd});
        }
        let summary = record["reviews"]
            .as_array_mut()
            .unwrap()
            .last_mut()
            .unwrap();
        summary["head_acceptance"] = acceptance;
        return true;
    }
    false
}
