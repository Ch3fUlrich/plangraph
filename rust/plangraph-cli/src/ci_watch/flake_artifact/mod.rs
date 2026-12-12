//! Consume CI's same-attempt evidence under the existing scan lock.
mod archive;
mod producer;
mod state;

use super::{github::Github, logs, read, recurrence, save, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
pub(super) use state::deliver;
use state::{Corroborated, FirstSighting, Ledger, STATE};
use std::collections::BTreeSet;
use std::path::Path;

pub(super) use archive::ZIP_CAP;
const MAX_NEW_LESSONS_PER_SCAN: usize = 10;

struct Bundle {
    record: String,
    items: String,
    first: String,
    second: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Evidence {
    pub id: String,
    pub suite: String,
    pub test: String,
    pub runner: String,
    pub run_id: u64,
    pub attempt: u64,
    pub sha: String,
    pub artifact_url: String,
    pub first_log: String,
    pub second_log: String,
}

#[derive(Clone, Copy)]
struct Suite<'a> {
    name: &'a str,
    dir: &'a str,
}

fn suites(name: &str, attempt: u64) -> Vec<Suite<'static>> {
    let Some(tag) = name
        .strip_prefix("flake-")
        .and_then(|n| n.strip_suffix(&format!("-{attempt}")))
    else {
        return Vec::new();
    };
    let single = match tag {
        "sqlite-0" | "sqlite-1" | "sqlite-2" | "sqlite-3" => "sqlite",
        "postgres-0" | "postgres-1" | "postgres-2" => "postgres",
        "cargo" => "cargo",
        "native-writer" => "native-writer",
        "worker" => "worker",
        "windows" => {
            // Both upload inputs contribute to the archive root even when one suite is absent.
            return vec![
                Suite {
                    name: "windows-spawnd",
                    dir: "flake-windows-spawnd/",
                },
                Suite {
                    name: "windows-worker-core",
                    dir: "flake-windows-worker-core/",
                },
            ];
        }
        _ => return Vec::new(),
    };
    vec![Suite {
        name: single,
        dir: "",
    }]
}

impl Suite<'_> {
    fn job_matches(self, artifact_name: &str, job_name: &str) -> bool {
        match self.name {
            "sqlite" | "postgres" => {
                // The artifact uses matrix.shard. The job label displays its one-based ordinal.
                let Some(shard) = artifact_name
                    .split('-')
                    .nth(2)
                    .and_then(|index| index.parse::<u8>().ok())
                    .and_then(|index| index.checked_add(1))
                else {
                    return false;
                };
                let prefix = if self.name == "sqlite" {
                    "Python tests, SQLite keeper (shard "
                } else {
                    "Python tests, Postgres keeper: contract and storage (shard "
                };
                job_name
                    .strip_prefix(prefix)
                    .or_else(|| {
                        (self.name == "sqlite")
                            .then(|| job_name.strip_prefix("Python tests, general (shard "))
                            .flatten()
                    })
                    .and_then(|rest| rest.split_once(" of "))
                    .is_some_and(|(index, total)| {
                        index == shard.to_string()
                            && match total {
                                "3)" => shard <= 3,
                                "4)" => self.name == "sqlite",
                                _ => false,
                            }
                    })
            }
            "cargo" | "native-writer" => job_name == "Rust workspace on Linux: fmt, clippy, tests",
            "worker" => job_name == "Rust worker crate: fmt, clippy, tests",
            _ => job_name == "Rust spawner and worker core tests on Windows",
        }
    }
}

struct Observed<'a> {
    repo: &'a str,
    repo_id: u64,
    run_id: u64,
    attempt: u64,
    sha: &'a str,
    jobs: &'a [Value],
}

fn timestamp(value: &Value, field: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(value[field].as_str()?).ok()
}

