//! Persist capacity waits on the writer run, with neither a terminal result nor a writer place.
use super::Driver;
use serde_json::{json, Value};

/// A positive result means a production supervisor parked and can retry the same operation.
pub(crate) fn park(
    driver: &mut impl Driver,
    record: &mut Value,
    phase: &str,
    reason: &str,
) -> Result<bool, String> {
    if !driver.supports_capacity_wait() {
        return Ok(false);
    }
    let prior = &record["capacity_wait"];
    let (since, attempt) = if prior["phase"] == phase {
        (
            prior["since"]
                .as_f64()
                .unwrap_or_else(pg_worker_core::run::finalize::now),
            prior["attempt"].as_u64().unwrap_or(0).saturating_add(1),
        )
    } else {
        (pg_worker_core::run::finalize::now(), 1)
    };
    // The owner process is still live and cancellable while its writer place is free.
    record["status"] = json!("running");
    record["capacity_wait"] = json!({"phase":phase, "reason":pg_worker_core::redact::redacted_tail(reason, 4, 4096), "since":since, "attempt":attempt});
    super::stage::writer_place(record);
    driver.end_cargo_target(false);
    driver.save(record)?;
    driver.capacity_wait(attempt.min(u64::from(u32::MAX)) as u32)?;
    Ok(true)
}

/// End a capacity wait as soon as that operation gets a definitive response.
pub(crate) fn clear(driver: &mut impl Driver, record: &mut Value) -> Result<(), String> {
    if let Some(wait) = record
        .as_object_mut()
        .and_then(|row| row.remove("capacity_wait"))
    {
        record["last_capacity_wait"] = wait;
        record["last_capacity_wait"]["ended"] = json!(pg_worker_core::run::finalize::now());
        record["status"] = json!("running");
        super::stage::writer_place(record);
        driver.save(record)?;
    }
    Ok(())
}

/// A check result with these markers never reached the affected tests.
pub(crate) fn check_capacity(error: &str) -> bool {
    error.starts_with(super::FAST_CHECKS_BUSY)
        || error.starts_with(&format!("{}:", super::HOST_BUSY))
        || super::infra_cause(error).is_some()
        || cargo_capacity(error)
}

/// A target held by an older process is a wait. Other target errors are permanent.
pub(crate) fn cargo_capacity(error: &str) -> bool {
    error.contains("the run's cargo target is held by another process")
        || error.contains("cargo_lease_timeout")
        || error.starts_with("disk_low: need ")
}

/// Only the seat selection and admission failures can be retried without a review round.
fn review_capacity(reason: &str) -> bool {
    reason.starts_with("review_running:")
        || reason.contains("two distinct review families unavailable")
        || reason.contains("seat_fallback_unavailable:")
        || reason.contains("seat_queue_timeout:")
        || reason.contains("seat_leg_limited:")
}

/// A review that is running or waiting for seat capacity is re-read at the same head.
pub(crate) fn review(
    driver: &mut impl Driver,
    record: &mut Value,
    head: &str,
    previous: Option<&Value>,
    defer_is_wait: bool,
    mut verify: impl FnMut() -> Result<(), String>,
) -> Result<Value, String> {
    retry(driver, record, "review", review_capacity, |driver| {
        verify()?;
        let result = driver.review(head, previous)?;
        if result["status"] == "review_running" && driver.supports_capacity_wait() {
            return Err("review_running: review has no final receipt".into());
        }
        if defer_is_wait && result["status"] == super::REVIEW_DEFERRED {
            return Err("review_running: review route has no admitted seat".into());
        }
        let weak = !matches!(
            result["verdict"].as_str(),
            Some("ACCEPT" | "REQUEST_CHANGES")
        );
        if let Some(reason) = result["reason"]
            .as_str()
            .filter(|reason| weak && driver.supports_capacity_wait() && review_capacity(reason))
        {
            return Err(pg_worker_core::redact::redact(reason));
        }
        Ok(result)
    })
}

/// Execute a stage again only for an attributed capacity condition.
pub(crate) fn retry<D: Driver, T>(
    driver: &mut D,
    record: &mut Value,
    phase: &str,
    queued: impl Fn(&str) -> bool,
    mut operation: impl FnMut(&mut D) -> Result<T, String>,
) -> Result<T, String> {
    loop {
        let result = operation(driver);
        let parked = match &result {
            Err(reason) if queued(reason) => park(driver, record, phase, reason)?,
            _ => false,
        };
        if parked {
            continue;
        }
        clear(driver, record)?;
        return result;
    }
}

/// A cooperative writer stop remains distinct from a bookkeeping error.
pub(crate) fn driver_error(error: String) -> (i32, String) {
    (if error == super::STOPPED { 10 } else { 6 }, error)
}
