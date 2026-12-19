//! Native CLI writer lifecycle, independent of placement and transport.
use crate::writer_control::STOPPED;
use pg_worker_core::run::record::{REVIEW_UNSEATED, REVIEW_UNSEATED_EXIT};
use serde_json::{json, Value};
use std::path::PathBuf;
#[path = "native_writer_checks.rs"]
mod checks;
#[path = "native_writer_flow.rs"]
pub(crate) mod flow;
pub(crate) use flow::review_budget_seconds;
use flow::writer_attempt;
#[path = "native_fix_findings.rs"]
mod fix_findings;
#[path = "native_writer_nav.rs"]
pub(crate) mod nav;
#[path = "native_writer_pre_review.rs"]
mod pre_review;
#[path = "native_writer_prompt.rs"]
mod prompt_text;
#[path = "native_writer_push.rs"]
mod push;
#[path = "native_writer_quota.rs"]
pub(crate) mod quota;
#[path = "native_writer_report.rs"]
mod report;
pub(crate) use report::status_contents;
#[path = "native_writer_review_record.rs"]
pub(crate) mod review_record;
#[path = "native_writer_round.rs"]
pub(crate) mod rounds;
pub(crate) use review_record::{
    admit_batch_push, offer_writer_checks, record_head_acceptance, record_review,
    record_writer_checks_only,
};
#[path = "native_writer_stage.rs"]
pub(super) mod stage;
#[path = "native_writer_timing.rs"]
mod timing;
#[path = "native_writer_turn_steer.rs"]
mod turn_steer;
use turn_steer::resume;
#[path = "native_writer_wait.rs"]
pub(crate) mod wait;
#[cfg(test)]
pub(super) use timing::complete_fix_round;
use timing::resume_review_fix;
#[cfg(target_os = "linux")]
pub(super) use timing::settle_fix_progress;
pub(crate) use timing::writer_slice_keys;
pub(super) use timing::{begin_fix_round, verify_round_head};
#[cfg(target_os = "linux")]
pub(crate) use timing::{execute_turn as batch_turn, fix_prompt};
/// Drive the whole batch through review, affected checks and publication in one session.
pub(crate) trait Driver {
    fn prepare(&mut self) -> Result<String, String>;
    fn refresh_base(&mut self) -> Result<String, String>;
    fn prepare_review(&mut self, _head: &str) -> Result<Option<ReviewBase>, String> {
        Ok(None)
    }
    /// Sample the filesystem that limits this writer's available space.
    fn disk_free(&mut self) -> Result<DiskSample, String>;
    /// Check the requested floor using this driver's disk measurements.
    fn check_disk_floor(&mut self, floor_gib: u64) -> Result<(), String> {
        self.disk_free()?.require(floor_gib)
    }
    /// Build or load the navigation index for `commit` before a writer turn: the record entry
    /// naming its identity and commit, or None when the host has no index builder.
    fn prepare_context(&mut self, _commit: &str) -> Result<Option<Value>, String> {
        Ok(None)
    }
    /// Finish build admission before opening the writer turn interval.
    fn prepare_turn(&mut self, _record: &mut Value) -> Result<(), String> {
        Ok(())
    }
    fn execute(&mut self, session: Option<&str>, prompt: &str) -> Result<String, String>;
    /// Load the public-memory prompt prefix on the writer host.
    fn memory_brief(&self) -> Option<String> {
        None
    }
    /// Repeat the current handoff path when a writer resumes an existing session.
    fn memory_reminder(&self) -> Option<String> {
        None
    }
    /// Submit public envelopes after a completed writer turn and return its receipt report.
    fn submit_memory(&self) -> Option<Value> {
        None
    }
    /// Read the commit hook's Python policy refusal for the turn just completed.
    fn language_refusal(&self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn head(&mut self) -> Result<String, String>;
    /// Report staged or unstaged tracked changes in the writer worktree.
    fn tracked_changes(&mut self) -> Result<bool, String> {
        Ok(false)
    }
    /// Capture the worktree's recovery evidence when the run ends dirty.
    fn capture_uncommitted(&self, _head: &str) -> Result<Value, String> {
        Ok(Value::Null)
    }
    fn has_commits_beyond(&mut self, base: &str, head: &str) -> Result<bool, String>;
    /// Preserve a terminal writer head and hand it to alpha intake.
    fn collect_alpha(&mut self, _head: &str) -> Result<Option<Value>, String> {
        Ok(None)
    }
    /// Schedule alpha intake without making a terminal writer hold its place during verification.
    fn defer_alpha(&mut self, head: &str) -> Result<Option<Value>, String> {
        self.collect_alpha(head)
    }
    /// Run the fast checks on `head`; success writes that head's stamp.
    fn fast_checks(&mut self, head: &str) -> Result<(), String>;
    /// Count the failed check steps for this head.
    fn failed_check_count(&self, _head: &str) -> u64 {
        1
    }
    /// Return the host state that owns this writer's round ledger.
    fn round_state(&self) -> Option<&std::path::Path> {
        None
    }
    /// Release the build target and reclaim it after a terminal run.
    fn end_cargo_target(&mut self, _completed: bool) {}
    /// Collect the admission record for this run, including wait duration and holder identity.
    fn cargo_check_waits(&self) -> Option<Value> {
        None
    }
    /// Choose a host for a new head, when the driver supports fleet placement.
    fn place_fast_checks(&mut self, _record: &Value) -> Option<Value> {
        None
    }
    /// Choose an eligible replacement after a timed-out check reports host load.
    fn replace_fast_check_host(&mut self, _record: &Value, _busy_host: &str) -> Option<Value> {
        None
    }
    /// Run on the host previously selected for this head.
    fn fast_checks_at(&mut self, head: &str, _placement: &Value) -> Result<(), String> {
        self.fast_checks(head)
    }
    /// Whether the fast-checks stamp for exactly `head` exists.
    fn stamped(&mut self, head: &str) -> bool;
    /// Start one review run on `head` and return its structured verdict, read from the
    /// review run record: `verdict` (ACCEPT, REQUEST_CHANGES or no_verdict), `head`,
    /// `run_id`, `text`. `previous` is the last REQUEST_CHANGES review, for a delta review.
    fn review(&mut self, head: &str, previous: Option<&Value>) -> Result<Value, String>;
    /// Decide whether the accepted review may also cover a check-fix commit.
    fn small_check_fix(&self, _accepted: &str, _fixed: &str) -> bool {
        false
    }
    /// Run the repository's short gates before opening a review.
    fn pre_review_gates(&mut self) -> Result<(), String> {
        self.gates()
    }
    /// Publication gates, including profile-specific held-out evidence.
    fn gates(&mut self) -> Result<(), String>;
    /// Push the accepted head; returns the pushed ref, or None when no push is configured.
    fn push(&mut self, _head: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// Publish a checked head to its configured review lane, if any.
    fn push_for_review(&mut self, _head: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// Hand off the current committed head after a quota stop through the ordinary push hooks.
    fn push_at_quota(&mut self, head: &str) -> Result<Option<String>, String> {
        self.push(head)
    }
    /// Book a usage-limit stop of the writer leg in the leg state the route reads.
    fn record_quota(&mut self, _limit: &quota::Limit) -> Result<(), String> {
        Ok(())
    }
    /// Whether this driver can release its place and retain its running supervisor in a queue.
    fn supports_capacity_wait(&self) -> bool {
        false
    }
    /// Wait for another admission attempt, checking whether the operator stopped the writer.
    fn capacity_wait(&mut self, attempt: u32) -> Result<(), String> {
        self.infra_wait(attempt);
        Ok(())
    }
    /// Back off before fast-check rerun `attempt` (1-based) after an infrastructure refusal.
    fn infra_wait(&mut self, attempt: u32) {
        std::thread::sleep(std::time::Duration::from_secs(
            30 << attempt.saturating_sub(1).min(3),
        ));
    }
    fn define_writer_slices(&self, _record: &Value, _head: &str) -> Result<Option<Value>, String> {
        Ok(None)
    }
    fn save(&mut self, record: &Value) -> Result<(), String>;
    fn pending_steer(&self, _record: &Value) -> Result<Vec<crate::native_steer::Message>, String> {
        Ok(Vec::new())
    }
    /// Skill text from origin/main of the run checkout; absent when unreadable.
    fn skill(&mut self, _name: &str) -> Result<String, String> {
        Err("skill unavailable".into())
    }
}
#[derive(serde::Serialize)]
pub(crate) struct ReviewBase {
    pub head: String,
    pub base: String,
    pub upstream_floor: String,
    pub diff_base: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebase_review: Option<RebaseReview>,
    pub main: String,
    pub observed_main: String,
    pub mode: &'static str,
    /// The unmerged paths of a `conflict` basis.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conflict_files: Vec<String>,
    #[serde(skip)]
    pub already_on_main: bool,
}
/// The review range selected after the prior head ceased to be an ancestor.
#[derive(serde::Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub(crate) enum RebaseReview {
    Delta {
        previous_head: String,
        mapped_head: String,
        previous_base: String,
        base_changed_files: Vec<String>,
    },
    Full {
        previous_head: String,
        reason: &'static str,
    },
}
/// Retry budget for stale bases and review infrastructure failures.
pub(crate) const REVIEW_TRIES: usize = 3;
/// A native writer yields its head after this many attempts without a verdict.
pub(crate) const NO_VERDICT_ATTEMPTS: usize = 2;
/// Free disk a writer start needs, before and after its worktree is created.
pub(crate) const DISK_FLOOR_GB: u64 = 5;
pub(crate) const REVIEW_DEFERRED: &str = "deferred_to_batch_seat";
/// Fast-check fix turns per head before the run fails.
const FAST_CHECK_FIXES: usize = 2;
/// A refused push can trigger two fix turns, subject to the overall review cap.
const PUSH_FIXES: usize = 2;
/// Resumes after turns that left no commit beyond the base before the run fails.
const NO_COMMIT_RESUMES: usize = 2;
/// Fast-check reruns on the same head after infrastructure refusals before the run ends
/// BLOCKED `gate_unavailable` (resumable; never `no_commit`).
const INFRA_RERUNS: u32 = 4;
pub(crate) const FAST_CHECKS_BUSY: &str = "fast_checks_busy";
pub(crate) use pg_worker_core::fast_check_stamp::HOST_BUSY;
const FAST_CHECK_BUSY_TRIES: u32 = 3;
/// Refusals of the build infrastructure, not of the change: a cargo pool slot or the cargo
/// lease stayed busy, or the disk is below its floor.
const INFRA_MARKERS: &[&str] = &[
    "cargo pool slots are busy",
    "cargo lease unavailable",
    "CargoLeaseTimeout",
    "cache lease held",
    "disk_low",
];
/// Failures of the change itself; a fast-check output carrying one goes to the writer.
const CHANGE_MARKERS: &[&str] = &[
    "error[",
    "FAILED",
    "panicked at",
    "could not compile",
    "Diff in ",
];
/// The infrastructure cause of a fast-check failure whose only errors are infrastructure refusals.
pub(crate) fn infra_cause(failure: &str) -> Option<&'static str> {
    if CHANGE_MARKERS.iter().any(|m| failure.contains(m)) {
        return None;
    }
    INFRA_MARKERS.iter().copied().find(|m| failure.contains(m))
}
/// Stop rule after a REQUEST_CHANGES round, given the confirmed HIGH+MED count of every
/// round so far: the round progress rule of `round_progress`, applied to the round just
/// finished. The one seam a later stop rule replaces.
pub(crate) fn round_stop(counts: &[u64]) -> Option<&'static str> {
    if counts.len() as u64 >= crate::round_progress::MAX_ROUNDS {
        return Some("round_cap");
    }
    crate::round_progress::stop_reason(counts, counts.len() as u64, false)
}
/// HIGH+MED (P1/P2) finding lines of a review text.
pub(crate) fn high_med(text: &str) -> u64 {
    text.lines()
        .filter(|line| crate::pre_review::finding_description(line).is_some())
        .count() as u64
}
/// Describe the admitted writer and retain the brief that determines its reporting obligations.
pub(super) fn manifest(record: &Value, brief: &str, try_count: u64) -> Value {
    json!({
        "name":record["run_id"], "host":record["host"], "worktree":record["cwd"],
        "brief":brief, "effort":record["effort"].as_str().unwrap_or("medium"), "try_count":try_count
    })
}

