//! Operator orders need verified authority and a continuous absence of a start.
use pg_worker_core::retired_orders::unstarted;
use serde_json::json;

#[test]
fn a_verified_operator_order_without_work_raises_once_after_48_hours() {
    let operator = "| Id | Project | Decision | By |\n| D-100 | demo | start | Operator + planner |\n| D-101 | demo | routine | planner |\n";
    let mut snapshot = json!({"items":[{"key":"demo:ONE", "state":"ready", "evidence":[
        {"kind":"decision", "verified":true, "ref":{"id":"D-100"}, "at":"1970-01-01T00:00:00Z"},
        {"kind":"decision", "verified":true, "ref":{"id":"D-101"}, "at":"1970-01-03T00:00:00Z"}
    ]}], "activity":[]});
    let two_days = 48 * 60 * 60;
    assert!(unstarted(&snapshot, operator, two_days - 1)
        .unwrap()
        .is_empty());
    let findings = unstarted(&snapshot, operator, two_days).unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].decision, "D-100");
    snapshot["activity"] = json!([{"key":"demo:ONE", "state":"running"}]);
    assert!(unstarted(&snapshot, operator, two_days).unwrap().is_empty());
}
