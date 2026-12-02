//! Runs per hour, host and role, plus writer concentration against independent RAM evidence.
use crate::placement_admission::{hour, Snapshot};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const MIN_WRITERS: u64 = 2;

#[derive(Default)]
struct Cell {
    runs: u64,
    latest_free: Option<(f64, u64)>,
}

fn host_of(record: &Value) -> Option<&str> {
    [&record["placement"]["host"], &record["host"]]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|name| !name.is_empty())
}

pub(crate) fn report(
    records: &[Value],
    samples: &BTreeMap<i64, Snapshot>,
    since: i64,
    until: i64,
) -> (Vec<Value>, Vec<String>) {
    let mut cells = BTreeMap::<_, Cell>::new();
    let mut writers = BTreeMap::<i64, BTreeMap<Option<&str>, u64>>::new();
    for record in records {
        if matches!(
            record["status"].as_str(),
            Some("dry_run" | "refused" | "queued" | "skipped")
        ) {
            continue;
        }
        let Some(started) = record["started"].as_f64() else {
            continue;
        };
        if started < since as f64 || started >= until as f64 {
            continue;
        }
        let Some(hour) = hour(started.floor() as i64) else {
            continue;
        };
        let host = host_of(record).map(|name| {
            samples
                .get(&hour)
                .and_then(|sample| {
                    sample.hosts.iter().find(|row| {
                        row.host.eq_ignore_ascii_case(name)
                            || row
                                .aliases
                                .iter()
                                .any(|alias| alias.eq_ignore_ascii_case(name))
                    })
                })
                .map_or(name, |row| row.host.as_str())
        });
        let role = record["role"].as_str().unwrap_or("implement");
        if role == "implement" {
            *writers.entry(hour).or_default().entry(host).or_default() += 1;
        }
        let cell = cells.entry((hour, host, role)).or_default();
        cell.runs += 1;
        if let Some(free) = record["placement"]["free_mb"].as_u64() {
            if cell.latest_free.is_none_or(|(time, _)| started > time) {
                cell.latest_free = Some((started, free));
            }
        }
    }
    let rows = cells
        .into_iter()
        .map(|((hour, host, role), cell)| {
            json!({"hour":hour,"host":host,"role":role,"runs":cell.runs,
                   "free_mb":cell.latest_free.map(|(_, free)| free)})
        })
        .collect();
    let alerts = writers.into_iter().filter_map(|(hour, counts)| {
        let (&Some(holder), &total) = counts.first_key_value()? else {
            return None;
        };
        if counts.len() != 1 || total < MIN_WRITERS {
            return None;
        }
        let (other, free) = samples.get(&hour)?.hosts.iter()
            .filter(|row| row.host != holder)
            .find_map(|row| Some((&row.host, row.admitting_memory()?)))?;
        Some(format!(
            "ALERT writers concentrated: hour={hour} host={holder} writers={total} while host={other} admits free_mb={free}"
        ))
    }).collect();
    (rows, alerts)
}
