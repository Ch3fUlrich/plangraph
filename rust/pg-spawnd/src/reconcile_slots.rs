//! Match and release durable bindings after reconciliation proves execution ended.
use crate::reconcile::ReconcileError;
use crate::reconcile_store::{self, Entry, Proc};
use pg_worker_core::{hosts::Role, run::record::Status, slots};
use std::{path::Path, time::Duration};

const LOCK_WAIT: Duration = Duration::from_secs(2);

fn matches(slot: &slots::ActiveSlot, run_id: &str, role: Role, identity: &Proc) -> bool {
    slot.bound
        && slot.run_id == run_id
        && slot.role == role
        && slot.pid == identity.pid
        && (identity.start_time.is_some() || identity.group.is_some())
        && super::start_matches(identity.start_time, slot.start_time)
        && slot.group == identity.group
}

pub(super) fn matching_slots(
    table: &slots::SlotTable,
    row: &Entry,
    role: Role,
) -> Vec<slots::ActiveSlot> {
    let Some(identity) = row.identity.as_ref() else {
        return Vec::new();
    };
    table
        .active
        .iter()
        .filter(|slot| matches(slot, &row.run_id, role, identity))
        .cloned()
        .collect()
}

fn terminal_slot_is_gone(root: &Path, slot: &slots::ActiveSlot) -> bool {
    let Ok(path) = pg_worker_core::run::record::run_dir(root, &slot.run_id) else {
        return false;
    };
    let Ok(record) = reconcile_store::read(&path.join("record.json")) else {
        return false;
    };
    if !record["status"]
        .as_str()
        .and_then(Status::parse)
        .is_some_and(Status::is_terminal)
        || record["run_id"].as_str() != Some(slot.run_id.as_str())
    {
        return false;
    }
    let Ok(role) = serde_json::from_value(record["role"].clone()) else {
        return false;
    };
    let Ok(identity) = serde_json::from_value::<Proc>(record["proc"].clone()) else {
        return false;
    };
    identity.start_time == Some(slot.start_time)
        && matches(slot, &slot.run_id, role, &identity)
        && matches!(
            reconcile_store::gone(&slot.run_id, Some(&identity)),
            Ok(true)
        )
}

/// Reconcile the startup inventory and retry cleanup after a crash following terminal save.
pub(super) fn reclaim_after(root: &Path, gone: &[slots::ActiveSlot]) -> Result<(), ReconcileError> {
    use pg_worker_core::run::slot_bind::release_pre_exec;
    #[cfg(target_os = "linux")]
    release_pre_exec(
        root,
        &slots::LinuxLiveness::host(),
        &crate::reconcile_scope_proof::CgroupScopes::host(),
    )
    .map_err(|_| ReconcileError::Io)?;
    #[cfg(windows)]
    release_pre_exec(
        root,
        &slots::JobLiveness,
        &crate::reconcile_scope_proof::JobScopes,
    )
    .map_err(|_| ReconcileError::Io)?;

    let freed = slots::with_table(root, LOCK_WAIT, |table| {
        let before = table.active.len();
        table.active.retain(|slot| {
            !gone.contains(slot) && !(slot.bound && terminal_slot_is_gone(root, slot))
        });
        table.active.len() != before
    })
    .map_err(|_| ReconcileError::Io)?;
    if freed {
        slots::touch_wake(root).map_err(|_| ReconcileError::Io)?;
    }
    Ok(())
}

/// Retry both the table write and wake after a watched group produced a proven end.
pub(super) fn release_watched(
    root: &Path,
    gone: &[slots::ActiveSlot],
) -> Result<(), ReconcileError> {
    if gone.is_empty() {
        return Ok(());
    }
    slots::with_table(root, LOCK_WAIT, |table| {
        table.active.retain(|slot| !gone.contains(slot));
    })
    .map_err(|_| ReconcileError::Io)?;
    slots::touch_wake(root).map_err(|_| ReconcileError::Io)
}
