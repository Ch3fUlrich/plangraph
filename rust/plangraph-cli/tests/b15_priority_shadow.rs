mod b15_priority_support;
use b15_priority_support as priority;
use serde_json::{json, Value};

#[path = "../src/paths.rs"]
#[allow(dead_code)] // The standalone replay uses the path helpers through scope.rs.
mod paths;
#[path = "../src/feeder/scope.rs"]
mod scope;

const SAVED_PASS: &str = include_str!("fixtures/b15-priority-pass.json");

fn fixture() -> Value {
    serde_json::from_str(SAVED_PASS).unwrap()
}

#[test]
fn replays_parallelism_and_priority_from_unique_saved_keys() {
    let mut input = fixture();
    input["ready"]
        .as_array_mut()
        .unwrap()
        .push(json!("sample:CI-FIX-1"));
    let out = priority::replay(input).unwrap();

    assert_eq!(out["mode"], "SHADOW");
    assert_eq!(out["sample_id"], "synthetic-a44-c54");
    assert_eq!(out["as_of"], 1796300100_u64);
    assert_eq!(
        out["busy_writers_by_host"],
        json!({"fixture-a":2,"fixture-b":2,"fixture-idle":0})
    );
    assert_eq!(out["writer_target"], 8);
    assert_eq!(out["ready_unbatched_p8_plus"], 1);
    assert_eq!(
        out["priority_counts"],
        json!({"10":{"ready":1,"left":3},"9":{"ready":4,"left":5}})
    );
    assert_eq!(out["ledger"]["sample:CI-FIX-1"]["owner"], "B23");
    assert_eq!(out["ledger"]["other:CI-FIX-1"]["owner"], "B24");
    assert_eq!(out["ledger"]["sample:ACTIVE-2"]["owner"], "run-a");
    assert_eq!(out["ledger"]["sample:UNBATCHED"]["owner"], Value::Null);
}

#[test]
fn selects_every_disjoint_ready_batch_in_stable_order() {
    let mut input = fixture();
    let expected = priority::replay(input.clone()).unwrap();
    for field in ["hosts", "runs", "items", "ready", "batches"] {
        input[field].as_array_mut().unwrap().reverse();
    }
    assert_eq!(priority::replay(input.clone()).unwrap(), expected);
    assert_eq!(
        expected["selected_batches"],
        json!(["B-FREE", "B-INDEPENDENT", "B23"])
    );
    assert_eq!(expected["new_batches"], json!([]));
    assert_eq!(
        expected["priority_held_unbatched"],
        json!(["sample:UNBATCHED"])
    );
    assert_eq!(
        expected["held_batches"],
        json!({"B-BLOCKED":"dependency_pending","B-HELD":"write_set_overlap","B24":"write_set_overlap"})
    );

    input["quota_available"] = json!(false);
    let out = priority::replay(input).unwrap();
    assert_eq!(out["selected_batches"], expected["selected_batches"]);
    assert_eq!(out["new_batches"], json!([]));
}

#[test]
fn proposes_effective_p10_and_p9_before_lower_priority_pr_work() {
    let mut input = fixture();
    input["items"][3]["effective_priority"] = json!(9);
    for item in [
        json!({"key":"other:LESSON", "priority":8, "effective_priority":10,
            "state":"open", "files":["src/high.rs"]}),
        json!({"key":"other:CI-FIX-NEW", "priority":9,
            "state":"open", "files":["src/conflict.rs"]}),
        json!({"key":"other:OPEN-PR", "priority":8, "open_pr":true,
            "state":"open", "files":["src/conflict.rs"]}),
        json!({"key":"sample:SAVED-LOW", "priority":8, "state":"open",
            "files":["src/high.rs"]}),
        json!({"key":"sample:SAVED-DISJOINT", "priority":8, "state":"open",
            "files":["src/disjoint.rs"]}),
    ] {
        input["ready"]
            .as_array_mut()
            .unwrap()
            .push(item["key"].clone());
        input["items"].as_array_mut().unwrap().push(item);
    }
    input["batches"].as_array_mut().unwrap().extend([
        json!({"id":"B-LOW", "item_keys":["sample:SAVED-LOW"]}),
        json!({"id":"B-DISJOINT", "item_keys":["sample:SAVED-DISJOINT"]}),
    ]);

    let out = priority::replay(input).unwrap();
    assert_eq!(out["ready_unbatched_p8_plus"], 4);
    assert_eq!(
        out["new_batches"],
        json!([["other:LESSON"], ["other:CI-FIX-NEW"]])
    );
    assert_eq!(out["held_batches"]["B-LOW"], "write_set_overlap");
    assert_eq!(out["held_batches"]["B-DISJOINT"], "higher_priority_ready");
    assert_eq!(out["priority_held_unbatched"], json!(["sample:UNBATCHED"]));
    assert_eq!(out["ready_unbatched_by_priority"], json!({"9":1,"10":1}));
    assert_eq!(
        out["busy_writers_by_host_and_priority"],
        json!({"fixture-a":{"9":0,"10":1}, "fixture-b":{"9":1,"10":0},
            "fixture-idle":{"9":0,"10":0}})
    );
    println!(
        "SCENARIO_P10_P9 busy={} ready_unbatched={}",
        out["busy_writers_by_host_and_priority"], out["ready_unbatched_by_priority"]
    );
}

