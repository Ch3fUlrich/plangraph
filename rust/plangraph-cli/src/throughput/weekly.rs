//! Weekly aggregates over the landing database, Keeper CI journal and operator/run ledgers.
use super::{database_path, runs::Inputs, Env};
use crate::{
    feeder::{SlowKeeper, Transport},
    operator_turns::{self, Kind},
};
use chrono::{Datelike, Days, NaiveDate, Utc, Weekday};
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use std::{collections::BTreeMap, ops::Range, path::Path, time::Duration};

const USAGE: &str = "five-numbers REPO EVIDENCE_DIR [UNTIL_MONDAY_UTC]";
const LANDED: &str =
    "SELECT COUNT(*) FROM throughput_item_landing WHERE repo=?1 AND landed>=?2 AND landed<?3";
#[path = "weekly_ci.rs"]
mod ci;

/// Convert a UTC calendar date to a Unix timestamp.
fn midnight(date: NaiveDate) -> i64 {
    date.and_time(chrono::NaiveTime::MIN).and_utc().timestamp()
}

/// Read an explicit, nonnegative USD rate from the site environment.
fn rate(env: &Env, key: &str) -> Result<f64, String> {
    env.get(key)
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && (0.0..=1_000_000.0).contains(v))
        .ok_or_else(|| format!("{key} requires a nonnegative USD rate"))
}

/// Allocate the project's monthly subscription budget by the days in each UTC month.
fn prorate(start: NaiveDate, monthly: f64) -> f64 {
    start
        .iter_days()
        .take(7)
        .map(|day| {
            let first = day.with_day(1).unwrap();
            let next = first.checked_add_months(chrono::Months::new(1)).unwrap();
            monthly / (next - first).num_days() as f64
        })
        .sum()
}

/// Measure the elapsed time from the last part acceptance to merge for each journaled train.
fn merge_time(
    keeper: &dyn Transport,
    repo: &str,
    start: NaiveDate,
) -> Result<(Option<f64>, u64), String> {
    let mut merged = BTreeMap::new();
    for day in start.iter_days().take(7) {
        let page = keeper.call(
            "land",
            Some(json!({
                "action": "stage_day", "repo": repo, "start": midnight(day) * 1000,
            })),
        )?;
        for row in page["stages"]
            .as_array()
            .ok_or("Keeper day lacks stage rows")?
        {
            if row["stage"] == "merge" {
                let batch = row["batch_key"]
                    .as_str()
                    .ok_or("merge stage lacks batch key")?;
                let end = row["ended_at_ms"]
                    .as_i64()
                    .ok_or("merge stage lacks time")?;
                merged.insert(batch.to_owned(), end);
            }
        }
    }
    let mut samples = 0;
    let mut total = 0.0;
    for (batch, time) in merged {
        let page = keeper.call(
            "land",
            Some(json!({
                "action": "timeline", "repo": repo, "batch_key": batch,
            })),
        )?;
        if page["train"]["merge"].is_string() {
            let accepts = page["accepts"]
                .as_array()
                .ok_or("Keeper timeline lacks accepts")?;
            if let Some(accepted) = accepts
                .iter()
                .map(Value::as_i64)
                .collect::<Option<Vec<_>>>()
                .and_then(|times| times.into_iter().max())
            {
                if let Some(elapsed) = time.checked_sub(accepted).filter(|n| *n >= 0) {
                    samples += 1;
                    total += elapsed as f64 / 1000.0;
                }
            }
        }
    }
    Ok((ratio(total, samples), samples))
}

/// Count unique directly pinned human operator turns in the week.
fn operator_turn_count(data: &Path, window: &Range<i64>) -> Result<usize, String> {
    let turns = operator_turns::load(data).map_err(|problems| {
        problems
            .first()
            .map(ToString::to_string)
            .unwrap_or_else(|| "cannot read operator turns".into())
    })?;
    let turns = turns
        .iter()
        .filter(|turn| {
            turn.kind == Kind::Human
                && super::timestamp(&turn.utc_timestamp).is_ok_and(|at| window.contains(&at))
        })
        .map(|turn| turn.turn_ref())
        .collect::<std::collections::BTreeSet<_>>();
    Ok(turns.len())
}

/// Preserve undefined ratios as null and show their denominators.
fn ratio(numerator: f64, denominator: u64) -> Option<f64> {
    (denominator != 0).then(|| numerator / denominator as f64)
}

