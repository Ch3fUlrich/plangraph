//! Check the head before review and distinguish gate unavailability from a change failure.
use super::{stage, Driver};
use serde_json::{json, Value};

/// Recognize legacy adapter and current Cargo lint deadlines at the pre-review boundary.
fn pre_review_timeout(failure: &str) -> bool {
    matches!(
        failure,
        "route adapter timed out" | "check_new_code_lang.py: build pg-policy: command timed out"
    ) || failure
        .strip_prefix("cargo ")
        .and_then(|command| command.rsplit_once(" timed out after "))
        .is_some_and(|(args, duration)| {
            matches!(args.split_ascii_whitespace().next(), Some("fmt" | "clippy"))
                && duration
                    .strip_suffix(" seconds")
                    .is_some_and(|seconds| seconds.parse::<u64>().is_ok())
        })
}

/// Record the same gate result both before review and after an accepted-head steer.
pub(super) fn final_gates(
    driver: &mut impl Driver,
    record: &mut Value,
    base: &str,
    head: &str,
) -> Result<(), (i32, String)> {
    let started = stage::now();
    let gates = super::wait::retry(
        driver,
        record,
        "pre-review-checks",
        super::wait::check_capacity,
        |driver| driver.pre_review_gates(),
    );
    stage::record(record, "final_gates", head, started);
    gates
        .and_then(|()| {
            if driver.head()? == head {
                Ok(())
            } else {
                Err("HEAD changed during final gates".into())
            }
        })
        .map_err(|failure| {
            record["pre_review_gate_failure"] = json!({"head":head, "output":failure});
            record["head_gate"] = pg_spawnd::head_gate::diagnostic(base, head, false, &failure);
            if pre_review_timeout(&failure) {
                record["pre_review_gate_failure"]["status"] = json!("unavailable");
                (
                    4,
                    format!("gate_unavailable: pre-review timeout on {head}: {failure}"),
                )
            } else {
                (7, failure)
            }
        })
}
