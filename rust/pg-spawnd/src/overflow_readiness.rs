//! Validate readiness evidence projected by the launch adapter.
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path, time::SystemTime};

const MAX_READY_AGE_SECS: i64 = 600;

/// Add CPU measurements only from a fresh record matching the admitted capacity projection.
pub(super) fn complete(directory: Option<&Path>, records: &mut BTreeMap<String, Value>) {
    let Some(directory) = directory else {
        return;
    };
    let now = DateTime::<Utc>::from(SystemTime::now());
    for (name, row) in records {
        if row["fresh"] != true
            || row["ok"] != true
            || !pg_worker_core::fleet_series::valid_host(name)
        {
            continue;
        }
        let Ok(saved) = pg_spawnd::record_file::read_json(&directory.join(format!("{name}.json")))
        else {
            continue;
        };
        let age = saved["checked_at"]
            .as_str()
            .and_then(|checked_at| DateTime::parse_from_rfc3339(checked_at).ok())
            .map(|checked_at| now.signed_duration_since(checked_at));
        if saved["host"] != name.as_str()
            || saved["ok"] != true
            || age.is_none_or(|age| {
                age < chrono::TimeDelta::zero()
                    || age > chrono::TimeDelta::seconds(MAX_READY_AGE_SECS)
            })
            || [
                "mem_available_mb",
                "disk_free_gb",
                "writer_cores",
                "work_drives",
            ]
            .iter()
            .any(|key| row[*key] != saved[*key])
        {
            continue;
        }
        for key in ["load1", "psi_cpu_avg10"] {
            if let Some(value) = saved.get(key) {
                row[key] = value.clone();
            }
        }
    }
}

/// Keep the existing readiness drive contract, including reports written before drive lists.
pub(super) fn disk_refusal(row: &Value) -> Option<String> {
    let read = |value: &Value| value.as_f64().filter(|free| *free >= 0.0);
    let floor = |row: &Value| match row.get("disk_floor_gb") {
        Some(value) => read(value),
        None => Some(5.0),
    };
    if let Some(drives) = row.get("work_drives") {
        let Some(drives) = drives.as_array().filter(|drives| !drives.is_empty()) else {
            return Some("malformed readiness".into());
        };
        let mut first_low = None;
        for drive in drives {
            let free = read(&drive["disk_free_gb"]);
            let floor = drive.get("disk_floor_gb").map_or_else(|| floor(row), read);
            match free.zip(floor) {
                Some((free, floor)) if free >= floor => return None,
                Some((free, _)) => {
                    first_low.get_or_insert(free);
                }
                None => return Some("malformed readiness".into()),
            }
        }
        return first_low.map(|free| format!("disk_low: free {free} GB"));
    }
    if row["disk_free_gb"].is_null() {
        return None;
    }
    match read(&row["disk_free_gb"]).zip(floor(row)) {
        Some((free, floor)) => (free < floor).then(|| format!("disk_low: free {free} GB")),
        None => Some("malformed readiness".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::execute;
    use serde_json::{json, Value};

    /// Placement ages pinned-leg evidence against the caller's readiness clock.
    #[test]
    fn overflow_uses_the_adapters_clock_for_pinned_leg_readiness() {
        let host = |memory| {
            json!({
                "ssh": true, "ok": true, "fresh": true, "live_runs": 0,
                "mem_available_mb": memory, "role_mb": 1024, "floor_mb": 2048
            })
        };
        let mut request = json!({
            "local_mem_mb": 0, "role_mb": 1024, "floor_mb": 2048,
            "public": true, "leg": "review-leg",
            "ready_records": {"higher-memory": host(20_000), "alternate": host(8_000)}
        });
        let row = &mut request["ready_records"]["higher-memory"];
        row["served_legs_checked_at"] = json!(1000);
        row["served_legs"] = json!({"review-leg": {"served": false, "reason": "not_listed"}});
        for (now, expected) in [
            (999.0, "higher-memory"),
            (1000.0, "alternate"),
            (1001.0, "alternate"),
            (4599.999, "alternate"),
            (4600.0, "higher-memory"),
        ] {
            request["now"] = json!(now);
            let mut output = Vec::new();
            execute(request.to_string().as_bytes(), &mut output).unwrap();
            let decision: Value = serde_json::from_slice(&output).unwrap();
            assert_eq!(decision["host"], expected, "now={now}: {decision}");
        }
    }
}
