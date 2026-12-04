#[cfg(target_os = "linux")]
#[test]
fn slot_bind_cfg_binds_only_with_reconcile_on_and_a_daemon_identity() {
    let state = tempfile::tempdir().unwrap();
    assert!(super::slot_bind_cfg(state.path(), false, None)
        .unwrap()
        .is_none());
    assert_eq!(
        super::slot_bind_cfg(state.path(), true, None).unwrap_err(),
        "slot bind: daemon start time unreadable"
    );
    let binding = super::daemon_slot_binding(state.path(), true)
        .unwrap()
        .unwrap();
    let pid = std::process::id();
    let started =
        pg_worker_core::run::group_unix::proc_start_time(std::path::Path::new("/proc"), pid)
            .unwrap();
    assert_eq!(binding.slots_dir, state.path());
    assert_eq!(
        (binding.daemon_pid, binding.daemon_start_time),
        (pid, started)
    );
}

#[cfg(unix)]
#[test]
fn transient_accept_errors_are_retryable() {
    for code in [23, 24] {
        assert!(super::retryable_accept(&std::io::Error::from_raw_os_error(
            code
        )));
    }
    for kind in [
        std::io::ErrorKind::Interrupted,
        std::io::ErrorKind::WouldBlock,
        std::io::ErrorKind::ConnectionAborted,
    ] {
        assert!(super::retryable_accept(&std::io::Error::from(kind)));
    }
    assert!(!super::retryable_accept(&std::io::Error::from(
        std::io::ErrorKind::PermissionDenied
    )));
}

#[cfg(windows)]
#[test]
fn windows_serve_configuration_binds_with_reconciliation_enabled() {
    let state = tempfile::tempdir().unwrap();
    let binding = super::daemon_slot_binding(state.path(), true)
        .unwrap()
        .unwrap();
    assert_eq!(binding.slots_dir, state.path());
    assert_eq!(binding.daemon_pid, std::process::id());
    assert_ne!(binding.daemon_start_time, 0);
    assert!(super::daemon_slot_binding(state.path(), false)
        .unwrap()
        .is_none());
}

#[cfg(windows)]
#[test]
fn windows_run_binds_slots_when_reconcile_is_on() {
    let child = "PG_TEST_WINDOWS_SERVE_BINDING_CHILD";
    if std::env::var_os(child).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "serve::tests::windows_run_binds_slots_when_reconcile_is_on",
            ])
            .env(child, "1")
            .env("PLANGRAPH_RELIABILITY_RECONCILE", "on")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}"
        );
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let cfg = super::SupervisorCfg::new(pg_worker_core::run::supervise::Config::default());
    let (guard, supervisor) = super::prepare_supervisor(state.path(), cfg).unwrap();
    assert!(guard.owns_reconciliation());
    let run = pg_worker_core::run::record::new_run_id();
    supervisor.claim_run(&run).unwrap();
    let claim = std::fs::read(state.path().join("runs").join(run).join("claim")).unwrap();
    let owner: serde_json::Value = serde_json::from_slice(&claim).unwrap();
    let pid = std::process::id();
    let started = pg_worker_core::run::group_windows::creation_time(pid).unwrap();
    assert_eq!(owner, serde_json::json!({"pid":pid,"start_time":started}));
}
