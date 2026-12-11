//! Review facts shared by local health reports and the fleet lifecycle journal.
use serde_json::{json, Value};

pub fn is_origin_copy(record: &Value) -> bool {
    record["origin_receipt"] == true || record["overflow_remote"] == true
}

pub fn completed(status: &Value) -> bool {
    matches!(
        status.as_str(),
        Some("completed" | "succeeded" | "terminated_after_answer")
    )
}

pub fn serving_leg(record: &Value) -> Option<&str> {
    let attempts = record["attempts"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let leg = match attempts
        .iter()
        .rev()
        .find(|row| row["status"].is_string() && row["status"] != "skipped")
    {
        Some(attempt) if completed(&attempt["status"]) => &attempt["leg"],
        None if attempts.is_empty() => &record["chosen_leg"],
        _ => return None,
    };
    leg["id"]
        .as_str()
        .or_else(|| leg.as_str())
        .filter(|id| !id.trim().is_empty())
}

pub fn active(record: &Value) -> bool {
    let status = &record["status"];
    if !record["started"].is_number()
        || matches!(
            status.as_str(),
            Some(
                "queued"
                    | "queue_claimed"
                    | "dry_run"
                    | "refused"
                    | "skipped"
                    | "planned"
                    | "stalled_no_leg"
            )
        )
    {
        return false;
    }
    let attempts = record["attempts"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    (completed(status) && attempts.is_empty())
        || (*status == "running" && record["pid"].as_u64().is_some_and(|pid| pid > 0))
        || attempts
            .iter()
            .any(|row| row["status"] == "running" || completed(&row["status"]))
}

pub fn fields(record: &Value) -> Value {
    let mut out = json!({});
    if is_origin_copy(record) {
        out["origin_receipt"] = json!(true);
        return out;
    }
    if record["role"] == "review" {
        out["review_activity"] = json!(active(record));
        if let Some(leg) = serving_leg(record).filter(|_| completed(&record["status"])) {
            out["review_terminal"] = json!({"leg":leg, "head":record["head_sha"],
                "keeper_bound": !record["request"]["verdict_binding"].is_null()
                    || !record["review_binding_error"].is_null()});
        }
    }
    if record["run_kind"] == "native-codex" && record["role"] == "implement" {
        if let Some(reviews) = record["reviews"].as_array() {
            out["native_review_rounds"] = json!(reviews.iter().map(|row| {
                let mut summary = json!({"run_id":row["run_id"], "leg":row["leg"],
                    "head":row["head"], "verdict":row["verdict"], "accepted_at":row["accepted_at"]});
                if let Some(acceptance) = row["head_acceptance"].as_object() {
                    summary["head_acceptance"] = json!({"head":acceptance.get("head"),
                        "accepted_at":acceptance.get("accepted_at"), "seat_runs":acceptance.get("seat_runs")});
                }
                if row["review_parts_receipt"].is_object() {
                    summary["review_parts_receipt"] = row["review_parts_receipt"].clone();
                }
                if row["seat_group"].is_string() {
                    summary["seat_group"] = row["seat_group"].clone();
                    summary["seat_run_ids"] = row["seat_run_ids"].clone();
                    summary["seats"] = json!(row["seats"].as_array().into_iter().flatten().map(|seat| json!({
                        "run_id":seat["run_id"], "leg":seat["leg"], "verdict":seat["verdict"],
                    })).collect::<Vec<_>>());
                }
                summary
            }).collect::<Vec<_>>());
        }
    }
    out
}
