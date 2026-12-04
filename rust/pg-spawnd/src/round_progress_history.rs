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

pub(super) fn numbered_rounds(runs: impl IntoIterator<Item = Value>) -> Vec<Value> {
    let mut rounds: Vec<_> = runs
        .into_iter()
        .filter(|r| r["writer_round"].is_u64())
        .collect();
    rounds.sort_by_key(|r| r["writer_round"].as_u64().unwrap());
    rounds
}

/// Counted fix rounds of a ledger, ordered by round.
pub(crate) fn round_history(state: &Path, batch: &str) -> Result<Vec<Value>, ToolError> {
    Ok(numbered_rounds(batch_runs(state, batch)?))
}

pub(crate) fn recorded_item(record: &Value) -> Option<&str> {
    record["round_item_key"]
        .as_str()
        .or_else(|| record["item_key"].as_str())
}
