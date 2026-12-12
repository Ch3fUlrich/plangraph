#![cfg(target_os = "linux")]

use super::{evaluate, Context};
use crate::oversight::{config::Check, probe_fake::FakeProbe};
use pg_worker_core::cargo_pool::{record_check_queue, CheckQueueWait};
use serde_json::Value;

/// A healthy host and two long waits on one host produce exactly one finding.
#[test]
fn cargo_queue_emits_one_finding_per_host_after_ten_minutes() {
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join(".local/state/plangraph");
    let now = 100_000;
    for (pid, waited_ms, host, finished) in [
        (1, 601_000, "worker-a", Some(now)),
        (std::process::id(), 701_000, "worker-a", None),
        (3, 15_000, "worker-b", Some(now)),
        (std::process::id(), 301_000, "worker-c", None),
    ] {
        record_check_queue(
            &state,
            &CheckQueueWait {
                host: host.into(),
                run_id: format!("run-{pid}"),
                pid,
                process_start: None,
                started: now - waited_ms / 1000,
                finished,
                waited_ms: if finished.is_some() { waited_ms } else { 0 },
                queued_on: vec![pg_worker_core::cargo_pool::CheckQueueHolder {
                    lock_path: state.join("fixture-lock"),
                    pid: Some(42),
                    run_id: Some("holder-fixture".into()),
                }],
            },
        )
        .unwrap();
    }
    record_check_queue(
        &state,
        &CheckQueueWait {
            host: "worker-reused-pid".into(),
            run_id: "run-stale-queue".into(),
            pid: std::process::id(),
            process_start: Some(0),
            started: now - 800,
            finished: None,
            waited_ms: 0,
            queued_on: Vec::new(),
        },
    )
    .unwrap();
    std::fs::write(
        state.join("cargo-check-waits/legacy.json"),
        serde_json::json!({
            "host":"fixture", "run_id":"run-legacy", "pid":99, "started":now-5,
            "finished":null, "waited_ms":0, "queued_on":[]
        })
        .to_string(),
    )
    .unwrap();
    let observation = evaluate(&Context {
        check: &Check::test("cargo.queue", 60),
        probe: &FakeProbe::default(),
        home: home.path(),
        env: &Default::default(),
        prior: Value::Null,
        now: now as i64,
        heartbeat_age: Some(0),
    })
    .unwrap();
    assert!(!observation.complete);
    assert!(observation
        .blind
        .as_deref()
        .unwrap()
        .contains("1 queue record"));
    assert_eq!(observation.signals.len(), 2);
    assert_eq!(observation.signals[0].subject, "worker-a");
    assert_eq!(observation.signals[0].evidence["max_wait_ms"], 701_000);
    let early = &observation.signals[1];
    assert_eq!(early.subject, "worker-c");
    assert_eq!(early.evidence["active_waits"][0]["queued_on"][0]["pid"], 42);
}
