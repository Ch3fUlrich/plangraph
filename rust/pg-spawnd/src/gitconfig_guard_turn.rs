//! Compare the native writer's Git configuration around each actual turn.
use pg_worker_core::{redact::redact, workspace_resolver::git_command};
use std::{io, path::Path};

pub(crate) const FAILURE: &str = "GATEFAIL git config";

/// Updating a repository's included fixture changes the effective setting alone.
#[test]
fn alpha_regression_turn_detects_an_effective_hooks_path_change() {
    let repo = tempfile::tempdir().unwrap();
    let cwd = repo.path();
    assert!(git_command(cwd)
        .args(["init", "-q", "--template="])
        .status()
        .unwrap()
        .success());
    let config = cwd.join(".git/config");
    let base = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        &config,
        format!("{base}\n[include]\npath = hooks-fixture\n"),
    )
    .unwrap();
    let included = cwd.join(".git/hooks-fixture");
    std::fs::write(&included, "[core]\nhooksPath = before-fixture\n").unwrap();
    let result = guard(cwd, || {
        std::fs::write(&included, "[core]\nhooksPath = after-fixture\n").unwrap();
        Ok(())
    });
    assert!(result.unwrap_err().starts_with(FAILURE));
    assert!(std::fs::read_to_string(included)
        .unwrap()
        .contains("before-fixture"));
}

/// Empty or missing checkout-owned includes are restored by the turn guard.
#[test]
fn turn_restores_empty_and_missing_includes() {
    for initial in [None, Some("")] {
        let repo = tempfile::tempdir().unwrap();
        let cwd = repo.path();
        assert!(git_command(cwd)
            .args(["init", "-q", "--template="])
            .status()
            .unwrap()
            .success());
        let config = cwd.join(".git/config");
        let base = std::fs::read_to_string(&config).unwrap();
        std::fs::write(&config, format!("{base}\n[include]\npath = fixture\n")).unwrap();
        let include = cwd.join(".git/fixture");
        if let Some(text) = initial {
            std::fs::write(&include, text).unwrap();
        }
        let result = guard(cwd, || {
            std::fs::write(&include, "[core]\nquotePath = false\n").unwrap();
            Ok(())
        });
        assert!(!result.unwrap_err().contains("restoration incomplete"));
        assert_eq!(std::fs::read_to_string(include).ok().as_deref(), initial);
    }
}

/// Read the effective hooks path without altering the bytes used for comparison.
fn hooks_path(cwd: &Path) -> Result<Option<Vec<u8>>, &'static str> {
    let result = git_command(cwd)
        .args(["config", "--get", "core.hooksPath"])
        .output()
        .map_err(|_| "unreadable")?;
    if result.status.success() {
        return Ok(Some(result.stdout));
    }
    if result.status.code() == Some(1) && result.stderr.is_empty() {
        return Ok(None);
    }
    Err("unreadable")
}

/// Keep the hooks path in a diagnostic bounded and scrubbed.
fn display(value: Option<&[u8]>) -> String {
    value.map_or_else(
        || "unset".into(),
        |bytes| {
            let value = redact(String::from_utf8_lossy(bytes).trim_end_matches('\n'));
            format!("{:?}", value.chars().take(256).collect::<String>())
        },
    )
}

/// Compare all effective settings, including config files expanded by Git.
fn effective_config(cwd: &Path) -> Result<Vec<u8>, String> {
    let result = git_command(cwd)
        .args(["config", "--null", "--show-origin", "--includes", "--list"])
        .output()
        .map_err(|error| format!("{FAILURE}: cannot read effective configuration: {error}"))?;
    if !result.status.success() {
        return Err(format!("{FAILURE}: cannot read effective configuration"));
    }
    Ok(result.stdout)
}

