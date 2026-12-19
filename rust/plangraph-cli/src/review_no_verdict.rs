//! Alert when review seats keep ending without a verdict for one cause.
//!
//! `plangraph review` sees every seat outcome, whichever spawner (Python or Rust) ran it, so the
//! one watcher lives here. Seats are booked in `no_verdict.jsonl` and alerts in `alerts.jsonl`
//! of the review state directory; two seats with different run ids and the same normalised cause
//! inside the window are one incident, and the incidents of a cause do not depend on the order
//! in which the seats were booked.
use super::SeatOutcome;
use pg_worker_core::lockfile::{try_lock, LockGuard};
use pg_worker_core::{
    review_split::{parse_verdict_text, SeatVerdict},
    run::record::{run_dir, valid_run_id},
};
use regex::Regex;
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

const WINDOW_S: i64 = 1800;
const REPEAT: usize = 2;

/// The cause with run ids, paths and numbers removed, so the same cause groups across seats.
fn normalise(reason: &str) -> String {
    static IDS: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"run-[0-9a-f]+|\S*/\S*").unwrap());
    static DIGITS: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"[0-9]+").unwrap());
    let reason = pg_worker_core::redact::redact(reason);
    let line = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    let flat = DIGITS
        .replace_all(&IDS.replace_all(&line, "<x>"), "#")
        .into_owned();
    flat.chars().take(160).collect()
}

