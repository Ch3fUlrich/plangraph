//! Admission to warm and temporary Cargo targets for fast checks.
use super::{state_dir, MountGuard, Result, POOL_BUSY};
use pg_worker_core::cargo_pool;
use std::{
    io,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const SLOT_RETRY_INTERVAL: Duration = Duration::from_millis(200);
const SLOT_WAIT_ERROR: &str = "PG_FAST_CHECK_SLOT_WAIT_S must be whole seconds from 0 to 7200";

pub(in crate::fast_checks) fn slot_wait(value: Option<&str>) -> Result<Duration> {
    let Some(value) = value else {
        return Ok(Duration::from_secs(900));
    };
    value
        .parse::<u64>()
        .ok()
        .filter(|&seconds| seconds <= 7200 && value.bytes().all(|byte| byte.is_ascii_digit()))
        .map(Duration::from_secs)
        .ok_or_else(|| SLOT_WAIT_ERROR.into())
}

/// By default the check uses an isolated target when no warm slot is ready.
pub(in crate::fast_checks) fn configured_slot_wait() -> Result<Option<Duration>> {
    std::env::var_os("PG_FAST_CHECK_SLOT_WAIT_S")
        .map(|value| slot_wait(Some(value.to_str().unwrap_or(""))))
        .transpose()
}

pub(in crate::fast_checks) fn resolve_cargo_target(
    root: &Path,
    primary: &Path,
    run: &str,
    wait: impl Into<Option<Duration>>,
    guard: &MountGuard,
) -> Result<cargo_pool::SlotLease> {
    resolve_with_cap(
        root,
        primary,
        run,
        wait,
        cargo_pool::configured_cap_bytes(),
        guard,
    )
}

pub(in crate::fast_checks) fn resolve_with_cap(
    root: &Path,
    primary: &Path,
    run: &str,
    wait: impl Into<Option<Duration>>,
    cap_bytes: u64,
    #[allow(unused_variables)] guard: &MountGuard,
) -> Result<cargo_pool::SlotLease> {
    let worktree = root.canonicalize().map_err(|e| e.to_string())?;
    let count = cargo_pool::configured_slot_count(primary);
    let slots = cargo_pool::pool_slots(primary, count).map_err(|e| e.to_string())?;
    // Only the paths the pool creates must be plain directories; an ancestor such as
    // `~/.cache` may legitimately be a symlink onto a work drive.
    let pool_root = cargo_pool::pool_root(primary).map_err(|e| e.to_string())?;
    for path in slots.iter().chain(std::iter::once(&pool_root)) {
        if path.starts_with(&worktree)
            || worktree.starts_with(path)
            || path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
            || path.is_symlink()
        {
            return Err("cargo pool must be outside the checkout and must not be a symlink".into());
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(mount) = guard {
        mount.revalidate().map_err(|error| error.to_string())?;
    }
    let mut report = pg_worker_core::disk_hygiene::Report::default();
    let _ = cargo_pool::enforce_pool_cap(primary, &slots[1..], cap_bytes, true, &mut report);
    if let Some(wait) = wait.into() {
        refuse_without_check_slot(slots.len())?;
        return acquire_slot_with_wait(primary, slots.len(), run, wait, guard);
    }
    match try_check_slot(primary, slots.len(), run, guard) {
        Ok(slot) => return Ok(slot),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            let reason = if slots.len() == 1 {
                "the pool has no warm check slots".to_owned()
            } else {
                error.to_string()
            };
            eprintln!("fast-checks: {reason}; using a temporary Cargo target");
        }
        Err(error) => return Err(format!("cargo pool: {error}")),
    }
    #[cfg(target_os = "linux")]
    if let Some(mount) = guard {
        mount.directory(&pool_root).map_err(|e| e.to_string())?;
    }
    let target = cargo_pool::acquire_temporary_check_target(primary, run)
        .map_err(|error| format!("temporary Cargo target: {error}"))?;
    #[cfg(target_os = "linux")]
    if let Some(mount) = guard {
        mount.revalidate().map_err(|e| e.to_string())?;
    }
    Ok(target)
}

/// Slot zero belongs to the writers, so a pool of one holds no slot a check could ever lease:
/// waiting would only run out the whole timeout.
pub(in crate::fast_checks) fn refuse_without_check_slot(count: usize) -> Result<()> {
    if count < 2 {
        return Err(format!(
            "{POOL_BUSY}: the cargo pool has {count} slot and none is reserved for checks; \
             nothing to wait for"
        ));
    }
    Ok(())
}

/// Try the non-primary slots once on the admitted filesystem.
pub(super) fn try_check_slot(
    primary: &Path,
    count: usize,
    run: &str,
    #[allow(unused_variables)] guard: &MountGuard,
) -> io::Result<cargo_pool::SlotLease> {
    #[cfg(target_os = "linux")]
    if let Some(mount) = guard {
        return cargo_pool::acquire_check_slot_with(primary, count, run, None, |path| {
            mount.directory(path).map(Some)
        });
    }
    cargo_pool::acquire_check_slot(primary, count, run, None)
}

/// Wait for one of the non-primary slots in the Cargo pool.
pub(super) fn acquire_slot_with_wait(
    primary: &Path,
    count: usize,
    run: &str,
    timeout: Duration,
    #[allow(unused_variables)] guard: &MountGuard,
) -> Result<cargo_pool::SlotLease> {
    let started = Instant::now();
    let state = state_dir();
    let mut queued = cargo_pool::CheckQueueWait {
        host: cargo_pool::host_name(),
        run_id: std::env::var("PG_FAST_CHECK_RUN_ID").unwrap_or_else(|_| run.to_owned()),
        pid: std::process::id(),
        process_start: None,
        started: epoch_seconds(),
        finished: None,
        waited_ms: 0,
        queued_on: Vec::new(),
    };
    let mut announced = false;
    let result = loop {
        #[cfg(target_os = "linux")]
        if let Some(mount) = guard {
            mount.revalidate().map_err(|error| error.to_string())?;
        }
        let attempt = try_check_slot(primary, count, run, guard);
        let busy = match attempt {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => error,
            result => break result.map_err(|error| format!("cargo pool: {error}")),
        };
        if !announced {
            eprintln!(
                "fast-checks: {busy}; waiting up to {}s for a slot\n{}",
                timeout.as_secs_f64(),
                holder_lines(primary, count)
            );
        }
        // Queue telemetry is best effort: an unreadable holder list or a failed write never
        // aborts an admitted check.
        if let Ok(holders) = queued_holders(primary, count) {
            if !announced || queued.queued_on != holders {
                queued.queued_on = holders;
                write_queue(state.as_deref(), &queued);
            }
        } else if !announced {
            write_queue(state.as_deref(), &queued);
        }
        announced = true;
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            break Err(format!(
                "{POOL_BUSY}: {busy}; timed out after {}s waiting for a slot\n{}",
                timeout.as_secs_f64(),
                holder_lines(primary, count)
            ));
        }
        std::thread::sleep(remaining.min(SLOT_RETRY_INTERVAL));
    };
    let elapsed = started.elapsed();
    let waited = elapsed.as_secs_f64();
    println!("fast-checks slot wait seconds: {waited:.3}");
    queued.waited_ms = elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
    queued.finished = Some(epoch_seconds());
    write_queue(state.as_deref(), &queued);
    if let (true, Ok(lease)) = (announced, &result) {
        eprintln!(
            "fast-checks: slot {} after {waited:.3} s wait",
            lease.slot_index
        );
    }
    result
}

/// Resolve the leases of the actual check slots, even when a holder record is temporarily absent.
fn queued_holders(primary: &Path, count: usize) -> Result<Vec<cargo_pool::CheckQueueHolder>> {
    let slots = cargo_pool::pool_slots(primary, count).map_err(|error| error.to_string())?;
    let holders = cargo_pool::slot_holders(primary, count).map_err(|error| error.to_string())?;
    slots
        .into_iter()
        .zip(holders)
        .skip(usize::from(count > 1))
        .map(|(slot, (_, hold))| {
            let lock_path =
                pg_worker_core::cargo_cache::lease_lock_path(&slot).map_err(|e| e.to_string())?;
            Ok(cargo_pool::CheckQueueHolder {
                lock_path,
                pid: hold.as_ref().map(|row| row.pid),
                run_id: hold.map(|row| row.run_id),
            })
        })
        .collect()
}

/// Write the admission record when the CLI has a state directory; a failure only warns.
fn write_queue(state: Option<&Path>, row: &cargo_pool::CheckQueueWait) {
    if let Some(state) = state {
        if let Err(error) = cargo_pool::record_check_queue(state, row) {
            eprintln!("fast-checks: cannot record cargo queue: {error}");
        }
    }
}

/// Epoch seconds in the format used by Cargo lease and wait records.
fn epoch_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn holder_lines(primary: &Path, count: usize) -> String {
    let now = epoch_seconds();
    let records = cargo_pool::slot_holders(primary, count).unwrap_or_default();
    (0..count)
        .map(
            |i| match records.get(i).and_then(|(_, record)| record.as_ref()) {
                Some(record) => format!(
                    "fast-checks: slot {i} held by {} pid={} for {} s",
                    record.run_id,
                    record.pid,
                    now.saturating_sub(record.acquired_at)
                ),
                None => format!("fast-checks: slot {i} lease unreadable"),
            },
        )
        .collect::<Vec<_>>()
        .join("\n")
}
