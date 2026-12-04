use super::Capabilities;
use crate::fleet_series::Rss;
use serde::{Deserialize, Serialize};

pub(crate) const MAX_AGE_S: u64 = crate::host_readiness::MAX_AGE_SECS;

pub(crate) fn age(now: u64, ts: u64, name: &str) -> Result<(), String> {
    let elapsed = now
        .checked_sub(ts)
        .ok_or_else(|| format!("unknown: future {name}"))?;
    if elapsed > MAX_AGE_S {
        return Err(format!("unknown: {name} {elapsed} s old"));
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct HostReading {
    pub host: String,
    #[serde(default)]
    pub host_class: crate::hosts::HostClass,
    pub ts: u64,
    pub reachable: bool,
    pub placement_open: bool,
    #[serde(default)]
    pub controller: bool,
    #[serde(default)]
    pub placement_fallback: bool,
    pub mem_total_mb: Option<u64>,
    pub mem_available_mb: Option<u64>,
    pub mem_floor_mb: u64,
    pub cpus: Option<usize>,
    pub load1: Option<f64>,
    pub load5: Option<f64>,
    pub swap_used_mb: Option<u64>,
    #[serde(default)]
    pub swap_total_mb: Option<u64>,
    pub swap_in_pages_per_s: Option<f64>,
    pub psi_mem_avg10: Option<f64>,
    pub psi_cpu_avg10: Option<f64>,
    pub work_free_bytes: Option<u64>,
    pub cargo_free_bytes: Option<u64>,
    pub cargo_slots_free: Option<usize>,
    #[serde(default)]
    pub top_rss: Option<Vec<Rss>>,
    pub capabilities: Option<Capabilities>,
}

pub(crate) fn nonnegative(value: Option<f64>, name: &str) -> Result<f64, String> {
    value
        .filter(|v| v.is_finite() && *v >= 0.0)
        .ok_or_else(|| format!("unknown: {name}"))
}

impl HostReading {
    /// One line of the readings a placement decision rests on, for the decision log.
    pub(crate) fn inputs(&self) -> String {
        let gib = |bytes: Option<u64>| bytes.map_or("?".into(), |b| (b >> 30).to_string());
        let mb = |value: Option<u64>| value.map_or("?".into(), |m| m.to_string());
        let metric = |value: Option<f64>| {
            value
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map_or("?".into(), |v| v.to_string())
        };
        let load = match (self.load1, self.cpus) {
            (Some(load), Some(cpus)) if cpus > 0 => format!("{:.2}", load / cpus as f64),
            _ => "?".into(),
        };
        // The report parser splits the RSS list off at this marker; process names may hold spaces.
        let rss = self.top_rss.as_ref().map_or_else(
            || "null".into(),
            |rss| serde_json::to_string(rss).unwrap_or_else(|_| "null".into()),
        );
        format!(
            "mem_available_mb={} load_per_core={load} work_free_gb={} cargo_free_gb={} \
             mem_total_mb={} swap_total_mb={} swap_used_mb={} swap_in_pages_per_s={} \
             psi_mem_avg10={} top_rss={rss}",
            mb(self.mem_available_mb),
            gib(self.work_free_bytes),
            gib(self.cargo_free_bytes),
            mb(self.mem_total_mb),
            mb(self.swap_total_mb),
            mb(self.swap_used_mb),
            metric(self.swap_in_pages_per_s),
            metric(self.psi_mem_avg10),
        )
    }
}
