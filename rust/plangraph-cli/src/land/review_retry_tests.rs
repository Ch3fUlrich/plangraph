use super::*;

/// A retry requests a fresh, bounded review with a receipt in the gate's answer directory.
#[test]
fn queued_review_requests_counted_landing_evidence() {
    let head = "a".repeat(40);
    let home = Path::new("/fixture");
    let accepts = home.join("answers");
    let request = review_args(home, home.join("work"), &head, "b".repeat(40), &accepts);
    assert!(!request.advisory());
    assert!(!request.no_fetch);
    assert!(request.wait_s > 0);
    assert_eq!(
        request.approval,
        Some(accepts.join(format!("approval-{head}.txt")))
    );
}

/// A missing head stays unclassified during a partial sample, while a known head can retry.
#[test]
fn review_retry_distinguishes_incomplete_inventory_from_a_settled_head() {
    let blind = Some("ancestry unresolved");
    let missing = still_needs_review(&[], "requested-head", blind).unwrap_err();
    assert!(missing.contains("observation incomplete"), "{missing}");
    let settled = still_needs_review(&[], "requested-head", None).unwrap_err();
    assert!(settled.contains("no longer needs"), "{settled}");
    let rows = [Waiting::new(
        "requested-head".into(),
        100,
        160,
        Status::ReviewUncounted,
    )];
    assert!(still_needs_review(&rows, "requested-head", blind).is_ok());
}

#[test]
fn an_uncounted_young_head_has_one_exact_review_request() {
    let home = tempfile::tempdir().unwrap();
    let head = "a".repeat(40);
    let gate = AcceptGate::new(home.path().into(), "current-seat");
    let row = Waiting::new(head.clone(), 100, 160, Status::ReviewUncounted);
    assert!(row.alarm());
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
        |_, reserve| {
            reserve()?;
            Err("refused: base_stale: behind=1".into())
        }
    )
    .is_err());
    assert_eq!(read(&path).unwrap().status, QueueState::Queued);
    let error = dispatch(
        &path,
        |_| Ok(()),
        |_, reserve| {
            reserve()?;
            Err("split review supervisor: review prelaunch: supervisor unavailable".into())
        },
    )
    .unwrap_err();
    assert!(error.contains("supervisor unavailable"));
    assert_eq!(read(&path).unwrap().status, QueueState::Queued);
    let result = dispatch(
        &path,
        |request| Ok(request.head.clone()),
        |reviewed_head, reserve| {
            reserve()?;
            assert_eq!(reviewed_head, head);
            Ok(3)
        },
    )
    .unwrap();
    assert_eq!(result, QueueState::Submitted { exit: 3 });
    assert_eq!(
        dispatch(&path, |_| Ok(()), |_, _| panic!("duplicate submission")).unwrap(),
        result
    );
}

#[test]
fn a_lost_submission_result_does_not_resubmit_blindly() {
    let home = tempfile::tempdir().unwrap();
    let gate = AcceptGate::new(home.path().into(), "current-seat");
    let row = Waiting::new("a".repeat(40), 100, 160, Status::ReviewUncounted);
    let path = enqueue(home.path(), "owner/repo", &gate, &row, 160).unwrap();
    assert!(dispatch(
        &path,
        |_| Ok(()),
        |_, reserve| {
            reserve()?;
            Err("response lost".into())
        }
    )
    .is_err());
    assert_eq!(read(&path).unwrap().status, QueueState::Submitting);
    assert!(dispatch(
        &path,
        |_| Ok(()),
        |_, _| panic!("unknown submission retried")
    )
    .is_err());
}

/// A known pre-launch failure keeps the request queued for a later dispatch.
#[test]
fn review_followup_prelaunch_failure_keeps_review_queued() {
    let home = tempfile::tempdir().unwrap();
    let gate = AcceptGate::new(home.path().into(), "current-seat");
    let row = Waiting::new("a".repeat(40), 100, 160, Status::ReviewUncounted);
    let path = enqueue(home.path(), "owner/repo", &gate, &row, 160).unwrap();
    let error = dispatch(&path, |_| Ok(()), |_, _| Err("route unavailable".into())).unwrap_err();
    assert_eq!(error, "route unavailable");
    assert_eq!(read(&path).unwrap().status, QueueState::Queued);
    assert_eq!(
        dispatch(
            &path,
            |_| Ok(()),
            |_, reserve| {
                reserve()?;
                Ok(3)
            }
        )
        .unwrap(),
        QueueState::Submitted { exit: 3 },
    );
}
