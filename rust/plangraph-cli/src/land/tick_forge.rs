//! Forge operations for landing trains, with exact-head checks before each mutation.
use super::tick_recovery::{self, Recovery};
use super::train::{Manifest, PartIn};
use super::{cli, git, push};
#[path = "tick_push.rs"]
mod tick_push;
use crate::ci_watch::github::{command, same_head_repository, Gh, Github};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tick_push::ensure_branch;
#[path = "tick_forge_api.rs"]
mod tick_forge_api;

pub(super) struct Forge {
    pub gh: Gh,
    pub check_home: PathBuf,
}

/// An open pull request owned by this repository.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Pull {
    pub number: u64,
    pub branch: String,
    pub head: String,
}

pub(super) trait LandingForge {
    /// Read all same-repository trains currently open against main.
    fn open_trains(&mut self) -> Result<Vec<Pull>, String>;
    /// Supplement READY intake with open parts whose writer checks are accepted.
    fn writer_checked_parts(
        &mut self,
        _batches: &std::collections::BTreeMap<String, super::own_replay::NativeBatch>,
    ) -> Result<Vec<super::tick::Accepted>, String> {
        Ok(Vec::new())
    }
    /// Verify a READY part still names the open pull request's current head.
    fn require_part(&mut self, pr: u64, head: &str) -> Result<(), String>;
    /// Require main to still name the selected base before publishing.
    fn require_main(&mut self, base: &str) -> Result<(), String>;
    /// Refuse a red joined candidate before creating its PR.
    fn require_joined(&mut self, _repo: &Path, _manifest: &Manifest) -> Result<(), String> {
        Ok(())
    }
    /// Recognize a red run with sufficient evidence to safely remove its failing stacks.
    fn red_recovery(
        &mut self,
        _repo: &Path,
        _pull: &Pull,
        _manifest: &Manifest,
        _protected: &[String],
    ) -> Result<Option<(Recovery, Vec<PartIn>)>, String> {
        Ok(None)
    }
    /// Observe the exact train's latest green run.
    fn train_green(&mut self, _pull: &Pull) -> Result<bool, String> {
        Ok(false)
    }
    /// Read the delta acceptance for this tested head.
    fn delta_accepted(&mut self, _head: &str) -> Result<bool, String> {
        Ok(false)
    }
    /// Check whether the journal still refers to the latest red attempt.
    fn recovery_current(&mut self, _pull: &Pull, _recovery: &Recovery) -> Result<bool, String> {
        Ok(false)
    }
    /// Check for a prior retirement with the exact recovery notice.
    fn recovery_retired(&mut self, _pull: &Pull, _recovery: &Recovery) -> Result<bool, String> {
        Ok(false)
    }
    /// Run the failed targets on the replacement before opening the full CI pull request.
    fn require_failed_targets(
        &mut self,
        _repo: &Path,
        _manifest: &Manifest,
        _tests: &std::collections::BTreeSet<String>,
    ) -> Result<(), String> {
        Err("tick: failed target replay unavailable".into())
    }
    /// Close an attributed red train and announce the exact dropped batches and items.
    fn retire_red(
        &mut self,
        _source: &Pull,
        _replacement: Option<&Pull>,
        _recovery: &Recovery,
    ) -> Result<(), String> {
        Err("tick: red retirement unavailable".into())
    }
    /// Recover or open a pull request for the exact built head.
    fn publish(&mut self, repo: &Path, branch: &str, head: &str) -> Result<Pull, String>;
    /// Close a source PR with a pointer to the replacement head.
    fn supersede(&mut self, source: &Pull, replacement: &Pull) -> Result<(), String>;
}

impl LandingForge for Forge {
    /// Bind open same-repository pull requests to check-only writer-run records.
    fn writer_checked_parts(
        &mut self,
        batches: &std::collections::BTreeMap<String, super::own_replay::NativeBatch>,
    ) -> Result<Vec<super::tick::Accepted>, String> {
        super::tick_recovery::writer_checked_parts(&mut self.gh, batches)
    }
    /// Resolve failure ownership from the latest exact Tests attempt.
    fn red_recovery(
        &mut self,
        repo: &Path,
        pull: &Pull,
        manifest: &Manifest,
        protected: &[String],
    ) -> Result<Option<(Recovery, Vec<PartIn>)>, String> {
        let slug = self.gh.repo.clone();
        let Some(row) = tick_recovery::latest(&mut self.gh, &slug, pull)? else {
            return Ok(None);
        };
        tick_recovery::recover(
            &mut self.gh,
            repo,
            &self.check_home,
            &slug,
            manifest,
            &row,
            protected,
        )
    }

