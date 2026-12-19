//! Sample registered writer packages on their owning host and retain progress by run ID.
use crate::{errors::ToolError, records, worker_liveness};
use pg_worker_core::{
    host_command, lockfile,
    run::{record::valid_run_id, record_io::atomic_write_private, review_signal::is_origin_copy},
};
use serde_json::{json, Map, Value};
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[path = "package_probe_sample.rs"]
mod sample;
#[cfg(test)]
#[path = "package_probe_tests.rs"]
mod tests;

const PROBE_LIMIT: Duration = Duration::from_secs(20);

/// Dispatch a one-shot probe or wait for a condition on a fixed set of run IDs.
pub(crate) fn mcp(
    state: &Path,
    host: &str,
    waiting: bool,
    args: &Map<String, Value>,
) -> Result<Value, ToolError> {
    let condition = match args.get("until").and_then(Value::as_str) {
        None | Some("any_done") => "any_done",
        Some("stalled") => "stalled",
        _ => return Err(invalid("until must be any_done or stalled")),
    };
    let stall = seconds(args, "stall_seconds", 600, 86_400)?;
    let budget = if waiting {
        Duration::from_secs(seconds(args, "timeout", 60, 3600)?)
    } else {
        PROBE_LIMIT
    };
    let ids = if waiting {
        args.get("runs")
            .and_then(Value::as_array)
            .filter(|ids| !ids.is_empty())
            .ok_or_else(|| invalid("runs must be a nonempty array"))?
            .iter()
            .map(run_id)
            .collect::<Result<Vec<_>, _>>()?
    } else {
        match args.get("run") {
            Some(Value::String(run)) if run == "all" => records::list_runs(state)
                .into_iter()
                .filter(|record| record["role"] == "implement")
                .filter_map(|record| run_id(&record["run_id"]).ok())
                .collect(),
            Some(run) => vec![run_id(run)?],
            None => return Err(invalid("run must be a run ID or all")),
        }
    };
    let began = Instant::now();
    let end = began + budget;
    loop {
        let mut rows = Vec::with_capacity(ids.len());
        for id in &ids {
            let row = if Instant::now() < end {
                probe(state, host, id, stall, end)
                    .unwrap_or_else(|error| json!({"run_id":id,"error":error}))
            } else {
                json!({"run_id":id,"error":"probe deadline expired"})
            };
            rows.push(row);
        }
        let matched = rows.iter().any(|row| match condition {
            "stalled" => row["verdict"] == "stalled",
            _ => matches!(row["verdict"].as_str(), Some("idle-finished" | "dead")),
        });
        if !waiting || matched || Instant::now() >= end {
            return Ok(json!({"runs":rows, "matched":waiting && matched,
                "until":waiting.then_some(condition), "waited_ms":began.elapsed().as_millis() as u64}));
        }
        std::thread::sleep(
            Duration::from_secs(2).min(end.saturating_duration_since(Instant::now())),
        );
    }
}

/// Translate MCP argument failures consistently with record-reader errors.
fn invalid(message: &str) -> ToolError {
    ToolError::Value(message.into())
}

/// Require the same path-safe ID format as the run journal.
fn run_id(value: &Value) -> Result<String, ToolError> {
    value
        .as_str()
        .filter(|id| valid_run_id(id))
        .map(str::to_owned)
        .ok_or_else(|| invalid("invalid run ID"))
}

/// Bound user-supplied timeouts before adding them to an Instant.
fn seconds(args: &Map<String, Value>, key: &str, default: u64, max: u64) -> Result<u64, ToolError> {
    args.get(key).map_or(Ok(default), |value| {
        value
            .as_u64()
            .filter(|second| (1..=max).contains(second))
            .ok_or_else(|| invalid(&format!("{key} must be an integer between 1 and {max}")))
    })
}

