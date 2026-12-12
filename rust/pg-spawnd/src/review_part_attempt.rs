use super::{Attempt, HEDGE_SECONDS};
use crate::review_part_scope::ScopePlan;
use crate::review_split::{seat_verdict, SeatVerdict};
use pg_worker_core::review_split::ReviewLimits;
use serde_json::{json, Value};
use std::path::Path;

/// Recognize a reviewer that could not read its assigned evidence.
pub(super) fn missing_scope(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    [
        "could not read the diff",
        "couldn't read the diff",
        "could not access the diff",
        "no diff was provided",
        "diff was unavailable",
        "could not run any tools",
        "all tool calls were refused",
        "could not see the diff",
    ]
    .iter()
    .any(|message| text.contains(message))
}

fn usable_verdict(state: &Path, record: &Value) -> bool {
    match seat_verdict(state, record) {
        SeatVerdict::Pass => true,
        SeatVerdict::RequestChanges => {
            let tail = record["stdout_tail"].as_str().unwrap_or("");
            !missing_scope(tail)
                && !crate::review_artifacts::review_text(state, record)
                    .is_ok_and(|text| missing_scope(&text))
        }
        _ => false,
    }
}

/// Read the best verdict, latest attempt and active start from persisted records.
pub(super) fn inspect(
    state: &Path,
    attempts: &[Attempt],
) -> (Option<Value>, Option<u64>, Option<Value>) {
    let mut best: Option<Value> = None;
    let mut active_since = None;
    let mut latest = None;
    for attempt in attempts {
        let Ok(record) = crate::records::read_record(state, &json!(attempt.id)) else {
            // A reserved ID without a saved record was interrupted before launch.
            continue;
        };
        latest = Some(record.clone());
        if !crate::runs::terminal(&record) {
            active_since = Some(attempt.dispatched);
        } else if usable_verdict(state, &record)
            && best.as_ref().is_none_or(|prior| {
                record["ended"].as_f64().unwrap_or_default()
                    < prior["ended"].as_f64().unwrap_or_default()
            })
        {
            best = Some(record);
        }
    }
    (best, active_since, latest)
}

/// Respect the retry budget and the hedge interval of an active attempt.
pub(super) fn needs_attempt(
    count: usize,
    limit: usize,
    active_since: Option<u64>,
    now: u64,
) -> bool {
    count < limit && active_since.is_none_or(|since| now.saturating_sub(since) >= HEDGE_SECONDS)
}

/// Follow the admitted route after a silent stop, keeping the most recent leg on other retries.
pub(super) fn next_leg<'a>(
    route: &'a Value,
    initial: &'a Value,
    latest: Option<&Value>,
    scopes: &ScopePlan,
    index: usize,
    allow_fallthrough: bool,
) -> Option<&'a Value> {
    let legs = route["legs"].as_array().map_or(&[][..], Vec::as_slice);
    let previous = latest
        .and_then(|record| record["attempts"].as_array())
        .and_then(|attempts| attempts.last())
        .map(|attempt| &attempt["leg"]["id"])
        .unwrap_or(&initial["id"]);
    let current = legs
        .iter()
        .find(|leg| leg["id"] == *previous)
        .unwrap_or(initial);
    let timed_out = latest.is_some_and(|record| {
        crate::runs::terminal(record)
            && record["reason"] == pg_worker_core::run::review_silence::FIRST_OUTPUT_TIMEOUT
    });
    if !timed_out {
        return Some(current);
    }
    if !allow_fallthrough {
        return None;
    }
    let part = &scopes.plan.manifest.parts[index];
    legs.iter()
        .skip_while(|leg| leg["id"] != current["id"])
        .skip(1)
        .find(|leg| {
            let limits = ReviewLimits::from_policy(&scopes.policy, leg);
            (scopes.inline || !crate::prompt::is_inline_only(leg))
                && scopes.plan.patches[index].len() <= limits.max_patch_bytes
                && part.changed_lines <= limits.max_changed_lines
                && part.file_count <= limits.max_files
        })
}
