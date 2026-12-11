use super::Driver;
use serde_json::{json, Value};

/// The slice identities created by the worker, including a legacy registration receipt.
pub(crate) fn writer_slice_keys(record: &Value) -> Vec<Value> {
    record["writer_slice_keys"]
        .as_array()
        .or_else(|| record["writer_slices"]["report"]["created"].as_array())
        .cloned()
        .unwrap_or_default()
}

/// Persist the interval even when a writer exits with an error. An open
/// interval identifies the current turn while Codex is executing.
pub(crate) fn execute_turn(
    driver: &mut impl Driver,
    record: &mut Value,
    session: Option<&str>,
    prompt: &str,
) -> Result<String, (i32, String)> {
    driver.prepare_turn(record).map_err(|e| (6, e))?;
    let values = record.as_object_mut().unwrap();
    let turns = values.entry("writer_turns").or_insert_with(|| json!([]));
    let turns = turns
        .as_array_mut()
        .ok_or((6, "invalid writer turn history".into()))?;
    let index = turns.len();
    turns.push(json!({"started": chrono::Utc::now().to_rfc3339()}));
    driver.save(record).map_err(|e| (6, e))?;
    let started = super::stage::now();
    let result = driver.execute(session, prompt);
    record["writer_turns"][index]["ended"] = json!(chrono::Utc::now().to_rfc3339());
    if let Ok(head) = driver.head() {
        super::stage::record(record, "writing", &head, started);
        record["final_head"] = json!(head);
        let owned = writer_slice_keys(record);
        if !owned.is_empty() {
            record["writer_slice_keys"] = json!(owned);
        }
        driver.save(record).map_err(|e| (6, e))?;
        if result.is_ok() {
            let receipt = match driver.define_writer_slices(record, &head) {
                Ok(Some(report)) => {
                    if let Some(created) = report["created"].as_array() {
                        let mut owned = writer_slice_keys(record);
                        for key in created {
                            if !owned.contains(key) {
                                owned.push(key.clone());
                            }
                        }
                        record["writer_slice_keys"] = json!(owned);
                    }
                    Some(json!({"head": head, "report": report}))
                }
                Ok(None) => None,
                Err(error) => Some(json!({"head": head, "error": error})),
            };
            if let Some(receipt) = receipt {
                record["writer_turns"][index]["slices"] = receipt.clone();
                record["writer_slices"] = receipt;
            }
        }
    }
    driver.save(record).map_err(|e| (6, e))?;
    result.map_err(|e| {
        let code = if e.starts_with(pg_worker_core::host_readiness::SANDBOX_UNAVAILABLE) {
            2
        } else if e.starts_with(super::quota::PREFIX) {
            super::quota::EXIT
        } else {
            6
        };
        (code, e)
    })
}
