use super::*;
use pg_worker_core::run::record::{RunRecord, Status};
use serde_json::json;
use std::path::PathBuf;

#[cfg(target_os = "linux")]
#[path = "reconcile_slot_acceptance.rs"]
mod slot_acceptance;

#[cfg(windows)]
#[path = "reconcile_slot_windows_tests.rs"]
mod slot_windows;

#[test]
fn unknown_scan_row_does_not_abort_later_rows() {
    let rows = [
        Err(ReconcileError::Unknown),
        Err(ReconcileError::Io),
        Err(ReconcileError::Invalid),
        Ok(false),
        Ok(true),
    ];
    let decisions = rows
        .into_iter()
        .map(scan_probe)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(decisions, vec![None, None, None, Some(false), Some(true)]);
}

struct StateDir(PathBuf);
impl StateDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(pg_worker_core::run::record::new_run_id());
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn record(&self, id: &str) {
        RunRecord::create(
            &self.0,
            id,
            "local",
            json!({"role":"implement"}).as_object().unwrap().clone(),
            Status::Running,
            1.0,
        )
        .unwrap();
    }
}
impl Drop for StateDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn replay_backfill_failure_skips_row_and_processes_later_rows() {
    let state = StateDir::new();
    state.record("run-first");
    state.record("run-next");
    let mut calls = 0;
    let mut processed = 0;
    let result = replay_with(&state.0, |_| {
        calls += 1;
        if calls == 1 {
            // Model an unreadable or locked evidence row on the first backfill.
            return Err(ReconcileError::Io);
        }
        processed += 1;
        Ok(())
    });
    assert!(matches!(result, Err(ReconcileError::Unknown)));
    assert_eq!(calls, 2);
    assert_eq!(processed, 1);
}

#[test]
fn attach_locked_or_unreadable_row_marks_incomplete_and_continues() {
    let state = StateDir::new();
    for id in ["run-locked", "run-unreadable", "run-next"] {
        state.record(id);
    }
    let dir = state.0.join("runs/run-locked");
    let _lock = crate::reconcile_store::lock(&dir, &dir.join("record.lock")).unwrap();
    std::fs::write(state.0.join("runs/run-unreadable/record.json"), b"invalid").unwrap();
    let mut incomplete = false;
    let mut processed = Vec::new();
    for id in ["run-locked", "run-unreadable", "run-next"] {
        let Some((_lock, _record)) = attach_record(&state.0, id) else {
            incomplete = true;
            continue;
        };
        processed.push(id);
    }
    assert!(incomplete);
    assert_eq!(processed, ["run-next"]);
}

#[cfg(target_os = "linux")]
#[test]
fn restart_releases_only_the_slot_matching_the_adopted_exit_receipt() {
    use pg_worker_core::hosts::Role;

    let state = StateDir::new();
    let run = "run-adopted";
    let absent_pid = i32::MAX as u32;
    let identity = json!({"pid": absent_pid, "start_time": 42, "group": null, "pgid": absent_pid});
    let mut record = RunRecord::create(
        &state.0,
        run,
        "fixture",
        json!({
            "role": "implement",
            "proc": identity.clone(),
            "attempts": [{
                "started": 1.0,
                "status": "running",
                "proc": identity,
                "leg": {}
            }]
        })
        .as_object()
        .unwrap()
        .clone(),
        Status::Running,
        1.0,
    )
    .unwrap();
    let slot = slots::ActiveSlot {
        run_id: run.into(),
        pid: absent_pid,
        start_time: 42,
        role: Role::Implement,
        class: slots::SlotClass::Writer,
        repo_id: "fixture".into(),
        seat_slot: None,
        group: None,
        reservation_mb: 1,
        created_ms: 1000,
        bound: true,
    };
    let mut different_owner = slot.clone();
    different_owner.start_time = 43;
    let mut different_role = slot.clone();
    different_role.role = Role::Review;
    slots::with_table(&state.0, Duration::from_secs(1), |table| {
        table.active = vec![slot, different_owner, different_role];
    })
    .unwrap();
    // Model a crash after adopted-exit settlement was saved and before the slot was freed.
    crate::reconcile_store::settle(&state.0, &mut record, 1, "ended_unobserved", 2000).unwrap();
    for _ in 0..2 {
        let mut guard = Guard {
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            _owner: None,
        };
        start(&state.0, &mut guard).unwrap();
        let remaining = slots::with_table(&state.0, Duration::from_secs(1), |table| {
            table
                .active
                .iter()
                .map(|slot| (slot.start_time, slot.role))
                .collect::<Vec<_>>()
        })
        .unwrap();
        assert_eq!(remaining, [(43, Role::Implement), (42, Role::Review)]);
    }
}
