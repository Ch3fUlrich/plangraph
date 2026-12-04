#![cfg(target_os = "linux")]

#[allow(dead_code)]
mod feeder_safety_support;

use feeder_safety_support::{Feeder, FIXED_FACTS, JOURNAL};
use serde_json::Value;

const HOST: &str = "fixture-feeder";
const INVALID_READY: &str = "not JSON";
const EMPTY_READY: &str = r#"{"items":[]}"#;

fn tick_response(ready_reply: &str, status: u16) -> (Feeder, i32, Value) {
    let feeder = Feeder::new(HOST);
    feeder.write("ready.json", ready_reply);
    feeder.write("ready-status", status.to_string());
    let (exit, row) = feeder.feed("", FIXED_FACTS);
    assert_eq!(feeder.rows(JOURNAL), std::slice::from_ref(&row));
    for effect in ["claims", "releases", "spawns"] {
        assert!(!feeder.at(effect).exists(), "unexpected {effect}: {row}");
    }
    (feeder, exit, row)
}

fn tick(ready_reply: &str) -> (Feeder, i32, Value) {
    tick_response(ready_reply, 200)
}

#[test]
fn empty_204_from_ready_requires_json_and_records_transport_metadata() {
    let (_, exit, row) = tick_response("", 204);
    assert_eq!(exit, 2, "{row}");
    assert_eq!(row["error"], true, "{row}");
    let reason = row["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("keeper response missing required JSON: route=ready status=204 "),
        "{row}"
    );
    assert!(reason.contains("content_type= body_bytes=0"), "{row}");
}

#[test]
fn invalid_keeper_json_records_one_error_event() {
    let (_, exit, row) = tick(INVALID_READY);
    assert_eq!(exit, 2, "{row}");
    assert_eq!(row["decision"], "refused", "{row}");
    assert_eq!(row["error"], true, "{row}");
    assert_eq!(row["host"], HOST, "{row}");
    assert_eq!(row["finding"], "no_progress", "{row}");
    let reason = row["reason"].as_str().expect("recorded error reason");
    assert!(
        reason.starts_with("keeper response invalid JSON: route=ready status=200 "),
        "{row}"
    );
    assert!(reason.contains("content_type=application/json"), "{row}");
    assert!(reason.contains("body_bytes=8"), "{row}");
    assert_eq!(row["dry_run"], false, "{row}");
    chrono::DateTime::parse_from_rfc3339(row["at"].as_str().expect("recorded event time"))
        .expect("RFC 3339 event time");
}

#[test]
fn successful_empty_keeper_reply_records_only_an_idle_event() {
    let (_, exit, row) = tick(EMPTY_READY);
    assert_eq!(exit, 0, "{row}");
    assert_eq!(row["decision"], "idle", "{row}");
    assert_eq!(row["reason"], "no_eligible_item", "{row}");
    assert_eq!(row["host"], HOST, "{row}");
    assert!(row.get("error").is_none(), "{row}");
    assert!(row.get("finding").is_none(), "{row}");
}

fn oversight_inbox(feeder: &Feeder) -> Vec<Value> {
    let run = feeder
        .command()
        .args(["oversight", "run", "--check", "feeder.error"])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "oversight run --check feeder.error exited {}: {}",
        run.status,
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(run.stdout, b"OVERSIGHT checked=1 blind=0 dropped=0\n");
    let inbox = feeder
        .command()
        .args(["oversight", "inbox", "--role", "overseer", "--json"])
        .output()
        .unwrap();
    assert!(
        inbox.status.success(),
        "{}",
        String::from_utf8_lossy(&inbox.stderr)
    );
    let stdout = String::from_utf8(inbox.stdout).unwrap();
    serde_json::from_str(stdout.lines().last().expect("oversight inbox JSON")).unwrap()
}

#[test]
fn invalid_keeper_json_raises_one_oversight_alarm() {
    let (feeder, exit, row) = tick(INVALID_READY);
    assert_eq!(exit, 2, "{row}");
    let alarms = oversight_inbox(&feeder);
    assert_eq!(alarms.len(), 1, "{alarms:?}");
    let alarm = &alarms[0];
    assert_eq!(alarm["check"], "feeder.error", "{alarm}");
    assert_eq!(alarm["host"], HOST, "{alarm}");
    assert_eq!(alarm["count"], 1, "{alarm}");
}

#[test]
fn successful_empty_keeper_reply_raises_no_oversight_alarm() {
    let (feeder, exit, row) = tick(EMPTY_READY);
    assert_eq!(exit, 0, "{row}");
    let alarms = oversight_inbox(&feeder);
    assert!(alarms.is_empty(), "{alarms:?}");
}
