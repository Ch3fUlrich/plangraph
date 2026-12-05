use super::{fake, run, Fake};
use crate::native_writer::nav::CONTEXT_REFUSED;
use serde_json::json;

#[test]
fn prepares_commit_keyed_context_before_turn() {
    // The index of the admitted base is in the saved record before the first turn; the
    // relaunch after a killed turn refreshes the base and rebuilds the index for it first.
    let mut driver = Fake {
        failures: 1,
        index: true,
        ..fake()
    };
    let record = run(&mut driver, json!({"run_id":"run-fixture"}), "brief");
    assert_eq!(record["exit_code"], 0);
    assert_eq!(driver.contexts, ["base", "fresh-base"]);
    assert_eq!(
        driver.turn_indexes,
        [
            json!({"index_identity":"idx-base", "index_commit":"base"}),
            json!({"index_identity":"idx-fresh-base", "index_commit":"fresh-base"}),
        ]
    );
    assert_eq!(record["nav_index"]["index_commit"], record["base_sha"]);

    // A failed build refuses before any writer turn and names the reason in the record.
    let mut driver = Fake {
        index: true,
        context_error: true,
        ..fake()
    };
    let record = run(&mut driver, json!({}), "brief");
    assert!(driver.calls.is_empty());
    assert_eq!(record["exit_code"], 5);
    assert_eq!(record["status"], "failed");
    assert_eq!(
        record["reason"],
        format!("{CONTEXT_REFUSED}: unresolved reference demo.rs::gone")
    );
    assert_eq!(record["nav_index"]["index_commit"], "base");

    // A failed build for the refreshed base of a relaunch refuses before the second turn (exit 9).
    let mut driver = Fake {
        failures: 1,
        index: true,
        context_fail_from: Some(2),
        ..fake()
    };
    let record = run(&mut driver, json!({}), "brief");
    assert_eq!(driver.calls.len(), 1);
    assert_eq!(driver.contexts, ["base", "fresh-base"]);
    assert_eq!(record["exit_code"], 9);
    assert_eq!(record["result"], "BLOCKED");
    assert_eq!(
        record["reason"],
        format!("{CONTEXT_REFUSED}: unresolved reference demo.rs::gone")
    );
    assert_eq!(record["nav_index"]["index_commit"], "fresh-base");
    assert!(record["nav_index"]["refused"].is_string());

    // A host without an index builder still runs the turn and says why it has no index.
    let mut driver = fake();
    let record = run(&mut driver, json!({}), "brief");
    assert_eq!(record["exit_code"], 0);
    assert!(record["nav_index"]["unavailable"].is_string());
}
