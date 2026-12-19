//! Read shared records; refresh native overflow through its Python owner.
//! Python watchdog/bad-records.json diagnostics remain unported; malformed rows are skipped.
use crate::errors::ToolError;
use pg_worker_core::run::record::{run_dir, valid_run_id};
use serde_json::{json, Value};
use std::path::Path;

#[path = "records_inventory.rs"]
mod inventory;
#[path = "records_reap.rs"]
pub(crate) mod reap;
use inventory::record_paths;
pub(crate) use inventory::{
    checked_runs, list_runs, local_writer_records, reconcile_supervisors, run_record_paths,
};
#[path = "reconcile_supervisors.rs"]
mod supervisors;

pub(crate) fn valid_item(value: &str) -> bool {
    pg_spawnd::lane_guard::valid_key(value)
}

/// Reject the whole list if any key is invalid so a malformed card cannot name a partial batch.
fn batch_members(card: &Value) -> Option<Vec<Value>> {
    let keys = card["item_keys"].as_array()?;
    if keys.is_empty()
        || keys.len() > pg_spawnd::lane_guard::MAX_KEYS
        || !keys.iter().all(|key| key.as_str().is_some_and(valid_item))
    {
        return None;
    }
    let mut members = Vec::new();
    for key in keys {
        if !members.contains(key) {
            members.push(key.clone());
        }
    }
    Some(members)
}

