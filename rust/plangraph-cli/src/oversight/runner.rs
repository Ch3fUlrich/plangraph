use super::checks::{self, Context, Observation};
use super::clock::{timestamp, Clock};
use super::config::{Check, Config, RUNNER_PERIOD};
use super::finding::{one_line, Finding, Severity, Signal};
use super::inbox::{private_dirs, read_json, write_json, Reading, Store};
use super::probe::Probe;
use super::schedule::is_due;
use crate::atomic;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

#[derive(Default, Deserialize, Serialize)]
struct CheckState {
    last_run: Option<i64>,
    blind: i64,
    data: Value,
}

#[derive(Default, Deserialize, Serialize)]
struct Heartbeat {
    at: Option<DateTime<Utc>>,
    host: String,
    runner_version: String,
    checks: BTreeMap<String, Evaluation>,
}

#[derive(Deserialize, Serialize)]
struct Evaluation {
    at: DateTime<Utc>,
    ok: bool,
}

pub(super) struct Runtime {
    pub env: BTreeMap<String, String>,
    pub home: PathBuf,
    pub host: String,
    pub roles: BTreeSet<String>,
    pub config: Config,
    pub probe: Arc<dyn Probe>,
}

#[derive(Serialize)]
pub(super) struct RunReport {
    at: DateTime<Utc>,
    host: String,
    pub checked: usize,
    pub blind: usize,
    pub dropped: usize,
    elapsed_ms: u64,
    errors: BTreeMap<String, String>,
    #[serde(skip)]
    pub urgent: Vec<Finding>,
}

pub(super) fn run_checks(
    clock: &dyn Clock,
    runtime: Arc<Runtime>,
    store: &Store,
    forced: Option<&str>,
    timeout: Duration,
) -> Result<RunReport, String> {
    private_dirs(&store.root)?;
    let _runner_lock = atomic::lock(&store.root.join("runner")).map_err(|e| e.to_string())?;
    let now = clock.now();
    let at = timestamp(now);
    let began = Instant::now();
    let mut pending = BTreeMap::new();
    if let Some(id) = forced {
        if !checks::CHECK_IDS.contains(&id) {
            return Err(format!("unknown scheduled check {id}"));
        }
    }
    // Measure the previous run under the runner lock, before this invocation can renew it.
    let heartbeat_path = store.root.join("heartbeat.json");
    let mut heartbeat: Heartbeat = read_json(&heartbeat_path)?.unwrap_or_default();
    let heartbeat_age = heartbeat.at.map(|at| now.saturating_sub(at.timestamp()));
    let (sender, receiver) = mpsc::channel();
    for check in &runtime.config.check {
        if check.period == 0
            || !forced.map_or_else(|| check.applies(&runtime.roles), |id| id == check.id)
        {
            continue;
        }
        let path = store.root.join("state").join(format!("{}.json", check.id));
        let state: CheckState = read_json(&path)?.unwrap_or_default();
        if forced.is_none() && !is_due(clock, check, state.last_run) {
            continue;
        }
        let sender = sender.clone();
        let runtime = Arc::clone(&runtime);
        let owns_check = check.clone();
        let prior = state.data.clone();
        let task = move || {
            let context = Context {
                check: &owns_check,
                probe: runtime.probe.as_ref(),
                home: &runtime.home,
                env: &runtime.env,
                prior,
                now,
                heartbeat_age,
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                checks::evaluate(&context)
            }))
            .unwrap_or_else(|_| Err("evaluator panicked".into()));
            let _ = sender.send((owns_check.id, result));
        };
        let spawn = std::thread::Builder::new()
            .name("oversight-check".into())
            .spawn(task);
        pending.insert(&check.id, (check, path, state, spawn.is_ok()));
    }
    drop(sender);
    let results = receive_results(receiver, began + timeout);
    let mut report = RunReport {
        at,
        host: runtime.host.clone(),
        checked: pending.len(),
        blind: 0,
        dropped: 0,
        elapsed_ms: 0,
        errors: BTreeMap::new(),
        urgent: Vec::new(),
    };
    let default_blind = Check::meta_blind();
    let blind = runtime
        .config
        .check
        .iter()
        .find(|row| row.id == "oversight.blind")
        .unwrap_or(&default_blind);
    let checkpoints = store.edit(|inbox| {
        let mut checkpoints = Vec::new();
        for (id, (check, path, mut prior, started)) in pending {
            let result = results.get(id.as_str());
            let reason;
            let mut new_state = None;
            match result {
                Some(Ok(observation)) => {
                    let mut dropped = 0;
                    if observation.complete || !observation.signals.is_empty() {
                        let change = inbox.observe_with_coverage(
                            &reading(&runtime.host, check, None, now, check.period),
                            observation.signals.clone(),
                            observation.complete,
                        );
                        report.urgent.extend(change.urgent);
                        report.dropped += change.dropped;
                        dropped = change.dropped;
                    }
                    if dropped == 0 {
                        new_state = Some(observation.data.clone());
                    }
                    reason = observation.blind.as_deref();
                    if reason.is_none() {
                        prior.blind = 0;
                    }
                }
                Some(Err(error)) => reason = Some(error.as_str()),
                None if started => reason = Some("evaluator timed out"),
                None => reason = Some("evaluator could not start"),
            }
            let blind_signals = reason.map_or_else(Vec::new, |reason| {
                report.blind += 1;
                prior.blind = prior.blind.saturating_add(1);
                let safe = one_line(&pg_worker_core::redact::redact(reason), 150);
                report.errors.insert(id.clone(), safe.clone());
                let severity = if prior.blind >= blind.urgent {
                    Severity::Urgent
                } else {
                    Severity::Warn
                };
                let mut signal = Signal::new(id, severity, &format!("{id}: {safe}"));
                signal.evidence = json!({"check": id, "reason": safe, "consecutive": prior.blind});
                vec![signal]
            });
            let delta = inbox.observe(
                &reading(&runtime.host, blind, Some(id), now, check.period),
                blind_signals,
            );
            report.urgent.extend(delta.urgent);
            report.dropped += delta.dropped;
            if let Some(data) = new_state {
                prior.data = data;
            }
            heartbeat.checks.insert(
                id.clone(),
                Evaluation {
                    at,
                    ok: reason.is_none(),
                },
            );
            prior.last_run = Some(now);
            checkpoints.push((path, prior));
        }
        let dropped = if report.dropped > 0 {
            vec![Signal::new(
                "",
                Severity::Warn,
                &format!("{} findings exceeded the per-run limit", report.dropped),
            )]
        } else {
            Vec::new()
        };
        inbox.observe(
            &Reading {
                host: &runtime.host,
                check: "oversight.flood",
                probe: None,
                dedup: "<check>:<host>",
                to: &["overseer".into()],
                now,
                period: RUNNER_PERIOD,
                clear_after: 3,
            },
            dropped,
        );
        Ok(checkpoints)
    })?;
    for (path, state) in checkpoints {
        write_json(&path, &state)?;
    }
    report.elapsed_ms = began.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    append_report(store, &report)?;
    heartbeat.at = Some(timestamp(clock.now()));
    heartbeat.host.clone_from(&runtime.host);
    heartbeat.runner_version = env!("CARGO_PKG_VERSION").into();
    write_json(&heartbeat_path, &heartbeat)?;
    Ok(report)
}

