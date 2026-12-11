//! Required status observations for accepted pull requests.
use crate::ci_watch::github::Github;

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
    Green,
    Red(String),
    Pending,
}

/// Require a complete green observation through the same gate as the accepted-head checks.
pub(crate) fn release_gate(gh: &mut impl Github, head: &str) -> Result<(), String> {
    let required = required_checks(gh)?;
    match gates(gh, head, &required)? {
        Gate::Green => Ok(()),
        Gate::Red(name) => Err(format!("required check {name} failed")),
        Gate::Pending => Err("required checks are missing, incomplete or unavailable".into()),
    }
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
                    Some("success") => green = true,
                    Some("error" | "failure") => return Ok(Gate::Red(name.clone())),
                    _ => pending = true,
                }
            }
        }
        pending |= !green;
    }
    Ok(if pending { Gate::Pending } else { Gate::Green })
}