/// Read the valid rows of a booking or incident journal.
fn rows(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .map(|text| {
            text.lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Publish JSONL rows as one replacement under the booking lock.
fn write_rows(path: &Path, rows: &[Value]) -> std::io::Result<()> {
    let mut text = String::new();
    for row in rows {
        text.push_str(&row.to_string());
        text.push('\n');
    }
    crate::atomic::write(path, text.as_bytes())
}

/// Two incidents share an announcement if both still contain the same two runs.
fn retains_announced_pair(incident: &Value, announced: &Value) -> bool {
    incident["reason"] == announced["reason"]
        && incident["seats"].as_array().is_some_and(|current| {
            announced["seats"].as_array().is_some_and(|previous| {
                current
                    .iter()
                    .filter(|seat| previous.contains(seat))
                    .take(REPEAT)
                    .count()
                    == REPEAT
            })
        })
}

/// Takes the worker-core advisory lock on `<dir>/no_verdict.lock`; the OS releases it with the
/// process, so a killed holder never silences the alert and the lock file is never unlinked.
fn take_lock(dir: &Path) -> Option<LockGuard> {
    let path = dir.join("no_verdict.lock");
    let began = Instant::now();
    loop {
        if let Ok(Some(guard)) = try_lock(&path) {
            return Some(guard);
        }
        if began.elapsed() > Duration::from_secs(3) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether this outcome is a seat that ended without a verdict: it neither passed nor is
/// still pending, and the run either did not complete or its answer had no verdict. A completed
/// run with an explicit verdict has one whatever its exit code (a denied-tools OpenCode review
/// ends exit 1 with a final REQUEST_CHANGES).
fn is_no_verdict(state: &Path, seat: &SeatOutcome, record: &Value) -> bool {
    !seat.passed
        && seat.verdict != Some(SeatVerdict::Pending)
        && (seat.status != "completed"
            || (seat.verdict.is_none() && {
                let dir = run_dir(state, &seat.run_id).ok();
                let text = super::outcome::extract_seat_text(record, dir.as_deref());
                parse_verdict_text(&text).is_none()
            }))
}

/// The one booking path of a terminal seat, used by the foreground review and by the deferred
/// finisher of a seat that was pending: books a no-verdict outcome at its terminal time.
pub(super) fn book(state: &Path, seat: &SeatOutcome, record: &Value) {
    if !valid_run_id(&seat.run_id) || !is_no_verdict(state, seat, record) {
        return;
    }
    let ended_at = record["ended"]
        .as_f64()
        .filter(|value| value.is_finite())
        .unwrap_or_else(pg_worker_core::run::finalize::now) as i64;
    note(
        state,
        &seat.run_id,
        seat.reason.as_deref().unwrap_or("no_verdict_line"),
        ended_at,
    );
}

/// Book one terminal run and return every fresh incident this booking completed.
fn note(dir: &Path, run_id: &str, reason: &str, now: i64) -> Vec<Value> {
    recompute(dir, run_id, reason, now).unwrap_or_default()
}

/// Update the booking and alert files under their shared advisory lock.
fn recompute(dir: &Path, run_id: &str, reason: &str, now: i64) -> Option<Vec<Value>> {
    let mut cause = normalise(reason);
    fs::create_dir_all(dir).ok()?;
    let _lock = take_lock(dir)?;
    let (seats, alerts) = (dir.join("no_verdict.jsonl"), dir.join("alerts.jsonl"));
    let mut booked = rows(&seats);
    if let Some(previous) = booked.iter().find(|row| row["run_id"] == run_id) {
        // A retry can finish publishing an interrupted booking without moving its terminal time.
        cause = previous["reason"].as_str()?.to_owned();
    } else {
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .open(&seats)
            .ok()?;
        let seat = json!({"ts": now, "run_id": run_id, "reason": cause});
        writeln!(file, "{seat}").ok()?;
        booked.push(seat);
    }
    // The incidents of one cause are a pure function of the booked seats, never of their booking
    // order: seats are clustered chronologically, a cluster spans at most one window from its
    // first seat, and a cluster of REPEAT seats is one incident stamped with its latest terminal
    // time. `alerts.jsonl` holds the current incidents: the lines of this cause are replaced by
    // the recomputed set, so every booking order ends in the same file.
    let mut same: Vec<(i64, String)> = Vec::new();
    for row in booked {
        let id = row["run_id"].as_str().unwrap_or_default().to_owned();
        if let (true, Some(ts)) = (row["reason"] == cause.as_str(), row["ts"].as_i64()) {
            if !same.iter().any(|(_, seen)| *seen == id) {
                same.push((ts, id));
            }
        }
    }
    same.sort();
    let mut incidents: Vec<Value> = Vec::new();
    let mut start = 0;
    while start < same.len() {
        let end = same[start..]
            .iter()
            .take_while(|(ts, _)| ts.saturating_sub(same[start].0) <= WINDOW_S)
            .count()
            + start;
        let cluster = &same[start..end];
        start = end;
        if cluster.len() >= REPEAT {
            let ids: Vec<&String> = cluster.iter().map(|(_, id)| id).collect();
            incidents.push(json!({
                "ts": cluster[cluster.len() - 1].0, "first": cluster[0].0,
                "kind": "no_verdict_repeat", "reason": cause, "seats": ids,
            }));
        }
    }
    let before = rows(&alerts);
    let mut kept: Vec<Value> = before
        .iter()
        .filter(|row| row["reason"] != cause.as_str())
        .cloned()
        .collect();
    kept.extend(incidents.iter().cloned());
    if kept.is_empty() && !alerts.exists() {
        return None;
    }
    let announcements = dir.join("alert_announcements.jsonl");
    let mut announced: Vec<Value> = match fs::read_to_string(&announcements) {
        Ok(text) => text
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()
            .ok()?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // Older state used the current incidents as its announcement markers.
            write_rows(&announcements, &before).ok()?;
            before
        }
        Err(_) => return None,
    };
    write_rows(&alerts, &kept).ok()?;
    let fresh: Vec<_> = incidents
        .into_iter()
        .filter(|incident| {
            !announced
                .iter()
                .any(|row| retains_announced_pair(incident, row))
        })
        .collect();
    if !fresh.is_empty() {
        announced.extend(fresh.iter().cloned());
        write_rows(&announcements, &announced).ok()?;
    }
    for incident in &fresh {
        eprintln!(
            "no_verdict_alert {} review seats ended without a verdict: {cause}; seats={}",
            incident["seats"].as_array().map_or(0, Vec::len),
            incident["seats"],
        );
    }
    Some(fresh)
}

#[cfg(test)]
#[path = "review_no_verdict_tests.rs"]
mod tests;
