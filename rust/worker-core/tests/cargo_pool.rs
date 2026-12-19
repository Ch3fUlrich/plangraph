#![cfg(unix)]
use pg_worker_core::{
    cargo_pool::{
        acquire_check_slot, acquire_slot, configured_slot_count, count_cargo_lock_waits,
        enforce_pool, enforce_pool_cap, existing_pool_slots, pool_slots, reap_stale_leases,
        record_lock_wait, resource_slot_limit, slot_count, slot_limit, summarize_lock_waits,
        LockWaitSample, LockWaitTracker,
    },
    disk_hygiene::{scan, Report},
};
use std::{
    fs,
    process::Command,
    sync::{Arc, Barrier},
    time::Instant,
};

/// If a descendant still has a build artifact open after fast checks, retain the target for hygiene.
#[cfg(target_os = "linux")]
#[test]
fn temporary_check_target_survives_an_open_artifact() {
    let temp = tempfile::tempdir().unwrap();
    let primary = temp.path().join("target");
    let check =
        pg_worker_core::cargo_pool::acquire_temporary_check_target(&primary, "test-check").unwrap();
    let target = check.path.clone();
    let artifact = target.join("output");
    let _reader = fs::File::create(&artifact).unwrap();
    pg_worker_core::disk_runtime::test_support::with_current_process(|| drop(check));
    assert!(artifact.is_file());
}

#[test]
fn slot_limit_follows_cores_and_ram_without_a_fixed_three() {
    let gib = 1u64 << 30;
    assert_eq!(resource_slot_limit(Some(32), Some(62 * gib)), 8);
    assert_eq!(
        resource_slot_limit(Some(32), Some(24 * gib)),
        4,
        "RAM binds"
    );
    assert_eq!(
        resource_slot_limit(Some(8), Some(62 * gib)),
        2,
        "cores bind"
    );
    assert_eq!(
        resource_slot_limit(Some(2), Some(4 * gib)),
        2,
        "a check slot beside the primary"
    );
    assert_eq!(
        resource_slot_limit(Some(512), Some(4096 * gib)),
        16,
        "bounded"
    );
    assert_eq!(resource_slot_limit(Some(16), None), 4);
    assert_eq!(resource_slot_limit(None, None), 3);
}

#[test]
fn busy_pool_lists_each_slot_holder() {
    use pg_worker_core::cargo_pool::{lease_file_path, slot_holders};

    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("cargo-target");
    let _first = acquire_slot(&primary, 2, "primary-holder", None).unwrap();
    let second = acquire_slot(&primary, 2, "secondary-holder", None).unwrap();
    let holders = slot_holders(&primary, 2).unwrap();
    assert_eq!(holders.len(), 2);
    for (i, name) in ["primary-holder", "secondary-holder"]
        .into_iter()
        .enumerate()
    {
        let (slot, record) = &holders[i];
        let record = record.as_ref().unwrap();
        assert_eq!(*slot, i);
        assert_eq!(record.run_id, name);
        assert_eq!(record.pid, std::process::id());
    }
    fs::write(lease_file_path(&second.path).unwrap(), "broken").unwrap();
    let holders = slot_holders(&primary, 2).unwrap();
    assert!(holders[0].1.is_some());
    assert!(matches!(holders[1], (1, None)));
}

#[test]
fn slot_count_scales_with_free_disk_and_defaults_to_three() {
    let gib = 1024 * 1024 * 1024;
    assert_eq!(slot_count(100 * gib, 0, 3), 3);
    assert_eq!(slot_count(100 * gib, 15 * gib, 3), 3);
    assert_eq!(slot_count(30 * gib, 15 * gib, 3), 2);
    assert_eq!(slot_count(10 * gib, 15 * gib, 3), 1);
}

