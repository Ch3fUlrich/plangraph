//! Cargo file-lock wait telemetry: per-run samples, a stderr tracker and per-host summaries.
use crate::run::record_io::append_private;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io, path::Path};

const LOCK_WAIT_LOG: &str = "cargo-pool-lock-waits.jsonl";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LockWaitSample {
    pub host: String,
    pub run_id: String,
    pub slot: usize,
    pub build_ms: u64,
    pub lock_wait_ms: u64,
    pub blocking_events: u64,
    pub ts: u64,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LockWaitSummary {
    pub builds: u64,
    pub build_ms: u64,
    pub lock_wait_ms: u64,
    pub blocking_events: u64,
}

impl LockWaitSummary {
    pub fn lock_wait_ratio(&self) -> f64 {
        if self.build_ms == 0 {
            0.0
        } else {
            self.lock_wait_ms as f64 / self.build_ms as f64
        }
    }
}

pub fn count_cargo_lock_waits(stderr: &str) -> u64 {
    stderr.lines().filter(|line| is_blocking(line)).count() as u64
}

pub fn record_lock_wait(state: &Path, sample: &LockWaitSample) -> io::Result<()> {
    fs::create_dir_all(state)?;
    let mut line = serde_json::to_string(sample).map_err(io::Error::other)?;
    line.push('\n');
    append_private(&state.join(LOCK_WAIT_LOG), line.as_bytes())
}

pub fn summarize_lock_waits(state: &Path) -> io::Result<BTreeMap<String, LockWaitSummary>> {
    summarize_since(state, None)
}

/// Summarize measured Cargo time for the given observation window.
pub fn summarize_recent_lock_waits(
    state: &Path,
    now: u64,
) -> io::Result<BTreeMap<String, LockWaitSummary>> {
    summarize_since(state, Some(now))
}

fn summarize_since(
    state: &Path,
    now: Option<u64>,
) -> io::Result<BTreeMap<String, LockWaitSummary>> {
    let path = state.join(LOCK_WAIT_LOG);
    let content = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e),
    };
    let mut summary: BTreeMap<String, LockWaitSummary> = BTreeMap::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let sample: LockWaitSample = serde_json::from_str(trimmed).map_err(io::Error::other)?;
        if now.is_some_and(|now| sample.ts > now || now - sample.ts > 3600) {
            continue;
        }
        let entry = summary.entry(sample.host).or_default();
        entry.builds += 1;
        entry.build_ms += sample.build_ms;
        entry.lock_wait_ms += sample.lock_wait_ms;
        entry.blocking_events += sample.blocking_events;
    }
    Ok(summary)
}

const BLOCKING: [&str; 2] = [
    "Blocking waiting for file lock on build directory",
    "Blocking waiting for file lock on artifact directory",
];

fn is_blocking(line: &str) -> bool {
    BLOCKING.iter().any(|m| line.contains(m))
}

/// Measures Cargo lock waits from timestamped stderr lines: a wait starts at a
/// "Blocking waiting for file lock" line and ends at the next other line (Cargo
/// prints its next status line once it holds the lock) or at `finish`.
#[derive(Debug, Default)]
pub struct LockWaitTracker {
    blocking_events: u64,
    lock_wait_ms: u64,
    waiting_since: Option<u64>,
}

impl LockWaitTracker {
    pub fn observe(&mut self, line: &str, at_ms: u64) {
        if is_blocking(line) {
            self.blocking_events += 1;
            self.waiting_since.get_or_insert(at_ms);
        } else if let Some(since) = self.waiting_since.take() {
            self.lock_wait_ms += at_ms.saturating_sub(since);
        }
    }

    /// Close an open wait at `end_ms`; returns `(blocking_events, lock_wait_ms)`.
    pub fn finish(mut self, end_ms: u64) -> (u64, u64) {
        if let Some(since) = self.waiting_since.take() {
            self.lock_wait_ms += end_ms.saturating_sub(since);
        }
        (self.blocking_events, self.lock_wait_ms)
    }
}

/// Name of this host for per-host samples; `unknown` when the kernel does not say.
pub fn host_name() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

