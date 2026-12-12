#![cfg(unix)]

#[path = "support/sync.rs"]
mod support;
use std::fs;
use support::{fixture, git, run};

/// An explicit repair fast-forwards only after both versions of tracked edits are readable on a branch.
#[test]
fn preserve_tracked_saves_staged_and_worktree_content_before_fast_forward() {
    let tmp = fixture();
    let repo = tmp.path().join("checkout");
    let head = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("file"), "staged").unwrap();
    git(&repo, &["add", "file"]);
    fs::write(repo.join("file"), "unstaged").unwrap();
    fs::write(repo.join("untracked"), "untracked").unwrap();

    let output = run(tmp.path(), &["--repo", "checkout", "--preserve-tracked"]);
    assert!(output.status.success(), "{output:?}");
    let recovery = git(
        &repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads/recovery/repo-sync/",
        ],
    );
    assert_eq!(recovery.lines().count(), 1);
    assert_eq!(git(&repo, &["rev-parse", &format!("{recovery}^1")]), head);
    assert_eq!(
        git(&repo, &["show", &format!("{recovery}^2:file")]),
        "staged"
    );
    assert_eq!(
        git(&repo, &["show", &format!("{recovery}:file")]),
        "unstaged"
    );
    assert_eq!(
        git(&repo, &["rev-parse", "HEAD"]),
        git(&repo, &["rev-parse", "origin/main"])
    );
    assert_eq!(git(&repo, &["status", "--short"]), "?? untracked");
    assert_eq!(
        fs::read_to_string(repo.join("untracked")).unwrap(),
        "untracked"
    );
}

/// A divergence keeps the checkout and its edits in place.
#[test]
fn preserve_tracked_refuses_a_diverged_checkout() {
    let tmp = fixture();
    let repo = tmp.path().join("checkout");
    git(&repo, &["commit", "--allow-empty", "-qm", "local"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("file"), "dirty").unwrap();

    let output = run(tmp.path(), &["--repo", "checkout", "--preserve-tracked"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("reason=diverged"));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(fs::read_to_string(repo.join("file")).unwrap(), "dirty");
}

/// A worktree edit after publishing the recovery ref prevents the fast-forward.
#[test]
fn preserve_tracked_refuses_an_edit_after_the_recovery_ref_is_published() {
    let tmp = fixture();
    let repo = tmp.path().join("checkout");
    let head = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("file"), "saved").unwrap();
    pg_worker_core::executable_test_support::write_executable(
        repo.join(".git/hooks/reference-transaction"),
        "#!/bin/sh\nif [ \"$1\" = prepared ] && grep -q ' refs/heads/recovery/repo-sync/'; then\n    printf 'concurrent' > file\nfi\n",
    );

    let output = run(tmp.path(), &["--repo", "checkout", "--preserve-tracked"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("concurrent worktree change"));
    let recovery = git(
        &repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads/recovery/repo-sync/",
        ],
    );
    assert_eq!(git(&repo, &["show", &format!("{recovery}:file")]), "saved");
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(fs::read_to_string(repo.join("file")).unwrap(), "concurrent");
}
