use super::{Context, Observation};
use crate::oversight::finding::{Severity, Signal};
use pg_worker_core::{
    cargo_pool::{host_name, observe_check_queue, summarize_recent_lock_waits, CheckQueueWait},
    disk_runtime, host_probe,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) const ID: &str = "cargo.queue";
const TEN_MIN_MS: u64 = 600_000;
const FIVE_MIN_MS: u64 = 300_000;

#[derive(Default)]
struct Waits {
    longest_ms: u64,
    hour_ms: u64,
    active: Vec<CheckQueueWait>,
}

/// Read spare resources on the host that owns the queued processes.
fn resources(host: &str, rows: &[CheckQueueWait]) -> Value {
    if rows.is_empty() || host != host_name() {
        return Value::Null;
    }
    let sample = host_probe::probe(host).ok();
    let lock_parent = rows
        .iter()
        .flat_map(|row| &row.queued_on)
        .find_map(|holder| holder.lock_path.parent());
    let free = lock_parent.and_then(|path| disk_runtime::disk_usage(path).ok());
    json!({
        "cores": sample.as_ref().map(|sample| sample.cpus),
        "load_1m": sample.as_ref().and_then(|sample| sample.load1),
        "free_cores_estimate": sample.as_ref().and_then(|sample| {
            sample.load1.map(|load| (sample.cpus as f64 - load).max(0.0))
        }),
        "memory_available_mb": sample.map(|sample| sample.mem_available_mb),
        "disk_free_bytes": free,
    })
}

/// Observe active and recent pool waits from the Cargo admission and build telemetry.
pub(super) fn evaluate(ctx: &Context<'_>) -> Result<Observation, String> {
    let state = ctx.home.join(".local/state/plangraph");
    let now = ctx.now.max(0) as u64;
    let observation =
        observe_check_queue(&state, now).map_err(|e| format!("cargo admission: {e}"))?;
    let build =
        summarize_recent_lock_waits(&state, now).map_err(|e| format!("cargo build: {e}"))?;
    let mut grouped = BTreeMap::<_, Waits>::new();
    for row in observation.waits {
        let elapsed = match row.finished {
            Some(_) => row.waited_ms,
            None => now.saturating_sub(row.started).saturating_mul(1000),
        };
        let stats = grouped.entry(row.host.clone()).or_default();
        stats.longest_ms = stats.longest_ms.max(elapsed);
        let window = row
            .finished
            .unwrap_or(now)
            .saturating_sub(now.saturating_sub(3600));
        stats.hour_ms = stats
            .hour_ms
            .saturating_add(elapsed.min(window.saturating_mul(1000)));
        if row.finished.is_none() && elapsed > FIVE_MIN_MS {
            stats.active.push(row);
        }
    }
    let signals = grouped
        .into_iter()
        .filter_map(|(host, waits)| {
            let Waits {
                longest_ms: max,
                hour_ms: total,
                active,
            } = waits;
            let build = build
                .get(&host)
                .map_or(0, |build| build.build_ms.saturating_sub(build.lock_wait_ms));
            (max > TEN_MIN_MS || !active.is_empty() || (build > 0 && total > build)).then(|| {
                let mut signal = Signal::new(
                    &host,
                    Severity::Warn,
                    &format!(
                        "Cargo queue on {host}: longest {}s, last-hour wait {}s, build {}s",
                        max / 1000,
                        total / 1000,
                        build / 1000
                    ),
                );
                signal.evidence = json!({
                    "max_wait_ms": max,
                    "hour_wait_ms": total,
                    "hour_build_ms": build,
                    "active_waits": active,
                    "host_resources": resources(&host, &active),
                });
                signal
            })
        })
        .collect();
    Ok(Observation {
        signals,
        complete: observation.unreadable == 0,
        blind: (observation.unreadable > 0).then(|| {
            format!(
                "cargo admission: {} queue record(s) missing usable evidence",
                observation.unreadable
            )
        }),
        data: Value::Null,
    })
}