/// Calculate one complete week from the same sources used by the installed command.
fn report(
    db: &Connection,
    env: &Env,
    keeper: &dyn Transport,
    gh: &mut impl crate::ci_watch::github::Github,
    repo: &str,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Value, String> {
    let window = midnight(start)..midnight(end);
    let args = params![repo, window.start, window.end];
    let covered: u64 = db
        .query_row(
            "SELECT COUNT(*) FROM throughput_hourly WHERE repo=?1 AND bucket>=?2 AND bucket<?3
         AND bucket%3600=0 AND through>=bucket+3600",
            args,
            |row| row.get(0),
        )
        .map_err(|e| format!("throughput coverage: {e}"))?;
    if covered != 168 {
        return Err(format!(
            "throughput coverage: expected 168 UTC hours, found {covered}"
        ));
    }
    let items: u64 = db
        .query_row(LANDED, args, |row| row.get(0))
        .map_err(|e| e.to_string())?;
    let (merge_seconds, merge_samples) = merge_time(keeper, repo, start)?;
    let data = env
        .get("PLANGRAPH_WEEKLY_OPERATOR_DATA")
        .ok_or("PLANGRAPH_WEEKLY_OPERATOR_DATA missing")?;
    let turns = operator_turn_count(Path::new(data), &window)?;
    if env
        .get("PLANGRAPH_THROUGHPUT_RUNS")
        .is_none_or(|paths| paths.is_empty())
    {
        return Err("PLANGRAPH_THROUGHPUT_RUNS missing".into());
    }
    let project = env
        .get("PLANGRAPH_WEEKLY_KEEPER_PROJECT")
        .filter(|key| !key.is_empty())
        .ok_or("PLANGRAPH_WEEKLY_KEEPER_PROJECT missing")?;
    let (review, writer) = Inputs::load(env)?.weekly_seats(project, &window);
    let monthly = rate(env, "PLANGRAPH_WEEKLY_MONTHLY_USD")?;
    let per_minute = rate(env, "PLANGRAPH_WEEKLY_CI_USD_PER_MINUTE")?;
    let ci = ci::collect(gh, start, end)?;
    let subscriptions = prorate(start, monthly);
    let cost = subscriptions + ci.minutes as f64 * per_minute;
    Ok(json!({
        "schema": 1, "repo": repo, "since": start, "until": end, "landed_items": items,
        "metrics": {
            "cost_per_landed_item": {
                "query": "utc_calendar_subscription_proration_plus_tests_workflow_job_minutes_per_landing",
                "value": ratio(cost, items), "usd": cost, "subscription_usd": subscriptions,
                "ci_job_minutes": ci.minutes, "ci_usd_per_minute": per_minute,
            },
            "operator_turns_per_landed_item": {
                "query": "distinct_human_operator_turn_refs_per_landing",
                "value": ratio(turns as f64, items), "human_turns": turns,
            },
            "review_seat_share": {
                "query": "review_runs_over_review_and_implement_runs_started",
                "value": ratio(review as f64, review + writer), "review_runs": review, "implement_runs": writer,
            },
            "time_to_merge": {
                "query": "mean_keeper_train_last_part_accept_to_merge_seconds",
                "value": merge_seconds, "samples": merge_samples, "unit": "seconds",
            },
            "green_train_share": {
                "query": "first_tests_workflow_ci_gate_success_per_batch_branch_with_gate",
                "value": ratio(ci.trains_green as f64, ci.trains_seen), "green": ci.trains_green,
                "observed": ci.trains_seen,
            },
        },
        "landed_items_sql": LANDED,
    }))
}

/// Write the same report to weekly landing telemetry and the evidence directory.
fn publish(
    db: &Connection,
    evidence: &Path,
    repo: &str,
    end: NaiveDate,
    report: &Value,
) -> Result<(), String> {
    let document = serde_json::to_string_pretty(report).map_err(|e| e.to_string())?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS weekly_five_numbers (
        repo TEXT NOT NULL, week_until TEXT NOT NULL, report TEXT NOT NULL,
        PRIMARY KEY(repo,week_until));",
    )
    .map_err(|e| e.to_string())?;
    db.execute(
        "INSERT INTO weekly_five_numbers VALUES (?1,?2,?3)
        ON CONFLICT(repo,week_until) DO UPDATE SET report=excluded.report",
        params![repo, end.to_string(), document],
    )
    .map_err(|e| e.to_string())?;
    let path = evidence.join(repo).join(format!("{end}.json"));
    pg_worker_core::run::record_io::atomic_write_private(&path, format!("{document}\n").as_bytes())
        .map_err(|e| format!("cannot write weekly evidence: {e}"))
}

/// Collect the last complete Monday-to-Monday UTC week, or replay the week ending on a given Monday.
pub fn run(home: &Path, env: &Env, args: &[String]) -> i32 {
    match execute(home, env, args) {
        Ok(row) => {
            println!("{row}");
            0
        }
        Err(error) => {
            eprintln!("five-numbers: {error}");
            2
        }
    }
}

/// Validate the window and run the authenticated report.
fn execute(home: &Path, env: &Env, args: &[String]) -> Result<Value, String> {
    let [repo, evidence, dates @ ..] = args else {
        return Err(USAGE.into());
    };
    let today = Utc::now().date_naive();
    let this_monday = today - Days::new(today.weekday().num_days_from_monday().into());
    let end = match dates {
        [] => this_monday,
        [date] => NaiveDate::parse_from_str(date, "%Y-%m-%d").map_err(|_| USAGE)?,
        _ => return Err(USAGE.into()),
    };
    if end.weekday() != Weekday::Mon
        || end > this_monday
        || end.year() < 1970
        || repo.is_empty()
        || repo.split('/').count() != 2
        || !repo.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
    {
        return Err(USAGE.into());
    }
    let start = end - Days::new(7);
    let db_path = database_path(home, env);
    let db = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| format!("landing telemetry unavailable: {e}"))?;
    let _publication = pg_worker_core::lockfile::try_lock(&db_path.with_extension("weekly.lock"))
        .map_err(|e| format!("weekly report lock: {e}"))?
        .ok_or("weekly publication already running")?;
    db.busy_timeout(Duration::from_secs(30))
        .map_err(|e| e.to_string())?;
    let keeper = SlowKeeper {
        env,
        max_time_secs: 30,
    };
    let mut gh = crate::ci_watch::github::Gh { repo: repo.into() };
    let report = report(&db, env, &keeper, &mut gh, repo, start, end)?;
    publish(&db, Path::new(evidence), repo, end, &report)?;
    Ok(report)
}

#[cfg(test)]
#[path = "weekly_tests.rs"]
mod tests;
