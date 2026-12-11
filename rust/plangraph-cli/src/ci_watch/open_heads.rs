//! Read-only observations of CI on open pull-request heads.
use super::{failed, github, load_tasks, sweep, Gh, Github, Result};
use serde_json::Value;
use std::{collections::BTreeSet, path::Path};

/// Resolve the configured repository through the same origin CI Watch uses.
pub(crate) fn github() -> Result<Gh> {
    let origin = github::command("git", &["remote", "get-url", "origin"])?;
    Ok(Gh {
        repo: github::repository(&origin)?,
    })
}

/// Read the latest check runs on each open main-bound head CI Watch handles.
pub(crate) fn open_heads(gh: &mut impl Github) -> Result<Vec<Value>> {
    let pulls = gh.pages("pulls?state=open&base=main&per_page=100", None)?;
    let mut heads = Vec::new();
    for pr in pulls {
        let base = pr["base"]["ref"].as_str().ok_or("pull missing base")?;
        if base == "main" && !sweep::is_probe(&pr) {
            heads.push(pr);
        }
    }
    Ok(heads)
}

/// Pair each recent failing job with existing CI Watch fix keys for that job.
pub(crate) fn failed_jobs(
    gh: &mut impl Github,
    ci_state: &Path,
    recent: impl Fn(&Value) -> Result<bool>,
) -> Result<Vec<(String, Vec<String>)>> {
    let mut failed_jobs = Vec::new();
    let mut seen = BTreeSet::new();
    let tasks = load_tasks(&ci_state.join("tasks.jsonl"))?;
    for pull in open_heads(gh)? {
        let pr = pull["number"].as_u64().ok_or("missing pull number")?;
        let head = pull["head"]["sha"].as_str().ok_or("missing pull head")?;
        let checks = gh.pages(
            &format!("commits/{head}/check-runs?filter=latest&per_page=100"),
            Some("check_runs"),
        )?;
        for check in checks {
            if !failed(&check) || check["head_sha"] != head || !recent(&check["completed_at"])? {
                continue;
            }
            let id = check["id"].as_u64().ok_or("check missing id")?;
            if !seen.insert(id) {
                continue;
            }
            let job = check["name"].as_str().ok_or("check missing name")?;
            let keys = tasks
                .values()
                .filter(|task| {
                    task.pr == Some(pr) && task.sha.as_deref() == Some(head) && task.job == job
                })
                .map(|task| task.keeper_key.clone().unwrap_or_else(|| task.key.clone()))
                .collect();
            failed_jobs.push((format!("CI job {job} failed"), keys));
        }
    }
    Ok(failed_jobs)
}
