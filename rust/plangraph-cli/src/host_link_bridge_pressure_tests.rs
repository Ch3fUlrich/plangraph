use pg_worker_core::disk_pressure::{record_with, Limits};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs};

/// Route the sampler's actual hold, alarm and resume events to Keeper with their exact IDs.
#[test]
fn delivers_disk_pressure_transitions_from_the_sampler_outbox() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let limits = Limits::new(5, 10, 15).unwrap();
    for (at, free) in [(100, 4), (130, 20)] {
        record_with(
            state,
            at,
            BTreeMap::from([(7, free)]),
            limits,
            true,
            |snapshot| snapshot.publish(state),
        )
        .unwrap();
    }

    let mut messages = Vec::new();
    for entry in fs::read_dir(state.join("watchdog/outbox")).unwrap() {
        let bytes = fs::read(entry.unwrap().path()).unwrap();
        let event: Value = serde_json::from_slice(&bytes).unwrap();
        let mut sent = false;
        super::route(
            bytes.as_slice(),
            &|key| (key == "PG_HOST_LINK_SENDER").then(|| "system".into()),
            |message| {
                assert_eq!(message["from"], "system");
                assert_eq!(message["to"], "routing");
                assert_eq!(
                    message["key"],
                    "plangraph:LE-DISK-FILL-RATE-NOT-WATCHED-BUILDS-NOT-HELD-BEFORE-THE-FLOOR"
                );
                assert_eq!(message["msg_id"], event["event_id"]);
                messages.push(message["body"]["text"].as_str().unwrap().to_owned());
                sent = true;
                Ok(json!({"row": {"msg_id": message["msg_id"]}}))
            },
        )
        .unwrap();
        assert!(sent, "event reached the watchdog fallback: {event}");
        let status = event["status"].as_str().unwrap();
        let host = event["host"].as_str().unwrap();
        let free = if status == "resume" { 20 } else { 4 };
        assert_eq!(
            messages.last().unwrap(),
            &format!("Disk build {status} on {host}, device 7, {free} bytes free")
        );
    }
    assert_eq!(messages.len(), 3);
    for status in ["hold", "alarm", "resume"] {
        assert!(messages
            .iter()
            .any(|line| line.starts_with(&format!("Disk build {status} "))));
    }
}
