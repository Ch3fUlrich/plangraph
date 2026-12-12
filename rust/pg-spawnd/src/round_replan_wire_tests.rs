use super::*;
use std::cell::RefCell;

/// Exercise the installed serializer and the receiver's validator without a socket or key file.
pub(super) fn validate_wire(key: &str, line: &str) -> Result<(), ToolError> {
    let output = crate::test_python::command()
        .args([
            "-c",
            r#"
import json, sys
from types import SimpleNamespace
from plangraph.fleet_bus.client import BusClient, Refused
from plangraph.fleet_bus.contract import BusError, canonical_post, new_state, sign, validate_post
key, line = sys.argv[1:]
secret = b"x" * 32
now = 1700000000
cfg = SimpleNamespace(host="fixture", key_id="fixture")
client = SimpleNamespace(cfg=cfg, clock=lambda: now, _nonce=lambda: "nonce", _secret=lambda: secret)
try:
    BusClient._check_text(line)
    BusClient._payload(client, {"msg_id": key, "to": "routing", "text": line})
    envelope = {"from": cfg.host, "to": "routing", "ts": now, "nonce": "nonce",
                "msg_id": key, "kid": cfg.key_id, "text": line}
    body = json.dumps(envelope, ensure_ascii=True, separators=(",", ":")).encode()
    ack = validate_post(lambda _: secret, body, sign(secret, canonical_post(envelope)), now, new_state())
    assert ack["msg_id"] == key and not ack["dup"] and len(body) <= 4096
except Refused as error:
    assert "bus cap" in str(error)
    sys.exit(73)
except BusError as error:
    assert error.code == "too_large"
    sys.exit(73)
"#,
            key,
            line,
        ])
        .output()
        .unwrap();
    match output.status.code() {
        Some(0) => Ok(()),
        Some(73) => Err(parameter(
            "replan_bus_too_large: fixture validator refused wire bytes",
        )),
        _ => panic!(
            "validator failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    }
}

#[test]
fn a_legacy_oversized_sending_report_recovers_to_one_valid_wire_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    refused_run(state);
    let path = job_file(state);
    let mut job = load(&path).ok().unwrap();
    job["plan"] = json!({"slices":[]});
    job["closed"] = json!(true);
    job["report"] = json!("sending");
    job["report_line"] = json!(format!("REPLAN p:I {}", "😀".repeat(387)));
    save(&path, &job).ok().unwrap();
    let ports = Fixture {
        validate_wire: true,
        ..Fixture::default()
    };
    assert_eq!(run_pending(state, &ports)[0].1, "done");
    assert_eq!(run_pending(state, &ports)[0].1, "done");
    assert_eq!(ports.count("route "), 1);
    let ids = ports.sent_keys.borrow();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0], ids[1]);
    let saved = load(&path).ok().unwrap();
    assert_eq!(saved["report"], "sent");
    assert_eq!(saved["report_full"], job["report_line"]);
}

#[test]
fn a_receiptless_return_in_sending_state_does_not_release_or_report() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    refused_run(state);
    let path = job_file(state);
    let mut job = load(&path).ok().unwrap();
    job["kind"] = json!("return");
    job["pr"] = json!("");
    job["plan"] = json!({"slices":[]});
    job["report"] = json!("sending");
    job["report_line"] = json!("legacy return");
    save(&path, &job).ok().unwrap();
    let ports = Fixture::default();
    assert!(run_pending(state, &ports)[0]
        .1
        .contains("replan_claims_unbound"));
    assert!(ports.calls.borrow().is_empty());
    assert_eq!(load(&path).ok().unwrap()["report"], "sending");
}

#[test]
fn a_prless_refusal_queues_a_return_without_inventing_claim_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let prompt = include_str!("../tests/fixtures/feeder-batch-input.txt");
    let members = pg_spawnd::batch_writer_brief::typed_keys(prompt)
        .unwrap()
        .unwrap();
    let item = &members[0];
    for number in 1..=3 {
        let id = format!("run-prless{number}");
        let verdict = state.join(format!("{id}.json"));
        let finding = json!({"severity":"HIGH","confirmed":true,"text":"fixture"});
        std::fs::write(
            &verdict,
            json!({"writer_run_id":id,"item_key":item,"pr":null,
            "verdict":"REQUEST_CHANGES","findings":[finding]})
            .to_string(),
        )
        .unwrap();
        crate::runs::create(
            state,
            &id,
            "fixture",
            json!({"role":"implement","item_key":item,"writer_round":number,
                "round_verdict_file":verdict}),
            pg_worker_core::run::record::Status::Completed,
        )
        .ok()
        .unwrap();
    }
    let args = json!({"prompt":prompt,"card":{"item_key":item,"claims":{(item):99}}});
    let args = args.as_object().unwrap();
    let refused = crate::round_progress::admit(state, args).err().unwrap();
    let record = crate::round_progress::record_refusal(state, "fixture", args, refused)
        .ok()
        .unwrap();
    assert_eq!(record["replan"], "queued");
    let ports = Fixture {
        claim_epochs: RefCell::new([(item.clone(), 99)].into()),
        ..Fixture::default()
    };
    assert!(run_pending(state, &ports)[0]
        .1
        .contains("replan_claims_unbound"));
    assert!(ports.calls.borrow().is_empty());
    assert_eq!(ports.claim_epochs.borrow()[item], 99);
}

