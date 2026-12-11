use super::*;

#[test]
fn lists_wait_reasons_and_alarms_after_the_hour_outside_a_train() {
    for (state, reason) in [
        (Status::InTrain(9), "in train #9"),
        (Status::Draft(3), "draft #3"),
        (Status::Red(3, "ci-gate".into()), "gate red #3 \"ci-gate\""),
        (
            Status::Conflict(3, vec!["src/test.rs".into()]),
            "conflict #3",
        ),
        (Status::NoPullRequest, "no pull request"),
        (Status::Pending(4), "gate or mergeability pending #4"),
        (Status::Ready(5), "ready #5"),
        (Status::ReviewUncounted, "acceptance no longer counted"),
    ] {
        let row = Waiting::new("fixture-head".into(), 100, 3760, state);
        assert!(row.line().contains(reason));
        assert!(row.line().contains("61 min"));
        assert_eq!(row.alarm(), !matches!(row.status, Status::InTrain(_)));
    }
    let row = Waiting::new("fixture-head".into(), 100, 3700, Status::NoPullRequest);
    assert!(!row.alarm());
}

#[test]
fn an_uncounted_acceptance_alarms_as_soon_as_it_is_seen() {
    let row = Waiting::new("fixture-head".into(), 100, 100, Status::ReviewUncounted);
    assert!(row.alarm());
    assert!(row
        .line()
        .starts_with("ALARM fixture-head 0 min acceptance no longer counted"));
}
