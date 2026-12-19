//! A bounded or refused review attempt may move to another eligible seat.
use crate::{launch::LaunchAdapter, placement::Args, runs};
use pg_worker_core::run::{
    record::{new_job_id, RunRecord, Status},
    supervise::{FinishHook, RunSpec},
};
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::Path, time::Duration};

#[path = "review_retry_claude.rs"]
mod claude;
#[path = "review_retry/order.rs"]
mod order;

/// Finalize the seat and prepare any admitted replacement before releasing its checkout.
pub(crate) fn hook_with_group(
    args: Args,
    leg: Value,
    attempt: u32,
    checkout: Option<pg_worker_core::work_copies::Disposable>,
    allow_shas: BTreeSet<String>,
    group: Option<(usize, usize, Vec<String>)>,
    followup: Option<crate::seat_fallback::Followup>,
) -> FinishHook {
    hook_with_preparer(
        args, leg, attempt, checkout, allow_shas, group, followup, prepare,
    )
}

/// Allow the seat finalizer to be exercised with a fixture launch adapter.
#[allow(clippy::too_many_arguments)]
fn hook_with_preparer(
    args: Args,
    leg: Value,
    attempt: u32,
    checkout: Option<pg_worker_core::work_copies::Disposable>,
    allow_shas: BTreeSet<String>,
    group: Option<(usize, usize, Vec<String>)>,
    mut followup: Option<crate::seat_fallback::Followup>,
    prepare_retry: Preparer,
) -> FinishHook {
    let checkout_path = checkout.as_ref().map(|checkout| checkout.path().to_owned());
    let finish = FinishHook::new(move |record, status| {
        let checkout = checkout_path
            .as_deref()
            .filter(|_| record.get("survivors").is_none());
        let muse = crate::muse::is_muse(&leg);
        let stdout = record
            .get("stdout_tail")
            .and_then(Value::as_str)
            .unwrap_or("");
        let stderr = record
            .get("stderr_tail")
            .and_then(Value::as_str)
            .unwrap_or("");
        let muse_refusal =
            (muse && status != Status::Cancelled && record.get("survivors").is_none())
                .then(|| {
                    let complete = || {
                        crate::cli_review::read_log(record)
                            .ok()
                            .and_then(|log| pg_worker_core::muse::answer(&log))
                            .is_some()
                    };
                    muse_refusal(status, stdout, stderr, complete)
                })
                .flatten();
        let status = if let Some(reason) = muse_refusal {
            record.set("reason", json!(reason));
            if status == Status::Completed {
                record.set("exit_code", json!(1));
            }
            if matches!(status, Status::Timeout | Status::Stalled) {
                status
            } else {
                Status::Failed
            }
        } else {
            status
        };
        let detached_checkout_invalid = status == Status::Completed
            && !crate::cli_review::eligible(&leg)
            && checkout.is_some_and(|cwd| {
                record
                    .get("head_sha")
                    .and_then(Value::as_str)
                    .is_none_or(|head| {
                        crate::cli_review::verify_completion(cwd, Some(cwd), head, &Value::Null)
                            .is_err()
                    })
            });
        let status = if detached_checkout_invalid {
            record.set(
                "review_binding_error",
                json!("review checkout is dirty or moved"),
            );
            record.set("reason", json!("review_checkout_verification_failed"));
            record.set("exit_code", json!(1));
            Status::Failed
        } else {
            status
        };
        let is_review = record.get("role").and_then(Value::as_str) == Some("review");
        let quota = if !muse && is_review {
            pg_worker_core::run::review_quota::reason(
                record
                    .get("stdout_tail")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                record
                    .get("stderr_tail")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            )
        } else {
            None
        };
        if let Some(reason) = quota
            .as_ref()
            .filter(|_| status != Status::Cancelled && record.get("survivors").is_none())
        {
            record.set("reason", json!(reason));
        }
        let missing_claude = quota.is_none()
            && status == Status::Completed
            && claude::missing_verdict(record, &args, &leg);
        let weak = !missing_claude
            && quota.is_none()
            && status == Status::Completed
            && is_review
            && !crate::cli_review::binding_completed(record)
            && weak_acceptance(record);
        let status = if missing_claude || weak {
            record.set("verdict", json!("no_verdict"));
            record.set("review_status", json!("no_verdict"));
            record.set(
                "reason",
                json!(if missing_claude {
                    "no_verdict"
                } else {
                    "no_verdict: files_read_missing"
                }),
            );
            record.set("exit_code", json!(6));
            Status::Failed
        } else {
            status
        };
        runs::finish_with_allowlist(
            record,
            status,
            &leg,
            attempt,
            &allow_shas,
            args.get("card").unwrap_or(&Value::Null),
        );
        if claude::pinned(record, &args, &leg) {
            claude::report_mismatch(record, &leg, attempt);
        }
        if missing_claude {
            if let Some(retry) = claude::retry(
                record,
                args,
                &leg,
                attempt,
                group,
                &mut followup,
                prepare_retry,
            ) {
                return Some(retry);
            }
            if !record.path().with_file_name("cancelled").exists() {
                let _ = record.transition(Status::Failed, pg_worker_core::run::finalize::now());
            }
            return None;
        }
        let transport = quota.is_none()
            && is_review
            && record.get("review_result") != Some(&json!("verdict"))
            && ["stdout_tail", "stderr_tail", "reason"]
                .into_iter()
                .filter_map(|field| record.get(field).and_then(Value::as_str))
                .any(pg_worker_core::review_run::transport_interrupted);
        let missing_review = is_review
            && !crate::cli_review::binding_completed(record)
            && ((status == Status::Completed
                && record.get("review_result") != Some(&json!("verdict")))
                || ordinary_no_verdict_exit(record, status));
        if missing_review {
            record.set("review_status", json!("no_verdict"));
            record.set(
                "reason",
                json!("no_verdict: review did not return a verdict"),
            );
            record.set("exit_code", json!(6));
            record.set("chosen_leg", Value::Null);
        }
        let exhausted = bounded_review_stop(record, status);
        if exhausted {
            let mut attempts = record.get("attempts").cloned().unwrap_or_default();
            if let Some(row) = attempts
                .as_array_mut()
                .and_then(|rows| rows.get_mut(attempt as usize - 1))
            {
                row["bounded_review_stop"] = json!(true);
                record.set("attempts", attempts);
            }
        }
        let start_failed =
            attempt > 1 && followup.is_some() && harness_start_failed(record, status);
        let can_start = !crate::cli_review::binding_completed(record)
            && status != Status::Cancelled
            && record.status().is_some_and(|status| !status.is_terminal())
            && !record.path().with_file_name("cancelled").exists()
            && record.get("survivors").is_none()
            && status != Status::DryRun;
        let native_part = args.get("card").is_some_and(|card| {
            card["native_writer_run"].is_string() && record.get("review_group").is_some()
        });
        if can_start && transport && !native_part && !muse {
            if let Some(spec) = retry_transport(record, &args, &leg, attempt, &group, &mut followup)
            {
                return Some(spec);
            }
        }
        let may_retry = can_start
            && !native_part
            && args.get("no_fallthrough") != Some(&json!(true))
            && (muse_refusal.is_some()
                || quota.is_some()
                || weak
                || missing_review
                || exhausted
                || start_failed
                || transport);
        if may_retry {
            if let Some(next) = next(record, args.clone(), &leg, attempt, group, &mut followup) {
                return Some(next);
            }
            if !record.path().with_file_name("cancelled").exists() {
                if let Some(pair) = followup {
                    match pair.start(state_of(record), &args, &record.to_value()) {
                        Ok(group) => record.set("seat_fallback", group),
                        Err(error) => record.set(
                            "seat_fallback",
                            json!({"status":"failed","error":error.into_error_data().message}),
                        ),
                    }
                }
            }
        }
        if (weak
            || missing_review
            || detached_checkout_invalid
            || (muse_refusal.is_some() && status == Status::Failed))
            && !record.path().with_file_name("cancelled").exists()
        {
            let _ = record.transition(Status::Failed, pg_worker_core::run::finalize::now());
        }
        None
    });
    crate::cli_review::finish_checkout(finish, checkout)
}

