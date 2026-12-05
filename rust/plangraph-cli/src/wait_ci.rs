//! `plangraph wait ci`: wait on the newest run of a head, within one deadline that also bounds every `gh` call.
use crate::wait::{Options, Outcome, DEFAULT_DEADLINE, DEFAULT_POLL};
use serde_json::Value;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const GH_TIMEOUT: Duration = Duration::from_secs(60);
#[path = "wait_ci_non_test.rs"]
mod non_test;
pub(crate) use non_test::verified_non_test_run;
#[path = "wait_ci_rollup.rs"]
pub(crate) mod rollup;
pub use rollup::Rollup;

pub(crate) const GH_TIMED_OUT: &str = "gh timed out";
/// Reads in a row where neither the runs nor the rollup answered: the wait ends with a named error.
pub(crate) const MAX_FAILED_READS: u32 = 5;
/// The first pause after a failed read; it doubles per failure, never beyond the poll.
const FIRST_RETRY: Duration = Duration::from_secs(2);

/// One workflow run as `gh run list` reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub id: u64,
    pub status: String,
    pub conclusion: String,
    pub head_sha: String,
    /// RFC 3339 time of the last update of the run (empty when `gh` did not report it).
    pub updated_at: String,
}

/// The newest run (highest id) of `runs`, restricted to `sha` when it is known.
pub fn newest_run<'a>(runs: &'a [Run], sha: Option<&str>) -> Option<&'a Run> {
    runs.iter()
        .filter(|run| sha.is_none_or(|sha| run.head_sha == sha))
        .max_by_key(|run| run.id)
}

/// Wait until the newest run of `sha` is `completed`, with no second source (see `wait_ci_with_rollup`).
pub fn wait_ci(
    fetch: &mut dyn FnMut(Duration) -> Result<Vec<Run>, String>,
    sleep: &mut dyn FnMut(Duration),
    now: &mut dyn FnMut() -> Duration,
    deadline: Duration,
    poll: Duration,
    sha: Option<&str>,
) -> Outcome {
    wait_ci_with_rollup(
        fetch,
        &mut |_| Err("no rollup source".into()),
        sleep,
        now,
        deadline,
        poll,
        sha,
    )
}

/// Wait until the newest run of `sha` is `completed`. `fetch` gets the time left before the
/// deadline and must stay inside it; `now` is the time since the start; `sleep` pauses and is never
/// asked for more than that remainder, so neither a slow `gh` nor a long poll moves the deadline.
/// A failed read asks `rollup` (the check rollup of the head), which ends the wait once no check is
/// pending, and is retried after a pause that doubles from `FIRST_RETRY` up to `poll`.
/// `MAX_FAILED_READS` reads in a row where neither source answers end the wait with a named error.
pub fn wait_ci_with_rollup(
    fetch: &mut dyn FnMut(Duration) -> Result<Vec<Run>, String>,
    rollup: &mut dyn FnMut(Duration) -> Result<Rollup, String>,
    sleep: &mut dyn FnMut(Duration),
    now: &mut dyn FnMut() -> Duration,
    deadline: Duration,
    poll: Duration,
    sha: Option<&str>,
) -> Outcome {
    let mut last = String::from("no poll finished");
    let mut failures = 0u32;
    let mut retry = FIRST_RETRY;
    loop {
        let remaining = deadline.saturating_sub(now());
        if remaining.is_zero() {
            return timeout(deadline, &last);
        }
        let pause = match fetch(remaining) {
            Ok(runs) => {
                (failures, retry) = (0, FIRST_RETRY);
                match newest_run(&runs, sha) {
                    Some(run) if run.status == "completed" => return run_verdict(run),
                    Some(run) => last = format!("run={} status={}", run.id, run.status),
                    None => last = "no run seen for this head".into(),
                }
                poll
            }
            Err(error) => {
                last = format!("gh: {error}");
                let left = deadline.saturating_sub(now());
                if !left.is_zero() {
                    match rollup(left) {
                        Ok(Rollup::Done(outcome)) => return outcome,
                        Ok(Rollup::Pending(detail)) => {
                            failures = 0;
                            last = format!("{last}; rollup: {detail}");
                        }
                        Err(error) => {
                            failures += 1;
                            last = format!("{last}; rollup: {error}");
                        }
                    }
                }
                if failures >= MAX_FAILED_READS {
                    return Outcome::Error {
                        detail: format!("gh failed {failures} reads in a row: {last}"),
                    };
                }
                let pause = retry.min(poll);
                retry = retry.saturating_mul(2);
                pause
            }
        };
        let remaining = deadline.saturating_sub(now());
        if remaining.is_zero() {
            return timeout(deadline, &last);
        }
        sleep(pause.min(remaining));
    }
}

/// The conclusion of the run decides; jobs skipped inside a green run do not matter.
fn run_verdict(run: &Run) -> Outcome {
    let detail = format!("run={} conclusion={}", run.id, run.conclusion);
    if matches!(run.conclusion.as_str(), "success" | "skipped" | "neutral") {
        Outcome::Green { detail }
    } else {
        Outcome::Red { detail }
    }
}