/// Start the native writer lifecycle with the admitted brief.
pub(crate) fn run(driver: &mut impl Driver, mut record: Value, brief: &str) -> Value {
    if let Some(result) = retry_publication(driver, &mut record) {
        return finish(driver, record, result);
    }
    record["manifest"] = manifest(&record, brief, 0);
    record["review_rounds"] = json!(0);
    let result = lifecycle(driver, &mut record, brief)
        .or_else(|failure| quota_stop(driver, &mut record, failure));
    finish(driver, record, result)
}

/// Continue from an admitted head, carrying a saved Codex session when one exists.
pub(crate) fn run_resume<'a>(
    driver: &mut impl Driver,
    mut record: Value,
    session: impl Into<Option<&'a str>>,
    prompt: &str,
) -> Value {
    if let Some(result) = retry_publication(driver, &mut record) {
        return finish(driver, record, result);
    }
    let session = session.into();
    let mut prompt = std::borrow::Cow::Borrowed(prompt);
    if session.is_none() {
        let reviewed = if record["review"]["verdict"] == "REQUEST_CHANGES" {
            record["review"]["head"].as_str()
        } else if record["writer_fix_round"]["status"] == "running" {
            record["writer_fix_round"]["reviewed_head"].as_str()
        } else {
            None
        };
        if let Some(reviewed) = reviewed.map(str::to_owned) {
            if let Err(error) = verify_round_head(driver, &record, "replacement session", &reviewed)
            {
                return finish(driver, record, Err(error));
            }
            if record["writer_fix_round"]["status"] != "running" {
                begin_fix_round(&mut record, "", &reviewed);
            }
            if let Some(text) = record["review"]["text"].as_str() {
                prompt = std::borrow::Cow::Owned(timing::relaunch_findings(
                    &prompt, &record, text, false,
                ));
            }
        }
    }
    let result = writer_attempt(driver, &mut record, &prompt, session, false)
        .or_else(|failure| quota_stop(driver, &mut record, failure));
    finish(driver, record, result)
}

