//! Retire reservations a daemon abandoned before launching a run.

use super::{LAUNCH_STARTED, LOCK_WAIT, SLOT_OWNER};
use crate::run::{
    finalize,
    group::unit_name,
    record::{RunRecord, Status},
};
use crate::slots::{self, GroupLiveness, ProcessState, SlotError};
use serde_json::json;
use std::{collections::HashSet, path::Path};

/// Whether the run's confinement scope could have started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Started {
    Yes,
    No,
    Unknown,
}

/// Evidence about the confinement scope beyond the run record.
pub trait StartProof {
    fn scope_started(&self, run_id: &str) -> Started;
}

/// Release the pre-exec rows of dead daemons whose matching queue record proves no launch.
pub fn release_pre_exec(
    slots_dir: &Path,
    live: &impl GroupLiveness,
    proof: &impl StartProof,
) -> Result<Vec<String>, SlotError> {
    let never_started = |run_id: &str, pid: u32, start: u64| {
        pid != 0
            && start != 0
            && live.process_state(pid, start) == ProcessState::Dead
            && RunRecord::read(slots_dir, run_id)
                .is_ok_and(|record| queued_before_launch(&record, run_id, (pid, start)))
            && proof.scope_started(run_id) == Started::No
    };
    let (mut freed, held) = slots::with_table(slots_dir, LOCK_WAIT, |table| {
        let mut freed = Vec::new();
        table.active.retain(|slot| {
            let pre_exec =
                slot.bound && slot.group.as_deref() == Some(unit_name(&slot.run_id).as_str());
            let release = pre_exec && never_started(&slot.run_id, slot.pid, slot.start_time);
            if release {
                freed.push(slot.run_id.clone());
            }
            !release
        });
        table.queued.retain(|ticket| {
            let release = never_started(&ticket.run_id, ticket.pid, ticket.start_time);
            if release {
                freed.push(ticket.run_id.clone());
            }
            !release
        });
        let held = table
            .active
            .iter()
            .map(|slot| &slot.run_id)
            .chain(table.queued.iter().map(|ticket| &ticket.run_id))
            .cloned()
            .collect::<HashSet<_>>();
        (freed, held)
    })?;
    if !freed.is_empty() {
        slots::touch_wake(slots_dir)?;
    }
    freed.extend(settle_abandoned(slots_dir, live, proof, &held));
    let mut seen = HashSet::new();
    freed.retain(|id| seen.insert(id.clone()));
    Ok(freed)
}

fn owner(record: &RunRecord) -> Option<(u32, u64)> {
    let owner = record.get(SLOT_OWNER)?;
    let pid = u32::try_from(owner.get("pid")?.as_u64()?).ok()?;
    let start = owner.get("start_time")?.as_u64()?;
    (pid != 0 && start != 0).then_some((pid, start))
}

fn queued_before_launch(record: &RunRecord, run_id: &str, expected_owner: (u32, u64)) -> bool {
    record.status() == Some(Status::Queued)
        && record.get("run_id").and_then(serde_json::Value::as_str) == Some(run_id)
        && owner(record) == Some(expected_owner)
        && ["pid", "proc", "pid_start", LAUNCH_STARTED]
            .iter()
            .all(|key| record.get(key).is_none_or(serde_json::Value::is_null))
}

fn settle_abandoned(
    slots_dir: &Path,
    live: &impl GroupLiveness,
    proof: &impl StartProof,
    held: &HashSet<String>,
) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(slots_dir.join("runs")) else {
        return Vec::new();
    };
    let mut settled = Vec::new();
    for entry in entries.flatten() {
        let run_id = entry.file_name().to_string_lossy().into_owned();
        if held.contains(&run_id) {
            continue;
        }
        let Ok(mut record) = RunRecord::read(slots_dir, &run_id) else {
            continue;
        };
        let Some((pid, start)) = owner(&record) else {
            continue;
        };
        if !queued_before_launch(&record, &run_id, (pid, start))
            || live.process_state(pid, start) != ProcessState::Dead
            || proof.scope_started(&run_id) != Started::No
        {
            continue;
        }
        record.set("error", json!("abandoned before launch"));
        record.set("reason", json!("abandoned before launch"));
        if record.transition(Status::Failed, finalize::now()).is_ok() && record.save().is_ok() {
            settled.push(run_id);
        }
    }
    settled
}
