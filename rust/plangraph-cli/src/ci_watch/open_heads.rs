//! Read-only observations of CI on open pull-request heads.
use super::{failed, fix_key, github, load_tasks, sweep, Gh, Github, Result};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

/// Match named CI Watch failures to PRs at the exact heads frozen in a train.
pub(crate) fn part_failure_owners(
    home: &Path,
    repo: &str,
    heads: &BTreeMap<u64, &str>,
) -> Result<BTreeMap<String, BTreeSet<u64>>> {
    let tasks = load_tasks(&home.join(".local/state/plangraph/ci-watch/tasks.jsonl"))?;
    let mut owners = BTreeMap::<String, BTreeSet<u64>>::new();
    for task in tasks.into_values() {
        let Some((pr, &head)) = task.pr.and_then(|pr| heads.get(&pr).map(|head| (pr, head))) else {
            continue;
        };
        let seen = task.sha.as_deref() == Some(head)
            || task
                .sightings
                .iter()
                .any(|row| row.sha.as_deref() == Some(head));
        if seen
            && task.test != fix_key::JOB_FAILURE
            && fix_key::matches_episode(&task.key, &fix_key::fix_key(repo, &task.head, &task.test))
        {
            owners.entry(task.test).or_default().insert(pr);
        }
    }
    Ok(owners)
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ci_watch::{save_tasks, Sighting, Task};

    #[test]
    fn part_failure_owners_require_a_named_test_at_the_frozen_pr_head_in_the_same_repo() {
        let home = tempfile::tempdir().unwrap();
        let ledger = home
            .path()
            .join(".local/state/plangraph/ci-watch/tasks.jsonl");
        std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
        let row = |repo, pr, test: &str, sha: &str| {
            let head = format!("part/{pr}");
            let key = fix_key::fix_key(repo, &head, test);
            Task {
                key,
                head,
                pr: Some(pr),
                run_id: 1,
                job: "Tests".into(),
                test: test.into(),
                excerpt: String::new(),
                priority: 0,
                keeper_defined: false,
                keeper_key: None,
                sha: Some(sha.into()),
                sightings: Vec::new(),
            }
        };
        let repo = "example/repo";
        let mut recorded = row(repo, 1, "test_case.py::test_a", "newer");
        recorded.key.push_str("-e2");
        recorded.sightings.push(Sighting {
            run_id: 2,
            sha: Some("frozen".into()),
        });
        let tasks = [
            recorded,
            row(repo, 2, "test_case.py::test_a", "stale"),
            row(repo, 3, "test_case.py::test_a", "frozen"),
            row("example/other", 2, "test_case.py::test_a", "frozen"),
            row(repo, 1, fix_key::JOB_FAILURE, "frozen"),
        ];
        save_tasks(
            &ledger,
            &tasks
                .into_iter()
                .map(|task| (task.key.clone(), task))
                .collect(),
        )
        .unwrap();
        let heads = BTreeMap::from([(1, "frozen"), (2, "frozen")]);
        assert_eq!(
            part_failure_owners(home.path(), repo, &heads).unwrap(),
            BTreeMap::from([("test_case.py::test_a".into(), BTreeSet::from([1]))])
        );
    }
}
