//! A native writer run's own cargo target: seeded from an idle slot, never waiting, kept for a
//! resume, swept only when dead.
#![cfg(unix)]
use pg_worker_core::{
    cargo_cache::{try_exclusive_lease, try_shared_lease},
    cargo_pool,
    cargo_run_target::{self, acquire_run_target, run_target_path},
    disk_hygiene::Report,
    disk_runtime::test_support::with_current_process,
};
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

fn warm(slot: &Path) {
    fs::create_dir_all(slot.join("debug/deps")).unwrap();
    fs::write(slot.join("debug/deps/libdep.rlib"), "compiled").unwrap();
}

/// Sweep the actual targets against the fixture process's cwd and open files.
fn sweep_at_for_tests(
    primary: &Path,
    state: Option<&Path>,
    apply: bool,
    now: SystemTime,
    report: &mut Report,
) -> std::io::Result<u64> {
    with_current_process(|| {
        cargo_run_target::sweep_at_for_tests(primary, state, apply, now, report)
    })
}

#[test]
fn nested_legacy_targets_are_neither_seeded_nor_trimmed_with_the_primary() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("cargo-target");
    let legacy = primary.join("run-12345678");
    warm(&primary);
    warm(&legacy);

    let run = acquire_run_target(&primary, "run-current", 8).unwrap();
    assert!(run.path.join("debug/deps/libdep.rlib").is_file());
    assert!(!run.path.join("run-12345678").exists());
    cargo_pool::enforce_pool_cap(
        &primary,
        std::slice::from_ref(&primary),
        0,
        true,
        &mut Report::default(),
    )
    .unwrap();
    assert!(legacy.join("debug/deps/libdep.rlib").is_file());
    assert!(!primary.join("debug/deps/libdep.rlib").exists());
}

/// Acquiring the checkout's Cargo lease leaves its Git status clean.
#[test]
fn cargo_lease_does_not_dirty_a_fresh_checkout() {
    let checkout = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = pg_worker_core::git_test_support::command(checkout.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["init", "-q"]);
    fs::write(
        checkout.path().join(".gitignore"),
        include_str!("../../../.gitignore"),
    )
    .unwrap();
    let rust = checkout.path().join("rust");
    fs::create_dir(&rust).unwrap();
    git(&["add", ".gitignore"]);
    git(&["commit", "-qm", "fixture checkout"]);

    let target = rust.join("target");
    let _lease = try_exclusive_lease(&target).unwrap().unwrap();
    assert!(rust.join("target.plangraph-lock").is_file());
    assert_eq!(git(&["status", "--porcelain", "--untracked-files=all"]), "");
}

#[test]
fn a_run_target_is_seeded_from_an_idle_slot_and_cold_without_one() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("target");
    warm(&primary);
    let seeded = acquire_run_target(&primary, "run-a", u64::MAX).unwrap();
    assert!(seeded.path.join("debug/deps/libdep.rlib").exists());
    assert!(
        primary.join("debug/deps/libdep.rlib").exists(),
        "the seed stays"
    );
    let cold_root = tempfile::tempdir().unwrap();
    let cold = acquire_run_target(&cold_root.path().join("target"), "run-a", u64::MAX).unwrap();
    assert!(
        cold.path.is_dir() && fs::read_dir(&cold.path).unwrap().count() == 1,
        "only the stamp"
    );
    let small = acquire_run_target(&primary, "run-b", 0).unwrap();
    assert!(
        !small.path.join("debug").exists(),
        "a seed over the disk budget is skipped"
    );
}

#[test]
fn the_seed_copy_skips_a_source_whose_lease_or_cargo_lock_is_held() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("target");
    warm(&primary);
    {
        let _held = try_exclusive_lease(&primary).unwrap().unwrap();
        let run = acquire_run_target(&primary, "run-leased", u64::MAX).unwrap();
        assert!(
            !run.path.join("debug").exists(),
            "a leased source is not copied"
        );
    }
    use std::os::fd::AsRawFd;
    fs::write(primary.join("debug/.cargo-lock"), "").unwrap();
    let lock = fs::File::open(primary.join("debug/.cargo-lock")).unwrap();
    assert_eq!(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    let run = acquire_run_target(&primary, "run-cargo-locked", u64::MAX).unwrap();
    assert!(
        !run.path.join("debug").exists(),
        "a source under a cargo build is not copied"
    );
    // Unlock explicitly: a concurrent fork may briefly share the descriptor, so a close alone can
    // leave the flock held.
    unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) };
    drop(lock);
    let run = acquire_run_target(&primary, "run-free", u64::MAX).unwrap();
    assert!(run.path.join("debug/deps/libdep.rlib").exists());
}

