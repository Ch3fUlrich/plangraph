//! Render and validate the response from a review seat.
use super::SeatOutcome;
use pg_worker_core::review_split::{
    extract_review_text_from_live_log, parse_head_line_text, parse_test_gaming_text,
    parse_verdict_text, SeatVerdict, TestGaming,
};
use pg_worker_core::{review_completion, review_text::record_answer};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Print the authoritative status, placement and failure cause for an individual seat.
pub(super) fn print_seat(seat: &SeatOutcome) {
    let verdict = seat.verdict.map(SeatVerdict::as_str).unwrap_or("NOREVIEW");
    let reviewer = seat
        .reviewer
        .as_deref()
        .map_or_else(String::new, |name| format!(" reviewer={name}"));
    println!(
        "SEAT {}/{} run={} status={} leg={} family={} verdict={} test_gaming={} harness={} files_read={:?} host={:?} reason={:?} paths={}{reviewer}",
        seat.index, seat.total, seat.run_id, seat.status, seat.leg, seat.family, verdict,
        seat.test_gaming.as_str(), seat.harness, seat.files_read.as_deref().unwrap_or("none"),
        seat.host.as_deref().unwrap_or("none"), seat.reason.as_deref().unwrap_or("none"),
        seat.paths_summary
    );
}

/// Read the final answer from the seat artifact, record or captured live log.
pub(super) fn extract_seat_text(record: &Value, run_dir: Option<&Path>) -> String {
    if let Some(dir) = run_dir {
        let review_txt = dir.join("seat").join("review.txt");
        if let Ok(content) = fs::read_to_string(review_txt) {
            if !content.trim().is_empty() {
                return content;
            }
        }
    }
    if let Some(answer) = record_answer(record) {
        return answer;
    }
    let live_log_path = record["live_log"]
        .as_str()
        .map(PathBuf::from)
        .or_else(|| run_dir.map(|d| d.join("live.log")));
    if let Some(path) = live_log_path {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Some(parsed) = extract_review_text_from_live_log(&raw) {
                return parsed;
            }
            if !raw.trim().is_empty() {
                return raw;
            }
        }
    }
    String::new()
}

/// Evaluate a seat against the exact reviewed head and retain its launcher attribution.
pub(super) fn evaluate_seat_record(
    index: usize,
    total: usize,
    expected_head: &str,
    paths: &[String],
    record: &Value,
    run_dir: Option<&Path>,
) -> SeatOutcome {
    let run_id = record["run_id"].as_str().unwrap_or("?").to_owned();
    let status = record["status"].as_str().unwrap_or("unknown").to_owned();
    let exit_code = record["exit_code"].as_i64().unwrap_or(-1);
    let attempts = record["attempts"].as_array().map_or(&[][..], Vec::as_slice);
    let last_attempt = attempts.iter().rev().find(|row| row["status"] != "skipped");
    let leg_val = record
        .get("chosen_leg")
        .filter(|v| !v.is_null())
        .or_else(|| last_attempt.and_then(|attempt| attempt.get("leg")))
        .or_else(|| record.pointer("/plan/first_leg").filter(|v| !v.is_null()));
    let leg = leg_val
        .and_then(|v| v.get("id").and_then(Value::as_str).or_else(|| v.as_str()))
        .unwrap_or("none")
        .to_owned();
    let family = leg_val
        .and_then(|v| v.get("family").and_then(Value::as_str))
        .unwrap_or("unknown")
        .to_owned();

    let harness = leg_val
        .and_then(|leg| leg["harness"].as_str())
        .unwrap_or("unknown")
        .to_owned();
    let text = extract_seat_text(record, run_dir);
    let files_read = pg_worker_core::review_split::files_read_text(&text);
    let reported_head = parse_head_line_text(&text);
    let head_ok = reported_head
        .as_ref()
        .is_some_and(|seen| seen.eq_ignore_ascii_case(expected_head));
    let parsed = parse_verdict_text(&text);
    let verdict = if review_completion::live(&status) {
        Some(SeatVerdict::Pending)
    } else if status == "completed" && exit_code == 0 {
        parsed.filter(|verdict| {
            match verdict {
                SeatVerdict::Pass => head_ok && pg_worker_core::review_split::has_files_read(&text),
                // A negative answer with no claimed head still blocks approval. An
                // answer that explicitly reviewed a different head needs a fresh seat.
                SeatVerdict::RequestChanges | SeatVerdict::Fail => {
                    head_ok || reported_head.is_none()
                }
                SeatVerdict::Pending => false,
            }
        })
    } else {
        None
    };
    let reason = record["reason"]
        .as_str()
        .or_else(|| last_attempt.and_then(|attempt| attempt["skip_reason"].as_str()))
        .or_else(|| record["error"].as_str())
        .or_else(|| match verdict {
            None if status == "completed" && parsed.is_some() && !head_ok => {
                Some("review_head_mismatch")
            }
            None if status == "completed" => Some("no_verdict"),
            None => Some(status.as_str()),
            _ => None,
        })
        .map(str::to_owned);
    let mut test_gaming = parse_test_gaming_text(&text);
    if test_gaming == TestGaming::Missing {
        if record["test_gaming"] == json!(false) || record["test_gaming"] == json!("no") {
            test_gaming = TestGaming::No;
        } else if record["test_gaming"] == json!(true) || record["test_gaming"] == json!("yes") {
            test_gaming = TestGaming::Yes;
        }
    }
    // A joined review group is judged by its join receipt, not by one seat.
    let passed = record["review_group"]["manifest_digest"].is_null()
        && verdict == Some(SeatVerdict::Pass)
        && test_gaming == TestGaming::No;
    let stderr = record["stderr_tail"].as_str().unwrap_or("");
    let transport_interrupted = verdict.is_none()
        && pg_worker_core::run::review_quota::reason(&text, stderr).is_none()
        && !reason
            .as_deref()
            .is_some_and(|reason| reason.starts_with("review_quota:"))
        && [text.as_str(), stderr, reason.as_deref().unwrap_or("")]
            .into_iter()
            .any(pg_worker_core::review_run::transport_interrupted);
    let transport_retries = attempts
        .iter()
        .filter(|attempt| attempt["leg"]["id"] == leg && attempt["status"] != "skipped")
        .count()
        .saturating_sub(1);
    let paths_summary = if paths.is_empty() {
        "all".to_owned()
    } else if paths.len() <= 3 {
        paths.join(",")
    } else {
        format!("{}..+{}files", paths[0], paths.len() - 1)
    };

    SeatOutcome {
        index,
        total,
        run_id,
        status,
        host: record["host"].as_str().map(str::to_owned),
        reason,
        exit_code,
        leg,
        reviewer: pg_worker_core::review_run::gpt_reviewer(record, leg_val.unwrap_or(&Value::Null))
            .map(str::to_owned),
        family,
        harness,
        files_read,
        verdict,
        test_gaming,
        paths_summary,
        passed,
        considered_legs: attempts
            .iter()
            .map(|attempt| &attempt["leg"])
            .filter_map(|leg| leg["id"].as_str().or_else(|| leg.as_str()))
            .map(str::to_owned)
            .collect(),
        transport_interrupted,
        transport_retries,
    }
}
