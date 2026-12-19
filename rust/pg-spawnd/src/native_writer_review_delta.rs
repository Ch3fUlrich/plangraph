//! Select a native review range from the evidence saved with the earlier verdict.
use super::{lossless_path, Host, ReviewBase};
use crate::native_writer::RebaseReview;
use pg_worker_core::lane_delete::valid_sha;
use serde_json::Value;

/// An ACCEPT without a cap cannot remove earlier work from a later review.
#[cfg(all(test, unix))]
#[test]
fn alpha_regression_legacy_acceptance_does_not_shorten_review_scope() {
    let temp = tempfile::tempdir().unwrap();
    let (host, _, cwd) = crate::native_writer_host::sandbox_tests::fixture_host(&temp);
    let revision = || host.git(&["rev-parse", "HEAD"]).unwrap().trim().to_owned();
    let base = revision();
    let commit = || {
        assert!(pg_worker_core::git_test_support::command(&cwd)
            .args(["commit", "--allow-empty", "-qm", "fixture"])
            .status()
            .unwrap()
            .success())
    };
    commit();
    let previous = revision();
    commit();
    let basis = ReviewBase {
        head: revision(),
        base: base.clone(),
        main: base.clone(),
        observed_main: base.clone(),
        upstream_floor: base.clone(),
        diff_base: base.clone(),
        rebase_review: None,
        mode: "fixture",
        conflict_files: vec![],
        already_on_main: false,
    };
    let mut history = serde_json::json!({"review":{"head":previous,"verdict":"REQUEST_CHANGES"}});
    assert_eq!(host.bound_review_delta(&basis, &history).0, previous);
    history["reviews"] = serde_json::json!([{"head":base,"verdict":"ACCEPT"}]);
    assert_eq!(host.bound_review_delta(&basis, &history).0, base);
}

impl Host {
    /// Use a prior reviewed head or its proven rebase equivalent when it bounds the next review.
    pub(super) fn bound_review_delta(
        &self,
        basis: &ReviewBase,
        history: &Value,
    ) -> (String, Option<RebaseReview>) {
        let full = || (basis.base.clone(), None);
        let previous = &history["review"];
        let Some(previous_head) = previous["head"].as_str().filter(|sha| {
            *sha != basis.head
                && valid_sha(sha)
                && matches!(
                    previous["verdict"].as_str(),
                    Some("REQUEST_CHANGES" | "ACCEPT")
                )
        }) else {
            return full();
        };
        match self.review_ancestry(previous_head, &basis.head) {
            Some(0)
                if previous["verdict"] == "REQUEST_CHANGES"
                    || history["check_fix_from"] == previous_head =>
            {
                if self.review_ancestry(&basis.base, previous_head) == Some(0)
                    && self.review_caps_allow_delta(basis, history, previous_head, false)
                {
                    return (previous_head.to_owned(), None);
                }
                full()
            }
            Some(0) => full(),
            result => {
                let outcome = if result == Some(1) {
                    self.rebased_review_delta(basis, history, previous_head)
                } else {
                    Err("Git could not verify the previous review head")
                };
                match outcome {
                    Ok((delta, rebase)) => (delta, Some(rebase)),
                    Err(reason) => (
                        basis.base.clone(),
                        Some(RebaseReview::Full {
                            previous_head: previous_head.to_owned(),
                            reason,
                        }),
                    ),
                }
            }
        }
    }

    /// Report Git's literal ancestry result, including the difference between false and unknown.
    fn review_ancestry(&self, ancestor: &str, descendant: &str) -> Option<i32> {
        self.git_output(&[
            "--no-replace-objects",
            "merge-base",
            "--is-ancestor",
            ancestor,
            descendant,
        ])
        .ok()
        .and_then(|output| output.status.code())
    }

    /// Keep work behind older acceptance caps in scope until the destination contains it.
    fn review_caps_allow_delta(
        &self,
        basis: &ReviewBase,
        history: &Value,
        previous_head: &str,
        rebase: bool,
    ) -> bool {
        history["reviews"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|row| {
                let receipt = &row["head_acceptance"];
                if row["verdict"] != "ACCEPT" {
                    return true;
                }
                receipt["head"].as_str().is_some_and(|cap| {
                    row["head"] == cap
                        && valid_sha(cap)
                        && ((rebase && cap == previous_head)
                            || self.review_ancestry(cap, previous_head) == Some(1)
                            || self.review_ancestry(cap, &basis.base) == Some(0))
                })
            })
    }

    /// Verify the old and new ranges, then capture the base changes the new review needs to inspect.
    fn rebased_review_delta(
        &self,
        basis: &ReviewBase,
        history: &Value,
        previous_head: &str,
    ) -> Result<(String, RebaseReview), &'static str> {
        let previous = &history["review"];
        let old_basis = history["reviews"]
            .as_array()
            .into_iter()
            .flatten()
            .rev()
            .find(|row| {
                row["head"] == previous_head
                    && row["run_id"] == previous["run_id"]
                    && row["verdict"] == previous["verdict"]
            })
            .map(|row| &row["review_base"])
            .filter(|old| old["head"] == previous_head)
            .ok_or("the previous review has no recorded base")?;
        let old_base = old_basis["base"]
            .as_str()
            .filter(|sha| valid_sha(sha))
            .ok_or("the previous review has an invalid base")?;
        if old_base == basis.base
            || self.review_ancestry(old_base, &basis.base) != Some(0)
            || self.review_ancestry(old_base, previous_head) != Some(0)
        {
            return Err("the recorded bases do not describe a forward rebase");
        }
        if !self.review_caps_allow_delta(basis, history, previous_head, true) {
            return Err("the mapped range may omit a previously accepted head");
        }
        let mapped_head = self
            .mapped_review_head(old_base, previous_head, &basis.base, &basis.head)
            .map_err(|_| "Git could not compare the reviewed patches")?
            .ok_or("the reviewed patch series changed on the new base")?;
        let changed = self
            .git_output(&[
                "--no-replace-objects",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--name-only",
                "-z",
                old_base,
                &basis.base,
                "--",
            ])
            .ok()
            .filter(|output| output.status.success())
            .ok_or("Git could not list files changed by the base move")?;
        let base_changed_files = changed
            .stdout
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .map(lossless_path)
            .collect();
        // Review transport refuses empty diffs. Keep lane context in the payload for a pure
        // rebase while the prompt still directs the reviewer to the mapped head and base changes.
        let status = self
            .git_output(&[
                "--no-replace-objects",
                "diff",
                "--quiet",
                "--no-ext-diff",
                "--no-textconv",
                &mapped_head,
                &basis.head,
                "--",
            ])
            .ok()
            .and_then(|output| output.status.code());
        let delta = match status {
            Some(0) => basis.base.clone(),
            Some(1) => mapped_head.clone(),
            _ => return Err("Git could not compare the mapped head with the review head"),
        };
        Ok((
            delta,
            RebaseReview::Delta {
                previous_head: previous_head.to_owned(),
                mapped_head,
                previous_base: old_base.to_owned(),
                base_changed_files,
            },
        ))
    }
}