#[test]
fn three_parallel_cargo_builds_show_no_file_lock_wait_and_record_telemetry() {
    let tmp = tempfile::tempdir().unwrap();
    // One fixture per build: parallel `cargo` runs on one manifest also wait on its
    // Cargo.lock, which is not the target-directory lock the pool removes.
    let fixtures: Vec<_> = (0..3)
        .map(|i| {
            let dir = tmp.path().join(format!("fixture-{i}"));
            fs::create_dir_all(dir.join("src")).unwrap();
            fs::write(
                dir.join("Cargo.toml"),
                "[package]\nname = \"pool-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
            )
            .unwrap();
            fs::write(dir.join("src/lib.rs"), "pub fn answer() -> u32 { 42 }\n").unwrap();
            dir
        })
        .collect();

    let primary = tmp.path().join("cache/cargo-target");
    let state = tmp.path().join("state");
    fs::create_dir_all(&state).unwrap();
    let slots = pool_slots(&primary, 3).unwrap();
    assert_eq!(slots.len(), 3);

    let barrier = Arc::new(Barrier::new(3));
    let mut handles = Vec::new();
    for (i, crate_dir) in fixtures.iter().enumerate() {
        let barrier = Arc::clone(&barrier);
        let crate_dir = crate_dir.clone();
        let primary = primary.clone();
        let state = state.clone();
        handles.push(std::thread::spawn(move || {
            let run_id = format!("run-parallel-{i}");
            let lease = acquire_slot(&primary, 3, &run_id, Some(&state)).unwrap();
            barrier.wait();
            let started = Instant::now();
            let output = Command::new("cargo")
                .args(["check", "--offline", "--manifest-path"])
                .arg(crate_dir.join("Cargo.toml"))
                .env("CARGO_TARGET_DIR", &lease.path)
                .env("CARGO_BUILD_BUILD_DIR", &lease.path)
                .env("CARGO_HOME", state.join(format!("cargo-home-{i}")))
                .env("CARGO_INCREMENTAL", "0")
                .output()
                .unwrap();
            let elapsed_ms = started.elapsed().as_millis() as u64;
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "cargo failed: {stderr}");
            assert!(
                !stderr.contains("Blocking waiting for file lock"),
                "unexpected lock wait in pool build: {stderr}"
            );
            let waits = count_cargo_lock_waits(&stderr);
            let mut tracker = LockWaitTracker::default();
            for line in stderr.lines() {
                tracker.observe(line, 0);
            }
            let (events, lock_wait_ms) = tracker.finish(elapsed_ms);
            assert_eq!((events, lock_wait_ms), (0, 0));
            record_lock_wait(
                &state,
                &LockWaitSample {
                    host: "test-host".into(),
                    run_id,
                    slot: lease.slot_index,
                    build_ms: elapsed_ms.max(1),
                    lock_wait_ms,
                    blocking_events: waits,
                    ts: 1,
                },
            )
            .unwrap();
            (lease.slot_index, lease.path.clone(), waits)
        }));
    }

    let mut seen_slots = Vec::new();
    for handle in handles {
        let (idx, path, waits) = handle.join().unwrap();
        assert_eq!(waits, 0, "parallel pool slot had cargo lock wait");
        assert!(path.exists());
        seen_slots.push(idx);
    }
    seen_slots.sort();
    assert_eq!(seen_slots, vec![0, 1, 2]);

    let summary = summarize_lock_waits(&state).unwrap();
    assert_eq!(summary["test-host"].builds, 3);
    assert_eq!(summary["test-host"].blocking_events, 0);
}

