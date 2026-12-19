//! Number native fix turns in the executing host's batch ledger.
use super::Driver;
use crate::{placement::Args, round_progress};
use serde_json::{json, Value};
use std::path::Path;

/// Admit the native run before its first turn and keep the ledger lock until it is saved.
pub(crate) fn admit(
    state: &Path,
    request: &Value,
    record: &mut Value,
) -> Result<round_progress::Admission, String> {
    let mut card = request["card"].clone();
    if card["item_key"].is_null() {
        if let Some(item) = card["item_keys"][0]
            .as_str()
            .or(record["item_key"].as_str())
        {
            card["item_key"] = json!(item);
        }
    }
    if card["batch_key"].is_null() && card["item_key"].is_string() {
        card["batch_key"] = card["item_key"].clone();
    }
    let args: Args = json!({"role":"implement","card":card,"prompt":request["prompt"]})
        .as_object()
        .unwrap()
        .clone();
    let admission = round_progress::admit(state, &args).map_err(|error| {
        round_progress::record_refusal(
            state,
            record["host"].as_str().unwrap_or("unknown"),
            &args,
            error,
        )
        .map(|refusal| {
            refusal["error"]
                .as_str()
                .unwrap_or("round admission refused")
                .to_owned()
        })
        .unwrap_or_else(|error| error.into_error_data().message.to_string())
    })?;
    if admission.fields["batch_key"].is_string() {
        record["round_pr"] = card["pr"].clone();
        record["role"] = json!("implement");
        record["item_key"] = admission.fields["round_item_key"].clone();
        record
            .as_object_mut()
            .unwrap()
            .extend(admission.fields.as_object().unwrap().clone());
    }
    Ok(admission)
}

/// A pre-ledger run can still finish with its original local progress record.
pub(crate) fn tracked(record: &Value) -> bool {
    record["batch_key"].is_string() && record["round_item_key"].is_string()
}

/// Last allocated batch round, including fixes made in this session.
fn last_number(record: &Value) -> u64 {
    record["native_fix_rounds"]
        .as_array()
        .and_then(|rounds| rounds.last())
        .and_then(|round| round["writer_round"].as_u64())
        .or_else(|| record["writer_round"].as_u64())
        .or_else(|| record["previous_writer_round"].as_u64())
        .unwrap_or(0)
}

/// Check the batch ceiling before starting another turn.
pub(super) fn at_cap(record: &Value) -> bool {
    last_number(record) >= round_progress::MAX_ROUNDS
}

/// A saved session cannot bypass its ledger stop through an explicit resume.
pub(crate) fn resume_stop(record: &Value) -> Option<&str> {
    if !tracked(record) {
        return None;
    }
    record["round_stop"]
        .as_str()
        .or_else(|| at_cap(record).then_some("round_cap"))
}