#[test]
fn legacy_sending_attaches_only_the_original_run_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let original = "run-original";
    crate::runs::create(
        state,
        original,
        "fixture",
        json!({"role":"implement","item_key":"p:I","batch_key":"p:BATCH",
            "round_cause":"initial","claim_epochs":{"p:I":7,"p:OTHER":8}}),
        pg_worker_core::run::record::Status::Completed,
    )
    .ok()
    .unwrap();
    refused_run(state);
    let path = job_file(state);
    let mut job = load(&path).ok().unwrap();
    job["kind"] = json!("return");
    job["pr"] = json!("");
    job["batch_key"] = json!("p:BATCH");
    job["queued_at"] = json!(pg_worker_core::run::finalize::now());
    job["plan"] = json!({"slices":[]});
    job["report"] = json!("sending");
    job["report_line"] = json!("legacy return");
    save(&path, &job).ok().unwrap();
    let ports = Fixture {
        claim_epochs: RefCell::new([("p:I".to_string(), 99), ("p:OTHER".to_string(), 8)].into()),
        ..Fixture::default()
    };
    assert_eq!(run_pending(state, &ports)[0].1, "done");
    assert_eq!(run_pending(state, &ports)[0].1, "done");
    let saved = load(&path).ok().unwrap();
    assert_eq!(saved["claims"]["p:I"]["epoch"], 7);
    assert_eq!(saved["origin_run_id"], original);
    assert_eq!(ports.claim_epochs.borrow()["p:I"], 99);
    assert!(!ports.claim_epochs.borrow().contains_key("p:OTHER"));
    assert_eq!(ports.count("release p:I 7"), 1);
    assert_eq!(ports.count("release p:OTHER 8"), 1);
    assert_eq!(ports.count("route "), 1);
}

#[test]
fn a_terminal_status_with_survivors_holds_admission_and_defers_return() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    crate::runs::create(
        state,
        "run-original",
        "fixture",
        json!({"role":"implement","item_key":"p:I","batch_key":"p:BATCH",
            "round_cause":"initial","claim_epochs":{"p:I":7},"survivors":[31415]}),
        pg_worker_core::run::record::Status::Completed,
    )
    .ok()
    .unwrap();
    let args = json!({"prompt":"### p:I | fixture\n", "card":{
        "item_key":"p:I", "batch_key":"p:BATCH", "round_cause":"fast_check", "failing_checks":1}});
    let args = args.as_object().unwrap();
    assert!(crate::lane_admit::admit_fixture(state, args)
        .err()
        .unwrap()
        .into_error_data()
        .message
        .starts_with("lane_collision:"));
    assert!(crate::round_progress::admit(state, args)
        .err()
        .unwrap()
        .into_error_data()
        .message
        .starts_with("round_in_flight:"));
    enqueue_return(state, "p:BATCH", "p:I", "no_progress", &[])
        .ok()
        .unwrap();
    let ports = Fixture {
        claim_epochs: RefCell::new([("p:I".to_string(), 7)].into()),
        ..Fixture::default()
    };
    assert!(run_pending(state, &ports)[0]
        .1
        .contains("replan_claims_unbound"));
    assert!(ports.calls.borrow().is_empty());

    let path = state.join("runs/run-original/record.json");
    let mut record = load(&path).ok().unwrap();
    record["survivors"] = json!([]);
    save(&path, &record).ok().unwrap();
    assert!(crate::lane_admit::admit_fixture(state, args).is_ok());
    assert_eq!(run_pending(state, &ports)[0].1, "done");
    assert_eq!(ports.count("release p:I 7"), 1);
    assert_eq!(ports.count("route "), 1);
}
