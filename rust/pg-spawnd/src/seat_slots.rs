//! Host-local review slot occupancy and reservation files.
use super::{
    catalog::{provider, Bucket},
    occupancy::occupied,
    refused, Reservation, LOCK_NAME,
};
use crate::errors::ToolError;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

/// A no-queue route still needs to serialize its occupancy scan and reservation.
const LOCK_WAIT_WITHOUT_QUEUE: Duration = Duration::from_secs(30);
/// The leg awarded to an active review, including a retry that moved it to another provider.
fn leg_of(record: &Value) -> Option<&Value> {
    let identified = |leg: &&Value| leg["id"].is_string();
    record
        .get("chosen_leg")
        .filter(identified)
        .or_else(|| {
            let leg = &record["attempts"]
                .as_array()?
                .iter()
                .rev()
                .find(|attempt| attempt["status"] == "running")?["leg"];
            Some(leg).filter(identified)
        })
        .or_else(|| record["plan"].get("first_leg").filter(identified))
}

/// The recorded leg of each live local review, excluding previews and launch failures.
pub(super) fn live_leg(record: &Value) -> Option<&Value> {
    if record["role"] == "review"
        && !crate::runs::terminal(record)
        && record["dry_run"] != true
        && record["origin_receipt"] != true
        && record["overflow_remote"] != true
    {
        leg_of(record)
    } else {
        None
    }
}

/// Report currently recorded review seats by serving provider.
pub(super) fn provider_usage(records: &[Value]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for provider in records.iter().filter_map(live_leg).filter_map(provider) {
        *counts.entry(provider.to_owned()).or_default() += 1;
    }
    counts
}

/// Locate the shared lock and reservations for an admission bucket.
pub(super) fn slot_dir(state: &Path, leg: &str) -> PathBuf {
    let safe: String = leg
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    state.join("seat-slots").join(safe)
}

/// Serialize admission for a bucket within the remaining lock budget.
fn lock_bucket(
    state: &Path,
    bucket: &Bucket,
    began: f64,
    budget: Duration,
    ports: &mut impl super::Ports,
) -> Result<pg_worker_core::lockfile::LockGuard, ToolError> {
    let dir = slot_dir(state, &bucket.key);
    std::fs::create_dir_all(&dir).map_err(|e| ToolError::Internal(e.to_string()))?;
    let path = dir.join(LOCK_NAME);
    let deadline = began + budget.as_secs_f64();
    let remaining = |now: f64| Duration::from_secs_f64((deadline - now).max(0.0));
    loop {
        match pg_worker_core::lockfile::try_lock(&path) {
            Ok(Some(guard)) => return Ok(guard),
            Ok(None) => {}
            Err(e) => return Err(ToolError::Internal(e.to_string())),
        }
        let mut now = ports.monotonic();
        let left = remaining(now);
        if !left.is_zero() {
            ports.sleep(left.min(Duration::from_millis(50)));
            now = ports.monotonic();
            if !remaining(now).is_zero() {
                continue;
            }
        }
        let waited = Duration::from_secs_f64((now - began).max(0.0));
        return Err(refused(format!(
            "seat_queue_timeout: {} admission lock remained held after {waited:.1?}. Use the fallback seats.",
            bucket.provider.unwrap_or(&bucket.key)
        )));
    }
}

/// Try a single bucket and read the deadline after locking and scanning its occupants.
pub(super) fn take(
    state: &Path,
    bucket: &Bucket,
    ports: &mut impl super::Ports,
    began: f64,
    wait: Duration,
    enforce_deadline: bool,
) -> Result<(usize, Option<Reservation>), ToolError> {
    let lock_wait = if wait.is_zero() {
        LOCK_WAIT_WITHOUT_QUEUE
    } else {
        wait
    };
    let _lock = lock_bucket(state, bucket, began, lock_wait, ports)?;
    let records = crate::records::run_record_paths(state)
        .filter_map(|path| crate::records::read_local_record_at(state, &path).ok())
        .filter(|record| record["run_id"].is_string());
    let (count, stale) = occupied(state, records, bucket, ports.now());
    for path in stale {
        let _ = std::fs::remove_file(path);
    }
    if count >= bucket.limit
        || (enforce_deadline && ports.monotonic() >= began + wait.as_secs_f64())
    {
        return Ok((count, None));
    }
    let path = slot_dir(state, &bucket.key).join(format!("{}-{}", std::process::id(), nonce()));
    std::fs::write(&path, format!("{}\n", ports.now()))
        .map_err(|error| ToolError::Internal(error.to_string()))?;
    Ok((count, Some(Reservation(path))))
}

/// Unique within the process: two seats admitted in the same instant never share a slot file.
fn nonce() -> u64 {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}
