use super::*;
use crate::{hosts::Role, slots::SlotClass};

#[test]
fn acquire_makes_no_table_access_before_reservation() {
    use std::sync::mpsc::{self, RecvTimeoutError};

    let dir = tempfile::tempdir().unwrap();
    let gate = Gate {
        state: Arc::new((
            Mutex::new(State {
                held: 1,
                ..State::default()
            }),
            Condvar::new(),
        )),
        max_runs: 1,
        bind: Some(SlotBind::new(SlotBindCfg {
            slots_dir: dir.path().into(),
            daemon_pid: 31,
            daemon_start_time: 42,
            role: Role::Implement,
            class: SlotClass::Other,
            repo_id: "fixture".into(),
            reservation_mb: 0,
        })),
    };
    gate.enqueued("run-wait", &Map::new()).unwrap();
    std::thread::scope(|scope| {
        let (entered, entering) = mpsc::channel();
        let (result, outcome) = mpsc::channel();
        let gate = &gate;
        let early = crate::slots::with_table(dir.path(), Duration::from_secs(2), |table| {
            assert_eq!(table.queued[0].run_id, "run-wait");
            scope.spawn(move || {
                entered.send(()).unwrap();
                let _ = result.send(gate.acquire("run-wait", &AtomicBool::new(false)));
            });
            entering.recv_timeout(Duration::from_secs(2)).unwrap();
            outcome.recv_timeout(Duration::from_secs(3))
        });
        let (lock, changed) = &*gate.state;
        lock.lock().unwrap().held = 0;
        changed.notify_all();
        assert!(matches!(early.unwrap(), Err(RecvTimeoutError::Timeout)));
        let Ok(Admit::Granted(_permit)) = outcome.recv_timeout(Duration::from_secs(5)) else {
            panic!("waiting run did not receive its reservation");
        };
        crate::slots::with_table(dir.path(), Duration::from_secs(2), |table| {
            assert!(table.queued.is_empty());
            assert_eq!(table.active[0].run_id, "run-wait");
        })
        .unwrap();
    });
}

#[test]
fn a_cancelled_wait_does_not_repeat_the_pending_write() {
    let dir = tempfile::tempdir().unwrap();
    let gate = Gate {
        state: Arc::new((Mutex::new(State::default()), Condvar::new())),
        max_runs: 1,
        bind: Some(SlotBind::new(SlotBindCfg {
            slots_dir: dir.path().into(),
            daemon_pid: 31,
            daemon_start_time: 42,
            role: Role::Implement,
            class: SlotClass::Other,
            repo_id: "fixture".into(),
            reservation_mb: 0,
        })),
    };
    gate.enqueued("run-fixture", &Map::new()).unwrap();
    let table = dir.path().join("slots.json");
    let saved = dir.path().join("slots.saved");
    std::fs::rename(&table, &saved).unwrap();
    std::fs::create_dir(&table).unwrap();
    let outcome = gate.acquire("run-fixture", &AtomicBool::new(true));
    assert!(matches!(outcome, Admit::Cancelled));
    std::fs::remove_dir(&table).unwrap();
    std::fs::rename(saved, table).unwrap();
    gate.enqueued("run-next", &Map::new()).unwrap();
    let queued = crate::slots::with_table(dir.path(), Duration::from_secs(1), |table| {
        table
            .queued
            .iter()
            .map(|ticket| ticket.run_id.clone())
            .collect::<Vec<_>>()
    })
    .unwrap();
    assert_eq!(queued, ["run-next"]);
}
