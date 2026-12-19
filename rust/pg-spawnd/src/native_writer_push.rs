//! Publication of an accepted head and recovery after a host Cargo refusal.
use super::{push_failure, stage, Driver};
use serde_json::{json, Value};

/// Identify refusals that the host can resolve without changing the accepted head.
pub(super) fn cargo_refusal(failure: &str) -> bool {
    failure.starts_with("cargo push preflight:")
        || failure.lines().map(str::trim_start).any(|line| {
            line.starts_with("cargo_target_cap:")
                || line
                    .split_once(
                        "cargo lease unavailable: OSError: [Errno 30] Read-only file system:",
                    )
                    .is_some_and(|(prefix, path)| {
                        matches!(prefix, "" | "pg-policy build: ")
                            && path
                                .trim_end_matches(['\'', '"'])
                                .ends_with("/cargo-target.plangraph-lock")
                    })
        })
}

/// Require a genuine ACCEPT for this head or a bounded check-fix descendant.
fn accepted_review(record: &Value, head: &str) -> bool {
    if let Some(deferred_head) = super::review_record::deferred_head(record) {
        return deferred_head == head
            && record["writer_checks_only"]["head"] == head
            && record["writer_checks_only"]["accepted_at"].is_number()
            && record["fast_checks"]["head"] == head
            && record["fast_checks"]["status"] == "passed";
    }
    let review = &record["review"];
    if record["review_status"] == super::REVIEW_DEFERRED {
        return record["review_deferred_head"].is_null()
            && record["review_deferred"].is_null()
            && record["writer_checks_only"].is_null()
            && review["verdict"] == "ACCEPT"
            && review["head"] == head
            && legacy_head_acceptance(record, head);
    }
    review["verdict"] == "ACCEPT"
        && review["head"].is_string()
        && (review["head"] == head
            || (record["accepted_check_fix"]["head"] == head
                && record["accepted_check_fix"]["reviewed_head"] == review["head"]))
}

/// Bind the latest legacy seat acceptance to the admitted session, worktree and passed checks.
fn legacy_head_acceptance(record: &Value, head: &str) -> bool {
    let Some(row) = record["reviews"]
        .as_array()
        .and_then(|reviews| reviews.iter().rev().find(|row| row["head"] == head))
    else {
        return false;
    };
    let acceptance = &row["head_acceptance"];
    row["head"] == head
        && row["verdict"] == "ACCEPT"
        && acceptance["head"] == head
        && acceptance["fast_checks"]["head"] == head
        && acceptance["fast_checks"]["status"] == "passed"
        && ["cwd", "session_id"].iter().all(|key| {
            record[key]
                .as_str()
                .is_some_and(|value| !value.is_empty() && acceptance["writer"][key] == value)
        })
        && acceptance["seat_runs"].as_array().is_some_and(|seats| {
            !seats.is_empty()
                && seats.iter().all(|seat| {
                    seat.as_str()
                        .is_some_and(pg_worker_core::run::record::valid_run_id)
                })
        })
}

/// Retire the previous review's push intent while keeping the admitted lane.
pub(super) fn retire_intent(record: &mut Value) {
    if let Some(target) = crate::native_writer_host::admitted_push_ref(record) {
        record["admitted_push_ref"] = json!(target);
    }
    let generation = record["push_publication_generation"].as_u64().unwrap_or(0);
    record["push_publication_generation"] = json!(generation.wrapping_add(1));
    let fields = record.as_object_mut().expect("native writer record");
    for field in [
        "push_pending",
        "push_publication_request",
        "push_publication",
    ] {
        fields.remove(field);
    }
}

/// Publish the already accepted head and record the outcome of the push stage.
pub(super) fn accepted(
    driver: &mut impl Driver,
    record: &mut Value,
    head: &str,
) -> Result<(), String> {
    super::timing::require_committed_worktree(driver).map_err(|(_, reason)| reason)?;
    if !accepted_review(record, head) || !driver.stamped(head) {
        return Err(format!(
            "push requires ACCEPT and the green stamp for {head}"
        ));
    }
    let retry = record["push_pending"] == head;
    let prior = &record["push_publication_request"];
    let can_bind = record["push_publication"].is_null()
        || (prior["head"] == head && prior["may_bind"] == true);
    record["push_publication_request"] = json!({
        "head":head, "may_bind":!retry || can_bind, "retry":retry,
    });
    record["push_pending"] = json!(head);
    driver.save(record)?;
    let started = stage::now();
    let deferred_head = super::review_record::deferred_head(record);
    let legacy_deferred =
        deferred_head.is_none() && record["review_status"] == super::REVIEW_DEFERRED;
    let awaiting_review =
        deferred_head == Some(head) && super::review_record::exhausted_verdicts(record);
    let pushed = if awaiting_review {
        driver.push_for_review(head)
    } else {
        driver.push(head)
    };
    if !matches!(pushed, Ok(None)) {
        stage::record(record, "push", head, started);
    }
    let pushed = pushed?;
    if pushed.is_some() && legacy_deferred {
        super::review_record::clear_deferred_route(record);
    }
    record["pushed"] = json!(pushed);
    let fields = record.as_object_mut().unwrap();
    fields.remove("push_pending");
    fields.remove("push_publication_request");
    record["status_line"] = json!(if awaiting_review { "DEFERRED" } else { "DONE" });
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
        if record["writer_checks_only"]["head"] == head && record["status_line"] != "DEFERRED" {
            return Err(super::review_record::unseated_exit(record));
        }
        Ok(0)
    })())
}
