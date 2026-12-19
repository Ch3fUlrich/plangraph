use pg_spawnd::record_file::{read_json, ReadError};
use pg_worker_core::{
    admission::{decide, learn::CompletedRun, Choice, Request, RunClass},
    hosts::HostRegistry,
};
use serde_json::Value;
use std::{fs::OpenOptions, io::Write, path::Path, time::SystemTime};

const USAGE: &str = "usage: pg-spawnd place --json --readings FILE [--log FILE]";

/// Replay placement from a supplied snapshot. This form never reads host state or reserves a slot.
/// With `--log FILE` the decision and its inputs are appended as one JSON line.
pub(crate) fn execute(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let (json, readings, path, log) = match args {
        [json, readings, path] => (json, readings, path, None),
        [json, readings, path, flag, log] if flag == "--log" => (json, readings, path, Some(log)),
        _ => return Err(USAGE.into()),
    };
    if json != "--json" || readings != "--readings" {
        return Err(USAGE.into());
    }
    let value =
        read_json(Path::new(path)).map_err(|_| "missing or invalid placement readings file")?;
    let request = serde_json::from_value(value).map_err(|error| error.to_string())?;
    let choice = decide(&request)?;
    serde_json::to_writer(&mut *out, &choice).map_err(|error| error.to_string())?;
    writeln!(out).map_err(|error| error.to_string())?;
    if let Some(log) = log {
        if let Err(error) = log_decision(Path::new(log), &request, &choice) {
            eprintln!("{error}");
        }
    }
    Ok(())
}

/// When `placement-shadow/<role>.json` supplies a replay request, append to `decisions.jsonl` there.
pub(crate) fn observe_route(state: &Path, role: &str) {
    if let Err(error) = observe(state, role) {
        eprintln!("placement shadow: {error}");
    }
}

fn role_class(role: &str) -> Option<RunClass> {
    match role {
        "implement" => Some(RunClass::Writer),
        "review" => Some(RunClass::Reviewer),
        "research" => Some(RunClass::Research),
        "orchestrate" => Some(RunClass::SessionOrchestrate),
        _ => None,
    }
}

/// Replay the captured resources under the current registry policy, with no reservation.
fn observe(state: &Path, role: &str) -> Result<(), String> {
    let Some(class) = role_class(role) else {
        return Ok(());
    };
    let directory = state.join("placement-shadow");
    let value = match read_json(&directory.join(format!("{role}.json"))) {
        Ok(value) => value,
        Err(ReadError::Missing) => return Ok(()),
        Err(ReadError::Invalid) => return Err("invalid readings file".into()),
    };
    let mut request: Request =
        serde_json::from_value(value).map_err(|_| "invalid readings request")?;
    if request.class != class {
        return Err("readings class does not match route".into());
    }
    request.now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| "system clock predates epoch")?
        .as_secs();
    let registry = crate::worker_liveness::registry()?;
    let local = &registry.self_host().id;
    request.hosts.retain_mut(|reading| {
        let Some(host) = registry
            .resolve(&reading.host)
            .filter(|host| host.id == reading.host)
        else {
            return false;
        };
        reading.host_class = host.class;
        reading.mem_floor_mb = reading.mem_floor_mb.max(host.caps.mem_floor_mb);
        reading.controller |= host.orchestration_only;
        reading.placement_fallback |= host.placement_fallback;
        reading.placement_open &= host.id == *local || host.remote_placement;
        true
    });
    request.completed_runs = crate::records::list_runs(state)
        .iter()
        .filter_map(|record| completed_run(record, &registry, class))
        .collect();
    let choice = decide(&request)?;
    log_decision(&directory.join("decisions.jsonl"), &request, &choice)
}

fn completed_run(record: &Value, registry: &HostRegistry, class: RunClass) -> Option<CompletedRun> {
    if record["status"] != "completed" {
        return None;
    }
    let recorded_class = match record.get("run_class") {
        Some(value) => serde_json::from_value(value.clone()).ok()?,
        None => role_class(record["role"].as_str()?)?,
    };
    if recorded_class != class {
        return None;
    }
    let started = record["started"].as_f64()?;
    let ended = record["ended"].as_f64()?;
    if started < 0.0 || ended <= started {
        return None;
    }
    Some(CompletedRun {
        class,
        host_class: registry.resolve(record["host"].as_str()?)?.class,
        ended_at: ended as u64,
        peak_rss_mb: record["peak_rss_mb"].as_u64()?,
        cpu_seconds: record["cpu_seconds"].as_f64()?,
        wall_s: ended - started,
    })
}

fn log_decision(path: &Path, request: &Request, choice: &Choice) -> Result<(), String> {
    let line = serde_json::json!({
        "now": request.now,
        "class": request.class,
        "decision": choice,
    });
    crate::health_report_rows::regular(path, false).map_err(|_| "cannot open the placement log")?;
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .map_err(|_| "cannot open the placement log")?
        .write_all(format!("{line}\n").as_bytes())
        .map_err(|_| "cannot write the placement log".into())
}
