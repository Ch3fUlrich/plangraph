use super::*;
use serde_json::{json, Value};

#[test]
fn sampler_records_each_host_without_inventing_memory() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let ready = state.join("host-ready");
    std::fs::create_dir(&ready).unwrap();
    let host = |id| {
        json!({
            "id":id,"aliases":[],"transport":"local","os":"linux",
            "state_dir":state,"session_mb":1,"roles":["implement"],
            "caps":{"max_runs":2,"max_writers":1,"max_seats":1,"max_sessions":1,"mem_floor_mb":4096},
            "warmup":{"warmup_s":1,"ramp_mb":{"implement":1024}},
            "repos":{}
        })
    };
    let registry = serde_json::from_value::<HostRegistry>(json!({
        "version":1,"self":"busy","hosts":[host("busy"),host("idle"),
            host("stale"),host("missing"),host("previous"),host("future"),host("failed"),host("no-memory")]
    }))
    .unwrap();
    for (host, checked_at, free, ok) in [
        ("busy", "1970-01-01T01:10:01Z", json!(0), true),
        (
            "idle",
            "1970-01-01T01:10:01.123456+00:00",
            json!(10000),
            true,
        ),
        ("stale", "1970-01-01T01:00:00Z", json!(10000), true),
        ("previous", "1970-01-01T00:59:59Z", json!(10000), true),
        ("future", "1970-01-01T01:10:01.999999Z", json!(10000), true),
        ("failed", "1970-01-01T01:10:01Z", json!(10000), false),
        ("no-memory", "1970-01-01T01:10:01Z", Value::Null, true),
    ] {
        std::fs::write(
            ready.join(format!("{host}.json")),
            json!({"host":host,"checked_at":checked_at,"mem_available_mb":free,"ok":ok})
                .to_string(),
        )
        .unwrap();
    }
    let now = DateTime::parse_from_rfc3339("1970-01-01T01:10:01.5Z")
        .unwrap()
        .to_utc();
    let sampled = sample(state, &ready, &registry, || now).unwrap();
    let rows = sampled
        .hosts
        .iter()
        .map(|row| (row.host.as_str(), row.free_mb, row.status));
    use Status::*;
    assert_eq!(
        rows.collect::<Vec<_>>(),
        [
            ("busy", Some(0), Ready),
            ("idle", Some(10000), Ready),
            ("stale", None, Stale),
            ("missing", None, Missing),
            ("previous", None, PreviousHour),
            ("future", None, Future),
            ("failed", Some(10000), FailedReadiness),
            ("no-memory", None, MissingMemory),
        ],
    );
    assert!(sampled.hosts.iter().all(|row| row.floor_mb == 4096));
    let snapshots = read(state, 3600, 7200).unwrap();
    assert_eq!(snapshots[&3600], sampled);
    assert!(read(state, 0, 3600).unwrap().is_empty());
}
