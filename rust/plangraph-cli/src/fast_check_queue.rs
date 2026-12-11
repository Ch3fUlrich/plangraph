//! Admission waits for the dedicated Cargo check slots.
use super::{state_dir, MountGuard, Result, POOL_BUSY};
use pg_worker_core::cargo_pool;
use std::{
    io,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const SLOT_RETRY_INTERVAL: Duration = Duration::from_millis(200);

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
        let attempt = if let Some(mount) = guard {
            mount.revalidate().map_err(|error| error.to_string())?;
            cargo_pool::acquire_check_slot_with(primary, count, run, None, |path| {
                mount.directory(path).map(Some)
            })
        } else {
            cargo_pool::acquire_check_slot(primary, count, run, None)
        };
        #[cfg(not(target_os = "linux"))]
        let attempt = cargo_pool::acquire_check_slot(primary, count, run, None);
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
