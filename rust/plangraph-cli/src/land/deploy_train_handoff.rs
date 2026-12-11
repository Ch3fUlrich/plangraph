//! Run the merge-verification step of an explicitly configured rollout during settlement.
use super::sequence::{
    Backend, Context, Fault, Mode, Outcome, Request, Schema, Sequence, State, Step,
};
use crate::land::git;
use serde::Deserialize;
use std::{
    fs::File,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Handoff {
    journal: PathBuf,
    hosts: [String; 3],
    token: Option<PathBuf>,
}

/// Pin settlement's train and landed revision before the normal deploy plan is applied.
pub(super) fn verify(
    config: &Path,
    repo: &Path,
    base: &str,
    train: &str,
    landed: &str,
    apply: bool,
) -> Result<String, String> {
    let file =
        File::open(config).map_err(|error| format!("rollout handoff configuration: {error}"))?;
    let handoff: Handoff = serde_json::from_reader(file).map_err(|error| error.to_string())?;
    if !handoff.journal.is_absolute() {
        return Err("rollout handoff requires an absolute journal path".into());
    }
    let hosts = handoff.hosts.each_ref().map(String::as_str);
    let mut sequence = Sequence::new(&handoff.journal, train, || {
        chrono::Utc::now().timestamp_micros()
    })
    .for_hosts(repo, hosts)
    .with_landed_revision(repo, base, landed);
    if let Some(token) = &handoff.token {
        sequence = sequence.with_run_token(token);
    }
    let phase = Step::VerifyMerge;
    if sequence.completed_landing(apply).map_err(fault_text)? {
        return Ok(format!("rollout verify-merge {landed} already recorded"));
    }
    let state = sequence.status().map_err(fault_text)?.state(phase);
    let mut request = if matches!(state, State::Started | State::Partial) {
        Request::resume(phase)
    } else {
        Request::apply(phase)
    };
    if !apply {
        request.mode = Mode::DryRun;
    }
    match sequence
        .execute(&mut MergeReader(repo), request)
        .map_err(fault_text)?
    {
        Outcome::Preview {
            order_refusal: Some(reason),
        } => Err(reason),
        _ => Ok(format!("rollout verify-merge {landed}")),
    }
}

/// Preserve names from rollout refusals in the train settlement report.
fn fault_text(fault: Fault) -> String {
    format!("rollout verify-merge: {fault:?}")
}

/// Settlement's sequence backend only permits reads for the merge-verification step.
struct MergeReader<'a>(&'a Path);

impl MergeReader<'_> {
    fn verify_step(context: Context<'_>) -> Result<(), Fault> {
        if context.step == Step::VerifyMerge {
            Ok(())
        } else {
            Err(Fault::Refused("settlement only runs VerifyMerge".into()))
        }
    }
}

impl Backend for MergeReader<'_> {
    fn invariants(&mut self, context: Context<'_>) -> Result<(), Fault> {
        Self::verify_step(context)
    }

    fn pre(&mut self, context: Context<'_>) -> Result<(), Fault> {
        Self::verify_step(context)
    }

    fn readback(&mut self, context: Context<'_>) -> Result<bool, Fault> {
        self.exact_tip(context)
    }

    fn mutate(&mut self, _: Context<'_>) -> Result<(), Fault> {
        Err(Fault::Refused(
            "settlement does not mutate hosts through VerifyMerge".into(),
        ))
    }

    fn prepare_tree(&mut self, _: Context<'_>) -> Result<bool, Fault> {
        Err(Fault::Refused(
            "settlement does not prepare a host tree through VerifyMerge".into(),
        ))
    }

    fn exact_tip(&mut self, context: Context<'_>) -> Result<bool, Fault> {
        Self::verify_step(context)?;
        let tip = git::out(
            self.0,
            &["rev-parse", "--verify", "refs/remotes/origin/main"],
        )
        .map_err(Fault::Refused)?;
        Ok(tip == context.revision)
    }

    fn schema(&mut self, _: Context<'_>) -> Result<Schema, Fault> {
        Err(Fault::Refused(
            "settlement does not query host schema through VerifyMerge".into(),
        ))
    }

    fn check_keeper_memory(&mut self, _: Context<'_>) -> Result<(), Fault> {
        Err(Fault::Refused(
            "settlement does not query host memory through VerifyMerge".into(),
        ))
    }
}
