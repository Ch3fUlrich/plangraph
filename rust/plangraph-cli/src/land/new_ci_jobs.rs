//! Verify green branch receipts for jobs introduced by a train.

use super::{chain::full_sha, git};
use crate::ci_watch::github::{self, same_head_repository, Gh, Github};
use saphyr::{LoadableYamlNode, YamlOwned as Yaml};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

mod matrix;

type Entries = BTreeMap<String, String>;

/// Check new beta jobs against the original, frozen reviewed heads.
pub(super) fn check_beta(repo: &Path, head: &str) -> Result<Vec<String>, String> {
    with_beta_sources(repo, head, check)
}

/// Resolve beta's workflow base and exact branch proof sources.
fn with_beta_sources(
    repo: &Path,
    head: &str,
    check: impl FnOnce(&Path, &str, &str, &[&str]) -> Result<Vec<String>, String>,
) -> Result<Vec<String>, String> {
    if !full_sha(head) {
        return Err("train head must be a full lowercase SHA".into());
    }
    let base = git::out(repo, &["merge-base", head, super::chain::MAIN_REF])?;
    let original = super::delivery::source_heads(repo, head)?
        .ok_or("beta candidate lacks frozen workflow proof sources")?;
    let sources: Vec<_> = original.iter().map(String::as_str).collect();
    check(repo, &base, head, &sources)
}

#[derive(Serialize)]
struct Proof<'a> {
    workflow: &'a str,
    job_key: &'a str,
    head_sha: &'a str,
    head_branch: &'a str,
    run_id: u64,
    run_attempt: u64,
    job_ids: Vec<u64>,
    conclusion: &'static str,
}

/// Read only direct workflow entries, treating non-regular entries as invalid.
fn workflows(repo: &Path, head: &str) -> Result<Entries, String> {
    let output = git::bytes(
        repo,
        &[
            "ls-tree",
            "--full-tree",
            "-r",
            "-t",
            "-z",
            head,
            "--",
            ".github/workflows",
        ],
    )?;
    let output = std::str::from_utf8(&output).map_err(|_| "non-UTF8 workflow entry")?;
    let mut workflows = BTreeMap::new();
    for row in output.split_terminator('\0') {
        let (entry, path) = row.split_once('\t').ok_or("invalid_workflow_entry")?;
        let Some(file) = path.strip_prefix(".github/workflows/") else {
            continue;
        };
        if file.contains('/') || !(file.ends_with(".yml") || file.ends_with(".yaml")) {
            continue;
        }
        let fields: Vec<_> = entry.split_ascii_whitespace().collect();
        let blob = match fields.as_slice() {
            ["100644" | "100755", "blob", sha] if full_sha(sha) => *sha,
            ["120000", ..] => return Err(format!("{path}: workflow_symlink")),
            _ => return Err(format!("{path}: invalid_workflow_entry")),
        };
        workflows.insert(path.to_owned(), blob.to_owned());
    }
    Ok(workflows)
}

/// Read a workflow's job definitions from the immutable object.
fn jobs(repo: &Path, path: &str, blob: Option<&String>) -> Result<BTreeMap<String, Yaml>, String> {
    let Some(blob) = blob else {
        return Ok(BTreeMap::new());
    };
    let source = git::out(repo, &["cat-file", "blob", blob])
        .map_err(|_| format!("{path}: workflow_blob_unreadable"))?;
    let docs =
        Yaml::load_from_str(&source).map_err(|_| format!("{path}: invalid_workflow_yaml"))?;
    let [doc] = docs.as_slice() else {
        return Err(format!("{path}: invalid_workflow_yaml"));
    };
    doc.as_mapping_get("jobs")
        .and_then(Yaml::as_mapping)
        .ok_or_else(|| format!("{path}: invalid_jobs_mapping"))?
        .iter()
        .map(|(key, job)| {
            let key = key
                .as_str()
                .ok_or_else(|| format!("{path}: invalid_job_key"))?;
            if job.as_mapping().is_none() {
                return Err(format!("{path}:{key}: invalid_job_definition"));
            }
            Ok((key.to_owned(), job.clone()))
        })
        .collect()
}

/// Check additions after chain validation, querying the forge only for added keys.
pub(super) fn check(
    repo: &Path,
    base: &str,
    head: &str,
    parts: &[&str],
) -> Result<Vec<String>, String> {
    let mut forge = None;
    check_with(repo, base, head, parts, |path, key, names, sha| {
        if forge.is_none() {
            let remote = git::out(repo, &["remote", "get-url", "origin"])?;
            let slug = github::repository(&remote)?;
            let mut gh = Gh { repo: slug.clone() };
            let pulls = gh.pages("pulls?state=open&per_page=100", None)?;
            forge = Some((gh, slug, pulls));
        }
        let (gh, slug, pulls) = forge.as_mut().unwrap();
        green(gh, slug, pulls, path, key, names, sha)
    })
}

