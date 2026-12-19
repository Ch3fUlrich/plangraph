//! Reconcile local running records against their recorded process identities.
use crate::errors::ToolError;
use pg_worker_core::run::lifecycle;
use serde_json::{json, Value};
use std::path::Path;

/// Only a local, unconstrained run with no retained survivor is eligible for PID reaping.
#[cfg(unix)]
pub(super) fn eligible(record: &Value) -> bool {
    !pg_worker_core::run::review_signal::is_origin_copy(record)
        && record["external_owner"].is_null()
        && (record["proc"].is_null()
            || (record["exit_code"].is_i64()
                && record["proc"]
                    .as_object()
                    .is_some_and(serde_json::Map::is_empty)))
        && (record["survivors"].is_null()
            || record["survivors"].as_array().is_some_and(Vec::is_empty))
        && !record["attempts"].as_array().is_some_and(|attempts| {
            attempts
                .iter()
                .any(|attempt| attempt["status"] == "running" && !attempt["proc"].is_null())
        })
}
/// Show a dead run immediately while leaving terminal publication to ps or recovery.
pub(crate) fn dead_status(state: &Path, id: &str) -> Option<Value> {
    let (path, mut record) = super::local_record(state, id).ok()?;
    if record["exit_code"].is_null() && dead(&record, path.parent()?) {
        record["status"] = json!("exited");
        record["reason"] = json!("pid_gone");
        return Some(record);
    }
    None
}

/// Settle only unchanged snapshots so a concurrent completion or resume keeps its result.
pub(crate) fn reap(state: &Path) -> Result<(), ToolError> {
    for path in super::record_paths(state) {
        let Some(dir) = path.parent() else {
            continue;
        };
        let Ok(record) = super::read_record_file(&path) else {
            continue;
        };
        let record = super::supervisors::refresh(state, &path, record);
        if !dead(&record, dir) {
            continue;
        }
        let terminal = stalled(&record);
        if let Err(error) = lifecycle::publish_recovered(state, &path, &record, &terminal) {
            eprintln!("could not reap run record: {error}");
        }
    }
    Ok(())
}

/// Preserve the record while marking both recorded processes gone.
pub(super) fn stalled(record: &Value) -> Value {
    let mut terminal = record.clone();
    terminal["status"] = json!("stalled");
    terminal["reason"] = json!("dead_pid");
    terminal["ended"] =
        json!(pg_worker_core::run::finalize::now()
            .max(record["started"].as_f64().unwrap_or_default()));
    terminal
}

/// Only local PID evidence can settle a record without a scope or external owner.
#[cfg(target_os = "linux")]
pub(crate) fn dead(record: &Value, dir: &Path) -> bool {
    record["status"] == "running" && local_owner_gone(record, dir)
}

/// Prove a local owner disappeared using its recorded process identity.
#[cfg(target_os = "linux")]
pub(crate) fn local_owner_gone(record: &Value, dir: &Path) -> bool {
    if !record["ended"].is_null()
        || record["run_id"].as_str() != dir.file_name().and_then(|name| name.to_str())
        || !dir
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir())
        || !eligible(record)
    {
        return false;
    }
    let log = dir.join("live.log");
    let activity = || log.metadata().and_then(|metadata| metadata.modified()).ok();
    let before = activity();
    let child = gone(&record["pid"], &record["pid_start"]);
    let supervisor =
        if record["supervisor_pid"].is_null() && record["supervisor_stderr_path"].is_null() {
            // The native writer records the supervisor itself in the pid field.
            record["run_kind"] == "native-codex"
        } else {
            super::supervisor_gone(record)
        };
    child && supervisor && activity() == before
}

/// A missing process or a replacement with a different start time proves the recorded PID gone.
#[cfg(target_os = "linux")]
fn gone(pid: &Value, started: &Value) -> bool {
    let Some(pid) = pid
        .as_u64()
        .and_then(|pid| i32::try_from(pid).ok())
        .filter(|&pid| pid > 0)
    else {
        return false;
    };
    pg_spawnd::external_run::pid_gone(pid as u32, started.as_u64())
}

/// Retain records when the local process identity cannot be proven with this backend.
#[cfg(not(target_os = "linux"))]
pub(super) fn dead(_: &Value, _: &Path) -> bool {
    false
}

/// One unpublishable record cannot prevent later dead runs from being reconciled.
#[cfg(all(test, target_os = "linux"))]
#[test]
fn alpha_regression_reap_skips_a_poisoned_record() {
    let state = tempfile::tempdir().unwrap();
    let pid = std::process::id();
    let start = pg_worker_core::run::group_unix::proc_start_time(Path::new("/proc"), pid).unwrap();
    for id in ["run-0_invalid", "run-valid"] {
        let dir = state.path().join("runs").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("record.json"),
            json!({
                "run_id":id,"status":"running","run_kind":"native-codex",
                "started":1,"pid":pid,"pid_start":start + 1
            })
            .to_string(),
        )
        .unwrap();
    }
    reap(state.path())
        .map_err(|error| error.into_error_data().message)
        .unwrap();
    let valid = super::read_record_file(&state.path().join("runs/run-valid/record.json"))
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    assert_eq!(valid["status"], "failed");
    assert_eq!(valid["reason"], "orphaned");
}
