use super::*;

#[test]
fn muse_no_fallthrough_refuses_a_saturated_primary_before_launching_either_seat() {
    let state = tempfile::tempdir().unwrap();
    let limits = json!({"legs":{(SUBQ):1}});
    let subq = seat(SUBQ, "subq");
    let _held = crate::seat_admission::reserve_now(state.path(), &subq, &limits)
        .ok()
        .flatten()
        .expect("reserve the only SubQ slot");
    let args = json!({"no_fallthrough":true});
    let plan = json!({
        "review_seats":[leg(),subq],
        "legs":[leg(),subq,seat(DEEPSEEK,"deepseek")],
        "seat_admission":limits
    });
    let refusal =
        route::dispatch_seats_with(state.path(), args.as_object().unwrap(), &plan, |_, _| {
            panic!("a pinned pair with an unavailable slot must not launch")
        })
        .expect_err("saturated SubQ slot must refuse the pair");
    assert!(crate::seat_admission::is_queue_refusal(&refusal));
    assert!(refusal.into_error_data().message.contains(SUBQ));
}
