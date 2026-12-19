//! Read the immutable run identities and counted history for a single batch ledger.
use super::{refused, INITIAL};
use crate::errors::ToolError;
use pg_spawnd::record_file::{read_json, ReadError};
use pg_worker_core::run::record::valid_run_id;
use serde_json::Value;
use std::path::Path;

pub(crate) fn ledger_identity(value: &Value) -> Option<&str> {
    value["batch_key"]
        .as_str()
        .or_else(|| value["item_key"].as_str())
}

/// A terminal status with surviving processes still owns the batch.
pub(crate) fn released(record: &Value) -> bool {
    pg_worker_core::run_finished(record).unwrap_or(false)
}

pub(crate) fn batch_runs(state: &Path, batch: &str) -> Result<Vec<Value>, ToolError> {
    let mut runs = Vec::new();
    match std::fs::read_dir(state.join("runs")) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|_| refused("round_history_unavailable"))?;
                let name = entry.file_name();
                let Some(id) = name.to_str().filter(|s| s.starts_with("run-")) else {
                    continue;
                };
                // The ledger uses saved evidence and never refreshes a remote receipt.
                let record = match read_json(&entry.path().join("record.json")) {
                    Ok(record) if valid_run_id(id) && record.is_object() => record,
                    Err(ReadError::Missing) => continue,
                    _ => return Err(refused("round_history_unavailable")),
                };
                if record["role"] == "implement"
                    && ledger_identity(&record) == Some(batch)
                    && !(record["round_void"] == true
                        && released(&record)
                        && record["status"] != "completed")
                    && !matches!(record["status"].as_str(), Some("dry_run" | "refused"))
                {
                    if (record["round_cause"] == INITIAL || record["writer_round"].is_u64())
                        && record["run_id"] != id
                    {
                        return Err(refused("round_history_unavailable"));
                    }
                    runs.push(record);
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(refused("round_history_unavailable")),
    }
    Ok(runs)
}

/// Read both standalone fixes and fix turns durably owned by a native run.
pub(super) fn numbered_rounds(
    runs: impl IntoIterator<Item = Value>,
) -> Result<Vec<Value>, ToolError> {
    let mut rounds = Vec::new();
    for run in runs {
        let mut observed_top = false;
        if let Some(native) = run.get("native_fix_rounds") {
            let native = native
                .as_array()
                .filter(|_| run["run_kind"] == "native-codex")
                .ok_or_else(|| refused("round_history_invalid"))?;
            for (index, mut turn) in native.iter().cloned().enumerate() {
                if turn["writer_round"]
                    .as_u64()
                    .is_none_or(|number| number == 0)
                {
                    return Err(refused("round_history_invalid"));
                }
                for field in ["run_id", "round_item_key", "round_pr", "round_escalation"] {
                    if let Some(value) = run.get(field) {
                        turn[field] = value.clone();
                    }
                }
                if index + 1 == native.len() || turn["status"].is_null() {
                    for field in [
                        "status",
                        "ended",
                        "survivors",
                        "reason",
                        "recovered_head",
                        "recovery_discarded",
                    ] {
                        if let Some(value) = run.get(field).filter(|_| turn.get(field).is_none()) {
                            turn[field] = value.clone();
                        }
                    }
                }
                observed_top |= run["writer_round"] == turn["writer_round"];
                turn["native_round"] = Value::Bool(true);
                rounds.push(turn);
            }
        }
        if run["writer_round"].is_u64() && !observed_top {
            rounds.push(run);
        }
    }
    rounds.sort_by_key(|r| r["writer_round"].as_u64().unwrap());
    Ok(rounds)
}

/// Counted fix rounds of a ledger, ordered by round.
pub(crate) fn round_history(state: &Path, batch: &str) -> Result<Vec<Value>, ToolError> {
    numbered_rounds(batch_runs(state, batch)?)
}

pub(crate) fn recorded_item(record: &Value) -> Option<&str> {
    record["round_item_key"]
        .as_str()
        .or_else(|| record["item_key"].as_str())
}

#[cfg(test)]
#[test]
fn round_two_numbered_rounds_keep_recorded_turn_outcomes() {
    let rounds = numbered_rounds([serde_json::json!({
        "run_kind":"native-codex", "writer_round":1, "status":"failed", "ended":40, "survivors":[23],
        "native_fix_rounds":[{"writer_round":1,"status":"completed","ended":20,"survivors":[]},
                            {"writer_round":2}]
    })])
    .ok()
    .unwrap();
    assert_eq!(rounds.len(), 2);
    assert_eq!(rounds[0]["status"], "completed");
    assert_eq!(rounds[0]["ended"], 20);
    assert_eq!(rounds[0]["survivors"], serde_json::json!([]));
    assert_eq!(rounds[1]["status"], "failed");
}