    /// Count a completed current-head Tests success for scheduling.
    fn train_green(&mut self, pull: &Pull) -> Result<bool, String> {
        let slug = self.gh.repo.clone();
        Ok(tick_recovery::latest(&mut self.gh, &slug, pull)?
            .is_some_and(|row| row["status"] == "completed" && row["conclusion"] == "success"))
    }

    /// Treat the exact delta receipt as the end of a review wait.
    fn delta_accepted(&mut self, head: &str) -> Result<bool, String> {
        Ok(super::delta::accepted_at(&self.check_home, head)?.is_some())
    }

    /// Refuse to act on a red observation superseded by a rerun or a new head.
    fn recovery_current(&mut self, pull: &Pull, recovery: &Recovery) -> Result<bool, String> {
        let row = self.read(pull.number)?;
        if self.parse(&row)? != *pull || row["base"]["ref"] != "main" || row["merged"] == true {
            return Ok(false);
        }
        if row["state"] == "closed" {
            return Ok(tick_recovery::retired(&row, pull, recovery));
        }
        let slug = self.gh.repo.clone();
        Ok(
            tick_recovery::latest(&mut self.gh, &slug, pull)?.is_some_and(|run| {
                run["id"] == recovery.run
                    && run["run_attempt"] == recovery.attempt
                    && run["status"] == "completed"
                    && run["conclusion"] == "failure"
            }),
        )
    }

    /// Reconcile a closure after its journal was interrupted.
    fn recovery_retired(&mut self, pull: &Pull, recovery: &Recovery) -> Result<bool, String> {
        let row = self.read(pull.number)?;
        Ok(self.parse(&row)? == *pull
            && row["base"]["ref"] == "main"
            && tick_recovery::retired(&row, pull, recovery))
    }

    /// Dispatch only the original failed targets before opening the replacement PR.
    fn require_failed_targets(
        &mut self,
        repo: &Path,
        manifest: &Manifest,
        tests: &std::collections::BTreeSet<String>,
    ) -> Result<(), String> {
        let branch = format!("land/train-{}", manifest.build);
        if self
            .open_trains()?
            .iter()
            .any(|pull| pull.branch == branch && pull.head == manifest.train_sha)
        {
            return Ok(());
        }
        let checkout = git::Checkout::new(repo, &manifest.train_sha)?;
        super::join_regressions::run_recorded(
            checkout.path(),
            tests.clone(),
            &|| crate::base_fresh::python_command(None),
            super::join_check::JOINED_DEADLINE,
        )
    }

    /// Publish the drop notice and close the original pull request in one forge update.
    fn retire_red(
        &mut self,
        source: &Pull,
        replacement: Option<&Pull>,
        recovery: &Recovery,
    ) -> Result<(), String> {
        let notice = tick_recovery::report(source, replacement, recovery);
        if let Some(replacement) = replacement {
            self.require_open(replacement)?;
        }
        self.close_source(source, &notice)
    }

    fn require_joined(&mut self, repo: &Path, manifest: &Manifest) -> Result<(), String> {
        let branch = format!("land/train-{}", manifest.build);
        if self
            .open_trains()?
            .iter()
            .any(|pull| pull.branch == branch && pull.head == manifest.train_sha)
        {
            return Ok(());
        }
        ensure_branch(repo, &branch, &manifest.train_sha)?;
        super::join_check::train_candidate(&self.check_home, repo, &self.gh.repo, manifest)
    }
    fn open_trains(&mut self) -> Result<Vec<Pull>, String> {
        let rows = self
            .gh
            .pages("pulls?state=open&base=main&per_page=100", None)?;
        self.matching_trains(rows)
    }

    /// Verify a READY part still names the open pull request's current head.
    fn require_part(&mut self, pr: u64, head: &str) -> Result<(), String> {
        let row = self.read(pr)?;
        if row["state"] != "open" || row["head"]["sha"] != head {
            return Err(format!(
                "tick: READY part #{pr} has moved or closed ({head})"
            ));
        }
        Ok(())
    }

    fn require_main(&mut self, base: &str) -> Result<(), String> {
        let live = self.gh.value("branches/main")?;
        let tip = live["commit"]["sha"]
            .as_str()
            .ok_or("tick: main tip unavailable")?;
        super::cli::require_base_is_tip(tip, base)
    }

