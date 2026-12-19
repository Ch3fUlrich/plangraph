//! Shared entry point for submitting a pinned review to the split executor.
use super::{measure_review_patches, plan_review_parts, ReviewLimits};
use crate::batch_steps::{ReviewRouteCause, ReviewRouteKind, ReviewRouteStage};
use serde_json::{json, Value};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

/// Load review part policy next to the other reviewer reliability settings.
pub fn configured_review_parts() -> Value {
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os(if cfg!(windows) { "APPDATA" } else { "HOME" })
                .map(|root| std::path::PathBuf::from(root).join(".config"))
        });
    root.and_then(|root| std::fs::read(root.join("plangraph/reliability.json")).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|doc| doc.get("review_parts").cloned())
        .unwrap_or(Value::Null)
}

/// Detect when the common tool-review policy requires the split executor.
pub fn needs_review_parts(repo: &Path, base: &str, head: &str) -> Result<bool, String> {
    let files = measure_review_patches(repo, base, head, None)?;
    let policy = configured_review_parts();
    let limits = preview_limits(&policy);
    let plan = plan_review_parts(base, head, &files, limits, &Value::Null, "", false, false)?;
    Ok(plan.manifest.parts.len() > 1 || files.iter().any(|file| file.omitted))
}

/// Apply the tightest configured limits before a live route selects the review legs.
pub fn preview_limits(policy: &Value) -> ReviewLimits {
    let mut limits = ReviewLimits::from_policy(policy, &Value::Null);
    limits.max_changed_lines = limits
        .max_changed_lines
        .min(crate::review_leg_limits::ReviewLegLimits::preview_changed_lines());
    if let Some(overrides) = policy["legs"].as_object() {
        for id in overrides.keys() {
            let next = ReviewLimits::from_policy(policy, &json!({"id":id}));
            limits = limits.restrict(next);
        }
    }
    limits
}

/// The split supervisor's typed policy refusal or an ordinary dispatch failure.
#[derive(Debug)]
pub enum ReviewPartsError {
    Refused(ReviewRouteCause),
    Command(String),
}

impl From<ReviewPartsError> for String {
    /// Preserve the original diagnostic for ordinary CLI and train callers.
    fn from(error: ReviewPartsError) -> String {
        match error {
            ReviewPartsError::Command(reason) => reason,
            ReviewPartsError::Refused(cause) => cause
                .reasons
                .first()
                .and_then(|reason| reason["diagnostic"].as_str())
                .map_or(cause.reason, str::to_owned),
        }
    }
}

/// Send a pinned split request while preserving the supervisor's ordinary diagnostic.
pub fn dispatch_review_parts(
    checkout: &Path,
    card: Value,
    prompt: &str,
    writers: &[String],
    wait_seconds: u64,
    dry: bool,
) -> Result<Value, String> {
    dispatch_review_parts_typed(checkout, card, prompt, writers, wait_seconds, dry)
        .map_err(String::from)
}

/// Send a pinned split request and decode the trusted supervisor's typed response.
pub fn dispatch_review_parts_typed(
    checkout: &Path,
    mut card: Value,
    prompt: &str,
    writers: &[String],
    wait_seconds: u64,
    dry: bool,
) -> Result<Value, ReviewPartsError> {
    card["review_parts"] = json!(true);
    card["review_checkout"] = json!(checkout);
    let args = json!({
        "role":"review", "verbose":true, "card":card, "prompt":prompt,
        "writer_families":writers, "wait_seconds":wait_seconds, "dry_run":dry
    });
    dispatch(&args)
}

/// Preview the supervisor route, or return no preview when no supervisor is listening.
pub fn supervisor_review_route(card: &Value, writers: &[String]) -> Result<Option<Value>, String> {
    let response = request(
        "review-route",
        &json!({"role":"review","card":card,"writer_families":writers,"verbose":true}),
    )?;
    Ok((response["supervisor_unavailable"] != true).then_some(response))
}

/// Submit ordinary seats over the same transport as split seats.
pub fn dispatch_review_seats(
    card: &Value,
    prompt: &str,
    writers: &[String],
    wait_seconds: u64,
    dry: bool,
    leg: Option<&str>,
    seats: bool,
) -> Result<Value, String> {
    let mut card = card.clone();
    card["review_parts"] = json!(false);
    let mut args = json!({
        "role":"review", "verbose":true, "card":card, "prompt":prompt,
        "writer_families":writers, "wait_seconds":wait_seconds, "dry_run":dry, "seats":seats
    });
    if let Some(leg) = leg {
        args["leg"] = json!(leg);
        args["no_fallthrough"] = json!(true);
    }
    dispatch(&args).map_err(String::from)
}

/// Return a recognizable refusal when no seat request reached the supervisor.
fn dispatch(args: &Value) -> Result<Value, ReviewPartsError> {
    let response = request("review-parts", args)?;
    if response["supervisor_unavailable"] == true {
        return Err(ReviewPartsError::Command(
            "split review supervisor: review prelaunch: supervisor unavailable".into(),
        ));
    }
    Ok(response)
}

/// Check whether dispatch failed before a request could reach the supervisor.
pub fn dispatch_prelaunch(error: &str) -> bool {
    error.starts_with("split review supervisor: review prelaunch: ")
        || error.starts_with("could not reach split review supervisor: ")
}

/// Use the installed client to preserve the local supervisor's ownership of seats.
fn request(verb: &str, args: &Value) -> Result<Value, ReviewPartsError> {
    let command = ReviewPartsError::Command;
    let mut child = Command::new("pg-spawnd")
        .arg(verb)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| command(format!("could not reach split review supervisor: {error}")))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let sent = write!(stdin, "{args}");
    drop(stdin);
    let result = child
        .wait_with_output()
        .map_err(|error| command(error.to_string()))?;
    sent.map_err(|error| command(error.to_string()))?;
    if !result.status.success() {
        return Err(command(format!(
            "split review supervisor: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        )));
    }
    let response: Value = serde_json::from_slice(&result.stdout)
        .map_err(|error| command(format!("invalid split review receipt: {error}")))?;
    if response["status"] == "review_route_refusal" {
        let cause: ReviewRouteCause = serde_json::from_value(response["cause"].clone())
            .map_err(|error| command(format!("invalid split review refusal: {error}")))?;
        if cause.kind == ReviewRouteKind::Policy
            && cause.stage == ReviewRouteStage::SplitDispatch
            && cause.reason == "required_review_family_unavailable"
            && cause.valid()
        {
            return Err(ReviewPartsError::Refused(cause));
        }
        return Err(command("unrecognized split review refusal".into()));
    }
    Ok(response)
}
