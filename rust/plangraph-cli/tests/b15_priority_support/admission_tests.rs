use super::replay;
use crate::fixture;
use plangraph_cli::feeder::Run;
use serde_json::{json, Value};

fn add_ready(input: &mut Value, key: &str, file: &str) {
    input["items"].as_array_mut().unwrap().push(json!({
        "key":key, "priority":10, "state":"open", "files":[file]
    }));
    input["ready"].as_array_mut().unwrap().push(json!(key));
}

#[test]
fn counts_queued_writers_and_controllers_as_feeder_slots() {
    let mut input = fixture();
    input["runs"][0]["status"] = json!("queued");
    let runs: Vec<Run> = serde_json::from_value(input["runs"].clone()).unwrap();
    assert!(runs[0].writer() && runs[5].writer());
    assert_eq!(runs.iter().filter(|run| run.writer()).count(), 4);

    let out = replay(input).unwrap();
    assert_eq!(
        out["busy_writers_by_host"],
        json!({"fixture-a":2,"fixture-b":2,"fixture-idle":0})
    );
    assert_eq!(
        out["busy_writers_by_host_and_priority"]["fixture-a"]["10"],
        1
    );
    assert_eq!(out["ledger"]["sample:ACTIVE-2"]["owner"], "run-a");
}

#[test]
fn proposes_only_one_batch_with_seven_busy_slots() {
    let mut input = fixture();
    for i in 0..3 {
        input["runs"].as_array_mut().unwrap().push(json!({
            "run_id":format!("extra-writer-{i}"), "status":"running",
            "role":"writer", "host":"fixture-a"
        }));
    }
    add_ready(&mut input, "other:ALPHA-1", "src/alpha.rs");
    add_ready(&mut input, "other:BETA-1", "src/beta.rs");

    let out = replay(input).unwrap();
    assert_eq!(out["new_batches"], json!([["other:ALPHA-1"]]));
    assert_eq!(out["ready_unbatched_by_priority"]["10"], 2);
    assert_eq!(out["busy_writers_by_host"]["fixture-a"], 5);
    assert_eq!(out["busy_writers_by_host"]["fixture-b"], 2);
}

#[test]
fn excludes_active_same_project_family_with_disjoint_files() {
    let mut input = fixture();
    input["items"].as_array_mut().unwrap().push(json!({
        "key":"sample:ALPHA-1", "priority":10, "state":"active"
    }));
    input["runs"].as_array_mut().unwrap().push(json!({
        "run_id":"run-alpha", "status":"running", "role":"writer",
        "host":"fixture-a", "item_key":"sample:ALPHA-1", "files":["src/alpha-one.rs"]
    }));
    add_ready(&mut input, "sample:ALPHA-2", "src/alpha-two.rs");
    add_ready(&mut input, "other:ALPHA-2", "src/other-alpha.rs");

    let out = replay(input).unwrap();
    assert_eq!(out["new_batches"], json!([["other:ALPHA-2"]]));
}
