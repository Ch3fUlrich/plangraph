use super::*;

#[test]
fn an_uncounted_young_head_has_one_exact_review_request() {
    let home = tempfile::tempdir().unwrap();
    let head = "a".repeat(40);
    let gate = AcceptGate::new(home.path().into(), "current-seat");
    let row = Waiting::new(head.clone(), 100, 160, Status::ReviewUncounted);
    assert!(!row.alarm());
    let path = enqueue(home.path(), "Owner/Repo", &gate, &row, 160).unwrap();
    assert_eq!(
        enqueue(home.path(), "owner/repo", &gate, &row, 170).unwrap(),
        path
    );
    let saved = read(&path).unwrap();
    assert_eq!(saved.head, head);
    assert_eq!(saved.requested_at, 160);
    assert_eq!(saved.status, QueueState::Queued);
    let changed = AcceptGate::new(home.path().into(), "revised-seat");
    assert_ne!(
        enqueue(home.path(), "owner/repo", &changed, &row, 170).unwrap(),
        path
    );
}

#[test]
fn a_queued_review_dispatches_only_once_and_stays_queued_on_a_stale_base() {
    let home = tempfile::tempdir().unwrap();
    let head = "a".repeat(40);
    let gate = AcceptGate::new(home.path().into(), "current-seat");
    let row = Waiting::new(head.clone(), 100, 160, Status::ReviewUncounted);
    let path = enqueue(home.path(), "owner/repo", &gate, &row, 160).unwrap();
    assert!(dispatch(
        &path,
        |_| Ok(()),
        |_| Err("refused: base_stale: behind=1".into())
    )
    .is_err());
    assert_eq!(read(&path).unwrap().status, QueueState::Queued);
    let result = dispatch(
        &path,
        |request| Ok(request.head.clone()),
        |reviewed_head| {
            assert_eq!(reviewed_head, head);
            Ok(3)
        },
    )
    .unwrap();
    assert_eq!(result, QueueState::Submitted { exit: 3 });
    assert_eq!(
        dispatch(&path, |_| Ok(()), |_| panic!("duplicate submission")).unwrap(),
        result
    );
}

#[test]
fn a_lost_submission_result_does_not_resubmit_blindly() {
    let home = tempfile::tempdir().unwrap();
    let gate = AcceptGate::new(home.path().into(), "current-seat");
    let row = Waiting::new("a".repeat(40), 100, 160, Status::ReviewUncounted);
    let path = enqueue(home.path(), "owner/repo", &gate, &row, 160).unwrap();
    assert!(dispatch(&path, |_| Ok(()), |_| Err("response lost".into())).is_err());
    assert_eq!(read(&path).unwrap().status, QueueState::Submitting);
    assert!(dispatch(&path, |_| Ok(()), |_| panic!("unknown submission retried")).is_err());
}
