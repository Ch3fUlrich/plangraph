//! Cancels the CI-FIX items of pull requests that closed, turned into a probe, or moved to a new head.
use super::github::Github;
use super::keeper::Cancellation;
use super::{load_tasks, read, save, update_tasks, Result, Task};
use crate::atomic;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// Where the failures of a pull request go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lane {
    /// A CI-FIX item in the keeper (or the batch writer that owns the pull request).
    Fix,
    /// A landing train (`land/*` branch): only the writer recorded for it hears of a failure.
    Owner,
    /// A draft or `CI probe:` pull request: its own writer handles it.
    None,
}

/// Whether a pull request is reserved for an operator's CI probe.
pub(super) fn is_probe(pr: &Value) -> bool {
    pr["title"].as_str().is_some_and(|title| {
        title
            .trim_start()
            .to_ascii_lowercase()
            .starts_with("ci probe:")
    })
}

pub(super) fn lane(pr: &Value) -> Lane {
    if pr["draft"].as_bool().unwrap_or(false) || is_probe(pr) {
        Lane::None
    } else if pr["head"]["ref"]
        .as_str()
        .is_some_and(|branch| branch.starts_with("land/"))
    {
        Lane::Owner
    } else {
        Lane::Fix
    }
}

/// True when no CI-FIX item may exist for the pull request.
pub(super) fn not_a_fix_lane_pr(pr: &Value) -> bool {
    lane(pr) != Lane::Fix
}

/// The head commit of the run that filed `task`: stored on new rows, read from the run for rows
/// written before the head was stored. `None` when GitHub cannot say; the row then stays.
fn failing_sha(gh: &mut impl Github, task: &Task) -> Option<String> {
    task.sha.clone().or_else(|| {
        gh.value(&format!("actions/runs/{}", task.run_id)).ok()?["head_sha"]
            .as_str()
            .map(str::to_owned)
    })
}

/// The keeper keys a row can have an item under: the delivered one, else the lane key and its
/// successor lane for the failing run (a create whose reply was lost leaves `keeper_defined` false).
fn keeper_keys(task: &Task) -> Vec<String> {
    match task.keeper_defined {
        true => vec![task.keeper_key.clone().unwrap_or_else(|| task.key.clone())],
        false => {
            let mut keys: Vec<String> = task.keeper_key.iter().cloned().collect();
            for key in [task.key.clone(), format!("{}-R{}", task.key, task.run_id)] {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
            keys
        }
    }
}

/// Cancels every tracked CI-FIX item whose pull request is no longer a live fix-lane pull request or
/// whose head moved. A quarantined key is only looked up until it becomes terminal.
pub(super) fn sweep(
    gh: &mut impl Github,
    dir: &Path,
    dry: bool,
    mut cancel: impl FnMut(&str, Option<&str>) -> Result<Cancellation>,
) -> Result<Vec<String>> {
    let path = dir.join("tasks.jsonl");
    if !path.exists() {
        return Ok(Vec::new());
    }
    let _lock = if dry {
        None
    } else {
        Some(atomic::lock(&dir.join("scan")).map_err(|e| e.to_string())?)
    };
    let mut tasks = load_tasks(&path)?;
    if tasks.values().all(|t| t.pr.is_none()) {
        return Ok(Vec::new());
    }
    let refusals_path = dir.join("cancel-active-dependents.json");
    let mut refusals: BTreeMap<String, i64> = read(&refusals_path)?;
    let mut live = BTreeMap::new();
    for pr in gh.pages("pulls?state=open&per_page=100", None)? {
        if !not_a_fix_lane_pr(&pr) {
            if let (Some(number), Some(sha)) = (pr["number"].as_u64(), pr["head"]["sha"].as_str()) {
                live.insert(number, sha.to_owned());
            }
        }
    }
    let mut output = Vec::new();
    let mut removed: Vec<String> = Vec::new();
    let mut heads: Vec<(String, String)> = Vec::new();
    for task in tasks.clone().into_values() {
        let Some(pr) = task.pr else { continue };
        let reason = match live.get(&pr) {
            None => {
                format!("pull request #{pr} is closed or is a draft, CI probe or landing train")
            }
            Some(now) => {
                let then = failing_sha(gh, &task);
                // A row from before the head was stored keeps what the run told us, so the scan can
                // tell a new run on the same head from a moved head.
                if task.sha.is_none() && then.is_some() && !dry {
                    if let Some(row) = tasks.get_mut(&task.key) {
                        row.sha = then.clone();
                        heads.extend(then.clone().map(|sha| (task.key.clone(), sha)));
                    }
                }
                match then {
                    Some(then) if &then != now => {
                        format!("pull request #{pr} head moved on from the failing run's head")
                    }
                    _ => continue,
                }
            }
        };
        let keys = keeper_keys(&task);
        if dry || keys.iter().all(|key| !refusals.contains_key(key)) {
            output.push(format!(
                "{}cancel: {} ({reason})",
                if dry { "would " } else { "" },
                task.key
            ));
        }
        if dry {
            continue;
        }
        // Every key the item can live under is closed (a missing or finished item counts as closed), so
        // an item whose creation reply was lost is not left open behind a deleted row.
        let mut done = true;
        let mut pending = false;
        for key in keys {
            let quarantined = refusals.contains_key(&key);
            match cancel(&key, (!quarantined).then_some(reason.as_str())) {
                Ok(Cancellation::Closed) => {
                    if refusals.remove(&key).is_some() {
                        save(&refusals_path, &refusals)?;
                    }
                }
                Ok(Cancellation::ActiveDependents) => {
                    done = false;
                    if !quarantined {
                        refusals.insert(key.clone(), chrono::Utc::now().timestamp());
                        save(&refusals_path, &refusals)?;
                        output.push(format!(
                            "cancel refused: {key}: HTTP 409 conflict (active dependents)"
                        ));
                    }
                }
                Ok(Cancellation::Open) => done = false,
                Err(_) => {
                    done = false;
                    pending = true;
                }
            }
        }
        if done {
            tasks.remove(&task.key);
            removed.push(task.key.clone());
        } else if pending {
            output.push(format!("cancel pending: {}", task.key));
        }
    }
    if !removed.is_empty() || !heads.is_empty() {
        // Only this pass's changes are applied, to the ledger as it is now (another pass may have
        // changed other rows while the keeper calls ran).
        update_tasks(&path, |rows| {
            for (key, sha) in heads {
                if let Some(row) = rows.get_mut(&key).filter(|row| row.sha.is_none()) {
                    row.sha = Some(sha);
                }
            }
            for key in removed {
                rows.remove(&key);
            }
        })?;
    }
    Ok(output)
}
