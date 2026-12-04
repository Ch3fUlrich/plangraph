//! Offline comparison of two adjacent landing-train windows.
use chrono::{DateTime, NaiveDate};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::ops::Range;
use std::path::Path;

const DAY_MS: i64 = 86_400_000;

fn fact<'a, T: Deserialize<'a>>(row: &'a Value, field: &str) -> Result<T, String> {
    T::deserialize(&row[field]).map_err(|err| format!("{field}: {err}"))
}

fn commit<'a>(row: &'a Value, field: &str) -> Result<&'a str, String> {
    let head: &str = fact(row, field)?;
    if head.len() == 40
        && head
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Ok(head);
    }
    Err(format!("{field}: expected a full lowercase commit ID"))
}

#[derive(Clone, Copy)]
struct Attempt {
    run: NonZeroU64,
    number: NonZeroU64,
    train: Option<NonZeroU64>,
    start: i64,
    end: i64,
    red: bool,
}

fn attempts(rows: &[Value], repo: &str) -> Result<Vec<Attempt>, String> {
    let mut seen = BTreeMap::new();
    let mut attempts = Vec::new();
    for row in rows {
        let run = fact(row, "run_id")?;
        let number = fact(row, "attempt")?;
        let read = || -> Result<Attempt, String> {
            let (start, end) = (fact(row, "started_at_ms")?, fact(row, "ended_at_ms")?);
            if fact::<&str>(row, "repository")? != repo || end < start {
                return Err("repository mismatch or ended_at_ms precedes started_at_ms".into());
            }
            let (head, event, base) = (
                commit(row, "head")?,
                fact::<&str>(row, "event")?,
                fact::<&str>(row, "base_ref")?,
            );
            let _: &str = fact(row, "head_ref")?;
            let _: Vec<&str> = fact(row, "labels")?;
            let selected: bool = fact(row, "full_selected")?;
            let event_pr: Option<NonZeroU64> = fact(row, "event_pr")?;
            let train: Option<NonZeroU64> = fact(row, "full_train_pr")?;
            let registered = &row["registered_train"];
            if train.is_some()
                && !(event == "pull_request"
                    && base == "main"
                    && selected
                    && train == event_pr
                    && fact::<Option<NonZeroU64>>(registered, "train_pr")? == train
                    && fact::<&str>(registered, "repository")? == repo
                    && commit(registered, "head")? == head)
            {
                return Err("full_train_pr does not match the exact registered PR and head".into());
            }
            let red = match fact(row, "conclusion")? {
                "failure" | "timed_out" | "action_required" => true,
                "cancelled" | "success" | "skipped" | "neutral" | "stale" | "startup_failure" => {
                    false
                }
                value => return Err(format!("unrecognized conclusion {value}")),
            };
            Ok(Attempt {
                run,
                number,
                train,
                start,
                end,
                red,
            })
        };
        if let Some(previous) = seen.insert((run, number), row) {
            if previous != row {
                return Err(format!("conflicting run {run} attempt {number}"));
            }
        } else {
            attempts.push(read().map_err(|err| format!("run {run} attempt {number}: {err}"))?);
        }
    }
    attempts.sort_by_key(|a| (a.run, a.number));
    Ok(attempts)
}

#[derive(Deserialize)]
struct IncludedPart<'a> {
    batch_pr: NonZeroU64,
    #[serde(borrow)]
    item_keys: Vec<&'a str>,
}

type Landings<'a> = Vec<(i64, Vec<IncludedPart<'a>>)>;

fn landings(rows: &[Value]) -> Result<Landings<'_>, String> {
    let mut seen = BTreeMap::new();
    let mut landed = Vec::new();
    for row in rows {
        let pr: NonZeroU64 = fact(row, "train_pr")?;
        let merge = commit(row, "merge_sha")?;
        if let Some(previous) = seen.insert((pr, merge), row) {
            if previous != row {
                return Err(format!("conflicting landing #{pr} at {merge}"));
            }
            continue;
        }
        commit(row, "head")?;
        let parts: Vec<IncludedPart<'_>> = fact(row, "included_parts")?;
        if parts.iter().flat_map(|part| &part.item_keys).any(|key| {
            !key.split_once(':')
                .is_some_and(|(project, item)| !project.is_empty() && !item.is_empty())
                || key.chars().any(char::is_whitespace)
        }) {
            return Err(format!("landing #{pr}: item_keys must be qualified"));
        }
        landed.push((fact(row, "landed_at_ms")?, parts));
    }
    Ok(landed)
}

#[derive(Debug, PartialEq, Eq)]
struct Numbers {
    batches: usize,
    items: usize,
    attempts: usize,
    red_trains: [usize; 3],
}

impl Numbers {
    fn attempts_per_batch(&self) -> Option<f64> {
        (self.batches > 0).then(|| self.attempts as f64 / self.batches as f64)
    }
}

