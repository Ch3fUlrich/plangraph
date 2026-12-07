use super::main_freeze::Diagnosis;
use super::{Result, Sighting, Task};
use sha2::{Digest, Sha256};

const MAX_SIGHTINGS: usize = 20;

/// Stable keeper key for a failing `(repo, head, test)` signature.
pub(super) fn fix_key(repo: &str, head: &str, test: &str) -> String {
    let digest = Sha256::digest(format!("{repo}\0{head}\0{test}").as_bytes());
    format!("plangraph:CI-FIX-{digest:x}")
}

/// First diagnosed failing test, or `<job-failure>` when no test name was extracted.
pub(super) fn test_name(diagnosis: &Diagnosis) -> String {
    diagnosis
        .tests
        .first()
        .cloned()
        .unwrap_or_else(|| "<job-failure>".into())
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
