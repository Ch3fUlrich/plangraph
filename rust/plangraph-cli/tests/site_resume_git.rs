//! `plangraph resume-digest --role`: the Git tree line and commit rows (parity with the
//! router resume-digest Git section).
#![cfg(unix)]
use chrono::{Duration, Utc};
use plangraph_cli::site::resume_git::tree_summary;
use std::process::Command;

#[test]
fn git_tree_branch_sync_dirty_and_commits() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "first"]);
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(&["commit", "-q", "--allow-empty", "-m", "second"]);
    std::fs::write(repo.join("dirty.txt"), "x").unwrap();
    let rows = tree_summary(repo, "origin/main", None);
    assert_eq!(
        rows[0],
        format!("  {}: main | ahead 1 behind 0 | dirty 1", repo.display())
    );
    assert!(rows[1].ends_with(" second") && rows[2].ends_with(" first"));
    let future = Utc::now() + Duration::hours(1);
    let none = tree_summary(repo, "origin/main", Some(future));
    assert!(none[1].starts_with("    no commits since "));
    let other = tree_summary(repo, "origin/nothing", None);
    assert!(other[0].contains("| no origin/nothing |"));
}
