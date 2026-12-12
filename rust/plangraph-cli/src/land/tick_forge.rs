//! Forge operations for landing trains, with exact-head checks before each mutation.
use super::train::Manifest;
use super::{cli, git, push};
use crate::ci_watch::github::{command, same_head_repository, Gh, Github};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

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
    /// Verify a READY part still names the open pull request's current head.
    fn require_part(&mut self, pr: u64, head: &str) -> Result<(), String>;
    /// Require main to still name the selected base before publishing.
    fn require_main(&mut self, base: &str) -> Result<(), String>;
    /// Refuse a red joined candidate before creating its PR.
    fn require_joined(&mut self, _repo: &Path, _manifest: &Manifest) -> Result<(), String> {
        Ok(())
    }
    /// Recover or open a pull request for the exact built head.
    fn publish(&mut self, repo: &Path, branch: &str, head: &str) -> Result<Pull, String>;
    /// Close a source PR with a pointer to the replacement head.
    fn supersede(&mut self, source: &Pull, replacement: &Pull) -> Result<(), String>;
}

impl LandingForge for Forge {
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
        let row = self.read(source.number)?;
        let pointer = format!(
            "Superseded by #{} at `{}`.",
            replacement.number, replacement.head
        );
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
        self.require_open(replacement)?;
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

/// Advertise the candidate to build hosts without starting CI.
fn ensure_branch(repo: &Path, branch: &str, head: &str) -> Result<(), String> {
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
        None => push::run(repo, branch),
        Some(tip) if tip == head => Ok(()),
        Some(tip) => Err(format!(
            "tick: remote {branch} is at {tip}, expected {head}"
        )),
    }
}

impl Forge {
    /// Read a pull request again before mutating it.
    fn read(&mut self, pr: u64) -> Result<Value, String> {
        self.gh.value(&format!("pulls/{pr}"))
    }

    /// Bind mutations to an open main-bound PR at the known branch and head.
    fn require_open(&mut self, pull: &Pull) -> Result<Value, String> {
        let row = self.read(pull.number)?;
        if row["state"] != "open" || row["base"]["ref"] != "main" || self.parse(&row)? != *pull {
            return Err(format!(
                "tick: replacement train #{} moved or closed",
                pull.number
            ));
        }
        Ok(row)
    }

    /// Decode a same-repository PR without accepting a lookalike branch in a fork.
    fn parse(&self, row: &Value) -> Result<Pull, String> {
        if !same_head_repository(row, &self.gh.repo) {
            return Err("tick: train PR belongs to another repository".into());
        }
        Ok(Pull {
            number: row["number"]
                .as_u64()
                .filter(|n| *n != 0)
                .ok_or("tick: missing PR number")?,
            branch: row["head"]["ref"]
                .as_str()
                .ok_or("tick: missing PR branch")?
                .into(),
            head: row["head"]["sha"]
                .as_str()
                .filter(|s| super::chain::full_sha(s))
                .ok_or("tick: invalid PR head")?
                .into(),
        })
    }

    /// Retain this repository's train branches in PR number order.
    fn matching_trains(&self, rows: Vec<Value>) -> Result<Vec<Pull>, String> {
        let mut trains = rows
            .iter()
            .filter(|row| {
                same_head_repository(row, &self.gh.repo)
                    && row["head"]["ref"]
                        .as_str()
                        .is_some_and(push::is_train_branch)
            })
            .map(|row| self.parse(row))
            .collect::<Result<Vec<_>, _>>()?;
        trains.sort_by_key(|pull| pull.number);
        Ok(trains)
    }

    /// Apply one forge mutation through the existing command adapter.
    fn request(&self, method_flag: &str, args: &[&str]) -> Result<(), String> {
        let endpoint = format!("repos/{}/{}", self.gh.repo, args[1]);
        let mut request = vec!["api", method_flag, args[0], endpoint.as_str()];
        request.extend_from_slice(&args[2..]);
        command("gh", &request)
            .map(|_| ())
            .map_err(|error| format!("tick: {} {}: {error}", args[0], args[1]))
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
