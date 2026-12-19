use super::*;
#[cfg(unix)]
use pg_worker_core::{git::git, worktree::fast_check_stamp};

#[test]
fn busy_error_exits_75_and_other_errors_exit_1() {
    assert_eq!(exit_code(&Err(format!("{POOL_BUSY}: no slot"))), 75);
    assert_eq!(exit_code(&Err("failed: x".into())), 1);
    assert_eq!(exit_code(&Ok(())), 0);
}
#[cfg(unix)]
#[test]
fn busy_child_publishes_no_receipt() {
    use std::os::unix::process::ExitStatusExt;
    let (repo, head) = tests::repo();
    let root = repo.path();
    let tree = git(root, &["rev-parse", &format!("{head}^{{tree}}")]).unwrap();
    let tree_line = format!("tree {tree}");
    let results = root.join("results");
    let stamp = fast_check_stamp(root, &head).unwrap();
    let reference = stamp::local_receipt_ref(&head);
    let settle = |rc| {
        std::fs::write(&results, "").unwrap();
        owned::settle(
            root,
            &head,
            Some(&tree),
            &results,
            std::process::ExitStatus::from_raw(rc << 8),
        )
    };
    assert!(settle(75).unwrap_err().starts_with(POOL_BUSY));
    assert!(!stamp.exists());
    assert!(git(root, &["rev-parse", "--verify", &reference]).is_err());
    assert!(settle(1).is_err());
    let receipt = std::fs::read_to_string(stamp).unwrap();
    assert!(receipt.contains("result red\ncheck fast-checks rc=1 "));
    assert!(receipt.lines().any(|line| line == tree_line));
    assert!(git(root, &["rev-parse", "--verify", &reference]).is_ok());
}

/// A loaded-host timeout keeps the red receipt and tells the caller to retry.
#[cfg(unix)]
#[test]
fn loaded_host_timeout_publishes_a_red_receipt_and_requests_retry() {
    use std::{os::unix::process::ExitStatusExt, process::ExitStatus};
    let (repo, head) = tests::repo();
    let root = repo.path();
    let tree = git(root, &["rev-parse", &format!("{head}^{{tree}}")]).unwrap();
    let results = root.join("results");
    let rows = "check affected-tests rc=1 wall=1.250\n";
    std::fs::write(&results, rows).unwrap();
    let error = owned::settle(
        root,
        &head,
        Some(&tree),
        &results,
        ExitStatus::from_raw(stamp::HOST_BUSY_EXIT << 8),
    )
    .unwrap_err();
    let receipt = std::fs::read_to_string(fast_check_stamp(root, &head).unwrap()).unwrap();
    assert!(
        receipt.contains(&format!("result red\n{rows}")),
        "{receipt}"
    );
    assert!(receipt.lines().any(|line| line == format!("tree {tree}")));
    assert_eq!(exit_code(&Err(error)), stamp::HOST_BUSY_EXIT);
}

/// Lane and candidate checks retain scoped red receipts on a retryable host timeout.
#[cfg(unix)]
#[test]
fn loaded_host_timeout_keeps_scoped_gate_receipts() {
    use std::{os::unix::process::ExitStatusExt, process::ExitStatus};
    let (repo, head) = tests::repo();
    let root = repo.path();
    let candidate = stamp::landing_gate::candidate::Candidate::merge(root, &head, &head).unwrap();
    let tree = candidate.tree.clone();
    let results = root.join("results");
    let rows = "check affected-tests rc=1 wall=1.250\n";
    for (candidate, lane) in [(None, Some(head.as_str())), (Some(candidate), None)] {
        std::fs::write(&results, rows).unwrap();
        let error = owned::settle_at(
            root,
            &head,
            &tree,
            &results,
            ExitStatus::from_raw(stamp::HOST_BUSY_EXIT << 8),
            candidate,
            lane,
        )
        .unwrap_err();
        assert_eq!(exit_code(&Err(error)), stamp::HOST_BUSY_EXIT);
        let stamp = fast_check_stamp(root, &head).unwrap();
        let kind = if lane.is_some() {
            "lane-gate"
        } else {
            "merge-candidate"
        };
        let text = std::fs::read_to_string(stamp.with_extension(kind)).unwrap();
        assert!(text.contains(&format!("result red\n{rows}")), "{text}");
    }
}
