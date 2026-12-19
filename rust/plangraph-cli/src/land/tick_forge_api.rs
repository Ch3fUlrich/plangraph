//! Exact-head forge observations used during train publication.
use super::{command, push, same_head_repository, Forge, Github, Pull, Value};
use crate::land::chain;

impl Forge {
    /// Read a pull request again before mutating it.
    pub(super) fn read(&mut self, pr: u64) -> Result<Value, String> {
        self.gh.value(&format!("pulls/{pr}"))
    }

    /// Bind mutations to an open main-bound PR at the known branch and head.
    pub(super) fn require_open(&mut self, pull: &Pull) -> Result<Value, String> {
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
    pub(super) fn parse(&self, row: &Value) -> Result<Pull, String> {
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
                .filter(|s| chain::full_sha(s))
                .ok_or("tick: invalid PR head")?
                .into(),
        })
    }

    /// Retain this repository's train branches in PR number order.
    pub(super) fn matching_trains(&self, rows: Vec<Value>) -> Result<Vec<Pull>, String> {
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
    pub(super) fn request(&self, method_flag: &str, args: &[&str]) -> Result<(), String> {
        let endpoint = format!("repos/{}/{}", self.gh.repo, args[1]);
        let mut request = vec!["api", method_flag, args[0], endpoint.as_str()];
        request.extend_from_slice(&args[2..]);
        command("gh", &request)
            .map(|_| ())
            .map_err(|error| format!("tick: {} {}: {error}", args[0], args[1]))
    }
}
