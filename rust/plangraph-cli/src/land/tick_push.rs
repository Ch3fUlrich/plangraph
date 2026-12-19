//! Prepare the exact candidate for checked publication.
use super::{check_expected_head, git, push};
use std::path::Path;

/// Advertise the candidate to build hosts without starting CI.
pub(super) fn ensure_branch(repo: &Path, branch: &str, head: &str) -> Result<(), String> {
    let reference = format!("refs/heads/{branch}");
    check_expected_head(
        branch,
        head,
        &git::out(repo, &["rev-parse", "--verify", &reference])?,
    )?;
    let remote = git::out(
        repo,
        &[
            "ls-remote",
            "--heads",
            "origin",
            &format!("refs/heads/{branch}"),
        ],
    )?;
    match remote.split_whitespace().next() {
        None => {
            require_push_receipt(repo, head)?;
            push::run_at(repo, branch, Some(head))
        }
        Some(tip) if tip == head => Ok(()),
        Some(tip) => Err(format!(
            "tick: remote {branch} is at {tip}, expected {head}"
        )),
    }
}

/// Run the whole-workspace policy gate on the candidate before its first push.
fn require_push_receipt(repo: &Path, head: &str) -> Result<(), String> {
    if pg_worker_core::fast_check_stamp::landing_gate::require_green(repo, head).is_ok() {
        return Ok(());
    }
    let checkout = pg_worker_core::worktree::detached::Detached::add(repo, head, "train-gate")
        .map_err(|error| error.to_string())?;
    let mut gate =
        std::process::Command::new(std::env::current_exe().map_err(|error| error.to_string())?);
    gate.current_dir(checkout.path())
        .args(["fast-checks", "--lane", "--owned-worktree"]);
    let checked =
        pg_worker_core::host_command::capture(&mut gate, crate::land::join_check::JOINED_DEADLINE)
            .map_err(|error| error.to_string())
            .and_then(crate::land::join_check::check_output);
    let removed = checkout.remove().map_err(|error| error.to_string());
    checked.and(removed)?;
    pg_worker_core::fast_check_stamp::landing_gate::require_green(repo, head)
}
