//! Refuse a new CI run until the previous Tests failures pass on the candidate.

use super::git;
use crate::ci_watch::github::{self, Gh, Github};
use pg_worker_core::run::record_io::atomic_write_private;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

mod replay;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Receipt {
    branch: String,
    head: String,
    failed_head: String,
    run: u64,
    attempt: u64,
    jobs: Vec<u64>,
}

/// Match the full candidate and attempt identity, including the complete set of failed jobs.
fn require_receipt(expected: &Receipt, found: Option<&Receipt>) -> Result<(), String> {
    if found == Some(expected) {
        return Ok(());
    }
    Err(format!(
        "prior CI: {} attempt {} failed jobs {:?} on {}; run plangraph land-train replay-prior-ci --repo . --branch {} --head {} before starting full CI",
        expected.run, expected.attempt, expected.jobs, expected.branch, expected.branch, expected.head
    ))
}

/// Read every job in an exact attempt, checking the forge's count and unique IDs.
pub(super) fn attempt_jobs(
    gh: &mut impl Github,
    run: u64,
    attempt: u64,
) -> Result<Vec<Value>, String> {
    let mut rows = Vec::new();
    let mut ids = BTreeSet::new();
    let mut expected = None;
    for page in 1..=100 {
        let value = gh.value(&format!(
            "actions/runs/{run}/attempts/{attempt}/jobs?per_page=100&page={page}"
        ))?;
        let count = value["total_count"]
            .as_u64()
            .ok_or("missing attempt job count")?;
        if *expected.get_or_insert(count) != count {
            return Err("inconsistent attempt job count".into());
        }
        let batch = value["jobs"].as_array().ok_or("missing attempt job rows")?;
        for row in batch {
            if row["run_id"] != run || row["run_attempt"] != attempt {
                return Err("attempt job identity mismatch".into());
            }
            let id = row["id"]
                .as_u64()
                .filter(|id| *id > 0)
                .ok_or("missing job ID")?;
            if !ids.insert(id) {
                return Err("duplicate attempt job ID".into());
            }
        }
        rows.extend(batch.iter().cloned());
        if rows.len() as u64 == count {
            return Ok(rows);
        }
        if rows.len() as u64 > count || batch.len() < 100 {
            break;
        }
    }
    Err("incomplete attempt job rows".into())
}