/// A primary-target seed and legacy spawn may hold shared leases at the same time.
#[test]
fn seed_is_compatible_with_a_shared_primary_lease() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("target");
    warm(&primary);
    let _spawn = try_shared_lease(&primary).unwrap().unwrap();

    let run = acquire_run_target(&primary, "run-shared", u64::MAX).unwrap();
    assert!(run.path.join("debug/deps/libdep.rlib").is_file());
}

/// A large warm target is skipped even when a single run can afford to copy it.
#[test]
fn seed_caps_the_bytes_copied_per_run() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("target");
    warm(&primary);
    fs::File::create(primary.join("debug/deps/oversized.rlib"))
        .unwrap()
        .set_len(5 << 30)
        .unwrap();

    let run = acquire_run_target(&primary, "run-oversized", u64::MAX).unwrap();
    assert!(!run.path.join("debug").exists());
}

#[test]
fn two_runs_get_two_targets_and_a_resume_reuses_its_own() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("target");
    let a = acquire_run_target(&primary, "run-one", u64::MAX).unwrap();
    let b = acquire_run_target(&primary, "run-two", u64::MAX).unwrap();
    assert_ne!(a.path, b.path);
    assert!(
        acquire_run_target(&primary, "run-one", u64::MAX).is_err(),
        "held by a live run"
    );
    fs::write(a.path.join("kept"), "x").unwrap();
    let path = a.path.clone();
    drop(a);
    let again = acquire_run_target(&primary, "run-one", u64::MAX).unwrap();
    assert_eq!(again.path, path);
    assert!(path.join("kept").exists());
    assert_eq!(path, run_target_path(&primary, "run-one").unwrap());
    let (_, record) = cargo_pool::slot_lease(&primary, &path).unwrap().unwrap();
    assert_eq!(
        record.run_id, "run-one",
        "a fast check finds its run's target as a leased slot"
    );
    assert_eq!(cargo_pool::busy_slots(&primary).unwrap(), 2);
    assert!(with_current_process(|| cargo_run_target::reclaim_run_target(again)).unwrap());
    assert!(!path.exists());
}

/// The terminal run's lease cannot prove that an independent reader has closed its files.
#[cfg(target_os = "linux")]
#[test]
fn terminal_run_keeps_its_target_while_a_file_is_open() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let private = tmp.path().join("private");
    pg_worker_core::run::record_io::ensure_private_dir(&private).unwrap();
    let primary = private.join("target");
    let state = tmp.path().join("state");
    let reclaim = |lease| {
        with_current_process(|| cargo_run_target::reclaim_run_target_for(lease, None, Some(&state)))
            .unwrap()
    };
    let lease = acquire_run_target(&primary, "run-reader", 0).unwrap();
    let target = lease.path.clone();
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o700
    );
    fs::create_dir(target.join("debug")).unwrap();
    fs::write(target.join("debug/.cargo-lock"), []).unwrap();
    let open = fs::File::create(target.join("build-output")).unwrap();
    assert!(!reclaim(lease));
    assert!(target.is_dir());
    drop(open);
    let lease = acquire_run_target(&primary, "run-reader", 0).unwrap();
    assert!(reclaim(lease));
    assert!(!target.exists());
}

#[test]
fn sweep_reclaims_abandoned_seed_copies_and_keeps_the_held_one() {
    let temp = tempfile::tempdir().unwrap();
    let primary = temp.path().join("target");
    let pool = cargo_pool::pool_root(&primary).unwrap();
    let abandoned = pool.join(".seed-123.tmp");
    let busy = pool.join(".seed-fixture.tmp");
    pg_worker_core::run::record_io::ensure_private_dir(&abandoned).unwrap();
    pg_worker_core::run::record_io::ensure_private_dir(&busy).unwrap();
    warm(&abandoned);
    warm(&busy);
    let active = try_exclusive_lease(&busy).unwrap().unwrap();
    let state = temp.path().join("state");
    fs::create_dir(&state).unwrap();
    let later = SystemTime::now() + Duration::from_secs(2 * 3600);
    let mut report = Report::default();
    sweep_at_for_tests(&primary, Some(&state), true, later, &mut report).unwrap();
    assert!(!abandoned.exists(), "{report:?}");
    assert!(busy.exists());
    drop(active);
    sweep_at_for_tests(&primary, Some(&state), true, later, &mut report).unwrap();
    assert!(!busy.exists(), "{report:?}");
}