#[test]
fn keeps_the_existing_queue_at_the_writer_target() {
    let mut input = fixture();
    for i in 5..=8 {
        let key = format!("sample:ACTIVE-{i}");
        input["items"].as_array_mut().unwrap().push(json!({
            "key":key, "priority":8, "state":"active"
        }));
        input["runs"].as_array_mut().unwrap().push(json!({
            "run_id":format!("run-writer-{i}"), "host":"fixture-a", "role":"implement",
            "status":"running", "item_key":key, "files":[format!("src/active_{i}.rs")]
        }));
    }
    let out = priority::replay(input).unwrap();
    assert_eq!(out["busy_writers_by_host"]["fixture-a"], 6);
    assert_eq!(out["busy_writers_by_host"]["fixture-b"], 2);
    assert_eq!(out["ready_unbatched_p8_plus"], 1);
    assert_eq!(out["new_batches"], json!([]));
    assert_eq!(out["selected_batches"].as_array().unwrap().len(), 3);
}

#[test]
fn refuses_duplicate_batch_and_active_writer_ownership() {
    let mut batches = fixture();
    batches["batches"].as_array_mut().unwrap().push(json!({
        "id":"B-DUP","item_keys":["sample:CI-FIX-1"]
    }));
    let mut writers = fixture();
    writers["runs"][2]["item_key"] = json!("sample:ACTIVE-2");
    let mut split = fixture();
    split["batches"].as_array_mut().unwrap().push(json!({
        "id":"B-DUP","item_keys":["sample:ACTIVE-2"]
    }));

    for (input, key) in [
        (batches, "sample:CI-FIX-1"),
        (writers, "sample:ACTIVE-2"),
        (split, "sample:ACTIVE-2"),
    ] {
        let error = priority::replay(input).unwrap_err();
        assert!(error.contains("duplicate ownership"), "{error}");
        assert!(error.contains(key), "{error}");
    }
}

#[test]
fn reports_saved_compile_admission_by_exact_head_and_command() {
    let mut input = fixture();
    let command = "cargo test -p plangraph-cli --test b15_priority_shadow";
    let granted = json!({
        "head": "a".repeat(40), "command": command, "disposition": "admitted"
    });
    let pending = json!({
        "head": "b".repeat(40), "command": command, "disposition": "pending"
    });
    let refused = json!({
        "head": "b".repeat(40), "command": "cargo test --workspace",
        "disposition": "refused", "reason": "outside selector admission"
    });
    input["compile_admission"] = json!([refused, pending, granted]);
    input["runs"][0]["status"] = json!("queued");

    let out = priority::replay(input.clone()).unwrap();
    assert_eq!(out["compile_admission"], json!([granted, refused, pending]));
    assert_eq!(out["busy_writers_by_host"]["fixture-a"], 2);
    assert_eq!(out["ledger"]["sample:ACTIVE-2"]["owner"], "run-a");
    assert_eq!(out["held_batches"]["B-HELD"], "write_set_overlap");

    input["compile_admission"]
        .as_array_mut()
        .unwrap()
        .push(granted);
    assert!(priority::replay(input)
        .unwrap_err()
        .contains("duplicate compile admission"));
}

