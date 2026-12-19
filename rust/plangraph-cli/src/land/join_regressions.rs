//! Read the trusted regression inventory and run it inside a joined candidate tree.
use crate::ci_watch::train_reds;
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
    recorded: BTreeSet<String>,
    python: &dyn Fn() -> Command,
    budget: Duration,
) -> Result<(), String> {
    if budget.is_zero() {
        return Err("join-check: regression check deadline exhausted".into());
    }
    let config: Config = toml::from_str(DOWNSTREAM_TESTS).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let remaining = || budget.saturating_sub(started.elapsed());
    run_recorded(checkout, recorded, python, budget)?;
    if let Some(test) = config
        .tests
        .iter()
        .find(|test| !checkout.join(test).is_file())
    {
        return Err(format!(
            "joined regressions: required test {test} is missing"
        ));
    }
    run_pytest(
        checkout,
        python,
        &config.tests.iter().collect::<Vec<_>>(),
        remaining(),
    )?;
    run_cargo(
        checkout,
        config.windows.command(),
        &format!("Windows cross-check ({})", config.windows.target),
        remaining(),
    )?;
    for test in config.rust {
        let mut cargo = Command::new("cargo");
        cargo.args(["test", "-p", &test.package, "--test", &test.test]);
        run_cargo(
            checkout,
            cargo,
            &format!("{} {}", test.package, test.test),
            remaining(),
        )?;
    }
    Ok(())
}

/// Replay only named failures from the previous train on its replacement tree.
pub(super) fn run_recorded(
    checkout: &Path,
    recorded: BTreeSet<String>,
    python: &dyn Fn() -> Command,
    budget: Duration,
) -> Result<(), String> {
    let started = Instant::now();
    let remaining = || budget.saturating_sub(started.elapsed());
    let nodes: Vec<_> = recorded
        .iter()
        .filter(|test| train_reds::valid_node(test))
        .filter(|test| checkout.join(test.split_once("::").unwrap().0).is_file())
        .collect();
    if !nodes.is_empty() {
        run_pytest(checkout, python, &nodes, remaining())?;
    }
    let rust = recorded
        .iter()
        .filter_map(|test| Some((test, train_reds::rust_case(test)?)))
        .collect::<Vec<_>>();
    if !rust.is_empty() {
        let packages = crate::fast_check_packages::packages(checkout, &[], true, false)?;
        for (test, case) in rust {
            let Some(package) = packages.iter().find(|package| package.name == case.package) else {
                eprintln!(
                    "joined regressions: package {} is absent from the candidate",
                    case.package
                );
                continue;
            };
            let mut cargo = Command::new("cargo");
            cargo
                .args(["test", "-p", case.package, "--manifest-path"])
                .arg(checkout.join(&package.manifest));
            match case.target {
                Some((kind, name)) => {
                    cargo.args([kind, name]);
                }
                None => {
                    cargo.arg("--lib");
                }
            }
            cargo.args(["--", "--exact", case.test]);
            run_cargo(checkout, cargo, test, remaining())?;
        }
    }
    Ok(())
}

/// Execute the supplied pytest selectors and retain named failures for joined-tree attribution.
fn run_pytest(
    checkout: &Path,
    python: &dyn Fn() -> Command,
    tests: &[&String],
    budget: Duration,
) -> Result<(), String> {
    if budget.is_zero() {
        return Err("joined regressions: deadline exhausted before pytest".into());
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
    #[cfg(unix)]
    fn a_red_recorded_node_stops_before_the_fixed_inventory() {
        let checkout = tempfile::tempdir().unwrap();
        let node = "tests/test_recent.py::test_regression";
        std::fs::create_dir(checkout.path().join("tests")).unwrap();
        std::fs::write(checkout.path().join("tests/test_recent.py"), "").unwrap();
        let python = || {
            let mut command = Command::new("sh");
            command.args(["-c", "printf 'FAILED %s\\n' \"$6\"; exit 1", "fixture"]);
            command
        };
        let error = run(
            checkout.path(),
            BTreeSet::from([node.into()]),
            &python,
            Duration::from_secs(10),
        )
        .unwrap_err();
        assert!(error.contains(node), "{error}");
    }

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

    /// Every fixed pytest path must exist in the checkout the join check runs on.
    #[test]
    fn preflight_inventory_contains_existing_test_files() {
        let config: Config = toml::from_str(DOWNSTREAM_TESTS).unwrap();
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for path in config.tests {
            assert!(checkout.join(&path).is_file(), "missing joined test {path}");
        }
    }
}
