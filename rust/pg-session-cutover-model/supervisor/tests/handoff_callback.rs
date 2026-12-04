use pg_session_supervisor::{replay, ReplayError, Trace};
use serde_json::{json, Value};

const CALLBACK: &str = include_str!("fixtures/handoff-callback-v1.json");

#[test]
fn only_the_current_waiter_can_deliver_a_callback_after_handoff() {
    let trace: Trace = serde_json::from_str(CALLBACK).unwrap();
    assert_eq!(replay(&trace), Ok(()));
}

#[test]
fn verifier_refuses_mismatched_callback_evidence() {
    let fixture: Value = serde_json::from_str(CALLBACK).unwrap();
    let last = fixture["steps"].as_array().unwrap().len() - 1;
    for (field, wrong) in [
        ("receipt_present", json!(false)),
        ("receipt_owner", json!(1)),
        ("receipt_attempt", json!(1)),
        ("receipt_job", json!("unrelated")),
        ("receipt_state", json!("queued")),
    ] {
        let mut altered = fixture.clone();
        altered["steps"][last]["expect"][field] = wrong;
        let trace: Trace = serde_json::from_value(altered).unwrap();
        assert!(
            matches!(replay(&trace), Err(ReplayError::Step { index, field: observed, .. })
                if index == last && observed == field),
            "verifier did not reject the changed {field}"
        );
    }
}