impl Observed<'_> {
    fn bundle_evidence(
        &self,
        artifact: u64,
        name: &str,
        suite: Suite<'_>,
        uploaded: chrono::DateTime<chrono::FixedOffset>,
    ) -> Result<(u64, Evidence)> {
        let mut jobs = self.jobs.iter().filter(|job| {
            job["run_id"] == self.run_id
                && job["head_sha"] == self.sha
                && job["conclusion"] == "failure"
                // The artifact API does not include an attempt number. A name and
                // report can be forged, but an upload cannot precede its own job.
                && timestamp(job, "started_at").zip(timestamp(job, "completed_at"))
                    .is_some_and(|(start, end)| start <= uploaded && uploaded <= end)
                && job["name"]
                    .as_str()
                    .is_some_and(|name_in_job| suite.job_matches(name, name_in_job))
        });
        let job = jobs
            .next()
            .filter(|_| jobs.next().is_none())
            .ok_or("no unique failed suite job on the observed attempt")?;
        let job_id = super::number(job, "id")?;
        let runner = super::text(job, "runner_name")?;
        if runner.is_empty() || runner.len() > 200 || runner.chars().any(char::is_control) {
            return Err("invalid suite job runner name".into());
        }
        let evidence = Evidence {
            id: String::new(),
            suite: suite.name.into(),
            test: String::new(),
            runner: runner.into(),
            run_id: self.run_id,
            attempt: self.attempt,
            sha: self.sha.into(),
            artifact_url: format!(
                "https://github.com/{}/actions/runs/{}/artifacts/{artifact}",
                self.repo, self.run_id
            ),
            first_log: format!("{}first.log", suite.dir),
            second_log: format!("{}second.log", suite.dir),
        };
        Ok((job_id, evidence))
    }

    fn classify(
        &self,
        gh: &mut impl Github,
        artifact: &Value,
        name: &str,
        suites: &[Suite<'_>],
    ) -> Result<Vec<(u64, Evidence)>> {
        let id = super::number(artifact, "id")?;
        let size = super::number(artifact, "size_in_bytes")?;
        if id == 0
            || size == 0
            || size > ZIP_CAP as u64
            || artifact["expired"] != false
            || artifact["workflow_run"]["id"] != self.run_id
            || artifact["workflow_run"]["repository_id"] != self.repo_id
            || artifact["workflow_run"]["head_repository_id"] != self.repo_id
            || artifact["workflow_run"]["head_sha"] != self.sha
        {
            return Err("invalid or expired flake artifact metadata for the observed run".into());
        }
        let uploaded =
            timestamp(artifact, "created_at").ok_or("missing flake artifact upload time")?;
        let dirs: Vec<_> = suites.iter().map(|suite| suite.dir).collect();
        let bundles = archive::read(gh.flake_archive(id)?, &dirs)?;
        let mut findings = Vec::new();
        for (index, bundle) in bundles {
            let (job, mut evidence) = self.bundle_evidence(id, name, suites[index], uploaded)?;
            let tests = producer::verify(bundle, &evidence)?;
            evidence.runner = logs::scrub(&evidence.runner);
            for test in tests {
                evidence.id = producer::key(&evidence.suite, &test);
                evidence.test = logs::scrub(&test);
                findings.push((job, evidence.clone()));
            }
        }
        Ok(findings)
    }
}

pub(super) fn repository_id(run: &Value, repo: &str) -> Option<u64> {
    let in_repo = |metadata: &Value| {
        metadata["full_name"]
            .as_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(repo))
    };
    let base = &run["repository"];
    let head = &run["head_repository"];
    let id = base["id"].as_u64().filter(|id| *id != 0)?;
    (in_repo(base) && in_repo(head) && head["id"] == id).then_some(id)
}

