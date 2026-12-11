//! Preserve the rollout journal across the transition from a train head to its landed SHA.
use super::{Fault, Sequence, Step};
use crate::land::git;
use std::path::Path;

#[derive(Clone, Copy)]
pub(super) struct Landing<'a> {
    repo: &'a Path,
    base: &'a str,
    revision: &'a str,
}

/// Accept only the full lowercase object IDs used in rollout authorization and journals.
pub(super) fn valid_revision(revision: &str) -> bool {
    pg_worker_core::lane_delete::valid_sha(revision)
        && revision.bytes().all(|b| !b.is_ascii_uppercase())
}

impl<'a> Sequence<'a> {
    /// Pin the settled revision for operations after the pre-merge steps.
    pub fn with_landed_revision(mut self, repo: &'a Path, base: &'a str, landed: &'a str) -> Self {
        self.landing = Some(Landing {
            repo,
            base,
            revision: landed,
        });
        self
    }

    /// Use the landed revision for post-merge authority and host actions.
    pub(super) fn step_revision(&self, step: Step) -> &'a str {
        self.landed_for(step).unwrap_or(self.revision)
    }

    /// Distinguish a journal that bound an explicit landing, including fast-forwards.
    pub(super) fn landed_for(&self, step: Step) -> Option<&'a str> {
        self.landing
            .filter(|_| step >= Step::VerifyMerge)
            .map(|landing| landing.revision)
    }

    /// Prove the settled object belongs to the train before authorizing a post-merge action.
    pub(super) fn check_landing(&self, step: Step) -> Result<(), Fault> {
        let Some(landing) = self.landing.filter(|_| step >= Step::VerifyMerge) else {
            return Ok(());
        };
        let refuse = |reason: &str| Fault::Refused(reason.into());
        if !valid_revision(landing.base) || !valid_revision(landing.revision) {
            return Err(refuse(
                "rollout needs full lowercase base and landed revisions",
            ));
        }
        let git = |args: &[&str]| git::out(landing.repo, args).map_err(Fault::Refused);
        if landing.revision == self.revision {
            git(&[
                "merge-base",
                "--is-ancestor",
                landing.base,
                landing.revision,
            ])?;
        } else {
            let parents = git(&["show", "-s", "--format=%P", landing.revision])?;
            if !parents.split_whitespace().eq([landing.base, self.revision]) {
                return Err(refuse(
                    "landed merge parents differ from the approved train and base",
                ));
            }
        }
        if step == Step::VerifyMerge
            && git(&["rev-parse", "--verify", "refs/remotes/origin/main"])? != landing.revision
        {
            return Err(refuse(
                "origin/main differs from the settled rollout revision",
            ));
        }
        Ok(())
    }
}
