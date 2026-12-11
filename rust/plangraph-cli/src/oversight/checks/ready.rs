use super::{Context, Observation};
use crate::ci_watch::{
    github::Github,
    open_heads::{github, open_heads},
};
use crate::oversight::{
    clock::timestamp,
    finding::{Severity, Signal},
    inbox::{entries, read_json},
};
use chrono::{DateTime, SecondsFormat};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(in crate::oversight) const ID: &str = "pr.ready";
const HOUR: i64 = 3600;

/// Report each exact head that has had a green required rollup and an ACCEPT for an hour.
pub(super) fn evaluate(ctx: &Context<'_>) -> Result<Observation, String> {
    let mut gh = github()?;
    let pulls = open_heads(&mut gh)?;
    let mut signals = Vec::new();
    if !pulls.is_empty() {
        let receipts = receipts(&ctx.home.join(".local/state/plangraph/runs"))?;
        let required = required_checks(&mut gh)?;
        let mut emitted = BTreeSet::new();
        for pr in &pulls {
            if pr["draft"].as_bool().ok_or("pull missing draft status")? {
                continue;
            }
            let head = pr["head"]["sha"].as_str().ok_or("pull missing head")?;
            let id = pr["number"].as_u64().ok_or("pull missing number")?;
            let accepted = if pr["head"]["ref"]
                .as_str()
                .is_some_and(|branch| branch.starts_with("land/train-"))
            {
                crate::land::delta::accepted_at(ctx.home, head)?
            } else {
                receipts.get(head).copied()
            };
            let Some(accepted) = accepted else {
                continue;
            };
            if ctx.now.saturating_sub(accepted) <= HOUR || emitted.contains(head) {
                continue;
            }
            let relation = gh.value(&format!("compare/main...{head}"))?;
            match relation["status"].as_str() {
                Some("identical" | "behind") => continue,
                Some("ahead" | "diverged") => (),
                _ => return Err("cannot determine whether head is folded".into()),
            }
            let Some(green) = green_since(&mut gh, head, &required)? else {
                continue;
            };
            let since = accepted.max(green);
            if ctx.now.saturating_sub(since) <= HOUR {
                continue;
            }
            emitted.insert(head);
            let at = timestamp(since).to_rfc3339_opts(SecondsFormat::Secs, true);
            let mut signal = Signal::new(
                head,
                Severity::Warn,
                &format!("READY {id} {head} since {at}: merge?"),
            );
            signal.window_count = Some(1);
            signal.evidence = json!({"pr":id,"head":head,"since":at});
            signals.push(signal);
        }
    }
    Ok(Observation {
        signals,
        complete: true,
        blind: None,
        data: Value::Null,
    })
}

/// Load dated, accepted heads from native writer review receipts.
fn receipts(root: &Path) -> Result<BTreeMap<String, i64>, String> {
    if !root.is_dir() {
        return Err("acceptance record directory unavailable".into());
    }
    let mut accepted = BTreeMap::<String, i64>::new();
    for dir in entries(root, true)? {
        let Some(row) = read_json::<Value>(&dir.join("record.json"))? else {
            continue;
        };
        if let Some(reviews) = row["reviews"].as_array() {
            for review in reviews {
                let receipt = &review["head_acceptance"];
                if review["verdict"] == "ACCEPT"
                    && receipt["head"] == review["head"]
                    && receipt["seat_runs"]
                        .as_array()
                        .is_some_and(|seats| !seats.is_empty())
                {
                    add_receipt(&mut accepted, &receipt["head"], &receipt["accepted_at"])?;
                }
            }
        }
    }
    Ok(accepted)
}

/// Record the earliest verified acceptance of an immutable head.
fn add_receipt(
    receipts: &mut BTreeMap<String, i64>,
    head: &Value,
    at: &Value,
) -> Result<(), String> {
    let head = head
        .as_str()
        .filter(|s| s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .ok_or("invalid acceptance head")?;
    let at = at.as_f64().ok_or("acceptance receipt missing timestamp")? as i64;
    receipts
        .entry(head.into())
        .and_modify(|prior| *prior = (*prior).min(at))
        .or_insert(at);
    Ok(())
}

type Required = Vec<(String, Option<u64>)>;

/// Read the branch's required contexts and app restrictions.
fn required_checks(gh: &mut impl Github) -> Result<Required, String> {
    let settings = gh.value("branches/main/protection/required_status_checks")?;
    let required = settings["checks"]
        .as_array()
        .ok_or("main required checks unavailable")?;
    required
        .iter()
        .map(|row| {
            Ok((
                row["context"]
                    .as_str()
                    .ok_or("required check missing name")?
                    .into(),
                row["app_id"].as_u64(),
            ))
        })
        .collect()
}

/// Return the most recent success time across the exact head's required contexts.
fn green_since(
    gh: &mut impl Github,
    head: &str,
    required: &Required,
) -> Result<Option<i64>, String> {
    if required.is_empty() {
        return Ok(None);
    }
    let checks = gh.pages(
        &format!("commits/{head}/check-runs?filter=latest&per_page=100"),
        Some("check_runs"),
    )?;
    let statuses = if required.iter().any(|(_, app)| app.is_none()) {
        gh.pages(&format!("commits/{head}/statuses?per_page=100"), None)?
    } else {
        Vec::new()
    };
    let mut last = 0;
    for (name, app) in required {
        let mut times = Vec::new();
        for check in checks.iter().filter(|check| {
            check["head_sha"] == head
                && check["name"] == name.as_str()
                && app.is_none_or(|id| check["app"]["id"] == id)
        }) {
            if check["status"] != "completed" || check["conclusion"] != "success" {
                return Ok(None);
            }
            times.push(check_time(&check["completed_at"])?);
        }
        if app.is_none() {
            if let Some(status) = statuses
                .iter()
                .find(|status| status["context"] == name.as_str())
            {
                if status["state"] != "success" {
                    return Ok(None);
                }
                times.push(check_time(&status["updated_at"])?);
            }
        }
        let Some(latest) = times.into_iter().max() else {
            return Ok(None);
        };
        last = last.max(latest);
    }
    Ok(Some(last))
}

/// Read an exact check or status timestamp.
fn check_time(value: &Value) -> Result<i64, String> {
    value
        .as_str()
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.timestamp())
        .ok_or_else(|| "successful check missing completion time".into())
}
