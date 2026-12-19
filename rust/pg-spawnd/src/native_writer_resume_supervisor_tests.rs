//! Regression coverage for a reopened native writer's supervisor identity.

use super::*;
use pg_worker_core::run::{group_unix::proc_start_time, lifecycle};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
};

const STATE: &str = "PG_TEST_RESUME_SUPERVISOR_STATE";
const TEST: &str = "native_writer_host::commands::resume_supervisor_tests::reopened_writer_is_live_until_the_current_supervisor_exits";

/// Exercise the same process stamp that the native resume and launch paths publish.
#[test]
fn reopened_writer_is_live_until_the_current_supervisor_exits() {
    if let Some(state) = std::env::var_os(STATE) {
        let state = Path::new(&state);
        let path = state.join("runs/run-resumed/record.json");
        let mut resumed = read_record(&path).unwrap();
        native_writer::clear_ended(&mut resumed, native_writer::RESUME_REOPEN_FIELDS);
        resumed["status"] = json!("running");
        mark_process(&mut resumed);
        lifecycle::publish(state, &path, &resumed).unwrap();
        println!("resume published");
        std::io::stdout().flush().unwrap();
        std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink()).unwrap();
        return;
    }

    let state = tempfile::tempdir().unwrap();
    let state = state.path();
    let proc = Path::new("/proc");
    let mut previous = Command::new("sleep").arg("60").spawn().unwrap();
    let previous_pid = previous.id();
    let previous_start = proc_start_time(proc, previous_pid).unwrap();
    previous.kill().unwrap();
    previous.wait().unwrap();
    let path = state.join("runs/run-resumed/record.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let ended = json!({"run_id":"run-resumed", "run_kind":"native-codex", "status":"failed",
        "started":1, "ended":2, "exit_code":1, "reason":"orphaned", "error":"old supervisor exited",
        "supervisor_pid":previous_pid, "supervisor_pid_start":previous_start,
        "writer_place_released":true, "capacity_wait":{"phase":"fast-checks"},
        "review_wait_started":1});
    lifecycle::publish(state, &path, &ended).unwrap();

    let mut supervisor = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(STATE, state)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(supervisor.stdout.take().unwrap());
    assert!(output
        .by_ref()
        .lines()
        .any(|line| line.unwrap() == "resume published"));
    let pid = supervisor.id();
    let start = proc_start_time(proc, pid).unwrap();
    let resumed = read_record(&path).unwrap();

    // A writer resumed by the previous binary saved the new native process pair only.
    let legacy_path = state.join("runs/run-legacy/record.json");
    fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
    let mut legacy = resumed.clone();
    legacy["run_id"] = json!("run-legacy");
    legacy["supervisor_pid"] = ended["supervisor_pid"].clone();
    legacy["supervisor_pid_start"] = ended["supervisor_pid_start"].clone();
    lifecycle::publish(state, &legacy_path, &legacy).unwrap();

    let active = crate::records::list_runs(state);
    assert_eq!(active.len(), 2);
    assert!(
        active.iter().all(|row| row["status"] == "running"),
        "{active:?}"
    );
    assert_eq!(resumed["pid"], pid);
    assert_eq!(resumed["pid_start"], start);
    assert_eq!(resumed["supervisor_pid"], pid);
    assert_eq!(resumed["supervisor_pid_start"], start);
    assert!(resumed["ended"].is_null() && resumed["error"].is_null());
    for field in [
        "capacity_wait",
        "writer_place_released",
        "review_wait_started",
    ] {
        assert!(resumed.get(field).is_none(), "{field}: {resumed}");
    }

    assert!(supervisor.wait().unwrap().success());
    let settled = crate::records::list_runs(state);
    assert_eq!(settled.len(), 2);
    for row in settled {
        assert_eq!(row["status"], "failed");
        assert_eq!(row["reason"], "orphaned");
        assert_eq!(
            row["error"],
            format!("orphaned: supervisor pid {pid} is gone")
        );
    }
}
