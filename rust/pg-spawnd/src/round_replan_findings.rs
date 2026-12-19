//! Read the latest validated review findings for a replan.
use crate::errors::ToolError;
use serde_json::json;
use std::path::Path;

/// The confirmed findings of the latest validated review round of `item` on `pr`, verbatim,
/// `<SEVERITY> <text>`. The rounds are the admission's own history (voided and refused attempts
/// left out); a round whose verdict is missing or invalid is skipped for the one before it.
pub(crate) fn last_round_findings(
    state: &Path,
    item: &str,
    pr: Option<&str>,
) -> Result<Vec<String>, ToolError> {
    Ok(recent_review_findings(state, item, pr, 1)?
        .pop()
        .unwrap_or_default())
}

/// Return up to `limit` validated review rounds in chronological order.
pub(super) fn recent_review_findings(
    state: &Path,
    item: &str,
    pr: Option<&str>,
    limit: usize,
) -> Result<Vec<Vec<String>>, ToolError> {
    let history = crate::round_progress::round_history(state, item)?;
    let pr_value = json!(pr);
    let mut rounds: Vec<_> = history
        .iter()
        .rev()
        .filter(|record| record["round_pr"] == pr_value)
        .filter_map(|record| review_findings(state, record, &pr_value))
        .take(limit)
        .collect();
    rounds.reverse();
    Ok(rounds)
}

/// Decode one review using the ledger's saved native output or its validated exact verdict.
fn review_findings(
    state: &Path,
    record: &serde_json::Value,
    pr: &serde_json::Value,
) -> Option<Vec<String>> {
    if record["native_round"] == true {
        let output = record["round_output"].as_str()?;
        let findings: Vec<_> = match record["round_findings"].as_array() {
            Some(rows) => rows
                .iter()
                .map(|row| row.as_str().map(str::to_owned))
                .collect::<Option<_>>()?,
            None => output
                .lines()
                .filter(|line| crate::pre_review::finding_description(line).is_some())
                .map(str::to_owned)
                .collect(),
        };
        if record["round_blockers"].as_u64() != Some(findings.len() as u64) {
            return None;
        }
        return (record["round_cause"] == "review_finding"
            && pg_worker_core::review_split::parse_verdict_text(output)
                == Some(pg_worker_core::review_split::SeatVerdict::RequestChanges)
            && !findings.is_empty())
        .then_some(findings);
    }
    let run = record["run_id"].as_str()?;
    let dir = pg_worker_core::run::record::run_dir(state, run).ok()?;
    let snapshot = dir.join("round-verdict.json");
    let verdict = if snapshot.exists() {
        crate::round_progress::read_json(&snapshot).ok()?["verdict"].clone()
    } else {
        crate::round_progress::read_json(Path::new(record["round_verdict_file"].as_str()?)).ok()?
    };
    let item = crate::round_progress::recorded_item(record)?;
    crate::round_progress::summarize(&verdict, run, item, pr).ok()?;
    Some(
        verdict["findings"]
            .as_array()?
            .iter()
            .filter(|finding| finding["confirmed"] == true)
            .filter_map(|finding| {
                Some(format!(
                    "{} {}",
                    finding["severity"].as_str()?,
                    finding["text"].as_str()?
                ))
            })
            .collect(),
    )
}

#[cfg(test)]
#[test]
fn round_two_empty_native_findings_do_not_shadow_prior_reviews() {
    let finding = "MED fixture.rs:1 - fixture finding";
    let mut turn = json!({"native_round":true,"round_cause":"review_finding"});
    for output in ["VERDICT: REQUEST_CHANGES", finding] {
        turn["round_output"] = json!(output);
        assert!(review_findings(Path::new("."), &turn, &json!(null)).is_none());
    }
    turn["round_blockers"] = json!(1);
    turn["round_output"] = json!(format!("{finding}\nVERDICT: REQUEST_CHANGES\n"));
    assert_eq!(
        review_findings(Path::new("."), &turn, &json!(null)).unwrap(),
        [finding]
    );
}