/// Sequence the next terminal ledger row for a reopened writer.
pub(crate) fn next_resume_number(record: &Value) -> Result<u64, String> {
    record["resume_number"]
        .as_u64()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| "resume number overflow".into())
}

/// A saved review deferral invalidates pending push authority for its exact head.
fn retry_publication(
    driver: &mut impl Driver,
    record: &mut Value,
) -> Option<Result<i32, (i32, String)>> {
    let head = record["push_pending"].as_str()?;
    if !record["review_cause"].is_null() && review_record::deferred_head(record) == Some(head) {
        return Some(Err((7, format!("push requires a reviewed head: {head}"))));
    }
    push::retry(driver, record)
}

/// Revalidate the saved head through review, checks and publication without executing Codex.
pub(crate) fn run_recheck(driver: &mut impl Driver, mut record: Value) -> Value {
    if record["writer_fix_round"]["status"] == "running" {
        return finish(
            driver,
            record,
            Err((7, "review fix turn has not completed".into())),
        );
    }
    if record["review"]["verdict"] == "REQUEST_CHANGES"
        && record["review"]["head"].is_string()
        && record["review"]["head"] == record["final_head"]
    {
        return finish(
            driver,
            record,
            Err((
                7,
                "NO-NEW-COMMITS: the last reviewed head still requires changes".into(),
            )),
        );
    }
    review_record::clear_deferred_route(&mut record);
    push::retire_intent(&mut record);
    let fields = record.as_object_mut().unwrap();
    for name in [
        "review",
        "fast_checks",
        "review_ready",
        "check_fix_from",
        "accepted_check_fix",
        "review_status",
        "review_causes",
        "review_deferred_reason",
    ] {
        fields.remove(name);
    }
    let result = writer_attempt(driver, &mut record, "", None, true);
    finish(driver, record, result)
}

