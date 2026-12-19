//! Review the completed writer batch before running its affected checks.
use super::{
    checks::run_checked_head, pre_review::final_gates, prompt_text, push, push_failure,
    record_head_acceptance, record_review, report, resume, resume_review_fix, review_record,
    review_round, round_cap, rounds, stage, timing, verify_round_head, Driver, ReviewRound,
    FAST_CHECK_FIXES, NO_COMMIT_RESUMES, PUSH_FIXES, REVIEW_DEFERRED, REVIEW_TRIES,
    REVIEW_UNSEATED_EXIT, STOPPED,
};
use serde_json::{json, Value};

#[cfg(test)]
#[test]
fn previous_fast_check_failures_come_from_the_final_named_report() {
    let failure = "FAILED test_fixture.py::unrelated\nfast-checks red tests:\n\
                   pytest test_fixture.py::red\npytest-timeout test_fixture.py::timeout\n\
                   rust pg-worker-core/lib unit::red\npytest test_fixture.py::red\n\
                   stderr:\npytest test_fixture.py::not_in_the_report";
    assert_eq!(
        super::checks::named_fast_check_failures(failure)
            .into_iter()
            .collect::<Vec<_>>(),
        [
            "pytest test_fixture.py::red",
            "rust pg-worker-core/lib unit::red"
        ]
    );
}

/// Use the host's positive review budget, defaulting to thirty minutes.
pub(crate) fn review_budget_seconds() -> u32 {
    std::env::var("PLANGRAPH_NATIVE_REVIEW_SECONDS")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|seconds| (1..=86_400).contains(seconds))
        .unwrap_or(1800)
}

