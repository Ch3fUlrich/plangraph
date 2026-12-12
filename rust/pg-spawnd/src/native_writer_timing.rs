use super::Driver;
use serde_json::{json, Value};

/// The slice identities created by the worker, including a saved registration receipt.
pub(crate) fn writer_slice_keys(record: &Value) -> Vec<Value> {
    record["writer_slice_keys"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| {
            registered_keys(&record["writer_slices"]["report"])
                .cloned()
                .collect()
        })
}

/// Read keys the run submitted and the keeper confirmed, including after a lost reply.
fn registered_keys(report: &Value) -> impl Iterator<Item = &Value> {
    ["created", "reconciled"]
        .into_iter()
        .flat_map(move |field| report[field].as_array().into_iter().flatten())
}

/// Persist the interval even when a writer exits with an error. Save the first
/// turn's session and head before registering slices so cancellation can resume it.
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
    if let (None, Ok(session_id)) = (session, &result) {
        record["session_id"] = json!(session_id);
        record["resumes"] = json!(0);
    }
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
                    let mut owned = writer_slice_keys(record);
                    for key in registered_keys(&report) {
                        if !owned.contains(key) {
                            owned.push(key.clone());
                        }
                    }
                    record["writer_slice_keys"] = json!(owned);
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

/// Require the quiescent writer worktree to match the review or publication receipt.
pub(crate) fn verify_round_head(
    driver: &mut impl Driver,
    record: &Value,
    session: &str,
    expected: &str,
) -> Result<(), (i32, String)> {
    let actual = driver.head().map_err(|e| (7, e))?;
    let dirty = driver.tracked_changes().map_err(|e| (7, e))?;
    if actual == expected && !dirty {
        return Ok(());
    }
    let lane = record["batch_key"]
        .as_str()
        .or(record["item_key"].as_str())
        .or(record["run_id"].as_str())
        .unwrap_or("unknown lane");
    Err((7, format!(
        "writer worktree refused for {lane}, session {session}: expected head {expected}, actual head {actual}, tracked changes {dirty}"
    )))
}

/// Pin a fix receipt before the writer process starts.
pub(crate) fn begin_fix_round(record: &mut Value, session: &str, reviewed: &str) {
    let round = record["reviews"].as_array().map_or(0, Vec::len);
    record["writer_fix_round"] = json!({
        "round":round, "reviewed_head":reviewed, "session_id":session, "status":"running"
    });
}

/// Release the exact output of a fix turn that returned with a clean worktree.
pub(crate) fn complete_fix_round(record: &mut Value, head: &str) {
    record["writer_fix_round"]["status"] = json!("completed");
    record["writer_fix_round"]["head"] = json!(head);
}

/// Bind a fix to the reviewed head and release its output only after the turn returns cleanly.
pub(super) fn resume_review_fix(
    driver: &mut impl Driver,
    record: &mut Value,
    session: &str,
    reviewed: &str,
    prompt: &str,
) -> Result<(), (i32, String)> {
    verify_round_head(driver, record, session, reviewed)?;
    begin_fix_round(record, session, reviewed);
    super::resume(driver, record, session, prompt)?;
    let head = driver.head().map_err(|e| (7, e))?;
    verify_round_head(driver, record, session, &head)?;
    complete_fix_round(record, &head);
    driver.save(record).map_err(|e| (6, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reconciled_create_receipt_owns_only_the_keys_this_run_submitted() {
        let record = json!({"writer_slices":{"report":{
            "created":["demo:CREATED"],
            "reconciled":["demo:RECONCILED"],
            "existing":["demo:EXISTING", "demo:RECONCILED"],
        }}});
        assert_eq!(
            writer_slice_keys(&record),
            [json!("demo:CREATED"), json!("demo:RECONCILED")]
        );
    }
}