/// Bind run item metadata and the exact review effort decision.
pub(crate) fn annotate_item(base: &mut Value, card: &Value, events: &mut Vec<Value>) {
    let item = [&card["item_key"], &card["item"]]
        .into_iter()
        .find(|v| !v.is_null() && v.as_str() != Some(""))
        .cloned()
        .or_else(|| {
            std::env::var("PLANGRAPH_SPAWN_ITEM")
                .ok()
                .filter(|s| !s.is_empty())
                .map(Value::String)
        });
    base["item_key"] = match item {
        Some(Value::String(s)) if valid_item(&s) => json!(s),
        Some(_) => {
            if base.get("warnings").is_none() {
                base["warnings"] = json!([]);
            }
            base["warnings"]
                .as_array_mut()
                .unwrap()
                .push(json!("invalid item_key; stored as null"));
            Value::Null
        }
        None => Value::Null,
    };
    // Every role keeps the batch roster: lane_guard::record_keys reads it for writers too.
    if let Some(members) = batch_members(card) {
        base["item_keys"] = Value::Array(members);
    }
    if let Some(id) = pg_worker_core::review_run::effort_decision(
        base["role"].as_str().unwrap_or_default(),
        card["effort_decision"].as_str().unwrap_or_default(),
    ) {
        base["effort_decision"] = json!(id);
    }
    let missing = json!({"event":"seat_item_missing","level":"warning"});
    if base["item_key"].is_null()
        && matches!(base["role"].as_str(), Some("review" | "judge"))
        && !events.contains(&missing)
    {
        events.push(missing);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::mcp_receipts::mcp_run_text;

    /// ps settles proven dead local records and status reports a dead owner before reaping.
    #[cfg(target_os = "linux")]
    #[test]
    fn ps_and_status_reconcile_dead_run_records() {
        if crate::records_ps::ran_with_empty_inventory() {
            return;
        }
        use pg_worker_core::run::group_unix::proc_start_time;
        let state = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        let start = proc_start_time(Path::new("/proc"), pid).unwrap();
        for (id, child_start, supervisor_start) in [
            ("run-dead", start + 1, start + 1),
            ("run-livechild", start, start + 1),
            ("run-livesupervisor", start + 1, start),
        ] {
            let dir = run_dir(state.path(), id).unwrap();
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("record.json"),
                json!({"run_id":id, "status":"running", "started":1, "pid":pid,
                    "pid_start":child_start, "supervisor_pid":pid,
                    "supervisor_pid_start":supervisor_start, "note":"preserve this"})
                .to_string(),
            )
            .unwrap();
        }
        let completed = run_dir(state.path(), "run-saved").unwrap();
        std::fs::create_dir_all(&completed).unwrap();
        std::fs::write(
            completed.join("record.json"),
            json!({"run_id":"run-saved", "status":"running", "started":1,
                "pid":pid, "pid_start":start + 1, "supervisor_pid":pid,
                "supervisor_pid_start":start + 1, "proc":{}, "exit_code":0,
                "note":"preserve this"})
            .to_string(),
        )
        .unwrap();
        let call = |name, arguments| {
            let request =
                serde_json::from_value(json!({"name":name,"arguments":arguments})).unwrap();
            let result = crate::tools::dispatch(&request, state.path(), "fixture", None).unwrap();
            let reply = serde_json::to_value(result).unwrap();
            serde_json::from_str::<Value>(reply["content"][0]["text"].as_str().unwrap()).unwrap()
        };
        let status = call(
            "plangraph_agent_status",
            json!({"run_id":"run-dead","verbose":true}),
        );
        assert_eq!(status["status"], "exited");
        assert_eq!(status["reason"], "pid_gone");
        let ps = call("plangraph_agent_ps", json!({}));
        let rows = ps["runs"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        for row in rows {
            let path = run_dir(state.path(), row["run_id"].as_str().unwrap()).unwrap();
            let saved = read_record_file(&path.join("record.json"))
                .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
            assert_eq!(saved["note"], "preserve this");
            if saved["run_id"] == "run-dead" {
                assert_eq!(row["status"], "stalled");
                assert_eq!(saved["status"], "stalled");
                assert_eq!(saved["reason"], "dead_pid");
                assert!(saved["ended"].as_f64().unwrap() >= 1.0);
            } else if saved["run_id"] == "run-saved" {
                assert_eq!(row["status"], "completed");
                assert_eq!(saved["status"], "completed");
                assert_eq!(saved["exit_code"], 0);
                assert!(saved["ended"].as_f64().unwrap() >= 1.0);
            } else {
                assert_eq!(saved["status"], "running");
                assert!(saved["ended"].is_null());
            }
        }
    }

    #[test]
    fn batch_fix_mcp_receipt_does_not_report_base_as_output() {
        let state = Path::new("fixture-state");
        for record in [
            json!({"base_sha":"base"}),
            json!({"run_worktree":{"base_sha":"base"}}),
        ] {
            let receipt: Value = serde_json::from_str(&mcp_run_text(record, state, false)).unwrap();
            assert!(receipt.get("head_sha").is_none(), "{receipt}");
        }
    }

    #[test]
    fn mcp_status_list_stays_within_receipt_line_limit() {
        let job_ids: Vec<_> = (0..24).map(|index| format!("job-{index}")).collect();
        let jobs: Vec<_> = job_ids
            .iter()
            .map(|id| json!({"job_id": id, "status": "running", "stdout": "fixture output"}))
            .collect();
        let state = Path::new("fixture-state");
        let record = json!({"jobs": jobs});

        let compact = mcp_run_text(record.clone(), state, false);
        let verbose = mcp_run_text(record.clone(), state, true);
        assert!(compact.lines().count() <= 40);
        assert!(verbose.lines().count() > 40);
        assert_eq!(serde_json::from_str::<Value>(&verbose).unwrap(), record);
        let compact: Value = serde_json::from_str(&compact).unwrap();
        let expected: Vec<_> = job_ids
            .iter()
            .map(|id| json!({"job_id": id, "status": "running"}))
            .collect();
        assert_eq!(compact["jobs"], json!(expected));
    }

    #[test]
    fn batch_item_members_are_ordered_deduplicated_and_all_valid() {
        for (keys, expected) in [
            (
                json!(["demo:B", "demo:A", "demo:B"]),
                json!(["demo:B", "demo:A"]),
            ),
            (json!(["demo:A", "invalid"]), Value::Null),
            (json!(["demo:A", 7]), Value::Null),
            (json!("demo:A"), Value::Null),
            (json!(vec!["demo:A"; 51]), Value::Null),
        ] {
            for role in ["review", "implement"] {
                let card = json!({"item_key": "demo:A", "item_keys": keys});
                let mut record = json!({"role": role});
                annotate_item(&mut record, &card, &mut vec![]);
                assert_eq!(record["item_key"], "demo:A");
                assert_eq!(record["item_keys"], expected, "{role} {keys}");
            }
        }
    }

    #[test]
    fn record_item_key_shape() {
        for key in [
            "plangraph:D-5047".to_owned(),
            "plan.graph-1_test:D-5047.part_2:review".to_owned(),
            format!("p:{}", "x".repeat(180)),
            format!("{}:{}", "p".repeat(19), "x".repeat(180)),
        ] {
            assert!(valid_item(&key), "{key}");
        }
        for key in [
            "garbage".to_owned(),
            ":x".to_owned(),
            "plangraph:".to_owned(),
            "".to_owned(),
            "bad/item".to_owned(),
            "plangraph:D-5047\n".to_owned(),
            "plangraph:D 5047".to_owned(),
            "plängraph:D-5047".to_owned(),
            "plangraph:D-５０４７".to_owned(),
            format!("p:{}", "x".repeat(181)),
            format!("{}:{}", "p".repeat(20), "x".repeat(180)),
        ] {
            assert!(!valid_item(&key), "{key}");
        }
    }

    #[test]
    fn guarded_open_rejects_fifo_without_blocking() {
        let dir = std::env::temp_dir().join(pg_worker_core::run::record::new_run_id());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("record.json");
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(open_record(&path).is_err());
        });
        let result = receive.recv_timeout(std::time::Duration::from_secs(2));
        std::fs::remove_dir_all(dir).unwrap();
        assert!(result.unwrap());
    }

    #[test]
    fn guarded_open_rejects_symlink_and_accepts_regular() {
        let dir = std::env::temp_dir().join(pg_worker_core::run::record::new_run_id());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("record.json");
        std::fs::write(&path, b"{}").unwrap();
        assert!(open_record(&path).is_ok());
        let link = dir.join("link.json");
        std::os::unix::fs::symlink(path, &link).unwrap();
        let rejected = open_record(&link).is_err();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(rejected);
    }
}