/// Recognize the language-policy diagnostic from a completed head or its writer report.
fn python_freeze(failure: &str) -> bool {
    failure.contains("Python lines are frozen (D-7207).")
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
        let instructions = timing::fix_class_prompt(record, prompt);
        let session = super::turn_steer::execute_steered_turn(
            driver,
            record,
            None,
            instructions.as_deref().unwrap_or(prompt),
        )?;
        if record["writer_fix_round"]["status"] == "running" {
            timing::release_fix_round(driver, record, &session)?;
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
        match report::continue_batch(driver, record, &session, committed) {
            Ok(true) => continue,
            Err((7, refusal)) if !session.is_empty() && python_freeze(&refusal) => {
                let prompt = timing::python_port_prompt(driver, record, &refusal)?;
                resume(driver, record, &session, &prompt)?;
                checked_head = None;
                continue;
            }
            Ok(false) => {}
            Err(error) => return Err(error),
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
            if !session.is_empty() {
                if let Some(reason) = report::repeated_blocker(record, &head) {
                    return Err((4, format!("writer_blocked: {reason}")));
                }
            }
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
        // Host gates read the verified review range from the run record.
        driver.save(record).map_err(|error| (7, error))?;
        if let Err((code, failure)) = final_gates(driver, record, &base, &head) {
            if code == 4 || failure == STOPPED || session.is_empty() {
                return Err((code, failure));
            }
            if python_freeze(&failure) {
                let prompt = timing::python_port_prompt(driver, record, &failure)?;
                resume(driver, record, &session, &prompt)?;
                checked_head = None;
                continue;
            }
            if rounds::observe(driver, record, &head, "fast_check", 1, &failure)
                .map_err(|reason| (7, reason))?
                .is_some()
            {
                return Ok(3);
            }
            if !rounds::tracked(record) && gate_fixes == FAST_CHECK_FIXES {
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
        let deferred_head = super::review_record::deferred_head(record);
        let deferred_route = deferred_head.is_some() || record["review_status"] == REVIEW_DEFERRED;
        let mut checks_only =
            deferred_head == Some(head.as_str()) && record["review_cause"].is_null();
        let seat_accepted = !deferred_route && record["review"]["verdict"] == "ACCEPT";
        let accepted_exactly = seat_accepted && accepted == head;
        let accepted_check_fix = seat_accepted
            && record["check_fix_from"].as_str() == Some(accepted)
            && driver.small_check_fix(accepted, &head);
        if accepted_check_fix {
            record["accepted_check_fix"] = json!({"head": head, "reviewed_head": accepted});
        } else {
            record.as_object_mut().unwrap().remove("accepted_check_fix");
        }
        if !checks_only && !accepted_exactly && !accepted_check_fix {
            verify_round_head(driver, record, &session, &head)?;
            record["review_ready"] = json!({
                "head": head, "status": "passed", "review_base": record["review_base"],
            });
            let deadline = record["review_deadline_unix"]
                .as_f64()
                .filter(|_| base_retries > 0)
                .unwrap_or_else(|| {
                    pg_worker_core::run::finalize::now() + f64::from(review_budget_seconds())
                });
            record["review_deadline_unix"] = json!(deadline);
            driver.save(record).map_err(|e| (6, e))?;
            let previous = (record["review"]["verdict"] == "REQUEST_CHANGES"
                || record["check_fix_from"] == record["review"]["head"]
                    && record["check_fix_from"].is_string())
            .then(|| record["review"].clone());
            let started = stage::now();
            stage::review_started(record);
            driver.save(record).map_err(|e| (6, e))?;
            let review = review_round(driver, record, &head, previous.as_ref(), deadline);
            stage::review_finished(record);
            stage::record(record, "review", &head, started);
            driver.save(record).map_err(|error| (6, error))?;
            let review = match review? {
                ReviewRound::Report(review) => review,
                ReviewRound::Exhausted(causes) => json!({
                    "head":head,"status":REVIEW_DEFERRED,"causes":causes,"deferred_reason":"no_verdict",
                }),
                ReviewRound::Deferred {
                    cause,
                    prior_attempt,
                } => {
                    review_record::record_deferral(record, &head, &cause);
                    record["review_prior_attempt"] = json!(prior_attempt);
                    return Err((
                        REVIEW_UNSEATED_EXIT,
                        format!("review deferred for {head}: {}", cause.reason),
                    ));
                }
            };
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
                super::review_record::record_deferred_route(record, &review);
                checks_only = true;
            } else {
                record_review(record, review);
            }
        }
        if !checks_only && record["review"]["verdict"] == "REQUEST_CHANGES" {
            let text = record["review"]["text"].as_str().unwrap_or("").to_owned();
            let stop = rounds::review_stop(driver, record, &head, &text)?;
            if let Some(reason) = stop {
                record["round_stop"] = json!(reason);
                return Ok(3);
            }
            if session.is_empty() {
                record["round_stop"] = json!("no_session");
                return Ok(3);
            }
            let findings = prompt_text::quote("REVIEW", &prompt_text::review_findings(&text));
            resume_review_fix(driver, record, &session, &head, &format!("The review of your head {head} requests changes. Fix every confirmed HIGH and MED finding with a test that fails without the fix, or refute it with evidence in your final message; commit and end your turn; keep this session.\n{findings}"))?;
            continue;
        }
        if checks_only || record["review"]["verdict"] == "ACCEPT" {
            let awaiting_review = checks_only && super::review_record::exhausted_verdicts(record);
            if !driver.pending_steer(record).map_err(|e| (7, e))?.is_empty() {
                if round_cap(record) || session.is_empty() {
                    return Err((7, "steer pending after the final review round".into()));
                }
                resume(driver, record, &session, "Apply the parent steer to this package, commit any required changes and end your turn.")?;
                if driver.head().map_err(|e| (7, e))? != head {
                    record.as_object_mut().unwrap().remove("check_fix_from");
                    continue;
                }
                final_gates(driver, record, &base, &head)?;
            }
            if let Err(failure) = run_checked_head(driver, record, &head)? {
                fixes += 1;
                if awaiting_review || session.is_empty() {
                    return Err((7, format!("fast checks failed on {head}: {failure}")));
                }
                let failed = driver.failed_check_count(&head);
                if rounds::observe(driver, record, &head, "fast_check", failed, &failure)
                    .map_err(|reason| (7, reason))?
                    .is_some()
                {
                    return Ok(3);
                }
                if !rounds::tracked(record) && fixes > FAST_CHECK_FIXES {
                    return Err((7, format!("fast checks failed on {head}: {failure}")));
                }
                if !checks_only {
                    record["check_fix_from"] = record["review"]["head"].clone();
                }
                resume(driver, record, &session, &format!("The fast checks failed on your head {head}:\n{failure}\nFix the cause, commit and end your turn; keep this session."))?;
                continue;
            }
            fixes = 0;
            record.as_object_mut().unwrap().remove("check_fix_from");
            driver.gates().map_err(|error| (7, error))?;
            verify_round_head(driver, record, &session, &head)?;
            if driver.stamped(&head) {
                if checks_only {
                    super::record_writer_checks_only(record, &head);
                } else {
                    record_head_acceptance(record, &head);
                }
            }
            driver.save(record).map_err(|error| (7, error))?;
            match push::accepted(driver, record, &head) {
                Ok(()) if checks_only && !awaiting_review => {
                    return Err(super::review_record::unseated_exit(record))
                }
                Ok(()) => return Ok(0),
                Err(failure) => {
                    let failures = push_failure(record, &head, &failure);
                    if push::cargo_refusal(&failure) || failure.starts_with("publication pending:")
                    {
                        record["push_pending"] = json!(head);
                        return Err((7, format!("push deferred on {head}: {failure}")));
                    }
                    let fields = record.as_object_mut().unwrap();
                    fields.remove("push_pending");
                    fields.remove("push_publication_request");
                    if awaiting_review
                        || failures > PUSH_FIXES
                        || round_cap(record)
                        || session.is_empty()
                    {
                        return Err((7, format!("push failed on {head}: {failure}")));
                    }
                    if rounds::observe(driver, record, &head, "push_gate", 1, &failure)
                        .map_err(|reason| (7, reason))?
                        .is_some()
                    {
                        return Ok(3);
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

/// Reuse the phase budget for retries on the same head, including after replay.
pub(crate) fn phase_review_deadline(record: &mut Value, head: &str) -> f64 {
    if record["review_deadline_head"] == head {
        if let Some(deadline) = record["review_deadline_unix"].as_f64() {
            return deadline;
        }
    }
    let deadline = pg_worker_core::run::finalize::now() + f64::from(review_budget_seconds());
    record["review_deadline_head"] = json!(head);
    record["review_deadline_unix"] = json!(deadline);
    deadline
}

/// Capacity and base retries for one head keep the saved phase deadline.
#[test]
fn alpha_regression_review_phase_reuses_saved_deadline() {
    let mut record = json!({"review_deadline_head":"a","review_deadline_unix":42.0});
    assert_eq!(phase_review_deadline(&mut record, "a"), 42.0);
    assert!(phase_review_deadline(&mut record, "b") > 42.0);
    assert_eq!(record["review_deadline_head"], "b");
}
