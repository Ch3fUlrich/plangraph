//! Check that custom Cargo test targets can list their cases through libtest.
use serde_json::Value;
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{Seek, SeekFrom},
    path::Path,
};

/// Keep inventory checks identifiable in the exact-head fast-check stamp.
pub(super) const LABEL: &str = "workspace-nextest-list/test";

/// Include workspace inventory when CI selects the main Rust job or a workflow changes.
pub(super) fn step_for(root: &Path, selection: &str, paths: &[String]) -> Option<super::Step> {
    if !root.join("rust/Cargo.toml").is_file() {
        return None;
    }
    (selection.lines().any(|line| line.trim() == "rust=true")
        || paths
            .iter()
            .any(|path| path.starts_with(".github/workflows/")))
    .then(|| {
        super::step(
            LABEL,
            &[
                "cargo",
                "nextest",
                "list",
                "--workspace",
                "--manifest-path",
                "rust/Cargo.toml",
                "--message-format",
                "json",
            ],
        )
    })
}

/// Decode nextest's workspace list and check each custom harness declared by the workspace.
fn validate(
    root: &Path,
    mut result: File,
    cargo: &OsStr,
    cargo_path: Option<&OsStr>,
) -> Result<(), String> {
    result
        .seek(SeekFrom::Start(0))
        .map_err(|error| error.to_string())?;
    let inventory: Value = serde_json::from_reader(result).map_err(|error| error.to_string())?;
    if !inventory["rust-suites"].is_object() {
        return Err("nextest did not report the workspace inventory".into());
    }
    let workspace = crate::deploy_manifest::scan::workspace_metadata(root, cargo, cargo_path)?;
    let packages = workspace["packages"]
        .as_array()
        .ok_or("workspace packages absent")?;
    for package in packages {
        let name = package["name"].as_str().ok_or("package name absent")?;
        let path = package["manifest_path"]
            .as_str()
            .ok_or("package manifest path absent")?;
        let manifest = manifest(Path::new(path))?;
        for target in manifest
            .get("test")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
        {
            if target.get("harness").and_then(toml::Value::as_bool) == Some(false)
                && target.get("test").and_then(toml::Value::as_bool) != Some(false)
            {
                let test = target
                    .get("name")
                    .and_then(toml::Value::as_str)
                    .ok_or("custom harness has no name")?;
                if harness_runs_on_host(name, test, std::env::consts::OS) {
                    require_listed(&inventory, name, test)?;
                }
            }
        }
    }
    Ok(())
}

/// Execute listing before compilation and test steps can use a defective test harness.
pub(super) fn run(
    root: &Path,
    step: &super::Step,
    target: &super::Held,
    cargo_path: Option<&std::ffi::OsStr>,
    encoded: &str,
) -> Result<(), String> {
    let inventory = tempfile::tempfile().map_err(|error| error.to_string())?;
    let mut command = std::process::Command::new(&step.args[0]);
    command.current_dir(root).args(&step.args[1..]);
    command.stdout(inventory.try_clone().map_err(|error| error.to_string())?);
    super::replay::scrub_test_env(&mut command);
    super::configure_cargo_check(&mut command, target, cargo_path, encoded, true);
    let status = super::run_step(&mut command, &step.args[0], target, &mut Vec::new())
        .map_err(|error| error.to_string())?;
    if !status.success() {
        return Err(format!("nextest could not list workspace tests ({status})"));
    }
    validate(root, inventory, OsStr::new(&step.args[0]), cargo_path)
}

/// Fleet launch parity only has a Linux test body. Other custom harnesses must list on every host.
fn harness_runs_on_host(package: &str, target: &str, os: &str) -> bool {
    (package, target) != ("pg-spawnd", "fleet_launch_parity") || os == "linux"
}

#[cfg(test)]
#[path = "fast_check_nextest_tests.rs"]
mod tests;

/// Read a Cargo manifest used for validation of the workspace that nextest listed.
fn manifest(path: &Path) -> Result<toml::Value, String> {
    fs::read_to_string(path)
        .map_err(|error| error.to_string())?
        .parse()
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// A custom harness must supply at least one test case through the libtest list protocol.
fn require_listed(inventory: &Value, package: &str, target: &str) -> Result<(), String> {
    let binary = format!("{package}::{target}");
    if inventory["rust-suites"][&binary]["testcases"]
        .as_object()
        .is_some_and(|cases| !cases.is_empty())
    {
        Ok(())
    } else {
        Err(format!(
            "custom harness {binary} did not list any test cases"
        ))
    }
}
