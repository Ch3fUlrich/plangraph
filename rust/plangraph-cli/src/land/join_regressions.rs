//! Read the trusted regression inventory and run it inside a joined candidate tree.
use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

const DOWNSTREAM_TESTS: &str = include_str!("join-regressions.toml");

#[derive(Deserialize)]
struct Config {
    tests: BTreeSet<String>,
    rust: Vec<RustTest>,
}

#[derive(Deserialize)]
struct RustTest {
    package: String,
    test: String,
}

/// Run the fixed inventory and recurring train failures with a single bounded pytest process.
pub(super) fn run(
    checkout: &Path,
    recurring: BTreeSet<String>,
    python: &dyn Fn() -> Command,
    budget: Duration,
) -> Result<(), String> {
    if budget.is_zero() {
        return Err("join-check: regression check deadline exhausted".into());
    }
    let config: Config = toml::from_str(DOWNSTREAM_TESTS).map_err(|error| error.to_string())?;
    let started = Instant::now();
    if let Some(test) = config
        .tests
        .iter()
        .find(|test| !checkout.join(test).is_file())
    {
        return Err(format!(
            "joined regressions: required test {test} is missing"
        ));
    }
    let tests: Vec<_> = config
        .tests
        .union(&recurring)
        .filter(|test| {
            let file = test.split("::").next().unwrap_or_default();
            checkout.join(file).is_file()
        })
        .collect();
    if tests.is_empty() {
        return Err("joined regressions: no recorded test exists in the candidate".into());
    }
    let mut command = python();
    super::cut_gate::pin_env(&mut command);
    command
        .current_dir(checkout)
        .args(["-B", "-m", "pytest", "-q", "--"]);
    command.args(tests);
    let output = pg_worker_core::host_command::capture(&mut command, budget)
        .map_err(|error| format!("joined regressions: {error}"))?;
    if !output.status.success() {
        let out = String::from_utf8_lossy(&output.stdout);
        let err = String::from_utf8_lossy(&output.stderr);
        let failures = crate::ci_watch::logs::failures(&format!("{out}\n{err}"));
        let first = failures
            .values()
            .next()
            .map(String::as_str)
            .unwrap_or("no failure output");
        return Err(format!(
            "joined regressions failed ({}): {}\n{first}",
            output.status,
            failures.keys().cloned().collect::<Vec<_>>().join(", "),
        ));
    }
    for test in config.rust {
        let remaining = budget.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err("joined regressions: deadline exhausted".into());
        }
        let mut cargo = Command::new("cargo");
        cargo.current_dir(checkout.join("rust")).args([
            "test",
            "-p",
            &test.package,
            "--test",
            &test.test,
        ]);
        let output = pg_worker_core::host_command::capture(&mut cargo, remaining)
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(format!(
                "joined regressions: {} {} failed: {}",
                test.package,
                test.test,
                crate::ci_watch::logs::scrub(&String::from_utf8_lossy(&output.stderr))
            ));
        }
    }
    Ok(())
}