#[test]
fn pool_reaps_dead_and_terminal_leases_and_bounds_total_size_under_n_times_cap() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("cache/cargo-target");
    let state = tmp.path().join("state");
    fs::create_dir_all(state.join("runs/run-done")).unwrap();
    fs::write(
        state.join("runs/run-done/record.json"),
        r#"{"status":"completed"}"#,
    )
    .unwrap();

    let slots = pool_slots(&primary, 3).unwrap();
    for (idx, slot) in slots.iter().enumerate() {
        fs::create_dir_all(slot.join("debug")).unwrap();
        fs::write(slot.join("debug/blob"), vec![0u8; 4096]).unwrap();
        if idx == 0 {
            // Stale lease from a completed run with no lock held.
            let lease_file = slot.with_file_name(format!(
                "{}.lease.json",
                slot.file_name().unwrap().to_str().unwrap()
            ));
            fs::write(
                lease_file,
                r#"{"run_id":"run-done","pid":99999999,"acquired_at":1}"#,
            )
            .unwrap();
        }
    }

    // Hold slot 1 live so cleanup cannot touch it.
    let live = acquire_slot(&primary, 3, "run-live", Some(&state)).unwrap();
    // Slot 0 was reaped because no lock was held and run-done is terminal; so live took slot 0!
    assert_eq!(live.slot_index, 0);

    let reaped = reap_stale_leases(&slots, Some(&state)).unwrap();
    assert_eq!(reaped, 0);

    // Cap each slot to 2048 bytes (total N * cap = 3 * 2048 = 6144 bytes).
    // Slot 0 is live (4096 bytes), slots 1 & 2 are idle (4096 bytes each -> total 12288 > 6144).
    let mut report = Report {
        free_bytes: 50_000_000_000,
        alarm: false,
        dry_run: false,
        freed_bytes: 0,
        actions: vec![],
        skipped: vec![],
        error: None,
        projected: Default::default(),
    };
    let total_after = enforce_pool_cap(&primary, &slots, 2048, true, &mut report).unwrap();
    assert!(
        slots[0].join("debug/blob").exists(),
        "live slot must survive"
    );
    assert!(
        total_after <= 3 * 2048,
        "total {total_after} exceeded N*cap {}: {report:?}",
        3 * 2048
    );
    assert!(scan(&slots[1]).map_or(0, |x| x.0) <= 2048);
    assert!(scan(&slots[2]).map_or(0, |x| x.0) <= 2048);
}

#[test]
fn lock_wait_tracker_measures_real_wait_from_blocking_line_to_next_line() {
    let mut tracker = LockWaitTracker::default();
    tracker.observe("   Compiling a v0.1.0", 10);
    tracker.observe("    Blocking waiting for file lock on build directory", 100);
    tracker.observe(
        "    Blocking waiting for file lock on artifact directory",
        150,
    );
    tracker.observe("   Compiling b v0.1.0", 400);
    tracker.observe("    Blocking waiting for file lock on build directory", 500);
    // A wait still open at the end of the build counts up to its end.
    assert_eq!(tracker.finish(650), (3, 300 + 150));
}

#[test]
fn lock_wait_tracker_reports_zero_without_blocking_lines() {
    let mut tracker = LockWaitTracker::default();
    tracker.observe("   Compiling a v0.1.0", 10);
    tracker.observe("    Finished dev profile", 900);
    assert_eq!(tracker.finish(1000), (0, 0));
}

#[test]
fn pool_discovery_counts_slots_and_enforce_pool_trims_idle_slots_without_slot_locks() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("cache/cargo-target");
    for slot in pool_slots(&primary, 3).unwrap() {
        fs::create_dir_all(slot.join("debug")).unwrap();
        fs::write(slot.join("debug/blob"), vec![0u8; 4096]).unwrap();
    }
    // Lease, lock and stray files beside the slots are not slots.
    let leased = acquire_slot(&primary, 3, "run-live", None).unwrap();
    let found = existing_pool_slots(&primary);
    assert_eq!(found, pool_slots(&primary, 3).unwrap());
    assert_eq!(configured_slot_count(&primary), slot_limit());

    let mut report = Report::default();
    let total = enforce_pool(&primary, 2048, None, true, &mut report).unwrap();
    assert!(leased.path.join("debug/blob").exists(), "leased slot kept");
    assert!(total <= 4096 + 2 * 2048, "total {total}: {report:?}");
    assert!(scan(&found[1]).map_or(0, |x| x.0) <= 2048);
    assert!(scan(&found[2]).map_or(0, |x| x.0) <= 2048);
}

#[test]
#[serial_test::serial(cap_env)]
fn configured_cap_ignores_non_finite_and_negative_values() {
    use pg_worker_core::cargo_pool::{configured_cap_bytes, DEFAULT_CARGO_TARGET_CAP_GB};
    let default = DEFAULT_CARGO_TARGET_CAP_GB * 1024 * 1024 * 1024;
    // The variables are read only by this test in this process; no host file may leak in.
    let config = tempfile::tempdir().unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    for (value, expected) in [
        ("inf", default),
        ("-1", default),
        ("nan", default),
        ("2", 2 << 30),
    ] {
        std::env::set_var("PLANGRAPH_CARGO_TARGET_CAP_GB", value);
        assert_eq!(configured_cap_bytes(), expected, "{value}");
    }
    std::env::remove_var("PLANGRAPH_CARGO_TARGET_CAP_GB");
}

