//! Read-only audit of writer and review artifacts collected by plan-order.

use crate::lane_alert;
use pg_worker_core::lane_delete::valid_sha;
use pg_worker_core::review_split::{parse_head_line_text, parse_verdict_text, SeatVerdict};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const GRACE: Duration = Duration::from_secs(30 * 60);
const USAGE: &str = "usage: plangraph batch audit --manifest FILE";

#[derive(Deserialize)]
struct Writer {
    host: String,
    writer_session: String,
    status: PathBuf,
    last_lane_log: Option<PathBuf>,
    #[serde(default)]
    completed_seats: Vec<Seat>,
    last_fix_round: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Seat {
    head: String,
    output: PathBuf,
}

#[derive(Serialize)]
struct Alert<'a> {
    host: &'a str,
    writer_session: &'a str,
    head: String,
    age_seconds: u64,
    reason: &'static str,
    last_seat_output: Option<&'a Path>,
}

fn artifact(root: &Path, path: &Path, what: &str) -> Result<(String, SystemTime), String> {
    let file = root.join(path);
    let unavailable = |_: std::io::Error| format!("could not read {what} artifact");
    let modified = fs::metadata(&file)
        .and_then(|m| m.modified())
        .map_err(unavailable)?;
    let text = fs::read_to_string(file).map_err(unavailable)?;
    Ok((text, modified))
}

fn ready_head(
    writer: &Writer,
    root: &Path,
    status: &str,
    status_at: SystemTime,
) -> Result<Option<String>, String> {
    if let Some((_, head)) = lane_alert::finished(status) {
        return Ok(Some(head));
    }
    let (Some(head), Some(lane_path)) = (parse_head_line_text(status), &writer.last_lane_log)
    else {
        return Ok(None);
    };
    if !valid_sha(&head) {
        return Ok(None);
    }
    // Fix rounds can end with only a HEAD footer. The last lane's log must be older than that status.
    let (lane, lane_at) = artifact(root, lane_path, "lane")?;
    let prior = lane
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("WRITER_HEAD "));
    Ok(prior
        .filter(|prior| valid_sha(prior) && *prior != head && lane_at < status_at)
        .map(|_| head))
}

fn seat_modified(root: &Path, seat: &Seat) -> Option<SystemTime> {
    fs::metadata(root.join(&seat.output))
        .and_then(|m| m.modified())
        .ok()
}

fn seat_reason(
    root: &Path,
    seat: &Seat,
    fix: Option<&Path>,
) -> Result<Option<&'static str>, String> {
    let Ok((text, ended)) = artifact(root, &seat.output, "seat output") else {
        return Ok(Some("seat_failed"));
    };
    let bound_head = parse_head_line_text(&text);
    if bound_head.as_deref().is_some_and(|head| head != seat.head) {
        return Ok(Some("seat_failed"));
    }
    let verdict = parse_verdict_text(&text);
    if verdict == Some(SeatVerdict::Pass) && bound_head.as_deref() == Some(&seat.head) {
        return Ok(None);
    }
    let findings = text
        .lines()
        .any(|line| line.starts_with("HIGH ") || line.starts_with("MED "));
    if verdict == Some(SeatVerdict::RequestChanges) || findings {
        if let Some(path) = fix {
            let modified = fs::metadata(root.join(path))
                .and_then(|m| m.modified())
                .map_err(|_| "could not read fix-round artifact")?;
            if modified > ended {
                return Ok(None);
            }
        }
        return Ok(Some("findings_unhandled"));
    }
    Ok(Some("seat_failed"))
}

fn check<'a>(
    writer: &'a Writer,
    root: &Path,
    now: SystemTime,
    alerts: &mut Vec<Alert<'a>>,
) -> Result<(), String> {
    let (status, at) = artifact(root, &writer.status, "status")?;
    let Some(head) = ready_head(writer, root, &status, at)? else {
        return Ok(());
    };
    let age = now.duration_since(at).unwrap_or_default();
    let seats = &writer.completed_seats;
    let make_alert = |reason, last: Option<&'a Seat>| Alert {
        host: &writer.host,
        writer_session: &writer.writer_session,
        head: head.clone(),
        age_seconds: age.as_secs(),
        reason,
        last_seat_output: last.map(|seat| seat.output.as_path()),
    };
    let mut matching = seats.iter().filter(|seat| seat.head == head).peekable();
    if matching.peek().is_none() && age >= GRACE {
        let last = seats.iter().max_by_key(|seat| seat_modified(root, seat));
        alerts.push(make_alert("no_counted_seat", last));
    }
    // A later seat can accept a head while an earlier seat's findings still need a fix round.
    for seat in matching {
        if let Some(reason) = seat_reason(root, seat, writer.last_fix_round.as_deref())? {
            alerts.push(make_alert(reason, Some(seat)));
        }
    }
    Ok(())
}

/// Prints JSON alerts for collected batch writers. Exit 1 signals actionable audit rows.
pub fn run(args: &[String]) -> i32 {
    let [flag, file] = args else {
        eprintln!("{USAGE}");
        return 2;
    };
    if flag != "--manifest" {
        eprintln!("{USAGE}");
        return 2;
    }
    match report(Path::new(file)) {
        Ok((rows, alerted)) => {
            println!("{rows}");
            i32::from(alerted)
        }
        Err(error) => {
            eprintln!("batch audit: {error}");
            2
        }
    }
}

/// Batch audit row for a job whose caller saved the manifest beside its waits.
pub(crate) fn digest_row(job: &Path) -> Option<String> {
    let manifest = job.join("batch-audit.json");
    match manifest.try_exists() {
        Ok(false) => None,
        Ok(true) => Some(match report(&manifest) {
            Ok((rows, _)) => format!("batch audit alerts: {rows}"),
            Err(error) => format!("batch audit error: {error}"),
        }),
        Err(_) => Some("batch audit error: could not read manifest".into()),
    }
}

fn report(file: &Path) -> Result<(String, bool), String> {
    let root = file.parent().unwrap_or_else(|| Path::new("."));
    let data = fs::read(file).map_err(|_| "could not read manifest")?;
    let writers: Vec<Writer> = serde_json::from_slice(&data).map_err(|_| "invalid manifest")?;
    let now = SystemTime::now();
    let mut alerts = Vec::new();
    for writer in &writers {
        check(writer, root, now, &mut alerts)?;
    }
    let output = serde_json::to_string(&alerts).map_err(|_| "could not write alerts")?;
    Ok((output, !alerts.is_empty()))
}
