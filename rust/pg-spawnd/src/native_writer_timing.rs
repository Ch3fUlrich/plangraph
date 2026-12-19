use super::{prompt_text, Driver};
use serde_json::{json, Value};
use std::{io::Read, path::Path};

/// The slice identities created by the worker, including a saved registration receipt.
pub(crate) fn writer_slice_keys(record: &Value) -> Vec<Value> {
    record["writer_slice_keys"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| {
            registered_keys(&record["writer_slices"]["report"])
                .cloned()
                .collect()
        })
}

/// Read keys the run submitted and the keeper confirmed, including after a lost reply.
fn registered_keys(report: &Value) -> impl Iterator<Item = &Value> {
    ["created", "reconciled"]
        .into_iter()
        .flat_map(move |field| report[field].as_array().into_iter().flatten())
}

/// Resume the same writer when the commit hook refused a Python addition.
pub(crate) fn execute_turn(
    driver: &mut impl Driver,
    record: &mut Value,
    session: Option<&str>,
    prompt: &str,
) -> Result<String, (i32, String)> {
    let mut session = session.map(str::to_owned);
    let mut prompt = prompt.to_owned();
    loop {
        let (actual, refusal) = execute_one_turn(driver, record, session.as_deref(), &prompt)?;
        let Some(refusal) = refusal else {
            return Ok(actual);
        };
        prompt = python_port_prompt(driver, record, &refusal)?;
        record["resumes"] = json!(record["resumes"].as_u64().unwrap_or(0) + 1);
        session = Some(actual);
    }
}

/// Record the diagnostic and give the writer at most two turns to complete the Rust port.
pub(super) fn python_port_prompt(
    driver: &mut impl Driver,
    record: &mut Value,
    refusal: &str,
) -> Result<String, (i32, String)> {
    let count = record["python_port_resumes"].as_u64().unwrap_or(0);
    record["python_port_refusal"] = json!({
        "head": record["final_head"], "output": refusal, "at": chrono::Utc::now().to_rfc3339(),
    });
    if count >= 2 {
        driver.save(record).map_err(|error| (6, error))?;
        return Err((7, refusal.to_owned()));
    }
    record["python_port_resumes"] = json!(count + 1);
    driver.save(record).map_err(|error| (6, error))?;
    Ok(format!(
        "Port the affected Python capability and its tests to Rust in this turn. Switch the callers, delete the old implementation and tests, and declare the single replacement caller line with Python-Edit: port <capability> when needed. Correct your own unpushed batch commits if needed, commit the port and finish this turn.\n{}",
        prompt_text::quote("LANGUAGE REFUSAL", refusal)
    ))
}

