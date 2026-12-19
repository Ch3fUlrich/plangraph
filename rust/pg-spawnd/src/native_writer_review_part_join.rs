//! Convert a joined split review to the native writer's verdict and findings.
use pg_worker_core::review_split::{compact_receipt, validate_review_join, SeatVerdict};
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::Path};

/// Verify the family matrix, preserving the normal native writer evidence fields.
pub(crate) fn verdict(
    state: &Path,
    group: &Value,
    head: &str,
    writers: &[String],
) -> Result<Value, String> {
    let joined = validate_review_join(group, head, writers)?;
    let mut seats = Vec::new();
    let mut seen = BTreeSet::new();
    let mut merged = Vec::new();
    for record in group["seats"].as_array().into_iter().flatten() {
        if record["status"] != "completed" {
            continue;
        }
        let paths: Vec<String> = serde_json::from_value(record["review_group"]["paths"].clone())
            .map_err(|_| "split seat paths are invalid")?;
        let mut seat = super::review::scoped_review_record_verdict(
            state,
            record,
            record["head_sha"]
                .as_str()
                .ok_or("split seat head missing")?,
            &paths,
            record["chosen_leg"]["id"].as_str(),
        )?;
        let text = seat["text"].as_str().unwrap_or("");
        let retained = text
            .lines()
            .filter(|line| {
                crate::pre_review::finding_description(line).is_none()
                    || seen.insert((*line).trim().to_owned())
            })
            .collect::<Vec<_>>()
            .join("\n");
        merged.push(format!(
            "Review seat {} ({})\n{retained}",
            seat["run_id"], seat["leg"]
        ));
        seat["served_family"] = record["served_family"].clone();
        seat["served_model"] = record["served_model"].clone();
        seat["witness_kind"] = record["witness_kind"].clone();
        seats.push(seat);
    }
    let review = match joined {
        SeatVerdict::RequestChanges
            if seats
                .iter()
                .any(|seat| seat["verdict"] == "REQUEST_CHANGES") =>
        {
            "REQUEST_CHANGES"
        }
        SeatVerdict::Pass if seats.iter().all(|seat| seat["verdict"] == "ACCEPT") => "ACCEPT",
        _ => "no_verdict",
    };
    let mut result = seats
        .iter()
        .find(|seat| seat["run_id"] == group["receipt_run_id"])
        .or_else(|| seats.first())
        .cloned()
        .unwrap_or_else(|| json!({}));
    result["head"] = json!(head);
    result["verdict"] = json!(review);
    result["status"] = json!(if review == "no_verdict" {
        "no_verdict"
    } else {
        "completed"
    });
    result["seat_group"] = group["seat_group"].clone();
    result["seat_run_ids"] = json!(seats.iter().map(|seat| &seat["run_id"]).collect::<Vec<_>>());
    result["tested"] = json!(!seats.is_empty() && seats.iter().all(|seat| seat["tested"] == true));
    result["seats"] = json!(seats);
    result["review_parts_receipt"] = compact_receipt(group);
    result["text"] = json!(format!(
        "{}\n\nHEAD: {head}\nVERDICT: {review}\n",
        merged.join("\n\n")
    ));
    if review != "ACCEPT" {
        result.as_object_mut().unwrap().remove("accepted_at");
    }
    Ok(result)
}
