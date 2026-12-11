//! Native CLI writer lifecycle, independent of placement and transport.
use crate::writer_control::STOPPED;
use serde_json::{json, Value};
#[path = "native_writer_nav.rs"]
pub(crate) mod nav;
#[path = "native_writer_prompt.rs"]
mod prompt_text;
#[path = "native_writer_push.rs"]
mod push;
#[path = "native_writer_quota.rs"]
pub(crate) mod quota;
#[path = "native_writer_review_record.rs"]
mod review_record;
pub(crate) use review_record::{record_head_acceptance, record_review};
#[path = "native_writer_stage.rs"]
mod stage;
#[path = "native_writer_timing.rs"]
mod timing;
#[cfg(target_os = "linux")]
pub(crate) use timing::execute_turn as batch_turn;
/// Batch writer driver (R-batch-01..04, 06): one writer session, fast checks per head,
/// an other-family review run on the exact head, fixes in the same session.
pub(crate) trait Driver {
    fn prepare(&mut self) -> Result<String, String>;
    fn refresh_base(&mut self) -> Result<String, String>;
    fn prepare_review(&mut self, _head: &str) -> Result<Option<ReviewBase>, String> {
        Ok(None)
    }
    fn disk_gb(&mut self) -> Result<u64, String>;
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
    fn head(&mut self) -> Result<String, String>;
    fn has_commits_beyond(&mut self, base: &str, head: &str) -> Result<bool, String>;
    /// Run the fast checks on `head`; success writes that head's stamp.
    fn fast_checks(&mut self, head: &str) -> Result<(), String>;
    /// The run is over: release its cargo target, removing it when the run `completed`.
    fn end_cargo_target(&mut self, _completed: bool) {}
    /// Collect the admission record for this run, including wait duration and holder identity.
    fn cargo_check_waits(&self) -> Option<Value> {
        None
    }
    /// Choose a host for a new head, when the driver supports fleet placement.
    fn place_fast_checks(&mut self, _record: &Value) -> Option<Value> {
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
    /// Final gates on the accepted head, the commit-trailer gate included.
    fn gates(&mut self) -> Result<(), String>;
    /// Push the accepted head; returns the pushed ref, or None when no push is configured.
    fn push(&mut self, _head: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    /// Book a usage-limit stop of the writer leg in the leg state the route reads.
    fn record_quota(&mut self, _limit: &quota::Limit) -> Result<(), String> {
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
    pub main: String,
    pub observed_main: String,
    pub mode: &'static str,
    /// The unmerged paths of a `conflict` basis.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conflict_files: Vec<String>,
    #[serde(skip)]
    pub already_on_main: bool,
}
/// Review attempts per round before the run ends BLOCKED for want of a verdict.
pub(crate) const REVIEW_TRIES: usize = 3;
/// Free disk a writer start needs, before and after its worktree is created.
pub(crate) const DISK_FLOOR_GB: u64 = 5;
const REVIEW_DEFERRED: &str = "deferred_to_batch_seat";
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
/// Fast checks on `head`, rerun on the same head with backoff while they fail only on an
/// infrastructure refusal; no writer turn runs in between.
fn fast_checks_through_infra(
    driver: &mut impl Driver,
    record: &mut Value,
    head: &str,
) -> Result<Result<(), String>, (i32, String)> {
    if record["fast_check_placements"][head].is_null() {
        if let Some(decision) = driver.place_fast_checks(record) {
            record["fast_check_placements"][head] = decision;
            driver.save(record).map_err(|error| (6, error))?;
        }
    }
    let placement = record["fast_check_placements"][head].clone();
    let mut attempt = 0;
    let mut busy_runs = 0;
    loop {
        let result = driver.fast_checks_at(head, &placement);
        if let Some(waits) = driver.cargo_check_waits() {
            record["cargo_check_waits"] = waits;
        }
        let Err(failure) = result else {
            return Ok(Ok(()));
        };
        if failure == STOPPED {
            return Err((10, STOPPED.into()));
        }
        if failure.starts_with(FAST_CHECKS_BUSY) {
            busy_runs += 1;
            record["fast_checks"] = json!({"head":head, "status":"busy", "output":failure});
            driver.save(record).map_err(|e| (6, e))?;
            if busy_runs == FAST_CHECK_BUSY_TRIES {
                return Err((7, failure));
            }
        } else {
            let Some(cause) = infra_cause(&failure) else {
                return Ok(Err(failure));
            };
            if attempt >= INFRA_RERUNS {
                record["fast_checks"] =
                    json!({"head":head, "status":"unavailable", "cause":cause, "output":failure});
                return Err((
                    4,
                    format!(
                        "gate_unavailable: {cause} on {head} after {attempt} reruns: {failure}"
                    ),
                ));
            }
        }
        attempt += 1;
        record["fast_check_infra_reruns"] =
            json!(record["fast_check_infra_reruns"].as_u64().unwrap_or(0) + 1);
        driver.infra_wait(attempt);
    }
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
pub(crate) fn run(driver: &mut impl Driver, mut record: Value, brief: &str) -> Value {
    if let Some(result) = push::retry(driver, &mut record) {
        return finish(driver, record, result);
    }
    record["manifest"] = json!({
        "name":record["run_id"], "host":record["host"], "worktree":record["cwd"],
        "brief":brief, "effort":record["effort"].as_str().unwrap_or("medium"), "try_count":0
    });
    record["review_rounds"] = json!(0);
    let result = lifecycle(driver, &mut record, brief)
        .or_else(|failure| quota_stop(driver, &mut record, failure));
    finish(driver, record, result)
}

pub(crate) fn run_resume(
    driver: &mut impl Driver,
    mut record: Value,
    session: &str,
    prompt: &str,
) -> Value {
    let result = push::retry(driver, &mut record).unwrap_or_else(|| {
        writer_attempt(driver, &mut record, prompt, Some(session))
            .or_else(|failure| quota_stop(driver, &mut record, failure))
    });
    finish(driver, record, result)
}

fn finish(
    driver: &mut impl Driver,
    mut record: Value,
    result: Result<i32, (i32, String)>,
) -> Value {
    let (mut exit, mut reason) = match result {
        Ok(code) => (code, None),
        Err((code, why)) => (code, Some(why)),
    };
    // Even a failed writer may have committed; retain the last observable head.
    if let Ok(head) = driver.head() {
        if exit == 0 && record["final_head"] != head {
            exit = 7;
            reason = Some("HEAD changed after review".into());
        }
        record["final_head"] = json!(head);
    }
    record["exit_code"] = json!(exit);
    record["status"] = json!(if reason.as_deref() == Some(STOPPED) {
        "stopped"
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
    if matches!(exit, 4 | 9)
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
    driver.end_cargo_target(record["status"] == "completed");
    record
}
pub(crate) fn check_disk_floor(free_gb: u64) -> Result<(), String> {
    if free_gb < DISK_FLOOR_GB {
        return Err(format!("disk_low: need {DISK_FLOOR_GB} GB free to start"));
    }
    Ok(())
}
fn admit_disk(driver: &mut impl Driver) -> Result<(), (i32, String)> {
    check_disk_floor(driver.disk_gb().map_err(|e| (8, e))?).map_err(|e| (8, e))
}
fn lifecycle(
    driver: &mut impl Driver,
    record: &mut Value,
    brief: &str,
) -> Result<i32, (i32, String)> {
    admit_disk(driver)?;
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
    admit_disk(driver)?;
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
            Some(text) => format!(
                "{prompt}\nOpen findings of the last review on this worktree; evaluate them:\n{}\n",
                prompt_text::quote("REVIEW", &text)
            ),
            None => match latest_push_failure(record) {
                Some(failure) => {
                    format!("{prompt}\nUnresolved push failure on this worktree:\n{failure}\n")
                }
                None => prompt.clone(),
            },
        };
        match writer_attempt(driver, record, &launch, saved_session.take().as_deref()) {
            Err((_, error)) if error == STOPPED => return Err((10, error)),
            Err((quota::EXIT, error)) => return Err((quota::EXIT, error)),
            Err((6, error)) => {
                record["last_writer_failure"] = json!(error);
                driver.save(record).map_err(|e| (9, e))?;
                if attempt == 3 {
                    return Err((
                        9,
                        "writer failed three times; relaunch budget exhausted".into(),
                    ));
                }
                admit_disk(driver).map_err(|(_, e)| (9, e))?;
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
pub(crate) const SAVED_REOPEN_FIELDS: &[&str] =
    &["ended", "exit_code", "reason", "result", "status_line"];
/// Fields of an ended run that `pg-spawnd resume` drops before it restarts.
pub(crate) const RESUME_REOPEN_FIELDS: &[&str] = &[
    "ended",
    "exit_code",
    "reason",
    "result",
    "round_stop",
    "round_counts",
    "status_line",
    "review_test_status",
    "push_retry_count",
    "pushed",
    "ledger_error",
];
/// Reopen an ended run: drop `fields` and the stop fields of a quota stop, so a resumed run
/// reports its own outcome, never the stop it resumed from.
pub(crate) fn clear_ended(record: &mut Value, fields: &[&str]) {
    if let Some(map) = record.as_object_mut() {
        for key in fields {
            map.remove(*key);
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
    let base = record["base_sha"].as_str().unwrap_or("").to_owned();
    if !driver.has_commits_beyond(&base, &head).unwrap_or(false) {
        return Err(failure);
    }
    match driver.push(&head) {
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

fn resume(
    driver: &mut impl Driver,
    record: &mut Value,
    session: &str,
    prompt: &str,
) -> Result<(), (i32, String)> {
    let messages = driver.pending_steer(record).map_err(|e| (7, e))?;
    let prompt = if messages.is_empty() {
        prompt.to_owned()
    } else {
        let steer = messages
            .iter()
            .map(|entry| entry.message.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        format!(
            "Parent steering messages for this run:\n\n{}\n\n{prompt}",
            prompt_text::quote("STEERING", &steer)
        )
    };
    record["resumes"] = json!(record["resumes"].as_u64().unwrap_or(0) + 1);
    timing::execute_turn(driver, record, Some(session), &prompt)?;
    if !messages.is_empty() {
        crate::native_steer::delivered(record, &messages);
        driver.save(record).map_err(|e| (6, e))?;
    }
    Ok(())
}
/// One review round on `head`: refused without the fast-checks stamp; a run without a
/// verdict on exactly `head` is retried, then the run ends BLOCKED (exit 4).
fn review_round(
    driver: &mut impl Driver,
    head: &str,
    previous: Option<&Value>,
) -> Result<Value, (i32, String)> {
    if !driver.stamped(head) {
        return Err((
            7,
            format!("review_refused: no fast-checks stamp for {head}"),
        ));
    }
    let mut last = String::from("no review run");
    for _ in 0..REVIEW_TRIES {
        match driver.review(head, previous) {
            Ok(review) if review["head"] == head && review["status"] == REVIEW_DEFERRED => {
                return Ok(review)
            }
            Ok(review)
                if review["head"] == head
                    && ["ACCEPT", "REQUEST_CHANGES"]
                        .contains(&review["verdict"].as_str().unwrap_or("")) =>
            {
                return Ok(review)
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
                return Ok(review);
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
                last = review["reason"]
                    .as_str()
                    .unwrap_or("weak_verdict")
                    .to_owned()
            }
            Err(error) => last = error,
        }
    }
    Err((
        4,
        format!("weak_verdict: no review run returned a verdict on {head}: {last}"),
    ))
}
fn final_gates(
    driver: &mut impl Driver,
    record: &mut Value,
    head: &str,
) -> Result<(), (i32, String)> {
    let started = stage::now();
    let gates = driver.gates();
    // The stage is booked on failure too; the turn's own `writing` interval encloses
    // it only when a gate runs inside a writer turn.
    stage::record(record, "final_gates", head, started);
    gates.map_err(|e| (7, e))?;
    if driver.head().map_err(|e| (7, e))? != head {
        return Err((7, "HEAD changed during final gates".into()));
    }
    Ok(())
}
fn writer_attempt(
    driver: &mut impl Driver,
    record: &mut Value,
    prompt: &str,
    saved_session: Option<&str>,
) -> Result<i32, (i32, String)> {
    let mut base = match record["base_sha"].as_str() {
        Some(base) => base.to_owned(),
        // Older resume receipts can lack the admitted SHA.
        None => driver.head().map_err(|e| (6, e))?,
    };
    // A head whose gate could not run still needs to be checked on resume.
    let mut checked_head = match record["fast_checks"]["status"].as_str() {
        Some("busy" | "unavailable") => None,
        _ => record["fast_checks"]["head"]
            .as_str()
            .or_else(|| record["review"]["head"].as_str())
            .map(str::to_owned),
    };
    let session = if let Some(session) = saved_session {
        resume(driver, record, session, prompt)?;
        record.as_object_mut().unwrap().remove("landing_resume");
        session.to_owned()
    } else {
        let session = timing::execute_turn(driver, record, None, prompt)?;
        record["session_id"] = json!(session);
        record["resumes"] = json!(0);
        session
    };
    let mut fixes = 0;
    let mut idle = 0;
    let mut base_retries = 0;
    loop {
        let mut head = driver.head().map_err(|e| (6, e))?;
        // A first check can use commits already on the worktree at the start of the turn.
        // Fix turns need a different head, unless review admission requested a base retry.
        let needs_check = base_retries > 0 || checked_head.as_deref() != Some(head.as_str());
        let mut has_commits = needs_check
            && driver
                .has_commits_beyond(&base, &head)
                .map_err(|e| (7, e))?;
        if has_commits {
            let preparation = driver
                .prepare_review(&head)
                .map_err(|e| (if e == STOPPED { 10 } else { 7 }, e))?;
            if let Some(basis) = preparation {
                let range_changed = base != basis.base || head != basis.head;
                let already_on_main = basis.already_on_main;
                base.clone_from(&basis.base);
                record["base_sha"] = json!(base);
                record["review_base"] = json!(basis);
                head = basis.head;
                if already_on_main {
                    has_commits = false;
                } else if range_changed {
                    has_commits = driver
                        .has_commits_beyond(&base, &head)
                        .map_err(|e| (7, e))?;
                }
            }
        }
        record["final_head"] = json!(head);
        if !has_commits {
            idle += 1;
            if idle > NO_COMMIT_RESUMES || session.is_empty() {
                return Err((
                    7,
                    format!(
                        "no_commit: the writer ended its turn without a new commit after {head}"
                    ),
                ));
            }
            base_retries = 0;
            driver.save(record).map_err(|e| (6, e))?;
            resume(driver, record, &session, &format!("No commit yet (HEAD is still {head}): continue with the items of your brief and the failures or findings above, commit your work and end your turn; keep this session."))?;
            continue;
        }
        idle = 0;
        checked_head = Some(head.clone());
        record["fast_checks"] = json!({"head":head,"status":"running"});
        driver.save(record).map_err(|e| (6, e))?;
        let started = stage::now();
        let checked = fast_checks_through_infra(driver, record, &head);
        stage::record(record, "fast_checks", &head, started);
        let checked = checked?;
        if let Err(failure) = checked {
            record["fast_checks"] = json!({"head":head, "status":"failed", "output":failure});
            fixes += 1;
            if fixes > FAST_CHECK_FIXES || session.is_empty() {
                return Err((7, format!("fast checks failed on {head}: {failure}")));
            }
            base_retries = 0;
            resume(driver, record, &session, &format!("The fast checks failed on your head {head}:\n{failure}\nFix the cause, commit and end your turn; keep this session."))?;
            continue;
        }
        fixes = 0;
        record["fast_checks"] = json!({"head":head, "status":"passed"});
        if record["review_base"]["head"] == head
            && record["review_base"]["upstream_floor"].is_string()
        {
            record["fast_checks"]["review_base"] = record["review_base"].clone();
        }
        driver.save(record).map_err(|e| (6, e))?;
        let previous =
            (record["review"]["verdict"] == "REQUEST_CHANGES").then(|| record["review"].clone());
        let started = stage::now();
        let review = review_round(driver, &head, previous.as_ref());
        stage::record(record, "review", &head, started);
        let review = review?;
        if review["status"] == "base_stale" {
            base_retries += 1;
            record["review_base_retry"] = review;
            if base_retries >= REVIEW_TRIES {
                return Err((
                    7,
                    record["review_base_retry"]["reason"]
                        .as_str()
                        .unwrap_or("base_stale")
                        .to_owned(),
                ));
            }
            continue;
        }
        base_retries = 0;
        if review["status"] == REVIEW_DEFERRED {
            final_gates(driver, record, &head)?;
            record["review_status"] = json!(REVIEW_DEFERRED);
            record["review_causes"] = review["causes"].clone();
            record["status_line"] = json!("DEFERRED");
            return Ok(0);
        }
        record_review(record, review);
        if record["review"]["verdict"] == "ACCEPT" {
            if !driver.pending_steer(record).map_err(|e| (7, e))?.is_empty() {
                if round_cap(record) || session.is_empty() {
                    return Err((7, "steer pending after the final review round".into()));
                }
                resume(driver, record, &session, "Apply the parent steer to this package, commit any required changes and end your turn.")?;
                if driver.head().map_err(|e| (7, e))? != head {
                    continue;
                }
            }
            final_gates(driver, record, &head)?;
            if record_head_acceptance(record, &head) {
                driver.save(record).map_err(|error| (7, error))?;
            }
            match push::accepted(driver, record, &head) {
                Ok(()) => return Ok(0),
                Err(failure) => {
                    let failures = push_failure(record, &head, &failure);
                    if push::cargo_refusal(&failure) {
                        record["push_pending"] = json!(head);
                        return Err((7, format!("push deferred on {head}: {failure}")));
                    }
                    if failures > PUSH_FIXES || round_cap(record) || session.is_empty() {
                        return Err((7, format!("push failed on {head}: {failure}")));
                    }
                    resume(driver, record, &session, &format!(
                        "The push of your accepted head {head} was refused:\n{failure}\nFix the cause, commit and end your turn; keep this session."
                    ))?;
                    if driver.head().map_err(|e| (7, e))? == head {
                        return Err((
                            7,
                            format!("no_commit: push fix left HEAD at {head}: {failure}"),
                        ));
                    }
                    continue;
                }
            }
        }
        let text = record["review"]["text"].as_str().unwrap_or("").to_owned();
        if record["round_counts"].as_array().is_none() {
            record["round_counts"] = json!([]);
        }
        record["round_counts"]
            .as_array_mut()
            .unwrap()
            .push(json!(high_med(&text)));
        let counts: Vec<u64> = record["round_counts"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_u64)
            .collect();
        if let Some(reason) =
            round_stop(&counts).or_else(|| round_cap(record).then_some("round_cap"))
        {
            record["round_stop"] = json!(reason);
            return Ok(3);
        }
        if session.is_empty() {
            record["round_stop"] = json!("no_session");
            return Ok(3);
        }
        resume(driver, record, &session, &format!("The review of your head {head} requests changes. Fix every confirmed HIGH and MED finding with a test that fails without the fix, or refute it with evidence in your final message; commit and end your turn; keep this session.\n{}", prompt_text::quote("REVIEW", &text)))?;
    }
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
