//! Hourly RAM evidence from the fleet readiness cache, stored beside run records.
use chrono::{DateTime, TimeDelta, Utc};
use pg_spawnd::record_file::{read_json, ReadError};
use pg_worker_core::{
    hosts::{HostEntry, HostRegistry, Role},
    lockfile,
    run::record_io::{atomic_write_private, ensure_private_dir},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::SystemTime,
};

const DIR: &str = "placement-admission";
const VERSION: u32 = 1;
const HOUR_SECONDS: i64 = 3600;
// Match host_ready.fresh; the cache's checked_at, rather than its mtime, dates the evidence.
const MAX_AGE: TimeDelta = TimeDelta::seconds(600);

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Ready,
    Missing,
    Invalid,
    Stale,
    PreviousHour,
    Future,
    MissingMemory,
    FailedReadiness,
    NotWriter,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct HostSample {
    pub host: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    pub free_mb: Option<u64>,
    pub floor_mb: u64,
    status: Status,
}

impl HostSample {
    pub fn admitting_memory(&self) -> Option<u64> {
        self.free_mb
            .filter(|&free| self.status == Status::Ready && free >= self.floor_mb)
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct Snapshot {
    version: u32,
    hour: i64,
    sampled_at: i64,
    pub hosts: Vec<HostSample>,
}

pub(crate) fn hour(timestamp: i64) -> Option<i64> {
    timestamp.checked_sub(timestamp.rem_euclid(HOUR_SECONDS))
}

pub(crate) fn execute(state: &Path) -> Result<Snapshot, String> {
    let registry = crate::worker_liveness::registry()?;
    // The readiness producer uses this HOME-relative path even with a separate run state.
    let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = std::env::var_os(home_key)
        .filter(|home| !home.is_empty())
        .ok_or("cannot resolve host-ready directory")?;
    let readiness = Path::new(&home).join(".local/state/plangraph/host-ready");
    sample(state, &readiness, &registry, || {
        DateTime::from(SystemTime::now())
    })
}

fn sample(
    state: &Path,
    readiness: &Path,
    registry: &HostRegistry,
    clock: impl FnOnce() -> DateTime<Utc>,
) -> Result<Snapshot, String> {
    let regular = crate::health_report_rows::regular;
    let io = |error: std::io::Error| format!("placement admission: {error}");
    let dir = state.join(DIR);
    regular(state, true).map_err(|error| error.to_string())?;
    regular(&dir, true).map_err(|error| error.to_string())?;
    regular(readiness, true).map_err(|error| error.to_string())?;
    ensure_private_dir(&dir).map_err(io)?;
    // Serialize sampling so an overlapping invocation cannot replace a newer snapshot.
    let lock = dir.join("sample.lock");
    regular(&lock, false).map_err(|error| error.to_string())?;
    let _guard = lockfile::try_lock(&lock)
        .map_err(|error| format!("placement admission lock: {error}"))?
        .ok_or("placement admission sampler already running")?;
    let now = clock();
    let sampled_at = now.timestamp();
    let hour = hour(sampled_at).ok_or("placement admission clock out of range")?;
    let hosts = registry
        .hosts
        .iter()
        .map(|host| {
            let (free_mb, status) = measure(readiness, host, now, hour);
            HostSample {
                host: host.id.clone(),
                aliases: host.aliases.clone(),
                free_mb,
                floor_mb: host.caps.mem_floor_mb,
                status,
            }
        })
        .collect();
    let snapshot = Snapshot {
        version: VERSION,
        hour,
        sampled_at,
        hosts,
    };
    let path = dir.join(format!("{hour}.json"));
    regular(&path, false).map_err(|error| error.to_string())?;
    let bytes = serde_json::to_vec(&snapshot).map_err(|error| error.to_string())?;
    atomic_write_private(&path, &bytes).map_err(io)?;
    Ok(snapshot)
}

fn measure(
    readiness: &Path,
    host: &HostEntry,
    now: DateTime<Utc>,
    current_hour: i64,
) -> (Option<u64>, Status) {
    let row = match read_json(&readiness.join(format!("{}.json", host.id))) {
        Ok(row) if row["host"] == host.id => row,
        Err(ReadError::Missing) => return (None, Status::Missing),
        _ => return (None, Status::Invalid),
    };
    let Some(checked_at) = row["checked_at"]
        .as_str()
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
    else {
        return (None, Status::Invalid);
    };
    let age = now.signed_duration_since(checked_at);
    if age < TimeDelta::zero() {
        return (None, Status::Future);
    }
    if hour(checked_at.timestamp()) != Some(current_hour) {
        return (None, Status::PreviousHour);
    }
    if age > MAX_AGE {
        return (None, Status::Stale);
    }
    let Some(free_mb) = row["mem_available_mb"].as_u64() else {
        return (None, Status::MissingMemory);
    };
    let status = match row["ok"].as_bool() {
        Some(true) if host.roles.contains(&Role::Implement) && host.caps.max_writers > 0 => {
            Status::Ready
        }
        Some(true) => Status::NotWriter,
        Some(false) => Status::FailedReadiness,
        None => return (None, Status::Invalid),
    };
    (Some(free_mb), status)
}

pub(crate) fn read(
    state: &Path,
    since: i64,
    until: i64,
) -> Result<BTreeMap<i64, Snapshot>, String> {
    let dir = state.join(DIR);
    crate::health_report_rows::regular(&dir, true).map_err(|error| error.to_string())?;
    let files = match std::fs::read_dir(dir) {
        Ok(files) => files,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(format!("placement admission: {error}")),
    };
    let mut snapshots = BTreeMap::new();
    for file in files {
        let path = file
            .map_err(|error| format!("placement admission: {error}"))?
            .path();
        let Some(bucket) = path
            .file_name()
            .and_then(|name| name.to_str()?.strip_suffix(".json"))
            .and_then(|name| name.parse::<i64>().ok().filter(|n| n.to_string() == name))
        else {
            continue;
        };
        if hour(bucket) != Some(bucket)
            || bucket.saturating_add(HOUR_SECONDS) <= since
            || bucket >= until
        {
            continue;
        }
        let invalid = || format!("invalid placement admission snapshot for hour {bucket}");
        let snapshot: Snapshot = match read_json(&path) {
            Ok(raw) => serde_json::from_value::<Snapshot>(raw).map_err(|_| invalid())?,
            Err(ReadError::Missing) => continue,
            Err(ReadError::Invalid) => return Err(invalid()),
        };
        let mut names = BTreeSet::new();
        if snapshot.version != VERSION
            || snapshot.hour != bucket
            || hour(snapshot.sampled_at) != Some(bucket)
            || snapshot
                .hosts
                .iter()
                .any(|row| row.host.is_empty() || !names.insert(&row.host))
        {
            return Err(invalid());
        }
        if (since..until).contains(&snapshot.sampled_at) {
            snapshots.insert(bucket, snapshot);
        }
    }
    Ok(snapshots)
}

#[cfg(test)]
#[path = "placement_admission_tests.rs"]
mod tests;