fn receive_results(
    receiver: mpsc::Receiver<(String, Result<Observation, String>)>,
    deadline: Instant,
) -> BTreeMap<String, Result<Observation, String>> {
    let mut results = BTreeMap::new();
    while let Ok((id, result)) =
        receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        results.insert(id, result);
    }
    results
}

fn reading<'a>(
    host: &'a str,
    check: &'a Check,
    probe: Option<&'a str>,
    now: i64,
    period: i64,
) -> Reading<'a> {
    Reading {
        host,
        check: &check.id,
        probe,
        dedup: &check.dedup,
        to: &check.to,
        now,
        period,
        clear_after: check.clear_after,
    }
}

fn append_report(store: &Store, report: &RunReport) -> Result<(), String> {
    let mut data = serde_json::to_vec(report).map_err(|e| e.to_string())?;
    data.push(b'\n');
    let path = store.root.join("runs.jsonl");
    atomic::regular(&path).map_err(|e| e.to_string())?;
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .and_then(|mut file| file.write_all(&data))
        .map_err(|e| e.to_string())
}

pub(super) fn runner_line(store: &Store, clock: &dyn Clock, fallback_host: &str) -> String {
    let heartbeat: Option<Heartbeat> = read_json(&store.root.join("heartbeat.json")).ok().flatten();
    let host = heartbeat
        .as_ref()
        .map_or(fallback_host, |heartbeat| heartbeat.host.as_str());
    match heartbeat.as_ref().and_then(|heartbeat| heartbeat.at) {
        Some(at) => {
            let age = clock.now().saturating_sub(at.timestamp());
            let state = if checks::heartbeat_is_stale(Some(age)) {
                "STALE"
            } else {
                "OK"
            };
            format!("RUNNER {state} {host} {age}s")
        }
        None => format!("RUNNER STALE {host} unknown"),
    }
}
