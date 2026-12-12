use crate::ci_watch::github::Github;
use chrono::{Days, NaiveDate};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Ci {
    pub minutes: u64,
    pub trains_green: u64,
    pub trains_seen: u64,
}

/// Read all attempts of tests.yml in the creation cohort, including red and cancelled attempts.
pub(super) fn collect(
    gh: &mut impl Github,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Ci, String> {
    let mut runs = BTreeMap::new();
    for day in start.iter_days().take((end - start).num_days() as usize) {
        let next = day + Days::new(1);
        let endpoint = format!(
            "actions/workflows/tests.yml/runs?created={day}T00:00:00Z..{next}T00:00:00Z&per_page=100"
        );
        let rows = gh.pages(&endpoint, Some("workflow_runs"))?;
        if rows.len() >= 1000 {
            return Err("GitHub Actions reached its daily filtered run limit".into());
        }
        for run in rows {
            let created = stamp(&run, "created_at")?;
            if (super::midnight(start)..super::midnight(end)).contains(&created) {
                let id = run["id"].as_u64().ok_or("CI run lacks id")?;
                runs.insert((created, id), run);
            }
        }
    }
    let mut result = Ci::default();
    let mut first_train_gate = BTreeMap::new();
    for ((_, id), run) in runs {
        let latest = run["run_attempt"]
            .as_u64()
            .filter(|n| (1..1000).contains(n))
            .ok_or("CI run lacks a valid attempt count")?;
        let branch = run["head_branch"].as_str().unwrap_or("");
        for attempt in 1..=latest {
            let path = format!("actions/runs/{id}/attempts/{attempt}");
            let info = if attempt == latest {
                run.clone()
            } else {
                gh.value(&path)?
            };
            if info["status"] != "completed" {
                return Err(format!("CI run {id} attempt {attempt} is still open"));
            }
            let jobs = gh.pages(&format!("{path}/jobs?per_page=100"), Some("jobs"))?;
            let mut gate = None;
            for job in jobs {
                if job["conclusion"] != "skipped" && !job["started_at"].is_null() {
                    let elapsed = stamp(&job, "completed_at")?
                        .checked_sub(stamp(&job, "started_at")?)
                        .filter(|seconds| *seconds >= 0)
                        .ok_or("CI job has reversed timing")?;
                    result.minutes += (elapsed as u64).div_ceil(60);
                }
                if job["name"] == "ci-gate" && job["conclusion"] != "skipped" {
                    gate = Some(job["conclusion"] == "success" && info["conclusion"] == "success");
                }
            }
            if let Some(green) = gate.filter(|_| branch.starts_with("batch/")) {
                first_train_gate.entry(branch.to_owned()).or_insert(green);
            }
        }
    }
    result.trains_seen = first_train_gate.len() as u64;
    result.trains_green = first_train_gate.values().filter(|&&green| green).count() as u64;
    Ok(result)
}

/// Decode timestamps as UTC epoch seconds for the cohort and job duration.
fn stamp(row: &Value, field: &str) -> Result<i64, String> {
    row[field]
        .as_str()
        .ok_or_else(|| format!("CI row lacks {field}"))
        .and_then(super::super::timestamp)
}
