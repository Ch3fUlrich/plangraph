use super::{Context, Observation};
use crate::oversight::finding::{Severity, Signal};
use pg_worker_core::cargo_pool::{observe_check_queue, summarize_recent_lock_waits};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) const ID: &str = "cargo.queue";
const TEN_MIN_MS: u64 = 600_000;

/// Observe active and recent pool waits from the Cargo admission and build telemetry.
pub(super) fn evaluate(ctx: &Context<'_>) -> Result<Observation, String> {
    let state = ctx.home.join(".local/state/plangraph");
    let now = ctx.now.max(0) as u64;
    let observation =
        observe_check_queue(&state, now).map_err(|e| format!("cargo admission: {e}"))?;
    let build =
        summarize_recent_lock_waits(&state, now).map_err(|e| format!("cargo build: {e}"))?;
    let mut grouped = BTreeMap::<_, (u64, u64)>::new();
    for row in observation.waits {
        let elapsed = match row.finished {
            Some(_) => row.waited_ms,
            None => now.saturating_sub(row.started).saturating_mul(1000),
        };
        let stats = grouped.entry(row.host).or_default();
        stats.0 = stats.0.max(elapsed);
        let window = row
            .finished
            .unwrap_or(now)
            .saturating_sub(now.saturating_sub(3600));
        stats.1 = stats
            .1
            .saturating_add(elapsed.min(window.saturating_mul(1000)));
    }
    let signals = grouped
        .into_iter()
        .filter_map(|(host, (max, total))| {
            let build = build
                .get(&host)
                .map_or(0, |build| build.build_ms.saturating_sub(build.lock_wait_ms));
            (max > TEN_MIN_MS || (build > 0 && total > build)).then(|| {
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
                signal.evidence =
                    json!({"max_wait_ms":max,"hour_wait_ms":total,"hour_build_ms":build});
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
