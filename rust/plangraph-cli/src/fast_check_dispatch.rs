//! Fast-check placement and the one busy-host retry.
//!
//! A host is eligible when its available memory reaches its floor and its one-minute
//! load per CPU is below `MAX_LOAD_PER_CPU`. The least loaded eligible host runs the
//! checks. A completed failure carrying the `host_busy` reason line (printed by
//! `tools/preflight.py` when an affected-test timeout fired on a loaded host) can retry
//! once on another eligible host. Other failures are final.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::thread;
use std::time::{Duration, Instant};

/// Load per CPU at or above this value marks a host busy. `tools/ci_select.py` holds the
/// same number as `HOST_BUSY_LOAD_PER_CPU`; a test keeps the two equal.
pub const MAX_LOAD_PER_CPU: f64 = 0.7;
/// The machine-readable reason a busy-host timeout prints as a JSON line.
pub const HOST_BUSY: &str = "host_busy";
/// One run plus one retry.
const MAX_ATTEMPTS: usize = 2;
const PROBE_WAVE_SIZE: usize = 3;
pub(super) const PROBE_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone)]
pub struct Candidate {
    pub name: String,
    /// SSH destination; `None` runs on this host.
    pub route: Option<String>,
    /// WSL distribution on a Windows SSH host.
    pub wsl_distro: Option<String>,
    /// Checkout the command runs in.
    pub cwd: String,
    pub mem_floor_mb: u64,
}

#[derive(Debug, Clone)]
pub struct Sample {
    pub mem_available_mb: u64,
    pub cpus: usize,
    pub load1: Option<f64>,
    pub unavailable: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub code: i32,
    pub output: String,
    completed: bool,
}