/// Save the terminal state, including the admission step when the base deadline expired.
fn finish(
    driver: &mut impl Driver,
    mut record: Value,
    result: Result<i32, (i32, String)>,
) -> Value {
    let (mut exit, mut reason) = match result {
        Ok(code) => (code, None),
        Err((code, why)) => (code, Some(why)),
    };
    let timeout = crate::native_writer_host::worktree::TIMEOUT;
    if let Some(step) = reason
        .as_deref()
        .and_then(|why| why.strip_prefix(timeout))
        .and_then(|detail| detail.strip_prefix(": "))
    {
        record["admission_step"] = json!(step);
        record["error"] = json!(reason);
        reason = Some(timeout.into());
    } else if let Some(head) = record["gitconfig_gate_failure"]
        .is_null()
        .then(|| driver.head().ok())
        .flatten()
    {
        match preserve_dirty_terminal(driver, &mut record, &head) {
            Ok(true) => {
                if let Some(previous) = reason.replace("uncommitted_edits".into()) {
                    if previous != "uncommitted_edits" {
                        record["terminal_error"] = json!(previous);
                    }
                }
                if matches!(exit, 0 | REVIEW_UNSEATED_EXIT) {
                    exit = 7;
                }
            }
            Err(failure) if matches!(exit, 0 | REVIEW_UNSEATED_EXIT) => {
                exit = 7;
                reason = Some(failure);
            }
            _ => {}
        }
        if exit == 0 && record["final_head"] != head {
            exit = 7;
            reason = Some("HEAD changed after review".into());
        }
        record["final_head"] = json!(head);
        if exit == REVIEW_UNSEATED_EXIT {
            if record["review_cause"].is_null() {
                record["review_status"] = json!(REVIEW_UNSEATED);
            }
            record["review_alert"] = json!({"head":head,"reason":reason});
            eprintln!(
                "{REVIEW_UNSEATED} {head}: {}",
                reason.as_deref().unwrap_or_default()
            );
        }
        if reason.as_deref() != Some("uncommitted_edits")
            && !(exit == REVIEW_UNSEATED_EXIT && !record["review_cause"].is_null())
        {
            collect_terminal_head(driver, &mut record, &head);
        }
    }
    record["exit_code"] = json!(exit);
    record["status"] = json!(if reason.as_deref() == Some(STOPPED) {
        "stopped"
    } else if exit == REVIEW_UNSEATED_EXIT {
        REVIEW_UNSEATED
    } else if exit == 2 {
        "refused"
    } else if exit == 0 {
        "completed"
    } else {
        "failed"
    });
    record["reason"] = json!(reason);
    if exit == 0 && record["status_line"] == "DONE" && record["review"]["verdict"] == "ACCEPT" {
        record["review_test_status"] = json!(if record["review"]["tested"] == true {
            "reported"
        } else {
            "untested"
        });
    }
    if matches!(exit, 4 | 9 | REVIEW_UNSEATED_EXIT)
        || (exit == 7
            && reason
                .as_deref()
                .is_some_and(|why| why.starts_with(FAST_CHECKS_BUSY)))
    {
        record["result"] = json!("BLOCKED");
    }
    if exit == quota::EXIT {
        record["result"] = json!("QUOTA");
    }
    record["ended"] = json!(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64());
    if let Err(error) = driver.save(&record) {
        eprintln!("native writer record save failed: {error}");
    }
    driver.end_cargo_target(record["ended"].is_number());
    record
}