/// Persist one turn even on error. Save its session and head before registering slices.
fn execute_one_turn(
    driver: &mut impl Driver,
    record: &mut Value,
    session: Option<&str>,
    prompt: &str,
) -> Result<(String, Option<String>), (i32, String)> {
    if let Some(failure) = record["gitconfig_gate_failure"].as_str() {
        return Err((7, failure.into()));
    }
    driver
        .prepare_turn(record)
        .map_err(super::wait::driver_error)?;
    let previous_blocker = super::report::blocker_snapshot(record);
    let values = record.as_object_mut().unwrap();
    let turns = values.entry("writer_turns").or_insert_with(|| json!([]));
    let turns = turns
        .as_array_mut()
        .ok_or((6, "invalid writer turn history".into()))?;
    let index = turns.len();
    turns.push(json!({"started": chrono::Utc::now().to_rfc3339()}));
    driver.save(record).map_err(|e| (6, e))?;
    let started = super::stage::now();
    let memory = if session.is_none() {
        driver.memory_brief()
    } else {
        driver.memory_reminder()
    };
    let prompt_with_memory = memory.map(|brief| crate::role_header::with_memory(prompt, &brief));
    let result = driver.execute(session, prompt_with_memory.as_deref().unwrap_or(prompt));
    if let Err(failure) = &result {
        if failure.starts_with(crate::gitconfig_guard::turn::FAILURE) {
            record["result"] = json!("GATEFAIL");
            record["reason"] = json!(failure);
            record["gitconfig_gate_failure"] = json!(failure);
        }
    }
    record["writer_turns"][index]["ended"] = json!(chrono::Utc::now().to_rfc3339());
    if result.is_ok() {
        if let Some(report) = driver.submit_memory() {
            record["writer_turns"][index]["og_memory_submit"] = report.clone();
            record["og_memory_submit"] = report;
        }
    }
    if let (None, Ok(session_id)) = (session, &result) {
        record["session_id"] = json!(session_id);
        record["resumes"] = json!(0);
    }
    let language_refusal = if result.is_ok() {
        driver.language_refusal()
    } else {
        Ok(None)
    };
    if let Some(head) = record["gitconfig_gate_failure"]
        .is_null()
        .then(|| driver.head().ok())
        .flatten()
    {
        super::stage::record(record, "writing", &head, started);
        record["final_head"] = json!(head);
        if result.is_ok() {
            super::report::record_blocker(record, index, &head, previous_blocker.as_ref());
        }
        let owned = writer_slice_keys(record);
        if !owned.is_empty() {
            record["writer_slice_keys"] = json!(owned);
        }
        driver.save(record).map_err(|e| (6, e))?;
        if result.is_ok() && matches!(&language_refusal, Ok(None)) {
            require_committed_worktree(driver)?;
            let receipt = match driver.define_writer_slices(record, &head) {
                Ok(Some(report)) => {
                    let mut owned = writer_slice_keys(record);
                    for key in registered_keys(&report) {
                        if !owned.contains(key) {
                            owned.push(key.clone());
                        }
                    }
                    record["writer_slice_keys"] = json!(owned);
                    Some(json!({"head": head, "report": report}))
                }
                Ok(None) => None,
                Err(error) => Some(json!({"head": head, "error": error})),
            };
            if let Some(receipt) = receipt {
                record["writer_turns"][index]["slices"] = receipt.clone();
                record["writer_slices"] = receipt;
            }
        }
    }
    driver.save(record).map_err(|e| (6, e))?;
    result
        .map_err(|e| {
            let code = if e.starts_with(pg_worker_core::host_readiness::SANDBOX_UNAVAILABLE) {
                2
            } else if e.starts_with("kill_incomplete:")
                || e.starts_with("preflight_uv:")
                || e.starts_with("preflight_write:")
            {
                7
            } else if e.starts_with(super::quota::PREFIX) {
                super::quota::EXIT
            } else if e.starts_with(crate::gitconfig_guard::turn::FAILURE) {
                7
            } else {
                6
            };
            (code, e)
        })
        .and_then(|session| Ok((session, language_refusal.map_err(|error| (6, error))?)))
}

/// Require a clean index and tracked worktree at a writer boundary.
pub(super) fn require_committed_worktree(driver: &mut impl Driver) -> Result<(), (i32, String)> {
    match driver.tracked_changes() {
        Ok(false) => Ok(()),
        Ok(true) => Err((7, "uncommitted_edits".into())),
        Err(error) => Err((7, format!("cannot verify tracked edits: {error}"))),
    }
}

/// Require the quiescent writer worktree to match the review or publication receipt.
pub(crate) fn verify_round_head(
    driver: &mut impl Driver,
    record: &Value,
    session: &str,
    expected: &str,
) -> Result<(), (i32, String)> {
    let actual = driver.head().map_err(|e| (7, e))?;
    let dirty = driver.tracked_changes().map_err(|e| (7, e))?;
    if actual == expected && !dirty {
        return Ok(());
    }
    let lane = record["batch_key"]
        .as_str()
        .or(record["item_key"].as_str())
        .or(record["run_id"].as_str())
        .unwrap_or("unknown lane");
    Err((7, format!(
        "writer worktree refused for {lane}, session {session}: expected head {expected}, actual head {actual}, tracked changes {dirty}"
    )))
}

/// Pin a fix receipt before the writer process starts.
pub(crate) fn begin_fix_round(record: &mut Value, session: &str, reviewed: &str) {
    let round = record["reviews"].as_array().map_or(0, Vec::len);
    let text = record["review"]["text"].as_str().unwrap_or_default();
    let brief = record["manifest"]["brief"].as_str().unwrap_or_default();
    let batch = record["batch_steps_file"].is_string()
        || crate::role_header::skill_name(brief) == "batch-writer";
    let class_findings = if batch { super::high_med(text) } else { 0 };
    record["writer_fix_round"] = json!({
        "round":round, "reviewed_head":reviewed, "session_id":session, "status":"running",
        "class_findings":class_findings
    });
}

