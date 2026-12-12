use super::main_freeze::Diagnosis;
use super::{Result, Sighting, Task};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const MAX_SIGHTINGS: usize = 20;
pub(super) const JOB_FAILURE: &str = "<job-failure>";
pub(super) const WORKFLOW_JOB: &str = "<workflow>";

/// Stable keeper key for a failure signature on a repository and tracked ref.
pub(super) fn fix_key(repo: &str, head: &str, test: &str) -> String {
    let digest = Sha256::digest(format!("{repo}\0{head}\0{test}").as_bytes());
    format!("plangraph:CI-FIX-{digest:x}")
}

/// Pick a named test or identify the failed job when the logs contain no test name.
pub(super) fn diagnosed_failure(diagnosis: &Diagnosis) -> (&str, &str) {
    match diagnosis.tests.first() {
        Some(test) => ("main", test),
        None => (
            diagnosis
                .jobs_without_tests
                .first()
                .map_or(WORKFLOW_JOB, String::as_str),
            JOB_FAILURE,
        ),
    }
}

/// Build a test or job key without querying the task ledger.
fn failure_key(repo: &str, head: &str, job: &str, test: &str) -> String {
    if test == JOB_FAILURE {
        fix_key(repo, head, &format!("{JOB_FAILURE}\0{job}"))
    } else {
        fix_key(repo, head, test)
    }
}

/// Identify main rows for this repository, including legacy job and episode keys.
pub(super) fn belongs_to_main(repo: &str, task: &Task) -> bool {
    if task.head != "main" || task.pr.is_some() {
        return false;
    }
    let key = failure_key(repo, "main", &task.job, &task.test);
    let legacy = fix_key(repo, "main", &task.test);
    [key, legacy]
        .iter()
        .any(|key| matches_episode(&task.key, key))
}

/// Match a persisted fix key at its base or in a subsequent episode.
pub(super) fn matches_episode(key: &str, base: &str) -> bool {
    key.strip_prefix(base)
        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with("-e"))
}

/// Share an open key across the scanner and main-freeze, including older ledger rows.
pub(super) fn observed_key(
    repo: &str,
    head: &str,
    job: &str,
    test: &str,
    tasks: &BTreeMap<String, Task>,
) -> (String, bool) {
    let key = failure_key(repo, head, job, test);
    if tasks.contains_key(&key) {
        return (key, true);
    }
    let prefix = format!("{key}-e");
    if let Some((existing, _)) = tasks
        .range(prefix.clone()..)
        .next()
        .filter(|(existing, _)| existing.starts_with(&prefix))
    {
        return (existing.clone(), true);
    }
    if test == JOB_FAILURE {
        let legacy = fix_key(repo, head, test);
        if tasks.get(&legacy).is_some_and(|row| row.job == job) {
            return (legacy, true);
        }
    }
    (key, false)
}

/// Preserves prior sightings from `old` and appends `task`'s run once, keeping the newest 20.
pub(super) fn add_sighting(task: &mut Task, old: Option<&Task>) {
    let mut sightings = Vec::new();
    if let Some(prev) = old {
        if prev.sightings.is_empty() {
            sightings.push(Sighting {
                run_id: prev.run_id,
                sha: prev.sha.clone(),
            });
        } else {
            sightings.extend(prev.sightings.iter().cloned());
        }
    }
    if !sightings.iter().any(|s| s.run_id == task.run_id) {
        sightings.push(Sighting {
            run_id: task.run_id,
            sha: task.sha.clone(),
        });
    }
    if sightings.len() > MAX_SIGHTINGS {
        let drop = sightings.len() - MAX_SIGHTINGS;
        sightings.drain(..drop);
    }
    task.sightings = sightings;
}

/// Returns `sighting: <key> run <id>` when an existing row belongs to another run.
pub(super) fn sighting_line(task: &Task, old: Option<&Task>) -> Option<String> {
    old.filter(|t| t.run_id != task.run_id)
        .map(|_| format!("sighting: {} run {}", task.key, task.run_id))
}

/// Formats the scan log line: a sighting line on a new run for an open key, or the task JSON.
pub(super) fn task_output(task: &Task, old: Option<&Task>, dry: bool) -> Result<String> {
    if let Some(line) = sighting_line(task, old) {
        return Ok(line);
    }
    Ok(format!(
        "{}task: {}",
        if dry { "would upsert " } else { "" },
        serde_json::to_string(task).map_err(|e| e.to_string())?
    ))
}
