//! Poll the Keeper merge index and render terminal responses.
use super::Refresh;
use crate::feeder::{Transport, KEEPER_TIMEOUT};
use serde_json::{json, Value};
use std::{
    fmt::Write as _,
    time::{Duration, Instant},
};

/// Retry timed-out refresh control requests within the current wait budget.
fn refresh_call(control: &dyn Transport, action: &str, deadline: Instant) -> Result<Value, String> {
    let mut backoff = Duration::from_millis(250);
    loop {
        match control.call("close_merged_auto", Some(json!({"refresh": action}))) {
            Err(error) if error == KEEPER_TIMEOUT => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if backoff >= remaining {
                    return Err(error);
                }
                std::thread::sleep(backoff);
                backoff = (backoff * 2).min(Duration::from_secs(2));
            }
            result => return result,
        }
    }
}

#[derive(PartialEq)]
enum Scan {
    Ready,
    Running,
    Idle,
}

/// Validate every control reply, including the initial start or resume.
fn scan_status(action: &str, reply: &Value) -> Result<Scan, String> {
    match reply["scan"].as_str() {
        Some("ready") => Ok(Scan::Ready),
        Some("running") => Ok(Scan::Running),
        Some("idle") => Ok(Scan::Idle),
        _ => Err(refresh_error(action, reply)),
    }
}

/// Write diagnostic fields as JSON values so multiline details stay on one journal line.
pub(super) fn refresh_error(action: &str, reply: &Value) -> String {
    let summary = if reply["scan"] == "failed" {
        "keeper merge index refresh failed"
    } else {
        "keeper reply has no valid merge index status"
    };
    let mut error = format!("{summary} refresh={action}");
    for field in [
        "scan",
        "error",
        "reason",
        "msg",
        "step",
        "item",
        "key",
        "seconds",
        "elapsed_seconds",
        "generation",
        "budget_seconds",
    ] {
        if let Some(value) = reply.get(field).filter(|value| !value.is_null()) {
            let detail = match value.as_str() {
                Some(text) if matches!(field, "error" | "reason" | "msg" | "step") => {
                    json!(pg_worker_core::redact::redact(text))
                }
                _ => value.clone(),
            };
            let _ = write!(error, " {field}={detail}");
        }
    }
    error
}

/// Wait for the keeper scan, resuming it if a replacement keeper has lost its refresh state.
pub(super) fn refresh_index(
    control: &dyn Transport,
    timeout: Duration,
    resume: bool,
) -> Result<Refresh, String> {
    let begun = Instant::now();
    let deadline = begun + timeout;
    let verb = if resume { "resume" } else { "start" };
    let started = refresh_call(control, verb, deadline)?;
    let mut running = scan_status(verb, &started)? == Scan::Running;
    let mut action = "status";
    loop {
        let reply = match refresh_call(control, action, deadline) {
            Err(error) if running && error == KEEPER_TIMEOUT => {
                return Ok(Refresh::Pending {
                    waited_secs: begun.elapsed().as_secs(),
                });
            }
            result => result?,
        };
        let scan = scan_status(action, &reply)?;
        if scan == Scan::Ready {
            return Ok(Refresh::Ready);
        }
        running = true;
        action = if scan == Scan::Idle {
            "resume"
        } else {
            "status"
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(Refresh::Pending {
                waited_secs: begun.elapsed().as_secs(),
            });
        }
        std::thread::sleep(remaining.min(Duration::from_secs(1)));
    }
}
