use super::{Context, Observation};
use crate::oversight::finding::{one_line, Severity, Signal};
use crate::oversight::probe::FileRead;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Default, Deserialize, Serialize)]
struct Cursor {
    identity: Option<(u64, u64)>,
    offset: u64,
    streak: i64,
    last_event: Option<i64>,
    #[serde(default)]
    idle_places: BTreeMap<String, Value>,
}

pub(super) fn evaluate(ctx: &Context<'_>) -> Result<Observation, String> {
    let mut cursor: Cursor = if ctx.prior.is_null() {
        Cursor::default()
    } else {
        serde_json::from_value(ctx.prior.clone()).map_err(|_| "invalid feeder cursor")?
    };
    let path = ctx.home.join(".local/state/plangraph/feeder/events.jsonl");
    let rows = read_events(ctx, &path, &mut cursor)?;
    let mut signals = BTreeMap::new();
    for row in &rows {
        for signal in [observe_error(ctx, &mut cursor, row), observe_pool_pace(row)]
            .into_iter()
            .flatten()
        {
            let current = signals
                .entry(signal.subject.clone())
                .or_insert_with(|| signal.clone());
            if signal.severity >= current.severity {
                *current = signal;
            }
        }
        observe_idle_places(&mut cursor, row);
    }
    signals.extend(cursor.idle_places.values().filter_map(|row| {
        super::alpha::idle_alarm(row, ctx.now).map(|signal| (signal.subject.clone(), signal))
    }));
    result(signals.into_values().collect(), cursor, !rows.is_empty())
}

/// Accumulate consecutive feeder samples with free slots and remaining eligible work.
fn observe_idle_places(cursor: &mut Cursor, row: &Value) {
    let (Some(host), Some(at), Some(slots)) = (
        row["host"].as_str(),
        row["at"]
            .as_str()
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok()),
        row["capacity"]["new_writers_allowed"].as_u64(),
    ) else {
        return;
    };
    let at = at.timestamp();
    let free = slots.saturating_sub(row["slots"].as_u64().unwrap_or(0));
    let ready = row["decision"] == "refused"
        || row["stopped"]
            .as_str()
            .is_some_and(|reason| reason != "no_eligible_item");
    if free == 0 || !ready {
        cursor.idle_places.remove(host);
        return;
    }
    let since = cursor
        .idle_places
        .get(host)
        .filter(|prior| {
            prior["at"]
                .as_i64()
                .is_some_and(|seen| (0..=300).contains(&at.saturating_sub(seen)))
        })
        .and_then(|prior| prior["since"].as_i64())
        .unwrap_or(at);
    cursor.idle_places.insert(
        host.to_owned(),
        json!({"at":at,"since":since,"ready":ready,"free":free,"host":host}),
    );
}

fn result(signals: Vec<Signal>, cursor: Cursor, complete: bool) -> Result<Observation, String> {
    let data = serde_json::to_value(cursor).map_err(|e| e.to_string())?;
    Ok(Observation {
        signals,
        data,
        complete,
        blind: None,
    })
}

fn read_events(ctx: &Context<'_>, path: &Path, cursor: &mut Cursor) -> Result<Vec<Value>, String> {
    let Some(current) = ctx.probe.file_chunk(path, cursor.identity, cursor.offset)? else {
        return Ok(vec![]);
    };
    let mut rows = Vec::new();
    if cursor.identity.is_some_and(|id| id != current.meta.id) {
        let rotated = path.with_file_name("events.jsonl.1");
        if let Some(old) = ctx
            .probe
            .file_chunk(&rotated, cursor.identity, cursor.offset)?
        {
            if Some(old.meta.id) == cursor.identity {
                let mut old_offset = cursor.offset;
                read_rows(
                    old,
                    ctx.now,
                    &mut old_offset,
                    &mut cursor.last_event,
                    &mut rows,
                )?;
            }
        }
    }
    cursor.identity = Some(current.meta.id);
    read_rows(
        current,
        ctx.now,
        &mut cursor.offset,
        &mut cursor.last_event,
        &mut rows,
    )?;
    Ok(rows)
}

fn read_rows(
    chunk: FileRead,
    now: i64,
    offset: &mut u64,
    last: &mut Option<i64>,
    rows: &mut Vec<Value>,
) -> Result<(), String> {
    *offset = chunk.start;
    for line in chunk.bytes.split_inclusive(|byte| *byte == b'\n') {
        if line.last() != Some(&b'\n') {
            if *offset == chunk.start && chunk.start + (chunk.bytes.len() as u64) < chunk.meta.len {
                return Err("feeder event exceeds the read limit".into());
            }
            break;
        }
        let row: Value =
            serde_json::from_slice(line).map_err(|e| format!("invalid feeder event: {e}"))?;
        if !row.is_object() || row["decision"].as_str().is_none() {
            return Err("invalid feeder event shape".into());
        }
        *offset += line.len() as u64;
        if row["dry_run"] == true {
            continue;
        }
        let at = row["at"]
            .as_str()
            .map(|at| {
                chrono::DateTime::parse_from_rfc3339(at)
                    .map(|at| at.timestamp())
                    .map_err(|_| "invalid feeder event time")
            })
            .transpose()?
            .unwrap_or(chunk.meta.modified)
            .min(now);
        *last = Some(last.map_or(at, |last| last.max(at)));
        rows.push(row);
    }
    Ok(())
}

fn observe_error(ctx: &Context<'_>, cursor: &mut Cursor, row: &Value) -> Option<Signal> {
    if row["error"] != true {
        cursor.streak = 0;
        return None;
    }
    let reason = safe_reason(row["reason"].as_str().unwrap_or("unknown"));
    let grouping = reason
        .chars()
        .filter(|c| !c.is_ascii_digit())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    cursor.streak = cursor.streak.saturating_add(1);
    let severity = if ctx.check.urgent > 0 && cursor.streak >= ctx.check.urgent {
        Severity::Urgent
    } else {
        Severity::Warn
    };
    (cursor.streak >= ctx.check.limit)
        .then(|| event_signal(&grouping, &reason, severity, cursor.streak))
}

fn safe_reason(reason: &str) -> String {
    one_line(&pg_worker_core::redact::redact(reason), 130)
}

/// Route the feeder's capacity-backed pool alert through normal oversight delivery.
fn observe_pool_pace(row: &Value) -> Option<Signal> {
    let pace = &row["codex_pool"]["alert"];
    let startable = pace["startable_runs"].as_u64().filter(|count| *count > 0)?;
    let mut signal = Signal::new(
        "codex-pool-underuse",
        Severity::Warn,
        &format!("Codex pool below 70% of window pace with {startable} startable runs"),
    );
    signal.evidence = json!({"path":"feeder/events.jsonl", "startable_runs":startable, "windows":pace["windows"]});
    Some(signal)
}

fn event_signal(subject: &str, reason: &str, severity: Severity, streak: i64) -> Signal {
    let mut signal = Signal::new(
        subject,
        severity,
        &format!("{reason} ({streak} consecutive)"),
    );
    signal.evidence = json!({"path": "feeder/events.jsonl", "consecutive": streak});
    signal
}