    /// Recover or open a pull request for the exact built head.
    fn publish(&mut self, repo: &Path, branch: &str, head: &str) -> Result<Pull, String> {
        if let Some(pull) = self.open_trains()?.into_iter().find(|p| p.branch == branch) {
            if pull.head != head {
                return Err(format!(
                    "tick: replacement #{} has moved from {head}",
                    pull.number
                ));
            }
            return Ok(pull);
        }
        super::prior_ci::require(repo, branch, head)?;
        ensure_branch(repo, branch, head)?;
        self.request(
            "--method",
            &[
                "POST",
                "pulls",
                "-f",
                "base=main",
                "-f",
                &format!("head={branch}"),
                "-f",
                &format!("title=Landing train {branch}"),
                "-f",
                &format!("body=Verified train head: {head}"),
            ],
        )?;
        self.open_trains()?
            .into_iter()
            .find(|p| p.branch == branch && p.head == head)
            .ok_or_else(|| format!("tick: cannot confirm replacement PR for {branch} at {head}"))
    }

    /// Close a still-open source at its frozen head and leave the replacement pointer on its PR.
    fn supersede(&mut self, source: &Pull, replacement: &Pull) -> Result<(), String> {
        let pointer = format!(
            "Superseded by #{} at `{}`.",
            replacement.number, replacement.head
        );
        self.require_open(replacement)?;
        self.close_source(source, &pointer)
    }
}

impl Forge {
    /// Confirm the source identity and leave its retirement record in the same mutation.
    fn close_source(&mut self, source: &Pull, pointer: &str) -> Result<(), String> {
        let row = self.read(source.number)?;
        let body = row["body"].as_str().unwrap_or_default();
        if self.parse(&row)? != *source || row["base"]["ref"] != "main" {
            return Err(format!("tick: source train #{} moved", source.number));
        }
        if row["state"] == "closed"
            && row["merged"] == false
            && body.lines().any(|line| line == pointer)
        {
            return Ok(());
        }
        if row["state"] != "open" {
            return Err(format!(
                "tick: source train #{} closed outside this tick",
                source.number
            ));
        }
        self.request(
            "--method",
            &[
                "PATCH",
                &format!("pulls/{}", source.number),
                "-f",
                "state=closed",
                "-f",
                &format!("body={body}\n\n{pointer}"),
            ],
        )
    }
}

/// Compare the exact observed CI head with the commit being considered.
pub(super) fn check_expected_head(name: &str, tested: &str, actual: &str) -> Result<(), String> {
    if super::chain::full_sha(tested) && tested == actual {
        Ok(())
    } else {
        Err(format!(
            "drive: {name} at {actual} does not match observed head {tested}"
        ))
    }
}

/// Open full-CI pull requests for new builds and report their exact PR bindings.
pub(super) fn publish_parallel(
    decision: &mut Value,
    mut publish: impl FnMut(&str, &Manifest) -> Result<Pull, String>,
) -> Result<(), String> {
    let candidates = match decision["action"].as_str() {
        Some("test_combination") => std::slice::from_ref(
            decision
                .get("candidate")
                .ok_or("drive: missing combined candidate")?,
        ),
        Some("test_parallel" | "recover_red") => decision["candidates"]
            .as_array()
            .ok_or("drive: missing candidates")?,
        _ => return Ok(()),
    };
    let mut pulls = Vec::new();
    for candidate in candidates {
        let branch = candidate["branch"]
            .as_str()
            .ok_or("drive: candidate branch missing")?;
        let head = candidate["head"]
            .as_str()
            .ok_or("drive: candidate head missing")?;
        let manifest: Manifest = cli::read(
            candidate["manifest"]
                .as_str()
                .ok_or("drive: candidate manifest missing")?,
        )?;
        check_expected_head(branch, head, &manifest.train_sha)?;
        pulls.push(publish(branch, &manifest)?);
    }
    decision["pulls"] = json!(pulls);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forge_train_ownership_is_case_insensitive_without_accepting_forks() {
        let home = tempfile::tempdir().unwrap();
        let forge = Forge {
            gh: Gh {
                repo: "owner/repo".into(),
            },
            check_home: home.path().to_owned(),
        };
        let head = "a".repeat(40);
        let mut row = json!({
            "number":7, "head":{"ref":"land/train-fixture","sha":head,
            "repo":{"full_name":"Owner/Repo"}}
        });
        assert_eq!(forge.parse(&row).unwrap().head, head);
        let owned = row.clone();
        row["head"]["repo"]["full_name"] = json!("Fork/Repo");
        assert!(forge.parse(&row).is_err());
        let fork = row.clone();
        row["head"]["repo"] = Value::Null;
        assert!(forge.parse(&row).is_err());
        let listed = forge.matching_trains(vec![fork, owned, row]).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].head, head);
    }
}
