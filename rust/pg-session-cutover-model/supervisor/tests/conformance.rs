use pg_session_supervisor::{replay, Trace, TRACE_VERSION};

#[test]
fn versioned_scenarios() {
    for (name, source) in [
        ("recycle", include_str!("fixtures/recycle-v1.json")),
        ("waiter", include_str!("fixtures/waiter-v1.json")),
    ] {
        check_scenario(name, source);
    }
}

#[test]
fn scenario_13_keeps_fallback_alarm_and_receipt_separate() {
    check_scenario("timing", include_str!("fixtures/timing-v1.json"));
}

#[test]
fn follow_up_and_beats_wait_for_the_window_and_block_session_crons() {
    check_scenario("follow-up", include_str!("fixtures/follow-up-v1.json"));
}

fn check_scenario(name: &str, source: &str) {
    let trace: Trace = serde_json::from_str(source).unwrap_or_else(|why| panic!("{name}: {why}"));
    assert_eq!(trace.version, TRACE_VERSION, "{name}");
    replay(&trace).unwrap_or_else(|why| panic!("{name}: {why:?}"));
}

#[test]
fn unknown_trace_version_is_refused() {
    let trace: Trace =
        serde_json::from_str(r#"{"version":2,"role":"sample","jobs":[],"steps":[]}"#).unwrap();
    assert_eq!(
        replay(&trace),
        Err(pg_session_supervisor::ReplayError::Version(2))
    );
}
