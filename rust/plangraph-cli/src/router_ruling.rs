//! Check structured measurements on router decisions and proposals.

use crate::ci_watch::github;
use std::collections::BTreeMap;

const REFUSAL: &str = "ruling_no_measured: cause, size or time requires Measured: source=<kind>:<ref> metric=<name> value=<number> unit=<unit> repo=<owner/name> state=completed";

/// Detect a standalone ruling label, including labels followed by space before the colon.
fn labelled(text: &str, label: &str) -> bool {
    text.match_indices(label).any(|(start, _)| {
        !text[..start]
            .chars()
            .next_back()
            .is_some_and(|ch| ch.is_alphanumeric() || ch == '_' || ch == '-')
            && text[start + label.len()..]
                .trim_start_matches([' ', '\t'])
                .starts_with(':')
    })
}

/// The permitted characters for a metric, reference or unit component.
fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

/// Check one measurement field. Each required name occurs once and the source names a result.
fn measured(cell: &str, owns: &impl Fn(&str) -> bool) -> bool {
    let mut fields = BTreeMap::new();
    for field in cell.split_whitespace() {
        let Some((name, value)) = field.split_once('=') else {
            return false;
        };
        if fields.insert(name, value).is_some() {
            return false;
        }
    }
    let [Some(source), Some(metric), Some(value), Some(unit), Some(repo), Some("completed")] =
        ["source", "metric", "value", "unit", "repo", "state"]
            .map(|name| fields.get(name).copied())
    else {
        return false;
    };
    fields.len() == 6
        && source.split_once(':').is_some_and(|(kind, reference)| {
            matches!(kind, "keeper" | "telemetry" | "ci" | "ledger") && identifier(reference)
        })
        && identifier(metric)
        && value.parse::<f64>().is_ok_and(f64::is_finite)
        && unit.split('/').count() <= 2
        && unit.split('/').all(identifier)
        && repo
            .split_once('/')
            .is_some_and(|(owner, name)| identifier(owner) && identifier(name) && owns(repo))
}

/// Refuse cause, size and time rulings unless a separate line or table cell cites a measurement.
fn ruling_refusal(text: &str, owns: impl Fn(&str) -> bool) -> Option<&'static str> {
    let lower = text.to_lowercase();
    if !["cause", "size", "time"]
        .iter()
        .any(|label| labelled(&lower, label))
    {
        return None;
    }
    let has_measurement = text.split(['\n', '|']).any(|cell| {
        let cell = cell.trim();
        cell.get(..9)
            .is_some_and(|label| label.eq_ignore_ascii_case("Measured:"))
            && measured(&cell[9..], &owns)
    });
    (!has_measurement).then_some(REFUSAL)
}

/// Read the proposal or decision file and check its measurements against the checkout and configured repositories.
pub(crate) fn run(path: &str) -> i32 {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("router ruling-row: {path}: {error}");
            return 1;
        }
    };
    let origin = github::command("git", &["remote", "get-url", "origin"])
        .and_then(|url| github::repository(&url))
        .ok();
    let configured = std::env::var("PLANGRAPH_OWN_REPOS").unwrap_or_default();
    let refusal = ruling_refusal(&text, |repo| {
        origin
            .iter()
            .map(String::as_str)
            .chain(configured.split(','))
            .any(|own| repo.eq_ignore_ascii_case(own.trim()))
    });
    match refusal {
        None => {
            println!("accept");
            0
        }
        Some(reason) => {
            println!("refuse: {reason}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_complete_citation_passes_for_our_repository() {
        let good = "source=ledger:row-1 metric=landings value=5.5 unit=jobs/hour repo=sample/project state=completed";
        let owns = |repo: &str| repo == "sample/project";
        assert_eq!(
            ruling_refusal(&format!("Cause: queue\nMeasured: {good}"), owns),
            None
        );
        assert_eq!(
            ruling_refusal(&format!("| D-1 | Time: late | Measured: {good} |"), owns),
            None
        );
        for invalid in [
            good.replace("sample/project", "outside/build"),
            good.replace("completed", "aborted"),
            good.replace("5.5", "NaN"),
            good.replace("jobs/hour", "jobs / hour"),
            format!("{good} repo=outside/build"),
            "ledger shows 5 jobs/hour".to_owned(),
        ] {
            assert_eq!(
                ruling_refusal(&format!("Size: small\nMeasured: {invalid}"), owns),
                Some(REFUSAL)
            );
        }
        assert_eq!(
            ruling_refusal(&format!("Cause: queue\nUnmeasured: {good}"), owns),
            Some(REFUSAL)
        );
        assert_eq!(ruling_refusal("Timeout: 4", owns), None);
    }

    #[test]
    fn ruling_row_requires_a_completed_measurement_from_our_repository() {
        let dir = tempfile::tempdir().unwrap();
        let row = dir.path().join("row.txt");
        let args = ["ruling-row".to_owned(), row.to_string_lossy().into_owned()];
        for (text, expected) in [
        ("| D-1 | demo | cause: queueing | router | observed elsewhere |", 2),
        ("size: 8 parts", 2),
        ("time: 20 minutes\nMeasured: source=telemetry:query-12 metric=wait value=20 unit=minutes repo=outside/build state=completed", 2),
        ("cause: queue\nMeasured: source=ci:run-1 metric=exit value=1 unit=count repo=sample/project state=aborted", 2),
        ("cause: queue\nMeasured: source=ledger:row-1 metric=landings value=5 unit=jobs/hour repo=sample/project state=completed repo=outside/build", 2),
    ] {
        std::fs::write(&row, text).unwrap();
        assert_eq!(crate::router_batch::run(&args), expected, "{text}");
    }
        std::fs::write(&row, "Decision: use the next ready lane.").unwrap();
        assert_eq!(crate::router_batch::run(&args), 0);
    }

    #[test]
    fn ruling_row_accepts_a_citation_of_a_configured_own_repository() {
        let dir = tempfile::tempdir().unwrap();
        let row = dir.path().join("row.txt");
        std::fs::write(&row, "cause: queue\nMeasured: source=ledger:row-1 metric=landings value=5 unit=jobs/hour repo=sample/configured state=completed").unwrap();
        let args = ["ruling-row".to_owned(), row.to_string_lossy().into_owned()];
        std::env::set_var("PLANGRAPH_OWN_REPOS", "other/x, Sample/Configured");
        let code = crate::router_batch::run(&args);
        std::env::remove_var("PLANGRAPH_OWN_REPOS");
        assert_eq!(code, 0);
    }
}