fn timeout(deadline: Duration, last: &str) -> Outcome {
    Outcome::Timeout {
        detail: format!("deadline {}s: still pending: {last}", deadline.as_secs()),
    }
}

/// `gh`, killed after `budget` (at most `GH_TIMEOUT`): a hung `gh` must not outlive the deadline.
pub(crate) fn gh(args: &[String], budget: Duration) -> Result<String, String> {
    let mut command = Command::new("gh");
    command.args(args);
    let (status, text, stderr) = run_limited(&mut command, budget.min(GH_TIMEOUT))?;
    if status.success() {
        Ok(text)
    } else {
        Err(gh_failure(&stderr))
    }
}

/// A failed `gh` named by the first line of its error output (gh lists more detail after it).
fn gh_failure(stderr: &str) -> String {
    match stderr.lines().map(str::trim).find(|line| !line.is_empty()) {
        Some(line) => format!(
            "gh request failed: {}",
            line.chars().take(200).collect::<String>()
        ),
        None => "gh request failed".into(),
    }
}

/// How long the process poll may sleep: 50 ms, never more than the time left.
fn nap(limit: Duration, elapsed: Duration) -> Duration {
    Duration::from_millis(50).min(limit.saturating_sub(elapsed))
}

/// Read `pipe` to its end on a thread; the receiver gets the text (never awaited past a limit).
fn drain(
    mut pipe: impl Read + Send + 'static,
) -> std::sync::mpsc::Receiver<std::io::Result<String>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = sender.send(pipe.read_to_string(&mut text).map(|_| text));
    });
    receiver
}

/// Run `command` within `limit`, counted from before it is spawned (its startup is part of the
/// budget). The child is killed at the limit; its output is read on a thread and awaited with the
/// same limit, so a descendant that keeps the pipe open cannot hold the caller, and output that
/// arrives after the limit does not count. The error output is returned only for a failed command
/// and only as far as it arrived within the limit.
fn run_limited(
    command: &mut Command,
    limit: Duration,
) -> Result<(std::process::ExitStatus, String, String), String> {
    let started = Instant::now();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "cannot execute gh".to_string())?;
    let receiver = drain(child.stdout.take().ok_or("no gh stdout")?);
    let errors = drain(child.stderr.take().ok_or("no gh stderr")?);
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break status,
            None if started.elapsed() >= limit => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(GH_TIMED_OUT.into());
            }
            None => std::thread::sleep(nap(limit, started.elapsed())),
        }
    };
    let text = receiver
        .recv_timeout(limit.saturating_sub(started.elapsed()))
        .map_err(|_| GH_TIMED_OUT.to_string())?
        .map_err(|e| e.to_string())?;
    if started.elapsed() > limit {
        return Err(GH_TIMED_OUT.into());
    }
    let stderr = if status.success() {
        String::new()
    } else {
        errors
            .recv_timeout(limit.saturating_sub(started.elapsed()))
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    };
    Ok((status, text, stderr))
}

fn newest_workflow_run(
    text: &str,
    sha: &str,
    mut fetch_jobs: impl FnMut(&str) -> Result<Value, String>,
) -> Result<Option<Run>, String> {
    let mut rows: Vec<Value> = serde_json::from_str(text).map_err(|_| "invalid gh JSON")?;
    rows.retain(|row| row["headSha"] == sha);
    rows.sort_by_key(|row| std::cmp::Reverse(row["databaseId"].as_u64()));
    for row in rows {
        let (Some(id), Some(status)) = (row["databaseId"].as_u64(), row["status"].as_str()) else {
            continue;
        };
        if row["workflowName"] == "tests" && non_test::marker_title(id, &row["displayTitle"]) {
            // `gh run list` does not serve the attempt on every gh version: read it from the run.
            let attempt = match row["attempt"].as_u64() {
                Some(attempt) => Some(attempt),
                None => fetch_jobs(&format!("actions/runs/{id}"))?["run_attempt"].as_u64(),
            };
            if verified_non_test_run(
                id,
                attempt,
                &row["event"],
                &row["displayTitle"],
                &mut fetch_jobs,
            )? {
                continue;
            }
        }
        return Ok(Some(Run {
            id,
            status: status.to_owned(),
            conclusion: row["conclusion"].as_str().unwrap_or("").to_owned(),
            head_sha: sha.to_owned(),
            updated_at: row["updatedAt"].as_str().unwrap_or("").to_owned(),
        }));
    }
    Ok(None)
}

/// `gh run list` for the workflow's runs on `branch`, asking only for fields gh 2.45 serves.
fn run_list_args(options: &Options, branch: &str) -> Vec<String> {
    let mut list = vec![
        "run".into(),
        "list".into(),
        "--branch".into(),
        branch.to_owned(),
        "--workflow".into(),
        options.workflow.clone(),
        "--limit".into(),
        "30".into(),
        "--json".into(),
        "databaseId,status,conclusion,headSha,updatedAt,event,workflowName,displayTitle".into(),
    ];
    list.extend(repo_args(options));
    list
}