#[test]
fn archived_b23_overlap_counts_and_owns_each_complete_key_once() {
    let archive: Value =
        serde_json::from_str(include_str!("fixtures/b15-b23-overlap.json")).unwrap();
    let batch = archive["batch_keys"].as_array().unwrap();
    let unbatched = archive["ready_overlap"].as_array().unwrap();
    let same_id_other_project = json!("other:CI-FIX-01");
    let items: Vec<_> = batch
        .iter()
        .chain([&same_id_other_project])
        .enumerate()
        .map(|(i, key)| {
            json!({"key": key, "priority": 9, "state": "open", "files": [format!("src/fixture_{i}.rs")]})
        })
        .collect();
    let ready: Vec<_> = batch
        .iter()
        .chain(unbatched)
        .chain([&same_id_other_project])
        .collect();
    let mut input = fixture();
    input["items"] = json!(items);
    input["ready"] = json!(ready);
    input["batches"] = json!([{"id":"B23","item_keys":batch}]);
    input["runs"] = json!([]);

    let out = priority::replay(input).unwrap();
    assert_eq!(batch.len(), 20);
    assert_eq!(
        out["priority_counts"]["9"],
        json!({"ready": 21, "left": 21})
    );
    assert_eq!(out["ledger"].as_object().unwrap().len(), 21);
    assert_eq!(out["ready_unbatched_p8_plus"], 1);
    assert_eq!(out["selected_batches"], json!(["B23"]));
    assert_eq!(out["new_batches"], json!([[same_id_other_project]]));
    for key in batch {
        assert_eq!(out["ledger"][key.as_str().unwrap()]["owner"], "B23");
    }
}

#[test]
fn proposes_only_one_batch_for_an_unbatched_item_family() {
    let mut input = fixture();
    for i in 1..=8 {
        let key = format!("sample:CI-FIX-NEW-{i}");
        input["items"].as_array_mut().unwrap().push(json!({
            "key":key, "priority":9, "state":"open",
            "files":[format!("src/ci_fix_new_{i}.rs")]
        }));
        input["ready"].as_array_mut().unwrap().push(json!(key));
    }

    let out = priority::replay(input).unwrap();
    let batches = out["new_batches"].as_array().unwrap();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].as_array().unwrap().len(), 6);
}

#[test]
fn holds_lower_work_when_a_high_priority_item_is_ready_at_zero_slots() {
    let mut input = fixture();
    input["quota_available"] = json!(false);
    input["items"].as_array_mut().unwrap().push(json!({
        "key":"sample:NEW-P10", "priority":10, "state":"open",
        "files":["src/p10-new.rs"]
    }));
    input["ready"]
        .as_array_mut()
        .unwrap()
        .push(json!("sample:NEW-P10"));

    let out = priority::replay(input).unwrap();
    assert_eq!(out["new_batches"], json!([]));
    assert_eq!(out["ready_unbatched_by_priority"]["10"], 1);
    assert_eq!(
        out["priority_held_unbatched"],
        json!(["sample:UNBATCHED"])
    );
}

#[test]
fn deduplicates_unowned_ready_keys_before_counting_and_proposing() {
    let mut input = fixture();
    let unbatched = input["items"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|item| item["key"] == "sample:UNBATCHED")
        .unwrap();
    unbatched["priority"] = json!(9);
    input["ready"]
        .as_array_mut()
        .unwrap()
        .push(json!("sample:UNBATCHED"));

    let out = priority::replay(input).unwrap();
    assert_eq!(out["ready_unbatched_p8_plus"], 1);
    assert_eq!(out["ready_unbatched_by_priority"], json!({"9":1,"10":0}));
    assert_eq!(out["new_batches"], json!([["sample:UNBATCHED"]]));
}

