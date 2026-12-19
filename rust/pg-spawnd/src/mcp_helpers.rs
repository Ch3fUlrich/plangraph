//! Inventory configured helpers and reap only those attributed to an ended run.
use crate::mcp_owned::HELPER_SCOPE_ENV;
use pg_spawnd::record_file;
use pg_worker_core::run::{
    group_unix::parse_stat,
    record::{releases_ownership, run_dir, valid_run_id},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const TELEMETRY: &str = "mcp-helper-health.json";
const OWNER_ENV: &str = pg_worker_core::run::record::HELPER_OWNER_ENV;
const DEFAULT_LIMIT: usize = 128;
const DEFAULT_PATTERNS: &str =
    "@playwright/mcp,@upstash/context7-mcp,context7-mcp,graphify,graphify.serve,graphify-mcp,omnigraph-mcp,serena";
const TEST_PATTERNS: &str = "pytest,py.test,affected_tests.py,plangraph.keeper.daemon";

#[derive(Debug, Serialize, Deserialize)]
struct Signal {
    pid: u32,
    age_seconds: Option<u64>,
    cwd: Option<PathBuf>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Summary {
    count: usize,
    rss_kib: u64,
    unowned: usize,
    signalled: usize,
    signals: Vec<Signal>,
    alarm: bool,
    limit: usize,
}

/// Bound the reads of process-owned files and avoid retaining unrelated arguments.
fn read_small(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(max).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Match an executable or a complete package argument rather than a free-text substring.
fn matches_pattern(argument: &[u8], pattern: &str) -> bool {
    let Ok(argument) = std::str::from_utf8(argument) else {
        return false;
    };
    let versioned = |text: &str| {
        text == pattern
            || text
                .strip_prefix(pattern)
                .is_some_and(|suffix| suffix.starts_with('@') && suffix.len() > 1)
    };
    if versioned(argument) {
        return true;
    }
    let mut tail = argument;
    loop {
        if tail
            .strip_prefix(pattern)
            .is_some_and(|suffix| suffix.starts_with('/') || versioned(tail))
        {
            return true;
        }
        let Some((_, next)) = tail.split_once('/') else {
            return false;
        };
        tail = next;
    }
}

struct Helper {
    pid: u32,
    start: u64,
    group: u32,
    rss_kib: u64,
    owner: Option<PathBuf>,
    scope: Option<String>,
    named: bool,
}

/// Observe named helpers and, during test sweeps, processes with run ownership.
fn observe(entry: &Path, patterns: &[&str], include_owned: bool) -> Option<Helper> {
    let pid: u32 = entry.file_name()?.to_str()?.parse().ok()?;
    if pid <= 1 {
        return None;
    }
    let args = read_small(&entry.join("cmdline"), 32 * 1024).ok()?;
    let argv = args.split(|byte| *byte == 0);
    let mut first = argv.clone();
    let wrapper = first
        .next()
        .and_then(|arg| arg.rsplit(|byte| *byte == b'/').next())
        == Some(b"pg-spawnd")
        && first.next() == Some(b"mcp-owned");
    let named = argv
        .into_iter()
        .any(|arg| patterns.iter().any(|pattern| matches_pattern(arg, pattern)));
    if wrapper || (!named && !include_owned) {
        return None;
    }
    let stat = fs::read_to_string(entry.join("stat")).ok()?;
    let (state, group, start) = parse_stat(&stat)?;
    if matches!(state, 'Z' | 'X' | 'x') {
        return None;
    }
    let rss_kib = fs::read_to_string(entry.join("status"))
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|row| row.strip_prefix("VmRSS:"))?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .unwrap_or(0);
    let env = read_small(&entry.join("environ"), 128 * 1024).unwrap_or_default();
    let get = |key| {
        let key = format!("{key}=");
        env.split(|byte| *byte == 0)
            .find_map(|entry| entry.strip_prefix(key.as_bytes()))
            .and_then(|value| std::str::from_utf8(value).ok())
    };
    let owner = get(OWNER_ENV)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    let scope = get(HELPER_SCOPE_ENV).map(str::to_owned);
    if !named && owner.is_none() {
        return None;
    }
    Some(Helper {
        pid,
        start,
        group,
        rss_kib,
        owner,
        scope,
        named,
    })
}

/// Confirm a local owner's exit using its durable receipt and kernel process identity.
fn owner_exited(
    proc: &Path,
    state: &Path,
    path: &Path,
    scope: Option<&str>,
    affected_only: bool,
) -> Option<bool> {
    let path = path.canonicalize().ok()?;
    let id = path
        .parent()?
        .file_name()?
        .to_str()
        .filter(|id| valid_run_id(id))?;
    if path != run_dir(state, id).ok()?.join("record.json") {
        return None;
    }
    let row = record_file::read_json(&path).ok()?;
    if row["run_id"] != id || pg_worker_core::run::review_signal::is_origin_copy(&row) {
        return None;
    }
    let affected = row["run_kind"] == "affected-tests";
    if affected_only && !affected {
        return None;
    }
    let status = row["status"].as_str()?;
    let terminal = row["ended"].is_number() && releases_ownership(status);
    // A killed standalone runner cannot publish its terminal record.
    if !terminal && !(affected && status == "running") {
        return Some(false);
    }
    let (pid, start) = if row["run_kind"] == "fleet-session" {
        let (pid, start) = scope?.split_once('-')?;
        let pid: u32 = pid.parse().ok()?;
        let start: u64 = start.parse().ok()?;
        let receipt = path
            .parent()?
            .join("mcp-scopes")
            .join(format!("{pid}-{start}.json"));
        let wrapper = record_file::read_json(&receipt).ok()?;
        if wrapper["pid"] != pid || wrapper["start"] != start {
            return None;
        }
        (u64::from(pid), start)
    } else {
        (row["pid"].as_u64()?, row["pid_start"].as_u64()?)
    };
    if pid <= 1 {
        return None;
    }
    match fs::read_to_string(proc.join(pid.to_string()).join("stat")) {
        Ok(stat) => parse_stat(&stat)
            .map(|(state, _, current)| current != start || matches!(state, 'Z' | 'X' | 'x')),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some(true),
        Err(_) => None,
    }
}

/// Collect one host snapshot and recheck the ownership proof before stopping a helper.
fn sweep_with(
    proc: &Path,
    state: &Path,
    patterns: &[&str],
    limit: usize,
    include_owned: bool,
    mut stop: impl FnMut(u32, u64, u32) -> bool,
) -> io::Result<Summary> {
    let state = state.canonicalize()?;
    let mut summary = Summary {
        limit,
        ..Default::default()
    };
    for entry in fs::read_dir(proc)? {
        let entry = entry?;
        let Some(helper) = observe(&entry.path(), patterns, include_owned) else {
            continue;
        };
        let proof = helper.owner.as_ref().and_then(|owner| {
            owner_exited(proc, &state, owner, helper.scope.as_deref(), !helper.named)
        });
        if !helper.named && proof.is_none() {
            continue;
        }
        summary.count += 1;
        summary.rss_kib = summary.rss_kib.saturating_add(helper.rss_kib);
        match proof {
            Some(true) => {
                let cwd = fs::read_link(entry.path().join("cwd")).ok();
                if stop(helper.pid, helper.start, helper.group) {
                    summary.signalled += 1;
                    summary.signals.push(Signal {
                        pid: helper.pid,
                        age_seconds: age_seconds(proc, helper.start),
                        cwd,
                    });
                }
            }
            None => summary.unowned += 1,
            _ => {}
        }
    }
    summary.alarm = summary.count > limit;
    Ok(summary)
}

/// Read the process age from its start token and the same proc filesystem's clock.
fn age_seconds(proc: &Path, start: u64) -> Option<u64> {
    let uptime = fs::read_to_string(proc.join("uptime")).ok()?;
    let seconds = uptime
        .split_ascii_whitespace()
        .next()?
        .parse::<f64>()
        .ok()?;
    // SAFETY: sysconf reads an integer clock constant.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    (ticks > 0 && seconds.is_finite())
        .then(|| (seconds - start as f64 / ticks as f64).max(0.0) as u64)
}

/// Read the last helper sweep observation without scanning the process table during placement.
pub(crate) fn latest(state: &Path) -> Option<serde_json::Value> {
    record_file::read_json(&state.join(TELEMETRY)).ok()
}

/// Reap attributed helpers and retain one current telemetry row for this host.
pub(crate) fn execute(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let tests = args.first().is_some_and(|flag| flag == "--test-processes");
    let args = if tests { &args[1..] } else { args };
    let explicit = match args {
        [] => None,
        [flag, path] if flag == "--state" => Some(path.as_str()),
        _ => {
            return Err(
                "usage: pg-spawnd mcp-helper-sweep [--test-processes] [--state PATH]".into(),
            )
        }
    };
    let state = crate::state::resolve_state(explicit, |key| std::env::var_os(key))?;
    pg_worker_core::run::record_io::ensure_private_dir(&state)
        .map_err(|error| error.to_string())?;
    let (pattern_env, default_patterns, telemetry) = if tests {
        (
            "PG_TEST_PROCESS_PATTERNS",
            TEST_PATTERNS,
            "test-process-health.json",
        )
    } else {
        ("PG_MCP_HELPER_PATTERNS", DEFAULT_PATTERNS, TELEMETRY)
    };
    let patterns = std::env::var(pattern_env).unwrap_or_else(|_| default_patterns.into());
    let patterns: Vec<_> = patterns
        .split(',')
        .map(str::trim)
        .filter(|pattern| !pattern.is_empty())
        .collect();
    let limit = std::env::var("PG_MCP_HELPER_LIMIT")
        .ok()
        .map(|value| value.parse::<usize>())
        .transpose()
        .map_err(|_| "invalid PG_MCP_HELPER_LIMIT")?
        .unwrap_or(DEFAULT_LIMIT);
    let rss_limit = std::env::var("PG_MCP_HELPER_RSS_LIMIT_MIB")
        .ok()
        .map(|value| value.parse::<u64>())
        .transpose()
        .map_err(|_| "invalid PG_MCP_HELPER_RSS_LIMIT_MIB")?
        .unwrap_or(8192);
    let mut summary = sweep_with(
        Path::new("/proc"),
        &state,
        &patterns,
        limit,
        tests,
        |pid, start_time, group| {
            use pg_spawnd::session::round_signal::{signal_member, Member};
            signal_member(
                &Member {
                    pid,
                    start_time,
                    group,
                },
                libc::SIGKILL,
            )
        },
    )
    .map_err(|error| error.to_string())?;
    summary.alarm |= summary.rss_kib > rss_limit.saturating_mul(1024);
    let report = serde_json::json!({
        "host": pg_worker_core::cargo_pool::host_name(),
        "observed_at": pg_worker_core::run::finalize::now(),
        "helpers": summary,
        "rss_limit_mib": rss_limit,
    });
    let bytes = serde_json::to_vec(&report).map_err(|error| error.to_string())?;
    pg_worker_core::run::record_io::atomic_write_private(&state.join(telemetry), &bytes)
        .map_err(|error| error.to_string())?;
    writeln!(out, "{report}").map_err(|error| error.to_string())
}

#[cfg(test)]
#[path = "mcp_helpers_tests.rs"]
mod tests;
