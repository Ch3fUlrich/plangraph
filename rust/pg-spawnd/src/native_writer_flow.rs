//! Review the completed writer batch before running its affected checks.
use super::{
    fast_checks_through_infra, final_gates, high_med, prompt_text, push, push_failure,
    record_head_acceptance, record_review, resume, resume_review_fix, review_round, round_cap,
    round_stop, stage, timing, verify_round_head, Driver, FAST_CHECK_FIXES, NO_COMMIT_RESUMES,
    PUSH_FIXES, REVIEW_DEFERRED, REVIEW_TRIES, STOPPED,
};
use serde_json::{json, Value};
use std::{io::Read, path::Path};
#[path = "native_writer_report.rs"]
mod report;

/// Collect outstanding items or report why the writer cannot finish them.
fn unreported_items(record: &Value) -> Result<Vec<String>, (i32, String)> {
    let brief = record["manifest"]["brief"].as_str().unwrap_or_default();
    if crate::role_header::skill_name(brief) != "batch-writer" {
        return Ok(Vec::new());
    }
    let mut declared = pg_spawnd::lane_guard::record_keys(record);
    let mut status = String::new();
    if let Some(path) = record["writer_status_path"].as_str() {
        use pg_spawnd::record_file::{open_record, MAX_RECORD_BYTES};
        match open_record(Path::new(path)) {
            Ok(file) => {
                file.take(MAX_RECORD_BYTES + 1)
                    .read_to_string(&mut status)
                    .map_err(|error| (7, format!("writer status: {error}")))?;
                if status.len() as u64 > MAX_RECORD_BYTES {
                    return Err((7, "writer status exceeds the file size limit".into()));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err((7, format!("writer status: {error}"))),
        }
    }
    report::lint(&status).map_err(|reason| (7, reason))?;
    for row in status.lines() {
        let Some((key, detail)) = ["DONE ", "SKIPPED ", "ALREADY DONE "]
            .into_iter()
            .find_map(|prefix| row.strip_prefix(prefix))
            .and_then(|row| row.split_once(' '))
        else {
            continue;
        };
        if !detail.trim().is_empty() {
            declared.remove(key);
        }
    }
    let outstanding: Vec<_> = declared.into_iter().collect();
    if !outstanding.is_empty() {
        let blocked = status
            .lines()
            .filter_map(|row| row.strip_prefix("BLOCKED ").map(str::trim))
            .find(|reason| !reason.is_empty());
        if let Some(reason) = blocked {
            return Err((
                7,
                format!(
                    "batch blocked with {} outstanding: {reason}",
                    outstanding.join(", ")
                ),
            ));
        }
    }
    Ok(outstanding)
}

/// Continue a batch after a commit or the first time an admitted key needs a status line.
fn continue_batch(
    driver: &mut impl Driver,
    record: &mut Value,
    session: &str,
    committed: bool,
) -> Result<bool, (i32, String)> {
    let open = unreported_items(record)?;
    if open.is_empty() {
        return Ok(false);
    }
    let next = open.join(", ");
    let admitted = crate::native_writer_scope::admitted_keys(record);
    let previous = record["unreported_items"].as_array();
    let new_admission = open.iter().any(|key| {
        admitted.contains(key)
            && !previous.is_some_and(|keys| keys.iter().any(|entry| entry == key.as_str()))
    });
    record["unreported_items"] = json!(open);
    let used = record["batch_continuations"].as_u64().unwrap_or(0);
    if !(committed || new_admission) || used >= 6 || session.is_empty() {
        return Err((
            7,
            format!("batch incomplete: missing writer status for {next}"),
        ));
    }
    record["batch_continuations"] = json!(used + 1);
    resume(driver, record, session, &format!(
        "Continue with {next}. Write and check those items, record DONE or SKIPPED for each item and end your turn."
    ))?;
    Ok(true)
}

/// Run the exact-head affected checks after review and retain the full failure output for repairs.
fn run_checked_head(
    driver: &mut impl Driver,
    record: &mut Value,
    head: &str,
) -> Result<Result<(), String>, (i32, String)> {
    // Restore the previous red list from older run records before replacing their output.
    if record["previous_fast_check_failures"].is_null() {
        record["previous_fast_check_failures"] = json!(named_fast_check_failures(
            record["fast_checks"]["output"].as_str().unwrap_or_default()
        ));
    }
    record["fast_checks"] = json!({"head":head, "status":"running"});
    driver.save(record).map_err(|e| (6, e))?;
    let started = stage::now();
    let checked = fast_checks_through_infra(driver, record, head);
    let stamp_failure = (matches!(&checked, Ok(Ok(()))) && !driver.stamped(head))
        .then(|| format!("fast checks exited successfully without a green stamp for {head}"));
    stage::record(record, "fast_checks", head, started);
    let checked = checked?;
    let failure = checked.as_ref().err().or(stamp_failure.as_ref());
    record["previous_fast_check_failures"] = json!(named_fast_check_failures(
        failure.map_or("", String::as_str)
    ));
    record["fast_checks"] = match failure {
        None => json!({"head":head, "status":"passed"}),
        Some(failure) => json!({"head":head, "status":"failed", "output":failure}),
    };
    if failure.is_none()
        && record["review_base"]["head"] == head
        && record["review_base"]["upstream_floor"].is_string()
    {
        record["fast_checks"]["review_base"] = record["review_base"].clone();
    }
    driver.save(record).map_err(|e| (6, e))?;
    if let Some(failure) = stamp_failure {
        return Err((7, failure));
    }
    Ok(checked)
}

/// Recover the gate's distinct named failures from its final report, for the next check host.
fn named_fast_check_failures(output: &str) -> std::collections::BTreeSet<&str> {
    output
        .rsplit_once("fast-checks red tests:\n")
        .map(|(_, rows)| {
            rows.lines()
                .take_while(|row| {
                    row.starts_with("pytest ")
                        || row.starts_with("rust ")
                        || row.starts_with("pytest-timeout ")
                })
                .filter(|row| !row.starts_with("pytest-timeout ") && row.len() <= 512)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
#[test]
fn previous_fast_check_failures_come_from_the_final_named_report() {
    let failure = "FAILED test_fixture.py::unrelated\nfast-checks red tests:\n\
                   pytest test_fixture.py::red\npytest-timeout test_fixture.py::timeout\n\
                   rust pg-worker-core/lib unit::red\npytest test_fixture.py::red\n\
                   stderr:\npytest test_fixture.py::not_in_the_report";
    assert_eq!(
        named_fast_check_failures(failure)
            .into_iter()
            .collect::<Vec<_>>(),
        [
            "pytest test_fixture.py::red",
            "rust pg-worker-core/lib unit::red"
        ]
    );
}

/// Keep the writer and review sessions attached to a batch until its head is accepted and checked.
pub(super) fn writer_attempt(
    driver: &mut impl Driver,
    record: &mut Value,
    prompt: &str,
    saved_session: Option<&str>,
    recheck: bool,
) -> Result<i32, (i32, String)> {
    let mut base = match record["base_sha"].as_str() {
        Some(base) => base.to_owned(),
        // Older resume receipts can lack the admitted SHA.
        None => driver.head().map_err(|e| (6, e))?,
    };
    // A head whose gate could not run still needs to be checked on resume.
    let mut checked_head = match record["fast_checks"]["status"].as_str() {
        Some("busy" | "running" | "unavailable") => None,
        _ => record["fast_checks"]["head"]
            .as_str()
            .or_else(|| {
                if record["review"]["verdict"] == "REQUEST_CHANGES" {
                    record["review"]["head"].as_str()
                } else {
                    None
                }
            })
            .map(str::to_owned),
    };
    let mut last_turn_head = driver.head().map_err(|e| (6, e))?;
    let recheck_head = recheck.then(|| last_turn_head.clone());
    let session = if recheck {
        String::new()
    } else if let Some(session) = saved_session {
        let reviewed = record["review"]["head"].as_str().map(str::to_owned);
        if let Some(head) = reviewed.filter(|_| record["review"]["verdict"] == "REQUEST_CHANGES") {
            resume_review_fix(driver, record, session, &head, prompt)?;
        } else {
            resume(driver, record, session, prompt)?;
        }
        record.as_object_mut().unwrap().remove("landing_resume");
        session.to_owned()
    } else {
        let session = timing::execute_turn(driver, record, None, prompt)?;
        if record["writer_fix_round"]["status"] == "running" {
            // A replacement session must finish a clean turn before releasing the interrupted fix.
            let head = driver.head().map_err(|e| (7, e))?;
            verify_round_head(driver, record, &session, &head)?;
            record["writer_fix_round"]["session_id"] = json!(session);
            timing::complete_fix_round(record, &head);
            driver.save(record).map_err(|e| (6, e))?;
        }
        session
    };
    let mut fixes = 0;
    let mut gate_fixes = 0;
    let mut idle = 0;
    let mut base_retries = 0;
    loop {
        let repair = record["writer_slices"]["error"]
            .as_str()
            .filter(|why| why.starts_with("malformed writer slices:"));
        if let Some(repair) = repair
            .filter(|_| record["writer_slice_repair_attempted"] != true && !session.is_empty())
        {
            let prompt = format!(
                "Correct the deferred-slice artifact and end your turn. Keep the committed head when repairing the file.\n{}",
                prompt_text::quote("SLICES", repair));
            record["writer_slice_repair_attempted"] = json!(true);
            resume(driver, record, &session, &prompt)?;
            continue;
        }
        let mut head = driver.head().map_err(|e| (6, e))?;
        record["final_head"] = json!(head);
        let committed = last_turn_head != head;
        last_turn_head.clone_from(&head);
        if continue_batch(driver, record, &session, committed)? {
            continue;
        }
        record.as_object_mut().unwrap().remove("unreported_items");
        // A first check can use commits already on the worktree at the start of the turn.
        // Fix turns need a different head, unless review admission requested a base retry.
        let needs_check = base_retries > 0 || checked_head.as_deref() != Some(head.as_str());
        let mut has_commits = needs_check
            && driver
                .has_commits_beyond(&base, &head)
                .map_err(|e| (7, e))?;
        if has_commits {
            driver.save(record).map_err(|e| (6, e))?;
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
        if recheck_head
            .as_ref()
            .is_some_and(|expected| *expected != head)
        {
            return Err((7, "native recheck HEAD changed".into()));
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
        if let Err((code, failure)) = final_gates(driver, record, &head) {
            record["pre_review_gate_failure"] = json!({"head":head, "output":failure});
            record["head_gate"] = pg_spawnd::head_gate::diagnostic(&base, &head, false, &failure);
            if failure == STOPPED || session.is_empty() || gate_fixes == FAST_CHECK_FIXES {
                return Err((code, failure));
            }
            gate_fixes += 1;
            let admitted = crate::native_writer_scope::admitted_keys(record);
            resume(driver, record, &session, &format!(
                "The pre-review gates failed on {head}:\n{failure}\nResolve the refusal and end your turn."
            ))?;
            if crate::native_writer_scope::admitted_keys(record) != admitted {
                // A verified scope change can resolve a trailer refusal on the same commit.
                checked_head = None;
            } else if failure.contains("Plan-Item outside writer brief")
                && driver.head().map_err(|e| (7, e))? == head
            {
                return Err((7, failure));
            }
            continue;
        }
        gate_fixes = 0;
        let accepted = record["review"]["head"].as_str().unwrap_or_default();
        let accepted_exactly = record["review"]["verdict"] == "ACCEPT" && accepted == head;
        let accepted_check_fix = record["review"]["verdict"] == "ACCEPT"
            && record["check_fix_from"].as_str() == Some(accepted)
            && driver.small_check_fix(accepted, &head);
        if accepted_check_fix {
            record["accepted_check_fix"] = json!({"head": head, "reviewed_head": accepted});
        } else {
            record.as_object_mut().unwrap().remove("accepted_check_fix");
        }
        if !accepted_exactly && !accepted_check_fix {
            verify_round_head(driver, record, &session, &head)?;
            record["review_ready"] = json!({
                "head": head, "status": "passed", "review_base": record["review_base"],
            });
            driver.save(record).map_err(|e| (6, e))?;
            let previous = (record["review"]["verdict"] == "REQUEST_CHANGES"
                || record["check_fix_from"] == record["review"]["head"]
                    && record["check_fix_from"].is_string())
            .then(|| record["review"].clone());
            let started = stage::now();
            record["review_wait_started"] = json!(started as f64 / 1000.0);
            driver.save(record).map_err(|error| (6, error))?;
            let review = review_round(driver, &head, previous.as_ref());
            record["review_wait_started"] = Value::Null;
            stage::record(record, "review", &head, started);
            driver.save(record).map_err(|error| (6, error))?;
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
                if let Err(failure) = run_checked_head(driver, record, &head)? {
                    fixes += 1;
                    if fixes > FAST_CHECK_FIXES || session.is_empty() {
                        return Err((7, format!("fast checks failed on {head}: {failure}")));
                    }
                    resume(driver, record, &session, &format!(
                        "The fast checks failed on {head}:\n{failure}\nFix the cause, commit and end your turn."
                    ))?;
                    continue;
                }
                verify_round_head(driver, record, &session, &head)?;
                record["writer_checks_only"] = json!({
                    "head": head,
                    "accepted_at": chrono::Utc::now().timestamp(),
                });
                record["review_status"] = json!(REVIEW_DEFERRED);
                record["review_causes"] = review["causes"].clone();
                record["status_line"] = json!("DEFERRED");
                return Ok(0);
            }
            record_review(record, review);
        }
        if record["review"]["verdict"] == "REQUEST_CHANGES" {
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
            resume_review_fix(driver, record, &session, &head, &format!("The review of your head {head} requests changes. Fix every confirmed HIGH and MED finding with a test that fails without the fix, or refute it with evidence in your final message; commit and end your turn; keep this session.\n{}", prompt_text::quote("REVIEW", &text)))?;
            continue;
        }
        if record["review"]["verdict"] == "ACCEPT" {
            if !driver.pending_steer(record).map_err(|e| (7, e))?.is_empty() {
                if round_cap(record) || session.is_empty() {
                    return Err((7, "steer pending after the final review round".into()));
                }
                resume(driver, record, &session, "Apply the parent steer to this package, commit any required changes and end your turn.")?;
                if driver.head().map_err(|e| (7, e))? != head {
                    record.as_object_mut().unwrap().remove("check_fix_from");
                    continue;
                }
                final_gates(driver, record, &head)?;
            }
            if let Err(failure) = run_checked_head(driver, record, &head)? {
                fixes += 1;
                if fixes > FAST_CHECK_FIXES || session.is_empty() {
                    return Err((7, format!("fast checks failed on {head}: {failure}")));
                }
                record["check_fix_from"] = record["review"]["head"].clone();
                resume(driver, record, &session, &format!("The fast checks failed on your head {head}:\n{failure}\nFix the cause, commit and end your turn; keep this session."))?;
                continue;
            }
            fixes = 0;
            record.as_object_mut().unwrap().remove("check_fix_from");
            driver.gates().map_err(|error| (7, error))?;
            verify_round_head(driver, record, &session, &head)?;
            record_head_acceptance(record, &head);
            driver.save(record).map_err(|error| (7, error))?;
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
    }
}
