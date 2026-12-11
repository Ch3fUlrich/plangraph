use super::{Context, Observation};
use crate::ci_watch::{github, open_heads};
use crate::feeder::{SlowKeeper, Transport};
use crate::oversight::{
    finding::{one_line, Severity, Signal},
    inbox::{entries, read_json},
};
use chrono::DateTime;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::LazyLock,
};

pub(in crate::oversight) const ID: &str = "friction.untracked";
const DAY: i64 = 86_400;
const MARKER: &str = "Friction-Signature: ";

/// Group the available failures and report incomplete coverage alongside proven findings.
pub(super) fn evaluate(ctx: &Context<'_>) -> Result<Observation, String> {
    let state = ctx.home.join(".local/state/plangraph");
    let mut errors = Vec::new();
    let mut incidents = Vec::new();
    for (source, result) in [
        ("runs", runs(&state.join("runs"), ctx.now)),
        ("pre-push", push_refusals(&state, ctx.now)),
        ("units", units()),
        ("CI", ci(&state, ctx.now)),
    ] {
        match result {
            Ok(rows) => incidents.extend(rows),
            Err(error) => errors.push(format!("{source}: {error}")),
        }
    }
    let signals = if incidents.is_empty() {
        Vec::new()
    } else {
        let (keys, covered) = tracking(ctx)?;
        let mut grouped = BTreeMap::new();
        for (reason, links) in incidents {
            let signature = signature(&reason);
            if !covered.contains(&signature) && links.iter().all(|key| !keys.contains(key)) {
                *grouped.entry(signature).or_insert(0_u64) += 1;
            }
        }
        grouped
            .into_iter()
            .map(|(signature, count)| {
                let mut signal = Signal::new(
                    &signature,
                    Severity::Warn,
                    &format!("{signature} ({count} in 24h)"),
                );
                signal.window_count = Some(count);
                signal.evidence = json!({"signature": signature});
                signal
            })
            .collect()
    };
    Ok(Observation {
        signals,
        data: Value::Null,
        complete: errors.is_empty(),
        blind: (!errors.is_empty()).then(|| errors.join("; ")),
    })
}

type Incident = (String, Vec<String>);

/// Select failed/refused terminal runs and individual native push refusals in the window.
fn runs(root: &Path, now: i64) -> Result<Vec<Incident>, String> {
    if !root.is_dir() {
        return Err("run record directory unavailable".into());
    }
    let mut incidents = Vec::new();
    for dir in entries(root, true)? {
        if !dir
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("run-"))
        {
            continue;
        }
        let path = dir.join("record.json");
        let Some(row) = read_json::<Value>(&path)? else {
            continue;
        };
        match row["status"].as_str().ok_or("run record missing status")? {
            "failed" | "refused" | "stalled" | "stalled_no_leg" | "timeout" | "orphaned" => {
                let ended = row["ended"].as_f64().ok_or("failed run missing end time")?;
                if recent(now, ended as i64) {
                    let reason = row["reason"]
                        .as_str()
                        .or(row["refusal"].as_str())
                        .or(row["error"].as_str())
                        .ok_or("failed run missing reason")?;
                    // A terminal failure can echo the same refusal saved in push_failures.
                    if !row["push_failures"].as_array().is_some_and(|refusals| {
                        refusals.iter().any(|failure| failure["output"] == reason)
                    }) {
                        incidents.push((reason.into(), Vec::new()));
                    }
                }
            }
            _ => (),
        }
        if let Some(refusals) = row["push_failures"].as_array() {
            for refusal in refusals {
                if recent(now, event_time(&refusal["at"])?) {
                    let reason = refusal["output"]
                        .as_str()
                        .ok_or("push refusal missing output")?;
                    incidents.push((reason.into(), Vec::new()));
                }
            }
        }
    }
    Ok(incidents)
}

