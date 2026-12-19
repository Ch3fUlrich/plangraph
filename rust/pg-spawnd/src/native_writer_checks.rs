//! Writer fast checks preserve the tested head while database or build capacity is busy.
use super::{
    infra_cause, stage, wait, Driver, FAST_CHECKS_BUSY, FAST_CHECK_BUSY_TRIES, HOST_BUSY,
    INFRA_RERUNS, STOPPED,
};
use serde_json::{json, Value};

/// Run the exact-head affected checks after review and retain the full failure output for repairs.
pub(super) fn run_checked_head(
    driver: &mut impl Driver,
    record: &mut Value,
    head: &str,
) -> Result<Result<(), String>, (i32, String)> {
    // Restore the previous red list from older run records before replacing their output.
    if record["previous_fast_check_failures"].is_null() {
        record["previous_fast_check_failures"] = json!(named_fast_check_failures(
            record["fast_checks"]["output"].as_str().unwrap_or_default()
        ));
    }
    record["fast_checks"] = json!({"head":head, "status":"running"});
    driver.save(record).map_err(|e| (6, e))?;
    let started = stage::now();
    let checked = fast_checks_through_infra(driver, record, head);
    let stamp_failure = (matches!(&checked, Ok(Ok(()))) && !driver.stamped(head))
        .then(|| format!("fast checks exited successfully without a green stamp for {head}"));
    stage::record(record, "fast_checks", head, started);
    let checked = checked?;
    let failure = checked.as_ref().err().or(stamp_failure.as_ref());
    record["previous_fast_check_failures"] = json!(named_fast_check_failures(
        failure.map_or("", String::as_str)
    ));
    record["fast_checks"] = match failure {
        None => json!({"head":head, "status":"passed"}),
        Some(failure) => json!({"head":head, "status":"failed", "output":failure}),
    };
    if failure.is_none()
        && record["review_base"]["head"] == head
        && record["review_base"]["upstream_floor"].is_string()
    {
        record["fast_checks"]["review_base"] = record["review_base"].clone();
    }
    driver.save(record).map_err(|e| (6, e))?;
    if let Some(failure) = stamp_failure {
        return Err((7, failure));
    }
    Ok(checked)
}

