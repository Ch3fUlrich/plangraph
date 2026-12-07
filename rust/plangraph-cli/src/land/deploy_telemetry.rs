//! Structured telemetry and fleet failure alerts for rollout commands.
use serde_json::json;
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Record one structured command telemetry row and queue a fleet alert on failure.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_and_notify<T>(
    home: &Path,
    command: &str,
    step: &str,
    host: &str,
    head: &str,
    started: Instant,
    result: &Result<T, String>,
    line_count: impl FnOnce(&T) -> Option<usize>,
) {
    let outcome = if result.is_ok() { "ok" } else { "error" };
    let mut row = json!({
        "command": command,
        "step": step,
        "outcome": outcome,
        "duration_ms": started.elapsed().as_millis() as u64,
    });
    if !head.is_empty() {
        row["head"] = json!(head);
    }
    match result {
        Ok(value) => {
            if let Some(count) = line_count(value) {
                row["lines"] = json!(count);
            }
        }
        Err(err) => {
            row["error"] = json!(err.chars().take(240).collect::<String>());
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let _ = pg_worker_core::host_link::enqueue_train_deploy_failure(
                &crate::paths::state(home),
                host,
                step,
                head,
                err,
                now,
            );
        }
    }
    crate::site::record(home, row);
}
