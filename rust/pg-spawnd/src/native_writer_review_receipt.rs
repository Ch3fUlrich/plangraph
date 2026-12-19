//! Bind completed review output to its recorded run, reviewer and head.
use super::review_verdict;
use serde_json::{json, Value};
use std::path::Path;

pub(crate) fn review_record_verdict(
    state: &Path,
    record: &Value,
    head: &str,
    paths: &[String],
    expected_leg: Option<&str>,
) -> Result<Value, String> {
    if record["review_group"]["manifest_digest"].is_string() {
        return Err("a split review seat requires a joined receipt".into());
    }
    scoped_review_record_verdict(state, record, head, paths, expected_leg)
}

pub(in crate::native_writer_host) fn scoped_review_record_verdict(
    state: &Path,
    record: &Value,
    head: &str,
    paths: &[String],
    expected_leg: Option<&str>,
) -> Result<Value, String> {
    if record["head_sha"] != head || !record["host"].as_str().is_some_and(|host| !host.is_empty()) {
        return Err("review worker returned no exact-head receipt with host".into());
    }
    let chosen = &record["chosen_leg"];
    if let Some(leg) = expected_leg {
        if chosen["id"] != leg {
            return Err(format!("review leg differs from requested leg {leg}"));
        }
    }
    let mut text = review_run_text(state, record)?;
    if crate::review_test_evidence::tests_line(&text).is_none_or(str::is_empty) {
        text.insert_str(0, "TESTS: none: reviewer supplied no test result\n");
    }
    let mut verdict = if matches!(
        chosen["tool_mode"].as_str(),
        Some("prompt-only" | "inline-only")
    ) {
        json!({"verdict":"no_verdict","status":"no_verdict",
               "reason":"repository_review_tools_unavailable","head":head,"text":text})
    } else if crate::muse::is_muse(chosen) {
        crate::native_review_verdict::review_verdict_for_harness(&text, head, paths, true)
    } else {
        review_verdict(&text, head, paths)
    };
    if verdict["verdict"] == "ACCEPT"
        && !crate::review_test_evidence::sufficient(&text, chosen, paths)
    {
        verdict["verdict"] = json!("no_verdict");
        verdict["status"] = json!("no_verdict");
        verdict["reason"] = json!("review_tests_unavailable");
    }
    verdict["files_read"] = json!(pg_worker_core::review_split::files_read_text(&text));
    verdict["run_id"] = record["run_id"].clone();
    verdict["leg"] = chosen["id"].clone();
    verdict["harness"] = chosen["harness"].clone();
    verdict["host"] = record["host"].clone();
    if let Some(item) = record["item_key"].as_str() {
        verdict["item_key"] = json!(item);
    }
    if verdict["verdict"] == "ACCEPT" {
        verdict["accepted_at"] = record["ended"].as_f64().map_or_else(
            || json!(chrono::Utc::now().to_rfc3339()),
            |ended| json!(ended),
        );
    }
    Ok(verdict)
}

/// Review text of a review run record: the rendered result of its live log, else the
/// record's `stdout_tail` (OpenCode legs keep their answer text there).
pub(crate) fn review_run_text(state: &Path, record: &Value) -> Result<String, String> {
    if let Some(error) = record["review_binding_error"].as_str() {
        return Err(error.to_owned());
    }
    if record["overflow_remote"] == true {
        let tail = record["stdout_tail"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        return Ok(crate::review_artifacts::with_sandbox_test_status(
            record, tail,
        ));
    }
    let rendered = crate::review_artifacts::review_text(state, record)
        .map_err(|_| "review run record unreadable".to_owned())?;
    let canonical = |text: &str| {
        text.lines().any(|line| {
            matches!(
                line.trim(),
                "VERDICT: ACCEPT" | "VERDICT: REQUEST_CHANGES" | "VERDICT: REJECT"
            )
        })
    };
    match record["stdout_tail"].as_str() {
        Some(tail) if !canonical(&rendered) && canonical(tail) => Ok(
            crate::review_artifacts::with_sandbox_test_status(record, tail.to_owned()),
        ),
        _ => Ok(rendered),
    }
}
