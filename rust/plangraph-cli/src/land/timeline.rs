//! The stage timeline of a batch or train from writer done to merge, and the report that names the
//! bottleneck stage per train and over the last N trains. The ledger is append-only JSON lines keyed by
//! subject (batch or train) and head; the keeper table is a separate step (see docs/landing-train.md).
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

/// One stage run: start, end (epoch seconds), host and result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stage {
    pub subject: String,
    pub head: String,
    /// `fast_checks`, `push_gate:<stage>`, `ci:<job>`, `review`, `go_request`, `merge`, `host_sync`.
    pub stage: String,
    pub host: String,
    pub start: i64,
    pub end: i64,
    pub result: String,
}

impl Stage {
    pub fn secs(&self) -> i64 {
        (self.end - self.start).max(0)
    }
}

pub fn append(path: &Path, stage: &Stage) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    let mut line = serde_json::to_vec(stage).map_err(|e| e.to_string())?;
    line.push(b'\n');
    f.write_all(&line).map_err(|e| e.to_string())
}

pub fn load(path: &Path) -> Result<Vec<Stage>, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).map_err(|e| format!("invalid stage row: {e}")))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e.to_string()),
    }
}

fn epoch(v: &Value, field: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(v[field].as_str()?)
        .ok()
        .map(|t| t.timestamp())
}

/// One CI stage per job of a run, from GitHub's job list (`started_at`, `completed_at`, runner).
pub fn ci_stages(subject: &str, head: &str, jobs: &[Value]) -> Vec<Stage> {
    jobs.iter()
        .filter_map(|j| {
            Some(Stage {
                subject: subject.into(),
                head: head.into(),
                stage: format!("ci:{}", j["name"].as_str()?),
                host: j["runner_name"].as_str().unwrap_or("github").into(),
                start: epoch(j, "started_at")?,
                end: epoch(j, "completed_at")?,
                result: j["conclusion"].as_str().unwrap_or("unknown").into(),
            })
        })
        .collect()
}

/// The critical path: from the stage that ended last, walk back through the latest-ending stage that
/// finished before the current one started. Overlapping (parallel) stages are not on the path twice.
pub fn critical_path(stages: &[Stage]) -> Vec<Stage> {
    let mut path: Vec<Stage> = Vec::new();
    let Some(mut cur) = stages.iter().max_by_key(|s| (s.end, s.start)).cloned() else {
        return path;
    };
    loop {
        path.push(cur.clone());
        match stages
            .iter()
            .filter(|s| s.end <= cur.start && !path.contains(s))
            .max_by_key(|s| (s.end, s.start))
        {
            Some(prev) => cur = prev.clone(),
            None => break,
        }
    }
    path.reverse();
    path
}

#[derive(Debug, PartialEq, Eq)]
pub struct TrainReport {
    pub subject: String,
    /// Writer done to merge, wall clock.
    pub wall_secs: i64,
    pub critical_path: Vec<String>,
    /// The longest stage on the critical path, with its seconds.
    pub bottleneck: (String, i64),
    /// Time on the critical path spent between stages (waiting for a person or a queue).
    pub idle_secs: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    pub trains: Vec<TrainReport>,
    /// Critical-path seconds per stage name over the last N trains, largest first.
    pub top_stages: Vec<(String, i64)>,
}

/// Stage name without its job suffix is kept whole: `ci:rust` and `ci:browser` are different stages.
pub fn report(stages: &[Stage], last_n: usize) -> Report {
    let mut by: BTreeMap<&str, Vec<Stage>> = BTreeMap::new();
    for s in stages {
        by.entry(s.subject.as_str()).or_default().push(s.clone());
    }
    let mut order: Vec<(&str, i64)> = by
        .iter()
        .map(|(k, v)| (*k, v.iter().map(|s| s.end).max().unwrap_or(0)))
        .collect();
    order.sort_by_key(|(_, end)| std::cmp::Reverse(*end));
    order.truncate(last_n);
    let mut trains = Vec::new();
    let mut totals: BTreeMap<String, i64> = BTreeMap::new();
    for (subject, _) in order {
        let all = &by[subject];
        let path = critical_path(all);
        let busy: i64 = path.iter().map(Stage::secs).sum();
        let first = all.iter().map(|s| s.start).min().unwrap_or(0);
        let last = all.iter().map(|s| s.end).max().unwrap_or(0);
        let slowest = path.iter().max_by_key(|s| s.secs());
        for s in &path {
            *totals.entry(s.stage.clone()).or_insert(0) += s.secs();
        }
        trains.push(TrainReport {
            subject: subject.to_owned(),
            wall_secs: last - first,
            critical_path: path.iter().map(|s| s.stage.clone()).collect(),
            bottleneck: slowest.map_or((String::new(), 0), |s| (s.stage.clone(), s.secs())),
            idle_secs: (last - first - busy).max(0),
        });
    }
    let mut top_stages: Vec<(String, i64)> = totals.into_iter().collect();
    top_stages.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    Report { trains, top_stages }
}

/// The lines `land-timeline report` prints.
pub fn render(r: &Report) -> Vec<String> {
    let mut out = Vec::new();
    for t in &r.trains {
        out.push(format!(
            "{}: {}s from writer done to merge, bottleneck {} {}s, idle {}s, path {}",
            t.subject,
            t.wall_secs,
            t.bottleneck.0,
            t.bottleneck.1,
            t.idle_secs,
            t.critical_path.join(" > ")
        ));
    }
    if let Some((name, secs)) = r.top_stages.first() {
        out.push(format!(
            "slowest stage over {} trains: {name} {secs}s",
            r.trains.len()
        ));
    }
    out
}

