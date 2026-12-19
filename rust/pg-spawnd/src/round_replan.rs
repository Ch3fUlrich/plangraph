//! Durable jobs for a writer loop that has stalled or reached the round cap.
//!
//! A stalled batch keeps its PR open and resumes after its replan is acknowledged. A terminal
//! PR replan defines slices and closes the PR. A return without a PR settles the original
//! claim epochs before reporting. Each job saves its steps before progressing and retries
//! the routing report under the same delivery identity.
use crate::{errors::ToolError, placement::parameter};
use pg_worker_core::run::record_io::atomic_write_private;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[path = "round_replan_plan.rs"]
mod plan;
#[cfg(test)]
use plan::group_files;
pub(super) use plan::shared_test_runner;
pub(crate) use plan::{counted, strongest_leg};

#[path = "round_replan_report.rs"]
mod report;
#[path = "round_replan_return.rs"]
mod returns;
pub(super) use report::TOO_LARGE;
pub(crate) use returns::{enqueue_native_return, enqueue_return};

#[cfg(test)]
#[path = "round_replan_tests.rs"]
pub(crate) mod tests;

/// Rule 3.35: the target size of one slice in changed lines; a target, not a gate.
pub(crate) const SLICE_TARGET_LINES: u64 = 1500;
/// Refusal reasons of the admission that start a replan.
pub(crate) const TRIGGERS: [&str; 4] = [
    "no_progress",
    "slow_progress",
    "round_cap",
    crate::round_progress::HIGH_FILE_CHURN,
];

/// One leg of the spawner route as the job sees it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Leg {
    pub name: String,
    pub intelligence: f64,
    pub planning: bool,
    pub available: bool,
}

/// One file of the PR diff with its changed lines (added plus deleted).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FileChange {
    pub path: String,
    pub lines: u64,
}

/// Evidence and changed files supplied to the selected planning leg.
pub(crate) struct PlanInput<'a> {
    pub item: &'a str,
    pub ledger: &'a str,
    pub pr: &'a str,
    pub reason: &'a str,
    pub item_text: &'a str,
    pub files: &'a [FileChange],
    pub findings: &'a [String],
    pub target_lines: u64,
    /// The synthetic grouping used by the pure job fixtures.
    #[cfg(test)]
    pub proposal: &'a [Vec<String>],
}

/// One slice item to define.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Slice {
    pub key: String,
    pub parent: String,
    pub files: Vec<String>,
    pub lines: u64,
    /// Every open finding of the replanned PR, verbatim.
    pub findings: Vec<String>,
}

/// The outside world of the job; every call must be safe to repeat.
pub(crate) trait Ports {
    fn legs(&self) -> Result<Vec<Leg>, ToolError>;
    fn pr_files(&self, pr: &str) -> Result<Vec<FileChange>, ToolError>;
    fn item_text(&self, item: &str) -> Result<String, ToolError>;
    fn open_findings(&self, item: &str, pr: &str) -> Result<Vec<String>, ToolError>;
    fn plan(&self, leg: &Leg, input: &PlanInput) -> Result<Vec<Vec<String>>, ToolError>;
    fn define_slice(&self, slice: &Slice) -> Result<(), ToolError>;
    fn close_pr_unmerged(&self, pr: &str) -> Result<(), ToolError>;
    /// Settle only the given epoch. An already absent or replaced claim is settled.
    fn release_claim(&self, item: &str, epoch: u64) -> Result<(), ToolError>;
    /// Deliver `line`; `key` is the same on every retry of this job's report, so a receiver can
    /// drop a repeat. Return Ok only after the receiver or its durable spool took the line.
    fn send_routing(&self, key: &str, line: &str) -> Result<(), ToolError>;
}

fn job_dir(state: &Path) -> PathBuf {
    state.join("replans")
}
fn job_path(state: &Path, item: &str, pr: &str) -> PathBuf {
    let id = Sha256::digest(format!("{item}\n{pr}").as_bytes());
    job_dir(state).join(format!("replan-{:x}.json", id))
}
fn save(path: &Path, job: &Value) -> Result<(), ToolError> {
    atomic_write_private(path, job.to_string().as_bytes())
        .map_err(|_| parameter("replan_state_unavailable: job file not written"))
}
fn load(path: &Path) -> Result<Value, ToolError> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or_else(|| parameter("replan_state_invalid: job file unreadable"))
}

