//! Compact projections at the MCP boundary.
use crate::placement::Args;
use pg_worker_core::run::record::valid_run_id;
use serde_json::{json, Map, Value};
use std::path::Path;

const REPLY_BYTES: usize = 4096;
const STATUS_BYTES: usize = 2000;

/// Collect fields in priority order within the serialized receipt budget.
struct Receipt {
    fields: Map<String, Value>,
    remaining: usize,
    limit: usize,
}

impl Receipt {
    /// Reserve space for braces and keep the serialized receipt strictly below the limit.
    fn new() -> Self {
        Self::with_limit(REPLY_BYTES)
    }

    /// Reserve space for braces and commas in the compact JSON.
    fn with_limit(limit: usize) -> Self {
        Self {
            fields: Map::new(),
            remaining: limit - 3,
            limit,
        }
    }

    /// Admit a field only if it fits, including JSON escaping and separators.
    fn add(&mut self, key: &str, value: &Value) {
        if value.is_null() || self.fields.contains_key(key) {
            return;
        }
        let cost = key.len() + value.to_string().len() + 4;
        if cost <= self.remaining {
            self.remaining -= cost;
            self.fields.insert(key.into(), value.clone());
        }
    }

    /// Preserve the compact receipt limits even when pretty printing adds whitespace.
    fn text(self) -> String {
        let value = Value::Object(self.fields);
        let pretty = serde_json::to_string_pretty(&value).expect("JSON value");
        if pretty.len() < self.limit && pretty.lines().count() <= 40 {
            pretty
        } else {
            value.to_string()
        }
    }

    /// Budget for an empty array alongside its maximum possible omission count.
    fn array_metadata(key: &str, value: &Value) -> usize {
        value.as_array().map_or(0, |rows| {
            key.len() * 2 + "_omitted".len() + rows.len().to_string().len() + 10
        })
    }

    /// Keep as many child receipts as the remaining response can hold.
    fn add_array_prefix(&mut self, key: &str, value: &Value) {
        let Some(rows) = value.as_array() else {
            return;
        };
        let omitted_key = format!("{key}_omitted");
        let mut room = self
            .remaining
            .saturating_sub(Self::array_metadata(key, value));
        let kept: Vec<_> = rows
            .iter()
            .map_while(|row| {
                room = room.checked_sub(row.to_string().len() + 1)?;
                Some(row.clone())
            })
            .collect();
        if kept.len() < rows.len() {
            self.add(&omitted_key, &json!(rows.len() - kept.len()));
        }
        self.add(key, &Value::Array(kept));
    }
}

/// Add the selected leg, ordered leg IDs, and bounded skip evidence from a route plan.
fn plan_fields(receipt: &mut Receipt, plan: &Value) {
    if let Some(id) = plan["first_leg"]["id"].as_str() {
        receipt.add("first_leg", &json!({"id": id}));
    }
    for key in ["review_seats", "legs"] {
        if let Some(rows) = plan[key].as_array() {
            let mut remaining = 512_usize;
            let ids: Vec<_> = rows
                .iter()
                .filter_map(|row| row["id"].as_str())
                .map(|id| json!({"id": id}))
                .map_while(|row| {
                    remaining = remaining.checked_sub(row.to_string().len() + 1)?;
                    Some(row)
                })
                .collect();
            receipt.add(key, &json!(ids));
        }
    }
    if let Some(skipped) = plan["skipped"].as_array() {
        receipt.add("skipped_count", &json!(skipped.len()));
        let summary = skipped
            .iter()
            .take(25)
            .filter_map(|row| {
                let leg: String = row["leg"]
                    .as_str()?
                    .lines()
                    .next()?
                    .chars()
                    .take(80)
                    .collect();
                let reason = row["reason"].as_str()?.lines().next()?;
                let reason: String = pg_worker_core::redact::redact(reason)
                    .chars()
                    .take(64)
                    .collect();
                Some(format!("{leg}:{reason}"))
            })
            .collect::<Vec<_>>()
            .join(", ");
        let end = summary.floor_char_boundary(1024);
        if end > 0 {
            receipt.add("skipped", &json!(&summary[..end]));
        }
    }
}

