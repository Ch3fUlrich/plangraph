//! Host preflight of a check run: toolchain pin, interpreter and required CLIs.
//!
//! A check role runs tests, so it must prove the installation it is about to use
//! before the first command runs. Every failure is a named check; the caller
//! refuses with that name (the check role exits [`PREFLIGHT_EXIT`]).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The exit code both `plangraph env check` and the check role use for a failed preflight.
pub const PREFLIGHT_EXIT: i32 = 20;

/// A failing named check, e.g. `toolchain: rustc 1.2.3 is not pinned 1.9.0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure(pub String);

impl Failure {
    /// The check's name (`toolchain`, `venv`, `cli`), which the caller reports.
    pub fn name(&self) -> &str {
        self.0.split(':').next().unwrap_or(&self.0).trim()
    }
}

/// The toolchain channel a `rust-toolchain.toml` pins, if the file exists.
fn pinned_channel(root: &Path) -> Result<Option<String>, String> {
    let path = root.join("rust-toolchain.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("rust-toolchain.toml is unreadable".into()),
    };
    let channel = text.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "channel").then(|| value.trim().trim_matches('"').to_owned())
    });
    channel
        .map(Some)
        .ok_or_else(|| "rust-toolchain.toml has no channel".into())
}

/// `rustc` reports the pinned channel when run from the pinned checkout.
fn toolchain(root: &Path) -> Result<(), String> {
    let Some(channel) = pinned_channel(root)? else {
        return Ok(()); // No pin in this checkout: nothing to compare against.
    };
    let output = Command::new("rustc")
        .arg("--version")
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| "rustc is missing".to_owned())?;
    if !output.status.success() {
        return Err("rustc --version failed".into());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let found = text.split_whitespace().nth(1).unwrap_or("");
    if found != channel {
        return Err(format!("rustc {found} is not pinned {channel}"));
    }
    Ok(())
}