/// The check rollup of `sha` (the latest check run per name), read through the REST API.
fn head_rollup(options: &Options, sha: &str, budget: Duration) -> Result<Rollup, String> {
    let repo = options.repo.as_deref().unwrap_or("{owner}/{repo}");
    let args = [
        "api".to_string(),
        format!("repos/{repo}/commits/{sha}/check-runs?per_page=100"),
    ];
    let value: Value = serde_json::from_str(&gh(&args, budget)?)
        .map_err(|_| "invalid gh check rollup JSON".to_string())?;
    rollup::rollup_verdict(&value)
}

pub(crate) fn latest_run(
    options: &Options,
    branch: &str,
    sha: &str,
    budget: Duration,
) -> Result<Option<Run>, String> {
    let start = Instant::now();
    let text = gh(&run_list_args(options, branch), budget)?;
    let repo = options.repo.as_deref().unwrap_or("{owner}/{repo}");
    newest_workflow_run(&text, sha, |endpoint| {
        let args = ["api".into(), format!("repos/{repo}/{endpoint}")];
        let raw = gh(&args, budget.saturating_sub(start.elapsed()))?;
        serde_json::from_str(&raw).map_err(|_| "invalid gh jobs JSON".into())
    })
}

pub(crate) fn repo_args(options: &Options) -> Vec<String> {
    options
        .repo
        .iter()
        .flat_map(|repo| ["--repo".to_string(), repo.clone()])
        .collect()
}

/// Branch and head of `--pr N`, from the pull request itself (never from its check rollup).
pub(crate) fn pr_head(
    options: &Options,
    pr: &str,
    budget: Duration,
) -> Result<(String, String), String> {
    let mut args = vec![
        "pr".into(),
        "view".into(),
        pr.to_owned(),
        "--json".into(),
        "headRefName,headRefOid".into(),
    ];
    args.extend(repo_args(options));
    let value: Value =
        serde_json::from_str(&gh(&args, budget)?).map_err(|_| "invalid gh JSON".to_string())?;
    match (value["headRefName"].as_str(), value["headRefOid"].as_str()) {
        (Some(branch), Some(sha)) => Ok((branch.to_owned(), sha.to_owned())),
        _ => Err("pull request has no head".into()),
    }
}

/// The commit a branch points at now: a `--branch` wait never accepts a run of an older commit.
fn branch_tip(options: &Options, branch: &str, budget: Duration) -> Result<String, String> {
    let repo = options.repo.as_deref().unwrap_or("{owner}/{repo}");
    let args = [
        "api".to_string(),
        format!("repos/{repo}/commits/{branch}"),
        "--jq".into(),
        ".sha".into(),
    ];
    let sha = gh(&args, budget)?.trim().to_owned();
    if sha.is_empty() {
        return Err("branch has no tip".into());
    }
    Ok(sha)
}

/// One deadline starts here, before any lookup, and bounds the lookups, every poll and every sleep.
pub(crate) fn run_ci(options: &Options) -> Result<(Outcome, String, Duration), String> {
    let start = Instant::now();
    let deadline = options.deadline.unwrap_or(DEFAULT_DEADLINE);
    let left = || deadline.saturating_sub(start.elapsed());
    let name = |branch: &str| {
        format!(
            "ci-{}",
            options
                .pr
                .as_deref()
                .map_or_else(|| branch.to_owned(), |pr| format!("pr{pr}"))
        )
    };
    let lookup = match (&options.pr, &options.branch) {
        (Some(pr), None) => pr_head(options, pr, left()).map(|(branch, sha)| {
            let sha = options.sha.clone().unwrap_or(sha);
            (branch, sha)
        }),
        (None, Some(branch)) => match &options.sha {
            Some(sha) => Ok((branch.clone(), sha.clone())),
            None => branch_tip(options, branch, left()).map(|sha| (branch.clone(), sha)),
        },
        _ => return Err("wait ci needs exactly one of --pr and --branch".into()),
    };
    let (branch, sha) = match lookup {
        Ok(found) => found,
        Err(error) if error == GH_TIMED_OUT || left().is_zero() => {
            let branch = options.branch.clone().unwrap_or_default();
            return Ok((
                timeout(deadline, &format!("head lookup: {error}")),
                name(&branch),
                start.elapsed(),
            ));
        }
        Err(error) => return Err(error),
    };
    let outcome = wait_ci_with_rollup(
        &mut |budget| {
            latest_run(options, &branch, &sha, budget).map(|run| run.into_iter().collect())
        },
        &mut |budget| head_rollup(options, &sha, budget),
        &mut std::thread::sleep,
        &mut || start.elapsed(),
        deadline,
        options.poll.unwrap_or(DEFAULT_POLL),
        Some(&sha),
    );
    Ok((outcome, name(&branch), start.elapsed()))
}

#[cfg(test)]
#[path = "wait_ci_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "wait_ci_retry_tests.rs"]
mod retry_tests;