/// Render the adapter's full route plan or its compact MCP projection.
pub(crate) fn route_text(text: String, args: &Args) -> Result<String, crate::errors::ToolError> {
    if args.get("verbose") == Some(&Value::Bool(true)) {
        return Ok(text);
    }
    let plan: Value = serde_json::from_str(&text)
        .map_err(|_| crate::errors::ToolError::Internal("invalid route plan".into()))?;
    let mut receipt = Receipt::new();
    receipt.add("role", args.get("role").unwrap_or(&json!("implement")));
    for key in ["work_mode", "work_mode_reason", "ok", "status"] {
        receipt.add(key, &plan[key]);
    }
    let card = args.get("card").unwrap_or(&Value::Null);
    receipt.add("item_key", card.get("item_key").unwrap_or(&card["item"]));
    receipt.add("base", &card["diff_ref"]["base"]);
    receipt.add("head", &card["diff_ref"]["head"]);
    plan_fields(&mut receipt, &plan);
    Ok(receipt.text())
}

/// Render a spawn receipt with route details, or the full saved record on request.
pub(crate) fn spawn_text(record: Value, state: &Path, verbose: bool) -> String {
    if verbose {
        return mcp_run_text(record, state, true);
    }
    let mut receipt = Receipt::new();
    let run = mcp_receipt(&record, state);
    for key in [
        "run_id",
        "status",
        "host",
        "leg",
        "head_sha",
        "wait_cmd",
        "record_path",
    ] {
        receipt.add(key, &run[key]);
    }
    if let Some(id) = record["chosen_leg"]["id"].as_str() {
        receipt.add("chosen_leg", &json!({"id": id}));
    }
    for key in ["role", "item_key", "checked_base_sha", "admission_step"] {
        receipt.add(key, &record[key]);
    }
    receipt.add(
        "base_sha",
        record
            .get("base_sha")
            .filter(|value| value.is_string())
            .unwrap_or(&record["run_worktree"]["base_sha"]),
    );
    receipt.add("fetch_cmd", &run["fetch_cmd"]);
    add_reason(&mut receipt, &run);
    for key in ["job_id", "served_model_mismatch", "seat_group", "run_ids"] {
        receipt.add(key, &run[key]);
    }
    plan_fields(&mut receipt, record.get("plan").unwrap_or(&record));
    if !receipt.fields.contains_key("skipped_count") {
        plan_fields(&mut receipt, &record);
    }
    receipt.text()
}

/// Keep a bounded diagnostic within the compact JSON receipt.
fn add_reason(receipt: &mut Receipt, run: &Value) {
    if let Some(reason) = run["reason"].as_str() {
        receipt.add(
            "reason",
            &json!(reason.chars().take(160).collect::<String>()),
        );
    }
}

/// Render an MCP receipt without including the route plan or model output.
fn mcp_receipt(record: &Value, state: &Path) -> Value {
    let mut receipt = serde_json::Map::new();
    let fields = [
        ("run_id", &record["run_id"]),
        ("job_id", &record["job_id"]),
        ("status", &record["status"]),
        ("host", &record["host"]),
        ("leg", &record["chosen_leg"]["id"]),
        ("head_sha", &record["final_head"]),
        ("reason", &record["reason"]),
        ("fetch_cmd", &record["fetch_cmd"]),
        ("seat_group", &record["seat_group"]),
    ];
    for (key, value) in fields.into_iter().chain([
        ("leg", &record["completion"]["leg"]),
        ("leg", &record["plan"]["first_leg"]["id"]),
        ("head_sha", &record["completion"]["head_sha"]),
        ("head_sha", &record["head_sha"]),
        ("reason", &record["error"]),
        ("reason", &record["placement"]["reason"]),
    ]) {
        if let Some(value) = value.as_str().filter(|value| !value.is_empty()) {
            receipt
                .entry(key)
                .or_insert_with(|| Value::String(value.chars().take(2048).collect()));
        }
    }
    if record["served_model_mismatch"] == true {
        receipt.insert("served_model_mismatch".into(), Value::Bool(true));
    }
    if let Some(id) = record["run_id"].as_str().filter(|id| valid_run_id(id)) {
        let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
        receipt.insert(
            "wait_cmd".into(),
            serde_json::json!(format!(
                "plangraph-spawn --state {} wait {id}",
                quote(&state.to_string_lossy())
            )),
        );
        receipt.insert(
            "record_path".into(),
            serde_json::json!(state.join("runs").join(id).join("record.json")),
        );
    }
    if let Some(seats) = record["seats"]
        .as_array()
        .or_else(|| record["writers"].as_array())
    {
        let ids: Vec<_> = seats
            .iter()
            .filter_map(|row| row["run_id"].as_str())
            .collect();
        receipt.insert("run_ids".into(), serde_json::json!(ids));
    }
    if let Some(jobs) = record["jobs"].as_array() {
        receipt.insert(
            "jobs".into(),
            serde_json::json!(jobs
                .iter()
                .map(|row| mcp_receipt(row, state))
                .collect::<Vec<_>>()),
        );
    }
    Value::Object(receipt)
}