impl Outcome {
    /// Preserve the observed exit and distinguish it from a confirmed check completion.
    pub fn from_exit(code: Option<i32>, via_ssh: bool, output: String) -> Self {
        Self {
            code: code.unwrap_or(1),
            output,
            // SSH reserves 255 for transport errors, so it cannot confirm a check exit.
            completed: code.is_some() && !(via_ssh && code == Some(255)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    HostBusy,
    TestFailure,
}

#[derive(Debug, Clone)]
pub struct Attempt {
    pub host: String,
    pub verdict: Verdict,
}

#[derive(Debug)]
pub struct Done {
    pub verdict: Verdict,
    pub code: i32,
    pub output: String,
    pub attempts: Vec<Attempt>,
}

/// Capacity probe and command runner of the hosts a dispatch may use.
pub trait Fleet: Sync {
    /// Read capacity using the wave's cutoff for remote transport.
    fn sample(&self, host: &Candidate, cutoff: Instant) -> Option<Sample>;
    fn run(&mut self, host: &Candidate) -> Outcome;
}

/// One-minute load divided by the available CPUs; `None` when either is unknown.
pub fn load_per_cpu(sample: &Sample) -> Option<f64> {
    let load = sample.load1.filter(|l| l.is_finite() && *l >= 0.0)?;
    (sample.cpus > 0).then(|| load / sample.cpus as f64)
}

/// Why a host may not run the checks; `None` means eligible. An unknown load is never eligible.
fn rejection(host: &Candidate, sample: &Sample) -> Option<String> {
    if let Some(reason) = &sample.unavailable {
        return Some(reason.clone());
    }
    if sample.mem_available_mb < host.mem_floor_mb {
        return Some(format!(
            "MemAvailable {} MB < floor {} MB",
            sample.mem_available_mb, host.mem_floor_mb
        ));
    }
    match load_per_cpu(sample) {
        None => Some("load unknown".into()),
        Some(load) if load >= MAX_LOAD_PER_CPU => {
            Some(format!("load {load:.2} per cpu >= {MAX_LOAD_PER_CPU}"))
        }
        Some(_) => None,
    }
}

#[cfg(test)]
fn eligible(host: &Candidate, sample: &Sample) -> bool {
    rejection(host, sample).is_none()
}

/// Only a confirmed check completion can pass or authorize a busy-host retry.
pub fn classify(outcome: &Outcome) -> Verdict {
    if !outcome.completed {
        return Verdict::TestFailure;
    }
    if outcome.code == 0 {
        return Verdict::Pass;
    }
    let busy = outcome.output.lines().any(|line| {
        serde_json::from_str::<Value>(line.trim())
            .ok()
            .and_then(|v| {
                v.get("reason")
                    .and_then(Value::as_str)
                    .map(|r| r == HOST_BUSY)
            })
            .unwrap_or(false)
    });
    if busy {
        Verdict::HostBusy
    } else {
        Verdict::TestFailure
    }
}

/// Each group gets one probe window. Joining in registry order keeps missing
/// samples in their original slots, regardless of when workers finish.
fn collect_samples(fleet: &dyn Fleet, hosts: &[&Candidate]) -> Vec<Option<Sample>> {
    let mut samples = Vec::with_capacity(hosts.len());
    for wave in hosts.chunks(PROBE_WAVE_SIZE) {
        let cutoff = Instant::now() + PROBE_TIMEOUT;
        thread::scope(|scope| {
            let probes: Vec<_> = wave
                .iter()
                .map(|&host| {
                    thread::Builder::new().spawn_scoped(scope, move || fleet.sample(host, cutoff))
                })
                .collect();
            samples.extend(probes.into_iter().map(|probe| {
                probe
                    .ok()
                    .and_then(|probe| probe.join().expect("fast-check probe worker panicked"))
            }));
        });
    }
    samples
}

/// The least loaded eligible host outside `excluded`, or every rejection reason.
fn place<'a>(
    fleet: &dyn Fleet,
    hosts: &'a [Candidate],
    excluded: &[String],
) -> Result<(&'a Candidate, f64), String> {
    let mut best: Option<(f64, &Candidate)> = None;
    let mut reasons = Vec::new();
    let hosts: Vec<_> = hosts
        .iter()
        .filter(|h| !excluded.contains(&h.name))
        .collect();
    let samples = collect_samples(fleet, &hosts);
    for (host, sample) in hosts.into_iter().zip(samples) {
        let Some(sample) = sample else {
            reasons.push(format!("{}: no probe", host.name));
            continue;
        };
        if let Some(reason) = rejection(host, &sample) {
            reasons.push(format!("{}: {reason}", host.name));
        } else {
            let load = load_per_cpu(&sample).unwrap_or(f64::MAX);
            if best.is_none_or(|(b, _)| load < b) {
                best = Some((load, host));
            }
        }
    }
    best.map(|(load, host)| (host, load)).ok_or_else(|| {
        format!(
            "no eligible host for fast checks ({})",
            if reasons.is_empty() {
                "none left to try".into()
            } else {
                reasons.join("; ")
            }
        )
    })
}

#[derive(Serialize)]
pub(super) struct WriterPlacement {
    pub host: String,
    pub reason: String,
}

/// Choose one host for a writer head, retaining the writer host as the last resort.
pub(super) fn place_writer(
    fleet: &dyn Fleet,
    hosts: &[Candidate],
    writer: &str,
) -> WriterPlacement {
    match place(fleet, hosts, &[]) {
        Ok((host, load)) => WriterPlacement {
            host: host.name.clone(),
            reason: format!("eligible host with least load ({load:.2} per CPU)"),
        },
        Err(reason) => WriterPlacement {
            host: writer.to_owned(),
            reason: format!("writer fallback: {reason}"),
        },
    }
}

/// Run on the best host; retry a busy-host failure once on another eligible host.
pub fn dispatch(fleet: &mut dyn Fleet, hosts: &[Candidate]) -> Result<Done, String> {
    let mut attempts: Vec<Attempt> = Vec::new();
    let mut excluded: Vec<String> = Vec::new();
    let mut busy: Option<Outcome> = None;
    loop {
        let host = match place(fleet, hosts, &excluded) {
            Ok((host, _)) => host,
            // A retry with no other eligible host ends on the busy result already in hand.
            Err(error) => {
                let Some(outcome) = busy else {
                    return Err(error);
                };
                return Ok(Done {
                    verdict: Verdict::HostBusy,
                    code: outcome.code,
                    output: outcome.output,
                    attempts,
                });
            }
        };
        let outcome = fleet.run(host);
        let verdict = classify(&outcome);
        attempts.push(Attempt {
            host: host.name.clone(),
            verdict,
        });
        excluded.push(host.name.clone());
        if verdict == Verdict::HostBusy && attempts.len() < MAX_ATTEMPTS {
            busy = Some(outcome);
            continue;
        }
        return Ok(Done {
            verdict,
            code: outcome.code,
            output: outcome.output,
            attempts,
        });
    }
}

/// Attempt verdict counts of a dispatch log, one JSON object per line.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub passed: u64,
    pub host_busy: u64,
    pub test_failure: u64,
    pub ignored: u64,
}

pub fn summarize(log: &str) -> Counts {
    let mut counts = Counts::default();
    for line in log.lines().filter(|l| !l.trim().is_empty()) {
        let verdict = serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|v| serde_json::from_value::<Verdict>(v.get("verdict")?.clone()).ok());
        match verdict {
            Some(Verdict::Pass) => counts.passed += 1,
            Some(Verdict::HostBusy) => counts.host_busy += 1,
            Some(Verdict::TestFailure) => counts.test_failure += 1,
            None => counts.ignored += 1,
        }
    }
    counts
}

#[cfg(test)]
#[path = "fast_check_dispatch_tests.rs"]
mod tests;
