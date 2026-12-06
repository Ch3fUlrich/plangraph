//! The second source of `wait ci` while `gh run list` fails: the workflow runs of the head through
//! the REST API, and the check runs of the newest one.
//!
//! The runs pass the same filter as the run list (draft lane and metadata runs are dropped only on
//! their verified job witness), so the run that decides is the newest test run of the head, never a
//! green `ci-gate` of a draft lane or of an older attempt. Its own conclusion decides; the latest
//! check runs of its check suite only name the checks that failed.
use crate::wait::Outcome;
use serde_json::{json, Value};

const FAILED: [&str; 6] = [
    "failure",
    "cancelled",
    "timed_out",
    "action_required",
    "startup_failure",
    "stale",
];

#[derive(Debug, PartialEq)]
pub enum Rollup {
    Done(Outcome),
    Pending(String),
}

/// REST `workflow_runs` rows in the shape `gh run list --json` prints, plus `checkSuiteId`.
fn list_rows(value: &Value) -> Result<Vec<Value>, String> {
    let runs = value["workflow_runs"]
        .as_array()
        .ok_or("REST run list has no workflow_runs")?;
    Ok(runs
        .iter()
        .map(|run| {
            json!({
                "databaseId": run["id"],
                "status": run["status"],
                "conclusion": run["conclusion"],
                "headSha": run["head_sha"],
                "updatedAt": run["updated_at"],
                "event": run["event"],
                "workflowName": run["name"],
                "displayTitle": run["display_title"],
                "attempt": run["run_attempt"],
                "checkSuiteId": run["check_suite_id"],
            })
        })
        .collect())
}

/// The names of the failed checks of one check suite (the latest check run per name).
fn failed_checks(value: &Value) -> Result<Vec<String>, String> {
    let checks = value["check_runs"]
        .as_array()
        .ok_or("check suite has no check_runs")?;
    if value["total_count"].as_u64() != Some(checks.len() as u64) {
        return Err("incomplete check run list".into());
    }
    Ok(checks
        .iter()
        .filter(|check| {
            check["conclusion"]
                .as_str()
                .is_some_and(|c| FAILED.contains(&c))
        })
        .map(|check| check["name"].as_str().unwrap_or("?").to_owned())
        .collect())
}

/// The verdict of the newest test run of `sha` in `workflow`, read through `api` (an endpoint
/// below `repos/<owner>/<repo>/`, answered as JSON).
pub fn rest_verdict(
    workflow: &str,
    sha: &str,
    mut api: impl FnMut(&str) -> Result<Value, String>,
) -> Result<Rollup, String> {
    let runs = api(&format!(
        "actions/workflows/{workflow}/runs?head_sha={sha}&per_page=30"
    ))?;
    let rows = list_rows(&runs)?;
    let Some(run) = super::newest_workflow_row(rows.clone(), sha, &mut api)? else {
        return Ok(Rollup::Pending("no run seen for this head".into()));
    };
    if run.status != "completed" {
        return Ok(Rollup::Pending(format!(
            "run={} status={}",
            run.id, run.status
        )));
    }
    let outcome = super::run_verdict(&run);
    let Outcome::Red { detail } = outcome else {
        return Ok(Rollup::Done(outcome));
    };
    let suite = rows
        .iter()
        .find(|row| row["databaseId"].as_u64() == Some(run.id))
        .and_then(|row| row["checkSuiteId"].as_u64());
    let failed = match suite {
        Some(suite) => failed_checks(&api(&format!(
            "check-suites/{suite}/check-runs?per_page=100"
        ))?)?,
        None => Vec::new(),
    };
    let detail = if failed.is_empty() {
        detail
    } else {
        format!("{detail}; checks failed: {}", failed.join(", "))
    };
    Ok(Rollup::Done(Outcome::Red { detail }))
}
