//! Settle detached supervisor records on the host that owns their PIDs.

#[cfg(unix)]
use pg_spawnd::unix_process::pid_gone;
use serde_json::Value;
use std::path::Path;

/// Return the supervisor PID only when the host can prove that identity has exited.
#[cfg(unix)]
pub(super) fn gone(record: &Value) -> Option<u32> {
    use std::io::Read;

    if !super::reap::eligible(record) {
        return None;
    }
    if record["run_kind"] == "affected-tests" {
        #[cfg(target_os = "linux")]
        {
            let pid = record["pid"].as_u64().and_then(valid_pid)?;
            let start = record["pid_start"].as_u64().filter(|tick| *tick > 0)?;
            return pid_gone(pid, Some(start)).then_some(pid);
        }
        #[cfg(not(target_os = "linux"))]
        return None;
    }
    if record["run_kind"] == "native-codex" {
        // A resumed record can still have supervisor fields for its original launcher.
        let native_pid = record["pid"].as_u64().and_then(valid_pid);
        if let Some((pid, start)) = native_pid.zip(record["pid_start"].as_u64()) {
            return pid_gone(pid, Some(start)).then_some(pid);
        }
    }
    let child = record["pid"].as_u64().and_then(valid_pid);
    let child_start = record["pid_start"].as_u64();
    if !unverified_legacy_child(record) && child.is_some_and(|pid| !pid_gone(pid, child_start)) {
        return None;
    }
    let pid = if record["supervisor_pid"].is_null() {
        // Older supervisors wrote the PID beside their stderr log.
        let Some(log) = record["supervisor_stderr_path"].as_str() else {
            return child.filter(|_| record["pid_start"].is_u64());
        };
        let mut text = String::new();
        pg_spawnd::record_file::open_record(Path::new(&format!("{log}.pid")))
            .ok()?
            .take(32)
            .read_to_string(&mut text)
            .ok()?;
        text.trim().parse().ok().and_then(valid_pid)?
    } else {
        valid_pid(record["supervisor_pid"].as_u64()?)?
    };
    pid_gone(pid, record["supervisor_pid_start"].as_u64()).then_some(pid)
}

/// Older sidecars identify the supervisor but cannot authenticate a bare child PID.
fn unverified_legacy_child(record: &Value) -> bool {
    record["supervisor_pid"].is_null()
        && record["supervisor_stderr_path"].is_string()
        && !record["pid_start"].is_u64()
}

/// Accept only positive PIDs representable by the platform's process probe.
#[cfg(unix)]
fn valid_pid(pid: u64) -> Option<u32> {
    let pid = i32::try_from(pid).ok()?;
    (pid > 0).then_some(pid as u32)
}

/// Windows supervisor records have no POSIX liveness proof.
#[cfg(not(unix))]
pub(super) fn gone(_: &Value) -> Option<u32> {
    None
}

