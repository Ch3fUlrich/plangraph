//! `plangraph fast-checks --dispatch`: run a command on the best eligible registry host.
//!
//! plangraph fast-checks --dispatch --registry FILE --repo ID [--hosts a,b] [--log FILE] -- CMD...
//! plangraph fast-checks --dispatch --report LOG
//! plangraph fast-checks --dispatch --registry FILE --repo ID --writer-state STATE
//!
//! Capacity comes from the existing probe: this host reads it directly, other hosts
//! answer `pg-spawnd probe --json`. The memory floor is the registry's `mem_floor_mb`.
use crate::fast_check_dispatch::{
    dispatch, place_writer, summarize, Candidate, Fleet, Outcome, Sample, Verdict, PROBE_TIMEOUT,
};
use pg_worker_core::host_command;
use pg_worker_core::host_probe::{self, HostProbe};
use pg_worker_core::hosts::HostRegistry;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

struct Machines {
    command: Vec<String>,
    local: String,
    writer_state: Option<std::path::PathBuf>,
}

fn words(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// `ssh` to the host's route (validated, option-safe) running `argv`; a WSL host goes
/// through `wsl.exe --distribution D --exec`, in `cwd` when `in_cwd`.
fn remote_command(host: &Candidate, argv: &[String], in_cwd: bool) -> Result<Command, String> {
    let route = host.route.as_deref().ok_or("host has no SSH route")?;
    let mut command = host_command::ssh(route).map_err(|_| "invalid SSH route".to_string())?;
    if let Some(distro) = host.wsl_distro.as_deref() {
        if !host_command::valid_wsl_distro(distro) {
            return Err("invalid WSL distribution".into());
        }
        command.args(["wsl.exe", "--distribution", distro]);
        if in_cwd {
            command.arg("--cd").arg(windows_word(&host.cwd)?);
        }
        command.arg("--exec");
        for word in argv {
            command.arg(windows_word(word)?);
        }
    } else {
        let line: Vec<String> = argv.iter().map(|w| quote(w)).collect();
        let line = line.join(" ");
        command.arg(if in_cwd {
            format!("cd {} && {line}", quote(&host.cwd))
        } else {
            line
        });
    }
    Ok(command)
}

/// One word for the remote Windows shell (cmd or PowerShell), which ssh joins with spaces:
/// plain words pass, words with spaces are double-quoted, anything the shells treat as
/// syntax is refused rather than escaped differently per shell. A comma is syntax (PowerShell
/// splits on it). Letters and digits of any script pass; other non-ASCII characters are refused.
fn windows_word(word: &str) -> Result<String, String> {
    let plain = |c: char| c.is_alphanumeric() || "_-./:=@+~\\".contains(c);
    if word.is_empty() || !word.chars().all(|c| plain(c) || c == ' ') {
        return Err(format!("unsafe for the Windows shell: {word:?}"));
    }
    Ok(if word.contains(' ') {
        format!("\"{word}\"")
    } else {
        word.to_owned()
    })
}

fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

fn read_probe(mut command: Command, timeout: Duration, cutoff: Instant) -> Option<HostProbe> {
    let bytes = host_command::output_before(&mut command, timeout, Some(cutoff)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

impl Fleet for Machines {
    fn sample(&self, host: &Candidate, cutoff: Instant) -> Option<Sample> {
        let probe: HostProbe = match &host.route {
            None => host_probe::probe(&self.local).ok()?,
            Some(_) => {
                let probe = words(&["pg-spawnd", "probe", "--json", "--host-id", &host.name]);
                read_probe(
                    remote_command(host, &probe, false).ok()?,
                    PROBE_TIMEOUT,
                    cutoff,
                )?
            }
        };
        if probe.host_id != host.name {
            return None;
        }
        let unavailable = self.writer_state.as_ref().and_then(|state| {
            if host.route.is_some() {
                if let Some(reason) =
                    pg_worker_core::worker_host::placement_refusal(state, &host.name)
                {
                    return Some(reason.into());
                }
                let Ok(mut command) = remote_command(
                    host,
                    &words(&["plangraph", "fast-checks", "--check-capacity"]),
                    true,
                ) else {
                    return Some("disk or Cargo slot route unavailable".into());
                };
                let bytes = host_command::output_before(&mut command, PROBE_TIMEOUT, Some(cutoff));
                match bytes
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Option<String>>(&bytes).ok())
                {
                    Some(reason) => reason,
                    None => Some("disk or Cargo slot readings unavailable".into()),
                }
            } else {
                check_capacity(Path::new(&host.cwd)).err()
            }
        });
        Some(Sample {
            mem_available_mb: probe.mem_available_mb,
            cpus: probe.cpus,
            load1: probe.load1,
            unavailable,
        })
    }

    fn run(&mut self, host: &Candidate) -> Outcome {
        let mut command = match &host.route {
            None => {
                let mut local = Command::new(&self.command[0]);
                local.args(&self.command[1..]).current_dir(&host.cwd);
                local
            }
            Some(_) => match remote_command(host, &self.command, true) {
                Ok(ssh) => ssh,
                Err(error) => {
                    return Outcome::from_exit(None, true, format!("{}: {error}\n", host.name));
                }
            },
        };
        let via_ssh = host.route.is_some();
        match command.output() {
            Ok(out) => Outcome::from_exit(
                out.status.code(),
                via_ssh,
                format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                ),
            ),
            Err(error) => Outcome::from_exit(
                None,
                via_ssh,
                format!("unable to start {}: {error}\n", self.command[0]),
            ),
        }
    }
}

/// Verify disk pressure and known Cargo slot occupancy before dispatching writer checks.
pub(super) fn check_capacity(checkout: &Path) -> Result<(), String> {
    use pg_worker_core::{cargo_build_target, cargo_pool, disk_hygiene::Thresholds, disk_runtime};

    let target = cargo_build_target::resolve_child().map_err(|error| error.to_string())?;
    let disk = |path: &Path| {
        let root = path
            .ancestors()
            .find(|candidate| candidate.exists())
            .ok_or("disk path unavailable")?;
        let free = disk_runtime::disk_usage(root).map_err(|error| error.to_string())?;
        if free < Thresholds::default().alarm_free_bytes {
            return Err("disk floor reached".into());
        }
        Ok::<(), String>(())
    };
    disk(checkout)?;
    disk(&target.primary)?;
    let count = cargo_pool::configured_slot_count(&target.primary);
    let slots =
        cargo_pool::pool_slots(&target.primary, count).map_err(|error| error.to_string())?;
    for slot in slots {
        // A slot that has never been created has no lease. Otherwise consult the lock,
        // because a lease record can outlive its process.
        let parent = slot.parent().ok_or("Cargo slot has no parent directory")?;
        if !parent.try_exists().map_err(|error| error.to_string())?
            || pg_worker_core::cargo_cache::try_exclusive_lease(&slot)
                .map_err(|error| error.to_string())?
                .is_some()
        {
            return Ok(());
        }
    }
    Err("no Cargo slots available".into())
}

fn candidates(
    registry: &HostRegistry,
    repo: &str,
    only: &[String],
) -> Result<Vec<Candidate>, String> {
    let me = registry.self_host().id.clone();
    let found: Vec<Candidate> = registry
        .hosts
        .iter()
        .filter(|h| !h.inventory_only() && (only.is_empty() || only.contains(&h.id)))
        .filter_map(|h| {
            let route = if h.id == me {
                None
            } else {
                Some(h.ssh_route()?)
            };
            Some(Candidate {
                name: h.id.clone(),
                route,
                wsl_distro: h.wsl_distro.clone(),
                cwd: h.repo(repo)?.root.clone(),
                mem_floor_mb: h.caps.mem_floor_mb,
            })
        })
        .collect();
    if found.is_empty() {
        return Err(format!("no registry host carries repo {repo}"));
    }
    Ok(found)
}

fn log_attempts(path: &Path, done: &crate::fast_check_dispatch::Done) -> Result<(), String> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    for (index, attempt) in done.attempts.iter().enumerate() {
        let row = serde_json::json!({
            "host": attempt.host, "attempt": index + 1, "verdict": attempt.verdict,
        });
        writeln!(file, "{row}").map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn take(args: &[String], index: &mut usize) -> super::Result<String> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("{} needs a value", args[*index - 1]))
}