/// Preserve dirty edits only when the checkout's Git configuration passed the turn gate.
pub(super) fn preserve_dirty_terminal(
    driver: &mut impl Driver,
    record: &mut Value,
    head: &str,
) -> Result<bool, String> {
    if record["gitconfig_gate_failure"].is_string() || !driver.tracked_changes()? {
        return Ok(false);
    }
    let mut completion = "FAILED uncommitted_edits".to_owned();
    match driver.capture_uncommitted(head) {
        Ok(receipt) => {
            if let (Some(path), Some(stat)) =
                (receipt["patch"].as_str(), receipt["diffstat"].as_str())
            {
                completion.push_str(&format!(
                    " patch {path} ({})",
                    stat.lines().map(str::trim).collect::<Vec<_>>().join(", ")
                ));
            }
            record["recovery"] = receipt;
        }
        Err(error) => record["recovery_error"] = json!(error),
    }
    record["error"] = json!(completion);
    record["status_line"] = record["error"].clone();
    Ok(true)
}

/// Send only commits made beyond the original writer base to alpha.
pub(super) fn collect_terminal_head(driver: &mut impl Driver, record: &mut Value, head: &str) {
    if record["writer_fix_round"]["status"] == "running"
        || record["gitconfig_gate_failure"].is_string()
    {
        return;
    }
    let Some(base) = record["admitted_base_sha"]
        .as_str()
        .or_else(|| record["base_sha"].as_str())
    else {
        return;
    };
    match driver.has_commits_beyond(base, head).and_then(|changed| {
        if changed {
            if record["review_status"] == REVIEW_UNSEATED {
                driver.defer_alpha(head)
            } else {
                driver.collect_alpha(head)
            }
        } else {
            Ok(None)
        }
    }) {
        Ok(Some(intake)) => record["alpha"] = intake,
        Ok(None) => (),
        Err(error) => record["alpha"] = json!({"writer": head, "state": "error", "error": error}),
    }
}
/// Available filesystem bytes and the path where they were measured.
pub(crate) struct DiskSample {
    pub path: PathBuf,
    pub bytes: u64,
}

