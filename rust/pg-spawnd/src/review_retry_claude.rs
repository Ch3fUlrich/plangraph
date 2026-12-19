//! A Claude process exit is only a transport result for a pinned review.
use super::{advance, state_of, Args, Preparer, RunRecord, RunSpec, Value};
use pg_worker_core::review_split::{parse_head_line_text, parse_verdict_text};
use serde_json::json;

/// Identify explicit Claude selections and seats with a persisted pin.
pub(super) fn pinned(record: &RunRecord, args: &Args, leg: &Value) -> bool {
    leg["harness"] == "claude"
        && record.get("role").and_then(Value::as_str) == Some("review")
        && (record.get("spawn_pin") == Some(&json!(true))
            || record
                .get("plan")
                .is_some_and(|plan| plan["pinned"] == true || plan["p_source"] == "override")
            || args
                .get("leg")
                .is_some_and(|selector| selector == &leg["id"] || selector == "claude-cli"))
}

/// Read the rendered final answer and require its verdict to name the dispatched head.
pub(super) fn missing_verdict(record: &RunRecord, args: &Args, leg: &Value) -> bool {
    if !pinned(record, args, leg)
        || record.get("survivors").is_some()
        || record.path().with_file_name("cancelled").exists()
    {
        return false;
    }
    let value = record.to_value();
    let reference = args.get("card").and_then(|card| card.get("diff_ref"));
    let expected = [
        value.get("head_sha"),
        value.get("review_shadow_for"),
        reference.and_then(|diff| diff.get("head_sha")),
        reference.and_then(|diff| diff.get("head")),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .find(|head| pg_worker_core::lane_delete::valid_sha(head));
    let text = crate::review_artifacts::review_text(state_of(record), &value);
    !text.is_ok_and(|text| {
        parse_verdict_text(&text).is_some()
            && expected.is_some_and(|head| parse_head_line_text(&text).as_deref() == Some(head))
    })
}

/// Relaunch a pinned seat once. Split parts are relaunched by their executor
/// so the replacement keeps the same scoped patch and reservation rules.
pub(super) fn retry(
    record: &mut RunRecord,
    args: Args,
    leg: &Value,
    attempt: u32,
    group: Option<(usize, usize, Vec<String>)>,
    followup: &mut Option<crate::seat_fallback::Followup>,
    prepare: Preparer,
) -> Option<RunSpec> {
    if attempt != 1
        || record.get("review_group").is_some()
        || !record.status().is_some_and(|status| !status.is_terminal())
        || record.path().with_file_name("cancelled").exists()
    {
        return None;
    }
    let replacement = prepare(
        record,
        &args,
        leg,
        group
            .as_ref()
            .map(|(index, total, paths)| (*index, *total, paths.as_slice())),
    )
    .and_then(|prepared| {
        if record.path().with_file_name("cancelled").exists() {
            return Err(crate::placement::parameter("review retry cancelled"));
        }
        // The run keeps its existing seat reservation across a same-leg retry.
        advance(
            record,
            args,
            leg,
            attempt,
            leg.clone(),
            prepared,
            group,
            None,
            followup,
        )
    });
    match replacement {
        Ok(spec) => Some(spec),
        Err(error) => {
            record.set("review_retry_error", json!(error.into_error_data().message));
            None
        }
    }
}

/// Save a diagnostic without assigning a new trust level to the reported model.
pub(super) fn report_mismatch(record: &mut RunRecord, leg: &Value, attempt: u32) {
    let Some(requested) = leg["model"].as_str() else {
        return;
    };
    let Some(served) = crate::cli_review::reported_claude_model(record) else {
        return;
    };
    if served == requested {
        return;
    }
    record.set("served_model_mismatch", json!(true));
    let mut attempts = record.get("attempts").cloned().unwrap_or_default();
    if let Some(row) = attempts
        .as_array_mut()
        .and_then(|rows| rows.get_mut(attempt.checked_sub(1)? as usize))
    {
        row["served_model_mismatch"] = json!(true);
        record.set("attempts", attempts);
    }
    let _ = record.push_event(json!({
        "event":"served_model_mismatch",
        "requested_model":requested,
        "served_model":pg_worker_core::redact::redact(&served),
        "attempt":attempt,
    }));
}
