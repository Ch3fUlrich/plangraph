//! Durable evidence of fleet rollout attempts, scoped to one landed revision.
use super::{Direction, Fault, Request, State, Step};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Journal {
    version: u8,
    entries: Vec<Entry>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed_revision: Option<String>,
    pub step: Step,
    pub direction: Direction,
    pub state: State,
    pub at: i64,
    pub reason: Option<String>,
}

impl Journal {
    pub(super) fn load(path: &Path) -> Result<Self, Fault> {
        crate::atomic::regular(path).map_err(Fault::journal)?;
        let contents = match fs::read(path) {
            Ok(contents) => contents,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(Self {
                    version: 1,
                    entries: Vec::new(),
                });
            }
            Err(e) => return Err(Fault::journal(e)),
        };
        let journal: Self = serde_json::from_slice(&contents).map_err(Fault::journal)?;
        if journal.version != 1
            || journal.entries.iter().any(|entry| {
                !super::valid_revision(&entry.revision)
                    || entry
                        .landed_revision
                        .as_deref()
                        .is_some_and(|landed| !super::valid_revision(landed))
            })
        {
            return Err(Fault::Journal(
                "unknown schema or invalid revision in the rollout journal".into(),
            ));
        }
        Ok(journal)
    }

    pub(super) fn record(&mut self, path: &Path, entry: Entry) -> Result<(), Fault> {
        self.entries.push(entry);
        let bytes = serde_json::to_vec(&self).map_err(Fault::journal)?;
        crate::atomic::write(path, &bytes).map_err(Fault::journal)
    }

    pub(super) fn last(&self, revision: &str, step: Step) -> Option<&Entry> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.revision == revision && entry.step == step)
    }

    pub(super) fn state(&self, revision: &str, step: Step) -> State {
        self.last(revision, step)
            .map_or(State::Pending, |entry| entry.state)
    }

    /// Keep a rollout bound to its first recorded landing through resume and rollback.
    pub(super) fn check_landing(
        &self,
        revision: &str,
        step: Step,
        landed: Option<&str>,
    ) -> Result<(), Fault> {
        if step >= Step::VerifyMerge
            && self.entries.iter().any(|entry| {
                entry.revision == revision
                    && entry.step >= Step::VerifyMerge
                    && entry.landed_revision.as_deref() != landed
            })
        {
            return Err(Fault::Refused(
                "rollout journal is bound to another landed revision".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn since(&self, revision: &str, step: Step, direction: Direction) -> Option<i64> {
        self.entries
            .iter()
            .rev()
            .filter(|entry| entry.revision == revision && entry.step == step)
            .take_while(|entry| {
                entry.direction == direction
                    && matches!(entry.state, State::Started | State::Partial)
            })
            .filter(|entry| entry.state == State::Started)
            .last()
            .map(|entry| entry.at)
    }

    pub(super) fn other_revisions(&self, revision: &str) -> Vec<String> {
        self.entries
            .iter()
            .map(|entry| entry.revision.as_str())
            .filter(|other| *other != revision)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }
    pub(super) fn order(&self, revision: &str, request: Request) -> Result<(), String> {
        let current = self.state(revision, request.step);
        if request.direction == Direction::Rollback {
            if let Some(step) = Step::ALL
                .into_iter()
                .rev()
                .find(|&step| step > request.step && self.state(revision, step) != State::Pending)
            {
                return Err(format!("later step {step:?} must be rolled back first"));
            }
            return if current == State::Pending {
                Err("step is pending".into())
            } else {
                Ok(())
            };
        }
        if let Some(step) = Step::ALL
            .into_iter()
            .find(|&step| step < request.step && self.state(revision, step) != State::Done)
        {
            return Err(format!("step {step:?} is not journaled done"));
        }
        if matches!(current, State::Started | State::Partial)
            && self
                .last(revision, request.step)
                .is_some_and(|entry| entry.direction == Direction::Rollback)
        {
            return Err("unfinished rollback must be reconciled before applying".into());
        }
        match (current, request.resume) {
            (State::Done, _) => Err("step is already done".into()),
            (State::Started, false) => {
                Err("step started; use resume after inspecting the outcome".into())
            }
            (State::Pending, true) => Err("pending step has nothing to resume".into()),
            _ => Ok(()),
        }
    }
}
