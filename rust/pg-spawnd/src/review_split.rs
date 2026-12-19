//! Group oversized inline review diffs by top-level directory and aggregate group seat verdicts.
use crate::errors::ToolError;
#[cfg(test)]
use crate::prompt::InlineDiffError;
use pg_worker_core::run::{record::valid_run_id, record_io::atomic_write_private};
use serde_json::{json, Value};
use std::path::Path;

pub(crate) use pg_worker_core::review_split::{group_banner, parse_verdict_text, SeatVerdict};

#[cfg(test)]
pub(crate) fn plan_groups_from_measured(
    files: Vec<(String, Vec<u8>)>,
    leg: &Value,
    original: &str,
    mandatory: bool,
) -> Result<Vec<Vec<String>>, InlineDiffError> {
    pg_worker_core::review_split::plan_groups_from_measured(files, leg, original, mandatory)
        .map_err(InlineDiffError::Oversized)
}

/// Only an answer from this run can establish its verdict.
pub(crate) fn seat_verdict(state: &Path, record: &Value) -> Option<SeatVerdict> {
    let status = record["status"].as_str().unwrap_or("");
    if matches!(status, "running" | "queued" | "dry_run") {
        return Some(SeatVerdict::Pending);
    }
    if status != "completed" || record["exit_code"].as_i64() != Some(0) {
        return None;
    }
    let recorded = record["verdict"]
        .as_str()
        .unwrap_or("")
        .to_ascii_lowercase();
    if recorded == "no_verdict" {
        return None;
    }
    let answer = parse_verdict_text(&crate::review_health::answer(state, record))?;
    // A parser or checkout guard may have rejected an apparent approval.
    Some(match (answer, recorded.as_str()) {
        (SeatVerdict::Pass, "fail" | "halt") => SeatVerdict::Fail,
        (SeatVerdict::Pass, "request_changes") => SeatVerdict::RequestChanges,
        _ => answer,
    })
}

pub(crate) fn aggregate_group_seats(
    state: &Path,
    seat_group_id: &str,
    records: &[Value],
    dry: bool,
) -> Value {
    let verdicts: Vec<_> = records
        .iter()
        .map(|record| seat_verdict(state, record))
        .collect();
    let any_pending = !dry && verdicts.contains(&Some(SeatVerdict::Pending));
    let any_request_changes = verdicts.contains(&Some(SeatVerdict::RequestChanges));
    let all_pass = !records.is_empty() && verdicts.iter().all(|v| *v == Some(SeatVerdict::Pass));

    let groups: Vec<Value> = records
        .iter()
        .zip(&verdicts)
        .map(|(record, verdict)| {
            json!({
                "run_id": record["run_id"],
                "index": record["review_group"]["index"],
                "total": record["review_group"]["total"],
                "paths": record["review_group"]["paths"],
                "status": record["status"],
                "verdict": if dry { Value::Null } else { json!(verdict.map(SeatVerdict::as_str).unwrap_or("NOREVIEW")) },
            })
        })
        .collect();

    let (status, exit_code, verdict, passed, reason) = if dry {
        ("dry_run", json!(0), Value::Null, false, Value::Null)
    } else if any_pending {
        (
            "running",
            Value::Null,
            if any_request_changes {
                json!("REQUEST_CHANGES")
            } else {
                Value::Null
            },
            false,
            Value::Null,
        )
    } else if all_pass {
        ("completed", json!(0), json!("PASS"), true, Value::Null)
    } else if any_request_changes {
        (
            "failed",
            json!(1),
            json!("REQUEST_CHANGES"),
            false,
            json!("review_request_changes"),
        )
    } else if verdicts.iter().all(Option::is_none) {
        (
            "failed",
            json!(1),
            json!("NOREVIEW"),
            false,
            json!("no_review"),
        )
    } else {
        (
            "failed",
            json!(1),
            json!("FAIL"),
            false,
            json!("review_failed"),
        )
    };

    let mut out = json!({
        "seat_group": seat_group_id,
        "role": "review",
        "status": status,
        "exit_code": exit_code,
        "verdict": verdict,
        "passed": passed,
        "seats": records,
        "groups": groups,
    });
    if !reason.is_null() {
        out["reason"] = reason;
    }
    out
}

