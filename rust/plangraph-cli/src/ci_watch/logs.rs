use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};

pub const LOG_CAP: usize = 1024 * 1024;

/// Extract fully qualified nextest failures for replay without changing the keeper failure IDs.
pub(super) fn nextest_failures(log: &str) -> BTreeSet<String> {
    let line = Regex::new(concat!(
        r"^(?:\d{4}-\d{2}-\d{2}T[\d:.]+Z)?[ \t]*FAIL[ \t]+",
        r"\[[ \t]*\d+(?:\.\d+)?s\][ \t]+(?:\([ \t]*\d+/[ \t]*\d+\)[ \t]+)?",
        r"(\S+)[ \t]+(\S+)[ \t]*$",
    ))
    .unwrap();
    log.lines()
        .filter_map(|row| line.captures(row))
        .map(|fields| scrub(&format!("{} {}", &fields[1], &fields[2])))
        .filter(|case| super::train_reds::rust_case(case).is_some())
        .collect()
}

pub fn scrub(text: &str) -> String {
    let mut text = text.to_owned();
    for pattern in [
        r"(?i)\b[a-z][a-z0-9+.-]*://[^\s/]*@[^\s]+",
        r"(?:gh[pousr]_[A-Za-z0-9_]+|github_pat_[A-Za-z0-9_]+|sk-[A-Za-z0-9_-]+|xox[baprs]-[A-Za-z0-9-]+|AKIA[A-Z0-9]{16})",
        r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}",
        r"(?s)-----BEGIN (?:[A-Z]+ )?PRIVATE KEY(?: BLOCK)?-----.*?(?:-----END (?:[A-Z]+ )?PRIVATE KEY(?: BLOCK)?-----|$)",
        r"(?i)(?:bearer\s+|authorization\s*[:=]\s*(?:basic|token)\s+)[^\s,;]+",
        r#"(?i)[A-Za-z0-9_]*(?:token|password|secret|api[_-]?key|access[_-]?key|[_-]key)[A-Za-z0-9_]*[\"']?\s*[=:]\s*[\"']?[^\s,;\"':][^\s,;\"']*"#,
        r"(?i)[?&](?:access_token|token|key|signature)=[^\s&#]+",
    ] {
        text = Regex::new(pattern)
            .unwrap()
            .replace_all(&text, "[REDACTED]")
            .into_owned();
    }
    text
}

/// Extracts named failures and their scrubbed excerpts from a failed CI job log.
pub fn failures(log: &str) -> BTreeMap<String, String> {
    let sanitized = scrub(log);
    let lines: Vec<_> = sanitized.lines().collect();
    let pytest = Regex::new(r"\b(?:FAILED|ERROR)\s+(.+)$").unwrap();
    let rust = Regex::new(r"\btest\s+(\S+)\s+\.\.\.\s+FAILED\b").unwrap();
    let panic = Regex::new(r"thread '([^']+)' panicked").unwrap();
    let nextest_timeout = Regex::new(concat!(
        r"^(?:\d{4}-\d{2}-\d{2}T[\d:.]+Z)?[ \t]*TIMEOUT[ \t]+",
        r"\[[ \t]*\d+(?:\.\d+)?s\][ \t]+(?:\([ \t]*\d+/[ \t]*\d+\)[ \t]+)?",
        r"(\S+)[ \t]+(\S+)[ \t]*$",
    ))
    .unwrap();
    let mut found = BTreeMap::new();
    for (i, line) in lines.iter().enumerate() {
        let pytest = capture_id(&pytest, line)
            .map(pytest_id)
            .filter(|id| id.contains("::") || id.ends_with(".py"));
        let nextest = nextest_timeout
            .captures(line)
            .map(|fields| format!("{} {}", &fields[1], &fields[2]));
        let ids = pytest
            .into_iter()
            .chain(
                [&rust, &panic]
                    .into_iter()
                    .filter_map(|re| capture_id(re, line)),
            )
            .filter(|id| *id != "main")
            .map(str::to_owned)
            .chain(nextest);
        for id in ids {
            let start = i.saturating_sub(19);
            let end = (start + 40).min(lines.len());
            found
                .entry(id)
                .or_insert_with(|| scrub(&lines[start..end].join("\n")));
        }
    }
    if found.is_empty() {
        let start = lines.len().saturating_sub(40);
        found.insert("<job-failure>".into(), scrub(&lines[start..].join("\n")));
    }
    found
}

fn capture_id<'a>(regex: &Regex, line: &'a str) -> Option<&'a str> {
    Some(regex.captures(line)?.get(1)?.as_str())
}

/// Read a pytest short-summary ID, keeping parameters and dropping the xdist group suffix.
pub(super) fn pytest_id(rest: &str) -> &str {
    let mut depth = 0usize;
    let end = rest
        .char_indices()
        .find_map(|(index, ch)| {
            match ch {
                '[' => depth += 1,
                ']' => depth = depth.saturating_sub(1),
                ' ' if depth == 0 => return Some(index),
                _ => (),
            }
            None
        })
        .unwrap_or(rest.len());
    let id = &rest[..end];
    let floor = id.rfind(']').max(id.rfind("::")).map_or(0, |at| at + 1);
    match id.rfind('@') {
        Some(at) if at >= floor => &id[..at],
        _ => id,
    }
}

#[cfg(test)]
mod tests {
    use super::{failures, nextest_failures};

    #[test]
    fn nextest_failures_keep_the_original_binary_and_reject_control_arguments() {
        let log = "2026-01-02T03:04:05.1234567Z      FAIL [ 0.002s] ( 1/10) example::alpha tests::fails\n\
                   FAIL [ 0.002s] example::alpha tests::fails\n\
                   FAIL [ 0.002s] --workspace tests::fails\n\
                   FAIL [ 0.002s] example tests::fails --ignored\n\
                   example test wrote FAIL [ 0.002s] example::alpha tests::false_positive\n";
        assert_eq!(
            nextest_failures(log).into_iter().collect::<Vec<_>>(),
            ["example::alpha tests::fails"]
        );
    }

    #[test]
    fn nextest_timeouts_keep_the_binary_and_test_in_the_failure_id() {
        let log = "2026-01-02T03:04:05.1234567Z      TIMEOUT [ 180.002s] ( 1/10) example::alpha tests::waits\n\
                   stack for alpha\n\
                   TIMEOUT [ 180.002s] example::alpha tests::waits\n\
                   TIMEOUT [ 180.003s] ( 2/10) example::beta tests::waits\n\
                   TIMEOUT [ 180.003s] ( 3/10) example alpha::tests::waits\n\
                   SLOW [  60.001s] ( 3/10) example::beta tests::eventually_passes\n\
                   example test wrote TIMEOUT [ 9.00s] example::beta tests::message\n";
        let failed = failures(log);
        assert_eq!(
            failed.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "example alpha::tests::waits",
                "example::alpha tests::waits",
                "example::beta tests::waits",
            ],
        );
        assert!(failed["example::alpha tests::waits"].contains("stack for alpha"));
    }
}
