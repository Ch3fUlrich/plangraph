//! The stage sink of the step runner: the whole list on disk after every attempt, and the
//! landing journal row for every step.

use crate::{
    landing_journal,
    step_runner::{step_name, StageSink},
};
use pg_worker_core::batch_steps::{BatchSteps, ResultOf, Step, StepAttempt};
use pg_worker_core::run::record_io::atomic_write_private;
use serde_json::{json, Value};
use std::path::PathBuf;

pub struct StepLog {
    /// File holding the list as JSON; it is the input of `Runner::resume`.
    pub path: PathBuf,
    /// `OWNER/NAME` of the landing journal, or `None` to skip the journal.
    pub journal_repo: Option<String>,
    /// Item keys the journal rows are written under: the keeper matches a train part's rows by
    /// item key, as the native writer keys its own rows.
    pub item_keys: Vec<String>,
    /// Head of the rows of steps that have none yet (claim, worktree, a failed write).
    pub base: String,
}

fn head<'a>(step: &'a Step, base: &'a str) -> &'a str {
    match step {
        Step::Write {
            result: ResultOf::Completed { output },
            ..
        } => &output.head,
        Step::Fix {
            result: ResultOf::Completed { output },
            ..
        } => &output.head,
        Step::FastChecks { head, .. }
        | Step::Review { head, .. }
        | Step::Fix { head, .. }
        | Step::Push { head, .. }
        | Step::CiClass { head, .. }
        | Step::TrainJoin { head, .. } => head,
        Step::Claim { .. } | Step::Worktree { .. } | Step::Write { .. } => base,
    }
}

/// The journal row of one attempt. The keeper keys a row by stage and attempt, so `attempt`
/// is the 1-based position of the row in the list, which is unique where a fix round repeats
/// the same stage.
pub fn journal_row(repo: &str, item: &str, base: &str, ordinal: usize, row: &StepAttempt) -> Value {
    json!({
        "action": "stage", "repo": repo, "batch_key": item, "stage": step_name(&row.step),
        "head": head(&row.step, base), "attempt": ordinal,
        "started_at_ms": row.stage.started_at_ms, "ended_at_ms": row.stage.ended_at_ms,
    })
}

impl StepLog {
    /// Save the batch binding against the exact bytes before publishing the step list.
    pub fn record_bound(
        &mut self,
        steps: &BatchSteps,
        bind: impl FnOnce(&[u8]) -> Result<(), String>,
    ) -> Result<(), String> {
        self.record_with(steps, bind, landing_journal::deliver)
    }

    pub(crate) fn record_and_deliver(
        &mut self,
        steps: &BatchSteps,
        deliver: impl FnMut(&Value) -> Result<(), String>,
    ) -> Result<(), String> {
        self.record_with(steps, |_| Ok(()), deliver)
    }

    fn record_with(
        &mut self,
        steps: &BatchSteps,
        bind: impl FnOnce(&[u8]) -> Result<(), String>,
        mut deliver: impl FnMut(&Value) -> Result<(), String>,
    ) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(steps).map_err(|err| err.to_string())?;
        bind(&bytes)?;
        atomic_write_private(&self.path, &bytes)
            .map_err(|err| format!("step list not saved: {err}"))?;
        let (Some(repo), Some(last)) = (&self.journal_repo, steps.rows.last()) else {
            return Ok(());
        };
        // A journal row that cannot be delivered stays pending; the saved list is the record.
        for item in &self.item_keys {
            let row = journal_row(repo, item, &self.base, steps.rows.len(), last);
            if deliver(&row).is_err() {
                eprintln!("landing stage {} pending keeper delivery", row["stage"]);
            }
        }
        Ok(())
    }
}

impl StageSink for StepLog {
    fn record(&mut self, steps: &BatchSteps) -> Result<(), String> {
        self.record_and_deliver(steps, landing_journal::deliver)
    }
}