#[test]
fn the_sweep_keeps_a_live_runs_target_and_removes_a_dead_ones() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("target");
    let state = tmp.path().join("state");
    let live = acquire_run_target(&primary, "run-live", u64::MAX).unwrap();
    let dead = acquire_run_target(&primary, "run-dead", u64::MAX).unwrap();
    let running = acquire_run_target(&primary, "run-running", u64::MAX).unwrap();
    let (dead_path, running_path) = (dead.path.clone(), running.path.clone());
    drop(dead);
    drop(running);
    for (id, status) in [
        ("run-dead", "failed"),
        ("run-live", "running"),
        ("run-running", "running"),
    ] {
        let dir = state.join("runs").join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("record.json"),
            format!("{{\"status\":\"{status}\"}}"),
        )
        .unwrap();
    }
    let day = |days: u64| SystemTime::now() + Duration::from_secs(days * 24 * 3600 + 60);
    let mut report = Report::default();
    sweep_at_for_tests(&primary, Some(&state), true, day(0), &mut report).unwrap();
    assert!(
        dead_path.exists() && running_path.exists(),
        "recent targets stay"
    );
    sweep_at_for_tests(&primary, Some(&state), true, day(1), &mut report).unwrap();
    assert!(
        !dead_path.exists(),
        "a terminal run's idle target is removed"
    );
    assert!(running_path.exists(), "an unfinished run keeps its target");
    assert!(live.path.exists(), "a held target is never removed");
    sweep_at_for_tests(&primary, Some(&state), true, day(3), &mut report).unwrap();
    assert!(
        running_path.exists(),
        "an unfinished run keeps its target past the terminal grace"
    );
    fs::write(
        state.join("runs/run-running/record.json"),
        r#"{"status":"failed"}"#,
    )
    .unwrap();
    sweep_at_for_tests(&primary, Some(&state), true, day(3), &mut report).unwrap();
    assert!(
        !running_path.exists(),
        "an idle target of a now-terminal run goes"
    );
    assert!(live.path.exists(), "a held target is never removed");
}

#[test]
fn a_touched_target_keeps_its_warm_cache_past_the_idle_grace() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("target");
    let kept = acquire_run_target(&primary, "run-kept", u64::MAX).unwrap();
    let lost = acquire_run_target(&primary, "run-lost", u64::MAX).unwrap();
    let (kept_path, lost_path) = (kept.path.clone(), lost.path.clone());
    drop(kept);
    drop(lost);
    let old = SystemTime::now() - Duration::from_secs(5 * 24 * 3600);
    for path in [&kept_path, &lost_path] {
        let stamp = fs::File::options()
            .write(true)
            .open(path.join(".pg-run-used"))
            .unwrap();
        stamp.set_modified(old).unwrap();
    }
    pg_worker_core::cargo_run_target::touch_run_target(&kept_path);
    let mut report = Report::default();
    sweep_at_for_tests(&primary, None, true, SystemTime::now(), &mut report).unwrap();
    assert!(
        lost_path.exists(),
        "a sweep without run state keeps the target"
    );
    let state = tmp.path().join("state");
    fs::create_dir_all(&state).unwrap();
    sweep_at_for_tests(&primary, Some(&state), true, SystemTime::now(), &mut report).unwrap();
    assert!(kept_path.exists(), "a target used this turn stays");
    assert!(!lost_path.exists(), "an idle one goes");
}

/// Pool enforcement must preserve an unlocked live target, including the legacy short name.
#[test]
fn an_old_short_target_survives_sweep_between_turns() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("target");
    let state = tmp.path().join("state");
    let run = acquire_run_target(&primary, "run-12345678", 0).unwrap();
    let target = run.path.clone();
    fs::write(target.join("compiled"), "warm").unwrap();
    drop(run);
    let record = state
        .join("runs/run-12345678abcdef000000000000000000")
        .join("record.json");
    fs::create_dir_all(record.parent().unwrap()).unwrap();
    fs::write(&record, r#"{"run_kind":"native-codex","status":"waiting"}"#).unwrap();
    let now = SystemTime::now() + Duration::from_secs(7 * 86_400);
    let mut report = Report::default();

    sweep_at_for_tests(&primary, Some(&state), true, now, &mut report).unwrap();
    let turn_two = acquire_run_target(&primary, "run-12345678", 0).unwrap();
    assert_eq!(
        fs::read_to_string(turn_two.path.join("compiled")).unwrap(),
        "warm"
    );
}

