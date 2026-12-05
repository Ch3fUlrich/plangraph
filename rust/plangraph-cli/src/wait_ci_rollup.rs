//! The check rollup of one head: the second source of `wait ci` while its runs cannot be read.
use crate::wait::Outcome;
use serde_json::Value;

/// The job that needs every other job of the tests workflow; its result is the verdict of the run.
pub(crate) const GATE_CHECK: &str = "ci-gate";
const FAILED: [&str; 6] = [
    "failure",
    "cancelled",
    "timed_out",
    "action_required",
    "startup_failure",
    "stale",
];

#[derive(Debug, PartialEq)]
pub enum Rollup {
    Done(Outcome),
    Pending(String),
}

fn name(check: &Value) -> &str {
    check["name"].as_str().unwrap_or("?")
}

/// The verdict of `commits/<sha>/check-runs` (the latest check run per name). It decides only when
/// no check is pending and the gate check exists: before the gate job is created, or when a
/// description edit skipped it, the completed checks do not tell green from red.
pub fn rollup_verdict(value: &Value) -> Result<Rollup, String> {
    let checks = value["check_runs"]
        .as_array()
        .ok_or("check rollup has no check_runs")?;
    if value["total_count"].as_u64() != Some(checks.len() as u64) {
        return Err("incomplete check rollup".into());
    }
    let pending: Vec<&str> = checks
        .iter()
        .filter(|check| check["status"] != "completed")
        .map(name)
        .collect();
    if !pending.is_empty() {
        return Ok(Rollup::Pending(format!(
            "{} of {} checks pending: {}",
            pending.len(),
            checks.len(),
            pending.join(", ")
        )));
    }
    let Some(gate) = checks.iter().find(|check| check["name"] == GATE_CHECK) else {
        return Ok(Rollup::Pending(format!("no {GATE_CHECK} check yet")));
    };
    let failed: Vec<&str> = checks
        .iter()
        .filter(|check| {
            check["conclusion"]
                .as_str()
                .is_some_and(|c| FAILED.contains(&c))
        })
        .map(name)
        .collect();
    if !failed.is_empty() {
        return Ok(Rollup::Done(Outcome::Red {
            detail: format!("rollup: checks failed: {}", failed.join(", ")),
        }));
    }
    match gate["conclusion"].as_str().unwrap_or("") {
        "success" => Ok(Rollup::Done(Outcome::Green {
            detail: format!(
                "rollup: {} checks completed, {GATE_CHECK} success",
                checks.len()
            ),
        })),
        other => Ok(Rollup::Pending(format!(
            "{GATE_CHECK} {other}: the rollup cannot decide"
        ))),
    }
}
