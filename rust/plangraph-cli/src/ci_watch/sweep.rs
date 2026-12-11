//! Cancels the CI-FIX items of pull requests that closed, turned into a probe, or moved to a new head.
use super::github::Github;
use super::keeper::Cancellation;
use super::{load_tasks, read, save, update_tasks, Result, Task};
use crate::atomic;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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

/// Pull request number from current or older ledger rows.
fn pull_request(task: &Task) -> Option<u64> {
    task.pr
        .or_else(|| task.head.strip_prefix("pr-")?.parse().ok())
}

/// Use only an explicit GO in the merge subject when asking keeper to repair dependents.
fn obsolete_pr_reason(gh: &mut impl Github, pr: u64) -> String {
    let fallback =
        || format!("pull request #{pr} is closed or is a draft, CI probe or landing train");
    let Ok(pull) = gh.value(&format!("pulls/{pr}")) else {
        return fallback();
    };
    if pull["merged"].as_bool() != Some(true) {
        return fallback();
    }
    let reason = format!("pull request #{pr} merged");
    let Some(sha) = pull["merge_commit_sha"]
        .as_str()
        .filter(|sha| sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()))
    else {
        return reason;
    };
    let Ok(merge) = gh.value(&format!("commits/{sha}")) else {
        return reason;
    };
    let subject = merge["commit"]["message"]
        .as_str()
        .unwrap_or_default()
        .lines()
        .next()
        .unwrap_or_default();
    static GO: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let go = GO.get_or_init(|| {
        regex::Regex::new(r"\bGO[ \t]+(D-[1-9][0-9]*)\b|\b(D-[1-9][0-9]*)[ \t]+GO\b").unwrap()
    });
    let mut decisions = go.captures_iter(subject).filter_map(|row| {
        row.get(1)
            .or_else(|| row.get(2))
            .map(|decision| decision.as_str())
    });
    match decisions.next() {
        Some(decision) if decisions.all(|other| other == decision) => {
            format!("{reason} (GO {decision})")
        }
        _ => reason,
    }
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum Refusal {
    Timestamp(i64),
    Recorded {
        at: i64,
        reason: String,
        attempted: String,
    },
}

struct CancelLedger {
    path: PathBuf,
    entries: BTreeMap<String, Refusal>,
    _lock: Option<std::fs::File>,
}

impl CancelLedger {
    /// Serialize keeper cancellation attempts shared by PR sweeps and main-freeze.
    fn load(dir: &Path, dry: bool) -> Result<Self> {
        let path = dir.join("cancel-active-dependents.json");
        let lock = if dry {
            None
        } else {
            Some(atomic::lock(&path).map_err(|error| error.to_string())?)
        };
        let entries = read(&path)?;
        Ok(Self {
            path,
            entries,
            _lock: lock,
        })
    }

    /// Consider a newly verified merge GO separately from an earlier refusal for ordinary closure.
    fn should_attempt(&self, key: &str, reason: &str) -> bool {
        match self.entries.get(key) {
            None => true,
            Some(previous) if reason.contains(" (GO D-") => {
                !matches!(previous, Refusal::Recorded { attempted, .. } if attempted == reason)
            }
            Some(_) => false,
        }
    }

    /// Cancel once for a permanent refusal and look up quarantined keys until they close.
    fn close(
        &mut self,
        key: &str,
        reason: &str,
        cancel: &mut impl FnMut(&str, Option<&str>) -> Result<Cancellation>,
        output: &mut Vec<String>,
    ) -> Result<bool> {
        let attempt = self.should_attempt(key, reason);
        match cancel(key, attempt.then_some(reason))? {
            Cancellation::Closed => {
                if self.entries.remove(key).is_some() {
                    save(&self.path, &self.entries)?;
                }
                Ok(true)
            }
            Cancellation::Refused(message) => {
                if attempt {
                    self.entries.insert(
                        key.to_owned(),
                        Refusal::Recorded {
                            at: chrono::Utc::now().timestamp(),
                            reason: message.clone(),
                            attempted: reason.to_owned(),
                        },
                    );
                    save(&self.path, &self.entries)?;
                    output.push(format!("cancel refused: {key}: {message}"));
                }
                Ok(false)
            }
            Cancellation::Open => Ok(false),
        }
    }
}

/// Close a main fix using the same durable refusal handling as obsolete PR items.
pub(super) fn close_main(
    dir: &Path,
    key: &str,
    mut cancel: impl FnMut(&str, Option<&str>) -> Result<Cancellation>,
) -> Result<bool> {
    let mut output = Vec::new();
    let closed = CancelLedger::load(dir, false)?.close(
        key,
        "main is green again (D-7203)",
        &mut cancel,
        &mut output,
    )?;
    for row in output {
        println!("{row}");
    }
    Ok(closed)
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
    if tasks.values().all(|task| pull_request(task).is_none()) {
        return Ok(Vec::new());
    }
    let mut refusals = CancelLedger::load(dir, dry)?;
    let mut obsolete = BTreeMap::new();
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
        let Some(pr) = pull_request(&task) else {
            continue;
        };
        let reason = match live.get(&pr) {
            None => obsolete
                .entry(pr)
                .or_insert_with(|| obsolete_pr_reason(gh, pr))
                .clone(),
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
        if dry || keys.iter().all(|key| refusals.should_attempt(key, &reason)) {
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
        for key in keys {
            match refusals.close(&key, &reason, &mut cancel, &mut output) {
                Ok(closed) => done &= closed,
                Err(error) => {
                    done = false;
                    output.push(format!("cancel pending: {key}: {error}"));
                }
            }
        }
        if done {
            tasks.remove(&task.key);
            removed.push(task.key.clone());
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