/// Describe the same status format in both fix drivers, binding each response to one verdict.
pub(crate) fn class_instructions(reviewed: &str) -> String {
    format!("For each HIGH or MED finding, write one line in the writer status file before returning: CLASS {reviewed}/N | class of defect | searched: file and symbol list | none or N more fixed. Use the original review numbers shown in the file groups and include class searches for refutations. Decisions supplied by the orchestrator in the spec or fix brief apply to this run. Record any objection as one NOTE line.")
}

/// Give resumed and replacement turns the class-search instructions for the pending receipt.
pub(super) fn fix_class_prompt(record: &Value, prompt: &str) -> Option<String> {
    let fix = &record["writer_fix_round"];
    let reviewed = fix["reviewed_head"].as_str()?;
    let count = fix["class_findings"].as_u64().unwrap_or_default();
    (fix["status"] == "running" && count > 0)
        .then(|| format!("{}\n\n{prompt}", class_instructions(reviewed)))
}

/// Include the grouped findings and class-search context when the writer has lost its session.
pub(super) fn relaunch_findings(prompt: &str, record: &Value, text: &str, fresh: bool) -> String {
    let context = if fresh {
        let fix = &record["writer_fix_round"];
        let classes = fix["reviewed_head"]
            .as_str()
            .filter(|_| fix["class_findings"].as_u64().unwrap_or_default() > 0)
            .map(class_instructions)
            .unwrap_or_default();
        format!("{classes}\n")
    } else {
        String::new()
    };
    let findings = quoted_findings(text);
    format!("{prompt}\nOpen findings of the last review on this worktree; evaluate them:\n{context}{findings}\n")
}

/// Quote only actionable review lines in writer prompts.
fn quoted_findings(text: &str) -> String {
    super::prompt_text::quote("REVIEW", &super::prompt_text::review_findings(text))
}

/// Build the native batch-step fix prompt with the same evidence format as the session driver.
#[cfg(target_os = "linux")]
pub(crate) fn fix_prompt(reviewed: &str, text: &str) -> String {
    let classes = class_instructions(reviewed);
    let findings = quoted_findings(text);
    format!("Open findings for {reviewed}; fix them in this writer session:\n{classes}\n{findings}")
}

/// Read one bounded status report and require one complete declaration per finding.
fn check_classes(path: &Path, reviewed: &str, findings: u64) -> Result<(), String> {
    use pg_spawnd::record_file::{open_record, MAX_RECORD_BYTES};
    let mut status = String::new();
    open_record(path)
        .and_then(|file| file.take(MAX_RECORD_BYTES + 1).read_to_string(&mut status))
        .map_err(|error| format!("review fix class report for {reviewed}: {error}"))?;
    if status.len() as u64 > MAX_RECORD_BYTES {
        return Err("review fix class report exceeds the file size limit".into());
    }
    let prefix = format!("CLASS {reviewed}/");
    let mut found = std::collections::BTreeSet::new();
    for line in status.lines().filter_map(|row| row.strip_prefix(&prefix)) {
        let fields: Vec<_> = line.split('|').map(str::trim).collect();
        let [number, class, searched, result] = fields.as_slice() else {
            return Err(format!("invalid CLASS row for {reviewed}"));
        };
        let number = number
            .parse::<u64>()
            .ok()
            .filter(|n| (1..=findings).contains(n));
        let outcome = *result == "none"
            || result
                .strip_suffix(" more fixed")
                .and_then(|n| n.parse::<u64>().ok())
                .is_some_and(|n| n > 0);
        if class.is_empty()
            || !outcome
            || !searched
                .strip_prefix("searched: ")
                .is_some_and(|paths| !paths.trim().is_empty())
            || !number.is_some_and(|n| found.insert(n))
        {
            return Err(format!("invalid or duplicate CLASS row for {reviewed}"));
        }
    }
    if let Some(missing) = (1..=findings).find(|n| !found.contains(n)) {
        return Err(format!(
            "missing CLASS {reviewed}/{missing} in writer status"
        ));
    }
    Ok(())
}

/// Release the exact output of a fix turn that returned with a clean worktree.
pub(crate) fn complete_fix_round(record: &mut Value, head: &str) -> Result<(), String> {
    let receipt = &record["writer_fix_round"];
    if let Some(count) = receipt["class_findings"]
        .as_u64()
        .filter(|&count| count > 0)
    {
        let path = record["writer_status_path"]
            .as_str()
            .ok_or("review fix class report has no writer status path")?;
        let reviewed = receipt["reviewed_head"]
            .as_str()
            .ok_or("fix receipt missing reviewed head")?;
        check_classes(Path::new(path), reviewed, count)?;
    }
    record["writer_fix_round"]["status"] = json!("completed");
    record["writer_fix_round"]["head"] = json!(head);
    Ok(())
}