/// One fast-check admission wait. The same row is updated when a slot is granted or refused.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckQueueWait {
    pub host: String,
    pub run_id: String,
    pub pid: u32,
    #[serde(default)]
    pub process_start: Option<u64>,
    pub started: u64,
    pub finished: Option<u64>,
    pub waited_ms: u64,
    pub queued_on: Vec<CheckQueueHolder>,
}

/// A leased check slot and the process recorded by the existing Cargo pool lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckQueueHolder {
    pub lock_path: std::path::PathBuf,
    pub pid: Option<u32>,
    pub run_id: Option<String>,
}

/// Publish the current wait or its final duration at its stable per-run location.
pub fn record_check_queue(state: &Path, row: &CheckQueueWait) -> io::Result<()> {
    let directory = state.join("cargo-check-waits");
    crate::run::record_io::ensure_private_dir(&directory)?;
    let path = directory.join(format!("{}-{}.json", row.pid, row.started));
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut recorded = row.clone();
    #[cfg(target_os = "linux")]
    if recorded.finished.is_none() && recorded.process_start.is_none() {
        recorded.process_start =
            crate::run::group_unix::proc_start_time(Path::new("/proc"), row.pid);
    }
    let bytes = serde_json::to_vec(&recorded).map_err(io::Error::other)?;
    crate::run::record_io::atomic_write_private(&path, &bytes)
}

/// Individual unreadable rows may reduce coverage without hiding the other waits.
#[derive(Default)]
pub struct QueueObservation {
    pub waits: Vec<CheckQueueWait>,
    pub unreadable: usize,
}

/// Read the usable admission records for the native writer's evidence.
pub fn check_queue_waits(state: &Path, now: u64) -> io::Result<Vec<CheckQueueWait>> {
    observe_check_queue(state, now).map(|observation| observation.waits)
}

/// Read active and last-hour waits, retaining at most seven days of inactive records.
pub fn observe_check_queue(state: &Path, now: u64) -> io::Result<QueueObservation> {
    const HOUR: u64 = 3_600;
    const RETENTION: u64 = 7 * 86_400;
    let directory = state.join("cargo-check-waits");
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound && state.is_dir() => {
            return Ok(QueueObservation::default())
        }
        Err(e) => return Err(e),
    };
    let mut observation = QueueObservation::default();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file() || path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let row = fs::File::open(&path).and_then(|file| {
            serde_json::from_reader::<_, CheckQueueWait>(file).map_err(io::Error::other)
        });
        let row = match row {
            Ok(row) => row,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                observation.unreadable += 1;
                continue;
            }
        };
        let active = match (row.finished, row.process_start) {
            (None, Some(_)) => match check_process_alive(&row) {
                Ok(active) => active,
                Err(_) => {
                    observation.unreadable += 1;
                    continue;
                }
            },
            (None, None) => {
                // An older row has no usable process identity. Its PID alone is not evidence.
                observation.unreadable += 1;
                false
            }
            (Some(_), _) => false,
        };
        let last = row.finished.unwrap_or(row.started);
        if !active && now.saturating_sub(last) > RETENTION {
            if let Err(error) = fs::remove_file(path) {
                if error.kind() != io::ErrorKind::NotFound {
                    observation.unreadable += 1;
                }
            }
        } else if active
            || row
                .finished
                .is_some_and(|end| now >= end && now - end <= HOUR)
        {
            observation.waits.push(row);
        }
    }
    Ok(observation)
}

/// Verify the process identity of an unfinished admission without trusting a reused PID.
fn check_process_alive(row: &CheckQueueWait) -> io::Result<bool> {
    #[cfg(target_os = "linux")]
    {
        use crate::slots::{GroupLiveness, LinuxLiveness, ProcessState};
        let start = row
            .process_start
            .ok_or_else(|| io::Error::other("check queue process identity unavailable"))?;
        match LinuxLiveness::host().process_state(row.pid, start) {
            ProcessState::Alive => Ok(true),
            ProcessState::Dead => Ok(false),
            ProcessState::Unknown => {
                Err(io::Error::other("check queue process liveness unavailable"))
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = row;
        Err(io::Error::other("check queue process liveness unsupported"))
    }
}
