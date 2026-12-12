//! Publication of an accepted head and recovery after a host Cargo refusal.
use super::{push_failure, stage, Driver};
use serde_json::{json, Value};

/// Identify refusals that the host can resolve without changing the accepted head.
pub(super) fn cargo_refusal(failure: &str) -> bool {
    failure.starts_with("cargo push preflight:")
        || failure
            .lines()
            .any(|line| line.trim_start().starts_with("cargo_target_cap:"))
}

/// Require a genuine ACCEPT for this head or a bounded check-fix descendant.
fn accepted_review(record: &Value, head: &str) -> bool {
    let review = &record["review"];
    review["verdict"] == "ACCEPT"
        && review["head"].is_string()
        && (review["head"] == head
            || (record["accepted_check_fix"]["head"] == head
                && record["accepted_check_fix"]["reviewed_head"] == review["head"]))
}

/// Publish the already accepted head and record the outcome of the push stage.
pub(super) fn accepted(
    driver: &mut impl Driver,
    record: &mut Value,
    head: &str,
) -> Result<(), String> {
    if !accepted_review(record, head) || !driver.stamped(head) {
        return Err(format!(
            "push requires ACCEPT and the green stamp for {head}"
        ));
    }
    let started = stage::now();
    let pushed = driver.push(head);
    if !matches!(pushed, Ok(None)) {
        stage::record(record, "push", head, started);
    }
    record["pushed"] = json!(pushed?);
    record.as_object_mut().unwrap().remove("push_pending");
    record["status_line"] = json!("DONE");
    Ok(())
}

/// Resume publication only when the queued head still has its review and gate evidence.
pub(super) fn retry(
    driver: &mut impl Driver,
    record: &mut Value,
) -> Option<Result<i32, (i32, String)>> {
    let head = record["push_pending"].as_str()?.to_owned();
    Some((|| {
        if !accepted_review(record, &head)
            || driver.head().map_err(|e| (7, e))? != head
            || !driver.stamped(&head)
        {
            return Err((
                7,
                format!("push retry requires accepted HEAD and its green stamp: {head}"),
            ));
        }
        if !driver.pending_steer(record).map_err(|e| (7, e))?.is_empty() {
            return Err((7, "push retry blocked by pending parent steer".into()));
        }
        let started = stage::now();
        let gates = driver.gates();
        stage::record(record, "final_gates", &head, started);
        gates.map_err(|error| (7, error))?;
        if driver.head().map_err(|error| (7, error))? != head {
            return Err((7, "HEAD changed during publication gates".into()));
        }
        record["final_head"] = json!(head);
        if let Err(failure) = accepted(driver, record, &head) {
            push_failure(record, &head, &failure);
            return Err((7, format!("push deferred on {head}: {failure}")));
        }
        Ok(0)
    })())
}