#[test]
fn default_cap_sits_above_one_full_workspace_debug_build() {
    use pg_worker_core::cargo_pool::{
        cap_bytes_from, watermark_bytes, DEFAULT_CARGO_TARGET_CAP_GB,
    };
    let gib = 1u64 << 30;
    // Measured: 20.87 GB and 25.90 GB for one cold full-workspace cargo test (LE-CARGO-CAP-BELOW-FULL-WORKSPACE-BUILD).
    assert!(DEFAULT_CARGO_TARGET_CAP_GB * gib > 26 * gib);
    let cap = cap_bytes_from(None, None);
    assert_eq!(cap, DEFAULT_CARGO_TARGET_CAP_GB * gib);
    assert!(watermark_bytes(cap) < cap && watermark_bytes(cap) >= 20 * gib);
}

#[test]
fn host_config_file_sets_the_cap_and_the_environment_overrides_it() {
    use pg_worker_core::cargo_pool::{cap_bytes_from, DEFAULT_CARGO_TARGET_CAP_GB};
    let default = DEFAULT_CARGO_TARGET_CAP_GB << 30;
    assert_eq!(cap_bytes_from(None, Some("40\n")), 40 << 30);
    assert_eq!(cap_bytes_from(Some("2"), Some("40")), 2 << 30);
    assert_eq!(cap_bytes_from(Some("nan"), Some("40")), 40 << 30);
    assert_eq!(cap_bytes_from(None, Some("-3")), default);
    assert_eq!(cap_bytes_from(None, Some("garbage")), default);
}

#[test]
#[serial_test::serial(cap_env)]
fn config_file_is_read_from_the_config_home() {
    use pg_worker_core::cargo_pool::{cap_config_file, configured_cap_bytes};
    let config = tempfile::tempdir().unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    std::env::remove_var("PLANGRAPH_CARGO_TARGET_CAP_GB");
    let file = cap_config_file().unwrap();
    assert!(file.starts_with(config.path()));
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "48\n").unwrap();
    assert_eq!(configured_cap_bytes(), 48 << 30);
}

#[test]
fn a_check_run_leases_an_own_pool_slot_before_the_writers_primary() {
    use pg_worker_core::cargo_cache::{try_exclusive_lease, try_shared_lease};
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("cache/cargo-target");
    let slots = pool_slots(&primary, 3).unwrap();

    let first = acquire_check_slot(&primary, 3, "check-1", None).unwrap();
    let second = acquire_check_slot(&primary, 3, "check-2", None).unwrap();
    assert_eq!(
        (first.path.as_path(), first.exclusive()),
        (slots[1].as_path(), true)
    );
    assert_eq!(second.path, slots[2]);
    // Writers keep their shared lease of the primary while both checks run.
    assert!(try_shared_lease(&primary).unwrap().is_some());

    // Writers and reclaim retain their normal primary lease behavior.
    let third = acquire_check_slot(&primary, 3, "check-3", None).unwrap_err();
    assert_eq!(third.kind(), std::io::ErrorKind::WouldBlock);
    let writer = try_shared_lease(&primary).unwrap().unwrap();
    assert!(try_exclusive_lease(&primary).unwrap().is_none());
    drop(writer);
    assert!(try_exclusive_lease(&primary).unwrap().is_some());
    drop(first);
    let fourth = acquire_check_slot(&primary, 3, "check-4", None).unwrap();
    assert_eq!(fourth.slot_index, 1);
}

#[test]
fn a_check_run_on_a_one_slot_pool_never_holds_the_primary_exclusively() {
    use pg_worker_core::cargo_cache::try_shared_lease;
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("cache/cargo-target");
    let busy = acquire_check_slot(&primary, 1, "check", None).unwrap_err();
    assert_eq!(busy.kind(), std::io::ErrorKind::WouldBlock);
    assert!(!primary.exists());
    std::fs::create_dir_all(primary.parent().unwrap()).unwrap();
    let writer = try_shared_lease(&primary).unwrap().unwrap();
    assert!(!primary.with_file_name("cargo-target.lease.json").exists());
    drop(writer);
    let reclaim = acquire_slot(&primary, 1, "reclaim", None).unwrap();
    let busy = acquire_check_slot(&primary, 1, "check", None).unwrap_err();
    assert_eq!(busy.kind(), std::io::ErrorKind::WouldBlock);
    drop(reclaim);
}