const USAGE: &str = "usage:\n  plangraph land-timeline record --subject S --head H --stage NAME --host HOST --start EPOCH --end EPOCH --result R\n  plangraph land-timeline report [--last N]\n  plangraph land-timeline report --experiment-end YYYY-MM-DD --facts FILE";

pub fn run(home: &Path, args: &[String]) -> i32 {
    let ledger = home.join(".local/state/plangraph/land-timeline.jsonl");
    let Some((cmd, rest)) = args.split_first() else {
        eprintln!("{USAGE}");
        return 2;
    };
    let mut flags: BTreeMap<&str, &str> = BTreeMap::new();
    let mut it = rest.iter();
    while let Some(k) = it.next() {
        match (k.strip_prefix("--"), it.next()) {
            (Some(k), Some(v)) => {
                if cmd == "report"
                    && matches!(k, "experiment-end" | "facts")
                    && (v.starts_with("--") || flags.contains_key(k))
                {
                    eprintln!("invalid or duplicate --{k} for {cmd}");
                    return 2;
                }
                flags.insert(k, v);
            }
            _ => {
                eprintln!("{USAGE}");
                return 2;
            }
        }
    }
    let result = match cmd.as_str() {
        "record" => (|| {
            let get = |k: &str| {
                flags
                    .get(k)
                    .map(|v| v.to_string())
                    .ok_or_else(|| format!("missing --{k}"))
            };
            let num = |k: &str| {
                get(k)?
                    .parse::<i64>()
                    .map_err(|_| format!("--{k} must be epoch seconds"))
            };
            append(
                &ledger,
                &Stage {
                    subject: get("subject")?,
                    head: get("head")?,
                    stage: get("stage")?,
                    host: get("host")?,
                    start: num("start")?,
                    end: num("end")?,
                    result: get("result")?,
                },
            )
        })()
        .map(|_| vec![]),
        "report" if flags.contains_key("experiment-end") || flags.contains_key("facts") => {
            match (
                flags.get("experiment-end"),
                flags.get("facts"),
                flags.get("last"),
            ) {
                (_, _, Some(_)) => Err("--last cannot be used with experiment flags".into()),
                (Some(date), Some(facts), None) => experiment::report(date, Path::new(facts)),
                _ => Err("experiment report requires --experiment-end and --facts".into()),
            }
        }
        "report" => load(&ledger).and_then(|s| {
            let n = flags.get("last").map_or(Ok(10), |v| {
                v.parse::<usize>()
                    .map_err(|_| "--last must be a number".to_owned())
            })?;
            Ok(render(&report(&s, n)))
        }),
        _ => Err(USAGE.to_owned()),
    };
    match result {
        Ok(lines) => {
            lines.iter().for_each(|l| println!("{l}"));
            0
        }
        Err(e) => {
            eprintln!("{e}");
            2
        }
    }
}

mod experiment {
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
                    return Err(
                        "full_train_pr does not match the exact registered PR and head".into(),
                    );
                }
                let red = match fact(row, "conclusion")? {
                    "failure" | "timed_out" | "action_required" => true,
                    "cancelled" | "success" | "skipped" | "neutral" | "stale"
                    | "startup_failure" => false,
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
    mod tests {
        use super::*;

        #[test]
        fn the_three_numbers_are_measured_per_window_and_compared_with_the_window_before() {
            let end = 2 * WINDOW_MS;
            let trial = WINDOW_MS;
            let attempt = |run, ended_at| Attempt {
                run: NonZeroU64::new(run).unwrap(),
                number: NonZeroU64::MIN,
                train: Some(NonZeroU64::MIN),
                start: ended_at - 10,
                end: ended_at,
                red: true,
            };
            let part = |batch, item_keys| IncludedPart {
                batch_pr: NonZeroU64::new(batch).unwrap(),
                item_keys,
            };
            let attempts = [
                attempt(1, trial - 1),
                attempt(2, trial),
                attempt(3, trial + 3),
                attempt(4, end),
            ];
            let landings = vec![
                (trial - 1, vec![part(1, vec!["fixture:old"])]),
                (
                    trial,
                    vec![
                        part(2, vec!["fixture:x", "fixture:y"]),
                        part(3, vec!["fixture:x"]),
                    ],
                ),
            ];
            let comparison = compare(end, &attempts, &landings);
            assert_eq!(
                comparison.baseline,
                Numbers {
                    batches: 1,
                    items: 1,
                    attempts: 1,
                    red_trains: [0, 0, 1]
                }
            );
            assert_eq!(
                comparison.trial,
                Numbers {
                    batches: 2,
                    items: 2,
                    attempts: 2,
                    red_trains: [1, 0, 0]
                }
            );
            assert_eq!(comparison.trial.attempts_per_batch(), Some(1.0));
            assert_eq!(comparison.overlap, None);
        }

        #[test]
        fn an_empty_capture_reports_unavailable_ratio_and_no_overlap() {
            let comparison = compare(2 * WINDOW_MS, &[], &vec![]);
            assert_eq!(
                comparison.baseline,
                Numbers {
                    batches: 0,
                    items: 0,
                    attempts: 0,
                    red_trains: [0; 3]
                }
            );
            assert_eq!(comparison.baseline, comparison.trial);
            assert_eq!(comparison.trial.attempts_per_batch(), None);
            let lines = render(&comparison);
            assert!(lines[0].contains("unavailable attempts per landed batch"));
            assert_eq!(lines.last().unwrap(), "trial overlap: none");
        }
    }
}
