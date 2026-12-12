use super::config::{Check, RUNNER_PERIOD};
use super::finding::{Severity, Signal};
use super::probe::Probe;
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path};

mod alpha;
mod cargo_queue;
#[cfg(test)]
mod cargo_queue_tests;
mod feeder;
#[cfg(test)]
mod feeder_tests;
pub(super) mod friction;
pub(crate) mod ready;
mod retirement;
pub(super) use alpha::ID as ALPHA_ID;

pub(super) const CHECK_IDS: &[&str] = &[
    "feeder.error",
    "oversight.stale",
    friction::ID,
    ready::ID,
    cargo_queue::ID,
    alpha::ID,
    retirement::ID,
];
#[cfg(test)]
pub(super) const META_IDS: &[&str] = &["oversight.blind"];

const HEARTBEAT_MAX_AGE: i64 = 3 * RUNNER_PERIOD;

pub(super) fn heartbeat_is_stale(age: Option<i64>) -> bool {
    age.is_none_or(|age| !(0..=HEARTBEAT_MAX_AGE).contains(&age))
}

pub(super) struct Context<'a> {
    pub check: &'a Check,
    pub probe: &'a dyn Probe,
    pub env: &'a BTreeMap<String, String>,
    pub home: &'a Path,
    pub prior: Value,
    pub now: i64,
    pub heartbeat_age: Option<i64>,
}

pub(super) struct Observation {
    pub signals: Vec<Signal>,
    pub data: Value,
    pub complete: bool,
    pub blind: Option<String>,
}

pub(super) fn evaluate(ctx: &Context<'_>) -> Result<Observation, String> {
    match ctx.check.id.as_str() {
        friction::ID => friction::evaluate(ctx),
        ready::ID => ready::evaluate(ctx),
        cargo_queue::ID => cargo_queue::evaluate(ctx),
        alpha::ID => alpha::evaluate(ctx),
        retirement::ID => retirement::evaluate(ctx),
        "feeder.error" => feeder::evaluate(ctx),
        "oversight.stale" => Ok(stale(ctx.heartbeat_age)),
        id => Err(format!("{id} has no evaluator")),
    }
}

fn stale(age: Option<i64>) -> Observation {
    let signal = heartbeat_is_stale(age).then(|| {
        let summary = age.map_or_else(
            || "runner heartbeat is missing".into(),
            |age| format!("runner heartbeat age is {age}s"),
        );
        let mut signal = Signal::new("", Severity::Warn, &summary);
        signal.evidence = json!({"age_seconds": age, "max_age_seconds": HEARTBEAT_MAX_AGE});
        signal
    });
    Observation {
        signals: signal.into_iter().collect(),
        data: Value::Null,
        complete: true,
        blind: None,
    }
}