/// Queue the terminal replan of `pr` of batch `batch` after a refusal with `reason`; `item` keeps
/// the Keeper item used for the plan text. The job is keyed by the batch ledger, so members of one
/// batch share a single terminal job per PR. Returns true when this call created the job; a
/// repeated trigger finds the file and changes nothing.
pub(crate) fn enqueue(
    state: &Path,
    batch: &str,
    item: &str,
    pr: &str,
    reason: &str,
) -> Result<bool, ToolError> {
    if !TRIGGERS.contains(&reason) || pr.trim().is_empty() {
        return Ok(false);
    }
    std::fs::create_dir_all(job_dir(state))
        .map_err(|_| parameter("replan_state_unavailable: job directory missing"))?;
    let path = job_path(state, batch, pr);
    if path.exists() {
        return Ok(false);
    }
    let job = json!({"item":item, "batch_key":batch, "pr":pr, "reason":reason, "plan":null,
        "defined":[], "closed":false, "report":"pending", "error":null});
    save(&path, &job)?;
    Ok(true)
}

fn stall_path(state: &Path, batch: &str, pr: &str, level: u64) -> PathBuf {
    job_path(state, batch, &format!("{pr}\nstall\n{level}"))
}

/// A batch is held until its next saved replan has a plan and an acknowledged report.
pub(crate) fn stall_status(
    state: &Path,
    batch: &str,
    pr: &str,
    level: u64,
) -> Result<Option<bool>, ToolError> {
    let path = stall_path(state, batch, pr, level);
    match path.try_exists() {
        Ok(false) => Ok(None),
        Ok(true) => {
            let job = load(&path)?;
            Ok(Some(job["report"] == "sent" && job["plan"].is_object()))
        }
        Err(_) => Err(parameter(
            "replan_state_unavailable: could not inspect stall job",
        )),
    }
}

/// Queue a reported replan for the next admission of the same batch and PR.
pub(crate) fn enqueue_stall(
    state: &Path,
    batch: &str,
    item: &str,
    pr: &str,
    level: u64,
    reason: &str,
) -> Result<(), ToolError> {
    let path = stall_path(state, batch, pr, level);
    std::fs::create_dir_all(job_dir(state))
        .map_err(|_| parameter("replan_state_unavailable: job directory missing"))?;
    save(
        &path,
        &json!({"item":item,"batch_key":batch,"pr":pr,"level":level,
        "kind":"stall","reason":reason,"queued_at":pg_worker_core::run::finalize::now(),
        "plan":null,"defined":[],"closed":false,"report":"pending","error":null}),
    )
}

/// Save a planning leg's partition only after it accounts for the complete counted diff.
fn plan_step(job: &mut Value, ports: &dyn Ports) -> Result<(), ToolError> {
    let (item, pr) = (
        job["item"].as_str().unwrap_or("").to_string(),
        job["pr"].as_str().unwrap_or("").to_string(),
    );
    let legs = ports.legs()?;
    let leg = strongest_leg(&legs)
        .ok_or_else(|| parameter("replan_no_planning_leg: no available planning leg"))?;
    let files = counted(&ports.pr_files(&pr)?);
    let ledger = job["batch_key"].as_str().unwrap_or(&item);
    let findings = ports.open_findings(ledger, &pr)?;
    let text = ports.item_text(&item)?;
    #[cfg(test)]
    let proposal = group_files(&files, SLICE_TARGET_LINES);
    let groups = ports.plan(
        leg,
        &PlanInput {
            item: &item,
            ledger,
            pr: &pr,
            reason: job["reason"].as_str().unwrap_or(""),
            item_text: &text,
            files: &files,
            findings: &findings,
            target_lines: SLICE_TARGET_LINES,
            #[cfg(test)]
            proposal: &proposal,
        },
    )?;
    let mut seen: Vec<&String> = groups.iter().flatten().collect();
    seen.sort();
    let mut want: Vec<&String> = files.iter().map(|f| &f.path).collect();
    want.sort();
    if groups.iter().any(|g| g.is_empty()) || seen != want {
        return Err(parameter(
            "replan_plan_invalid: slices must cover every counted file once",
        ));
    }
    let lines = |path: &String| {
        files
            .iter()
            .find(|f| &f.path == path)
            .map_or(0, |f| f.lines)
    };
    let slices: Vec<Value> = groups
        .iter()
        .enumerate()
        .map(|(n, group)| {
            json!({"key":format!("{item}-S{}", n + 1), "parent":item, "files":group,
                "lines":group.iter().map(lines).sum::<u64>(), "findings":findings})
        })
        .collect();
    job["plan"] = json!({"leg":leg.name, "slices":slices});
    Ok(())
}

