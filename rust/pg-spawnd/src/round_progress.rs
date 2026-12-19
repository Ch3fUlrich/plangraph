//! Native writer admission. Verdict snapshots are immutable once observed.
use crate::{errors::ToolError, placement::Args};
use pg_worker_core::{lockfile::LockGuard, run::record::run_dir};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

#[path = "round_progress_history.rs"]
mod history;
use history::numbered_rounds;
pub(crate) use history::{batch_runs, ledger_identity, recorded_item, released, round_history};

#[path = "round_progress_work.rs"]
mod work;
pub(crate) use work::{finish_round, work_fingerprint};

#[path = "round_progress_verdict.rs"]
mod verdict;
pub(crate) use verdict::{read_json, summarize};

#[path = "round_progress_churn.rs"]
mod churn;
pub(crate) use churn::{file, high_file_churn, high_files, HIGH_FILE_CHURN};

#[cfg(test)]
#[path = "round_progress_batch_tests.rs"]
mod batch_tests;
#[cfg(test)]
#[path = "round_progress_tests.rs"]
mod tests;

fn refused(reason: &str) -> ToolError {
    crate::placement::parameter(format!("{reason}: writer round admission refused"))
}
/// The one owner of the writer review-round stop rule (the Python setting, the batch-writer
/// skill and the batch card quote it): the loop ends when `STALL_ROUNDS` rounds in a row bring
/// the HIGH+MED count no lower than the best count so far, when from round `STALL_ROUNDS`
/// on the count is still above half of the round-1 count, and never runs past `MAX_ROUNDS`.
pub(crate) const MAX_ROUNDS: u64 = 8;
pub(crate) const STALL_ROUNDS: u64 = 3;

/// Why the next writer round (`next`) must not start, given the confirmed HIGH+MED count of
/// every round so far.
pub(crate) fn stop_reason(counts: &[u64], next: u64, used_exception: bool) -> Option<&'static str> {
    stop_reason_since(counts, next, used_exception, 0)
}

/// Apply the same ceiling after an acknowledged replan resets the stall window.
pub(crate) fn stop_reason_since(
    counts: &[u64],
    next: u64,
    used_exception: bool,
    since: usize,
) -> Option<&'static str> {
    if next > MAX_ROUNDS || used_exception {
        return Some("round_cap");
    }
    stall_reason(counts, since)
}

fn stall_reason(counts: &[u64], since: usize) -> Option<&'static str> {
    // Round 1 has no earlier count to beat: it is a miss until a later round is strictly lower.
    let (mut best, mut misses) = (None, 0);
    for (index, &count) in counts.iter().enumerate() {
        match best {
            Some(b) if count < b => (best, misses) = (Some(count), 0),
            _ => {
                best = best.or(Some(count));
                misses += 1;
            }
        }
        if index < since {
            misses = 0;
        }
        if misses >= STALL_ROUNDS {
            return Some("no_progress");
        }
    }
    match (counts.first(), counts.last()) {
        (Some(&first), Some(&last))
            if since == 0 && counts.len() as u64 >= STALL_ROUNDS && last > first / 2 =>
        {
            Some("slow_progress")
        }
        _ => None,
    }
}
const INITIAL: &str = "initial";
const REVIEW: &str = "review_finding";

fn identify_writer(args: &Args, record: &mut Value) -> Result<bool, ToolError> {
    let card = args.get("card").unwrap_or(&Value::Null);
    crate::records::annotate_item(record, card, &mut vec![]);
    let members = args
        .get("prompt")
        .and_then(Value::as_str)
        .and_then(pg_spawnd::batch_writer_brief::typed_keys)
        .transpose()
        .map_err(|_| refused("round_batch_key_invalid"))?;
    if record["item_key"].is_null() {
        if let Some(seed) = members.as_ref().and_then(|keys| keys.first()) {
            record["item_key"] = json!(seed);
        }
    }
    Ok(members.is_some())
}

