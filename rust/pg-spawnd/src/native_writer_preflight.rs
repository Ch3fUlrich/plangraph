//! Token-free validation of the admitted native Codex sandbox.
use super::{Host, Path};
use crate::native_writer_sandbox::{sandbox_options, write_probe_targets};
use pg_worker_core::fast_check_stamp::push_with_receipt::LOCAL_HOOK_DECLINED;
use serde_json::Value;
use std::{path::PathBuf, process::Command, time::Duration};

/// Test the resolved Codex executable and its sandbox in the actual writer checkout.
pub(super) fn preflight(host: &Host, codex: &Path, writer: &Command) -> Result<(), String> {
    preflight_with(host, codex, writer, pg_worker_core::host_command::capture)
}

/// Run native preflight through the supplied, bounded process boundary.
fn preflight_with(
    host: &Host,
    codex: &Path,
    writer: &Command,
    mut capture: impl FnMut(&mut Command, Duration) -> std::io::Result<std::process::Output>,
) -> Result<(), String> {
    probe_writes(host, codex, writer, &mut capture)?;
    let record = super::commands::read_record(&host.record_path).unwrap_or(Value::Null);
    let pin = host.review_python(&record)?;
    let mut command = host.helper_python(pin.as_ref());
    command
        .current_dir(&host.cwd)
        .env("PATH", &host.tool_path)
        .args(["-c", "import sys; from plangraph.spawner.launch_spec import native_codex_preflight; sys.exit(native_codex_preflight(sys.argv[1:]))"])
        .arg(codex)
        .arg(&host.state);
    for option in sandbox_options(writer) {
        command.arg("-c").arg(option);
    }
    let output = capture(&mut command, Duration::from_secs(1500))
        .map_err(|error| format!("preflight_shell: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(stderr
        .lines()
        .find(|line| line.starts_with("preflight_"))
        .unwrap_or("preflight_shell: native preflight process failed")
        .to_owned())
}

/// Honor the selected Codex home's unattended policy on fresh and resumed turns.
fn check_approval(writer: &Command) -> Result<(), String> {
    let setting = |name: &str| {
        writer
            .get_envs()
            .find(|(key, _)| *key == name)
            .map_or_else(
                || {
                    if writer.get_program() == "systemd-run" {
                        let prefix = format!("{name}=");
                        writer
                            .get_args()
                            .find_map(|arg| arg.to_str()?.strip_prefix(&prefix).map(Into::into))
                    } else {
                        std::env::var_os(name)
                    }
                },
                |(_, value)| value.map(ToOwned::to_owned),
            )
            .filter(|value| !value.is_empty())
    };
    let codex_home = setting("CODEX_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            setting("HOME")
                .or_else(|| setting("USERPROFILE"))
                .map(|home| std::path::PathBuf::from(home).join(".codex"))
        })
        .ok_or("preflight_approval: Codex settings home is unavailable")?;
    if !pg_worker_core::host_readiness::unattended_codex_approval(&codex_home) {
        return Err(
            "preflight_approval: the unattended writer requires approval_policy=never".into(),
        );
    }
    Ok(())
}

/// Use the parent Git process's hook exit to distinguish a local refusal from a lost reply.
pub(super) fn trace_push_failure(trace: &str, failure: String) -> String {
    let events: Vec<Value> = trace
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let Some(session) = events.first().and_then(|event| event["sid"].as_str()) else {
        return failure;
    };
    let events = events.iter().filter(|event| event["sid"] == session);
    let hook = events
        .clone()
        .find(|event| {
            event["event"] == "child_start"
                && event["child_class"] == "hook"
                && event["hook_name"] == "pre-push"
        })
        .and_then(|event| event["child_id"].as_u64());
    if events.clone().any(|event| {
        event["event"] == "exit" && event["code"].as_i64().is_some_and(|code| code != 0)
    }) && hook.is_some_and(|hook| {
        events.clone().any(|event| {
            event["event"] == "child_exit"
                && event["child_id"] == hook
                && event["code"].as_i64().is_some_and(|code| code != 0)
        })
    }) {
        format!("{LOCAL_HOOK_DECLINED}{failure}")
    } else {
        failure
    }
}

/// Probe actual Git and Cargo directories under the same workspace-write policy.
fn probe_writes(
    host: &Host,
    codex: &Path,
    writer: &Command,
    capture: &mut impl FnMut(&mut Command, Duration) -> std::io::Result<std::process::Output>,
) -> Result<(), String> {
    check_approval(writer)?;
    let mut probe = host
        .write_probe_command(codex)
        .map_err(|error| format!("preflight_write: {error}"))?;
    let output = capture(&mut probe, Duration::from_secs(30))
        .map_err(|error| format!("preflight_write: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(stderr
        .lines()
        .find(|line| line.starts_with("preflight_write:"))
        .unwrap_or("preflight_write: Codex sandbox could not complete the write probe")
        .into())
}

/// Check the admitted writable paths. In a lab the Git common root is read-only.
pub(super) fn write_probe_args(
    command: &mut Command,
    git_dirs: &[PathBuf],
    cargo_target: &Path,
    temporary: &Path,
    lab: bool,
) {
    for path in git_dirs.iter().skip(usize::from(lab)) {
        command.arg("git").arg(path);
    }
    command
        .arg("git")
        .arg(git_dirs[0].join("objects"))
        .arg("cargo")
        .arg(cargo_target)
        .arg("temp")
        .arg(temporary);
    if !lab {
        let uv: Vec<_> = command
            .get_envs()
            .filter_map(|(key, value)| match key.to_str() {
                Some("UV_CACHE_DIR" | "UV_PYTHON_INSTALL_DIR") => value.map(ToOwned::to_owned),
                _ => None,
            })
            .collect();
        for path in uv {
            command.arg("uv").arg(path);
        }
    }
}

/// Exercise create/remove in each named directory from inside the Codex sandbox.
pub(crate) fn child_check_writes(args: &[String]) -> Result<(), String> {
    let (pairs, remainder) = args.as_chunks::<2>();
    if pairs.is_empty() || !remainder.is_empty() {
        return Err("preflight_write: invalid probe targets".into());
    }
    let targets = pairs
        .iter()
        .map(|[kind, path]| (kind.as_str(), Path::new(path)));
    for (kind, path) in targets.clone() {
        if !matches!(kind, "git" | "cargo" | "uv" | "temp") || !path.is_absolute() {
            return Err("preflight_write: invalid probe target".into());
        }
    }
    write_probe_targets(targets)
}

#[cfg(all(test, unix))]
#[path = "native_writer_preflight_tests.rs"]
mod preflight_tests;