/// Reconcile a local snapshot, returning the current record if another publisher won the race.
pub(super) fn refresh(state: &Path, path: &Path, record: Value) -> Value {
    use pg_worker_core::run::{finalize::now, lifecycle::publish_recovered, record::valid_run_id};
    use serde_json::json;

    let Some(dir) = path.parent() else {
        return record;
    };
    if !dir
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_dir())
    {
        return record;
    }
    let Some(id) = dir
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|id| valid_run_id(id))
    else {
        return record;
    };
    let dead_supervisor = |row: &Value| {
        if row["run_id"] != id || row["status"] != "running" || !row["ended"].is_null() {
            return None;
        }
        #[cfg(target_os = "linux")]
        if !row["pid"].is_null()
            && row["exit_code"].is_null()
            && !unverified_legacy_child(row)
            && !super::reap::local_owner_gone(row, dir)
        {
            return None;
        }
        gone(row)
    };
    if dead_supervisor(&record).is_none() {
        return record;
    }
    // Match the detached supervisor's save lock and recheck before publishing to the lifecycle journal.
    let Ok(_lock) = crate::reconcile_store::lock(dir, &dir.join("record.json.lock")) else {
        return super::read_record_file(path).unwrap_or(record);
    };
    let Ok(current) = super::read_record_file(path) else {
        return record;
    };
    let Some(pid) = dead_supervisor(&current) else {
        return current;
    };
    // The native writer's PID is its supervisor identity. Other runs can record a separate child.
    let finished = if current["run_kind"] != "native-codex"
        && !current["pid"].is_null()
        && current["exit_code"].is_null()
        && !unverified_legacy_child(&current)
        && cfg!(target_os = "linux")
    {
        super::reap::stalled(&current)
    } else {
        let mut finished = current.clone();
        finished["ended"] = json!(now().max(current["started"].as_f64().unwrap_or_default()));
        finished["status"] = json!(if current["exit_code"].as_i64() == Some(0) {
            "completed"
        } else {
            "failed"
        });
        if current["exit_code"].is_null() {
            finished["exit_code"] = json!(1);
            finished["reason"] = json!("orphaned");
            finished["error"] = json!(format!("orphaned: supervisor pid {pid} is gone"));
        }
        finished
    };
    if let Err(error) = publish_recovered(state, path, &current, &finished) {
        eprintln!("supervisor reconciliation for {id}: {error}");
    }
    super::read_record_file(path).unwrap_or(current)
}

#[cfg(all(test, any(target_os = "linux", windows)))]
mod tests {
    use super::*;
    use serde_json::json;

    /// Admission must reconcile a stale supervisor as it streams the inventory.
    #[cfg(target_os = "linux")]
    #[test]
    fn stale_supervisor_does_not_occupy_a_streamed_review_slot() {
        let state = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        let start =
            pg_worker_core::run::group_unix::proc_start_time(Path::new("/proc"), pid).unwrap();
        let id = "run-a";
        let dir = state.path().join("runs").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("record.json");
        let leg = json!({"id":"fixture", "harness":"opencode"});
        let record = json!({
            "run_id":id, "status":"running", "role":"review", "started":1.0,
            "supervisor_pid":pid, "supervisor_pid_start":start+1, "chosen_leg":leg
        });
        std::fs::write(&path, record.to_string()).unwrap();

        let policy = json!({"legs":{"fixture":1}});
        let slot = crate::seat_admission::reserve_now(state.path(), &leg, &policy)
            .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
        assert!(slot.is_some());
        let saved = pg_spawnd::record_file::read_json(&path).unwrap();
        assert_eq!(saved["status"], "failed");
        assert_eq!(saved["reason"], "orphaned");
    }

