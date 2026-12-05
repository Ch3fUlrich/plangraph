//! The fleet form of the deployment check: every deployment host of the registry runs
//! `plangraph deploy-status --json`, prints its freshly written ledger on stdout, and the center
//! judges each answer in memory. A host that fails, prints something that is not a ledger, or
//! answers for other pins is a failure of that host with its reason; its ledger is never taken
//! from a cache. Writing the accepted ledgers to the digest cache is a separate step
//! ([`cache_ledgers`]) after the verdict.
use super::fleet_view::{deploy_host, fresh};
use super::ledger::{Ledger, Pins};
use pg_worker_core::host_command;
use pg_worker_core::hosts::{HostEntry, HostRegistry, Transport};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// How long one host may take to sample and print its ledger.
const HOST_TIMEOUT: Duration = Duration::from_secs(120);
/// The command every host runs; it writes the host's ledger and prints the same ledger as JSON.
pub const CHECK_ARGV: [&str; 3] = ["plangraph", "deploy-status", "--json"];

/// What one host's check command returned.
#[derive(Clone, Debug)]
pub struct Answer {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// The only seam to ssh or local processes. `Err` means the command could not run at all.
pub trait Remote: Sync {
    fn run(&self, host: &HostEntry) -> Result<Answer, String>;
}

/// The hosts the fleet form asks: the deployment hosts of `repo_id` (the rule of the fleet
/// view). A keeper-transport host has no process path from the center and is skipped.
pub fn hosts_from_registry<'a>(
    registry: &'a HostRegistry,
    repo_id: &str,
) -> Result<Vec<&'a HostEntry>, String> {
    registry.validate().map_err(|error| error.to_string())?;
    let hosts: Vec<_> = registry
        .hosts
        .iter()
        .filter(|host| deploy_host(host, repo_id) && host.transport != Transport::Keeper)
        .collect();
    if hosts.is_empty() {
        return Err(format!("no registry hosts for {repo_id}"));
    }
    Ok(hosts)
}

/// One host's verdict: the ledger it printed in this call, or why it has none.
#[derive(Debug)]
pub struct HostOutcome {
    pub host: String,
    pub ledger: Result<Ledger, String>,
}

/// Ask every fleet host in parallel and judge each answer against `pins` at `now`.
pub fn run_fleet_results(
    registry: &HostRegistry,
    repo_id: &str,
    pins: &Pins,
    now: i64,
    remote: &dyn Remote,
) -> Result<Vec<HostOutcome>, String> {
    let hosts = hosts_from_registry(registry, repo_id)?;
    Ok(std::thread::scope(|scope| {
        let handles: Vec<_> = hosts
            .iter()
            .map(|host| scope.spawn(|| (host.id.clone(), remote.run(host))))
            .collect();
        handles
            .into_iter()
            .zip(&hosts)
            .map(|(handle, host)| {
                let answer = handle
                    .join()
                    .unwrap_or_else(|_| Err("host run panicked".into()));
                HostOutcome {
                    host: host.id.clone(),
                    ledger: judge(registry, host, pins, now, answer),
                }
            })
            .collect()
    }))
}

fn judge(
    registry: &HostRegistry,
    host: &HostEntry,
    pins: &Pins,
    now: i64,
    answer: Result<Answer, String>,
) -> Result<Ledger, String> {
    let answer = answer.map_err(|error| format!("unreachable: {error}"))?;
    if answer.code != 0 {
        let stderr = String::from_utf8_lossy(&answer.stderr);
        let tail = stderr.lines().last().unwrap_or("no output").trim();
        return Err(format!("check exited {}: {tail}", answer.code));
    }
    let ledger: Ledger = serde_json::from_slice(answer.stdout.trim_ascii())
        .map_err(|error| format!("unparsable ledger: {error}"))?;
    if registry
        .resolve(&ledger.host)
        .map(|entry| entry.id.as_str())
        != Some(host.id.as_str())
    {
        return Err(format!("ledger names another host: {}", ledger.host));
    }
    if let Some(reason) = &ledger.reason {
        return Err(format!("host could not sample: {reason}"));
    }
    if ledger.pins.as_ref() != Some(pins) {
        return Err("ledger pins differ from the expected release".into());
    }
    if !ledger.complete() {
        return Err("incomplete ledger".into());
    }
    if !fresh(ledger.written_at, now) {
        return Err(format!(
            "ledger written at {} is not fresh",
            ledger.written_at
        ));
    }
    Ok(ledger)
}

/// Write each accepted ledger to `directory/<host>.json` for the digest; a failed host writes
/// nothing. Returns the hosts whose ledger could not be written, with the reason.
pub fn cache_ledgers(directory: &Path, outcomes: &[HostOutcome]) -> Vec<(String, String)> {
    outcomes
        .iter()
        .filter_map(|outcome| {
            let ledger = outcome.ledger.as_ref().ok()?;
            let path = directory.join(format!("{}.json", outcome.host));
            ledger
                .clone()
                .write(&path)
                .err()
                .map(|error| (outcome.host.clone(), error.to_string()))
        })
        .collect()
}

/// Runs the check as a real process: locally for a local-transport host, else over ssh
/// (through `wsl.exe` for a host with a WSL distribution).
pub struct Processes;

impl Processes {
    /// The command line for one host; exposed so the transport choice is testable without ssh.
    pub fn command(host: &HostEntry) -> Result<Command, String> {
        if host.transport == Transport::Local {
            let mut command = Command::new(CHECK_ARGV[0]);
            command.args(&CHECK_ARGV[1..]);
            return Ok(command);
        }
        let route = host.ssh_route().ok_or("host has no SSH route")?;
        let mut command = host_command::ssh(&route).map_err(|error| error.to_string())?;
        if let Some(distro) = host.wsl_distro.as_deref() {
            let path = host.env.get("PATH").map(String::as_str);
            command.args(host_command::wsl_exec(distro, path).map_err(|error| error.to_string())?);
        }
        command.args(CHECK_ARGV);
        Ok(command)
    }
}

impl Remote for Processes {
    fn run(&self, host: &HostEntry) -> Result<Answer, String> {
        let mut command = Self::command(host)?;
        let output = host_command::capture(&mut command, HOST_TIMEOUT)
            .map_err(|error| format!("{}: {error}", CHECK_ARGV[0]))?;
        Ok(Answer {
            code: output.status.code().unwrap_or(-1),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}
