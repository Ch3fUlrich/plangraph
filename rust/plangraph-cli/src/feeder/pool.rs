//! `plangraph quota pool`: the per-window readout of one provider pool from quota snapshots.
use super::adapters::{quota_snapshot_history, Env};
use super::quota::{
    field, observed, pool_identity, remaining_percent, stamp_ns, window, STAMP_MAX_NS,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const NANOS: f64 = 1e9;
/// A reading older than this is not a current observation (hourly store default: 3 hours).
const MAX_AGE_S: i64 = 10_800;
const PACE_SAMPLE_S: i64 = 600;

/// Keeper items in review that have no live review run holding their keys.
pub(super) fn ready_reviews(snapshot: &Value, runs: &[super::Run]) -> usize {
    snapshot["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["state"] == "in_review")
        .filter_map(|item| item["key"].as_str())
        .filter(|key| {
            !runs
                .iter()
                .any(|run| run.role == "review" && run.active() && run.holds(key))
        })
        .collect::<BTreeSet<_>>()
        .len()
}

/// Summarize the current pool pace and the places the same feeder tick admitted.
fn pace_sample(
    windows: &[Value],
    runs: &[super::Run],
    ready: usize,
    started: u64,
    now: i64,
) -> Value {
    let below_pace = windows
        .iter()
        .filter(|window| {
            window["used_pct"]
                .as_f64()
                .zip(window["pace_pct"].as_f64())
                .is_some_and(|(used, pace)| used < pace * 0.7)
        })
        .filter_map(|window| window["window"].as_str())
        .collect::<Vec<_>>();
    let mut live = BTreeMap::<_, u64>::new();
    let mut waiting = BTreeMap::<_, u64>::new();
    for run in runs.iter().filter(|run| !run.leg_id.is_empty()) {
        match run.status.as_str() {
            "running" => *live.entry(&run.leg_id).or_default() += 1,
            "waiting" | "queued" => *waiting.entry(&run.leg_id).or_default() += 1,
            _ => {}
        }
    }
    let alert = (ready > 0 && !below_pace.is_empty())
        .then(|| serde_json::json!({"windows":below_pace, "startable_runs":started}));
    let summaries = windows
        .iter()
        .map(|window| {
            serde_json::json!({
                "window":window["window"], "used_pct":window["used_pct"],
                "pace_pct":window["pace_pct"], "observed_at":window["observed_at"],
                "reset_at":window["reset_at"], "coverage":window["coverage"],
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({"at":now, "windows": summaries, "ready_items":ready,
        "running_by_leg":live, "waiting_by_leg":waiting, "alert":alert})
}

/// Publish one durable pace observation per host per ten minutes.
pub(super) fn record_pace(
    state: &Path,
    windows: &[Value],
    runs: &[super::Run],
    ready: impl FnOnce() -> usize,
    started: u64,
    now: i64,
) -> std::io::Result<Option<Value>> {
    if windows.is_empty() {
        return Ok(None);
    }
    let path = state.join("codex-pool.json");
    let previous = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    if previous
        .as_ref()
        .and_then(|row| row["at"].as_i64())
        .is_some_and(|at| (0..PACE_SAMPLE_S).contains(&now.saturating_sub(at)))
    {
        return Ok(None);
    }
    let sample = pace_sample(windows, runs, ready(), started, now);
    let mut stored = serde_json::to_vec(&sample)?;
    stored.push(b'\n');
    pg_worker_core::run::record_io::atomic_write_private(&path, &stored)?;
    Ok(Some(sample))
}

/// Seconds a quota window lasts, from its key (`daily`, `weekly`, `5h`, `7d`); `None` when unknown.
fn window_seconds(key: &str) -> Option<i64> {
    match key {
        "day" | "daily" => return Some(86_400),
        "week" | "weekly" => return Some(604_800),
        _ => {}
    }
    let (n, unit) = match key.strip_suffix('h') {
        Some(n) => (n, 3_600),
        None => (key.strip_suffix('d')?, 86_400),
    };
    // A key such as 9223372036854775807h is no window length: checked, never an overflow.
    n.parse::<i64>().ok().filter(|n| *n > 0)?.checked_mul(unit)
}
fn seconds(ns: i128) -> f64 {
    ns as f64 / NANOS
}
/// A whole number stays an integer in the JSON output, a fraction stays a float.
fn num(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 9e15 {
        Value::from(x as i64)
    } else {
        Value::from(x)
    }
}
fn mean(values: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, n) = values.fold((0.0, 0usize), |(s, n), v| (s + v, n + 1));
    (n > 0).then(|| sum / n as f64)
}
/// An observed account whose newest row is fresh, valid and inside its window (nanoseconds).
struct Contributor<'a> {
    account: &'a str,
    used: f64,
    at: i128,
    reset: i128,
}
#[derive(Default)]
struct WindowSeen<'a> {
    observed: usize,
    unidentified: usize,
    cohort: Vec<Contributor<'a>>,
}

/// One sample per window the `target` pool has rows for. The newest row of each canonical
/// (provider, account, window) wins first (`codex:a` and `codex` with `connection_id=a` are one
/// account); only then are age, usage, reset and window start checked, so an invalid newest row
/// never lets an older one speak for the account. `used_pct` and `pace_pct` average the same
/// cohort: the observed accounts whose newest row is fresh, valid, inside its window and made
/// after that window began. Each account's pace is its own elapsed fraction at its own
/// observation time. The snapshot source has no account roster, so `coverage.full_pool` stays
/// "unknown" and the averages describe the cohort only. Rows with no account identity are
/// counted apart and never averaged. `now_ns`, observations and resets share one integer nanosecond clock.
pub(crate) fn pool_use_samples(
    rows: &Value,
    target: &str,
    now_ns: i128,
    max_age: i64,
) -> Vec<Value> {
    let mut latest: BTreeMap<(&str, &str), (Option<i128>, &Value)> = BTreeMap::new();
    for r in rows.as_array().into_iter().flatten() {
        let Some((provider, account)) = pool_identity(r) else {
            continue;
        };
        let Some(w) = window(r) else { continue };
        if provider != target {
            continue;
        }
        let at = observed(r).and_then(stamp_ns);
        let entry = latest.entry((w, account)).or_insert((at, r));
        if at.is_some() && at >= entry.0 {
            *entry = (at, r);
        }
    }
    let mut windows: BTreeMap<&str, WindowSeen> = BTreeMap::new();
    for ((w, account), (at, row)) in latest {
        let seen = windows.entry(w).or_default();
        if account.is_empty() {
            seen.unidentified += 1;
            continue;
        }
        seen.observed += 1;
        let used = remaining_percent(row).map(|left| 100.0 - left);
        let reset = field(row, &["next_reset_at", "nextResetAt", "resetAt"]).and_then(stamp_ns);
        let length_ns = window_seconds(w).map(|l| l as i128 * NANOS as i128);
        if let (Some(at), Some(used), Some(reset)) = (at, used, reset) {
            // Ranked above by every parseable instant; only a reportable one is a reading.
            let reportable =
                (0..=STAMP_MAX_NS).contains(&at) && (0..=STAMP_MAX_NS).contains(&reset);
            let begun = length_ns.is_none_or(|l| at >= reset - l);
            if reportable
                && at <= now_ns
                && now_ns - at <= max_age as i128 * NANOS as i128
                && reset > now_ns
                && begun
            {
                seen.cohort.push(Contributor {
                    account,
                    used,
                    at,
                    reset,
                });
            }
        }
    }
    windows
        .into_iter()
        .map(|(w, seen)| {
            let length = window_seconds(w).map(|l| l as f64);
            let elapsed = |c: &Contributor| {
                length
                    .map(|l| ((seconds(c.at) - (seconds(c.reset) - l)) / l).clamp(0.0, 1.0) * 100.0)
            };
            let reset = seen.cohort.iter().map(|c| c.reset).min().map(seconds);
            let newest = seen.cohort.iter().map(|c| c.at).max();
            let accounts: Vec<Value> = seen
                .cohort
                .iter()
                .map(|c| {
                    serde_json::json!({"account":c.account,"used_pct":c.used,
                        "observed_at":num(seconds(c.at)),"observed_at_ns":c.at as i64,
                        "reset_at":num(seconds(c.reset)),"reset_at_ns":c.reset as i64,
                        "elapsed_pct":elapsed(c)})
                })
                .collect();
            serde_json::json!({"pool":target,"window":w,"now":num(seconds(now_ns)),
                "used_pct":mean(seen.cohort.iter().map(|c| c.used)),
                "pace_pct":mean(seen.cohort.iter().filter_map(elapsed)),
                "observed_at":newest.map(|at| num(seconds(at))),"observed_at_ns":newest.map(|at| at as i64),
                "reset_at":reset.map(num),
                "window_start":reset.zip(length).map(|(r, l)| num(r - l)),
                "accounts":accounts,
                "coverage":{"observed_accounts":seen.observed,"usable_accounts":seen.cohort.len(),
                    "unidentified":seen.unidentified,"full_pool":"unknown"}})
        })
        .collect()
}
/// The `plangraph quota pool` document: samples per window, or an explicit unknown status.
fn pool_report(rows: Option<&Value>, target: &str, now_ns: i128, max_age: i64) -> Value {
    let windows = rows.map_or_else(Vec::new, |r| pool_use_samples(r, target, now_ns, max_age));
    let usable = windows
        .iter()
        .any(|w| w["coverage"]["usable_accounts"].as_u64().unwrap_or(0) > 0);
    let reason = match (rows.is_some(), windows.is_empty(), usable) {
        (false, ..) => Some("snapshots unreadable"),
        (_, true, _) => Some("no identifiable windows"),
        (_, _, false) => Some("no usable observations"),
        _ => None,
    };
    serde_json::json!({"pool":target,"status":if usable {"ok"} else {"unknown"},"reason":reason,
        "windows":windows})
}
/// `plangraph quota pool [--db PATH]`: print the pool-use document of the codex pool as JSON.
pub(super) fn run_pool(env: &Env, args: &[String]) -> i32 {
    let mut effective = env.clone();
    match args {
        [] => {}
        [flag, path] if flag == "--db" && !path.is_empty() => {
            effective.insert("QUOTA_SNAPSHOT_DB".into(), path.clone());
        }
        _ => {
            eprintln!("usage: plangraph quota pool [--db PATH]");
            return 2;
        }
    }
    let rows = std::env::current_dir()
        .ok()
        .and_then(|repo| quota_snapshot_history(&effective, &repo).ok());
    let now_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as i128);
    println!("{}", pool_report(rows.as_ref(), "codex", now_ns, MAX_AGE_S));
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn secs(s: f64) -> i128 {
        (s * 1e9).round() as i128
    }
    #[test]
    fn underused_pool_reports_the_places_admitted_by_the_tick() {
        let windows = vec![json!({"window":"5h","used_pct":20,"pace_pct":60,"reset_at":20000})];
        let state = tempfile::tempdir().unwrap();
        let sample = record_pace(state.path(), &windows, &[], || 5, 2, 10000)
            .unwrap()
            .unwrap();
        assert_eq!(
            sample["alert"],
            json!({"windows":["5h"],"startable_runs":2})
        );
        assert!(
            record_pace(state.path(), &windows, &[], || panic!("not due"), 2, 10599)
                .unwrap()
                .is_none()
        );
        let sample = record_pace(state.path(), &windows, &[], || 0, 0, 10600)
            .unwrap()
            .unwrap();
        assert!(sample["alert"].is_null());
    }

    #[test]
    fn ready_reviews_alert_even_without_a_writer_start() {
        let windows = vec![json!({"window":"5h","used_pct":20,"pace_pct":60})];
        let state = tempfile::tempdir().unwrap();
        let snapshot = json!({"items":[
            {"key":"demo:A","state":"in_review"},
            {"key":"demo:B","state":"in_review"},
            {"key":"demo:C","state":"in_review"},
            {"key":"demo:D","state":"in_review"},
            {"key":"demo:E","state":"in_review"},
            {"key":"demo:SEATED","state":"in_review"},
            {"key":"demo:CLOSED","state":"done"}
        ]});
        let runs = [super::super::Run {
            role: "review".into(),
            status: "running".into(),
            item_key: "demo:SEATED".into(),
            ..Default::default()
        }];
        let sample = record_pace(
            state.path(),
            &windows,
            &runs,
            || ready_reviews(&snapshot, &runs),
            0,
            10000,
        )
        .unwrap()
        .unwrap();
        assert_eq!(sample["ready_items"], 5);
        assert_eq!(
            sample["alert"],
            json!({"windows":["5h"],"startable_runs":0})
        );
    }
    #[test]
    fn pool_use_samples_are_per_window_with_earliest_reset_and_mean_use() {
        let now = 1_800_000_000_i64;
        let row = |a: &str, w: &str, left: i64, reset: i64| {
            json!({"provider":format!("codex:{a}"),
            "window_key":w,"created_at":now - 60,"remaining_percentage":left,"next_reset_at":reset})
        };
        let rows = json!([
            row("a", "weekly", 80, now + 3 * 86_400),
            row("b", "weekly", 60, now + 2 * 86_400),
            row("a", "5h", 100, now + 3_600),
            row("a", "odd", 10, now + 3_600),
            row("a", "daily", 10, now - 5),
            json!({"provider":"claude","window_key":"weekly","created_at":now - 60,
                "remaining_percentage":1,"next_reset_at":now + 100}),
        ]);
        let got = pool_use_samples(&rows, "codex", secs(now as f64), 10_800);
        let by = |w: &str| got.iter().find(|s| s["window"] == w).cloned();
        let weekly = by("weekly").unwrap();
        assert_eq!(weekly["used_pct"], 30.0);
        assert_eq!(weekly["reset_at"], now + 2 * 86_400);
        assert_eq!(weekly["window_start"], now + 2 * 86_400 - 604_800);
        assert_eq!(by("5h").unwrap()["used_pct"], 0.0);
        // A window of unknown length keeps its usage and has no pace; an ended window has no usage.
        let odd = by("odd").unwrap();
        assert_eq!(
            (odd["used_pct"].as_f64(), odd["pace_pct"].is_null()),
            (Some(90.0), true)
        );
        assert!(by("daily").unwrap()["used_pct"].is_null() && got.len() == 4);
        // Nothing fresh: every window is still listed, with unknown usage and zero usable accounts.
        let stale = pool_use_samples(&rows, "codex", secs((now + 20_000) as f64), 10_800);
        assert!(stale.iter().all(|s| s["used_pct"].is_null()
            && s["coverage"]["usable_accounts"] == 0
            && s["coverage"]["observed_accounts"].as_u64() > Some(0)));
        // An expired 100 %-used account never lifts the sample of the account still in its window.
        let mixed = json!([
            row("a", "weekly", 0, now - 5),
            row("b", "weekly", 80, now + 86_400)
        ]);
        assert_eq!(
            pool_use_samples(&mixed, "codex", secs(now as f64), 10_800)[0]["used_pct"],
            20.0
        );
    }
    #[test]
    fn newest_row_wins_before_validity_and_anonymous_rows_never_average() {
        let now = 1_800_000_000_i64;
        let rows = json!([
            {"provider":"codex:a","window_key":"weekly","created_at":now - 120,"remaining_percentage":50,"next_reset_at":now + 100},
            {"provider":"codex","connection_id":"a","window_key":"weekly","created_at":now - 60,"remaining_percentage":"bad","next_reset_at":now + 100},
            {"provider":"codex","window_key":"weekly","created_at":now - 60,"remaining_percentage":0,"next_reset_at":now + 100},
        ]);
        let w = &pool_use_samples(&rows, "codex", secs(now as f64), 10_800)[0];
        assert!(w["used_pct"].is_null() && w["accounts"] == json!([]));
        assert_eq!(
            w["coverage"],
            json!({"observed_accounts":1,"usable_accounts":0,"unidentified":1,"full_pool":"unknown"})
        );
    }
    #[test]
    fn an_absurd_window_key_has_no_length_and_cannot_overflow() {
        for key in [
            "9223372036854775807h",
            "9223372036854775807d",
            "99999999999999999999h",
        ] {
            assert_eq!(window_seconds(key), None, "{key}");
        }
        assert_eq!(window_seconds("5h"), Some(18_000));
        let now = 1_800_000_000_i64;
        let rows = json!([{"provider":"codex:a","window_key":"9223372036854775807h",
            "created_at":now - 60,"remaining_percentage":70,"next_reset_at":now + 3_600}]);
        let w = &pool_use_samples(&rows, "codex", secs(now as f64), 10_800)[0];
        assert_eq!(
            (w["used_pct"].as_f64(), w["pace_pct"].is_null()),
            (Some(30.0), true)
        );
    }
    #[test]
    fn an_empty_connection_id_keeps_the_provider_suffix_identity() {
        let now = 1_800_000_000_i64;
        let rows = json!([{"provider":"codex:a","connection_id":"","window_key":"weekly",
            "created_at":now - 60,"remaining_percentage":70,"next_reset_at":now + 86_400}]);
        let w = &pool_use_samples(&rows, "codex", secs(now as f64), 10_800)[0];
        assert_eq!(w["accounts"][0]["account"], "a");
        assert_eq!(w["coverage"]["unidentified"], 0);
    }
    #[test]
    fn the_clock_keeps_the_fraction_observations_and_resets_keep() {
        let (second, half) = (1_800_000_000_i64, 1_800_000_000.5_f64);
        let row = |at: f64, reset: f64| {
            json!([{"provider":"codex:a","window_key":"5h","created_at":at,
                "remaining_percentage":60,"next_reset_at":reset}])
        };
        // Taken earlier in the current second: not a future observation.
        let early = pool_use_samples(
            &row(second as f64 + 0.25, half + 3_600.0),
            "codex",
            secs(half),
            10_800,
        );
        assert_eq!(early[0]["coverage"]["usable_accounts"], 1, "{early:?}");
        // A reset a quarter second ago has passed, though its whole second has not ended.
        let ended = pool_use_samples(&row(half - 60.0, half - 0.25), "codex", secs(half), 10_800);
        assert_eq!(ended[0]["coverage"]["usable_accounts"], 0, "{ended:?}");
    }
    #[test]
    fn an_observation_before_its_window_began_is_not_averaged() {
        let now = 1_800_000_000_i64;
        let rows = json!([
            {"provider":"codex:a","window_key":"weekly","created_at":now - 60,
                "remaining_percentage":10,"next_reset_at":now - 60 + 604_800 + 3_600},
            {"provider":"codex:b","window_key":"weekly","created_at":now - 60,
                "remaining_percentage":60,"next_reset_at":now + 86_400},
        ]);
        let w = &pool_use_samples(&rows, "codex", secs(now as f64), 10_800)[0];
        assert_eq!(w["used_pct"], 40.0);
        assert_eq!(w["coverage"]["usable_accounts"], 1);
    }
    #[test]
    fn a_response_without_window_identity_is_an_explicit_unknown() {
        let api = json!([{"provider":"codex:a1","remainingPct":0}]);
        let got = pool_report(Some(&api), "codex", secs(1_800_000_000.0), 10_800);
        assert_eq!(
            (got["status"].as_str(), got["reason"].as_str()),
            (Some("unknown"), Some("no identifiable windows"))
        );
        assert_eq!(
            pool_report(None, "codex", secs(1.0), 1)["reason"],
            "snapshots unreadable"
        );
    }
}