/// Normalize Muse's refused, incomplete and timed-out attempts for route fallthrough.
fn muse_refusal(
    status: Status,
    stdout: &str,
    stderr: &str,
    full_answer: impl FnOnce() -> bool,
) -> Option<&'static str> {
    match status {
        Status::Timeout | Status::Stalled => Some("muse_timeout"),
        Status::Failed => {
            Some(pg_worker_core::muse::refusal(stdout, stderr).unwrap_or("muse_exit"))
        }
        Status::Completed if pg_worker_core::muse::answer(stdout).is_none() && !full_answer() => {
            Some(pg_worker_core::muse::refusal(stdout, stderr).unwrap_or("muse_no_terminal_answer"))
        }
        _ => None,
    }
}
fn ordinary_no_verdict_exit(record: &RunRecord, status: Status) -> bool {
    let Some(code @ 1..=123) = record.get("exit_code").and_then(Value::as_i64) else {
        return false;
    };
    // The finalizer names an ordinary blank-stderr exit. Keep named safety
    // stops, kill failures and actual dissent outside this blank-exit path.
    status == Status::Failed
        && record.get("reason") == Some(&json!(format!("harness exit {code}")))
        && matches!(
            record.get("review_result").and_then(Value::as_str),
            Some("missing_verdict" | "empty_reply")
        )
        && pg_worker_core::review_text::record_answer(&record.to_value())
            .and_then(|answer| pg_worker_core::review_split::parse_verdict_text(&answer))
            .is_none()
}