/// Recover the gate's distinct named failures from its final report, for the next check host.
pub(super) fn named_fast_check_failures(output: &str) -> std::collections::BTreeSet<&str> {
    output
        .rsplit_once("fast-checks red tests:\n")
        .map(|(_, rows)| {
            rows.lines()
                .take_while(|row| {
                    row.starts_with("pytest ")
                        || row.starts_with("rust ")
                        || row.starts_with("pytest-timeout ")
                })
                .filter(|row| !row.starts_with("pytest-timeout ") && row.len() <= 512)
                .collect()
        })
        .unwrap_or_default()
}
/// Fast checks on `head`, rerun on the same head with backoff while they fail only on an
/// infrastructure refusal; no writer turn runs in between.
fn fast_checks_through_infra(
    driver: &mut impl Driver,
    record: &mut Value,
    head: &str,
) -> Result<Result<(), String>, (i32, String)> {
    if record["fast_check_placements"][head].is_null() {
        if let Some(decision) = driver.place_fast_checks(record) {
            record["fast_check_placements"][head] = decision;
            driver.save(record).map_err(|error| (6, error))?;
        }
    }
    let mut placement = record["fast_check_placements"][head].clone();
    let mut attempt = 0;
    let mut busy_runs = 0_u32;
    loop {
        let waiting = if record["capacity_wait"]["phase"] == "fast-checks" {
            // Keep the wait history for a failed retry while reporting active checks as occupied.
            let waiting = record.as_object_mut().unwrap().remove("capacity_wait");
            stage::writer_place(record);
            record["fast_checks"] = json!({"head":head,"status":"running"});
            driver.save(record).map_err(|e| (6, e))?;
            waiting
        } else {
            None
        };
        let result = driver.fast_checks_at(head, &placement);
        if let Some(waiting) = waiting {
            record["capacity_wait"] = waiting;
        }
        if let Some(waits) = driver.cargo_check_waits() {
            record["cargo_check_waits"] = waits;
        }
        let Err(failure) = result else {
            wait::clear(driver, record).map_err(wait::driver_error)?;
            return Ok(Ok(()));
        };
        if failure == STOPPED {
            return Err((10, STOPPED.into()));
        }
        if failure
            .strip_prefix(HOST_BUSY)
            .is_some_and(|body| body.starts_with(':'))
        {
            if let Some(busy_host) = placement["host"]
                .as_str()
                .filter(|_| placement["host_busy_retry_from"].is_null())
            {
                if let Some(mut replacement) = driver.replace_fast_check_host(record, busy_host) {
                    replacement["host_busy_retry_from"] = json!(busy_host);
                    placement = replacement;
                    record["fast_check_placements"][head] = placement.clone();
                    driver.save(record).map_err(|error| (6, error))?;
                    continue;
                }
            }
            if wait::park(driver, record, "fast-checks", &failure).map_err(wait::driver_error)? {
                continue;
            }
            record["fast_checks"] =
                json!({"head":head, "status":"unavailable", "cause":HOST_BUSY, "output":failure});
            return Err((4, failure));
        }
        let wait_reason = if failure.starts_with(FAST_CHECKS_BUSY) {
            // Older workers can still return a busy outcome. Retry the same head
            // on the writer's host, where checks can allocate an isolated target.
            let no_slot = failure.contains("none is reserved for checks; nothing to wait for");
            let waited = failure.contains(&format!("nothing checked; no receipt for {head}"));
            if let Some(remote) = placement["remote"].as_str().filter(|_| no_slot || waited) {
                placement = json!({
                    "host": record["host"].as_str().unwrap_or("local"),
                    "remote": null,
                    "reason": if no_slot {
                        "remote pool has no dedicated check slot"
                    } else {
                        "remote check slot wait expired"
                    },
                    "fallback_from": remote,
                    "host_busy_retry_from": placement["host_busy_retry_from"],
                });
                record["fast_check_placements"][head] = placement.clone();
                driver.save(record).map_err(|error| (6, error))?;
                continue;
            }
            busy_runs = busy_runs.saturating_add(1);
            record["fast_checks"] = json!({"head":head, "status":"busy", "output":failure});
            if wait::park(driver, record, "fast-checks", &failure).map_err(wait::driver_error)? {
                continue;
            }
            if busy_runs >= FAST_CHECK_BUSY_TRIES {
                if record["capacity_wait"].is_object() {
                    wait::clear(driver, record).map_err(wait::driver_error)?;
                } else {
                    driver.save(record).map_err(|e| (6, e))?;
                }
                return Err((7, failure));
            }
            Some(failure.as_str())
        } else {
            if wait::check_capacity(&failure)
                && wait::park(driver, record, "fast-checks", &failure)
                    .map_err(wait::driver_error)?
            {
                continue;
            }
            let Some(cause) = infra_cause(&failure) else {
                wait::clear(driver, record).map_err(wait::driver_error)?;
                return Ok(Err(failure));
            };
            if attempt >= INFRA_RERUNS {
                record["fast_checks"] =
                    json!({"head":head, "status":"unavailable", "cause":cause, "output":failure});
                return Err((
                    4,
                    format!(
                        "gate_unavailable: {cause} on {head} after {attempt} reruns: {failure}"
                    ),
                ));
            }
            (cause != "disk_low").then_some(cause)
        };
        attempt += 1;
        record["fast_check_infra_reruns"] =
            json!(record["fast_check_infra_reruns"].as_u64().unwrap_or(0) + 1);
        if let Some(reason) = wait_reason {
            record["capacity_wait"] = json!({
                "phase":"fast-checks", "reason":reason, "host":placement["host"],
                "since":pg_worker_core::run::finalize::now(), "attempt":attempt,
            });
            stage::writer_place(record);
            driver.save(record).map_err(|e| (6, e))?;
        }
        driver.infra_wait(attempt);
    }
}
