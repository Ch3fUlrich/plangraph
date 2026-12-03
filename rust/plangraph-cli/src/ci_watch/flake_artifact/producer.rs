//! The batch164 producer format and its same-SHA test result vocabulary.
use super::{Bundle, Evidence, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[derive(Deserialize)]
struct Report {
    suite: String,
    runner: String,
    run_id: String,
    attempt: String,
    sha: String,
    first_log: String,
    second_log: String,
    verdict: String,
    result: String,
    tests: Vec<TestResult>,
    keeper_items: Vec<Item>,
}

#[derive(Deserialize)]
struct TestResult {
    id: String,
    first: String,
    second: String,
    flaky: bool,
}

#[derive(Deserialize)]
struct Items {
    items: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    project: String,
    key: String,
}

fn reported_keys(items: &[Item]) -> Option<BTreeSet<String>> {
    let keys: BTreeSet<_> = items
        .iter()
        .filter(|item| item.project == "plangraph")
        .map(|item| item.key.clone())
        .collect();
    (items.len() == keys.len()).then_some(keys)
}

pub(super) fn key(suite: &str, test: &str) -> String {
    // Match the historical producer, including uppercase and its six-byte truncation.
    let digest = Sha256::digest(format!("{suite}:{test}"));
    let hex: String = digest
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02X}"))
        .collect();
    format!("LE-FLAKE-{hex}")
}

/// A record is evidence only when its claimed observations match the archived logs and observed job.
pub(super) fn verify(bundle: Bundle, evidence: &Evidence) -> Result<BTreeSet<String>> {
    let report: Report =
        serde_json::from_str(&bundle.record).map_err(|_| "invalid flake-record.json")?;
    if report.run_id != evidence.run_id.to_string()
        || report.attempt != evidence.attempt.to_string()
        || report.sha != evidence.sha
        || report.suite != evidence.suite
        || report.runner != evidence.runner
        || report.result != "red"
        || !log_path(&report.first_log, &report.suite, "first.log")
        || !log_path(&report.second_log, &report.suite, "second.log")
    {
        return Err("flake record does not match the observed red run, job or log layout".into());
    }
    if report.verdict != "fail-pass" {
        return Ok(BTreeSet::new());
    }
    let failed = ids(&bundle.first, &["FAILED ", "ERROR "], " ... FAILED");
    let retry_failed = ids(&bundle.second, &["FAILED ", "ERROR "], " ... FAILED");
    let retry_passed = ids(&bundle.second, &["PASSED "], " ... ok");
    let reported: BTreeSet<_> = report
        .tests
        .iter()
        .filter(|row| {
            row.first == "failed" && row.second == "passed" && row.flaky && valid_test(&row.id)
        })
        .map(|row| row.id.clone())
        .collect();
    if failed.is_empty()
        || failed.len() > 50
        || report.tests.len() != reported.len()
        || failed != reported
        || !failed.is_subset(&retry_passed)
        || !failed.is_disjoint(&retry_failed)
    {
        return Err("flake record is not corroborated by both logs".into());
    }
    let expected = failed
        .iter()
        .map(|test| key(&evidence.suite, test))
        .collect::<BTreeSet<_>>();
    let items: Items =
        serde_json::from_str(&bundle.items).map_err(|_| "invalid flake-items.json")?;
    if expected.len() != failed.len()
        || reported_keys(&items.items).as_ref() != Some(&expected)
        || reported_keys(&report.keeper_items).as_ref() != Some(&expected)
    {
        return Err("artifact item identities do not match the corroborated tests".into());
    }
    Ok(failed)
}

fn log_path(path: &str, suite: &str, file: &str) -> bool {
    let mut components = path.rsplit(['/', '\\']);
    components.next() == Some(file) && components.next() == Some(&format!("flake-{suite}"))
}

fn valid_test(test: &str) -> bool {
    !test.is_empty() && test.len() <= 512 && !test.chars().any(char::is_control)
}

fn ids(log: &str, pytest: &[&str], rust_suffix: &str) -> BTreeSet<String> {
    log.lines()
        .filter_map(|line| {
            let line = line.trim_end();
            if let Some(rest) = pytest.iter().find_map(|word| line.strip_prefix(word)) {
                let id = super::super::logs::pytest_id(rest);
                return (id.contains("::") || id.ends_with(".py")).then_some(id);
            }
            line.strip_prefix("test ")?.strip_suffix(rust_suffix)
        })
        .map(str::to_owned)
        .collect()
}
