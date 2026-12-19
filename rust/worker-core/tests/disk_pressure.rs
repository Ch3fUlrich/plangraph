#![cfg(target_os = "linux")]

use pg_worker_core::disk_pressure::{self, Limits};
use std::{collections::BTreeMap, fs, io};

const GIB: u64 = 1 << 30;

/// Two GiB per minute closes admission before the byte hold line and recovery clears it.
#[test]
fn falling_work_disk_holds_admission_and_requests_cleanup_until_recovered() {
    let state = tempfile::tempdir().unwrap();
    let limits = Limits::new(5 * GIB, 10 * GIB, 15 * GIB).unwrap();
    let sample = |time, free| {
        disk_pressure::record(state.path(), time, BTreeMap::from([(7, free)]), limits).unwrap()
    };
    assert!(!sample(100, 25 * GIB).cleanup_needed());
    let crossing = sample(130, 24 * GIB);
    assert!(crossing.cleanup_needed());
    assert!(disk_pressure::require_capacity(state.path()).is_err());
    assert!(sample(160, 14 * GIB).cleanup_needed());
    assert!(!sample(190, 16 * GIB).cleanup_needed());
    assert!(disk_pressure::require_capacity(state.path()).is_ok());
}

/// A vanished device or failed sample keeps the established hold until measured recovery.
#[test]
fn missing_sample_keeps_an_existing_hold() {
    let state = tempfile::tempdir().unwrap();
    let limits = Limits::new(5 * GIB, 10 * GIB, 15 * GIB).unwrap();
    disk_pressure::record(state.path(), 100, BTreeMap::from([(7, 9 * GIB)]), limits).unwrap();
    let next = disk_pressure::record(state.path(), 130, BTreeMap::new(), limits).unwrap();
    assert!(next.cleanup_needed());
    assert!(disk_pressure::require_capacity(state.path()).is_err());
}

/// A complete sample replaces a held device after the configured mount obtains a new identity.
#[test]
fn complete_sample_retires_a_device_that_is_no_longer_present() {
    let state = tempfile::tempdir().unwrap();
    let limits = Limits::new(5 * GIB, 10 * GIB, 15 * GIB).unwrap();
    disk_pressure::record(state.path(), 100, BTreeMap::from([(7, 9 * GIB)]), limits).unwrap();
    let next = disk_pressure::record_with(
        state.path(),
        130,
        BTreeMap::from([(8, 20 * GIB)]),
        limits,
        true,
        |_| Ok(()),
    )
    .unwrap();
    assert!(!next.cleanup_needed());
    assert!(disk_pressure::require_capacity(state.path()).is_ok());
}

/// A failed outbox write preserves hold and alarm transitions for the next timer tick.
#[test]
fn pressure_events_reach_the_host_link_outbox_after_a_failed_delivery() {
    let state = tempfile::tempdir().unwrap();
    let limits = Limits::new(5 * GIB, 10 * GIB, 15 * GIB).unwrap();
    let free = BTreeMap::from([(7, 4 * GIB)]);
    let pressure =
        disk_pressure::record_with(state.path(), 100, free.clone(), limits, true, |_| {
            Err(io::Error::other("outbox unavailable"))
        })
        .unwrap();
    assert!(pressure.cleanup_needed());
    assert!(disk_pressure::require_capacity(state.path()).is_err());
    disk_pressure::record_with(state.path(), 130, free, limits, true, |snapshot| {
        snapshot.publish(state.path())
    })
    .unwrap();
    let mut statuses = Vec::new();
    for row in fs::read_dir(state.path().join("watchdog/outbox")).unwrap() {
        let row = fs::read(row.unwrap().path()).unwrap();
        let event: serde_json::Value = serde_json::from_slice(&row).unwrap();
        assert_eq!(event["rule"], disk_pressure::RULE);
        assert_eq!(event["observed_at"], 100);
        statuses.push(event["status"].as_str().unwrap().to_owned());
    }
    statuses.sort();
    assert_eq!(statuses, ["alarm", "hold"]);
}
