//! Deliver ordered parent steering at the next writer turn.
use super::{prompt_text, timing, Driver};
use serde_json::{json, Value};

/// Resume the active session with pending parent steering.
pub(super) fn resume(
    driver: &mut impl Driver,
    record: &mut Value,
    session: &str,
    prompt: &str,
) -> Result<(), (i32, String)> {
    execute_steered_turn(driver, record, Some(session), prompt).map(drop)
}

/// Deliver pending steering on the next turn, including replacement sessions.
pub(super) fn execute_steered_turn(
    driver: &mut impl Driver,
    record: &mut Value,
    session: Option<&str>,
    prompt: &str,
) -> Result<String, (i32, String)> {
    let messages = driver.pending_steer(record).map_err(|e| (7, e))?;
    for entry in &messages {
        if let Some(admission) = &entry.admission {
            crate::native_writer_scope::record_admission(record, admission);
        }
    }
    let prompt = if messages.is_empty() {
        prompt.to_owned()
    } else {
        let steer = messages
            .iter()
            .map(|entry| match &entry.admission {
                Some(grant) => format!(
                    "{}\nAuthorized by {}: {}.",
                    entry.message,
                    grant.decision,
                    grant.add_items.join(", ")
                ),
                None => entry.message.clone(),
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        format!(
            "Parent steering messages for this run:\n\n{}\n\n{prompt}",
            prompt_text::quote("STEERING", &steer)
        )
    };
    if session.is_some() {
        record["resumes"] = json!(record["resumes"].as_u64().unwrap_or(0) + 1);
    }
    let actual = timing::execute_turn(driver, record, session, &prompt)?;
    if !messages.is_empty() {
        record.as_object_mut().unwrap().remove("check_fix_from");
        crate::native_steer::delivered(record, &messages);
        driver.save(record).map_err(|e| (6, e))?;
    }
    Ok(actual)
}