pub(crate) use pg_spawnd::record_file::open_record;

pub(crate) fn read_record_file(path: &Path) -> Result<Value, ToolError> {
    use pg_spawnd::record_file::{read_json, ReadError};
    read_json(path).map_err(|error| match error {
        ReadError::Missing => ToolError::Value("unknown run id".into()),
        ReadError::Invalid => ToolError::Value("invalid run record".into()),
    })
}

pub(crate) fn read_record(state: &Path, run_id: &Value) -> Result<Value, ToolError> {
    let id = run_id
        .as_str()
        .filter(|id| valid_run_id(id))
        .ok_or_else(|| ToolError::Value("unknown run id".into()))?;
    refresh_remote(state, read_local_record(state, id)?)
}

/// Forward an active receipt to the state directory that owns its run.
fn refresh_remote(state: &Path, record: Value) -> Result<Value, ToolError> {
    if (record["run_kind"] == "native-codex" || record["placed_checkout"].is_string())
        && record["overflow_remote"] == true
        && (record["status"] == "running" || record["ended"].is_null())
    {
        return crate::placement::owner_control(state, &record, "result");
    }
    Ok(record)
}

/// Read the local record and its path before reconciliation.
fn local_record(state: &Path, id: &str) -> Result<(std::path::PathBuf, Value), ToolError> {
    let path = run_dir(state, id)
        .map_err(|_| ToolError::Value("unknown run id".into()))?
        .join("record.json");
    let record = read_record_file(&path)?;
    Ok((path, record))
}

/// Refresh a local record without contacting the owner of a remote receipt.
pub(crate) fn read_local_record(state: &Path, id: &str) -> Result<Value, ToolError> {
    let (path, record) = local_record(state, id)?;
    Ok(supervisors::refresh(state, &path, record))
}

/// Read and reconcile one local record during a streaming scan.
pub(crate) fn read_local_record_at(state: &Path, path: &Path) -> Result<Value, ToolError> {
    let record = read_record_file(path)?;
    Ok(supervisors::refresh(state, path, record))
}

/// Probe a queued supervisor without changing its status or claiming its queue.
pub(crate) fn supervisor_gone(record: &Value) -> bool {
    supervisors::gone(record).is_some()
}

#[cfg(test)]
mod receipt_budget_tests {
    use super::*;

    /// Bound the emitted JSON even when escaping the failure reason expands it.
    #[test]
    fn mcp_status_bounds_large_reasons_and_keeps_verbose_plan() {
        let reason = "review failed: ".to_owned() + &"\\\"é".repeat(2048);
        let row = json!({
            "run_id": "run-test", "host": "worker", "status": "failed",
            "chosen_leg": {"id": "fixture-leg"}, "reason": reason,
            "plan": {"notes": "plan".repeat(15_000)}
        });
        let state = Path::new("state");
        let reply = crate::mcp_receipts::mcp_run_text(row.clone(), state, false);
        assert!(
            reply.len() < 2000,
            "status receipt measured {} bytes",
            reply.len()
        );
        let compact: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(compact["run_id"], "run-test");
        assert_eq!(compact["status"], "failed");
        assert_eq!(compact["host"], "worker");
        assert_eq!(compact["leg"], "fixture-leg");
        assert!(compact["reason"]
            .as_str()
            .unwrap()
            .starts_with("review failed: "));
        assert!(compact["plan"].is_null());
        let verbose = crate::mcp_receipts::mcp_run_text(row.clone(), state, true);
        assert_eq!(serde_json::from_str::<Value>(&verbose).unwrap(), row);
    }
}

/// Native reviews persist the exact validated decision needed by landing.
#[test]
fn native_review_keeps_effort_decision() {
    for (provided, expected) in [("D-6804", json!("D-6804")), ("invalid", Value::Null)] {
        let card = json!({"item_key":"demo:FIXTURE", "effort_decision":provided});
        let mut record = json!({"role":"review"});
        annotate_item(&mut record, &card, &mut vec![]);
        assert_eq!(record["effort_decision"], expected);
    }
}