/// Bind a fix to the reviewed head and release its output only after the turn returns cleanly.
pub(super) fn resume_review_fix(
    driver: &mut impl Driver,
    record: &mut Value,
    session: &str,
    reviewed: &str,
    prompt: &str,
) -> Result<(), (i32, String)> {
    verify_round_head(driver, record, session, reviewed)?;
    begin_fix_round(record, session, reviewed);
    let instructions = fix_class_prompt(record, prompt);
    super::resume(
        driver,
        record,
        session,
        instructions.as_deref().unwrap_or(prompt),
    )?;
    release_fix_round(driver, record, session)
}

/// Keep the receipt in flight while the session still has turns to commit the fix.
pub(super) fn release_fix_round(
    driver: &mut impl Driver,
    record: &mut Value,
    session: &str,
) -> Result<(), (i32, String)> {
    record["writer_fix_round"]["session_id"] = json!(session);
    for attempt in 0..=super::NO_COMMIT_RESUMES {
        let head = driver.head().map_err(|e| (7, e))?;
        verify_round_head(driver, record, session, &head)?;
        if settle_fix_progress(driver, record, &head, attempt == super::NO_COMMIT_RESUMES)? {
            return Ok(());
        }
        super::resume(
            driver,
            record,
            session,
            &format!("No commit yet (HEAD is {head}). Apply the open review findings and commit the fix."),
        )?;
    }
    unreachable!("the last fix turn must complete or report no progress")
}

/// Settle a clean fix head, leaving the receipt pending when the writer has turns left.
pub(crate) fn settle_fix_progress(
    driver: &mut impl Driver,
    record: &mut Value,
    head: &str,
    exhausted: bool,
) -> Result<bool, (i32, String)> {
    let reviewed = record["writer_fix_round"]["reviewed_head"]
        .as_str()
        .ok_or((7, "fix receipt missing reviewed head".into()))?;
    if driver
        .has_commits_beyond(reviewed, head)
        .map_err(|e| (7, e))?
    {
        complete_fix_round(record, head).map_err(|e| (7, e))?;
        driver.save(record).map_err(|e| (6, e))?;
        return Ok(true);
    }
    if !exhausted {
        return Ok(false);
    }
    let error = format!("NO-PROGRESS: {head} has no new commits since {reviewed}");
    record["writer_fix_round"]["status"] = json!("failed");
    driver.save(record).map_err(|e| (6, e))?;
    Err((7, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reconciled_create_receipt_owns_only_the_keys_this_run_submitted() {
        let record = json!({"writer_slices":{"report":{
            "created":["demo:CREATED"],
            "reconciled":["demo:RECONCILED"],
            "existing":["demo:EXISTING", "demo:RECONCILED"],
        }}});
        assert_eq!(
            writer_slice_keys(&record),
            [json!("demo:CREATED"), json!("demo:RECONCILED")]
        );
    }
}

/// Group findings using their source citation while retaining original CLASS row numbers.
#[cfg(all(test, target_os = "linux"))]
#[test]
fn native_fix_prompt_groups_findings_by_file() {
    let text = "HIGH src/z.rs:4 - first\nMED src/a.rs:8 - second\nHIGH src/z.rs:10 - third\nMED missing location\nVERDICT: REQUEST_CHANGES";
    let prompt = fix_prompt("reviewed", text);
    let first_group = prompt.find("File src/z.rs").unwrap();
    let other_group = prompt.find("File src/a.rs").unwrap();
    let unlocated = prompt.find("Findings without a file").unwrap();
    assert!(
        other_group < first_group && first_group < unlocated,
        "{prompt}"
    );
    assert!(prompt[other_group..first_group].contains("Finding 2"));
    let group = &prompt[first_group..unlocated];
    assert!(group.contains("Finding 1") && group.contains("Finding 3"));
    assert!(prompt[unlocated..].contains("Finding 4"));
    assert!(prompt.contains("CLASS reviewed/N"));
    assert!(prompt.contains(text), "{prompt}");
}
