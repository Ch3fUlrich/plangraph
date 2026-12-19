//! File-only local inventory and bounded SSH collection. Never starts agent runtimes.
use super::agent_view_projection::{project, project_view, unavailable};
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
fn read(path: &Path) -> std::io::Result<Value> {
    let value: Value = serde_json::from_slice(&fs::read(path)?)?;
    if !value.is_object() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "expected object",
        ));
    }
    Ok(value)
}
fn children(path: &Path) -> Result<Vec<PathBuf>, String> {
    match fs::read_dir(path) {
        Ok(entries) => entries
            .map(|e| e.map(|e| e.path()).map_err(|e| e.to_string()))
            .collect(),
        Err(e) => Err(e.to_string()),
    }
}
fn local(home: &Path, state: &Path, host: &str, now: f64) -> Value {
    let (mut agents, mut failures) = (vec![], 0);
    let mut identities = std::collections::HashSet::new();
    let mut ingest = |path: PathBuf, runtime: &str, optional: bool| match read(&path) {
        Ok(source) => {
            let row = project(&source, host, Some(runtime), Some(now));
            let ended = source
                .get("ended")
                .is_some_and(|v| !v.is_null() && v != false && v != 0 && v != "");
            if !source["stopped_ts"].is_null()
                || ended
                || [
                    "done",
                    "stopped",
                    "completed",
                    "failed",
                    "cancelled",
                    "exited",
                ]
                .contains(&row["state"].as_str().unwrap_or(""))
            {
                return;
            }
            let identity = source["run_id"]
                .as_str()
                .map(|id| (Some(id.to_owned()), None))
                .unwrap_or_else(|| (None, Some(path.clone())));
            if identities.insert(identity) {
                agents.push(row);
            }
        }
        // Empty/in-progress run and job directories are absent records, not failed sources.
        // Configured state files remain required; all other read errors mean unknown.
        Err(e) if optional && e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {
            failures += 1;
        }
    };
    let mut source_errors = 0;
    let mut list = |path: &Path| {
        children(path).unwrap_or_else(|_| {
            source_errors += 1;
            vec![]
        })
    };
    list(state);
    for path in list(&state.join("runs")) {
        if fs::metadata(&path).is_ok_and(|m| !m.is_dir()) {
            continue;
        }
        ingest(path.join("record.json"), "spawner-run", true);
    }
    for path in list(&state.join("sessions")) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.ends_with(".json") && name != "_counters.json" && !name.ends_with(".ready.json") {
            ingest(path, "spawner-run", false);
        }
    }
    for path in list(&home.join(".claude/jobs")) {
        if fs::metadata(&path).is_ok_and(|m| !m.is_dir()) {
            continue;
        }
        ingest(path.join("state.json"), "claude", true);
    }
    let scan = || -> Result<(), String> {
        let config = home.join(".config/autoos/oc-l1.json");
        match read(&config) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.to_string()),
            Ok(config) => {
                let lanes = config.get("lanes").unwrap_or(&config);
                let lanes: Vec<_> = match lanes {
                    Value::Object(m) => m.values().collect(),
                    Value::Array(a) => a.iter().collect(),
                    _ => return Err("bad lanes".into()),
                };
                for lane in lanes {
                    if !lane.is_object() {
                        source_errors += 1;
                        continue;
                    }
                    if let Some(s) = lane["state_file"].as_str() {
                        let path = s
                            .strip_prefix("~/")
                            .map(|s| home.join(s))
                            .unwrap_or_else(|| s.into());
                        ingest(path, "opencode", false);
                    }
                }
            }
        }
        Ok(())
    };
    let mut scan = scan;
    if scan().is_err() {
        failures += 1;
    }
    if failures + source_errors > 0 {
        json!({"host":host,"readable":false,"reason":"source_unreadable","agents":agents})
    } else {
        json!({"host":host,"readable":true,"reason":null,"agents":agents})
    }
}
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
fn response(host: &str, bytes: &[u8]) -> Value {
    let parsed = serde_json::from_slice::<Value>(bytes);
    let Some(entry) = parsed.as_ref().ok().and_then(|v| v["hosts"].get(0)) else {
        return unavailable(host, "invalid_response");
    };
    if !entry.is_object() {
        return unavailable(host, "invalid_response");
    }
    if entry["readable"] != true {
        return unavailable(host, "source_unreadable");
    }
    let Some(rows) = entry["agents"]
        .as_array()
        .filter(|r| r.iter().all(Value::is_object))
    else {
        return unavailable(host, "invalid_response");
    };
    json!({"host":host,"readable":true,"reason":null,
        "agents":rows.iter().map(|r| project(r,host,None,None)).collect::<Vec<_>>()})
}
fn remote(host: &str, config: &Value, timeout: Duration) -> Value {
    let Some(ssh) = config["ssh"].as_str().filter(|s| !s.is_empty()) else {
        return unavailable(host, "no_route");
    };
    let Some(src) = config["spawner_src"].as_str() else {
        return unavailable(host, "invalid_response");
    };
    let mut command = format!("cd {} && ", quote(src));
    if let Some(env) = config["env_file"].as_str() {
        command += &format!("set -a && . {} && set +a && ", quote(env));
    }
    command += "pg-spawnd agents-view --json --local";
    let Ok(mut child) = pg_worker_core::host_command::child_stdin(&mut Command::new("ssh"), None)
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "--",
            ssh,
            &command,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return unavailable(host, "invalid_response");
    };
    let mut stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = vec![];
        let result = stdout.read_to_end(&mut bytes);
        let _ = tx.send((result, bytes));
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return unavailable(host, "ssh_failed");
                }
                return match rx.recv_timeout(timeout.saturating_sub(start.elapsed())) {
                    Ok((Ok(_), bytes)) => response(host, &bytes),
                    _ => unavailable(host, "timeout"),
                };
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return unavailable(host, "invalid_response");
            }
            _ if start.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return unavailable(host, "timeout");
            }
            _ => thread::sleep(Duration::from_millis(5)),
        }
    }
}
fn gather(
    entries: &serde_json::Map<String, Value>,
    timeout: Duration,
    run: impl Fn(&str, &Value, Duration) -> Value + Send + Sync + 'static,
) -> Vec<Value> {
    gather_with(entries, timeout, run, Instant::now, |_, rx, remaining| {
        rx.recv_timeout(remaining)
    })
}

