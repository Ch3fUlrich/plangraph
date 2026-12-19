//! File-backed findings and timed host checks.

mod checks;
mod clock;
mod collect;
mod config;
mod finding;
mod inbox;
mod probe;
mod release;
mod runner;
mod schedule;

#[cfg(test)]
mod collect_tests;
#[cfg(test)]
mod inbox_tests;
#[cfg(test)]
mod probe_fake;
#[cfg(test)]
mod runner_tests;
#[cfg(test)]
mod schedule_tests;

use clock::{Clock, SystemClock};
use config::{Config, BUILTIN};
use finding::Finding;
use inbox::Store;
use probe::SystemProbe;
use runner::{run_checks, runner_line, Runtime};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) use checks::ready::observe as landing_waiting;
pub(crate) use checks::ready::release_gate;
pub use release::host_profile_observation;
pub(crate) use release::{release_failure, release_recovered};

const USAGE: &str = "usage: plangraph oversight run --due | run --check ID | inbox --role ROLE [--hosts all] [--json] [--open] [--actionable] | ack ID --item KEY [--lesson LE] [--fix SHA] | collect | baseline --accept | handoff-check";

/// Runs the oversight command with the CLI's effective environment.
pub fn run(home: &Path, env: &BTreeMap<String, String>, args: &[String]) -> i32 {
    match command(home, env, args, &SystemClock) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("oversight: {error}");
            2
        }
    }
}