/// A terminal record still owns its protected repository's target.
#[test]
fn terminal_protected_run_keeps_its_external_cargo_target() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("target");
    let state = tmp.path().join("state");
    let repo = tmp.path().join("basic-analysis");
    fs::create_dir(&repo).unwrap();
    let state_run = state.join("runs/run-protected");
    fs::create_dir_all(&state_run).unwrap();
    fs::write(
        state_run.join("record.json"),
        serde_json::to_vec(&serde_json::json!({"status":"completed","repo":repo})).unwrap(),
    )
    .unwrap();
    let lease = acquire_run_target(&primary, "run-protected", 0).unwrap();
    let target = lease.path.clone();
    warm(&target);
    drop(lease);
    let now = SystemTime::now() + Duration::from_secs(7 * 86_400);
    for apply in [false, true] {
        let mut report = Report::default();
        sweep_at_for_tests(&primary, Some(&state), apply, now, &mut report).unwrap();
        assert!(target.join("debug/deps/libdep.rlib").is_file());
        assert!(report.actions.is_empty());
        assert!(report
            .skipped
            .iter()
            .any(|line| line.contains("protected project")));
    }
}

/// Dry-run and apply agree on a removable target, with one journal entry naming its owner.
#[test]
fn dead_target_cleanup_journals_actual_removal() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("target");
    let state = tmp.path().join("state");
    let repo = tmp.path().join("fixture-project");
    let run = state.join("runs/run-journal");
    fs::create_dir_all(&run).unwrap();
    fs::write(
        run.join("record.json"),
        serde_json::to_vec(&serde_json::json!({"status":"completed","repo":repo})).unwrap(),
    )
    .unwrap();
    let lease = acquire_run_target(&primary, "run-journal", 0).unwrap();
    let target = lease.path.clone();
    drop(lease);
    let now = SystemTime::now() + Duration::from_secs(7 * 86_400);
    let log = state.join("cleanup.ndjson");
    for apply in [false, true] {
        let mut report = Report::default();
        sweep_at_for_tests(&primary, Some(&state), apply, now, &mut report).unwrap();
        assert_eq!(target.exists(), !apply);
        assert!(
            report
                .actions
                .iter()
                .any(|line| line.contains(target.to_str().unwrap())),
            "{report:?}"
        );
        assert_eq!(log.exists(), apply);
    }
    let lines = fs::read_to_string(log).unwrap();
    let rows: Vec<serde_json::Value> = lines
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let removed = rows.iter().find(|row| row["event"] == "removed").unwrap();
    assert_eq!(removed["path"], target.to_str().unwrap());
    assert_eq!(removed["repo"], repo.to_str().unwrap());
    assert_eq!(removed["rule"], "dead-run-cargo-target");
    assert!(removed["time"].as_str().is_some());
}

/// An abandoned target with a durable cancellation can be reclaimed on the first sweep.
#[test]
fn a_cancelled_run_target_is_reclaimed_without_the_warm_cache_grace() {
    let tmp = tempfile::tempdir().unwrap();
    let primary = tmp.path().join("target");
    let state = tmp.path().join("state");
    let cancelled = acquire_run_target(&primary, "run-cancelled", 0).unwrap();
    let target = cancelled.path.clone();
    warm(&target);
    let active = acquire_run_target(&primary, "run-active", 0).unwrap();
    let record = state.join("runs/run-cancelled");
    fs::create_dir_all(&record).unwrap();
    fs::write(
        record.join("record.json"),
        r#"{"status":"cancelled","ended":123,"survivors":[]}"#,
    )
    .unwrap();

    let mut report = Report::default();
    sweep_at_for_tests(&primary, Some(&state), true, SystemTime::now(), &mut report).unwrap();
    assert!(
        target.exists(),
        "a lock defeats even a cancellation receipt"
    );
    drop(cancelled);
    let bytes =
        sweep_at_for_tests(&primary, Some(&state), true, SystemTime::now(), &mut report).unwrap();
    assert!(bytes > 0);
    assert!(!target.exists(), "a cancelled run no longer owns its cache");
    assert!(
        active.path.exists(),
        "an unrelated build retains its own cache"
    );
}