/// Encode branch names as one API query value.
pub(super) fn query(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// Inspect the latest substantive completed attempt on the same repository and branch.
fn latest(
    gh: &mut impl Github,
    slug: &str,
    branch: &str,
    head: &str,
) -> Result<Option<(Receipt, Vec<Value>)>, String> {
    let runs = gh.pages(
        &format!(
            "actions/workflows/tests.yml/runs?branch={}&per_page=100",
            query(branch)
        ),
        Some("workflow_runs"),
    )?;
    let mut empty_failure = None;
    for run in runs {
        if run["head_branch"] != branch
            || !run["head_repository"]["full_name"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(slug))
        {
            continue;
        }
        let identity = |key| {
            run[key]
                .as_u64()
                .filter(|id| *id > 0)
                .ok_or("invalid Tests attempt identity")
        };
        let id = identity("id")?;
        let attempt = identity("run_attempt")?;
        let failed_head = run["head_sha"]
            .as_str()
            .filter(|sha| super::chain::full_sha(sha))
            .ok_or("invalid Tests head identity")?;
        let mut jobs = None;
        if crate::wait_ci::verified_non_test_run(
            id,
            Some(attempt),
            &run["event"],
            &run["display_title"],
            |_| {
                let rows = attempt_jobs(gh, id, attempt)?;
                let result = serde_json::json!({"total_count": rows.len(), "jobs": rows});
                jobs = Some(rows);
                Ok(result)
            },
        )? {
            continue;
        }
        for number in (1..=attempt).rev() {
            let prior;
            let row = if number == attempt {
                &run
            } else {
                prior = gh.value(&format!("actions/runs/{id}/attempts/{number}"))?;
                if prior["id"] != id
                    || prior["run_attempt"] != number
                    || prior["head_sha"] != failed_head
                    || prior["head_branch"] != branch
                {
                    return Err(format!("prior CI: mismatched run {id} attempt {number}"));
                }
                &prior
            };
            match row["conclusion"].as_str() {
                Some("success") => return Ok(empty_failure),
                Some("failure" | "timed_out" | "startup_failure" | "action_required") => {}
                Some("cancelled" | "skipped" | "neutral" | "stale") => continue,
                None if number == attempt
                    && matches!(
                        row["status"].as_str(),
                        Some("queued" | "in_progress" | "requested" | "waiting" | "pending")
                    ) =>
                {
                    continue
                }
                _ => {
                    return Err(format!(
                        "prior CI: unexpected conclusion for run {id} attempt {number}"
                    ))
                }
            }
            let jobs = match jobs.take().filter(|_| number == attempt) {
                Some(rows) => rows,
                None => attempt_jobs(gh, id, number)?,
            };
            let mut red: Vec<_> = jobs
                .into_iter()
                .filter(|job| {
                    !matches!(
                        job["conclusion"].as_str(),
                        Some("success" | "skipped" | "neutral")
                    )
                })
                .collect();
            red.sort_by_key(|job| job["id"].as_u64());
            let receipt = Receipt {
                branch: branch.into(),
                head: head.into(),
                failed_head: failed_head.into(),
                run: id,
                attempt: number,
                jobs: red.iter().map(|job| job["id"].as_u64().unwrap()).collect(),
            };
            if red.is_empty() {
                empty_failure.get_or_insert((receipt, red));
                continue;
            }
            return Ok(Some((receipt, red)));
        }
    }
    Ok(empty_failure)
}

/// Resolve the candidate and derive its private receipt path in the common Git directory.
fn inputs(repo: &Path, branch: &str, head: &str) -> Result<(Gh, PathBuf), String> {
    git::out(repo, &["check-ref-format", &format!("refs/heads/{branch}")])?;
    if !super::chain::full_sha(head) {
        return Err("prior CI: head must be an exact commit ID".into());
    }
    let remote = git::out(repo, &["remote", "get-url", "origin"])?;
    let gh = Gh {
        repo: github::repository(&remote)?,
    };
    let common = git::out(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let key = format!("{:x}", Sha256::digest(format!("{}/{}", gh.repo, branch)));
    let path = PathBuf::from(common)
        .join("plangraph/prior-ci")
        .join(key)
        .join(head);
    Ok((gh, path))
}

/// Check the current forge history against the locally recorded exact-head pass.
pub fn require(repo: &Path, branch: &str, head: &str) -> Result<(), String> {
    // Only repositories governed by the Plangraph Tests workflow have this history.
    if ![head, super::chain::MAIN_REF].iter().any(|rev| {
        git::out(
            repo,
            &[
                "cat-file",
                "-t",
                &format!("{rev}:.github/workflows/tests.yml"),
            ],
        )
        .is_ok()
    }) {
        return Ok(());
    }
    let (mut gh, path) = inputs(repo, branch, head)?;
    let slug = gh.repo.clone();
    if let Some((expected, _)) = latest(&mut gh, &slug, branch, head)? {
        let found = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        require_receipt(&expected, found.as_ref())?;
    }
    Ok(())
}

/// Replay just the failed checks against an isolated candidate and publish the receipt atomically.
pub(super) fn record(
    repo: &Path,
    branch: &str,
    head: &str,
    python: &dyn Fn() -> std::process::Command,
) -> Result<Vec<String>, String> {
    let (mut gh, path) = inputs(repo, branch, head)?;
    let slug = gh.repo.clone();
    let Some((receipt, jobs)) = latest(&mut gh, &slug, branch, head)? else {
        return Ok(vec![format!(
            "prior CI: no outstanding Tests failure on {branch}"
        )]);
    };
    let detail = if jobs.is_empty() {
        " (no failed jobs to replay)"
    } else {
        let checkout = git::Checkout::new(repo, head)?;
        replay::run(&mut gh, &receipt, &jobs, checkout.path(), python)?;
        ""
    };
    atomic_write_private(
        &path,
        &serde_json::to_vec(&receipt).map_err(|error| error.to_string())?,
    )
    .map_err(|error| format!("write prior CI receipt: {error}"))?;
    Ok(vec![format!(
        "prior CI receipt {} attempt {} for {head}{detail}",
        receipt.run, receipt.attempt
    )])
}

pub(super) use replay::windows_cli;

#[cfg(test)]
#[path = "prior_ci_tests.rs"]
mod tests;
