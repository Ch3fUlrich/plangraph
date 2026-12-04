#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn command(state: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"));
    cmd.env("PLANGRAPH_SPAWN_STATE", state);
    cmd
}

fn publish(state: &Path, status: &str, ended: Value) {
    publish_record(
        state,
        &json!({"run_id":"run-fixture","host":"fixture","role":"review",
        "status":status,"started":1,"ended":ended,"exit_code":null,
        "stderr_tail":"private output"}),
    );
}

fn publish_record(state: &Path, record: &Value) {
    let mut child = command(state)
        .arg("record-publish")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    write!(child.stdin.take().unwrap(), "{record}").unwrap();
    assert!(child.wait().unwrap().success());
}

fn page(state: &Path, cursor: &str) -> Value {
    let output = command(state)
        .args(["runs", "--changed-since", cursor])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn lifecycle_replays_terminal_publication_after_interruption() {
    let state = tempfile::tempdir().unwrap();
    publish(state.path(), "queued", Value::Null);
    let first = page(state.path(), "0");
    assert_eq!(first["rows"][0]["phase"], "queued");

    publish(state.path(), "running", Value::Null);
    let record = state.path().join("runs/run-fixture/record.json");
    let running = std::fs::read(&record).unwrap();
    publish(state.path(), "failed", json!(2));
    publish(state.path(), "failed", json!(2));

    // The event committed, but the process stopped before updating the projection.
    std::fs::write(&record, running).unwrap();
    std::fs::write(state.path().join("run-lifecycle/published"), b"2").unwrap();
    assert!(command(state.path())
        .arg("record-recover")
        .status()
        .unwrap()
        .success());
    let saved: Value = serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
    assert_eq!(saved["status"], "failed");
    let resumed = page(state.path(), "1");
    let rows = resumed["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["phase"], "started");
    assert_eq!(rows[1]["phase"], "ended");
    assert_eq!(rows[1]["status"], "failed");
    assert!(rows[1].get("stderr_tail").is_none());
    assert_eq!(resumed["next_cursor"], 3);
}

#[cfg(unix)]
#[test]
fn fleet_review_alert_requires_activity_and_complete_keeper_history() {
    use std::{fs, os::unix::fs::PermissionsExt};

    let remote = tempfile::tempdir().unwrap();
    publish_record(
        remote.path(),
        &json!({"run_id":"run-active", "role":"review", "status":"running",
        "pid":123, "started":7000, "stdout_tail":"private prompt output"}),
    );
    let remote_page = page(remote.path(), "0");
    assert_eq!(remote_page["review_projection"], 1);
    assert_eq!(remote_page["rows"][0]["review_activity"], true);
    assert!(remote_page["rows"][0].get("stdout_tail").is_none());
    let local = json!({"rows":[], "next_cursor":0, "more":false, "review_projection":1});

    for mode in [
        "no_acceptance",
        "keeper_acceptance",
        "host_unknown",
        "keeper_unknown",
    ] {
        let state = tempfile::tempdir().unwrap();
        let remote_data = if mode == "host_unknown" {
            json!({"error":"fixture unavailable"})
        } else {
            remote_page.clone()
        };
        let lifecycle = json!({"local":local, "hosts":{"fixture":remote_data},
            "next_cursor":{"local":0, "hosts":{"fixture":remote_data["next_cursor"].as_u64().unwrap_or(0)}}});
        let acceptances = if mode == "keeper_acceptance" {
            json!([{"head":"a".repeat(40), "accepted_at":6000, "seat_runs":["run-seat"]}])
        } else {
            json!([])
        };
        let history = json!({"keeper_seats":[], "head_acceptances":acceptances,
            "complete":mode != "keeper_unknown"});
        let adapter = state.path().join("adapter");
        fs::write(&adapter, format!("#!/bin/sh\ncase \"$3\" in\n  runs) printf '%s\\n' '{lifecycle}';;\n  review-receipts) printf '%s\\n' '{history}';;\n  *) exit 2;;\nesac\n")).unwrap();
        fs::set_permissions(&adapter, fs::Permissions::from_mode(0o700)).unwrap();
        let output = command(state.path())
            .env("PG_SPAWND_ADAPTER", adapter)
            .args([
                "health",
                "report",
                "--fleet",
                "--json",
                "--since",
                "1970-01-01T00:00:00Z",
                "--until",
                "1970-01-01T03:03:20Z",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        let review = &report["review_acceptance"];
        assert_eq!(
            review["coverage"]["complete"],
            !mode.ends_with("unknown"),
            "{mode}: {review}"
        );
        assert_eq!(
            review["alerts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|alert| alert["kind"] == "no_head_accepted"),
            mode == "no_acceptance",
            "{mode}: {review}"
        );
        let digest = report["review_acceptance_digest"].as_array().unwrap();
        assert_eq!(
            digest
                .iter()
                .any(|line| line.as_str().unwrap().contains("coverage incomplete")),
            mode.ends_with("unknown"),
            "{mode}: {report}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn external_recovery_removes_a_stale_terminal_marker() {
    let state = tempfile::tempdir().unwrap();
    publish(state.path(), "completed", json!(2));
    let markers = state.path().join("run-lifecycle/external");
    std::fs::create_dir(&markers).unwrap();
    let marker = markers.join("run-fixture");
    std::fs::write(&marker, b"").unwrap();

    assert!(command(state.path())
        .arg("record-recover")
        .status()
        .unwrap()
        .success());
    assert!(!marker.exists(), "terminal marker should be retired");
    assert_eq!(page(state.path(), "0")["next_cursor"], 1);
}

#[cfg(target_os = "linux")]
#[test]
fn external_recovery_reports_record_read_failures_and_keeps_processing() {
    let state = tempfile::tempdir().unwrap();
    publish(state.path(), "completed", json!(2));
    let markers = state.path().join("run-lifecycle/external");
    std::fs::create_dir(&markers).unwrap();
    let unavailable = ["run-missing", "run-unreadable", "run-malformed"];
    for id in unavailable.into_iter().chain(["run-fixture"]) {
        std::fs::write(markers.join(id), b"").unwrap();
    }
    std::fs::create_dir_all(state.path().join("runs/run-unreadable/record.json")).unwrap();
    let malformed = state.path().join("runs/run-malformed/record.json");
    std::fs::create_dir(malformed.parent().unwrap()).unwrap();
    std::fs::write(malformed, b"{").unwrap();

    let output = command(state.path())
        .arg("record-recover")
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    for id in unavailable {
        assert!(stderr.contains(id), "missing diagnostic for {id}: {stderr}");
        assert!(markers.join(id).exists(), "{id} should remain retryable");
    }
    assert!(!markers.join("run-fixture").exists());
}

#[test]
fn legacy_spawner_publishes_and_replays_backlog_after_host_recovers() {
    if !cfg!(unix) {
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bin = Path::new(env!("CARGO_BIN_EXE_pg-spawnd"));
    let path = std::env::join_paths(std::iter::once(bin.parent().unwrap().to_owned()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    let output = test_python::command()
        .env("PYTHONPATH", repo.join("src"))
        .env("PATH", path)
        .arg("-c")
        .arg(
            r#"
import json, os, sys
from pathlib import Path
from subprocess import CalledProcessError
from unittest.mock import patch
from plangraph.spawner.remote_ps import changed_runs
from plangraph.spawner.service import SpawnService

state, binary = sys.argv[1:]
publisher = 'PLANGRAPH_LIFECYCLE_PUBLISHER'
with patch.dict(os.environ):
    os.environ.pop(publisher, None)
    with patch('plangraph.fleet_snapshot._projection_binary', side_effect=AssertionError('unexpected publisher lookup')):
        compat = str(Path(state) / 'compat')
        service = SpawnService(state=compat)
        record = {'run_id':'run-compat','status':'running','started':1,'role':'review'}
        service._save(record)
        assert service.result('run-compat')['status'] == 'running'
        assert not (Path(compat) / 'run-lifecycle').exists()
    os.environ[publisher] = binary
    service = SpawnService(state=state)
    run = {'run_id':'run-legacy','status':'running','started':1,'role':'review'}
    service._save(run)
    service._save(dict(run, status='failed', ended=2, exit_code=7))
    with patch('plangraph.spawner.remote_ps.lifecycle_command', side_effect=CalledProcessError(2, 'record-publish')):
        try:
            service._save(dict(run, status='completed', ended=3, exit_code=0))
        except CalledProcessError:
            pass
        else:
            raise AssertionError('publisher failure was swallowed')
        assert service.result('run-legacy')['status'] == 'failed'

    def offline(host, timeout):
        assert host['lifecycle_cursor'] == 0
        raise TimeoutError()
    def online(host, timeout):
        assert host['lifecycle_cursor'] == 0
        return json.dumps({'rows':[{'seq':1,'phase':'ended','status':'failed'}],
                           'next_cursor':1,'more':False})
    with patch('plangraph.spawner.remote_ps.configured_hosts', return_value=[{'name':'fixture'}]):
        first = changed_runs(state, {}, transport=offline)
        assert [r['phase'] for r in first['local']['rows']] == ['started','ended']
        assert first['hosts']['fixture']['error']
        second = changed_runs(state, first['next_cursor'], transport=online)
        assert second['local']['rows'] == []
        assert second['hosts']['fixture']['rows'][0]['status'] == 'failed'
        assert second['next_cursor']['hosts']['fixture'] == 1
        from plangraph.spawner.stall_probe import probe_run
        orphan = {'run_id':'run-orphan','status':'running','started':1,'role':'review','pid':123}
        service._save(orphan)
        with patch('plangraph.spawner.stall_probe.os.kill', side_effect=ProcessLookupError()):
            assert probe_run(state, orphan, 3)['rule'] == 'run-orphan'
        third = changed_runs(state, second['next_cursor'], transport=lambda *_: '{"rows":[],"next_cursor":1,"more":false}')
        assert [r['status'] for r in third['local']['rows']] == ['running','failed']

"#,
        )
        .arg(state.path())
        .arg(bin)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
