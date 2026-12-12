//! Required status observations for accepted pull requests.
use super::{conflict_paths, number, sha, Status};
use crate::ci_watch::github::Github;
use serde_json::Value;
use std::path::Path;

pub(super) type Required = Vec<(String, Option<u64>)>;

/// Read the branch's required contexts and app restrictions.
pub(super) fn required_checks(gh: &mut impl Github) -> Result<Required, String> {
    let settings = gh.value("branches/main/protection/required_status_checks")?;
    let mut required: Required = settings["checks"]
        .as_array()
        .ok_or("main required checks unavailable")?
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
        .collect::<Result<_, String>>()?;
    if let Some(contexts) = settings["contexts"].as_array() {
        for context in contexts {
            let name = context.as_str().ok_or("required context missing name")?;
            if !required.iter().any(|(listed, _)| listed == name) {
                required.push((name.into(), None));
            }
        }
    }
    Ok(required)
}

pub(super) enum Gate {
    Green(Option<i64>),
    Red(String),
    Pending,
}

/// Require a complete green observation through the same gate as the accepted-head checks.
pub(crate) fn release_gate(gh: &mut impl Github, head: &str) -> Result<bool, String> {
    let required = required_checks(gh)?;
    match gates(gh, head, &required)? {
        Gate::Green(_) => Ok(true),
        Gate::Red(name) => Err(format!("required check {name} failed")),
        Gate::Pending => Ok(false),
    }
}

/// Confirm the live PR head, then report its gate state and the latest required success time.
pub(super) fn pull_status(
    repo: &Path,
    gh: &mut impl Github,
    pr: &Value,
    head: &str,
    required: &mut Option<Required>,
) -> Result<(Status, Option<i64>), String> {
    let id = number(pr)?;
    if pr["draft"] == true {
        return Ok((Status::Draft(id), None));
    }
    let detail = gh.value(&format!("pulls/{id}"))?;
    if detail["state"] != "open" || detail["head"]["sha"] != head {
        return Ok((Status::Pending(id), None));
    }
    if detail["draft"] == true {
        return Ok((Status::Draft(id), None));
    }
    if detail["mergeable"] == false {
        let files = sha(&detail["base"]["sha"])
            .map(|base| conflict_paths(repo, base, head))
            .unwrap_or_default();
        return Ok((Status::Conflict(id, files), None));
    }
    if required.is_none() {
        *required = Some(required_checks(gh)?);
    }
    Ok(match gates(gh, head, required.as_deref().unwrap_or(&[]))? {
        Gate::Red(name) => (Status::Red(id, name), None),
        Gate::Green(at) if detail["mergeable"] == true => (Status::Ready(id), at),
        _ => (Status::Pending(id), None),
    })
}

/// Name a failing required context for the exact head even when another context is still pending.
pub(super) fn gates(
    gh: &mut impl Github,
    head: &str,
    required: &[(String, Option<u64>)],
) -> Result<Gate, String> {
    if required.is_empty() {
        return Ok(Gate::Pending);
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
    let mut pending = false;
    let mut green_at = Some(i64::MIN);
    for (name, app) in required {
        let mut green = false;
        for check in checks.iter().filter(|check| {
            check["head_sha"] == head
                && check["name"] == name.as_str()
                && app.is_none_or(|id| check["app"]["id"] == id)
        }) {
            if check["status"] != "completed" {
                pending = true;
            } else if matches!(
                check["conclusion"].as_str(),
                Some("failure" | "cancelled" | "timed_out" | "action_required" | "startup_failure")
            ) {
                return Ok(Gate::Red(name.clone()));
            } else if check["conclusion"] == "success" {
                green = true;
                green_at = latest_success(green_at, &check["completed_at"]);
            } else {
                pending = true;
            }
        }
        if app.is_none() {
            if let Some(status) = statuses
                .iter()
                .find(|status| status["context"] == name.as_str())
            {
                match status["state"].as_str() {
                    Some("success") => {
                        green = true;
                        green_at = latest_success(green_at, &status["updated_at"]);
                    }
                    Some("error" | "failure") => return Ok(Gate::Red(name.clone())),
                    _ => pending = true,
                }
            }
        }
        pending |= !green;
    }
    Ok(if pending {
        Gate::Pending
    } else {
        Gate::Green(green_at)
    })
}

/// A missing success timestamp leaves the green gate usable without proving its age.
fn latest_success(latest: Option<i64>, timestamp: &Value) -> Option<i64> {
    let completed = chrono::DateTime::parse_from_rfc3339(timestamp.as_str()?).ok()?;
    Some(latest?.max(completed.timestamp()))
}
