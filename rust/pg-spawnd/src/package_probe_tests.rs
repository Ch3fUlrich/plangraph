use super::*;

/// Replaying samples with an injected clock ages only unchanged packages.
#[test]
fn package_probe_verdicts_and_progress_deltas() {
    let running = json!({"status":"running", "process":"alive", "sample_ms":1000,
        "started":1, "log":{"bytes":20,"mtime_ms":1000},"commits_ahead":2});
    let saved = summarize(running.clone(), &Value::Null, 10);
    assert_eq!(saved["verdict"], "running");
    let mut quiet = running.clone();
    quiet["sample_ms"] = json!(12_000);
    for (status, process, agent, expected) in [
        ("running", "alive", "blocked", "blocked-prompt"),
        ("needs_input", "alive", "unknown", "blocked-prompt"),
        ("running", "gone", "unknown", "dead"),
        ("completed", "unknown", "idle", "idle-finished"),
        ("stalled", "unknown", "unknown", "stalled"),
        ("completed", "unknown", "blocked", "idle-finished"),
        ("running", "gone", "blocked", "dead"),
        ("needs_input", "gone", "blocked", "dead"),
        ("stalled", "unknown", "blocked", "stalled"),
    ] {
        let mut row = quiet.clone();
        row["status"] = json!(status);
        row["process"] = json!(process);
        row["agent"] = json!(agent);
        assert_eq!(summarize(row, &saved, 10)["verdict"], expected);
    }
    let stalled = summarize(quiet.clone(), &saved, 10);
    assert_eq!(stalled["verdict"], "stalled");
    assert_eq!(stalled["idle_seconds"], 11);
    assert_eq!(stalled["log_bytes_delta"], 0);
    quiet["log"] = json!({"bytes":31,"mtime_ms":12_000});
    let active = summarize(quiet.clone(), &stalled, 10);
    assert_eq!(active["log_bytes_delta"], 11);
    assert_eq!(active["log_mtime_ms_delta"], 11_000);
    assert_eq!(active["verdict"], "running");
    quiet["log"] = running["log"].clone();
    quiet["commits_ahead"] = json!(3);
    assert_eq!(summarize(quiet, &stalled, 10)["idle_seconds"], 0);
}

/// A terminal registered run satisfies the bounded wait and saves a probe receipt.
#[test]
fn package_wait_returns_a_finished_run() {
    let state = tempfile::tempdir().unwrap();
    let dir = state.path().join("runs/run-finished");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("record.json"),
        r#"{"run_id":"run-finished","role":"implement","status":"completed"}"#,
    )
    .unwrap();
    let args = json!({"runs":["run-finished"],"until":"any_done","timeout":60});
    let result = mcp(state.path(), "fixture", true, args.as_object().unwrap())
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    assert_eq!(result["matched"], true);
    assert_eq!(result["runs"][0]["verdict"], "idle-finished");
    assert!(dir.join("package-probe.json").is_file());
}