/// Stage corroborated sightings and return the exact job/test pairs they cover.
pub(super) fn observe(
    gh: &mut impl Github,
    repo: &str,
    dir: &Path,
    dry: bool,
    run: &Value,
    output: &mut Vec<String>,
    new_lessons: &mut BTreeSet<String>,
) -> Result<Corroborated> {
    let (Some(run_id @ 1..), Some(attempt @ 1..), Some(sha)) = (
        run["id"].as_u64(),
        run["run_attempt"].as_u64(),
        run["head_sha"].as_str(),
    ) else {
        return Ok(Corroborated::new());
    };
    if sha.len() != 40
        || !sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        || run["conclusion"] != "failure"
    {
        return Ok(Corroborated::new());
    }
    let Some(repo_id) = repository_id(run, repo) else {
        output.push(format!(
            "ci-watch flake artifacts skipped run={run_id} attempt={attempt}: unproved repository origin"
        ));
        return Ok(Corroborated::new());
    };
    let path = dir.join(STATE);
    let mut ledger: Ledger = read(&path)?;
    // Older cache keys never proved repository origin, so their corroboration cannot be reused.
    let scope = format!("{repo}:{repo_id}:{run_id}:{attempt}:{sha}");
    let archive_state = ledger.archives.entry(scope).or_default();
    let artifacts = match gh.flake_artifacts(run_id) {
        Ok(artifacts) => artifacts,
        Err(error) => {
            output.push(format!(
                "ci-watch flake artifacts unavailable run={run_id} attempt={attempt}: {error}"
            ));
            return Ok(archive_state.corroborated.clone());
        }
    };
    let mut candidates = artifacts
        .iter()
        .filter_map(|artifact| {
            let name = artifact["name"].as_str()?;
            let suites = suites(name, attempt);
            (!suites.is_empty()
                && !artifact["id"]
                    .as_u64()
                    .is_some_and(|id| archive_state.ids.contains(&id)))
            .then_some((artifact, name, suites))
        })
        .peekable();
    if candidates.peek().is_none() {
        return Ok(archive_state.corroborated.clone());
    }
    // The attempt-specific endpoint binds the job even when GitHub omits run_attempt.
    let jobs = match gh.pages(
        &format!("actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100"),
        Some("jobs"),
    ) {
        Ok(jobs) => jobs,
        Err(error) => {
            output.push(format!(
                "ci-watch flake jobs unavailable run={run_id} attempt={attempt}: {error}"
            ));
            return Ok(archive_state.corroborated.clone());
        }
    };
    let observed = Observed {
        repo,
        repo_id,
        run_id,
        attempt,
        sha,
        jobs: &jobs,
    };
    let mut findings = Vec::new();
    let mut names = BTreeSet::new();
    let mut confirmed = BTreeSet::new();
    for (artifact, name, suites) in candidates {
        if !names.insert(name) {
            continue;
        }
        match observed.classify(gh, artifact, name, &suites) {
            Ok(items) if !items.is_empty() => {
                let id = super::number(artifact, "id")?;
                confirmed.insert(id);
                findings.extend(items.into_iter().map(|(job, evidence)| (id, job, evidence)));
            }
            Ok(_) => (),
            Err(error) => output.push(format!(
                "ci-watch flake artifact refused run={run_id} attempt={attempt} artifact={}: {error}",
                artifact["id"].as_u64().unwrap_or_default()
            )),
        }
    }
    if findings.is_empty() {
        return Ok(archive_state.corroborated.clone());
    }
    let mut deferred = 0;
    for (artifact_id, job, evidence) in findings {
        let id = &evidence.id;
        let first = ledger.lessons.get(id).filter(|row| row.verified_for(repo));
        if first.is_none() {
            if new_lessons.len() >= MAX_NEW_LESSONS_PER_SCAN && !new_lessons.contains(id) {
                // Leave this archive eligible for the next scan even if some of it was recorded.
                confirmed.remove(&artifact_id);
                deferred += 1;
                continue;
            }
            new_lessons.insert(id.clone());
        }
        let key = format!("plangraph:{id}");
        let mut report = true;
        if let Some(first) = first {
            if first.evidence.suite != evidence.suite || first.evidence.test != evidence.test {
                output.push(format!("ci-watch flake key collision: {key} run={run_id}"));
                continue;
            }
            report = (first.evidence.run_id, first.evidence.attempt) != (run_id, attempt);
            if report && !dry {
                let occurrence = format!("{key}:{run_id}:{attempt}");
                report = recurrence::record(
                    dir,
                    &json!({
                        "action": "artifact-flake-recurrence", "occurrence": occurrence, "key": key,
                        "run_id": run_id, "attempt": attempt, "sha": sha, "runner": evidence.runner,
                    "suite": evidence.suite, "test": evidence.test,
                        "artifact": evidence.artifact_url, "first_log": evidence.first_log,
                        "second_log": evidence.second_log, "at": chrono::Utc::now().to_rfc3339(),
                    }),
                    Some(&occurrence),
                )?;
            }
        }
        if report {
            let prefix = if dry { "would record" } else { "recorded" };
            output.push(format!(
                "{prefix} {key} on red run {run_id} attempt {attempt}"
            ));
        }
        archive_state
            .corroborated
            .entry(job)
            .or_default()
            .insert(evidence.test.clone());
        if first.is_none() {
            ledger
                .lessons
                .insert(id.clone(), FirstSighting::new(evidence, repo));
        }
    }
    if deferred > 0 {
        output.push(format!(
            "ci-watch flake lesson cap reached run={run_id} attempt={attempt}: {deferred} deferred"
        ));
    }
    archive_state.ids.extend(confirmed);
    let result = archive_state.corroborated.clone();
    if !dry {
        save(&path, &ledger)?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests;
