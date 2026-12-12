use super::*;

#[test]
fn reports_a_head_and_writer_places_after_fifteen_minutes() {
    let row = json!({"writer": "abc", "before": "def", "state": "conflict", "at": 100});
    assert!(
        head_alarm(&row, 999).is_some(),
        "the merge conflict is an immediate finding"
    );
    let row = json!({"writer": "abc", "state": "pending", "at": 100});
    assert!(head_alarm(&row, 999).is_none());
    let alarm = head_alarm(&row, 1060).unwrap();
    assert!(alarm.summary.contains("16 min"));
    let row = json!({"since":100,"at":1060,"ready":true,"free":2});
    let alarm = idle_alarm(&row, 1060).unwrap();
    assert!(alarm.summary.contains("2 writer places"));
    assert!(
        idle_alarm(&row, 1500).is_none(),
        "the capacity sample is stale"
    );
}
