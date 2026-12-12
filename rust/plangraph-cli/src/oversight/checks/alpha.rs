//! Findings for writer intake and capacity left unused despite ready work.
use super::{Context, Observation};
use crate::land::git;
use crate::oversight::{
    finding::{Severity, Signal},
    inbox::{entries, read_json},
};
use serde_json::{json, Value};
use std::path::Path;

pub(in crate::oversight) const ID: &str = "alpha.intake";
const FIFTEEN_MINUTES: i64 = 900;

/// Project terminal writer rows and the feeder's latest continuous idle span into findings.
pub(super) fn evaluate(ctx: &Context<'_>) -> Result<Observation, String> {
    let repo = ctx
        .env
        .get("PG_ALPHA_REPO")
        .map_or(Path::new("."), Path::new);
    let state = ctx.home.join(".local/state/plangraph");
    let common = git::out(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let local_alpha = git::out(repo, &["rev-parse", "--verify", "refs/heads/alpha"]).ok();
    let remote_alpha = git::out(
        repo,
        &["rev-parse", "--verify", "refs/remotes/origin/alpha"],
    )
    .ok();
    let mut signals = Vec::new();
    for path in entries(&state.join("runs"), true)? {
        let Some(record) = read_json::<Value>(&path.join("record.json"))? else {
            continue;
        };
        let intake = &record["alpha"];
        if intake.is_null() {
            continue;
        }
        let mut event = intake.clone();
        event["at"] = json!(record["ended"].as_f64().unwrap_or(0.0) as i64);
        let head = event["writer"]
            .as_str()
            .ok_or("alpha intake missing writer head")?;
        let verified = &event["verification"];
        if verified["state"] == "red" {
            let check_head = verified["head"]
                .as_str()
                .ok_or("alpha verification missing head")?;
            let mut signal =
                Signal::new(check_head, Severity::Warn, "joined alpha checks regressed");
            signal.evidence = verified.clone();
            signals.push(signal);
        }
        let alpha = if event["publication_error"].is_null() {
            remote_alpha.as_ref().or(local_alpha.as_ref())
        } else {
            remote_alpha.as_ref()
        };
        if alpha.is_some_and(|tip| git::is_ancestor(repo, head, tip).unwrap_or(false)) {
            continue;
        }
        if event["state"] != "conflict" {
            event["state"] = json!("pending");
        }
        if let Some(signal) = head_alarm(&event, ctx.now) {
            signals.push(signal);
        }
    }
    let pending = Path::new(&common).join("plangraph/alpha");
    for path in entries(&pending, false)? {
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        if let Some(row) = read_json::<Value>(&path)? {
            if row["state"] == "conflict" {
                let already_integrated = row["writer"]
                    .as_str()
                    .zip(local_alpha.as_deref())
                    .is_some_and(|(head, tip)| git::is_ancestor(repo, head, tip).unwrap_or(false));
                if !already_integrated {
                    signals.extend(head_alarm(&row, ctx.now));
                }
            }
        }
    }
    Ok(Observation {
        data: json!(signals.len()),
        signals,
        complete: true,
        blind: None,
    })
}

/// Conflicts are immediate findings. Other pending writer heads get fifteen minutes.
fn head_alarm(row: &Value, now: i64) -> Option<Signal> {
    let writer = row["writer"].as_str()?;
    let age = now.saturating_sub(row["at"].as_i64().filter(|at| *at > 0)?);
    let reason = match row["state"].as_str()? {
        "conflict" => format!("writer {writer} conflicts with alpha {}", row["before"]),
        "pending" if age >= FIFTEEN_MINUTES => {
            format!("writer {writer} has spent {} min outside alpha", age / 60)
        }
        _ => return None,
    };
    let mut signal = Signal::new(writer, Severity::Warn, &reason);
    signal.evidence = row.clone();
    Some(signal)
}

/// Use only a fresh capacity sample and raise a finding once idle capacity persists.
pub(super) fn idle_alarm(row: &Value, now: i64) -> Option<Signal> {
    let age = now.saturating_sub(row["since"].as_i64()?);
    let freshness = now.saturating_sub(row["at"].as_i64()?);
    let free = row["free"].as_u64()?;
    if age < FIFTEEN_MINUTES || !(0..=300).contains(&freshness) || row["ready"] != true || free == 0
    {
        return None;
    }
    let subject = row["host"].as_str().map_or_else(
        || "writer-places".into(),
        |host| format!("writer-places:{host}"),
    );
    let mut signal = Signal::new(
        &subject,
        Severity::Warn,
        &format!(
            "{free} writer places idle with ready work for {} min",
            age / 60
        ),
    );
    signal.evidence = row.clone();
    Some(signal)
}

#[cfg(test)]
#[path = "alpha_tests.rs"]
mod tests;