impl DiskSample {
    /// Refuse below the specified GiB floor and retain the limiting sample in the reason.
    pub(crate) fn require(&self, floor_gib: u64) -> Result<(), String> {
        if self.bytes < floor_gib << 30 {
            return Err(format!(
                "disk_low: need {floor_gib} GiB free at {}; available_bytes={}",
                self.path.display(),
                self.bytes
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn fixture(gib: u64) -> Self {
        Self {
            path: PathBuf::from("fixture-worktree"),
            bytes: gib << 30,
        }
    }
}

/// Apply the start floor to the writer's limiting filesystem.
pub(crate) fn admit_disk(
    driver: &mut impl Driver,
    record: &mut Value,
) -> Result<(), (i32, String)> {
    wait::retry(driver, record, "disk", wait::cargo_capacity, |driver| {
        driver.check_disk_floor(DISK_FLOOR_GB)
    })
    .map_err(|error| (if error == STOPPED { 10 } else { 8 }, error))
}
/// Prepare a writer session and keep its assigned work with any open findings.
fn lifecycle(
    driver: &mut impl Driver,
    record: &mut Value,
    brief: &str,
) -> Result<i32, (i32, String)> {
    admit_disk(driver, record)?;
    let mut saved_session = if record["landing_resume"] == true {
        Some(
            record["session_id"]
                .as_str()
                .ok_or((5, "saved writer session unavailable".to_owned()))?
                .to_owned(),
        )
    } else {
        record["base_sha"] = json!(driver.prepare().map_err(|e| (5, e))?);
        record["admitted_base_sha"] = record["base_sha"].clone();
        None
    };
    // Worktree creation can consume disk after placement admitted this host.
    admit_disk(driver, record)?;
    record["base_admitted"] = json!(true);
    driver.save(record).map_err(|e| (6, e))?;
    if saved_session.is_none() {
        nav::admit(driver, record, 5)?;
    }
    let skill = driver.skill(crate::role_header::skill_name(brief)).ok();
    let prompt = crate::role_header::compose("codex", brief, skill.as_deref());
    for attempt in 1..=3 {
        record["manifest"]["try_count"] = json!(attempt);
        driver.save(record).map_err(|e| (6, e))?;
        // A relaunched session inherits the open findings of the last review.
        let open = (record["review"]["verdict"] == "REQUEST_CHANGES")
            .then(|| record["review"]["text"].as_str().unwrap_or("").to_owned());
        let launch = match open {
            Some(text) => {
                timing::relaunch_findings(&prompt, record, &text, saved_session.is_none())
            }
            None => match latest_push_failure(record) {
                Some(failure) => {
                    format!("{prompt}\nUnresolved push failure on this worktree:\n{failure}\n")
                }
                None => prompt.clone(),
            },
        };
        match writer_attempt(
            driver,
            record,
            &launch,
            saved_session.take().as_deref(),
            false,
        ) {
            Err((_, error)) if error == STOPPED => return Err((10, error)),
            Err((quota::EXIT, error)) => return Err((quota::EXIT, error)),
            Err((6, error)) => {
                let fix = &record["writer_fix_round"];
                if fix["status"] == "running" {
                    let (Some(reviewed), Some(session)) =
                        (fix["reviewed_head"].as_str(), fix["session_id"].as_str())
                    else {
                        return Err((6, error));
                    };
                    if let Err((_, refusal)) = verify_round_head(driver, record, session, reviewed)
                    {
                        return Err((6, format!("{error}; {refusal}")));
                    }
                } else if let Err((_, refusal)) = timing::require_committed_worktree(driver) {
                    return Err((6, format!("{error}; {refusal}")));
                }
                record["last_writer_failure"] = json!(error);
                driver.save(record).map_err(|e| (9, e))?;
                if attempt == 3 {
                    return Err((
                        9,
                        "writer failed three times; relaunch budget exhausted".into(),
                    ));
                }
                admit_disk(driver, record)
                    .map_err(|(code, reason)| (if code == 10 { 10 } else { 9 }, reason))?;
                record["base_sha"] = json!(driver
                    .refresh_base()
                    .map_err(|e| (if e == STOPPED { 10 } else { 9 }, e))?);
                for key in ["session_id", "final_head", "resumes"] {
                    record.as_object_mut().unwrap().remove(key);
                }
                // The relaunched turn works on the refreshed base: its index is rebuilt first.
                nav::admit(driver, record, 9)?;
            }
            result => return result,
        }
    }
    unreachable!()
}
/// Fields of an ended run that `writer-resume` of a saved request drops before it restarts.
pub(crate) const SAVED_REOPEN_FIELDS: &[&str] = &[
    "ended",
    "exit_code",
    "error",
    "reason",
    "result",
    "status_line",
    "review_status",
    "review_causes",
    "review_deferred_reason",
    "review_deferred",
    "review_deferred_head",
    "writer_checks_only",
    "review_alert",
    "admission_step",
    "terminal_error",
];
/// Fields of an ended run that `pg-spawnd resume` drops before it restarts.
pub(crate) const RESUME_REOPEN_FIELDS: &[&str] = &[
    "ended",
    "exit_code",
    "error",
    "reason",
    "result",
    "round_stop",
    "round_counts",
    "status_line",
    "review_test_status",
    "review_causes",
    "review_status",
    "review_alert",
    "admission_step",
    "terminal_error",
    "push_retry_count",
    "pushed",
    "ledger_error",
];
/// Reopen an ended run by clearing the previous outcome, including any supervisor error.
pub(crate) fn clear_ended(record: &mut Value, fields: &[&str]) {
    let pending_publication = record["push_pending"].is_string();
    if let Some(map) = record.as_object_mut() {
        map.remove("error");
        for key in fields {
            let review_binding = matches!(
                *key,
                "review_status"
                    | "review_deferred"
                    | "review_deferred_head"
                    | "review_deferred_reason"
                    | "writer_checks_only"
            );
            if !(pending_publication && review_binding) {
                map.remove(*key);
            }
        }
    }
    quota::clear(record);
}
/// A writer turn that hit the usage limit ends the run at once: relaunching or resuming
/// spends turns on a known quota state. The limit is booked in the leg state, the committed
/// head is pushed through the push gate, and the status line names the reset time.
fn quota_stop(
    driver: &mut impl Driver,
    record: &mut Value,
    failure: (i32, String),
) -> Result<i32, (i32, String)> {
    let Some(limit) = (failure.0 == quota::EXIT)
        .then(|| quota::from_error(&failure.1))
        .flatten()
    else {
        return Err(failure);
    };
    record["quota_limited"] =
        json!({"line":limit.line, "reset":limit.reset, "reset_epoch":limit.reset_epoch});
    record["status_line"] = json!(format!("QUOTA {}", limit.label()));
    if driver.record_quota(&limit).is_err() {
        record["quota_record_error"] = json!(true);
    }
    let Ok(head) = driver.head() else {
        return Err(failure);
    };
    record["final_head"] = json!(head);
    if record["writer_fix_round"]["status"] == "running" {
        // An interrupted review fix can leave commits without completing its turn.
        return Err(failure);
    }
    let base = record["base_sha"].as_str().unwrap_or("").to_owned();
    if !driver.has_commits_beyond(&base, &head).unwrap_or(false) {
        return Err(failure);
    }
    match driver.push_at_quota(&head) {
        Ok(target) => {
            record["pushed"] = json!(target);
            Err(failure)
        }
        Err(refusal) => {
            push_failure(record, &head, &refusal);
            Err((
                quota::EXIT,
                format!("{} (push of {head} refused: {refusal})", failure.1),
            ))
        }
    }
}
fn latest_push_failure(record: &Value) -> Option<&str> {
    let failure = record["push_failures"].as_array()?.last()?;
    (record["review"]["head"] == failure["head"])
        .then(|| failure["output"].as_str())
        .flatten()
}

fn round_cap(record: &Value) -> bool {
    if rounds::tracked(record) {
        return rounds::at_cap(record);
    }
    record["review_rounds"].as_u64().unwrap_or(0) >= crate::round_progress::MAX_ROUNDS
}

fn push_failure(record: &mut Value, head: &str, failure: &str) -> usize {
    let history = record
        .as_object_mut()
        .unwrap()
        .entry("push_failures")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .unwrap();
    history.push(json!({
        "head":head, "output":failure, "at":chrono::Utc::now().to_rfc3339()
    }));
    let retries = record["push_retry_count"]
        .as_u64()
        .unwrap_or(0)
        .saturating_add(1);
    record["push_retry_count"] = json!(retries);
    usize::try_from(retries).unwrap_or(usize::MAX)
}

#[derive(Debug)]
enum ReviewRound {
    Report(Value),
    Exhausted(Vec<Value>),
    Deferred {
        cause: pg_worker_core::batch_steps::ReviewRouteCause,
        prior_attempt: Option<String>,
    },
}

/// Keep exact-head seat failures separate from failures to obtain a review record.
fn review_round(
    driver: &mut impl Driver,
    record: &mut Value,
    head: &str,
    previous: Option<&Value>,
    deadline: f64,
) -> Result<ReviewRound, (i32, String)> {
    let mut last = String::from("no review run");
    let mut misses = Vec::new();
    let mut weak = false;
    for _ in 0..REVIEW_TRIES {
        if pg_worker_core::run::finalize::now() >= deadline {
            return Err((REVIEW_UNSEATED_EXIT, format!("review_deadline: {last}")));
        }
        let result = wait::review(driver, record, head, previous, false, || {
            if pg_worker_core::run::finalize::now() >= deadline {
                return Err("review_deadline: reviewer family coverage still outstanding".into());
            }
            Ok(())
        });
        match result {
            Ok(review) if review["head"] == head && review["status"] == REVIEW_DEFERRED => {
                if review_record::checks_only_route(&review) {
                    return Ok(ReviewRound::Report(review));
                }
                let cause = review_record::route_cause(&review).map_err(|reason| (4, reason))?;
                return Ok(ReviewRound::Deferred {
                    cause,
                    prior_attempt: (last != "no review run")
                        .then(|| pg_worker_core::redact::redact(&last)),
                });
            }
            Ok(review)
                if review["head"] == head
                    && ["ACCEPT", "REQUEST_CHANGES"]
                        .contains(&review["verdict"].as_str().unwrap_or("")) =>
            {
                return Ok(ReviewRound::Report(review));
            }
            Ok(review) if review["status"] == "client_missing" => {
                return Err((
                    10,
                    review["reason"]
                        .as_str()
                        .unwrap_or("client_missing")
                        .to_owned(),
                ));
            }
            Ok(review) if review["head"] == head && review["status"] == "base_stale" => {
                return Ok(ReviewRound::Report(review));
            }
            Ok(review) if review["status"] == "review_running" => {
                return Err((
                    4,
                    review["reason"]
                        .as_str()
                        .unwrap_or("review_running")
                        .to_owned(),
                ));
            }
            Ok(review) => {
                if let Some(reason) = review["reason"]
                    .as_str()
                    .filter(|reason| crate::native_review_verdict::seat_refusal(reason))
                {
                    return Err((REVIEW_UNSEATED_EXIT, reason.to_owned()));
                }
                weak = review["reason"] != "NOREVIEW"
                    && (review["status"] == "no_verdict" || review["verdict"].is_string());
                last = crate::native_review_verdict::weak_diagnostic(&review);
                if review["head"] == head
                    && review["verdict"] == "no_verdict"
                    && review["reason"] != "weak_verdict"
                    && review["finalized_weak"] != true
                {
                    let parts = &review["exhausted_parts"];
                    let part_exhausted = parts.as_array().is_some_and(|parts| !parts.is_empty());
                    if review["split_review"] == true && !part_exhausted {
                        continue;
                    }
                    misses.push(json!({"run_id":review["run_id"],"reason":last,
                        "exhausted_parts":parts}));
                    if misses.len() == NO_VERDICT_ATTEMPTS || part_exhausted {
                        return Ok(ReviewRound::Exhausted(misses));
                    }
                }
            }
            Err(error) if error == STOPPED => return Err((10, error)),
            Err(error) if error.starts_with("NO-NEW-COMMITS:") => return Err((7, error)),
            Err(error) if crate::native_review_verdict::seat_refusal(&error) => {
                return Err((REVIEW_UNSEATED_EXIT, error))
            }
            Err(error) => {
                weak = false;
                last = error;
            }
        }
        if pg_worker_core::run::finalize::now() >= deadline {
            return Err((REVIEW_UNSEATED_EXIT, format!("review_deadline: {last}")));
        }
    }
    Err((
        4,
        format!(
            "{}: no review run returned a verdict on {head}: {}",
            if weak {
                "weak_verdict"
            } else {
                "review_failed"
            },
            last,
        ),
    ))
}
#[cfg(test)]
#[path = "native_writer_infra_tests.rs"]
mod infra_tests;
#[cfg(test)]
#[path = "native_writer_lane_tests.rs"]
mod lane_tests;
#[cfg(test)]
#[path = "native_writer_tests.rs"]
mod tests;
