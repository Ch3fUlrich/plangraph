//! Runs per hour, host and role, plus writer concentration against independent RAM evidence.
use crate::{
    health_report::ReportError,
    placement_admission::{hour, Snapshot},
};
use pg_spawnd::record_file::{open_record, MAX_RECORD_BYTES};
use pg_worker_core::fleet_series::Rss;
use serde_json::{json, Value};
use std::{collections::BTreeMap, io::Read, path::Path};

#[cfg(test)]
#[path = "health_report_placement_tests.rs"]
mod tests;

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
    let mut alerts: Vec<_> = writers.into_iter().filter_map(|(hour, counts)| {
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
    alerts.extend(writer_capacity_alerts(records));
    (rows, alerts)
}

/// Compare live occupancy with the most recent capacity recorded by each writer host.
fn writer_capacity_alerts(records: &[Value]) -> impl Iterator<Item = String> + '_ {
    let mut active = BTreeMap::<_, u64>::new();
    let mut limits = BTreeMap::<_, (f64, u64)>::new();
    for record in records
        .iter()
        .filter(|record| record["run_kind"] == "native-codex")
    {
        let Some(host) = host_of(record) else {
            continue;
        };
        let scope = record["writer_capacity_scope"].as_str();
        if let Some(places) = record["writer_places"].as_u64() {
            let at = record["started"].as_f64().unwrap_or_default();
            let latest = limits.entry((host, scope)).or_insert((at, places));
            if at > latest.0 {
                *latest = (at, places);
            }
        }
        if crate::native_writer_policy::live_writer(record) {
            *active.entry((host, scope)).or_default() += 1;
        }
    }
    active.into_iter().filter_map(move |((host, scope), count)| {
        let &(_, places) = limits.get(&(host, scope))?;
        (count > places).then(|| {
            let project = scope.map(|scope| format!(" project={scope}")).unwrap_or_default();
            format!("RED native writer places exceeded: host={host} active={count} places={places}{project}")
        })
    })
}

/// Project the refusals recorded by offline placement in the report window.
pub(crate) fn read_refusals(
    path: &Path,
    since: i64,
    until: i64,
) -> Result<Vec<Value>, ReportError> {
    let file = match open_record(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_RECORD_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return Err(ReportError::InvalidRow);
    }

    let mut refusals = Vec::new();
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        let row: Value = match serde_json::from_slice(line) {
            Ok(row) => row,
            // The writer may still be appending the final row.
            Err(_) if !line.ends_with(b"\n") => break,
            Err(_) => return Err(ReportError::InvalidRow),
        };
        let Some(now) = row["now"]
            .as_i64()
            .filter(|now| (since..until).contains(now))
        else {
            continue;
        };
        let decision = &row["decision"];
        for refusal in decision["refusals"].as_array().into_iter().flatten() {
            let (Some(host), Some(reason)) = (refusal["host"].as_str(), refusal["reason"].as_str())
            else {
                continue;
            };
            let inputs = decision["inputs"][host].as_str().unwrap_or_default();
            refusals.push(refusal_row(now, &row["class"], host, reason, inputs));
        }
    }
    Ok(refusals)
}

fn refusal_row(now: i64, class: &Value, host: &str, reason: &str, inputs: &str) -> Value {
    // Process names may contain spaces, so only the prefix is whitespace-delimited.
    let (counters, rss) = inputs.split_once(" top_rss=").unwrap_or((inputs, "null"));
    let counters: BTreeMap<_, _> = counters
        .split_whitespace()
        .filter_map(|counter| counter.split_once('='))
        .collect();
    let mb = |key| counters.get(key)?.parse::<u64>().ok();
    let metric = |key| {
        counters
            .get(key)?
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite() && *value >= 0.0)
    };
    let percentage = |part: Option<u64>, total: Option<u64>| {
        let (part, total) = (part?, total?);
        (total > 0 && part <= total).then(|| part as f64 * 100.0 / total as f64)
    };
    let mem_available_mb = mb("mem_available_mb");
    let mem_total_mb = mb("mem_total_mb");
    let swap_used_mb = mb("swap_used_mb");
    let swap_total_mb = mb("swap_total_mb");
    let top_rss = serde_json::from_str::<Vec<Rss>>(rss).ok();

    json!({
        "now": now, "class": class, "host": host, "reason": reason,
        "mem_total_mb": mem_total_mb, "mem_available_mb": mem_available_mb,
        "mem_available_pct": percentage(mem_available_mb, mem_total_mb),
        "swap_total_mb": swap_total_mb, "swap_used_mb": swap_used_mb,
        "swap_used_pct": percentage(swap_used_mb, swap_total_mb),
        "swap_in_pages_per_s": metric("swap_in_pages_per_s"),
        "psi_mem_avg10": metric("psi_mem_avg10"), "top_rss": top_rss,
        "command_plan": null,
    })
}