/// Record the failing observation before starting its fix and queue the shared replan on a stop.
pub(crate) fn observe(
    driver: &mut impl Driver,
    record: &mut Value,
    head: &str,
    cause: &str,
    blockers: u64,
    output: &str,
) -> Result<Option<&'static str>, String> {
    if !tracked(record) {
        return Ok(None);
    }
    let latest = record["native_fix_rounds"]
        .as_array()
        .and_then(|rounds| rounds.last());
    let duplicate =
        latest.is_some_and(|round| round["head"] == head && round["round_cause"] == cause);
    let number = if latest.is_none() {
        record["writer_round"]
            .as_u64()
            .unwrap_or_else(|| last_number(record) + 1)
    } else {
        last_number(record) + 1
    };
    if !duplicate && number <= round_progress::MAX_ROUNDS {
        let review = cause == "review_finding";
        let findings = review.then(|| {
            output
                .lines()
                .filter(|line| crate::pre_review::finding_description(line).is_some())
                .map(pg_worker_core::redact::redact)
                .collect::<Vec<_>>()
        });
        let round = json!({"writer_round":number, "head":head, "round_cause":cause,
            "round_failing_checks":if cause == "review_finding" { 0 } else { blockers },
            "round_blockers":blockers,
            "round_high_files":review.then(|| round_progress::high_files(output)),
            "round_findings":findings,
            "round_output":pg_worker_core::redact::redacted_tail(output, 200, 24_000)});
        record
            .as_object_mut()
            .unwrap()
            .entry("native_fix_rounds")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or("invalid native round ledger")?
            .push(round);
    }
    let counts = record["previous_confirmed_blockers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .chain(
            record["native_fix_rounds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|entry| entry["round_blockers"].as_u64()),
        )
        .collect::<Vec<_>>();
    let since = record["round_progress_since"].as_u64().unwrap_or(0) as usize;
    let churn = cause == "review_finding"
        && round_progress::high_file_churn(
            record["previous_review_high_files"]
                .as_array()
                .into_iter()
                .flatten()
                .cloned()
                .chain(
                    record["native_fix_rounds"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(review_high_files),
                )
                .skip(since),
        );
    let stop = churn
        .then_some(round_progress::HIGH_FILE_CHURN)
        .or_else(|| {
            round_progress::stop_reason_since(
                &counts,
                last_number(record).saturating_add(1),
                record["narrow_fix"] == true,
                since,
            )
        });
    driver.save(record)?;
    if let Some(reason) = stop {
        if let Some(state) = driver.round_state() {
            queue(state, record, reason)?;
            record["replan"] = json!("queued");
        }
        record["round_stop"] = json!(reason);
        driver.save(record)?;
    }
    Ok(stop)
}

/// Use the original HIGH paths when available, with a fallback for older ledgers.
pub(crate) fn review_high_files(round: &Value) -> Value {
    if round["round_cause"] != "review_finding" {
        return Value::Null;
    }
    if round["round_high_files"].is_array() {
        return round["round_high_files"].clone();
    }
    round_progress::high_files(round["round_output"].as_str().unwrap_or_default())
}

/// Use the existing PR stall and PR-less return jobs for a native round stop.
fn queue(state: &Path, record: &Value, reason: &str) -> Result<(), String> {
    let batch = record["batch_key"]
        .as_str()
        .ok_or("missing batch key for replan")?;
    let item = record["round_item_key"]
        .as_str()
        .ok_or("missing item key for replan")?;
    let result = match record["round_pr"].as_str() {
        Some(pr) if matches!(reason, "round_cap" | round_progress::HIGH_FILE_CHURN) => {
            crate::round_replan::enqueue(state, batch, item, pr, reason).map(|_| ())
        }
        Some(pr) => {
            let level = record["round_escalation"].as_u64().unwrap_or(0) + 1;
            crate::round_replan::stall_status(state, batch, pr, level).and_then(|saved| {
                if saved.is_none() {
                    crate::round_replan::enqueue_stall(state, batch, item, pr, level, reason)?;
                }
                Ok(())
            })
        }
        None => {
            let findings = crate::round_replan_ports::last_round_findings(state, batch, None)
                .map_err(|error| error.into_error_data().message.into_owned())?;
            if record["round_cause"] == "initial" {
                crate::round_replan::enqueue_native_return(
                    state,
                    batch,
                    item,
                    reason,
                    &findings,
                    record["run_id"]
                        .as_str()
                        .ok_or("missing native run ID for replan")?,
                )
            } else {
                crate::round_replan::enqueue_return(state, batch, item, reason, &findings)
            }
            .map(|_| ())
        }
    };
    result.map_err(|error| error.into_error_data().message.to_string())
}

/// Record reviewer blockers and apply the stop rule for this writer's ledger.
pub(super) fn review_stop(
    driver: &mut impl Driver,
    record: &mut Value,
    head: &str,
    text: &str,
) -> Result<Option<&'static str>, (i32, String)> {
    let blockers = super::high_med(text);
    let aligned = tracked(record);
    if record["round_counts"].as_array().is_none() {
        record["round_counts"] = json!([]);
    }
    let counts = record["round_counts"].as_array_mut().unwrap();
    counts.push(json!(blockers));
    if aligned {
        observe(driver, record, head, "review_finding", blockers, text)
            .map_err(|reason| (7, reason))
    } else {
        let counts = counts.iter().filter_map(Value::as_u64).collect::<Vec<_>>();
        Ok(super::round_stop(&counts).or_else(|| super::round_cap(record).then_some("round_cap")))
    }
}
