//! Health reports, optional baseline writes, and explicit placement sampling.
use serde_json::Value;
use std::{collections::BTreeMap, io::Write};

#[path = "review_acceptance.rs"]
mod review_acceptance;
#[path = "review_fleet.rs"]
mod review_fleet;

const HELP: &str = "health [--state PATH] --json | health report [--state PATH] --since RFC3339 --until RFC3339 [--baseline] [--fleet] [--json] | health sample-placement [--state PATH]";
pub(crate) fn execute(args: Vec<String>, out: &mut dyn Write) -> Result<(), String> {
    let report = args.first().is_some_and(|a| a == "report");
    let sample = args.first().is_some_and(|a| a == "sample-placement");
    if args.first().is_some_and(|a| a == "--help" || a == "-h")
        || (report || sample) && args.get(1).is_some_and(|a| a == "--help" || a == "-h")
    {
        return writeln!(out, "{HELP}").map_err(|e| e.to_string());
    }
    let mut args = args.into_iter().skip(usize::from(report || sample));
    let mut flags = BTreeMap::new();
    while let Some(flag) = args.next() {
        if flags.contains_key(&flag) {
            return Err("duplicate health flag".into());
        }
        let value = match flag.as_str() {
            "--json" => String::new(),
            "--baseline" | "--fleet" if report => String::new(),
            "--state" | "--since" | "--until" if report || flag == "--state" => args
                .next()
                .filter(|a| !a.starts_with("--"))
                .ok_or("missing health flag value")?,
            _ => return Err("unknown health flag".into()),
        };
        flags.insert(flag, value);
    }
    let resolve_state = || {
        crate::state::resolve_state(flags.get("--state").map(String::as_str), |k| {
            std::env::var_os(k)
        })
    };
    if sample {
        let snapshot = crate::placement_admission::execute(&resolve_state()?)?;
        serde_json::to_writer(&mut *out, &snapshot).map_err(|error| error.to_string())?;
        return writeln!(out).map_err(|error| error.to_string());
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs() as i64;
    let (since, until) = if report {
        (
            timestamp(flags.get("--since").ok_or("missing --since")?)?,
            timestamp(flags.get("--until").ok_or("missing --until")?)?,
        )
    } else {
        if !flags.contains_key("--json") {
            return Err("missing --json".into());
        }
        (i64::MIN, now.saturating_add(1))
    };
    if since >= until {
        return Err(crate::health_report::ReportError::InvalidWindow.to_string());
    }
    let state = resolve_state()?;
    let evidence = crate::health_report_rows::read_rows(&state).map_err(|e| e.to_string())?;
    let records = crate::records::list_runs(&state);
    let mut result = crate::health_report::build_report(&records, &evidence, since, until)
        .map_err(|e| e.to_string())?;
    result["review_legs"] = crate::review_health::report(&state, &records, since, until);
    if flags.contains_key("--fleet") {
        if until > now {
            return Err("review fleet report requires a closed window".into());
        }
        let fleet = review_fleet::collect(&state, since, until);
        let acceptance = review_acceptance::fleet_report(&records, &fleet, since, until);
        result["review_acceptance_digest"] =
            serde_json::json!(review_acceptance::digest(&acceptance));
        result["review_acceptance"] = acceptance;
    } else if report {
        result["review_acceptance"] = review_acceptance::report(&records, since, until);
    }
    if report {
        result["placement_refusals"] = Value::Array(
            crate::health_report_placement::read_refusals(
                &state.join("decisions.jsonl"),
                since,
                until,
            )
            .map_err(|e| e.to_string())?,
        );
    }
    let samples = crate::placement_admission::read(&state, since, until)?;
    let (placement, alerts) =
        crate::health_report_placement::report(&records, &samples, since, until);
    result["placement_hourly"] = serde_json::json!(placement);
    result["placement_alerts"] = serde_json::json!(alerts);
    result["placement_admission"] = serde_json::json!(samples.values().collect::<Vec<_>>());
    if flags.contains_key("--baseline") {
        baseline(&state, since, until, &result)?;
    }
    writeln!(out, "{}", result).map_err(|e| e.to_string())?;
    if report && !flags.contains_key("--json") {
        writeln!(
            out,
            "Health research: {} launches; {} unusable run-hours",
            result["totals"]["launches"], result["totals"]["unusable_run_hours"]
        )
        .map_err(|e| e.to_string())?;
        for alert in ["witness_alerts", "placement_alerts"]
            .into_iter()
            .filter_map(|key| result[key].as_array())
            .flatten()
        {
            if let Some(line) = alert.as_str() {
                writeln!(out, "{line}").map_err(|e| e.to_string())?;
            }
        }
        if let Some(digest) = result["review_acceptance_digest"].as_array() {
            for line in digest.iter().filter_map(Value::as_str) {
                writeln!(out, "{line}").map_err(|e| e.to_string())?;
            }
        } else {
            for alert in review_acceptance::alert_lines(&result["review_acceptance"]) {
                writeln!(out, "{alert}").map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}
fn baseline(state: &std::path::Path, since: i64, until: i64, report: &Value) -> Result<(), String> {
    let dir = state.join("reports");
    let path = dir.join(format!("baseline-{since}-{until}.json"));
    crate::health_report_rows::regular(state, true)
        .and_then(|_| crate::health_report_rows::regular(&dir, true))
        .and_then(|_| crate::health_report_rows::regular(&path, false))
        .map_err(|e| e.to_string())?;
    pg_worker_core::run::record_io::atomic_write_private(&path, report.to_string().as_bytes())
        .map_err(|e| e.to_string())
}
pub(crate) fn timestamp(s: &str) -> Result<i64, String> {
    let parse = || -> Option<i64> {
        let b = s.as_bytes();
        if !s.is_ascii()
            || !matches!(b.len(), 20 | 25)
            || b[4] != b'-'
            || b[7] != b'-'
            || b[10] != b'T'
            || b[13] != b':'
            || b[16] != b':'
        {
            return None;
        }
        let number = |a: usize, z: usize| -> Option<i64> {
            b[a..z].iter().all(u8::is_ascii_digit).then_some(())?;
            s[a..z].parse().ok()
        };
        let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let days = match month {
            2 => 28 + i64::from(leap),
            4 | 6 | 9 | 11 => 30,
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            _ => return None,
        };
        let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
        if day < 1 || day > days || hour > 23 || minute > 59 || second > 59 {
            return None;
        }
        let offset = if b.len() == 20 {
            if b[19] != b'Z' {
                return None;
            }
            0
        } else {
            if !matches!(b[19], b'+' | b'-') || b[22] != b':' {
                return None;
            }
            let (h, m) = (number(20, 22)?, number(23, 25)?);
            if h > 23 || m > 59 {
                return None;
            }
            (h * 3600 + m * 60) * if b[19] == b'+' { 1 } else { -1 }
        };
        let y = year - i64::from(month <= 2);
        let era = y.div_euclid(400);
        let yo = y - era * 400;
        let m = month + if month > 2 { -3 } else { 9 };
        let days =
            era * 146097 + yo * 365 + yo / 4 - yo / 100 + (153 * m + 2) / 5 + day - 1 - 719468;
        Some(days * 86400 + hour * 3600 + minute * 60 + second - offset)
    };
    parse().ok_or_else(|| "invalid RFC3339 timestamp".into())
}

#[cfg(test)]
#[path = "health_cli_tests.rs"]
mod tests;
