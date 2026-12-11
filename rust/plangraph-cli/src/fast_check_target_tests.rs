use super::*;

#[cfg(unix)]
#[test]
fn wait_for_pool_slot_times_out_if_every_lease_stays_busy() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("cargo-target");
    let _lease = cargo_pool::acquire_slot(&primary, 1, "busy", None).unwrap();
    let timeout = Duration::from_millis(25);
    let start = Instant::now();

    let error = acquire_slot_with_wait(&primary, 1, "waiting-run", timeout, &None).unwrap_err();

    assert!(start.elapsed() >= timeout);
    assert!(error.contains("all 1 cargo pool slots are busy"), "{error}");
    assert!(error.contains("timed out"), "{error}");
}

#[cfg(unix)]
#[test]
fn busy_pool_message_names_each_holder() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("cargo-target");
    let _lease = cargo_pool::acquire_slot(&primary, 1, "holder-run", None).unwrap();
    let error =
        acquire_slot_with_wait(&primary, 1, "waiting-run", Duration::from_millis(25), &None)
            .unwrap_err();
    assert!(error.starts_with(POOL_BUSY), "{error}");
    assert!(error.contains("held by holder-run pid="), "{error}");
}

#[test]
fn slot_wait_for_a_busy_pool_defaults_to_900_seconds() {
    for (value, seconds) in [
        (None, 900),
        (Some("0"), 0),
        (Some("45"), 45),
        (Some("7200"), 7200),
    ] {
        assert_eq!(slot_wait(value), Ok(Duration::from_secs(seconds)));
    }
    for invalid in ["x", "-1", "+1", "1.5", "7201", "18446744073709551615"] {
        assert_eq!(
            slot_wait(Some(invalid)).unwrap_err(),
            "PG_FAST_CHECK_SLOT_WAIT_S must be whole seconds from 0 to 7200"
        );
    }
}

#[cfg(unix)]
#[test]
fn resolve_cargo_target_waits_when_all_pool_slots_are_busy() {
    use std::{sync::mpsc, thread};

    let tmp = tempfile::tempdir().unwrap();
    let worktree = tmp.path().join("wt");
    std::fs::create_dir_all(&worktree).unwrap();
    let primary = tmp.path().join("cache/cargo-target");
    let count = cargo_pool::configured_slot_count(&primary);
    let mut leases: Vec<_> = (0..count)
        .map(|i| cargo_pool::acquire_slot(&primary, count, &format!("busy-{i}"), None).unwrap())
        .collect();
    let released = leases.last().unwrap().path.clone();
    let (tx, rx) = mpsc::channel();
    thread::scope(|scope| {
        scope.spawn(|| {
            let _ = tx.send(resolve_cargo_target(
                &worktree,
                &primary,
                "waiting-run",
                TEST_WAIT,
                &None,
            ));
        });
        let early = rx.recv_timeout(Duration::from_millis(150));
        drop(leases.pop());
        assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
        let lease = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert_eq!(lease.path, released);
    });
}

#[test]
fn a_pool_of_one_slot_is_refused_busy_at_once() {
    let start = Instant::now();
    let error = refuse_without_check_slot(1).unwrap_err();
    assert!(error.starts_with(POOL_BUSY), "{error}");
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(refuse_without_check_slot(2).is_ok());
}
