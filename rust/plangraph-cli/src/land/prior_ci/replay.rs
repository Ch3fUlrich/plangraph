//! Turn failed jobs into bounded, platform-specific replay commands.

use super::Receipt;
use crate::ci_watch::{github::Github, logs, train_reds};
use crate::fast_checks::red::{cargo_target, RustFailures};
use pg_worker_core::host_command::capture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeSet, path::Path, process::Command, sync::LazyLock, time::Duration};

const BUDGET: Duration = Duration::from_secs(900);

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Check {
    Pytest(String),
    Rust(String),
    Cargo(Vec<String>),
}

/// Strip forge timestamps and terminal colors before processing libtest records.
fn log_line(line: &str) -> &str {
    let line = line
        .splitn(3, '\t')
        .nth(2)
        .filter(|text| text.starts_with(|c: char| c.is_ascii_digit()))
        .unwrap_or(line);
    line.split_once(' ')
        .filter(|(stamp, _)| stamp.as_bytes().get(10) == Some(&b'T') && stamp.ends_with('Z'))
        .map_or(line, |(_, text)| text)
}

/// Get the failed steps when the general job log exceeded the CI Watch size limit.
fn failed_log(gh: &mut impl Github, receipt: &Receipt, job: u64) -> String {
    let log = gh.log(job).unwrap_or_default();
    if !log.is_empty() && !log.contains("[log truncated") {
        return log;
    }
    gh.failed_log(receipt.run, receipt.attempt, job)
        .unwrap_or_default()
}

/// Collect exact nextest, libtest and pytest selectors from one job.
fn named(log: &str) -> BTreeSet<Check> {
    static ANSI: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").unwrap());
    let plain = ANSI.replace_all(log, "");
    let mut checks = BTreeSet::new();
    let normalized = plain.lines().map(log_line).collect::<Vec<_>>().join("\n");
    for name in logs::named_failures(&normalized) {
        if train_reds::valid_node(&name) {
            checks.insert(Check::Pytest(name));
        } else if train_reds::rust_case(&name).is_some() {
            checks.insert(Check::Rust(name));
        }
    }
    let mut failures = RustFailures::default();
    let mut cases = Vec::new();
    let mut failed_targets = BTreeSet::new();
    for line in normalized.lines() {
        failures.observe(line);
        if let Some(binary) = cargo_target(line).filter(|_| line.trim_start().starts_with('`')) {
            failed_targets.insert(binary);
        }
        if let Some(binary) =
            cargo_target(line).filter(|_| line.trim_start().starts_with("error: test failed"))
        {
            if let Some(group) = failures.groups.pop() {
                cases.push((binary, group));
            }
        }
    }
    for (binary, group) in cases {
        if !failed_targets.is_empty() && !failed_targets.contains(&binary) {
            continue;
        }
        let binary = binary
            .strip_suffix("/lib")
            .map(str::to_owned)
            .unwrap_or_else(|| binary.replace("/test/", "::").replace("/bin/", "::bin/"));
        for name in group {
            let selector = format!("{binary} {name}");
            if train_reds::rust_case(&selector).is_some() {
                checks.insert(Check::Rust(selector));
            }
        }
    }
    checks
}