fn gather_with(
    entries: &serde_json::Map<String, Value>,
    timeout: Duration,
    run: impl Fn(&str, &Value, Duration) -> Value + Send + Sync + 'static,
    now: impl Fn() -> Instant,
    mut receive: impl FnMut(
        &str,
        mpsc::Receiver<Value>,
        Duration,
    ) -> Result<Value, mpsc::RecvTimeoutError>,
) -> Vec<Value> {
    let run = std::sync::Arc::new(run);
    let deadline = now() + timeout + Duration::from_millis(250);
    let receivers: Vec<_> = entries
        .iter()
        .map(|(host, cfg)| {
            let (tx, rx) = mpsc::channel();
            let (name, cfg, run) = (host.clone(), cfg.clone(), run.clone());
            thread::spawn(move || {
                let _ = tx.send(run(&name, &cfg, timeout));
            });
            (host, rx)
        })
        .collect();
    receivers
        .into_iter()
        .map(|(host, rx)| {
            receive(host, rx, deadline.saturating_duration_since(now()))
                .unwrap_or_else(|_| unavailable(host, "timeout"))
        })
        .collect()
}
fn configured_hosts(config: &Path) -> Vec<Value> {
    hosts_with(config, remote)
}
/// The scheduled `--local` run cannot reach other hosts: it lists each configured host as
/// unknown instead of dropping it from the stored inventory.
fn local_run_hosts(config: &Path) -> Vec<Value> {
    hosts_with(config, |host, _, _| unavailable(host, "not_collected"))
}
fn hosts_with(
    config: &Path,
    run: impl Fn(&str, &Value, Duration) -> Value + Send + Sync + 'static,
) -> Vec<Value> {
    match read(config) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(_) => vec![unavailable("unknown", "source_unreadable")],
        Ok(config) => match config["hosts"].as_object() {
            Some(entries) => gather(entries, Duration::from_secs(20), run),
            None => vec![unavailable("unknown", "config_unreadable")],
        },
    }
}
fn scrub_words(home: &Path) -> PathBuf {
    std::env::var_os("PLANGRAPH_SCRUB_WORDS")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config/plangraph/scrub-words.txt"))
}
/// Publication step: the stored inventory is projected and masked again with the *current*
/// private-word list and the secret redactor, so an older file never bypasses either.
fn publish(home: &Path, words: &Path, out: &mut dyn Write) -> Result<(), String> {
    let stored =
        read(&home.join(".local/state/plangraph/agents-view.json")).map_err(|e| e.to_string())?;
    if !stored["hosts"].is_array() {
        return Err("stored inventory has no hosts array".into());
    }
    let mut view = project_view(&stored);
    super::agent_view_projection::mask_words(&mut view, words);
    writeln!(out, "{view}").map_err(|e| e.to_string())
}
pub(crate) fn execute(args: Vec<String>, out: &mut dyn Write) -> Result<(), String> {
    if args.first().is_some_and(|s| s == "--help" || s == "-h") {
        return writeln!(
            out,
            "Usage: pg-spawnd agents-view [--json] [--write] [--local] | --publish"
        )
        .map_err(|e| e.to_string());
    }
    let mut seen = std::collections::HashSet::new();
    for arg in &args {
        if !["--json", "--write", "--local", "--publish"].contains(&arg.as_str())
            || !seen.insert(arg.as_str())
        {
            return Err("unknown or duplicate flag".into());
        }
    }
    if seen.contains("--publish") && args.len() > 1 {
        return Err("--publish takes no other flag".into());
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or("missing home")?;
    if seen.contains("--publish") {
        return publish(&home, &scrub_words(&home), out);
    }
    let state = crate::state::resolve_state(None, |key| std::env::var_os(key))?;
    let host = std::env::var("HOSTNAME")
        .or_else(|_| fs::read_to_string("/etc/hostname").map(|s| s.trim().to_owned()))
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "unknown".into());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs_f64();
    let mut hosts = vec![local(&home, &state, &host, now)];
    let config = std::env::var_os("PLANGRAPH_OVERFLOW_HOSTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config/plangraph/overflow-hosts.json"));
    if !seen.contains("--local") {
        hosts.extend(configured_hosts(&config));
    } else if seen.contains("--write") {
        hosts.extend(local_run_hosts(&config));
    }
    // ISO UTC without an additional clock dependency (milliseconds are unnecessary).
    let secs = now as u64;
    let days = secs / 86400;
    let mut year = 1970;
    let mut day = days;
    let leap = |y| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    while day >= if leap(year) { 366 } else { 365 } {
        day -= if leap(year) { 366 } else { 365 };
        year += 1;
    }
    let mut month = 1;
    for length in [
        31,
        if leap(year) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ] {
        if day < length {
            break;
        }
        day -= length;
        month += 1;
    }
    let stamp = format!(
        "{year:04}-{month:02}-{:02}T{:02}:{:02}:{:02}Z",
        day + 1,
        secs / 3600 % 24,
        secs / 60 % 60,
        secs % 60
    );
    let mut data = json!({"generated_at":stamp,"hosts":hosts});
    super::agent_view_projection::mask_words(&mut data, &scrub_words(&home));
    if seen.contains("--write") {
        fs::create_dir_all(home.join(".local/state/plangraph")).map_err(|e| e.to_string())?;
        pg_worker_core::run::record_io::atomic_write_private(
            &home.join(".local/state/plangraph/agents-view.json"),
            project_view(&data).to_string().as_bytes(),
        )
        .map_err(|e| e.to_string())?;
    }
    writeln!(
        out,
        "{}",
        if seen.contains("--json") {
            data.to_string()
        } else {
            serde_json::to_string_pretty(&data).map_err(|e| e.to_string())?
        }
    )
    .map_err(|e| e.to_string())
}
#[cfg(test)]
#[path = "agent_view_tests.rs"]
mod tests;