/// Lock the previous observation through collection and publication.
fn probe(state: &Path, host: &str, id: &str, stall: u64, end: Instant) -> Result<Value, String> {
    let dir = state.join("runs").join(id);
    let record = records::read_record_file(&dir.join("record.json"))
        .map_err(|error| error.into_error_data().message.into_owned())?;
    if record["run_id"] != id {
        return Err("run journal identity mismatch".into());
    }
    let _lock = lockfile::try_lock(&dir.join("package-probe.lock"))
        .map_err(|error| error.to_string())?
        .ok_or("a probe is already in progress for this run")?;
    let observation = if is_origin_copy(&record) {
        remote_sample(&record, id, end)?
    } else {
        sample::collect(&dir, &record, host, end)
    };
    let path = dir.join("package-probe.json");
    let previous = records::read_record_file(&path).unwrap_or(Value::Null);
    let result = summarize(observation, &previous, stall);
    atomic_write_private(&path, result.to_string().as_bytes())
        .map_err(|error| format!("could not save package probe: {error}"))?;
    Ok(result)
}

/// Sample an origin receipt at its configured owner instead of inspecting the origin's PID space.
fn remote_sample(record: &Value, id: &str, end: Instant) -> Result<Value, String> {
    let host = record["host"].as_str().ok_or("remote run has no owner")?;
    let registry = worker_liveness::registry()?;
    let owner = registry
        .resolve(host)
        .ok_or("run owner is outside the host registry")?;
    let mut command = worker_liveness::remote(owner)?;
    let bytes = host_command::output_before(
        command.args(["pg-spawnd", "package-sample", &owner.id, id]),
        PROBE_LIMIT,
        Some(end),
    )
    .map_err(|_| "package owner sample unavailable")?;
    let row: Value = serde_json::from_slice(&bytes).map_err(|_| "invalid package owner sample")?;
    if row["host"] != owner.id || row["run_id"] != id {
        return Err("package owner sample identity mismatch".into());
    }
    Ok(row)
}

/// Receive a bounded SSH request and verify the destination against its own registry.
pub(crate) fn worker_sample(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let [host, id] = args else {
        return Err("usage: pg-spawnd package-sample HOST RUN_ID".into());
    };
    let registry = worker_liveness::registry()?;
    let owner = registry.self_host();
    if owner.id != *host || !valid_run_id(id) {
        return Err("package sample reached the wrong owner or named an invalid run".into());
    }
    let state = if owner.state_dir.is_empty() {
        crate::state::resolve_state(None, |key| std::env::var_os(key))?
    } else {
        PathBuf::from(&owner.state_dir)
    };
    let dir = state.join("runs").join(id);
    let record = records::read_record_file(&dir.join("record.json"))
        .map_err(|error| error.into_error_data().message.into_owned())?;
    if record["run_id"] != *id || is_origin_copy(&record) {
        return Err("package sample requires the owning run record".into());
    }
    let sample = sample::collect(&dir, &record, host, Instant::now() + PROBE_LIMIT);
    writeln!(out, "{sample}").map_err(|error| error.to_string())
}

/// Keep the last progress instant until a new observation changes the run's progress.
fn summarize(mut row: Value, previous: &Value, stall: u64) -> Value {
    let now = row["sample_ms"].as_u64().unwrap_or_default();
    let same_run = !previous.is_null() && row["started"] == previous["started"];
    let unchanged = same_run
        && [
            "log",
            "status_file",
            "head",
            "commits_ahead",
            "status",
            "agent",
        ]
        .into_iter()
        .all(|field| row[field] == previous[field]);
    let last_progress = if unchanged {
        previous["last_progress_ms"]
            .as_u64()
            .unwrap_or(now)
            .min(now)
    } else {
        now
    };
    let idle = (now - last_progress) / 1000;
    row["last_progress_ms"] = json!(last_progress);
    row["idle_seconds"] = json!(idle);
    let needs_input = row["status"] == "needs_input";
    row["verdict"] = json!(
        if row["status"] == "stalled" || row["status"] == "stalled_no_leg" {
            "stalled"
        } else if row["ended"].is_number() || (!needs_input && crate::runs::terminal(&row)) {
            "idle-finished"
        } else if row["process"] == "gone" {
            "dead"
        } else if needs_input || row["agent"] == "blocked" {
            "blocked-prompt"
        } else if idle >= stall && row["status"] == "running" {
            "stalled"
        } else {
            "running"
        }
    );
    if same_run {
        for (field, key) in [
            ("log_bytes_delta", "bytes"),
            ("log_mtime_ms_delta", "mtime_ms"),
        ] {
            if let (Some(current), Some(old)) =
                (row["log"][key].as_i64(), previous["log"][key].as_i64())
            {
                row[field] = json!(current.saturating_sub(old));
            }
        }
    }
    row
}
