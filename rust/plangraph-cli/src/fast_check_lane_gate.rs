//! Run the whole-workspace push gate without selecting or executing test commands.

use super::{gate, owned, step, Result, Step};
use pg_worker_core::fast_check_stamp::{
    landing_gate::{self, candidate},
    BudgetOverrun, Check, HOST_BUSY_EXIT,
};
use pg_worker_core::lane_delete::{remote_sha, valid_sha};
use std::{path::Path, process::ExitStatus};

/// The exact formatting, lint and document headroom commands required of the landing head.
pub(super) fn steps() -> Vec<Step> {
    steps_for(landing_gate::COMMANDS)
}

/// Check the entire merged workspace before queue admission.
pub(super) fn candidate_steps() -> Vec<Step> {
    steps_for(candidate::COMMANDS)
}

/// Project the receipt command policy directly into the existing runner.
fn steps_for(commands: &[(&str, &[&str])]) -> Vec<Step> {
    commands
        .iter()
        .map(|(label, argv)| step(label, argv))
        .collect()
}

/// Run the lane gate on the exact commits introduced by the writer branch.
pub(super) fn run_history(root: &Path, args: &[String], base: &str, head: &str) -> Result<()> {
    let (base, commits) = landing_gate::branch_commits(root, base, head)?;
    for commit in commits {
        owned::run_at(root, args, &commit, None, Some(&base))?;
    }
    Ok(())
}

/// Verify against current main, using the frozen base to scope legacy train admission.
pub(super) fn require_candidate(root: &Path, args: &[String]) -> Result<()> {
    let head = match args {
        [head] => head,
        [head, flag, base] if flag == "--base" && valid_sha(head) && valid_sha(base) => {
            if !gate::selector_at(root, &format!("{base}^{{commit}}"))? {
                return Ok(());
            }
            head
        }
        _ => {
            return Err(
                "expected --require-merge-candidate HEAD [--base BASE] with full commit IDs".into(),
            )
        }
    };
    let main = remote_sha(root, "origin", "refs/heads/main")
        .map_err(|error| format!("cannot read current origin/main for queue admission: {error}"))?
        .ok_or("origin has no refs/heads/main for queue admission")?;
    candidate::require_green(root, head, &main)?;
    landing_gate::require_branch_green(root, &main, head)
}

/// Publish lane evidence for the base supplied to the checked process.
pub(super) fn settle_lane(
    root: &Path,
    head: &str,
    base: &str,
    tree: &str,
    checks: &[Check],
    budget: Option<BudgetOverrun>,
    status: ExitStatus,
) -> Result<()> {
    landing_gate::publish(root, head, base, tree, checks, budget)?;
    owned::check_status(head, status, || {
        format!("lane gate checks failed for {head} ({status})")
    })?;
    landing_gate::require_commit_green(root, head, base)
}

/// Publish the candidate results after verifying the checkout used its merged tree.
pub(super) fn settle_candidate(
    root: &Path,
    head: &str,
    candidate: candidate::Candidate,
    tree: &str,
    checks: &[Check],
    budget: Option<BudgetOverrun>,
    status: ExitStatus,
) -> Result<()> {
    if candidate.tree != tree {
        return Err("FC-REFUSED: checkout tree differs from the merge candidate".into());
    }
    candidate.publish(root, checks, budget)?;
    if status.code() != Some(HOST_BUSY_EXIT) {
        candidate.require_published_green(root)?;
    }
    owned::check_status(head, status, || {
        format!("merge-candidate gate checks failed for {head} ({status})")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lane planning contains only the three required gate commands.
    #[test]
    fn lane_gate_plan_starts_no_test_process() {
        let plan = steps();
        assert_eq!(plan.len(), 3);
        assert!(plan.iter().all(|step| !step.is_test()));
        assert_eq!(
            plan[0].args,
            [
                "cargo",
                "fmt",
                "--all",
                "--check",
                "--manifest-path",
                "rust/Cargo.toml"
            ]
        );
        assert!(plan[1]
            .args
            .windows(3)
            .any(|arg| arg == ["--workspace", "--all-targets", "--"]));
        assert!(plan[2].args.iter().any(|arg| arg == "--doc-headroom"));
    }
}
