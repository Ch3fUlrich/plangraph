use super::Driver;
use serde_json::{json, Value};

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
    let slices = if let Ok(head) = driver.head() {
        super::stage::record(record, "writing", &head, started);
        if result.is_ok() {
            match driver.define_writer_slices(record, &head) {
                Ok(Some(report)) => {
                    record["writer_slices"] = json!({"head": head, "report": report});
                    Ok(())
                }
                Ok(None) => Ok(()),
                Err(error) => {
                    record["writer_slices"] = json!({"head": head, "error": error});
                    Err((7, format!("writer slices: {error}")))
                }
            }
        } else {
            Ok(())
        }
    } else {
        Ok(())
    };
    driver.save(record).map_err(|e| (6, e))?;
    slices?;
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