fn bounded_review_stop(record: &RunRecord, status: Status) -> bool {
    let value = record.to_value();
    if value["role"] != "review"
        || !matches!(status, Status::Failed | Status::Timeout | Status::Stalled)
    {
        return false;
    }
    let reason = value["reason"].as_str();
    if matches!(
        reason,
        Some(
            "kill_incomplete"
                | "cancelled"
                | "disk_run_stopped"
                | "model_refusal"
                | "git_config_mutated"
                | "reasoning_output_limit"
                | "tool_loop"
        )
    ) {
        return false;
    }
    if status == Status::Timeout && value["review_timeout"]["kind"] == "wall_clock" {
        return true;
    }
    let exhausted = matches!(status, Status::Timeout | Status::Stalled)
        || matches!(reason, Some("stalled" | "stuck"))
        || crate::review_health::timeout(&value);
    exhausted
        && !matches!(
            pg_worker_core::review_split::parse_verdict_text(&crate::review_health::answer(
                state_of(record),
                &value
            )),
            Some(
                pg_worker_core::review_split::SeatVerdict::RequestChanges
                    | pg_worker_core::review_split::SeatVerdict::Fail
            )
        )
}

fn harness_start_failed(record: &RunRecord, status: Status) -> bool {
    status == Status::Failed
        && matches!(
            record.get("reason").and_then(Value::as_str),
            Some("spawn failed: NotFound" | "spawn failed: PermissionDenied")
        )
}

fn weak_acceptance(record: &RunRecord) -> bool {
    use pg_worker_core::review_split::{has_files_read, parse_verdict_text, SeatVerdict};
    let Some(state) = record
        .path()
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
    else {
        return false;
    };
    crate::review_artifacts::review_text(state, &record.to_value()).is_ok_and(|text| {
        parse_verdict_text(&text) == Some(SeatVerdict::Pass) && !has_files_read(&text)
    })
}

/// Reuse the active seat reservation for a bounded same-leg transport retry.
fn retry_transport(
    record: &mut RunRecord,
    args: &Args,
    leg: &Value,
    attempt: u32,
    group: &Option<(usize, usize, Vec<String>)>,
    followup: &mut Option<crate::seat_fallback::Followup>,
) -> Option<RunSpec> {
    std::thread::sleep(transport_retry_delay(record.get("attempts"), &leg["id"])?);
    let prepared = prepare(
        record,
        args,
        leg,
        group.as_ref().map(|(i, t, p)| (*i, *t, p.as_slice())),
    )
    .ok()?;
    if record.path().with_file_name("cancelled").exists() {
        return None;
    }
    advance(
        record,
        args.clone(),
        leg,
        attempt,
        leg.clone(),
        prepared,
        group.clone(),
        None,
        followup,
    )
    .ok()
}

/// The failed initial attempt and skipped legs do not spend a retry.
fn transport_retry_delay(attempts: Option<&Value>, leg_id: &Value) -> Option<Duration> {
    let retries = attempts
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|row| row["leg"]["id"] == *leg_id && row["status"] != "skipped")
        .count()
        .saturating_sub(1);
    pg_worker_core::review_run::transport_backoff(retries)
}