pub(crate) struct Admission {
    // Held until the run record (or refusal) has been persisted, never across wait().
    _lock: Option<LockGuard>,
    pub fields: Value,
}
pub(crate) fn admit(state: &Path, args: &Args) -> Result<Admission, ToolError> {
    admit_kind(state, args, false)
}

/// A fresh native owner continues the ledger without allocating a fix before a finding.
pub(crate) fn admit_continuation(state: &Path, args: &Args) -> Result<Admission, ToolError> {
    admit_kind(state, args, true)
}

/// Validate the saved ledger and hold its lock through publication.
fn admit_kind(state: &Path, args: &Args, continuation: bool) -> Result<Admission, ToolError> {
    let untracked = || Admission {
        _lock: None,
        fields: json!({}),
    };
    if args.get("role").is_some_and(|v| v != "implement") {
        return Ok(untracked());
    }
    let card = args.get("card").unwrap_or(&Value::Null);
    let mut identity = json!({"role":"implement"});
    let typed_batch = identify_writer(args, &mut identity)?;
    let Some(item) = identity["item_key"].as_str() else {
        return Ok(untracked());
    };
    let batch = match card.get("batch_key").filter(|key| !key.is_null()) {
        Some(key) => key
            .as_str()
            .filter(|s| crate::records::valid_item(s))
            .ok_or_else(|| refused("round_batch_key_invalid"))?,
        None => item,
    };
    let batched = card.get("batch_key").is_some_and(|key| !key.is_null())
        || typed_batch
        || args
            .get("prompt")
            .and_then(Value::as_str)
            .is_some_and(|text| crate::role_header::skill_name(text) == "batch-writer");
    let pr = card.get("pr").cloned().unwrap_or(Value::Null);
    if !pr.is_null() && pr.as_str().is_none_or(|s| s.trim().is_empty()) {
        return Err(refused("round_pr_invalid"));
    }
    let path = card
        .get("round_verdict_file")
        .cloned()
        .unwrap_or(Value::Null);
    if !path.is_null() && path.as_str().is_none_or(|s| !Path::new(s).is_absolute()) {
        return Err(refused("round_verdict_invalid"));
    }
    if card.get("narrow_fix").is_some_and(|v| !v.is_boolean()) {
        return Err(refused("round_exception_invalid"));
    }
    std::fs::create_dir_all(state).map_err(|_| refused("round_history_unavailable"))?;
    let lock_name = format!("writer-rounds-{:x}.lock", Sha256::digest(batch.as_bytes()));
    let lock = pg_worker_core::lockfile::try_lock(&state.join(lock_name))
        .map_err(|_| refused("round_history_unavailable"))?
        .ok_or_else(|| refused("round_admission_busy"))?;
    let runs = batch_runs(state, batch)?;
    if runs
        .iter()
        .any(|run| run["round_cause"] == "continuation" && !released(run))
    {
        return Err(refused("round_in_flight"));
    }
    let mut initials = runs.iter().filter(|r| r["round_cause"] == INITIAL);
    let has_initial = initials.clone().next().is_some();
    let batched = batched || has_initial;
    if initials.any(|r| !released(r)) {
        return Err(refused("round_in_flight"));
    }
    let history = numbered_rounds(runs)?;
    let first = history.is_empty() && !has_initial;
    let cause = match card.get("round_cause").filter(|v| !v.is_null()) {
        None if first && batched && !continuation => INITIAL,
        None => REVIEW,
        Some(v) => match v.as_str() {
            Some(cause @ (INITIAL | REVIEW | "red_ci" | "rebase_main" | "fast_check")) => cause,
            _ => return Err(refused("round_cause_invalid")),
        },
    };
    let checks = match card.get("failing_checks").filter(|v| !v.is_null()) {
        Some(value) => Some(
            value
                .as_u64()
                .ok_or_else(|| refused("round_failing_checks_invalid"))?,
        ),
        None => None,
    };
    if cause == INITIAL {
        if !first || card["narrow_fix"] == true {
            return Err(refused("round_initial_after_fix"));
        }
        return Ok(Admission {
            _lock: Some(lock),
            fields: json!({"batch_key":batch, "round_item_key":item, "round_cause":INITIAL}),
        });
    }
    if cause != REVIEW && checks.is_none() {
        return Err(refused("round_failing_checks_missing"));
    }
    let next = history.len() as u64 + 1;
    let used_exception = history.iter().any(|r| r["narrow_fix"] == true);
    let mut summaries = vec![];
    for (index, record) in history.iter().enumerate() {
        let round_pr = &record["round_pr"];
        if record["writer_round"] != index as u64 + 1
            || (round_pr != &pr && !(batched && round_pr.is_null()))
        {
            return Err(refused("round_history_invalid"));
        }
        if !released(record) {
            return Err(refused("round_in_flight"));
        }
        let run = record["run_id"]
            .as_str()
            .ok_or_else(|| refused("round_history_invalid"))?;
        let review_item = recorded_item(record).ok_or_else(|| refused("round_history_invalid"))?;
        let snapshot = run_dir(state, run)
            .map_err(|_| refused("round_history_invalid"))?
            .join("round-verdict.json");
        let summary = if record["native_round"] == true {
            let blockers = record["round_blockers"]
                .as_u64()
                .ok_or_else(|| refused("round_history_invalid"))?;
            let review_high_files = (record["round_cause"] == REVIEW)
                .then(|| crate::native_writer::rounds::review_high_files(record));
            json!({"confirmed_blockers":blockers,"review_high_files":review_high_files})
        } else if snapshot.exists() {
            let saved = read_json(&snapshot)?;
            let checked = summarize(&saved["verdict"], run, review_item, round_pr)?;
            if saved != checked {
                return Err(refused("round_history_invalid"));
            }
            saved
        } else if let Some(source) = record["round_verdict_file"].as_str() {
            let summary = summarize(&read_json(Path::new(source))?, run, review_item, round_pr)?;
            pg_worker_core::run::record_io::atomic_write_private(
                &snapshot,
                summary.to_string().as_bytes(),
            )
            .map_err(|_| refused("round_history_unavailable"))?;
            summary
        } else if matches!(
            record["round_cause"].as_str(),
            Some("red_ci" | "rebase_main" | "fast_check")
        ) {
            json!({"confirmed_blockers":0})
        } else {
            return Err(refused("round_verdict_missing"));
        };
        summaries.push(summary);
    }
    let mut observed_checks = 0;
    let counts: Vec<_> = summaries
        .iter()
        .enumerate()
        .map(|(index, summary)| {
            if history[index]["native_round"] == true {
                observed_checks = history[index]["round_failing_checks"].as_u64().unwrap_or(0);
                return summary["confirmed_blockers"].as_u64().unwrap();
            }
            observed_checks = history
                .get(index + 1)
                .map_or(checks, |next| {
                    (next["native_round"] != true)
                        .then(|| next["round_failing_checks"].as_u64())
                        .flatten()
                })
                .or_else(|| history[index]["round_failing_checks"].as_u64())
                .unwrap_or(observed_checks);
            summary["confirmed_blockers"]
                .as_u64()
                .unwrap()
                .saturating_add(observed_checks)
        })
        .collect();
    if next > MAX_ROUNDS {
        return Err(refused("round_cap"));
    }
    if !continuation
        && summaries
            .last()
            .is_some_and(|s| s["verdict"]["verdict"] == "ACCEPT")
        && cause == REVIEW
    {
        return Err(refused("round_accepted"));
    }
    if used_exception {
        return Err(refused("round_cap"));
    }
    let mut level = history
        .last()
        .and_then(|r| r["round_escalation"].as_u64())
        .unwrap_or(0);
    let mut since = history
        .iter()
        .position(|r| level != 0 && r["round_escalation"] == level)
        .unwrap_or(0);
    let batched_pr = pr.as_str().filter(|_| batched);
    if let Some(pr) = batched_pr {
        match crate::round_replan::stall_status(state, batch, pr, level + 1)? {
            Some(false) => return Err(refused("round_replan_pending")),
            Some(true) => {
                level += 1;
                since = counts.len();
            }
            None => {}
        }
    }
    let review_files: Vec<_> = summaries
        .iter()
        .map(|summary| {
            if summary["review_high_files"].is_array() {
                return summary["review_high_files"].clone();
            }
            let highs = summary["verdict"]["findings"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|finding| finding["confirmed"] == true && finding["severity"] == "HIGH")
                .filter_map(|finding| finding["text"].as_str());
            json!(churn::located_files(highs))
        })
        .collect();
    let churn = high_file_churn(review_files.iter().skip(since).cloned());
    if cause == REVIEW && churn {
        return Err(refused(HIGH_FILE_CHURN));
    }
    let reason = stall_reason(&counts, since);
    let narrow = card["narrow_fix"] == true;
    if let (Some(pr), Some(reason)) = (batched_pr, reason.filter(|_| !narrow)) {
        if args.get("dry_run") != Some(&json!(true)) {
            crate::round_replan::enqueue_stall(state, batch, item, pr, level + 1, reason)?;
        }
        return Err(refused("round_replan_pending"));
    }
    if narrow
        && (reason.is_none()
            || !summaries
                .last()
                .is_some_and(|s| s["narrow_fix_eligible"] == true))
    {
        return Err(refused("round_exception_invalid"));
    }
    if let Some(reason) = reason {
        if !narrow {
            return Err(refused(reason));
        }
    }
    let mut fields = json!({"writer_round":next, "batch_key":batch, "round_item_key":item,
        "round_cause":cause, "round_failing_checks":checks, "round_escalation":level,
        "round_pr":pr, "round_verdict_file":path, "narrow_fix":narrow, "round_progress_since":since,
        "previous_confirmed_blockers":counts, "previous_review_high_files":review_files});
    if continuation {
        fields.as_object_mut().unwrap().remove("writer_round");
        fields["previous_writer_round"] = json!(next - 1);
        fields["round_cause"] = json!("continuation");
    }
    Ok(Admission {
        _lock: Some(lock),
        fields,
    })
}