    /// A reaped supervisor must free the writer place and disappear from live ps output.
    #[cfg(target_os = "linux")]
    #[test]
    fn dead_supervisor_frees_placement_and_ends_on_ps() {
        if crate::records_ps::ran_with_empty_inventory() {
            return;
        }
        let state = tempfile::tempdir().unwrap();
        // Exercise MCP dispatch with an isolated fleet configuration in this test process.
        if std::env::var_os("FIXTURE_LOCAL_SUPERVISOR_PS").is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    concat!(
                        module_path!(),
                        "::dead_supervisor_frees_placement_and_ends_on_ps"
                    )
                    .split_once("::")
                    .unwrap()
                    .1,
                ])
                .env("FIXTURE_LOCAL_SUPERVISOR_PS", "1")
                .env("HOME", state.path())
                .env("XDG_CONFIG_HOME", state.path().join("config"))
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{output:?}"
            );
            return;
        }
        let mut supervisor = std::process::Command::new("true").spawn().unwrap();
        let pid = supervisor.id();
        supervisor.wait().unwrap();
        assert!(!Path::new("/proc").join(pid.to_string()).exists());

        for (id, first_read) in [("run-a", "capacity"), ("run-b", "ps")] {
            let dir = state.path().join("runs").join(id);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("record.json");
            let record = json!({"run_id":id,"status":"running","supervisor_pid":pid,
                "run_kind":"native-codex","role":"implement","started":1.0});
            std::fs::write(&path, record.to_string()).unwrap();

            if first_read == "capacity" {
                let request = json!({"state":state.path(),"places":1});
                let mut output = Vec::new();
                crate::native_writer_policy::execute(
                    &[first_read.into()],
                    request.to_string().as_bytes(),
                    &mut output,
                )
                .unwrap();
                assert_eq!(
                    serde_json::from_slice::<Value>(&output).unwrap(),
                    json!([0, 1])
                );
            } else {
                let request = rmcp::model::CallToolRequestParams::new("plangraph_agent_ps");
                let result =
                    crate::tools::dispatch(&request, state.path(), "fixture", None).unwrap();
                let payload: Value =
                    serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap();
                let rows = payload["runs"].as_array().unwrap();
                assert_eq!(rows.len(), 2);
                assert!(rows.iter().all(|row| row["status"] == "failed"));
            }
            let saved = pg_spawnd::record_file::read_json(&path).unwrap();
            assert_eq!(saved["status"], "failed");
            assert_eq!(saved["reason"], "orphaned");
            assert!(saved["ended"].as_f64().unwrap() >= 1.0);
        }
    }

    /// Legacy sidecars supply identity only when the record has no PID of its own.
    #[cfg(target_os = "linux")]
    #[test]
    fn supervisor_pid_evidence_is_local_and_prefers_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let stderr = dir.path().join("supervisor.stderr.log");
        let sidecar = stderr.with_extension("log.pid");
        let mut record = json!({"supervisor_stderr_path":stderr});
        assert_eq!(gone(&record), None);
        std::fs::write(&sidecar, "invalid").unwrap();
        assert_eq!(gone(&record), None);

        let pid = std::process::id();
        let start =
            pg_worker_core::run::group_unix::proc_start_time(Path::new("/proc"), pid).unwrap();
        record["supervisor_pid_start"] = json!(start);
        std::fs::write(&sidecar, pid.to_string()).unwrap();
        assert_eq!(gone(&record), None);
        record["supervisor_pid_start"] = json!(start + 1);
        assert_eq!(gone(&record), Some(pid));
        record["overflow_remote"] = json!(true);
        assert_eq!(gone(&record), None);
        record["overflow_remote"] = json!(false);
        record["origin_receipt"] = json!(true);
        assert_eq!(gone(&record), None);
        record["origin_receipt"] = json!(false);

        let mut expired = std::process::Command::new("true").spawn().unwrap();
        let expired_pid = expired.id();
        expired.wait().unwrap();
        std::fs::write(&sidecar, expired_pid.to_string()).unwrap();
        record["supervisor_pid"] = json!(pid);
        record["supervisor_pid_start"] = json!(start);
        assert_eq!(gone(&record), None);
        record["supervisor_pid"] = json!(0);
        assert_eq!(gone(&record), None);
        record["supervisor_pid"] = Value::Null;
        assert_eq!(gone(&record), Some(expired_pid));

        // A verified live child retains the run after the detached supervisor exits.
        record["pid"] = json!(pid);
        record["pid_start"] = json!(start);
        record["supervisor_pid"] = json!(expired_pid);
        assert_eq!(gone(&record), None);

        // The legacy dispatcher did not persist child identity or own a detached child.
        record["supervisor_pid"] = Value::Null;
        record["supervisor_pid_start"] = Value::Null;
        record["pid_start"] = Value::Null;
        assert_eq!(gone(&record), Some(expired_pid));
    }

    /// Windows leaves a record with only POSIX supervisor evidence untouched.
    #[cfg(windows)]
    #[test]
    fn supervisor_evidence_on_windows_remains_unknown() {
        let row = json!({"supervisor_pid":std::process::id(),"supervisor_pid_start":0});
        assert_eq!(gone(&row), None);
    }
}