#[test]
fn counts_unscoped_hand_lanes_and_preserves_all_their_claims() {
    let mut input = fixture();
    let lane = json!({
        "run_id":"hand-lane", "role":"writer", "status":"running",
        "host":"fixture-idle", "lane_card":true,
        "item_key":"sample:ABSENT", "item_keys":["sample:UNBATCHED"]
    });
    input["runs"].as_array_mut().unwrap().push(lane.clone());

    let out = priority::replay(input.clone()).unwrap();
    assert_eq!(out["busy_writers_by_host"]["fixture-idle"], 1);
    assert_eq!(out["ledger"]["sample:UNBATCHED"]["owner"], "hand-lane");
    assert!(out["ledger"].get("sample:ABSENT").is_none());
    assert_eq!(out["ready_unbatched_p8_plus"], 0);
    assert_eq!(
        out["selected_batches"],
        json!(["B-FREE", "B-INDEPENDENT", "B23"])
    );

    let mut ordinary_writer = input.clone();
    ordinary_writer["runs"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap()["lane_card"] = Value::Null;
    assert_eq!(
        priority::replay(ordinary_writer).unwrap_err(),
        "unknown saved keeper key sample:ABSENT claimed by hand-lane"
    );

    let mut second_lane = lane;
    second_lane["run_id"] = json!("second-hand-lane");
    second_lane["item_keys"] = json!([]);
    input["runs"].as_array_mut().unwrap().push(second_lane);
    assert_eq!(
        priority::replay(input).unwrap_err(),
        "duplicate ownership for sample:ABSENT: hand-lane, second-hand-lane"
    );
}

#[test]
fn holds_conflicting_work_when_a_saved_writer_scope_is_invalid() {
    let mut input = fixture();
    input["runs"][0]["files"] = json!(["src/../invalid.rs"]);

    let out = priority::replay(input).unwrap();
    assert_eq!(out["busy_writers_by_host"]["fixture-a"], 2);
    assert_eq!(out["ledger"]["sample:ACTIVE-2"]["owner"], "run-a");
    assert_eq!(out["held_batches"]["B-INDEPENDENT"], "write_set_overlap");
    assert_eq!(out["selected_batches"], json!([]));
    assert_eq!(out["new_batches"], json!([]));
}

#[test]
fn refuses_saved_compile_admission_with_malformed_heads() {
    for head in ["a".repeat(39), "g".repeat(40)] {
        let mut input = fixture();
        input["compile_admission"] = json!([{
            "head":head, "command":"cargo test", "disposition":"admitted"
        }]);
        assert_eq!(
            priority::replay(input).unwrap_err(),
            "compile admission requires a full head and exact command"
        );
    }
}

#[test]
fn refuses_saved_compile_admission_with_a_blank_command() {
    let mut input = fixture();
    input["compile_admission"] = json!([{
        "head":"a".repeat(40), "command":" \t ", "disposition":"admitted"
    }]);
    assert_eq!(
        priority::replay(input).unwrap_err(),
        "compile admission requires a full head and exact command"
    );
}

#[test]
fn refuses_a_hostless_priority_snapshot() {
    let mut input = fixture();
    input["hosts"] = json!([]);
    input["runs"] = json!([]);

    assert_eq!(
        priority::replay(input).unwrap_err(),
        "saved priority pass requires a sample ID and valid hosts"
    );
}

#[test]
fn holds_disjoint_p8_proposals_in_pass_with_unblocked_p10_p9() {
    let out = priority::replay(fixture()).unwrap();
    assert_eq!(
        out["selected_batches"],
        json!(["B-FREE", "B-INDEPENDENT", "B23"])
    );
    assert_eq!(out["new_batches"], json!([]));
}

#[test]
fn allows_lower_priority_when_all_higher_work_is_blocked() {
    let mut input = fixture();
    input["items"].as_array_mut().unwrap().extend([
        json!({"key":"sample:NEW-HIGH", "priority":10, "state":"open",
            "files":["src/held/new.rs"]}),
        json!({"key":"sample:SAVED-LOW", "priority":8, "state":"open",
            "files":["src/saved-low.rs"]}),
    ]);
    input["ready"] = json!([
        "sample:BLOCKED",
        "sample:HELD",
        "sample:NEW-HIGH",
        "sample:UNBATCHED",
        "sample:SAVED-LOW"
    ]);
    input["batches"] = json!([
        {"id":"B-BLOCKED", "item_keys":["sample:BLOCKED"]},
        {"id":"B-HELD", "item_keys":["sample:HELD"]},
        {"id":"B-LOW", "item_keys":["sample:SAVED-LOW"]}
    ]);

    let out = priority::replay(input).unwrap();
    assert_eq!(out["held_batches"]["B-BLOCKED"], "dependency_pending");
    assert_eq!(out["held_batches"]["B-HELD"], "write_set_overlap");
    assert_eq!(out["ready_unbatched_by_priority"], json!({"9":0,"10":1}));
    assert_eq!(out["selected_batches"], json!(["B-LOW"]));
    assert_eq!(out["new_batches"], json!([["sample:UNBATCHED"]]));
    assert_eq!(out["priority_held_unbatched"], json!([]));
}
