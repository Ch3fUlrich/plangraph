use super::{choose, Candidate, Choice, Policy};
use crate::fleet_series::{Rss, Sample};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Pressure measurements supplied with an evaluated candidate.
#[derive(Debug, Serialize)]
pub struct PressureReading<'a> {
    pub sampled_at: u64,
    pub mem_available_mb: Option<u64>,
    pub swap_used_mb: Option<u64>,
    pub psi_mem_avg10: Option<f64>,
    pub top_rss: &'a [Rss],
}

impl<'a> From<&'a Sample> for PressureReading<'a> {
    fn from(sample: &'a Sample) -> Self {
        Self {
            sampled_at: sample.ts,
            mem_available_mb: sample.mem_avail_mb,
            swap_used_mb: sample.swap_used_mb,
            psi_mem_avg10: sample
                .psi_mem_avg10
                .filter(|value| value.is_finite() && *value >= 0.0),
            top_rss: &sample.top_rss,
        }
    }
}

/// The normal placement result and the pressure readings behind it, keyed by candidate host.
#[derive(Debug)]
pub struct PlacementReport<'a> {
    pub now: u64,
    pub decision: Choice,
    pub inputs: BTreeMap<&'a str, Option<PressureReading<'a>>>,
}

/// Observe the normal chooser using only the frozen inputs passed to it.
pub fn choose_with_pressure<'a>(
    hosts: &'a [Candidate],
    policy: &Policy,
    now: u64,
) -> PlacementReport<'a> {
    let decision = choose(hosts, policy, now);
    let inputs = hosts
        .iter()
        .map(|host| {
            let reading = host
                .sample
                .as_ref()
                .filter(|sample| sample.host == host.id)
                .map(PressureReading::from);
            (host.id.as_str(), reading)
        })
        .collect();
    PlacementReport {
        now,
        decision,
        inputs,
    }
}

impl PlacementReport<'_> {
    /// Render the decision-log row for the caller's run class.
    pub fn log_row(&self, class: &str) -> Value {
        #[derive(Serialize)]
        struct Decision<'a> {
            #[serde(flatten)]
            choice: &'a Choice,
            inputs: BTreeMap<&'a str, String>,
        }

        let decision = Decision {
            choice: &self.decision,
            inputs: self
                .inputs
                .iter()
                .map(|(&host, reading)| {
                    let text = reading
                        .as_ref()
                        .map_or_else(|| "top_rss=null".into(), pressure_log_input);
                    (host, text)
                })
                .collect(),
        };
        json!({"now":self.now, "class":class, "decision":decision})
    }
}

fn pressure_log_input(reading: &PressureReading<'_>) -> String {
    fn counter(value: Option<impl ToString>) -> String {
        value.map_or_else(|| "?".into(), |value| value.to_string())
    }

    // RSS comes last so readers can split counters without splitting process names.
    format!(
        "sampled_at={} mem_available_mb={} swap_used_mb={} psi_mem_avg10={} top_rss={}",
        reading.sampled_at,
        counter(reading.mem_available_mb),
        counter(reading.swap_used_mb),
        counter(reading.psi_mem_avg10),
        json!(reading.top_rss),
    )
}