pub(super) fn run(args: &[String]) -> super::Result<()> {
    let (mut registry, mut repo, mut log, mut report) = (None, None, None, None);
    let mut only: Vec<String> = Vec::new();
    let mut command: Vec<String> = Vec::new();
    let mut writer_state = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--registry" => registry = Some(take(args, &mut index)?),
            "--repo" => repo = Some(take(args, &mut index)?),
            "--log" => log = Some(take(args, &mut index)?),
            "--report" => report = Some(take(args, &mut index)?),
            "--writer-state" => writer_state = Some(take(args, &mut index)?),
            "--hosts" => {
                only = take(args, &mut index)?
                    .split(',')
                    .map(str::to_owned)
                    .collect()
            }
            "--" => {
                command = args[index + 1..].to_vec();
                break;
            }
            flag => return Err(format!("unknown dispatch argument {flag}")),
        }
        index += 1;
    }
    if let Some(path) = report {
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
        println!(
            "{}",
            serde_json::to_string(&summarize(&text)).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    if command.is_empty() && writer_state.is_none() {
        return Err("--dispatch needs a command after --".into());
    }
    let registry = HostRegistry::load(Path::new(
        &registry.ok_or("--dispatch needs --registry FILE")?,
    ))
    .map_err(|e| e.to_string())?;
    let local = registry.self_host().id.clone();
    if writer_state.is_some() {
        if !command.is_empty() {
            return Err("--writer-state chooses a host and takes no command".into());
        }
        only = registry
            .hosts
            .iter()
            .filter(|host| host.id == local || host.remote_placement)
            .filter(|host| only.is_empty() || only.contains(&host.id))
            .map(|host| host.id.clone())
            .collect();
        if only.is_empty() {
            return Err("no dispatch candidates enabled".into());
        }
    }
    let hosts = candidates(&registry, &repo.ok_or("--dispatch needs --repo ID")?, &only)?;
    let mut fleet = Machines {
        command,
        local,
        writer_state: writer_state.map(Into::into),
    };
    if fleet.writer_state.is_some() {
        let decision = place_writer(&fleet, &hosts, &fleet.local);
        println!(
            "{}",
            serde_json::to_string(&decision).map_err(|error| error.to_string())?
        );
        return Ok(());
    }
    let done = dispatch(&mut fleet, &hosts)?;
    print!("{}", done.output);
    if let Some(path) = log {
        log_attempts(Path::new(&path), &done)?;
    }
    for attempt in &done.attempts {
        eprintln!(
            "fast-checks dispatch: {} -> {:?}",
            attempt.host, attempt.verdict
        );
    }
    match done.verdict {
        Verdict::Pass => Ok(()),
        verdict => Err(verdict_error(verdict, done.code)),
    }
}

fn verdict_error(verdict: Verdict, code: i32) -> String {
    match verdict {
        Verdict::HostBusy => {
            "host_busy: the busy-host retry was exhausted (one retry on another eligible host)"
                .into()
        }
        _ => format!("failed with exit {code}"),
    }
}

#[cfg(test)]
#[path = "fast_check_fleet_tests.rs"]
mod tests;
