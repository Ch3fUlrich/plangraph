use super::clock::FakeClock;
use super::config::{Config, BUILTIN};
use super::finding::Severity;
use super::inbox::Store;
use super::probe_fake::FakeProbe;
use super::runner::{run_checks, runner_line, Runtime};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn check_error_becomes_blind_finding_and_exit_0() {
    let state = tempfile::tempdir().unwrap();
    let store = Store::new(state.path());
    let runtime = Runtime {
        env: Default::default(),
        home: state.path().into(),
        host: "fixture".into(),
        roles: BTreeSet::from(["worker".into()]),
        config: Config::parse(BUILTIN).unwrap(),
        probe: Arc::new(FakeProbe {
            reads_fail: true,
            ..Default::default()
        }),
    };
    let clock = FakeClock(10_000);
    let report = run_checks(
        &clock,
        Arc::new(runtime),
        &store,
        Some("feeder.error"),
        Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(report.checked, 1);
    assert_eq!(report.blind, 1);
    let inbox = store.read().unwrap();
    let row = inbox.list("overseer", 10_000)[0];
    assert_eq!(row.check, "oversight.blind");
    assert_eq!(row.key, "oversight.blind:feeder.error:fixture");
    assert_eq!(row.severity, Severity::Warn);
    assert_eq!(row.evidence["reason"], "signal unreadable");
    assert_eq!(
        runner_line(&store, &clock, "fixture"),
        "RUNNER OK fixture 0s"
    );
}

#[test]
fn stale_heartbeat_prints_runner_stale_on_empty_inbox() {
    let state = tempfile::tempdir().unwrap();
    let store = Store::new(state.path());
    let clock = FakeClock(10_000);
    assert!(store.read().unwrap().list("overseer", 10_000).is_empty());
    assert_eq!(
        runner_line(&store, &clock, "fixture"),
        "RUNNER STALE fixture unknown"
    );
}

#[test]
fn stale_finding_checks_prior_heartbeat_then_clears_after_recovery() {
    let state = tempfile::tempdir().unwrap();
    let store = Store::new(state.path());
    let runtime = Arc::new(Runtime {
        env: Default::default(),
        home: state.path().into(),
        host: "fixture".into(),
        roles: BTreeSet::new(),
        config: Config::parse(BUILTIN).unwrap(),
        probe: Arc::new(FakeProbe::default()),
    });
    let run = |now, forced| {
        run_checks(
            &FakeClock(now),
            Arc::clone(&runtime),
            &store,
            forced,
            Duration::from_secs(1),
        )
        .unwrap()
    };
    let read = |now| {
        store
            .read()
            .unwrap()
            .list("overseer", now)
            .into_iter()
            .find(|row| row.check == "oversight.stale")
            .cloned()
            .unwrap()
    };

    assert_eq!(run(10_000, None).checked, 1);
    let missing = read(10_000);
    assert!(missing.evidence["age_seconds"].is_null());
    assert!(missing.is_open());
    for now in [10_060, 10_120, 10_300] {
        run(now, None);
    }
    assert!(!read(10_300).is_open());

    let clock = FakeClock(10_481);
    assert_eq!(
        runner_line(&store, &clock, "fixture"),
        "RUNNER STALE fixture 181s"
    );
    assert_eq!(run(clock.0, Some("oversight.stale")).checked, 1);
    assert_eq!(
        runner_line(&store, &clock, "fixture"),
        "RUNNER OK fixture 0s"
    );
    let stale = read(clock.0);
    assert!(stale.is_open());
    assert_eq!(stale.id, missing.id);
    assert_eq!(stale.evidence["age_seconds"], 181);
}
