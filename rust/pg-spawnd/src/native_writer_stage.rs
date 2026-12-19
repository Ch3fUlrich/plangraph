use serde_json::{json, Value};

pub(super) fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub(super) fn record(record: &mut Value, stage: &str, head: &str, started: i64) {
    let Some(batch) = record["item_key"].as_str() else {
        return;
    };
    let ended = now().max(started);
    let row = json!({
        "action": "stage", "batch_key": batch, "stage": stage, "head": head,
        "attempt": started.max(1), "started_at_ms": started, "ended_at_ms": ended,
    });
    if !record["stage_timings"].is_array() {
        record["stage_timings"] = json!([]);
    }
    record["stage_timings"]
        .as_array_mut()
        .unwrap()
        .push(row.clone());
    if record["batch_steps_file"].is_string() {
        return;
    }
    let Ok(repo) = std::env::var("PG_LANDING_REPO") else {
        return;
    };
    let mut row = row;
    row["repo"] = json!(repo);
    let result = pg_spawnd::landing_journal::deliver(&row);
    if result.is_err() {
        eprintln!("landing stage {stage} pending keeper delivery");
    }
}

/// Publish the start time of an in-flight review even before it has a seat receipt.
pub(crate) fn review_started(record: &mut Value) {
    record["review_wait_started"] = json!(pg_worker_core::run::finalize::now());
    writer_place(record);
}

/// Stop reporting the review as in flight after its adapter returns.
pub(crate) fn review_finished(record: &mut Value) {
    if let Some(row) = record.as_object_mut() {
        row.remove("review_wait_started");
    }
    writer_place(record);
}

/// Publish one occupancy fact for the feeder and the local admission policy.
pub(super) fn writer_place(record: &mut Value) {
    record["writer_place_released"] =
        json!(record["capacity_wait"].is_object() || record["review_wait_started"].is_number());
}
