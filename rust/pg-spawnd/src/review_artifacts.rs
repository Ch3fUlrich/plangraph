//! Private review-seat bridge; unknown or incomplete output never becomes ACCEPT.
use crate::evidence::{regular, EvidenceError};
use pg_worker_core::review_run;
use pg_worker_core::review_text::{record_answer, render_review};
use pg_worker_core::run::{
    record::{run_dir, RunRecord, Status},
    record_io::atomic_write_private,
};
use serde_json::{json, Value};

/// Text of the review artifact when no rendered review exists; `seat_verdict` recognises it.
pub(crate) const DIAGNOSTIC_REVIEW_TEXT: &str =
    "Full rendered review unavailable or unsupported.\nVERDICT: HALT\n";
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
fn directory(state: &Path, record: &Value) -> Result<PathBuf, EvidenceError> {
    let dir = run_dir(
        state,
        record["run_id"].as_str().ok_or(EvidenceError::Invalid)?,
    )
    .map_err(|_| EvidenceError::Invalid)?;
    regular(&state.join("runs"), true)?;
    regular(&dir, true)?;
    Ok(dir)
}
pub(crate) fn review_text(state: &Path, record: &Value) -> Result<String, EvidenceError> {
    let dir = directory(state, record)?;
    let path = dir.join("live.log");
    let agy = record["attempts"]
        .as_array()
        .and_then(|a| a.last())
        .is_some_and(|a| a["leg"]["harness"] == "agy" && crate::cli_review::eligible(&a["leg"]))
        && record["status"] != "dry_run";
    let diagnostic = |details: &str| {
        if agy {
            let detail: String = details
                .chars()
                .rev()
                .take(8192)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            let stderr: String = record["stderr_tail"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(8192)
                .collect();
            Ok(format!("Agy review unavailable: empty, failed or unsupported output.\nDiagnostics (untrusted): {}\nVERDICT: FAIL\nTEST_GAMING: yes\n", json!({"log":detail, "stderr":stderr})))
        } else {
            Ok(DIAGNOSTIC_REVIEW_TEXT.into())
        }
    };
    if record["live_log"].as_str().map(Path::new) != Some(path.as_path()) {
        return diagnostic("");
    }
    regular(&path, false)?;
    let Some(text) = review_run::read_live_log(&path)? else {
        return diagnostic("");
    };
    if !text.ends_with('\n') {
        return diagnostic(&text);
    }
    match render_review(record, &text) {
        Some(result) if !result.is_empty() && (!agy || !result.trim().is_empty()) => {
            Ok(with_sandbox_test_status(record, result))
        }
        _ => diagnostic(&text),
    }
}

fn rendered(text: &str) -> Option<&str> {
    (text != DIAGNOSTIC_REVIEW_TEXT && !text.starts_with("Agy review unavailable:")).then_some(text)
}

/// Save the completed review's reader result and existing seat artifacts.
pub(crate) fn publish(
    state: &Path,
    record: &mut RunRecord,
    status: Status,
    allow_shas: &BTreeSet<String>,
) {
    let mut value = record.to_value();
    let reviewer = json!(review_run::gpt_reviewer(
        &value,
        pg_worker_core::review_text::review_leg(&value)
    ));
    record.set("reviewer", reviewer.clone());
    value["reviewer"] = reviewer;
    let text = review_text(state, &value).unwrap_or_else(|_| DIAGNOSTIC_REVIEW_TEXT.into());
    if !matches!(status, Status::DryRun | Status::Cancelled) {
        let answer =
            record_answer(&value).unwrap_or_else(|| rendered(&text).unwrap_or_default().into());
        record.set(
            "review_result",
            json!(crate::review_health::classify(&value, &answer)),
        );
    }
    if status == Status::Completed {
        match review_run::report(&value, rendered(&text)) {
            Ok(report) => record.set("review_verdict", report["verdict"].clone()),
            Err(error) => record.set("review_reader_error", json!(error)),
        }
    }
    if write_review_artifacts_with_allowlist(state, &value, &text, allow_shas).is_ok() {
        record.set("seat_dir", json!(record.path().with_file_name("seat")));
    } else {
        record.set(
            "review_artifact_error",
            json!("review artifacts unavailable"),
        );
    }
}

pub(crate) fn with_sandbox_test_status(record: &Value, review: String) -> String {
    let Some(events) = record["events"].as_array() else {
        return review;
    };
    // A quota fallthrough appends a new launch spec to the same run record.
    let Some(job) = events
        .iter()
        .rfind(|event| event["event"] == "launch_spec")
        .and_then(|event| event["python_job_id"].as_str())
    else {
        return review;
    };
    let host = events
        .iter()
        .find(|event| event["event"] == "sandbox_unavailable" && event["python_job_id"] == job)
        .and_then(|event| event["host"].as_str());
    match host {
        Some(host) => crate::review_test_evidence::set_tests_line(
            review,
            &format!("TESTS: none: sandbox unavailable on {host}"),
        ),
        None => review,
    }
}
/// A native ACCEPT needs a reported repository read and cannot disavow tool access.
pub(crate) fn has_repository_evidence(text: &str, paths: &[String]) -> bool {
    static NO_TOOLS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let disavowed = NO_TOOLS
        .get_or_init(|| regex::Regex::new(
            r"(?i)\b(?:no (?:repository|repo|shell|test) (?:access|tools?)[, .]|no (?:tools?|tool access)\b|no repository, shell|(?:without|could not|couldn't) access (?:to )?(?:the )?(?:repo(?:sitory)?|tools?)\b|only (?:the )?inline diff\b)"
        ).unwrap())
        .is_match(text);
    !disavowed
        && pg_worker_core::review_split::files_read_text(text)
            .is_some_and(|files| crate::review_citation::names_diff_file(&files, paths))
}

#[cfg(test)]
pub(crate) fn write_review_artifacts(
    state: &Path,
    record: &Value,
    review: &str,
) -> Result<(), EvidenceError> {
    write_review_artifacts_with_allowlist(state, record, review, &Default::default())
}
pub(crate) fn write_review_artifacts_with_allowlist(
    state: &Path,
    record: &Value,
    review: &str,
    allow_shas: &std::collections::BTreeSet<String>,
) -> Result<(), EvidenceError> {
    let seat = directory(state, record)?.join("seat");
    regular(&seat, true)?;
    let mut evidence = json!({});
    evidence["tested"] = json!(crate::review_test_evidence::reported(review).is_some());
    if let Some(reviewer) =
        review_run::gpt_reviewer(record, pg_worker_core::review_text::review_leg(record))
    {
        evidence["reviewer"] = json!(reviewer);
    }
    for key in [
        "served_model",
        "requested_model",
        "finish_reason",
        "verdict",
        "test_gaming",
        "correlation_id",
        "prompt_sha256",
        "witness_kind",
        "request_side_model",
    ] {
        evidence[key] = record[key].clone();
    }
    // Never promote a requested model to a served-model witness.
    if record["served_model"].is_null() && record["witness_kind"].is_null() {
        evidence["served_model"] = json!("unwitnessed");
        evidence["requested_model"] = Value::Null;
    }
    let known = |key: &str| {
        record[key].as_str().is_some_and(|s| {
            !s.trim().is_empty()
                && !["unsure", "unknown", "unwitnessed", "null"]
                    .contains(&s.to_lowercase().as_str())
        })
    };
    let passing = matches!(record["finish_reason"].as_str(), Some("stop" | "end_turn"))
        && known("served_model")
        && known("witness_kind")
        && (record["test_gaming"] == false || record["test_gaming"] == "no");
    // Only exact canonical lines can authorize PASS; a later verdict-like line
    // invalidates an earlier decision rather than falling back to it.
    let accepts = review
        .lines()
        .rev()
        .find(|line| line.to_ascii_lowercase().contains("verdict"))
        == Some("VERDICT: PASS");
    let tests_missing =
        crate::review_test_evidence::required(&record["chosen_leg"]) && evidence["tested"] != true;
    if !passing
        || !accepts
        || tests_missing
        || !pg_worker_core::review_split::has_files_read(review)
    {
        evidence["verdict"] = json!("HALT");
    }
    for (name, bytes) in [
        (
            "review.txt",
            pg_worker_core::redact::redact_with_allowlist(review, allow_shas).into_bytes(),
        ),
        (
            "evidence.json",
            pg_worker_core::redact::redact(&evidence.to_string()).into_bytes(),
        ),
    ] {
        let path = seat.join(name);
        regular(&path, false)?;
        atomic_write_private(&path, &bytes)?;
    }
    Ok(())
}
#[cfg(test)]
#[path = "review_artifacts_tests.rs"]
mod tests;
