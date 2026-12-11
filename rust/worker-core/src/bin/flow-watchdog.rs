#[path = "flow_watchdog_hosts/mod.rs"]
mod hosts;
#[path = "flow_watchdog_quiet/mod.rs"]
mod quiet;
#[path = "flow_watchdog_review/mod.rs"]
mod review;
#[cfg(target_os = "linux")]
#[path = "flow_watchdog_stale_shells/mod.rs"]
mod stale_shells;
#[path = "flow_watchdog_stuck/mod.rs"]
mod stuck;
#[path = "flow_watchdog_writer/mod.rs"]
mod writer;
include!("flow_watchdog_stuck/legacy_tests.rs");
// Deterministic flow checks; host collectors supply a single JSON snapshot.
use serde::Deserialize;
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
};
#[derive(Deserialize)]
struct Snapshot {
    #[serde(default)]
    writer_activity: Option<writer::Activity>,
    #[serde(default)]
    review_leg_activity: Option<review::Activity>,
    #[serde(default)]
    host_idle_capacity: pg_worker_core::host_idle::Snapshot,
    #[serde(default)]
    host_idle_observed_at: Option<u64>,
    #[serde(skip)]
    idle_capacity: Vec<pg_worker_core::host_idle::Capacity>,
    #[serde(skip)]
    disks: Vec<hosts::Row>,
    #[serde(default)]
    hosts: Vec<hosts::Host>,
    #[serde(flatten)]
    stuck: stuck::Snapshot,
    #[serde(flatten)]
    session_activity: quiet::Reader,
    pace: f64,
    budget: f64,
    ci_failed: u64,
    ci_total: u64,
    infra_failed: u64,
    review_age_hours: f64,
    review_rounds: u64,
    critical_idle_hours: f64,
    coding_vm_runs: u64,
    worker_idle: bool,
    host_drift: bool,
    closes_recent: u64,
    closes_previous: u64,
}
struct Alert {
    message: String,
    active: String,
    recipient: Option<String>,
}
impl From<String> for Alert {
    fn from(message: String) -> Self {
        Self {
            active: message.clone(),
            message,
            recipient: None,
        }
    }
}
fn pace(s: &Snapshot) -> bool {
    s.pace > s.budget
}
fn ci(s: &Snapshot) -> bool {
    let total = s.ci_total.saturating_sub(s.infra_failed);
    total > 0 && s.ci_failed.saturating_sub(s.infra_failed) as f64 / total as f64 > 0.1
}
fn age(s: &Snapshot) -> bool {
    s.review_age_hours > 24.0
}
fn rounds(s: &Snapshot) -> bool {
    s.review_rounds > 3
}
fn critical(s: &Snapshot) -> bool {
    s.critical_idle_hours > 12.0
}
fn placement(s: &Snapshot) -> bool {
    s.coding_vm_runs > 0 && s.worker_idle
}
fn drift(s: &Snapshot) -> bool {
    s.host_drift
}
fn closes(s: &Snapshot) -> bool {
    s.closes_recent < s.closes_previous
}
fn findings(s: &Snapshot) -> Vec<&'static str> {
    type Check = (&'static str, fn(&Snapshot) -> bool);
    let checks: [Check; 8] = [
        ("claude-pace", pace),
        ("ci-fail-rate", ci),
        ("review-age", age),
        ("review-rounds", rounds),
        ("critical-path-idle", critical),
        ("placement", placement),
        ("host-drift", drift),
        ("closes-trend", closes),
    ];
    checks
        .into_iter()
        .filter_map(|(name, check)| check(s).then_some(name))
        .collect()
}
fn atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, text)?;
    fs::rename(tmp, path)
}
fn deliver(variable: &str, event: &str) -> Result<bool, Box<dyn std::error::Error>> {
    let Ok(value) = std::env::var(variable) else {
        return Ok(false);
    };
    let argv: Vec<String> = serde_json::from_str(&value)?;
    let (program, args) = argv.split_first().ok_or("empty delivery argv")?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    let written = child
        .stdin
        .take()
        .ok_or("missing stdin")?
        .write_all(event.as_bytes());
    if !child.wait()?.success() {
        return Ok(false);
    }
    written?;
    Ok(true)
}
fn budget_identity(line: &str) -> Option<(&str, &str)> {
    let mut parts = line.split_whitespace();
    (parts.next()? == "TURN-BUDGET").then_some((parts.next()?, parts.next()?))
}
fn pending_event(path: &Path) -> Option<serde_json::Value> {
    const FILE_MAX: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(FILE_MAX + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > FILE_MAX {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        return Err("usage: flow-watchdog SNAPSHOT.json STATE_DIR".into());
    }
    let dir = Path::new(&args[2]);
    fs::create_dir_all(dir)?;
    let pending = dir.join("pending.json");
    let queue_path = dir.join("queue.json");
    let mut queue: Vec<serde_json::Value> = match fs::read(&queue_path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    let names = hosts::Names::load();
    let stored = fs::read_to_string(dir.join("active")).unwrap_or_default();
    let mut previous = hosts::canonical(&stored, &names);
    // A disk event queued before its key reached `active` (a crash between the two writes) is
    // committed first, so neither this snapshot nor the queue drain can lose it or queue it again.
    previous = hosts::reconcile(&previous, &queue);
    if previous != stored {
        atomic(&dir.join("active"), &previous)?;
    }
    let validated = (|| -> Result<Snapshot, Box<dyn std::error::Error>> {
        let mut s: Snapshot = serde_json::from_slice(&fs::read(&args[1])?)?;
        s.idle_capacity = s.host_idle_capacity.capacity()?;
        for host in &s.hosts {
            host.validate()?;
        }
        s.disks = hosts::observe(&s.hosts, &names, dir);
        if s.infra_failed > s.ci_failed || s.ci_failed > s.ci_total {
            return Err("inconsistent CI counts".into());
        }
        if s.budget <= 0.0 {
            return Err("budget must be positive".into());
        }
        Ok(s)
    })();
    if let Err(e) = &validated {
        eprintln!("FLOW-WATCHDOG: invalid snapshot: {e}");
    }
    let mut messages = match &validated {
        Ok(s) => {
            let mut messages = s.stuck.messages();
            let host_alerts = hosts::messages(&s.hosts, &s.disks, &previous);
            let legacy = findings(s).join(",");
            if !legacy.is_empty() {
                messages.insert(0, legacy);
            }
            let mut alerts: Vec<Alert> = messages.into_iter().map(Alert::from).collect();
            alerts.extend(host_alerts.into_iter().map(|(active, message)| Alert {
                active,
                message,
                recipient: None,
            }));
            alerts.extend(s.idle_capacity.iter().map(|row| {
                let message = row.message();
                println!("{message}");
                Alert {
                    active: format!("host-idle {}", row.host),
                    message,
                    recipient: None,
                }
            }));
            alerts.extend(s.session_activity.alerts());
            alerts.extend(s.writer_activity.iter().flat_map(writer::Activity::alerts));
            alerts.extend(
                s.review_leg_activity
                    .as_ref()
                    .and_then(review::Activity::alert),
            );
            alerts
        }
        Err(_) => vec![Alert::from("invalid snapshot".to_owned())],
    };
    let writer_capacity = validated.as_ref().ok().and_then(|s| {
        s.host_idle_observed_at
            .map(|at| (at, s.idle_capacity.as_slice()))
    });
    match stuck::writer_host_idle_alerts(dir, writer_capacity) {
        Ok(alerts) => messages.extend(alerts),
        Err(error) => eprintln!("FLOW-WATCHDOG: writer host idle tracking failed: {error}"),
    }
    #[cfg(target_os = "linux")]
    if let Some(root) = std::env::var_os("PLANGRAPH_WATCHDOG_PROC_ROOT") {
        messages.extend(stale_shells::alerts(Path::new(&root)));
    }
    if let Some(state) = std::env::var_os("PLANGRAPH_TURN_BUDGET_STATE_DIR") {
        let now = std::env::var("PLANGRAPH_TURN_BUDGET_NOW")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs()
            });
        messages.extend(
            pg_worker_core::turn_budget::read_alerts(Path::new(&state), now)
                .into_iter()
                .map(Alert::from),
        );
    }
    let active = messages
        .iter()
        .map(|alert| alert.active.as_str())
        // A missing observation does not clear an active alert.
        .chain(previous.lines().filter(|line| {
            (hosts::is_host_line(line) && validated.is_err())
                || validated
                    .as_ref()
                    .is_ok_and(|s| hosts::retained(line, &s.disks))
                || (line.starts_with("busy-quiet ") && validated.is_err())
                || (line.starts_with("writer-idle ")
                    && validated
                        .as_ref()
                        .map_or(true, |s| s.writer_activity.is_none()))
                || (line.starts_with("review-leg-unserved ")
                    && validated
                        .as_ref()
                        .map_or(true, |s| s.review_leg_activity.is_none()))
        }))
        .collect::<Vec<_>>()
        .join("\n");
    if active != previous {
        // Retire what recovered before queueing anything: a later crossing is a new transition.
        let recovered = hosts::recovered(&previous, &active);
        if hosts::settle(&mut queue, &recovered) {
            atomic(&queue_path, &serde_json::to_string(&queue)?)?;
        }
        hosts::record_recoveries(dir, &recovered)?;
        for alert in &messages {
            let message = &alert.active;
            if let Some(identity) = budget_identity(message) {
                if queue.iter().any(|event| {
                    event["active"].as_str().and_then(budget_identity) == Some(identity)
                }) {
                    // Compact any old count-keyed duplicates while preserving
                    // the oldest event and its per-channel acknowledgements.
                    let mut seen = false;
                    queue.retain(|event| {
                        if event["active"].as_str().and_then(budget_identity) != Some(identity) {
                            return true;
                        }
                        !std::mem::replace(&mut seen, true)
                    });
                    let event = queue
                        .iter_mut()
                        .find(|event| {
                            event["active"].as_str().and_then(budget_identity) == Some(identity)
                        })
                        .unwrap(); // retain preserves the first matching identity
                    event["message"] = message.clone().into();
                    event["active"] = message.clone().into();
                    atomic(&queue_path, &serde_json::to_string(&queue)?)?;
                    if let Some(mut event) = pending_event(&pending) {
                        if event["active"].as_str().and_then(budget_identity) == Some(identity) {
                            event["message"] = message.clone().into();
                            event["active"] = message.clone().into();
                            atomic(&pending, &event.to_string())?;
                        }
                    }
                    continue;
                }
            }
            if previous.lines().any(|line| {
                line == message
                    || (budget_identity(message).is_some()
                        && budget_identity(line) == budget_identity(message))
            }) {
                continue;
            }
            if message.starts_with("writer-host-idle ")
                && queue
                    .iter()
                    .any(|event| event["active"] == message.as_str())
            {
                // The alert survived a stop after queueing and before writing the active keys.
                continue;
            }
            let line = if message.starts_with("TURN-BUDGET ") {
                message.clone()
            } else {
                format!("FLOW-WATCHDOG: {}", alert.message)
            };
            let recipient = alert.recipient.as_deref().unwrap_or("routing");
            let mut event = serde_json::json!({"kind":"alert", "recipient":recipient,
                "message":line, "active":message});
            if hosts::is_disk_key(message) {
                if hosts::queued(&queue, message) {
                    continue;
                }
                event["transition"] = hosts::next_transition(dir, message)?.into();
            }
            queue.push(event);
            atomic(&queue_path, &serde_json::to_string(&queue)?)?;
        }
        atomic(&dir.join("active"), &active)?;
    }
    // Routing advances independently of the oldest push retry. Persist each ack.
    for i in 0..queue.len() {
        if queue[i]["routing_done"] != true
            && !(i == 0 && pending.exists() && dir.join("routing.ok").exists())
            && deliver("PLANGRAPH_WATCHDOG_DELIVERY", &queue[i].to_string()).unwrap_or(false)
        {
            queue[i]["routing_done"] = true.into();
            atomic(&queue_path, &serde_json::to_string(&queue)?)?;
            if let Some(mut event) = (i == 0).then(|| pending_event(&pending)).flatten() {
                let identity = queue[i]["active"].as_str().and_then(budget_identity);
                if identity.is_some()
                    && event["active"].as_str().and_then(budget_identity) == identity
                {
                    event["routing_done"] = true.into();
                    atomic(&pending, &event.to_string())?;
                    atomic(&dir.join("routing.ok"), "ok")?;
                }
            }
        }
    }
    // Keep the pending head and the newest transitions; overflow is explicit.
    if queue.len() > 256 {
        queue.drain(1..queue.len() - 255);
        eprintln!("FLOW-WATCHDOG: backlog capped at 256 events; oldest queued transitions dropped");
        atomic(&queue_path, &serde_json::to_string(&queue)?)?;
    }
    loop {
        if !pending.exists() {
            let Some(event) = queue.first() else { break };
            // Reset checkpoints before publishing an event. A crash may duplicate,
            // but cannot acknowledge a fresh event using stale checkpoints.
            for channel in ["routing.ok", "push.ok"] {
                match fs::remove_file(dir.join(channel)) {
                    Ok(()) => (),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                    Err(e) => return Err(format!("reset {channel}: {e}").into()),
                }
            }
            atomic(&pending, &event.to_string())?;
            if event["routing_done"] == true {
                atomic(&dir.join("routing.ok"), "ok")?;
            }
        }
        // Preserve unreadable/corrupt pending state for recovery without stopping
        // independent routing acknowledgements or sending malformed alert bytes.
        let Some(parsed) = pending_event(&pending) else {
            break;
        };
        let event = parsed.to_string();
        for (marker, variable) in [
            ("routing.ok", "PLANGRAPH_WATCHDOG_DELIVERY"),
            ("push.ok", "PLANGRAPH_FLOW_PUSH"),
        ] {
            if !dir.join(marker).exists() && deliver(variable, &event).unwrap_or(false) {
                atomic(&dir.join(marker), "ok")?;
            }
        }
        if !dir.join("routing.ok").exists() || !dir.join("push.ok").exists() {
            break;
        }
        // Remove pending first: interruption can repeat delivery, never lose it.
        fs::remove_file(&pending)?;
        let delivered: serde_json::Value = serde_json::from_str(&event)?;
        if queue
            .first()
            .is_some_and(|v| hosts::same_event(v, &delivered))
        {
            queue.remove(0);
            atomic(&queue_path, &serde_json::to_string(&queue)?)?;
        }
    }
    validated.map(|_| ())
}

#[cfg(test)]
mod pending_tests {
    use super::*;

    #[test]
    fn pending_json_is_bounded_and_oversized_bytes_are_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pending.json");
        let at_cap = format!("\"{}\"", "x".repeat(1024 * 1024 - 2));
        fs::write(&path, &at_cap).unwrap();
        assert!(pending_event(&path).is_some());
        let over_cap = format!("{at_cap} ");
        fs::write(&path, &over_cap).unwrap();
        assert!(pending_event(&path).is_none());
        assert_eq!(fs::read_to_string(path).unwrap(), over_cap);
    }
}
