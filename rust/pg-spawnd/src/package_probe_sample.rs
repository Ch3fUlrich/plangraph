//! Read package evidence on the owning host without sending input to the writer.
use pg_spawnd::record_file::{open_record, MAX_RECORD_BYTES};
use pg_worker_core::{disk_runtime, host_command, host_probe, redact};
use serde_json::{json, Value};
use std::{
    fs,
    io::Read,
    path::Path,
    process::Command,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Take the host-side sample; unavailable evidence remains null or unknown.
pub(super) fn collect(dir: &Path, record: &Value, host: &str, end: Instant) -> Value {
    let repo = record["cwd"]
        .as_str()
        .or_else(|| record["placed_checkout"].as_str())
        .or_else(|| record["repo"].as_str())
        .map(Path::new);
    let log = ["native.log", "live.log"]
        .into_iter()
        .find_map(|name| stamp(&dir.join(name)));
    let status = record["writer_status_path"]
        .as_str()
        .map(Path::new)
        .and_then(status_summary)
        .or_else(|| repo.and_then(|path| status_summary(&path.join("reviews/status.txt"))));
    let base = record["run_worktree"]["base_sha"]
        .as_str()
        .or_else(|| record["admitted_base_sha"].as_str())
        .or_else(|| record["base_sha"].as_str())
        .filter(|sha| {
            matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
    let head = repo.and_then(|repo| git(repo, &["rev-parse", "--verify", "HEAD"], end));
    let ahead = repo
        .zip(base)
        .zip(head.as_deref())
        .and_then(|((repo, base), head)| {
            git(
                repo,
                &["rev-list", "--count", &format!("{base}..{head}")],
                end,
            )?
            .parse::<u64>()
            .ok()
        });
    json!({
        "run_id":record["run_id"], "host":host, "sample_ms":millis(SystemTime::now()),
        "started":record["started"], "ended":record["ended"], "status":record["status"],
        "process":process_state(dir, record), "agent":agent_state(record, end),
        "log":log, "status_file":status, "head":head, "commits_ahead":ahead,
        "capacity":host_probe::probe(host).ok(),
        "free_disk_bytes":disk_runtime::disk_usage(repo.filter(|path| path.is_dir()).unwrap_or(dir)).ok(),
    })
}

/// Use capped Git calls because the probe runs inside an MCP wait budget.
fn git(repo: &Path, args: &[&str], end: Instant) -> Option<String> {
    if Instant::now() >= end {
        return None;
    }
    let bytes = host_command::output_before(
        Command::new("git").current_dir(repo).args(args),
        Duration::from_secs(3),
        Some(end),
    )
    .ok()?;
    Some(std::str::from_utf8(&bytes).ok()?.trim().to_owned())
}

/// Report timestamps with one unit on Linux and Windows.
fn millis(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis()
        .try_into()
        .ok()
}

/// Observe log growth without reading or returning writer transcripts.
fn stamp(path: &Path) -> Option<Value> {
    let metadata = fs::symlink_metadata(path).ok()?;
    metadata.is_file().then(|| {
        json!({
            "bytes":metadata.len(), "mtime_ms":metadata.modified().ok().and_then(millis),
        })
    })
}

/// Count only exact status markers and redact the final line.
fn status_summary(path: &Path) -> Option<Value> {
    let mut text = String::new();
    open_record(path)
        .ok()?
        .take(MAX_RECORD_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() as u64 > MAX_RECORD_BYTES {
        return None;
    }
    let mut counts = [0_u64; 3];
    let mut last = "";
    let mut all_done = false;
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        last = line;
        all_done |= line == "ALL DONE";
        for (count, prefix) in counts.iter_mut().zip(["DONE ", "SKIPPED ", "REFUTED "]) {
            *count += u64::from(line.starts_with(prefix));
        }
    }
    Some(
        json!({"done":counts[0],"skipped":counts[1],"refuted":counts[2],
        "last_line":redact::redacted_tail(last, 1, 512),"all_done":all_done,"file":stamp(path)}),
    )
}

/// Consult Herdr only when a launcher supplied its exact pane identity.
fn agent_state(record: &Value, end: Instant) -> Option<String> {
    if !matches!(record["status"].as_str(), Some("running" | "needs_input"))
        || record["ended"].is_number()
    {
        return None;
    }
    let pane = record["herdr_pane_id"].as_str().filter(|pane| {
        !pane.starts_with('-')
            && !pane.is_empty()
            && pane.len() <= 128
            && pane
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_:.".contains(&byte))
    })?;
    if Instant::now() >= end {
        return None;
    }
    let bytes = host_command::output_before(
        Command::new("herdr").args(["agent", "get", pane]),
        Duration::from_secs(3),
        Some(end),
    )
    .ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let status = value["status"]
        .as_str()
        .or_else(|| value["agent"]["status"].as_str())
        .or_else(|| value["result"]["status"].as_str())?;
    matches!(status, "working" | "idle" | "done" | "blocked" | "unknown").then(|| status.to_owned())
}

/// Use launch-recorded process identity and only call a missing owner dead when proven.
fn process_state(dir: &Path, record: &Value) -> &'static str {
    if !matches!(record["status"].as_str(), Some("running" | "needs_input")) {
        return "unknown";
    }
    #[cfg(target_os = "linux")]
    if crate::records::reap::local_owner_gone(record, dir) {
        return "gone";
    }
    #[cfg(not(target_os = "linux"))]
    let _ = dir;
    let identity = |pid: &Value, start: &Value| {
        let pid = u32::try_from(pid.as_u64()?).ok()?;
        (pid > 0).then_some((pid, start.as_u64()?))
    };
    let native = identity(&record["pid"], &record["pid_start"]);
    let supervised = identity(&record["supervisor_pid"], &record["supervisor_pid_start"]);
    for (pid, start) in [native, supervised].into_iter().flatten() {
        #[cfg(target_os = "linux")]
        let actual = pg_worker_core::run::group_unix::proc_start_time(Path::new("/proc"), pid);
        #[cfg(windows)]
        let actual = pg_worker_core::run::group_windows::creation_time(pid);
        #[cfg(not(any(target_os = "linux", windows)))]
        let actual = {
            let _ = pid;
            None
        };
        if actual == Some(start) {
            return "alive";
        }
        #[cfg(windows)]
        if (actual.is_some() || windows_pid_gone(pid)) && record["run_kind"] == "native-codex" {
            return "gone";
        }
    }
    "unknown"
}

/// Distinguish a vanished Windows PID from an unreadable process identity.
#[cfg(windows)]
fn windows_pid_gone(pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INVALID_PARAMETER},
        System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    // SAFETY: read-only process access, with the returned handle closed on success.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        std::io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32)
    } else {
        // SAFETY: handle is valid and owned by this function.
        unsafe { CloseHandle(handle) };
        false
    }
}
