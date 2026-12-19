use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const WINDOW: f64 = 24.0 * 3600.0;
const LIMIT: usize = 3;

/// Use the last started attempt, falling back to the chosen leg for summarized records.
pub(super) fn leg(record: &Value) -> Option<&str> {
    record["attempts"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .rev()
                .find(|row| row.is_object() && row["status"] != "skipped")
        })
        .and_then(|row| row["leg"]["id"].as_str().or_else(|| row["leg"].as_str()))
        .or_else(|| record["chosen_leg"]["id"].as_str())
}

/// Count explicit no-verdict endings and reset on a successful review.
fn outcome(record: &Value) -> Option<bool> {
    let reason = record["reason"].as_str().unwrap_or_default();
    let result = record["review_result"].as_str();
    let completed = matches!(
        record["status"].as_str(),
        Some("completed" | "succeeded" | "terminated_after_answer")
    );
    let muse_silent = matches!(
        record["status"].as_str(),
        Some("failed" | "timeout" | "stalled")
    ) && matches!(
        reason,
        "muse_timeout" | "muse_no_terminal_answer" | "muse_exit"
    );
    if muse_silent
        || reason == "no_verdict"
        || reason.starts_with("no_verdict:")
        || (completed && matches!(result, Some("empty_reply" | "missing_verdict")))
    {
        Some(true)
    } else if completed && record["review_status"] != "no_verdict" {
        Some(false)
    } else {
        None
    }
}

/// Derive open suppression windows from the same durable records as the route's health report.
fn streaks(records: &[Value], now: f64) -> BTreeMap<&str, f64> {
    let mut outcomes = Vec::new();
    for record in records {
        if record["role"] != "review" {
            continue;
        }
        let Some(ended) = record["ended"]
            .as_f64()
            .filter(|ended| (0.0..2.0 * WINDOW).contains(&(now - ended)))
        else {
            continue;
        };
        if let (Some(id), Some(leg), Some(silent)) =
            (record["run_id"].as_str(), leg(record), outcome(record))
        {
            outcomes.push((ended, id, leg, silent));
        }
    }
    outcomes.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    let mut seen = BTreeSet::new();
    let mut per_leg = BTreeMap::new();
    for (ended, id, leg, silent) in outcomes {
        if seen.insert(id) {
            per_leg
                .entry(leg)
                .or_insert_with(Vec::new)
                .push((ended, silent));
        }
    }
    per_leg
        .into_iter()
        .filter_map(|(leg, rows)| {
            let recent = rows.get(..LIMIT)?;
            let until = recent[0].0 + WINDOW;
            (now < until
                && recent[0].0 - recent[LIMIT - 1].0 < WINDOW
                && recent.iter().all(|row| row.1))
            .then_some((leg, until))
        })
        .collect()
}

/// Remove suppressed legs and their coverage from an automatic review plan.
pub(crate) fn suppress(plan: &mut Value, records: &[Value], now: f64) {
    let suppressed = streaks(records, now);
    if suppressed.is_empty() {
        return;
    }
    let Some(legs) = plan.get_mut("legs").and_then(Value::as_array_mut) else {
        return;
    };
    if legs.iter().all(|leg| {
        leg["id"]
            .as_str()
            .is_some_and(|id| suppressed.contains_key(id))
    }) {
        return;
    }
    let mut skipped = Vec::new();
    legs.retain(|leg| {
        let Some(id) = leg["id"].as_str() else {
            return true;
        };
        let Some(until) = suppressed.get(id) else {
            return true;
        };
        skipped.push(json!({"leg":id,"reason":"no_verdict_leg",
            "evidence":{"kind":"no_verdict_leg","runs":LIMIT,"until":until}}));
        false
    });
    if skipped.is_empty() {
        return;
    }
    plan["first_leg"] = legs[0].clone();
    if !plan["skipped"].is_array() {
        plan["skipped"] = json!([]);
    }
    plan["skipped"].as_array_mut().unwrap().extend(skipped);
    if plan["review_seats"]
        .as_array()
        .is_some_and(|seats| seats.len() >= 2 && seats.iter().any(crate::muse::is_muse))
    {
        plan["muse_pair_slots"] = plan["review_seats"].clone();
    }
    for (field, key) in [("review_seats", "id"), ("seat_coverage", "leg")] {
        if let Some(rows) = plan.get_mut(field).and_then(Value::as_array_mut) {
            rows.retain(|row| {
                row[key]
                    .as_str()
                    .is_none_or(|id| !suppressed.contains_key(id))
            });
        }
    }
    if let Some(candidates) = plan
        .get_mut("smart_review_candidates")
        .and_then(Value::as_array_mut)
    {
        candidates.retain(|id| id.as_str().is_none_or(|id| !suppressed.contains_key(id)));
    }
}