fn next(
    record: &mut RunRecord,
    args: Args,
    previous: &Value,
    attempt: u32,
    group: Option<(usize, usize, Vec<String>)>,
    followup: &mut Option<crate::seat_fallback::Followup>,
) -> Option<RunSpec> {
    let value = record.to_value();
    let candidates = order::Candidates::new(&value, previous)?;
    let spent: BTreeSet<_> = value["attempts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["bounded_review_stop"] == true)
        .filter_map(|row| row["leg"]["family"].as_str())
        .collect();
    for leg in candidates.legs() {
        if leg["family"]
            .as_str()
            .is_some_and(|family| spent.contains(family))
        {
            continue;
        }
        if followup.is_some()
            && !candidates.preferred(leg)
            && !crate::seat_fallback::smart_alternates(&value["plan"])
                .is_some_and(|ids| ids.contains(&leg["id"]))
        {
            continue;
        }
        if candidates.already_tried(leg) {
            continue;
        }
        if candidates.on_capped_plan(leg) {
            skip(record, leg, "opencode_go_monthly_limit");
            continue;
        }
        if record.path().with_file_name("cancelled").exists() {
            return None;
        }
        // A later leg with a seat bound takes a slot like any other seat; a full leg is skipped.
        let slot = match crate::seat_admission::reserve_now(
            state_of(record),
            leg,
            &value["plan"]["seat_admission"],
        ) {
            Ok(slot) => slot,
            Err(error) => {
                skip(record, leg, error.into_error_data().message);
                continue;
            }
        };
        match prepare(
            record,
            &args,
            leg,
            group.as_ref().map(|(i, t, p)| (*i, *t, p.as_slice())),
        ) {
            Ok(_) if record.path().with_file_name("cancelled").exists() => return None,
            Ok(prepared) => match advance(
                record,
                args.clone(),
                previous,
                attempt,
                leg.clone(),
                prepared,
                group.clone(),
                slot,
                followup,
            ) {
                Ok(spec) => return Some(spec),
                Err(error) => skip(record, leg, error.into_error_data().message),
            },
            Err(error) => skip(record, leg, error.into_error_data().message),
        }
    }
    None
}
fn skip(record: &mut RunRecord, leg: &Value, reason: impl Into<String>) {
    let mut attempts = record.get("attempts").cloned().unwrap_or(json!([]));
    attempts
        .as_array_mut()
        .unwrap()
        .push(json!({"leg":leg,"status":"skipped","skip_reason":reason.into()}));
    record.set("attempts", attempts);
}
fn state_of(record: &RunRecord) -> &Path {
    record
        .path()
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .unwrap()
}
type Prepared = (
    String,
    crate::launch::LaunchSpec,
    Option<crate::cli_review::Dispatch>,
    Option<Value>,
);
type Preparer = fn(
    &RunRecord,
    &Args,
    &Value,
    Option<(usize, usize, &[String])>,
) -> Result<Prepared, crate::errors::ToolError>;
fn prepare(
    record: &RunRecord,
    args: &Args,
    leg: &Value,
    group: Option<(usize, usize, &[String])>,
) -> Result<Prepared, crate::errors::ToolError> {
    let value = record.to_value();
    let state = record
        .path()
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .unwrap();
    let run_id = value["run_id"].as_str().unwrap();
    let job_id = new_job_id();
    let role = value["role"].as_str().unwrap_or("review");
    let cwd = if role == "review" && crate::cli_review::eligible(leg) {
        crate::cli_review::cwd(args, value["cwd"].as_str().unwrap().into())?
    } else {
        value["cwd"].as_str().unwrap().into()
    };
    let mut request = json!({
            "run_id":run_id,"job_id":job_id,"role":role,"dry_run":false,"leg":leg,
            "writer_families":args.get("writer_families").cloned().unwrap_or(json!([])),
            "review_of":args.get("review_of"),
            "prompt":args["prompt"],"card":args["card"],"cwd":cwd,"state":state.to_string_lossy()
    });
    let mut launch = LaunchAdapter::from_env().request_for_launch(
        state,
        &mut request,
        Duration::from_secs(30),
    )?;
    if let (Some(previous), Some(resolved)) = (
        value["head_sha"].as_str(),
        crate::launch::resolved_review_head(&request),
    ) {
        if previous != resolved {
            return Err(crate::placement::parameter(
                "review diff changed between attempts",
            ));
        }
    }
    let review = crate::prompt::prepare_launch_group(args, leg, &mut launch, false, group)?;
    crate::launch::verify_review_head(&request, review.as_ref())?;
    if let Some(dispatch) = &review {
        if value["head_sha"]
            .as_str()
            .is_some_and(|old| dispatch.head != old)
            || (!value["review_binding"].is_null()
                && dispatch.binding.as_ref() != Some(&value["review_binding"]))
        {
            return Err(crate::placement::parameter(
                "CLI review diff changed between attempts",
            ));
        }
    }
    Ok((
        job_id,
        launch,
        review,
        request.get("writer_families").cloned(),
    ))
}

/// Record the next admitted attempt and hand its launch to the supervisor.
#[allow(clippy::too_many_arguments)]
fn advance(
    record: &mut RunRecord,
    args: Args,
    previous: &Value,
    attempt: u32,
    leg: Value,
    prepared: Prepared,
    group: Option<(usize, usize, Vec<String>)>,
    slot: Option<crate::seat_admission::Reservation>,
    followup: &mut Option<crate::seat_fallback::Followup>,
) -> Result<RunSpec, crate::errors::ToolError> {
    let value = record.to_value();
    let state = record
        .path()
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .unwrap();
    let run_id = value["run_id"].as_str().unwrap();
    let (job_id, mut launch, review, writers) = prepared;
    let mut metadata = json!({"cwd":launch.cwd});
    if let Some(writers) = writers {
        metadata["given_writer_families"] = writers;
    }
    if let Some(review) = review {
        review.apply(&mut metadata);
    } else {
        metadata["review_binding"] = Value::Null;
        metadata["review_base"] = Value::Null;
    }
    let pre_isolate_cwd = launch.cwd.clone();
    let item_keys: Vec<_> = args["card"]["item_key"]
        .as_str()
        .map(str::to_owned)
        .into_iter()
        .collect();
    let checkout = if value["role"] == "review"
        && !crate::cli_review::eligible(&leg)
        && (crate::muse::is_muse(previous) || args.get("seats") == Some(&json!(true)))
    {
        let head = value["head_sha"]
            .as_str()
            .ok_or_else(|| crate::placement::parameter("review fallback has no pinned head"))?;
        let checkout =
            crate::cli_review::pinned_clone(&launch.cwd, head, Some(run_id), &item_keys)?;
        metadata["head_sha"] = json!(head);
        metadata["review_base"] = value["review_base"].clone();
        launch.cwd = checkout.path().into();
        Some(checkout)
    } else {
        crate::cli_review::isolate(
            &mut launch,
            &leg,
            metadata["head_sha"].as_str(),
            Some(run_id),
            &item_keys,
        )?
    };
    metadata["review_checkout"] = if checkout.is_some() {
        json!(launch.cwd)
    } else {
        Value::Null
    };
    let receipt = crate::review_check_receipt::Attempt {
        requested: args["card"].get("expected_test"),
        previous: Some(&value),
        head: metadata["head_sha"].as_str(),
        checkout: checkout
            .as_ref()
            .map(pg_worker_core::work_copies::Disposable::path),
        dry_run: false,
    }
    .admit()?;
    if let Some(receipt) = receipt {
        metadata["review_check_receipt"] = receipt;
    }
    let allow_shas = runs::allow_shas(
        &args,
        &launch,
        &pre_isolate_cwd,
        metadata["head_sha"].as_str(),
    );
    runs::store_prompt(
        state,
        run_id,
        &mut launch,
        &mut metadata,
        false,
        &allow_shas,
    )?;
    let log = record.path().with_file_name("live.log");
    let archive = record
        .path()
        .with_file_name(format!("live-attempt-{attempt}.log"));
    let archived = log.exists();
    if archived {
        std::fs::rename(&log, &archive).map_err(|_| {
            crate::errors::ToolError::Internal("could not archive review attempt log".into())
        })?;
    }
    for (key, val) in metadata.as_object().unwrap() {
        record.set(key, val.clone());
    }
    // The attempt's slot rides on the record, so the leg it now runs on counts it once.
    if let Some(slot) = &slot {
        record.set(crate::seat_admission::TOKEN_FIELD, json!(slot.token()));
    }
    let mut attempts = value["attempts"].as_array().unwrap().clone();
    attempts.push(json!({"leg":leg,"status":"running"}));
    let next_attempt = attempts.len() as u32;
    record.set("attempts", json!(attempts));
    for key in [
        "reason",
        "error",
        "exit_code",
        "request_side_model",
        "witness_kind",
        "verdict",
        "findings",
        "test_gaming",
        "finish_reason",
        "completion",
        "review_binding_error",
        "review_status",
        "served_model_mismatch",
        "reviewer",
    ] {
        record.set(key, Value::Null);
    }
    for key in ["served_model", "served_family"] {
        record.set(key, json!("unwitnessed"));
    }
    record.set(
        "served_witness_reason",
        json!("no authenticated harness telemetry; skipped or unobserved leg"),
    );
    for key in ["stdout_tail", "stderr_tail"] {
        record.set(key, json!(""));
    }
    for event in launch.events.unwrap_or_default() {
        let _ = record.push_event(Value::Object(event));
    }
    let event = if previous["id"] == leg["id"]
        && ["stdout_tail", "stderr_tail", "reason"]
            .into_iter()
            .filter_map(|field| value[field].as_str())
            .any(pg_worker_core::review_run::transport_interrupted)
    {
        "review_transport_retry"
    } else if previous["id"] == leg["id"] {
        "review_no_verdict_retry"
    } else {
        "review_quota_fallthrough"
    };
    let _ = record.push_event(json!({"event":event,"from":previous["id"],"to":leg["id"]}));
    record.set("exit_code", Value::Null);
    if record.save().is_err() {
        // The retry never acquired the run. Keep the prior receipt and diff binding for the pair.
        for key in record.to_value().as_object().unwrap().keys() {
            record.set(key, value[key].clone());
        }
        if archived {
            let _ = std::fs::rename(&archive, &log);
        }
        return Err(crate::errors::ToolError::Internal(
            "could not save review fallthrough".into(),
        ));
    }
    // The record names the slot now; a failed save above frees it instead (the guard drops).
    if let Some(slot) = slot {
        slot.keep();
    }
    let finish = hook_with_group(
        args,
        leg,
        next_attempt,
        checkout,
        allow_shas.clone(),
        group,
        followup.take(),
    );
    let finish = if value["role"] == "review" {
        crate::review_cargo::finishing(state_of(record), run_id, &launch.env, finish)
    } else {
        finish
    };
    Ok(RunSpec {
        run_id: run_id.into(),
        job_id,
        program: launch.argv[0].clone().into(),
        args: launch.argv[1..].iter().map(Into::into).collect(),
        cwd: launch.cwd,
        env: launch
            .env
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect(),
        stdin: launch.stdin.map(String::into_bytes),
        base: Default::default(),
        events: vec![],
        finish: Some(finish),
        allow_shas,
    })
}

pub(crate) fn witness(record: &mut RunRecord, leg: &Value, attempt: u32) {
    // Claude's init metadata is response-side evidence. Never infer a witness
    // from the requested model, review prose, or child-writable database.
    if leg["harness"] != "claude" || crate::cli_review::eligible(leg) {
        return;
    }
    let models: std::collections::BTreeSet<String> = record
        .get("stdout_tail")
        .and_then(Value::as_str)
        .unwrap_or("")
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["type"] == "system" && event["subtype"] == "init")
        .filter_map(|event| {
            event["model"]
                .as_str()
                .filter(|model| !model.trim().is_empty())
                .map(str::to_owned)
        })
        .collect();
    if models.len() != 1 {
        return;
    }
    let model = models.into_iter().next().unwrap();
    record.set("served_model", json!(model));
    record.set("served_family", json!("anthropic"));
    record.set("witness_kind", json!("native_harness"));
    record.set("request_side_model", leg["model"].clone());
    record.set("served_witness_reason", json!("claude system init model"));
    let mut attempts = record.get("attempts").cloned().unwrap_or(json!([]));
    if let Some(row) = attempts
        .as_array_mut()
        .and_then(|a| a.get_mut(attempt as usize - 1))
    {
        for key in [
            "served_model",
            "served_family",
            "witness_kind",
            "request_side_model",
            "served_witness_reason",
        ] {
            row[key] = record.get(key).cloned().unwrap_or(Value::Null);
        }
        record.set("attempts", attempts);
    }
}

#[cfg(test)]
#[path = "review_retry/tests.rs"]
mod tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "review_retry_cargo_tests.rs"]
mod cargo_tests;

#[cfg(test)]
#[path = "review_retry_claude_tests.rs"]
mod claude_tests;
