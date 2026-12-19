//! Separate Cargo preparation from execution of the selected test harnesses.

use super::{target::SlotRef, Step};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    io::{self, Read, Seek, Write},
    process::{Command, Output},
    time::{Duration, Instant},
};

/// A check without a caller-specified wait may use a temporary slot, within this prep limit.
pub(super) const DEFAULT_PREPARE_BUDGET: Duration = Duration::from_secs(900);

/// Describe a phase using the same shape for lease, cache, compile and harness observations.
pub(super) fn phase(
    phase: &str,
    status: &str,
    since: Instant,
    slot: Option<usize>,
    step: Option<&str>,
    detail: Value,
) {
    let mut row = json!({
        "phase": phase, "status": status, "elapsed_ms": since.elapsed().as_millis(),
        "slot": slot, "step": step, "tests_started": 0,
    });
    if let Some(detail) = detail.as_object() {
        row.as_object_mut()
            .expect("phase object")
            .extend(detail.clone());
    }
    println!("FAST-CHECK-PHASE {row}");
}

/// Keep preparation scoped to direct test commands in the primary workspace.
pub(super) fn applies(step: &Step) -> bool {
    step.args.starts_with(&["cargo".into(), "test".into()])
        && step
            .args
            .windows(2)
            .any(|args| args == ["--manifest-path", "rust/Cargo.toml"])
}

/// Clone the check command and compile the selected targets without entering their harnesses.
pub(super) fn compile(
    command: &Command,
    deadline: Instant,
    slot: &impl SlotRef,
) -> io::Result<Output> {
    let mut prepare = Command::new(command.get_program());
    prepare.current_dir(
        command
            .get_current_dir()
            .expect("fast check working directory"),
    );
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => prepare.env(key, value),
            None => prepare.env_remove(key),
        };
    }
    let args = command.get_args();
    for arg in args {
        if arg == "--" {
            break;
        }
        prepare.arg(arg);
    }
    prepare.args(["--no-run", "--message-format=json"]);
    pg_worker_core::cargo_pool::configure_build_command(
        &mut prepare,
        slot.primary(),
        pg_worker_core::cargo_pool::host_cores(),
        None,
        pg_worker_core::rust_build::BuildMode::Suite,
    )?;
    let mut stdout = tempfile::tempfile()?;
    prepare.stdout(stdout.try_clone()?);
    let status = pg_worker_core::stall::status_until_with(
        &mut prepare,
        deadline,
        Instant::now,
        std::thread::sleep,
    )?;
    stdout.rewind()?;
    let mut messages = Vec::new();
    stdout.read_to_end(&mut messages)?;
    Ok(Output {
        status,
        stdout: messages,
        stderr: Vec::new(),
    })
}

/// Classify cache readiness from Cargo's artifact events.
fn cache(output: &[u8]) -> &'static str {
    let mut warm = false;
    for line in output.split(|byte| *byte == b'\n') {
        let Ok(event) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if event["reason"] == "compiler-artifact" {
            match event["fresh"].as_bool() {
                Some(false) => return "rebuilt",
                Some(true) => warm = true,
                None => {}
            }
        }
    }
    if warm {
        "warm"
    } else {
        "unknown"
    }
}

/// Complete or refuse preparation before starting a test process.
pub(super) fn prepare(
    command: &Command,
    deadline: Instant,
    lease: &impl SlotRef,
    label: &str,
) -> super::Result<Output> {
    let started = Instant::now();
    let slot = Some(lease.slot_index());
    let step = Some(label);
    phase("cache", "started", started, slot, step, Value::Null);
    phase("compile", "started", started, slot, step, Value::Null);
    match compile(command, deadline, lease) {
        Ok(output) => {
            let status = if output.status.success() {
                "completed"
            } else {
                "failed"
            };
            phase("compile", status, started, slot, step, Value::Null);
            phase(
                "cache",
                status,
                started,
                slot,
                step,
                json!({"cache_readiness": cache(&output.stdout)}),
            );
            if !output.status.success() {
                for line in output.stdout.split(|byte| *byte == b'\n') {
                    match serde_json::from_slice::<Value>(line) {
                        Ok(row) if row["reason"] == "compiler-message" => {
                            if let Some(rendered) = row["message"]["rendered"].as_str() {
                                eprint!("{rendered}");
                            }
                        }
                        Err(_) => {
                            let _ = io::stderr().write_all(line);
                            let _ = io::stderr().write_all(b"\n");
                        }
                        _ => {}
                    }
                }
            }
            Ok(output)
        }
        Err(error) if error.kind() == io::ErrorKind::TimedOut => {
            phase("compile", "timed_out", started, slot, step, Value::Null);
            let (notice, error) = preparation_timeout(label);
            eprintln!("{notice}");
            Err(error)
        }
        Err(error) => Err(format!("Cargo preparation for {label}: {error}")),
    }
}

/// Dispatchers recognize an empty admission attempt without probing CPU load.
fn preparation_timeout(label: &str) -> (Value, String) {
    (
        json!({"reason": "host_busy", "stage": "cargo_prepare", "tests_started": 0, "step": label}),
        format!("{}: preparation timed out for {label}", super::POOL_BUSY),
    )
}

#[test]
fn preparation_timeout_reports_zero_test_starts_and_keeps_busy_exit() {
    let (notice, error) = preparation_timeout("fixture");
    assert_eq!(notice["reason"], "host_busy");
    assert_eq!(notice["stage"], "cargo_prepare");
    assert_eq!(notice["tests_started"], 0);
    assert_eq!(super::exit_code(&Err(error)), 75);
}

/// Preparation timeout diagnostics identify the specific step without counting a test start.
#[test]
fn preparation_timeout_has_the_zero_test_busy_contract() {
    assert_eq!(
        preparation_timeout("fixture").0,
        json!({"reason": "host_busy", "stage": "cargo_prepare", "tests_started": 0, "step": "fixture"})
    );
}

/// Read the harness label printed by Cargo before libtest starts.
pub(super) fn running_binary(line: &str) -> Option<&str> {
    line.trim_start()
        .strip_prefix("Running ")?
        .split_once(" (")
        .map(|(label, _)| label)
}

/// Pair Cargo's stderr announcements with actual libtest starts on stdout.
#[derive(Default)]
pub(super) struct HarnessStarts {
    binaries: VecDeque<String>,
    counts: VecDeque<u64>,
}

impl HarnessStarts {
    /// Add one Cargo binary announcement and return a start once both streams agree.
    pub(super) fn binary(&mut self, line: &str) -> Option<(String, u64)> {
        self.binaries.push_back(running_binary(line)?.to_owned());
        self.next()
    }

    /// Add one libtest start count and return a start once the binary is known.
    pub(super) fn count(&mut self, line: &str) -> Option<(String, u64)> {
        let (count, tail) = line.trim().strip_prefix("running ")?.split_once(" test")?;
        if !matches!(tail, "" | "s") {
            return None;
        }
        self.counts.push_back(count.parse().ok()?);
        self.next()
    }

    /// Drain an announcement and its matching start atomically.
    fn next(&mut self) -> Option<(String, u64)> {
        if self.binaries.is_empty() || self.counts.is_empty() {
            return None;
        }
        Some((self.binaries.pop_front()?, self.counts.pop_front()?))
    }
}