/// Read refusals that occurred outside the spawner's native push path.
fn push_refusals(state: &Path, now: i64) -> Result<Vec<Incident>, String> {
    let path = state.join("pre-push-refusals.jsonl");
    crate::atomic::regular(&path).map_err(|e| e.to_string())?;
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    let mut incidents = Vec::new();
    for line in contents.lines() {
        let row: Value = serde_json::from_str(line).map_err(|_| "invalid push refusal")?;
        if recent(now, event_time(&row["at"])?) {
            let reason = row["reason"]
                .as_str()
                .ok_or("push refusal missing reason")?;
            incidents.push((reason.into(), Vec::new()));
        }
    }
    Ok(incidents)
}

/// Read current failed units from the user manager, including an empty healthy response.
fn units() -> Result<Vec<Incident>, String> {
    let output = github::command(
        "systemctl",
        &["--user", "--failed", "--no-pager", "--no-legend", "--plain"],
    )?;
    output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|row| {
            let mut fields = row.split_whitespace();
            let name = fields.next().ok_or("invalid failed unit")?;
            if fields.nth(1) != Some("failed") {
                return Err("unexpected failed-unit response".into());
            }
            Ok((format!("failed systemd unit {name}"), Vec::new()))
        })
        .collect()
}

/// Use CI Watch's open-head query and existing fix-task links for failing jobs.
fn ci(state: &Path, now: i64) -> Result<Vec<Incident>, String> {
    let mut gh = open_heads::github()?;
    open_heads::failed_jobs(&mut gh, &state.join("ci-watch"), |at| {
        event_time(at).map(|time| recent(now, time))
    })
}

/// Read the keeper's open items and acknowledgements recorded by lessons seen.
fn tracking(ctx: &Context<'_>) -> Result<(BTreeSet<String>, BTreeSet<String>), String> {
    let snapshot = SlowKeeper {
        env: ctx.env,
        max_time_secs: 10,
    }
    .call(
        "snapshot?fmt=json&open=1&fields=description,note&blocks=items",
        None,
    )?;
    let mut linked = BTreeSet::new();
    let mut keys = BTreeSet::new();
    for item in snapshot["items"]
        .as_array()
        .ok_or("keeper snapshot missing items")?
    {
        keys.insert(
            item["key"]
                .as_str()
                .ok_or("keeper item missing key")?
                .into(),
        );
        for field in ["description", "note"] {
            if let Some(text) = item[field].as_str() {
                links(text, &mut linked);
            }
        }
    }
    let root = github::command("git", &["rev-parse", "--show-toplevel"])?;
    let catalogue = fs::read_to_string(Path::new(root.trim()).join("lessons/catalogue.jsonl"))
        .map_err(|_| "lesson catalogue unreadable")?;
    for lesson in crate::lessons::parse_catalogue(&catalogue)? {
        for note in &lesson.notes {
            let body = note
                .split_once(": ")
                .filter(|(date, _)| chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok())
                .map_or(note.as_str(), |(_, body)| body);
            links(body, &mut linked);
        }
    }
    Ok((keys, linked))
}

/// Collect exact signature declarations from keeper descriptions and lesson notes.
fn links(text: &str, linked: &mut BTreeSet<String>) {
    linked.extend(
        text.lines()
            .filter_map(|line| line.trim().strip_prefix(MARKER))
            .map(signature),
    );
}

/// Remove volatile references before storing or comparing the reason.
fn signature(reason: &str) -> String {
    static REFERENCES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?xi) https?://\S+ | (?:[a-z]:|[\w.-]+)?[/\\][^\s'\x22]+ | \[redacted\] |
          \b(?:[0-9a-f]{7,40}|[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}|run-[a-z0-9]+)\b |
          \b(?:pid|run|job|attempt)[\s=:\x23]+[0-9]+\b",
        )
        .expect("valid friction reference pattern")
    });
    let reason = pg_worker_core::redact::redact(reason);
    let normalized = REFERENCES
        .replace_all(&reason, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if normalized.is_empty() {
        "unspecified failure".into()
    } else {
        one_line(&normalized, 160)
    }
}

/// Parse the timestamps used in CI and push history.
fn event_time(at: &Value) -> Result<i64, String> {
    at.as_str()
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.timestamp())
        .ok_or_else(|| "failure missing timestamp".into())
}

/// Only a past incident inside the rolling day is evidence.
fn recent(now: i64, at: i64) -> bool {
    (0..=DAY).contains(&now.saturating_sub(at))
}