/// Find the last ordered part carrying the exact workflow blob and validate its job identity.
pub(super) fn check_with(
    repo: &Path,
    base: &str,
    head: &str,
    parts: &[&str],
    mut proof: impl FnMut(&str, &str, &BTreeSet<String>, &str) -> Result<String, String>,
) -> Result<Vec<String>, String> {
    let previous = workflows(repo, base)?;
    let proposed = workflows(repo, head)?;
    let mut receipts = Vec::new();
    for (path, blob) in &proposed {
        let before = previous.get(path);
        if before == Some(blob) {
            continue;
        }
        let prior = jobs(repo, path, before)?;
        let proposed_jobs = jobs(repo, path, Some(blob))?;
        for (key, job) in proposed_jobs
            .iter()
            .filter(|(key, _)| !prior.contains_key(*key))
        {
            let error = |reason: &str| format!("new CI job {path}:{key}: {reason}");
            let mut source = None;
            for part in parts.iter().rev() {
                if workflows(repo, part)?.get(path) == Some(blob) {
                    source = Some(*part);
                    break;
                }
            }
            let sha = source.ok_or_else(|| error("no_matching_part"))?;
            let names = matrix::names(key, job).map_err(|reason| error(&reason))?;
            for (other, definition) in proposed_jobs.iter().filter(|(other, _)| *other != key) {
                if matrix::can_collide(other, definition, &names) {
                    return Err(error("ambiguous_job_identity"));
                }
            }
            receipts.push(proof(path, key, &names, sha).map_err(|reason| error(&reason))?);
        }
    }
    Ok(receipts)
}

/// Bind the immutable source head to a unique same-repository branch with an open PR.
fn source_branch<'a>(pulls: &'a [Value], slug: &str, sha: &str) -> Result<&'a str, String> {
    let mut matches = pulls
        .iter()
        .filter(|pull| same_head_repository(pull, slug) && pull["head"]["sha"] == sha);
    let branch = matches
        .next()
        .and_then(|pull| pull["head"]["ref"].as_str())
        .filter(|name| !name.is_empty())
        .ok_or("source_branch_missing")?;
    if matches.next().is_some() {
        return Err("source_branch_ambiguous".into());
    }
    Ok(branch)
}

/// Identify the single attempt that proves all expected job instances.
fn green(
    gh: &mut impl Github,
    slug: &str,
    pulls: &[Value],
    path: &str,
    key: &str,
    names: &BTreeSet<String>,
    sha: &str,
) -> Result<String, String> {
    let branch = source_branch(pulls, slug, sha)?;
    let file = path.rsplit('/').next().ok_or("invalid_workflow_path")?;
    let runs = gh.pages(
        &format!(
            "actions/workflows/{}/runs?head_sha={sha}&branch={}&status=completed&per_page=100",
            super::prior_ci::query(file),
            super::prior_ci::query(branch)
        ),
        Some("workflow_runs"),
    )?;
    let mut refusal = "green_source_attempt_missing";
    for run in runs {
        if run["head_sha"] != sha
            || run["status"] != "completed"
            || run["path"]
                .as_str()
                .and_then(|value| value.split('@').next())
                != Some(path)
            || !["repository", "head_repository"].iter().all(|field| {
                run[field]["full_name"]
                    .as_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case(slug))
            })
        {
            refusal = "source_attempt_identity_mismatch";
            continue;
        }
        if run["head_branch"] != branch {
            refusal = "branch_identity_mismatch";
            continue;
        }
        let (Some(id), Some(attempt)) = (
            run["id"].as_u64().filter(|n| *n > 0),
            run["run_attempt"].as_u64().filter(|n| *n > 0),
        ) else {
            return Err("invalid_source_attempt".into());
        };
        let jobs = super::prior_ci::attempt_jobs(gh, id, attempt)?;
        if crate::wait_ci::verified_non_test_run(
            id,
            Some(attempt),
            &run["event"],
            &run["display_title"],
            |_| Ok(serde_json::json!({"jobs": jobs, "total_count": jobs.len()})),
        )? {
            refusal = if run["display_title"]
                .as_str()
                .is_some_and(|title| title.starts_with("Draft lane check "))
            {
                "draft_only_attempt"
            } else {
                "metadata_only_attempt"
            };
            continue;
        }
        if let Some(job_ids) = green_ids(&jobs, names, id, sha) {
            return serde_json::to_string(&Proof {
                workflow: path,
                job_key: key,
                head_sha: sha,
                head_branch: branch,
                run_id: id,
                run_attempt: attempt,
                job_ids,
                conclusion: "success",
            })
            .map_err(|error| error.to_string());
        }
        refusal = "green_job_instances_missing";
    }
    Err(refusal.into())
}

/// Every instance must have exactly one completed, green job tied to the source attempt.
fn green_ids(jobs: &[Value], names: &BTreeSet<String>, run: u64, sha: &str) -> Option<Vec<u64>> {
    names
        .iter()
        .map(|name| {
            let mut matching = jobs.iter().filter(|job| job["name"] == name.as_str());
            let job = matching.next()?;
            if matching.next().is_some()
                || job["run_id"] != run
                || job["head_sha"] != sha
                || job["status"] != "completed"
                || job["conclusion"] != "success"
            {
                return None;
            }
            job["id"].as_u64().filter(|id| *id > 0)
        })
        .collect()
}

#[cfg(test)]
#[path = "new_ci_jobs_tests.rs"]
mod tests;