/// Snapshot included files owned by this checkout before giving control to the writer.
fn included_snapshots(
    cwd: &Path,
    effective: &[u8],
    snapshots: &mut Vec<super::Snapshot>,
) -> io::Result<()> {
    let cwd = cwd.canonicalize()?;
    let roots: Vec<_> = snapshots
        .iter()
        .filter_map(|snapshot| snapshot.path.parent().map(Path::to_path_buf))
        .collect();
    let mut take_snapshot = |path: &Path| -> io::Result<()> {
        let candidate = crate::launch_admission::directory_identity(path);
        if (candidate.starts_with(&cwd) || roots.iter().any(|root| candidate.starts_with(root)))
            && !snapshots.iter().any(|snapshot| snapshot.path == candidate)
        {
            super::safe(path)?;
            snapshots.push(super::Snapshot {
                bytes: super::optional(&candidate)?,
                path: candidate,
            });
        }
        Ok(())
    };
    let fields: Vec<_> = effective.split(|byte| *byte == 0).collect();
    for [origin, setting] in fields.as_chunks::<2>().0 {
        let Some(origin) = origin.strip_prefix(b"file:") else {
            continue;
        };
        let origin = cwd.join(config_path(origin)?);
        take_snapshot(&origin)?;
        let Some(split) = setting.iter().position(|byte| *byte == b'\n') else {
            continue;
        };
        let (key, value) = setting.split_at(split);
        if key == b"include.path" || (key.starts_with(b"includeif.") && key.ends_with(b".path")) {
            let value = &value[1..];
            let target = if let Some(relative) = value.strip_prefix(b"~/") {
                let Some(home) = std::env::var_os("HOME") else {
                    continue;
                };
                Path::new(&home).join(config_path(relative)?)
            } else {
                origin.parent().unwrap_or(&cwd).join(config_path(value)?)
            };
            take_snapshot(&target)?;
        }
    }
    Ok(())
}

/// Decode file names from Git's NUL-separated config output.
fn config_path(bytes: &[u8]) -> io::Result<&Path> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(Path::new(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(bytes)
            .map(Path::new)
            .map_err(io::Error::other)
    }
}

/// Turn a config change into a gate failure before the supervisor can admit the head.
pub(crate) fn guard<T>(
    cwd: &Path,
    execute: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let mut snapshot = super::snapshots(cwd).map_err(|error| format!("{FAILURE}: {error}"))?;
    let before = hooks_path(cwd).map_err(|error| format!("{FAILURE}: core.hooksPath {error}"))?;
    let effective_before = effective_config(cwd)?;
    included_snapshots(cwd, &effective_before, &mut snapshot)
        .map_err(|error| format!("{FAILURE}: {error}"))?;
    let result = execute();
    let effective_after = effective_config(cwd);
    let after = hooks_path(cwd);
    if snapshot.iter().any(super::Snapshot::changed)
        || after.as_ref() != Ok(&before)
        || effective_after.as_ref() != Ok(&effective_before)
    {
        let before = display(before.as_deref());
        let after = after
            .map(|path| display(path.as_deref()))
            .unwrap_or_else(str::to_owned);
        let restore_error =
            super::restore(&snapshot) || effective_config(cwd).as_ref() != Ok(&effective_before);
        let restoration = if restore_error {
            "; configuration restoration incomplete"
        } else {
            ""
        };
        return Err(format!(
            "{FAILURE}: repository configuration changed during writer turn (core.hooksPath {before} -> {after}){restoration}"
        ));
    }
    result
}

/// Effective settings in included files are part of the turn gate.
#[test]
fn alpha_regression_turn_detects_other_included_config_changes() {
    let repo = tempfile::tempdir().unwrap();
    let cwd = repo.path();
    assert!(git_command(cwd)
        .args(["init", "-q", "--template="])
        .status()
        .unwrap()
        .success());
    assert!(git_command(cwd)
        .args(["config", "--local", "include.path", "fixture"])
        .status()
        .unwrap()
        .success());
    let included = cwd.join(".git/fixture");
    std::fs::write(&included, "[core]\nquotePath = true\n").unwrap();
    let result = guard(cwd, || {
        std::fs::write(&included, "[core]\nquotePath = false\n").unwrap();
        Ok(())
    });
    assert!(result.unwrap_err().starts_with(FAILURE));
    assert!(std::fs::read_to_string(included)
        .unwrap()
        .contains("quotePath = true"));
}
