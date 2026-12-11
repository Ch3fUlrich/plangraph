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
    windows: CrossCheck,
}

#[derive(Deserialize)]
struct RustTest {
    package: String,
    test: String,
}

#[derive(Deserialize)]
struct CrossCheck {
    target: String,
    packages: Vec<String>,
}

impl CrossCheck {
    /// Build the Windows check for libraries, binaries and test targets.
    fn command(&self) -> Command {
        let mut cargo = Command::new("cargo");
        cargo.args(["check", "--target", &self.target, "--all-targets"]);
        cargo.args(self.packages.iter().flat_map(|package| ["-p", package]));
        cargo
    }
}

/// Run the fixed inventory and recurring train failures within the joined check budget.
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
    run_cargo(
        checkout,
        config.windows.command(),
        &format!("Windows cross-check ({})", config.windows.target),
        budget.saturating_sub(started.elapsed()),
    )?;
    for test in config.rust {
        let mut cargo = Command::new("cargo");
        cargo.args(["test", "-p", &test.package, "--test", &test.test]);
        run_cargo(
            checkout,
            cargo,
            &format!("{} {}", test.package, test.test),
            budget.saturating_sub(started.elapsed()),
        )?;
    }
    Ok(())
}

/// Run one inventory check in the joined Rust workspace and preserve attributable diagnostics.
fn run_cargo(
    checkout: &Path,
    mut cargo: Command,
    label: &str,
    remaining: Duration,
) -> Result<(), String> {
    if remaining.is_zero() {
        return Err(format!(
            "joined regressions: deadline exhausted before {label}"
        ));
    }
    cargo.current_dir(checkout.join("rust"));
    let output = pg_worker_core::host_command::capture(&mut cargo, remaining)
        .map_err(|error| format!("joined regressions: {label}: {error}"))?;
    super::join_check::check_output(output)
        .map_err(|failure| format!("joined regressions: {label} failed: {failure}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_inventory_covers_windows_and_ci_setup() {
        let config: Config = toml::from_str(DOWNSTREAM_TESTS).unwrap();
        let command = config.windows.command();
        assert_eq!(
            command
                .get_args()
                .map(|arg| arg.to_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "check",
                "--target",
                "x86_64-pc-windows-gnu",
                "--all-targets",
                "-p",
                "pg-worker-core",
                "-p",
                "pg-spawnd",
                "-p",
                "pg-jail",
            ]
        );
        assert!(config.tests.contains("tests/test_ci_rust_toolchain.py"));
        assert!(config
            .tests
            .contains("tests/test_workflow_download_retry.py"));
    }
}
