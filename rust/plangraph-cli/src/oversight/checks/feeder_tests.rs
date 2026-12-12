use super::super::config::{Config, BUILTIN};
use super::super::finding::Severity;
use super::super::probe_fake::FakeProbe;
use super::{Context, Observation};
use serde_json::Value;
use std::path::Path;

const HOME: &str = "/fixture";
const EVENTS: &str = "/fixture/.local/state/plangraph/feeder/events.jsonl";
const ERROR: &str = include_str!("../../../tests/fixtures/oversight/feeder-error.jsonl");

fn check(id: &str, probe: &FakeProbe, now: i64, prior: Value) -> Observation {
    let config = Config::parse(BUILTIN).unwrap();
    super::evaluate(&Context {
        check: config.check.iter().find(|row| row.id == id).unwrap(),
        probe,
        env: &Default::default(),
        home: Path::new(HOME),
        prior,
        now,
        heartbeat_age: None,
    })
    .unwrap()
}

#[test]
fn feeder_delivers_one_pool_alert_with_the_capacity_count() {
    for (decision, count) in [("idle", 0), ("spawned", 2)] {
        let mut probe = FakeProbe::default();
        let row = serde_json::json!({
            "decision": decision,
            "codex_pool": {"alert": {"windows": ["5h"], "startable_runs": count}},
        });
        probe.file(EVENTS, 7, 10_000, format!("{row}\n"));
        let alert = check("feeder.error", &probe, 10_000, Value::Null);
        assert_eq!(alert.signals.len(), 1);
        assert_eq!(alert.signals[0].subject, "codex-pool-underuse");
        assert_eq!(alert.signals[0].evidence["startable_runs"], count);
        assert!(check("feeder.error", &probe, 10_100, alert.data)
            .signals
            .is_empty());
    }
}

#[test]
fn feeder_error_requires_the_error_flag_even_for_a_routine_reason() {
    let mut probe = FakeProbe::default();
    let rows =
        r#"{"decision":"refused","reason":"ram","ready":1,"running_writers":1}"#.to_owned() + "\n";
    probe.file(EVENTS, 7, 10_000, rows);
    assert!(check("feeder.error", &probe, 10_000, Value::Null)
        .signals
        .is_empty());
    probe.file(
        EVENTS,
        7,
        10_120,
        r#"{"decision":"refused","reason":"ram","error":true}"#.to_owned() + "\n",
    );
    assert_eq!(
        check("feeder.error", &probe, 10_120, Value::Null).signals[0].severity,
        Severity::Warn
    );
}

#[test]
fn feeder_error_cursor_drains_rotated_file_with_a_torn_row() {
    let mut probe = FakeProbe::default();
    probe.file(EVENTS, 7, 10_000, format!("{ERROR}{}", ERROR.trim_end()));
    let first = check("feeder.error", &probe, 10_000, Value::Null);
    assert_eq!(first.signals[0].severity, Severity::Warn);
    probe.file(format!("{EVENTS}.1"), 7, 10_010, format!("{ERROR}{ERROR}"));
    probe.file(EVENTS, 8, 10_120, "{\"decision\":\"idle\"}\n");
    let second = check("feeder.error", &probe, 10_120, first.data);
    assert_eq!(second.signals[0].severity, Severity::Urgent);
    assert!(check("feeder.error", &probe, 10_240, second.data)
        .signals
        .is_empty());
}
