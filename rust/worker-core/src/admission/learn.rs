//! Learn only from completed runs of the requested class and host class.
use super::{Demand, RunClass};
use crate::hosts::HostClass;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
pub struct CompletedRun {
    pub class: RunClass,
    pub host_class: HostClass,
    pub ended_at: u64,
    pub peak_rss_mb: u64,
    pub cpu_seconds: f64,
    pub wall_s: f64,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct OomRun {
    pub class: RunClass,
    pub host_class: HostClass,
    pub ended_at: u64,
}

pub(crate) fn apply_recent_oom(
    demand: Demand,
    runs: &[OomRun],
    class: RunClass,
    host_class: HostClass,
    now: u64,
) -> Demand {
    if !runs.iter().any(|run| {
        run.class == class
            && run.host_class == host_class
            && now
                .checked_sub(run.ended_at)
                .is_some_and(|age| age < 24 * 3600)
    }) {
        return demand;
    }
    Demand {
        mem_mb: demand.mem_mb.saturating_add(demand.mem_mb.div_ceil(4)),
        cores: demand.cores,
    }
}

/// Nearest-rank p90 over the 50 most recent valid, completed runs.
/// Clamp each learned dimension to between half and twice its registry seed.
pub fn demand(
    seed: Demand,
    runs: &[CompletedRun],
    class: RunClass,
    host: HostClass,
    now: u64,
) -> Demand {
    let mut valid: Vec<_> = runs
        .iter()
        .filter(|run| {
            run.class == class
                && run.host_class == host
                && run.ended_at <= now
                && run.peak_rss_mb > 0
                && run.wall_s.is_finite()
                && run.wall_s > 0.0
                && (run.cpu_seconds / run.wall_s).is_finite()
                && run.cpu_seconds > 0.0
        })
        .collect();
    if valid.len() < 10 || !seed.valid() {
        return seed;
    }
    valid.sort_by_key(|run| std::cmp::Reverse(run.ended_at));
    valid.truncate(50);
    let index = (9 * valid.len()).div_ceil(10) - 1;
    let mut memory: Vec<_> = valid.iter().map(|run| run.peak_rss_mb).collect();
    let mut cores: Vec<_> = valid
        .iter()
        .map(|run| run.cpu_seconds / run.wall_s)
        .collect();
    memory.sort_unstable();
    cores.sort_by(f64::total_cmp);
    Demand {
        mem_mb: memory[index].clamp(seed.mem_mb.div_ceil(2), seed.mem_mb.saturating_mul(2)),
        cores: cores[index].clamp(seed.cores / 2.0, seed.cores * 2.0),
    }
}
