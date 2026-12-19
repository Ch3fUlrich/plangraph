//! Validate and bind the native review verdict to its reviewed head.
use pg_worker_core::review_split::unquoted_lines;
use serde_json::{json, Value};

/// Identify terminal admission diagnostics emitted by the review planner and seat queue.
pub(crate) fn seat_refusal(reason: &str) -> bool {
    [
        "two distinct review families unavailable",
        "seat_queue_timeout:",
        "seat_leg_limited:",
        "review_deadline:",
    ]
    .iter()
    .any(|diagnostic| reason.contains(diagnostic))
}

/// Preserve a launched seat's weak verdict after the finalizer marks its receipt failed.
pub(crate) fn finalized_weak_review(record: &Value, head: &str) -> Option<Value> {
    let id = record["run_id"]
        .as_str()
        .filter(|id| pg_worker_core::run::record::valid_run_id(id))?;
    if record["role"] != "review"
        || record["head_sha"] != head
        || record["review_status"] != "no_verdict"
        || record["exit_code"] != 6
        || !record["started"].is_number()
        || !record["ended"].is_number()
        || !pg_worker_core::run_finished(record).unwrap_or(false)
    {
        return None;
    }
    let reason =
        pg_worker_core::redact::redact(record["reason"].as_str().unwrap_or("weak_verdict"));
    Some(
        json!({"head":head,"run_id":id,"status":"no_verdict","verdict":"no_verdict","reason":reason,
            "finalized_weak":true}),
    )
}

/// Structured verdict of one review text bound to `head`: the last VERDICT line decides and
/// must be canonical. ACCEPT requires changed-file evidence and a change request requires an
/// unquoted finding. A `HEAD: <sha>` that names another head invalidates either verdict.
pub(crate) fn review_verdict(text: &str, head: &str, paths: &[String]) -> Value {
    review_verdict_for_harness(text, head, paths, false)
}

/// Apply the same evidence rules to the historical PASS and FAIL aliases for Muse receipts.
pub(crate) fn review_verdict_for_harness(
    text: &str,
    head: &str,
    paths: &[String],
    muse: bool,
) -> Value {
    let weak = |reason: &str| {
        let mut result = json!({"verdict":"no_verdict","status":"no_verdict","reason":reason,"head":head,"text":text});
        if let Some(finding) = unquoted_lines(text).find(|line| crate::pre_review::is_finding(line))
        {
            result["first_finding"] = json!(pg_worker_core::redact::redact(finding.trim()));
        }
        result
    };
    let other_head = text.lines().any(|line| {
        line.trim()
            .strip_prefix("HEAD: ")
            .is_some_and(|sha| sha.len() == 40 && sha != head)
    });
    if other_head {
        return weak("review names another head");
    }
    let Some(line) = text
        .lines()
        .rev()
        .find(|l| l.to_ascii_uppercase().contains("VERDICT"))
    else {
        return weak("no verdict line");
    };
    let verdict = match line.trim() {
        "VERDICT: ACCEPT" => "ACCEPT",
        "VERDICT: REQUEST_CHANGES" | "VERDICT: REJECT" => "REQUEST_CHANGES",
        "VERDICT: PASS" if muse => "ACCEPT",
        "VERDICT: FAIL" if muse => "REQUEST_CHANGES",
        _ => return weak("non-canonical verdict line"),
    };
    if unquoted_lines(text).any(crate::pre_review::finding_lacks_entry_point) {
        return weak("finding missing entry point");
    }
    let has_evidence = if verdict == "ACCEPT" {
        crate::review_artifacts::has_repository_evidence(text, paths)
    } else {
        unquoted_lines(text).any(crate::pre_review::is_finding)
    };
    if !has_evidence {
        return weak("weak_verdict");
    }
    let tested = crate::review_test_evidence::reported(text).is_some();
    json!({"verdict":verdict,"head":head,"text":text,"tested":tested})
}

/// Include the first finding from a refused result, including grouped reviews.
pub(crate) fn weak_diagnostic(result: &Value) -> String {
    let reason = result["reason"].as_str().unwrap_or("weak_verdict");
    let finding = result["first_finding"].as_str().or_else(|| {
        result["seats"]
            .as_array()?
            .iter()
            .find_map(|seat| seat["first_finding"].as_str())
    });
    finding.map_or_else(|| reason.to_owned(), |line| format!("{reason}: {line}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Muse aliases are accepted only for its receipts and still require verdict evidence.
    #[test]
    fn muse_verdict_aliases_are_accepted_only_for_muse_receipts() {
        let state = tempfile::tempdir().unwrap();
        let head = "b".repeat(40);
        let paths = ["caller.rs".to_owned()];
        let finding = "MED caller.rs:2 - stale result - ENTRY POINT src/entry.rs:9\n";
        for (harness, answer, evidence, expected) in [
            ("muse", "PASS", "", "ACCEPT"),
            ("muse", "FAIL", finding, "REQUEST_CHANGES"),
            ("muse", "ACCEPT", "", "ACCEPT"),
            ("muse", "REQUEST_CHANGES", finding, "REQUEST_CHANGES"),
            ("opencode", "PASS", "", "no_verdict"),
            ("muse", "FAIL", "", "no_verdict"),
        ] {
            let record = json!({"head_sha":head,"host":"fixture","overflow_remote":true,
                "chosen_leg":{"harness":harness,"tool_mode":"tools"},
                "stdout_tail":format!("HEAD: {head}\nFILES READ: caller.rs\n{evidence}VERDICT: {answer}")});
            let result = crate::native_writer_host::review_record_verdict(
                state.path(),
                &record,
                &head,
                &paths,
                None,
            )
            .unwrap();
            assert_eq!(result["verdict"], expected, "{result}");
        }
    }
}