/// Encode full records on request and keep default status, result and cancel under 2 KB.
pub(crate) fn mcp_run_text(payload: Value, state: &Path, verbose: bool) -> String {
    if verbose {
        return serde_json::to_string_pretty(&payload).expect("JSON value");
    }
    let run = mcp_receipt(&payload, state);
    let mut receipt = Receipt::with_limit(STATUS_BYTES);
    let arrays = ["run_ids", "jobs"];
    receipt.remaining -= arrays
        .iter()
        .map(|key| Receipt::array_metadata(key, &run[*key]))
        .sum::<usize>();
    for key in ["run_id", "job_id", "status", "host", "leg"] {
        receipt.add(key, &run[key]);
    }
    add_reason(&mut receipt, &run);
    receipt.add("admission_step", &payload["admission_step"]);
    for key in [
        "head_sha",
        "seat_group",
        "wait_cmd",
        "record_path",
        "fetch_cmd",
    ] {
        receipt.add(key, &run[key]);
    }
    receipt.add("served_model_mismatch", &run["served_model_mismatch"]);
    for key in arrays {
        receipt.remaining += Receipt::array_metadata(key, &run[key]);
        receipt.add_array_prefix(key, &run[key]);
    }
    receipt.text()
}

#[cfg(test)]
#[test]
fn round_two_spawn_receipt_keeps_base_separate_from_head() {
    let receipt = mcp_receipt(
        &json!({"status":"running","base_sha":"fixture-base","run_worktree":{"base_sha":"fixture-base"}}),
        Path::new("."),
    );
    assert!(receipt["head_sha"].is_null());
}

/// Long seat lists leave room to say which job receipts were omitted.
#[test]
fn compact_status_counts_omitted_job_receipts() {
    let seats = (0..50)
        .map(|idx| json!({"run_id":format!("run-{idx:032x}")}))
        .collect::<Vec<_>>();
    let jobs = (0..24)
        .map(|idx| json!({"job_id":format!("job-{idx:032x}"),"status":"running"}))
        .collect::<Vec<_>>();
    let text = mcp_run_text(
        json!({"status":"running", "seats":seats, "jobs":jobs}),
        Path::new("."),
        false,
    );
    assert!(text.len() < STATUS_BYTES);
    let compact: Value = serde_json::from_str(&text).unwrap();
    let retained = compact["jobs"].as_array().unwrap().len();
    assert_eq!(
        compact["jobs_omitted"].as_u64().unwrap_or(0) as usize + retained,
        24
    );
}

/// Route detail cannot crowd out a refusal reason or its fetch command.
#[test]
fn alpha_regression_spawn_preserves_reason_and_fetch() {
    let plan = json!({
        "first_leg":{"id":"review"},
        "legs":vec![json!({"id":"l".repeat(70)}); 7],
        "review_seats":vec![json!({"id":"s".repeat(70)}); 7],
        "skipped":vec![json!({"leg":"x".repeat(80),"reason":"y".repeat(64)}); 25]
    });
    let text = spawn_text(
        json!({"run_id":"fixture", "plan":plan,
        "reason":format!("refusal {}", "é".repeat(1000)), "fetch_cmd":"git fetch fixture"}),
        Path::new("."),
        false,
    );
    let result: Value = serde_json::from_str(&text).unwrap();
    assert!(text.len() < REPLY_BYTES);
    assert!(result["reason"].as_str().unwrap().starts_with("refusal "));
    assert_eq!(result["fetch_cmd"], "git fetch fixture");
}