/// The idempotency key of the job's routing line: 32 lowercase hex characters, stable per item
/// and PR, so every retry of the same report carries the same key.
fn report_key(job: &Value) -> String {
    let identity = job["batch_key"]
        .as_str()
        .unwrap_or_else(|| job["item"].as_str().unwrap_or(""));
    let suffix = if job["kind"] == "return" {
        format!("\nreturn\n{}", job["reason"].as_str().unwrap_or(""))
    } else {
        job["level"]
            .as_u64()
            .map_or_else(String::new, |level| format!("\nstall\n{level}"))
    };
    let id = Sha256::digest(format!(
        "replan-report\n{identity}\n{}{suffix}",
        job["pr"].as_str().unwrap_or("")
    ));
    format!("{id:x}")[..32].to_string()
}

fn slice_of(value: &Value) -> Slice {
    let strings = |v: &Value| {
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    Slice {
        key: value["key"].as_str().unwrap_or("").into(),
        parent: value["parent"].as_str().unwrap_or("").into(),
        files: strings(&value["files"]),
        lines: value["lines"].as_u64().unwrap_or(0),
        findings: strings(&value["findings"]),
    }
}

fn drive(state: &Path, path: &Path, job: &mut Value, ports: &dyn Ports) -> Result<(), ToolError> {
    if job["kind"] == "return" {
        return returns::drive(state, path, job, ports);
    }
    if job["plan"].is_null() {
        plan_step(job, ports)?;
        save(path, job)?;
    }
    let slices: Vec<Value> = job["plan"]["slices"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let stalled = job["kind"] == "stall";
    for slice in slices.iter().filter(|_| !stalled) {
        let key = slice["key"].clone();
        if job["defined"].as_array().is_some_and(|d| d.contains(&key)) {
            continue;
        }
        ports.define_slice(&slice_of(slice))?;
        job["defined"].as_array_mut().unwrap().push(key);
        save(path, job)?;
    }
    if !stalled && job["closed"] != true {
        ports.close_pr_unmerged(job["pr"].as_str().unwrap_or(""))?;
        job["closed"] = json!(true);
        save(path, job)?;
    }
    let line = || {
        let keys: Vec<_> = slices.iter().filter_map(|s| s["key"].as_str()).collect();
        let action = if stalled {
            "kept open"
        } else {
            "closed unmerged"
        };
        format!(
            "REPLAN {} {} | PR {} {action} | slices {}",
            job["item"].as_str().unwrap_or(""),
            job["reason"].as_str().unwrap_or(""),
            job["pr"].as_str().unwrap_or(""),
            keys.join(" ")
        )
    };
    let pending_line = (job["report"] == "pending").then(line);
    report::deliver(path, job, ports, pending_line)
}

/// Drive one job to its end; on failure the step and the reason stay in the file for the next run.
fn run_job(state: &Path, path: &Path, ports: &dyn Ports) -> String {
    let message = |e: ToolError| e.into_error_data().message.to_string();
    let lock = match pg_worker_core::lockfile::try_lock(&path.with_extension("lock")) {
        Ok(Some(lock)) => lock,
        Ok(None) => return "busy".into(),
        Err(_) => return "replan_state_unavailable: job lock".into(),
    };
    let mut job = match load(path) {
        Ok(job) => job,
        Err(e) => return message(e),
    };
    if job["report"] == "sent" && (job["kind"] != "return" || job["release_verified"] == true) {
        return "done".into();
    }
    let outcome = drive(state, path, &mut job, ports);
    let text = outcome.err().map(message);
    job["error"] = text.as_deref().map_or(Value::Null, |t| json!(t));
    let saved = save(path, &job);
    drop(lock);
    match (text, saved) {
        (Some(text), _) => text,
        (None, Err(e)) => message(e),
        (None, Ok(())) => "done".into(),
    }
}

/// Run every queued job; the result lists `(job file, outcome)` with the refusal text on failure.
pub(crate) fn run_pending(state: &Path, ports: &dyn Ports) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(job_dir(state)) else {
        return vec![];
    };
    let mut paths: Vec<_> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, run_job(state, path, ports))
        })
        .collect()
}
