//! Read-only rollout health probes.
use pg_worker_core::host_command;
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

/// Run one bounded command on the candidate checkout and surface its sanitized failure.
pub(super) fn command(repo: &Path, program: &OsStr, args: &[&str]) -> Result<String, String> {
    let output = host_command::capture(
        Command::new(program)
            .current_dir(repo)
            .args(args)
            .stdin(Stdio::null()),
        Duration::from_secs(30),
    )
    .map_err(|error| format!("{}: {error}", program.to_string_lossy()))?;
    if !output.status.success() {
        return Err(format!(
            "{} exited {}: {}",
            program.to_string_lossy(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Exercise each installed executable at its harmless CLI entry point.
pub(super) fn binary_health(repo: &Path, bin: &Path, names: &[String]) -> Result<(), String> {
    let isolated = tempfile::tempdir().map_err(|e| e.to_string())?;
    for name in names {
        let exe = bin.join(name);
        let probe = name.strip_suffix(".exe").unwrap_or(name);
        if probe == "pg-spawnd" {
            command(repo, exe.as_os_str(), &["health", "--json"])?;
            continue;
        }
        let (args, usage_exit) = match probe {
            "pg-disk-hygiene" | "pg-worktree-sweep" | "flow-watchdog" | "pg-process-cwds" => {
                (&["--help"][..], 1)
            }
            "pg-keeper-backup" => (&["--help"][..], 2),
            "pg-ctx" | "turn-budget-hook" => (&["--help"][..], 0),
            _ => (&["--version"][..], 0),
        };
        let output = host_command::capture(
            Command::new(&exe)
                .args(args)
                .stdin(Stdio::null())
                .current_dir(isolated.path())
                .env_clear()
                .env("HOME", isolated.path())
                .env("USERPROFILE", isolated.path()),
            Duration::from_secs(30),
        )
        .map_err(|e| format!("{name}: {e}"))?;
        if !output.status.success() && output.status.code() != Some(usage_exit) {
            return Err(format!(
                "{name} exited {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
    }
    Ok(())
}

/// Dispatch a configured read-only health probe without a shell.
pub(super) fn health(repo: &Path, argv: &[String]) -> Result<(), String> {
    let args = argv[1..].iter().map(String::as_str).collect::<Vec<_>>();
    command(repo, OsStr::new(&argv[0]), &args).map(|_| ())
}

/// Capture failed unit names before and after the activation.
pub(super) fn failed_units(repo: &Path) -> Result<BTreeSet<String>, String> {
    let result = command(
        repo,
        OsStr::new("systemctl"),
        &[
            "--user",
            "list-units",
            "--state=failed",
            "--plain",
            "--no-legend",
            "--no-pager",
        ],
    )?;
    Ok(result
        .lines()
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .collect())
}