/// Read simple Cargo steps with identical names in the candidate Windows workflow.
fn windows_job(source: &str, job: &str, row: &Value) -> Result<BTreeSet<Check>, String> {
    use saphyr::{LoadableYamlNode, Yaml};
    let docs = Yaml::load_from_str(source).map_err(|error| error.to_string())?;
    let steps = docs
        .first()
        .and_then(|doc| doc.as_mapping_get("jobs"))
        .and_then(|jobs| jobs.as_mapping_get(job))
        .and_then(|job| job.as_mapping_get("steps"))
        .and_then(Yaml::as_sequence)
        .ok_or("Windows workflow job has no steps")?;
    let failed: Vec<_> = row["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|step| step["conclusion"] == "failure")
        .collect();
    failed
        .into_iter()
        .map(|failed| {
            let step = steps
                .iter()
                .find(|step| {
                    step.as_mapping_get("name").and_then(Yaml::as_str) == failed["name"].as_str()
                })
                .ok_or("failed Windows step is absent")?;
            let run = step
                .as_mapping_get("run")
                .and_then(Yaml::as_str)
                .ok_or("failed Windows step has no command")?;
            let args: Vec<_> = run.split_ascii_whitespace().map(str::to_owned).collect();
            if run.lines().count() != 1 || !valid_cargo(&args) {
                return Err("failed Windows step requires a native replay recipe".into());
            }
            Ok(Check::Cargo(args))
        })
        .collect()
}

/// Accept direct Cargo argv only. Shell syntax and workflow expressions require a separate recipe.
fn valid_cargo(args: &[String]) -> bool {
    matches!(args, [cargo, verb, ..] if cargo == "cargo" && ["test", "check", "build", "clippy", "fmt"].contains(&verb.as_str()))
        && args.iter().all(|word| {
            word.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_./:=,".contains(&byte))
        })
}

/// Run known checks for each red job. An unsupported failure leaves the prior run blocked.
pub(super) fn run(
    gh: &mut impl Github,
    receipt: &Receipt,
    jobs: &[Value],
    checkout: &Path,
    python: &dyn Fn() -> Command,
) -> Result<(), String> {
    let mut linux = BTreeSet::new();
    let mut windows = BTreeSet::new();
    for job in jobs {
        let name = job["name"].as_str().ok_or("missing failed job name")?;
        if name == "ci-gate" && jobs.len() > 1 && gate_failed_on_dependencies(job) {
            continue;
        }
        let id = job["id"].as_u64().ok_or("missing failed job ID")?;
        let windows_key = match name {
            "Rust spawner and worker core tests on Windows" => Some("rust-windows"),
            "Rust pg-worker-core tests on Windows" => Some("rust-windows-core"),
            _ => None,
        };
        let log = failed_log(gh, receipt, id);
        let mut selected = named(&log);
        if let Some(key) = windows_key.filter(|_| selected.is_empty()) {
            let source = super::git::out(
                checkout,
                &[
                    "show",
                    &format!("{}:.github/workflows/tests.yml", receipt.failed_head),
                ],
            )
            .map_err(|_| "prior CI: pinned Windows workflow object is unavailable")?;
            selected = windows_job(&source, key, job)
                .map_err(|error| format!("prior CI: {name}: {error}"))?;
        }
        if selected.is_empty() {
            return Err(format!(
                "prior CI: run {} job {id} ({}) has no exact replay; for suspected flakes use gh run rerun {} --failed",
                receipt.run, logs::scrub(name), receipt.run
            ));
        }
        if windows_key.is_some() {
            windows.extend(selected);
        } else {
            linux.extend(selected);
        }
    }
    if !linux.is_empty() {
        if !cfg!(target_os = "linux") {
            return Err("prior CI: Linux checks require a Linux work host".into());
        }
        execute(checkout, linux, python)?;
    }
    if !windows.is_empty() {
        return route_windows(checkout, &receipt.head, windows, python);
    }
    Ok(())
}

/// The aggregate Gate step follows red dependencies. Independent gate failures require proof.
fn gate_failed_on_dependencies(job: &Value) -> bool {
    job["steps"].as_array().is_some_and(|steps| {
        let failed: Vec<_> = steps
            .iter()
            .filter(|step| step["conclusion"] == "failure")
            .collect();
        matches!(failed.as_slice(), [step] if step["name"] == "Gate")
    })
}

/// Run the Windows inventory on a native Windows checkout of the pinned head.
fn route_windows(
    checkout: &Path,
    head: &str,
    checks: BTreeSet<Check>,
    python: &dyn Fn() -> Command,
) -> Result<(), String> {
    if cfg!(windows) {
        return execute(checkout, checks, python);
    }
    let host = std::env::var("PLANGRAPH_CI_WINDOWS_HOST").map_err(|_| {
        "prior CI: set PLANGRAPH_CI_WINDOWS_HOST to the native Windows registry host"
    })?;
    let bytes = serde_json::to_vec(&checks).map_err(|error| error.to_string())?;
    let encoded: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let mut cmd = Command::new(std::env::current_exe().map_err(|error| error.to_string())?);
    cmd.args(["host-run", "--host", &host])
        .arg(checkout)
        .arg(format!(
            "plangraph land-train replay-prior-ci-windows --head {head} --checks {encoded}"
        ));
    super::super::join_check::check_output(
        capture(&mut cmd, BUDGET).map_err(|error| error.to_string())?,
    )
}

/// Refuse a routed Windows replay if it landed on WSL or on a different checkout.
pub(in crate::land) fn windows_cli(
    head: &str,
    encoded: &str,
    python: &dyn Fn() -> Command,
) -> Result<Vec<String>, String> {
    let checkout = Path::new(".");
    if !cfg!(windows) || super::git::out(checkout, &["rev-parse", "HEAD"])? != head {
        return Err("prior CI: expected the pinned head on native Windows".into());
    }
    if encoded.len() > 100_000
        || !encoded.len().is_multiple_of(2)
        || !encoded.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("prior CI: invalid Windows replay inventory".into());
    }
    let bytes = (0..encoded.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&encoded[i..i + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    let checks: BTreeSet<Check> =
        serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if checks.is_empty() {
        return Err("prior CI: empty Windows replay inventory".into());
    }
    execute(checkout, checks, python)?;
    Ok(vec![format!("native Windows prior CI passed on {head}")])
}

/// Run the exact selector and require a reported pass rather than a skip or zero matches.
fn execute(
    checkout: &Path,
    checks: BTreeSet<Check>,
    python: &dyn Fn() -> Command,
) -> Result<(), String> {
    for check in checks {
        let (mut command, expected) = match &check {
            Check::Pytest(node) if train_reds::valid_node(node) => {
                let mut cmd = python();
                cmd.args(["-B", "-m", "pytest", "-q", "--color=no", "-rp", "--", node]);
                (cmd, Some(format!("PASSED {node}")))
            }
            Check::Rust(selector) if train_reds::rust_case(selector).is_some() => {
                let (binary, test) = selector.split_once(' ').unwrap();
                let package = binary.split("::").next().unwrap_or(binary);
                let manifest = crate::fast_check_packages::packages(checkout, &[], true, false)?
                    .into_iter()
                    .find(|entry| entry.name == package)
                    .ok_or_else(|| format!("prior CI: no Cargo manifest for {package}"))?
                    .manifest;
                let mut cmd = Command::new("cargo");
                cmd.args([
                    "nextest",
                    "run",
                    "--manifest-path",
                    &manifest,
                    "--no-tests=fail",
                    "--status-level=pass",
                    "--retries=0",
                    "-E",
                    &format!("binary_id(={binary}) & test(={test})"),
                ]);
                (cmd, Some(format!("{binary} {test}")))
            }
            Check::Cargo(args) if valid_cargo(args) => {
                let mut cmd = Command::new(&args[0]);
                cmd.args(&args[1..]);
                (cmd, None)
            }
            _ => return Err("prior CI: invalid replay selector".into()),
        };
        let cwd = if expected.is_none() {
            checkout.join("rust")
        } else {
            checkout.to_path_buf()
        };
        crate::fast_checks::replay::scrub_test_env(&mut command);
        command.current_dir(cwd);
        let output = capture(&mut command, BUDGET).map_err(|error| error.to_string())?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reported = match (&check, expected) {
            (Check::Pytest(_), Some(pass)) => stdout
                .lines()
                .any(|line| line == pass || line.starts_with(&format!("{pass} "))),
            (Check::Rust(_), Some(pass)) => stderr
                .lines()
                .any(|line| line.contains("PASS") && line.trim_end().ends_with(&pass)),
            _ => true,
        };
        super::super::join_check::check_output(output)?;
        if !reported {
            return Err(format!("prior CI: {check:?} did not report a passing test"));
        }
        println!("prior CI replay passed: {check:?}");
    }
    Ok(())
}

/// Exercise replay parsing with timestamped, colorized forge output from an integration target.
#[cfg(test)]
pub(super) fn assert_libtest_replay() {
    let log = concat!(
        "job\tstep\t2026-12-15T11:08:00Z test module::red ... FAILED\n",
        "job\tstep\t2026-12-15T11:08:01Z test result: FAILED. 0 passed; 1 failed\n",
        "job\tstep\t2026-12-15T11:08:02Z \x1b[31merror\x1b[0m: test failed, to rerun pass `-p demo --test integration`\n",
    );
    assert_eq!(
        named(log),
        BTreeSet::from([Check::Rust("demo::integration module::red".into())])
    );
}

/// Keep the Windows job bound to its failed step even if other job steps passed.
#[cfg(test)]
pub(super) fn assert_windows_step() {
    let source = "jobs:\n  rust-windows:\n    steps:\n      - name: Setup contract\n        run: cargo test --locked -p demo --test setup\n";
    let row = serde_json::json!({"steps":[{"name":"Setup contract","conclusion":"failure"}]});
    assert_eq!(
        windows_job(source, "rust-windows", &row).unwrap(),
        BTreeSet::from([Check::Cargo(
            ["cargo", "test", "--locked", "-p", "demo", "--test", "setup"]
                .map(str::to_owned)
                .to_vec()
        )])
    );
}

/// Truncated nextest logs include the forge job and step prefix.
#[test]
fn nextest_replay_parses_failed_step_log_prefix() {
    let log = "Rust worker\tNextest\t2026-12-15T11:08:00Z \x1b[31mFAIL\x1b[0m [  0.012s] pg-worker::lease worker::holds_lease\n";
    assert_eq!(
        named(log),
        BTreeSet::from([Check::Rust("pg-worker::lease worker::holds_lease".into())])
    );
}