pub(crate) fn record_refusal(
    state: &Path,
    host: &str,
    args: &Args,
    error: ToolError,
) -> Result<Value, ToolError> {
    let error = error.into_error_data();
    let reason = error
        .message
        .split(':')
        .next()
        .unwrap_or("round_history_invalid");
    let mut base = json!({"role":"implement", "reason":reason,
        "refusal":"SpawnRefused", "error":error.message, "exit_code":2});
    let card = args.get("card").unwrap_or(&Value::Null);
    let _ = identify_writer(args, &mut base);
    if args.get("dry_run") != Some(&json!(true)) {
        if reason == "round_replan_pending" {
            base["replan"] = json!("queued");
        } else if let Some(item) = base["item_key"].as_str() {
            let batch = card["batch_key"].as_str().unwrap_or(item);
            let queued = match card["pr"].as_str() {
                Some(pr) => crate::round_replan::enqueue(state, batch, item, pr, reason),
                None if crate::round_replan::TRIGGERS.contains(&reason) => {
                    crate::round_replan_ports::last_round_findings(state, batch, None).and_then(
                        |findings| {
                            crate::round_replan::enqueue_return(
                                state, batch, item, reason, &findings,
                            )
                        },
                    )
                }
                None => Ok(false),
            };
            match queued {
                Ok(true) => base["replan"] = json!("queued"),
                Ok(false) => {}
                Err(e) => base["replan_error"] = json!(e.into_error_data().message),
            }
        }
    }
    crate::runs::create(
        state,
        &pg_worker_core::run::record::new_run_id(),
        host,
        base,
        pg_worker_core::run::record::Status::Refused,
    )
    .map(|r| r.to_value())
}
