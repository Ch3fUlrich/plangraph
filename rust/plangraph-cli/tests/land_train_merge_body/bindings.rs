use super::{stderr, Fixture};
use serde_json::{json, Value};
use std::{fs, process::Output};

pub(super) fn assert_refused(output: Output, reason: &str) {
    assert_eq!(output.status.code(), Some(3), "{}", stderr(&output));
    assert!(output.stdout.is_empty());
    assert!(
        stderr(&output).contains(reason),
        "expected {reason}: {}",
        stderr(&output)
    );
}

#[test]
fn exact_seat_mappings_do_not_bypass_a_stale_ready_receipt() {
    let mut fixture = Fixture::new();
    let body = fixture.dir.path().join("body");
    let valid = fixture.command(None);
    assert!(valid.status.success(), "{}", stderr(&valid));
    fs::write(&body, valid.stdout).unwrap();

    fixture.manifest.parts[1].receipt.head = fixture.manifest.parts[0].head.clone();
    assert_refused(fixture.command(None), "receipt: part #2");
    assert_refused(fixture.command(Some(&body)), "receipt: part #2");
}

#[test]
fn saved_seat_needs_item_head_and_acceptance() {
    let fixture = Fixture::new();
    let path = fixture
        .dir
        .path()
        .join("records/fixture/run-p2C/record.json");
    let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut missing_key = original.clone();
    missing_key.as_object_mut().unwrap().remove("item_key");
    let mut missing_head = original.clone();
    missing_head.as_object_mut().unwrap().remove("head_sha");
    let mut failed = original;
    failed["stdout_tail"] = json!("VERDICT: FAIL\nTEST_GAMING: no\n");
    for (record, reason) in [
        (missing_key, "record identity mismatch"),
        (missing_head, "review diff head mismatch"),
        (failed, "review is not a passing witnessed seat"),
    ] {
        fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert_refused(fixture.command(None), reason);
    }
}

#[test]
fn merge_body_uses_the_saved_roster_at_the_exact_part_head() {
    let mut fixture = Fixture::new();
    let run = "run-p2B";
    let path = fixture
        .dir
        .path()
        .join(format!("records/fixture/{run}/record.json"));
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["item_keys"] = json!(["demo:B", "demo:C"]);
    let head = &fixture.manifest.parts[1].head;
    let binding = json!({
        "head_sha": head,
        "base_sha": fixture.manifest.parts[0].head,
        "diff_sha256": "d".repeat(64),
    });
    record["review_binding"] = binding.clone();
    record["completion"]["review_binding"] = binding;
    fixture.runs["2"]["demo:C"] = json!(run);
    fs::write(&path, record.to_string()).unwrap();

    let output = fixture.command(None);
    assert!(output.status.success(), "{}", stderr(&output));
    let body = String::from_utf8(output.stdout).unwrap();
    for key in ["demo:B", "demo:C"] {
        assert!(body.contains(&format!("Review-Run: {key} {run} {head}")));
    }

    let mut wrong_head = record.clone();
    wrong_head["head_sha"] = json!(fixture.manifest.parts[0].head);
    fs::write(&path, wrong_head.to_string()).unwrap();
    assert_refused(fixture.command(None), "review diff head mismatch");

    let mut wrong_diff = record.clone();
    wrong_diff["completion"]["review_binding"]["diff_sha256"] = json!("e".repeat(64));
    fs::write(&path, wrong_diff.to_string()).unwrap();
    assert_refused(fixture.command(None), "review diff binding mismatch");

    for roster in [json!(["demo:B", "demo:D"]), json!(["demo:C", 7])] {
        record["item_keys"] = roster;
        fs::write(&path, record.to_string()).unwrap();
        assert_refused(fixture.command(None), "record identity mismatch");
    }
}

#[test]
fn external_mapping_refuses_a_run_id_with_path_components() {
    let mut fixture = Fixture::new();
    fixture.runs["2"]["demo:C"] = json!("run-../fixture");
    assert_refused(fixture.command(None), "invalid cited run id");
}
