//! Compare the primary file citations of consecutive reviews.
use crate::pre_review::finding_head;
use serde_json::Value;
use std::collections::BTreeSet;

pub(crate) const HIGH_FILE_CHURN: &str = "high_file_churn";

/// Read a leading file:line citation without treating a later entry-point citation as the defect.
pub(crate) fn file(tail: &str) -> Option<&str> {
    let tail = tail.trim_start_matches(|c: char| c.is_whitespace() || "*]:".contains(c));
    let citation = match tail.strip_prefix('`') {
        Some(quoted) => quoted.split_once('`')?.0,
        None => tail
            .split_whitespace()
            .next()?
            .trim_end_matches(['*', ')', ':']),
    };
    let (path, line) = citation.rsplit_once(':')?;
    (pg_worker_core::review_split::valid_diff_path(path)
        && line.parse::<usize>().is_ok_and(|n| n > 0))
    .then_some(path)
}

/// Collect the distinct primary file paths of structured HIGH findings.
pub(super) fn located_files<'a>(highs: impl Iterator<Item = &'a str>) -> BTreeSet<&'a str> {
    highs
        .filter_map(|line| {
            file(
                finding_head(line)
                    .filter(|(severity, _)| matches!(*severity, "HIGH" | "P1"))
                    .map_or(line, |(_, tail)| tail),
            )
        })
        .collect()
}

/// Collect HIGH file citations from the native seat's verdict text.
pub(crate) fn high_files(text: &str) -> Value {
    serde_json::json!(located_files(text.lines().filter_map(|line| {
        let (severity, tail) = finding_head(line)?;
        matches!(severity, "HIGH" | "P1").then_some(tail)
    })))
}

/// A churn streak ends after either of the two latest adjacent file sets is disjoint.
pub(crate) fn high_file_churn(reviews: impl Iterator<Item = Value>) -> bool {
    let mut previous = Value::Null;
    let (mut prior_churn, mut stopped) = (false, false);
    for files in reviews {
        let churn = previous
            .as_array()
            .zip(files.as_array())
            .is_some_and(|(a, b)| a.iter().any(|path| b.contains(path)));
        stopped = prior_churn && churn;
        prior_churn = churn;
        previous = files;
    }
    stopped
}

/// Standalone structured evidence can preserve the original severity prefix.
#[test]
fn alpha_regression_locates_full_standalone_findings() {
    assert_eq!(
        located_files(
            [
                "HIGH src/fixture.rs:9 - defect",
                "src/fixture.rs:4 other defect"
            ]
            .into_iter()
        ),
        BTreeSet::from(["src/fixture.rs"]),
    );
}