fn command(
    home: &Path,
    env: &BTreeMap<String, String>,
    args: &[String],
    clock: &dyn Clock,
) -> Result<(), String> {
    let store = Store::new(&home.join(".local/state/plangraph/oversight"));
    let host = ["PLANGRAPH_HOST_NAME", "HOSTNAME"]
        .into_iter()
        .filter_map(|name| env.get(name))
        .find(|host| config::valid_id(host))
        .map_or("local", String::as_str);
    let Some((verb, args)) = args.split_first() else {
        return Err(USAGE.into());
    };
    match verb.as_str() {
        "run" => {
            let forced = match args {
                [due] if due == "--due" => None,
                [check, id] if check == "--check" => Some(id.as_str()),
                _ => return Err(USAGE.into()),
            };
            let runtime = Runtime {
                config: load_config(env)?,
                env: env.clone(),
                host: host.into(),
                roles: host_roles(home, env)?,
                home: home.into(),
                probe: Arc::new(SystemProbe { env: env.clone() }),
            };
            let report = run_checks(clock, Arc::new(runtime), &store, forced, CHECK_TIMEOUT)?;
            let push_deadline = Instant::now() + Duration::from_secs(8);
            for (id, reason) in collect::notify_transitions(&report.urgent, |role, message| {
                collect::push(home, role, message, push_deadline)
            }) {
                eprintln!("NOTIFY-FAILED {id} {reason}");
            }
            println!(
                "OVERSIGHT checked={} blind={} dropped={}",
                report.checked, report.blind, report.dropped
            );
            if let Some(shadow) = report.shadow {
                println!("FEEDER-SHADOW {shadow}");
            }
            for row in store.read()?.list("overseer", clock.now()) {
                if !row.is_open() || forced.is_some_and(|id| id != row.check) {
                    continue;
                }
                if row.check == checks::ready::ID
                    || row.check == checks::ALPHA_ID
                    || (row.check == "feeder.error" && row.key.contains(":writer-places:"))
                {
                    println!("{}", row.summary);
                } else if row.check == checks::friction::ID && row.ack.is_none() {
                    println!("{} {}", row.id, row.summary);
                }
            }
        }
        "collect" if args.is_empty() => {
            for report in collect::collect(
                &store,
                "overseer",
                clock.now(),
                &collect::targets(home)?,
                collect::remote,
            )? {
                println!("{}", report.line);
            }
        }
        "baseline" if args == ["--accept"] => {
            if env
                .get("PLANGRAPH_ROLE")
                .is_some_and(|role| role != "overseer")
            {
                return Err("baseline acceptance requires the overseer role".into());
            }
            let probe = SystemProbe { env: env.clone() };
            let failed = checks::units::failed_units(&probe)?;
            inbox::write_json(&home.join(checks::units::BASELINE), &failed)?;
            println!("BASELINE accepted {} failed units", failed.len());
        }
        "inbox" => {
            let role = options(
                args,
                &["--role", "--hosts"],
                &["--json", "--open", "--actionable"],
            )?;
            let target = role.get("--role").copied().unwrap_or("overseer");
            println!("{}", runner_line(&store, clock, host));
            let remote = match role.get("--hosts").copied() {
                Some("all") => collect::collect(
                    &store,
                    target,
                    clock.now(),
                    &collect::targets(home)?,
                    collect::remote,
                )?,
                None => Vec::new(),
                _ => return Err(USAGE.into()),
            };
            for report in &remote {
                println!("{}", report.line);
            }
            let inbox = store.read()?;
            let rows = inbox
                .list(target, clock.now())
                .into_iter()
                .chain(remote.iter().flat_map(|report| {
                    report
                        .findings
                        .iter()
                        .filter(|row| row.check != "oversight.stale")
                }))
                .filter(|row| !role.contains_key("--open") || row.is_open())
                .filter(|row| !role.contains_key("--actionable") || row.ack.is_none())
                .collect::<Vec<_>>();
            if role.contains_key("--json") {
                println!(
                    "{}",
                    serde_json::to_string(&rows).map_err(|e| e.to_string())?
                );
            } else {
                for row in rows {
                    println!("{}", inbox_line(row, clock.now()));
                }
            }
        }
        "handoff-check" if args.is_empty() => {
            let inbox = store.read()?;
            let mut blocked = false;
            for row in inbox.list("overseer", clock.now()) {
                let unacknowledged =
                    row.is_open() && row.check == checks::friction::ID && row.ack.is_none();
                let blind = row.is_open()
                    && (row.probe.as_deref() == Some(checks::friction::ID)
                        || row.check == "oversight.flood");
                if unacknowledged || blind {
                    println!("{} {}", row.id, row.summary);
                    blocked = true;
                }
            }
            if blocked {
                return Err(
                    "handoff blocked by unacknowledged friction or incomplete oversight".into(),
                );
            }
        }
        "ack" => {
            let (id, args) = args.split_first().ok_or(USAGE)?;
            let flags = options(args, &["--item", "--lesson", "--fix", "--role"], &[])?;
            let role = flags.get("--role").copied().unwrap_or("overseer");
            let local = store.edit(|inbox| {
                if !inbox.contains(id) {
                    return Ok(false);
                }
                inbox.ack(
                    id,
                    role,
                    clock.now(),
                    flags.get("--item").copied(),
                    flags.get("--lesson").copied(),
                    flags.get("--fix").copied(),
                )?;
                Ok(true)
            })?;
            if !local {
                let targets = collect::targets(home)?;
                let target = match collect::cached_target(&store, role, id, &targets)? {
                    Some(target) => target,
                    None => collect::fresh_target(&targets, role, id, collect::remote)?
                        .ok_or("finding not found")?,
                };
                collect::remote_ack(target, role, id, &flags)?;
            }
            println!("ACK {id}");
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

/// Open overseer findings for the role-based resume digest.
pub(crate) fn open_inbox(home: &Path, now: i64) -> Result<Vec<String>, String> {
    let store = Store::new(&home.join(".local/state/plangraph/oversight"));
    let mut lines = vec![runner_line(&store, &SystemClock, "local")];
    lines.extend(
        store
            .read()?
            .list("overseer", now)
            .into_iter()
            .filter(|row| row.is_open())
            .map(|row| inbox_line(row, now)),
    );
    Ok(lines)
}

/// File an advisory observation from a completed CI run in the overseer inbox.
pub(crate) fn record_ci_timing(
    state: &Path,
    run: u64,
    attempt: u64,
    message: &str,
    evidence: serde_json::Value,
) -> Result<(), String> {
    let store = Store::new(&state.join("oversight"));
    store.edit(|inbox| {
        let reading = inbox::Reading {
            host: "ci",
            check: "ci.test-timing",
            probe: None,
            dedup: "<check>:<normalized reason>",
            to: &["overseer".into()],
            now: SystemClock.now(),
            period: 3600,
            clear_after: 1,
        };
        let mut signal = finding::Signal::new(
            &format!("{run}-{attempt}"),
            finding::Severity::Info,
            message,
        );
        signal.evidence = evidence;
        inbox.observe_with_coverage(&reading, vec![signal], false);
        Ok(())
    })
}

/// Render one stored finding exactly as in the textual inbox.
fn inbox_line(row: &Finding, now: i64) -> String {
    if row.check == checks::ready::ID {
        return row.summary.clone();
    }
    let age = now.saturating_sub(row.first_seen.timestamp()).max(0);
    format!(
        "{} {} {} {} count={} {} {}",
        row.severity.label(),
        age,
        row.id,
        row.check,
        row.count,
        row.status(),
        row.summary
    )
}

fn options<'a>(
    args: &'a [String],
    values: &[&str],
    toggles: &[&str],
) -> Result<BTreeMap<&'a str, &'a str>, String> {
    let mut flags = BTreeMap::new();
    let mut args = args.iter();
    while let Some(flag) = args.next().map(String::as_str) {
        let value = if values.contains(&flag) {
            args.next()
                .map(String::as_str)
                .filter(|arg| !arg.starts_with("--"))
                .ok_or(USAGE)?
        } else if toggles.contains(&flag) {
            ""
        } else {
            return Err(USAGE.into());
        };
        if flags.insert(flag, value).is_some() {
            return Err(USAGE.into());
        }
    }
    Ok(flags)
}

fn load_config(env: &BTreeMap<String, String>) -> Result<Config, String> {
    match env.get("PLANGRAPH_OVERSIGHT_CHECKS") {
        Some(path) => Config::parse(&fs::read_to_string(path).map_err(|e| e.to_string())?),
        None => Config::parse(BUILTIN),
    }
}

fn host_roles(home: &Path, env: &BTreeMap<String, String>) -> Result<BTreeSet<String>, String> {
    let configured = env.get("PG_HOST_ROLES").map(String::as_str);
    let file = if configured.is_some_and(|roles| !roles.trim().is_empty()) {
        None
    } else {
        match fs::read_to_string(home.join(".config/plangraph/host-roles")) {
            Ok(value) => Some(value),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.to_string()),
        }
    };
    crate::deploy_manifest::host_roles(configured, file.as_deref())
}
