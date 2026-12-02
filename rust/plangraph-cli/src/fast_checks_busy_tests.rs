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
    let results = root.join("results");
    let stamp = fast_check_stamp(root, &head).unwrap();
    let reference = stamp::local_receipt_ref(&head);
    let settle = |rc| {
        std::fs::write(&results, "").unwrap();
        owned::settle(
            root,
            &head,
            &results,
            std::process::ExitStatus::from_raw(rc << 8),
        )
    };
    assert!(settle(75).unwrap_err().starts_with(POOL_BUSY));
    assert!(!stamp.exists());
    assert!(git(root, &["rev-parse", "--verify", &reference]).is_err());
    assert!(settle(1).is_err());
    assert!(std::fs::read_to_string(stamp)
        .unwrap()
        .contains("result red\ncheck fast-checks rc=1 "));
    assert!(git(root, &["rev-parse", "--verify", &reference]).is_ok());
}