/// A registry interpreter must exist, be executable and run.
fn venv(python: &Path) -> Result<(), String> {
    let path = python.display();
    let metadata =
        std::fs::metadata(python).map_err(|_| format!("interpreter {path} is missing"))?;
    if !metadata.is_file() {
        return Err(format!("interpreter {path} is not a file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(format!("interpreter {path} is not executable"));
        }
    }
    let output = Command::new(python)
        .args(["-c", "import sys"])
        .current_dir("/")
        .stdin(Stdio::null())
        .output()
        .map_err(|_| format!("interpreter {path} cannot run"))?;
    if !output.status.success() {
        return Err(format!("interpreter {path} cannot run"));
    }
    Ok(())
}

/// True when `name` is an executable file on `PATH` (on Windows also `name` plus a
/// `PATHEXT` suffix, so `git` finds `git.exe`).
pub fn has_cli(name: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    let pathext = std::env::var("PATHEXT").ok();
    on_path(&path, &cli_names(name, cfg!(windows), pathext.as_deref()))
}

/// The file names that satisfy `name`: the bare name, and on Windows, for a name
/// without an extension, the name with each `PATHEXT` suffix (Windows' default list
/// when the variable is unset or empty).
fn cli_names(name: &str, windows: bool, pathext: Option<&str>) -> Vec<String> {
    let mut names = vec![name.to_owned()];
    if windows && Path::new(name).extension().is_none() {
        let suffixes = pathext
            .filter(|value| !value.is_empty())
            .unwrap_or(".COM;.EXE;.BAT;.CMD");
        names.extend(
            suffixes
                .split(';')
                .filter(|suffix| !suffix.is_empty())
                .map(|suffix| format!("{name}{}", suffix.to_ascii_lowercase())),
        );
    }
    names
}

/// True when a directory of `path` holds an executable file with one of `names`.
fn on_path(path: &OsStr, names: &[String]) -> bool {
    std::env::split_paths(path).any(|directory| {
        names.iter().any(|name| {
            let candidate: PathBuf = directory.join(name);
            candidate.is_file() && is_executable(&candidate)
        })
    })
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(_: &Path) -> bool {
    true
}

/// Run every preflight check over `root`; the caller refuses when the list is nonempty.
///
/// `python` is the interpreter the host registry records for this repository; when
/// it is `None` the venv check is skipped (the plain `env check` form keeps its old
/// behaviour). `required` names the CLIs the check commands need.
pub fn run(root: &Path, python: Option<&Path>, required: &[String]) -> Vec<Failure> {
    let mut failures = Vec::new();
    if let Err(detail) = toolchain(root) {
        failures.push(Failure(format!("toolchain: {detail}")));
    }
    if let Some(python) = python {
        if let Err(detail) = venv(python) {
            failures.push(Failure(format!("venv: {detail}")));
        }
    }
    for name in required {
        if !has_cli(name) {
            failures.push(Failure(format!("cli: {name} is missing from PATH")));
        }
    }
    failures
}

/// Parse a comma-or-repeat separated `--require` list, keeping order and dropping blanks.
pub fn parse_required<'a>(values: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    values
        .into_iter()
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|name| !name.is_empty() && OsStr::new(name).to_str().is_some())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pinned_checkout_names_its_channel_and_an_absent_pin_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(pinned_channel(dir.path()), Ok::<_, String>(None));
        std::fs::write(
            dir.path().join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"1.2.3\"\n",
        )
        .unwrap();
        assert_eq!(pinned_channel(dir.path()), Ok(Some("1.2.3".to_string())));
        std::fs::write(
            dir.path().join("rust-toolchain.toml"),
            "profile = \"minimal\"\n",
        )
        .unwrap();
        assert!(pinned_channel(dir.path())
            .unwrap_err()
            .contains("no channel"));
    }

    #[cfg(unix)]
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        crate::executable_test_support::write_ready_script(
            dir,
            name,
            &format!("#!/bin/sh\n{body}\n"),
        )
    }

    #[cfg(unix)]
    #[test]
    fn an_interpreter_must_exist_be_executable_and_run() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent");
        assert!(venv(&missing).unwrap_err().contains("missing"));

        let quiet = script(dir.path(), "quiet", "exit 0");
        assert_eq!(venv(&quiet), Ok::<(), String>(()));

        let broken = script(dir.path(), "broken", "exit 3");
        assert!(venv(&broken).unwrap_err().contains("cannot run"));

        let plain = dir.path().join("plain");
        std::fs::write(&plain, "").unwrap();
        assert!(venv(&plain).unwrap_err().contains("not executable"));
    }

    #[test]
    fn a_missing_required_cli_is_a_named_check_and_path_lookup_finds_sh() {
        let missing = "plangraph-definitely-missing-cli".to_owned();
        assert!(!has_cli(&missing));
        assert!(has_cli("sh") || cfg!(windows));
        let dir = tempfile::tempdir().unwrap();
        let failures = run(dir.path(), None, std::slice::from_ref(&missing));
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].name(), "cli");
        assert!(failures[0].0.contains(&missing));
    }

    #[cfg(unix)]
    #[test]
    fn a_windows_lookup_finds_the_cli_by_its_pathext_suffix() {
        let dir = tempfile::tempdir().unwrap();
        crate::executable_test_support::write_executable(dir.path().join("git.exe"), "");
        let path = dir.path().as_os_str();
        assert_eq!(
            cli_names("git", true, None),
            ["git", "git.com", "git.exe", "git.bat", "git.cmd"].map(String::from)
        );
        assert!(on_path(path, &cli_names("git", true, Some(".EXE;.CMD"))));
        assert!(on_path(path, &cli_names("git", true, Some(""))));
        assert!(!on_path(path, &cli_names("git", false, None)));
        assert_eq!(cli_names("git.exe", true, None), ["git.exe".to_owned()]);
        assert_eq!(
            cli_names("cargo", false, Some(".EXE")),
            ["cargo".to_owned()]
        );
    }

    #[test]
    fn the_required_list_accepts_repeats_and_commas() {
        assert_eq!(
            parse_required(["git,cargo", " python3 ", ""]),
            ["git".to_owned(), "cargo".to_owned(), "python3".to_owned()]
        );
    }
}