pub(crate) fn save_seat_group(state: &Path, envelope: &Value) -> Result<(), ToolError> {
    let id = envelope["seat_group"]
        .as_str()
        .filter(|s| {
            s.starts_with("seats-")
                && s["seats-".len()..]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric())
                && valid_run_id(&format!("run-{}", &s["seats-".len()..]))
        })
        .ok_or_else(|| ToolError::Internal("invalid seat group id".into()))?;
    let runs: Vec<Value> = envelope["seats"]
        .as_array()
        .map(|s| s.iter().map(|r| r["run_id"].clone()).collect())
        .unwrap_or_default();
    let mut payload = json!({
        "seat_group": id,
        "runs": runs,
        "groups": envelope["groups"],
        "manifest": envelope["manifest"],
        "manifest_digest": envelope["manifest_digest"],
        "part_attempts": envelope["part_attempts"],
        "status": envelope["status"],
        "verdict": envelope["verdict"],
        "passed": envelope["passed"],
    });
    for key in [
        "incomplete",
        "unstarted_groups",
        "joined_review_required",
        "reason",
    ] {
        if let Some(value) = envelope.get(key) {
            payload[key] = value.clone();
        }
    }
    atomic_write_private(
        &state.join("seat-groups").join(format!("{id}.json")),
        payload.to_string().as_bytes(),
    )
    .map_err(|_| ToolError::Internal("could not save seat group".into()))
}

/// Admits one group of a split review under its own slot of the plan's leg. The first group keeps the
/// reservation the whole review was admitted under (named by `args`); each later group takes a new
/// one, so a split larger than the bound still never runs more seats than the leg allows. While a group
/// waits, `ports` routes again each poll: a group never moves to another leg, so a route that no longer
/// serves the plan's leg refuses it `seat_leg_limited`. The slots stay in `held` until the review ends.
pub(crate) fn admit_group(
    state: &Path,
    plan: &Value,
    index: usize,
    dry: bool,
    args: &crate::placement::Args,
    held: &mut Vec<crate::seat_admission::Reservation>,
    ports: &mut impl crate::seat_admission::Ports,
) -> Result<crate::placement::Args, ToolError> {
    use crate::seat_admission::{admit, TOKEN_FIELD};
    let mut group_args = args.clone();
    if index > 1 && !dry {
        group_args.remove(TOKEN_FIELD);
        let (routed, slot) = admit(state, plan.clone(), ports)?;
        let id = &plan["first_leg"]["id"];
        if routed["first_leg"]["id"] != *id {
            return Err(ToolError::Refused {
                kind: crate::errors::RefusalKind::Spawn,
                message: format!(
                    "seat_leg_limited: {id} left the route while group {index} queued; the groups already started keep running"
                ),
                legs: vec![],
            });
        }
        if let Some(slot) = slot {
            group_args.insert(TOKEN_FIELD.into(), json!(slot.token()));
            held.push(slot);
        }
    }
    Ok(group_args)
}

/// The answer when a later group could not be admitted: the groups already started keep their run ids
/// in a saved seat group that fails, so no partial review reads as a pass and none is lost.
pub(crate) fn unstarted_groups(
    state: &Path,
    seat_group_id: &str,
    run_ids: &[String],
    total: usize,
    error: ToolError,
) -> Result<Value, ToolError> {
    let records = run_ids
        .iter()
        .map(|id| crate::records::read_record(state, &json!(id)))
        .collect::<Result<Vec<_>, _>>()?;
    let mut envelope = aggregate_group_seats(state, seat_group_id, &records, false);
    envelope["status"] = json!("failed");
    envelope["exit_code"] = json!(1);
    envelope["passed"] = json!(false);
    if !matches!(
        envelope["verdict"].as_str(),
        Some("REQUEST_CHANGES" | "NOREVIEW")
    ) {
        envelope["verdict"] = json!("FAIL");
    }
    envelope["reason"] = json!(error.into_error_data().message);
    envelope["unstarted_groups"] = json!(total.saturating_sub(run_ids.len()));
    // The group did not cover its paths, whatever the count says.
    envelope["incomplete"] = json!(true);
    save_seat_group(state, &envelope)?;
    Ok(envelope)
}

pub(crate) fn finish_group_seats(
    state: &Path,
    seat_group_id: &str,
    run_ids: &[String],
    wait_arg: Option<&Value>,
    dry: bool,
) -> Result<Value, ToolError> {
    let records = if dry {
        run_ids
            .iter()
            .map(|id| crate::records::read_record(state, &json!(id)))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        crate::runs::wait_many(state, run_ids, crate::runs::wait_duration(wait_arg))?
    };
    let envelope = aggregate_group_seats(state, seat_group_id, &records, dry);
    save_seat_group(state, &envelope)?;
    Ok(envelope)
}

#[cfg(test)]
#[path = "review_split_tests.rs"]
mod tests;