fn measure(window: Range<i64>, attempts: &[Attempt], landings: &Landings<'_>) -> Numbers {
    let parts = landings
        .iter()
        .filter(|(stamp, _)| window.contains(stamp))
        .flat_map(|(_, parts)| parts);
    let batches = parts
        .clone()
        .map(|part| part.batch_pr)
        .collect::<BTreeSet<_>>()
        .len();
    let items = parts
        .flat_map(|part| &part.item_keys)
        .collect::<BTreeSet<_>>()
        .len();
    let count = attempts.iter().filter(|a| window.contains(&a.end)).count();
    let red_trains = std::array::from_fn(|day| {
        let start = window.start + day as i64 * DAY_MS;
        attempts
            .iter()
            .filter(|a| a.red && (start..start + DAY_MS).contains(&a.end))
            .filter_map(|a| a.train)
            .collect::<BTreeSet<_>>()
            .len()
    });
    Numbers {
        batches,
        items,
        attempts: count,
        red_trains,
    }
}

const WINDOW_MS: i64 = 3 * DAY_MS;

struct Comparison {
    end: i64,
    baseline: Numbers,
    trial: Numbers,
    overlap: Option<String>,
}

fn compare(end: i64, attempts: &[Attempt], landings: &Landings<'_>) -> Comparison {
    let trial_start = end - WINDOW_MS;
    Comparison {
        end,
        baseline: measure(trial_start - WINDOW_MS..trial_start, attempts, landings),
        trial: measure(trial_start..end, attempts, landings),
        overlap: overlap(trial_start..end, attempts),
    }
}

fn render(comparison: &Comparison) -> Vec<String> {
    let mut lines = Vec::new();
    for (label, days_back, numbers) in [
        ("baseline", 6, &comparison.baseline),
        ("trial", 3, &comparison.trial),
    ] {
        let Numbers {
            batches,
            items,
            attempts,
            red_trains,
        } = numbers;
        let ratio = numbers
            .attempts_per_batch()
            .map_or_else(|| "unavailable".into(), |n| format!("{n:.2}"));
        lines.push(format!(
            "{label}: {batches} batches ({:.3}/h), {items} items ({:.3}/h), {attempts} test attempts, {ratio} attempts per landed batch",
            *batches as f64 / 72.0, *items as f64 / 72.0
        ));
        for (day, red) in red_trains.iter().enumerate() {
            let start = comparison.end - (days_back - day as i64) * DAY_MS;
            let date = DateTime::from_timestamp_millis(start)
                .expect("window starts at a valid UTC midnight")
                .date_naive();
            lines.push(format!("{date}: {red} red trains"));
        }
    }
    let overlap = comparison.overlap.as_deref().unwrap_or("none");
    lines.push(format!("trial overlap: {overlap}"));
    lines
}

fn overlap(trial: Range<i64>, attempts: &[Attempt]) -> Option<String> {
    let bound: Vec<_> = attempts
        .iter()
        .filter(|a| a.train.is_some() && a.start < trial.end && a.end > trial.start)
        .collect();
    let mut first = None;
    for (i, a) in bound.iter().enumerate() {
        for b in &bound[i + 1..] {
            let start = a.start.max(b.start).max(trial.start);
            let end = a.end.min(b.end).min(trial.end);
            if a.train != b.train && start < end {
                let order = (start, end, a.run, a.number, b.run, b.number);
                if first.as_ref().is_none_or(|(best, _, _)| order < *best) {
                    first = Some((order, a, b));
                }
            }
        }
    }
    let ((start, end, ..), a, b) = first?;
    let identity = |a: &Attempt| {
        format!(
            "train PR #{} run {} attempt {}",
            a.train.unwrap(),
            a.run,
            a.number
        )
    };
    Some(format!(
        "[{start}, {end}) ms between {} and {}",
        identity(a),
        identity(b)
    ))
}

pub(super) fn report(date: &str, path: &Path) -> Result<Vec<String>, String> {
    let date = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .ok()
        .filter(|d| d.to_string() == date && date.len() == 10)
        .ok_or("--experiment-end must be YYYY-MM-DD")?;
    let end = date
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp_millis();
    let read = || -> Result<Vec<String>, String> {
        let file = std::fs::File::open(path).map_err(|err| err.to_string())?;
        let capture: Value = serde_json::from_reader(std::io::BufReader::new(file))
            .map_err(|err| err.to_string())?;
        let repo: &str = fact(&capture, "repository")?;
        if !repo.split_once('/').is_some_and(|(owner, name)| {
            [owner, name].iter().all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            })
        }) {
            return Err("repository must be OWNER/REPO".into());
        }
        if fact::<i64>(&capture, "coverage_start_ms")? > end - 2 * WINDOW_MS
            || fact::<i64>(&capture, "coverage_end_ms")? < end
        {
            return Err("coverage_start_ms and coverage_end_ms must cover both windows".into());
        }
        let attempts = attempts(
            capture["ci_attempts"]
                .as_array()
                .ok_or("ci_attempts must be an array")?,
            repo,
        )?;
        let landings = landings(
            capture["landings"]
                .as_array()
                .ok_or("landings must be an array")?,
        )?;
        Ok(render(&compare(end, &attempts, &landings)))
    };
    read().map_err(|err| format!("{}: {err}", path.display()))
}

#[cfg(test)]
#[path = "experiment_tests.rs"]
mod tests;
