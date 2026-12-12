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
        assert_eq!(
            row.alarm(),
            !matches!(row.status, Status::InTrain(_) | Status::Ready(_))
        );
    }
    let row = Waiting::new("fixture-head".into(), 100, 3700, Status::NoPullRequest);
    assert!(!row.alarm());
}

/// A merge question uses the later of CI and review and requires a full hour of overlap.
#[test]
fn a_ready_pull_waits_an_hour_after_both_ci_and_review() {
    for (accepted, green) in [(0, 600), (600, 0)] {
        let mut row = Waiting::new("fixture-head".into(), accepted, 4200, Status::Ready(5));
        row.green_at = Some(green);
        assert!(!row.alarm());
        let mut row = Waiting::new("fixture-head".into(), accepted, 4260, Status::Ready(5));
        row.green_at = Some(green);
        assert!(row.alarm());
        assert_eq!(
            row.line(),
            "READY 5 fixture-head since 1970-01-01T00:10:00Z: merge?"
        );
    }
}

#[test]
fn an_uncounted_acceptance_alarms_as_soon_as_it_is_seen() {
    let row = Waiting::new("fixture-head".into(), 100, 100, Status::ReviewUncounted);
    assert!(row.alarm());
    assert!(row
        .line()
        .starts_with("ALARM fixture-head 0 min acceptance no longer counted"));
}