/// A saturated check pool must refuse admission without touching the primary.
#[test]
fn a_saturated_check_pool_leaves_the_primary_unopened() {
    let temp = tempfile::tempdir().unwrap();
    let primary = temp.path().join("cache/cargo-target");
    let slot = acquire_check_slot(&primary, 2, "holder", None).unwrap();
    assert_eq!(slot.slot_index, 1);
    let error = acquire_check_slot(&primary, 2, "waiting", None).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    assert!(!primary.exists(), "admission touched the primary");
    let lock = pg_worker_core::cargo_cache::lease_lock_path(&primary).unwrap();
    assert!(!lock.exists(), "admission opened the primary lock");
}

#[cfg(target_os = "linux")]
#[test]
fn leased_cargo_budget_follows_busy_slots_and_preserves_caller_jobs() {
    use pg_worker_core::cargo_pool::configure_build_command;
    use pg_worker_core::rust_build::BuildMode;

    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("cargo-target");
    let mut leases = vec![acquire_slot(&primary, 8, "first", None).unwrap()];
    for (cores, jobs, override_jobs) in [(32, "32", None), (32, "4", None), (8, "1", Some("7"))] {
        let mut cargo = Command::new("sh");
        cargo.args([
            "-c",
            "printf '%s %s ' \"$CARGO_BUILD_JOBS\" \"$RUST_TEST_THREADS\"; nice",
        ]);
        cargo.env_remove("RUST_TEST_THREADS");
        match override_jobs {
            Some(value) => cargo.env("CARGO_BUILD_JOBS", value),
            None => cargo.env_remove("CARGO_BUILD_JOBS"),
        };
        configure_build_command(&mut cargo, &primary, cores, None, BuildMode::Suite).unwrap();
        let output = cargo.output().unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8(output.stdout).unwrap();
        let inherited_nice = Command::new("nice").output().unwrap();
        let inherited_nice: i32 = String::from_utf8(inherited_nice.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(
            stdout.trim(),
            format!(
                "{} {jobs} {}",
                override_jobs.unwrap_or(jobs),
                inherited_nice.max(10)
            )
        );
        if leases.len() == 1 {
            leases.extend(
                (1..8).map(|i| acquire_slot(&primary, 8, &format!("build-{i}"), None).unwrap()),
            );
        }
    }
}

/// Old queue files and identity-free legacy rows do not suppress a current sample.
#[test]
fn check_queue_keeps_recent_waits_and_prunes_expired_records() {
    use pg_worker_core::cargo_pool::{check_queue_waits, record_check_queue, CheckQueueWait};
    let root = tempfile::tempdir().unwrap();
    let now = 1_000_000;
    for (pid, started, finished) in [
        (21, now - 8 * 86_400, Some(now - 8 * 86_400 + 1)),
        (22, now - 20, None),
        (23, now - 11, Some(now - 10)),
    ] {
        record_check_queue(
            root.path(),
            &CheckQueueWait {
                host: "fixture".into(),
                run_id: format!("run-{pid}"),
                pid,
                process_start: None,
                started,
                finished,
                waited_ms: 1000,
                queued_on: vec![],
            },
        )
        .unwrap();
    }
    let legacy = root
        .path()
        .join(format!("cargo-check-waits/22-{}.json", now - 20));
    let mut row: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&legacy).unwrap()).unwrap();
    row.as_object_mut().unwrap().remove("process_start");
    std::fs::write(&legacy, serde_json::to_vec(&row).unwrap()).unwrap();
    let rows = check_queue_waits(root.path(), now).unwrap();
    assert_eq!(rows.iter().map(|r| r.pid).collect::<Vec<_>>(), [23]);
    let stale = root
        .path()
        .join(format!("cargo-check-waits/21-{}.json", now - 8 * 86_400));
    assert!(!stale.exists());
}
