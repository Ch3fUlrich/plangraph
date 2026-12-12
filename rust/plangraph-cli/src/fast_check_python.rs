//! Resolve pytest independently of the shell that started the worker.

use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

/// Keep the interpreter symlink intact because Python discovers its virtualenv through argv[0].
fn virtualenv(root: &Path) -> PathBuf {
    root.join(if cfg!(windows) {
        ".venv/Scripts/python.exe"
    } else {
        ".venv/bin/python"
    })
}

/// The first registered worktree is the primary checkout, including for detached check children.
fn main_worktree(root: &Path) -> Option<PathBuf> {
    let listed =
        pg_worker_core::git::git_bytes(root, &["worktree", "list", "--porcelain", "-z"]).ok()?;
    let row = listed
        .split(|byte| *byte == 0)
        .next()?
        .strip_prefix(b"worktree ")?;
    Some(PathBuf::from(std::str::from_utf8(row).ok()?))
}

/// Choose an interpreter that imports pytest in isolation, and identify attempted locations on failure.
pub(super) fn resolve(root: &Path) -> super::Result<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_default();
    let name = if cfg!(windows) {
        "python3.exe"
    } else {
        "python3"
    };
    let first_on_path = env::split_paths(&path)
        .map(|dir| root.join(dir).join(name))
        .find(|path| path.is_file());
    let mut paths = vec![virtualenv(root)];
    if let Some(main) = main_worktree(root) {
        paths.push(virtualenv(&main));
    }
    paths.extend(
        env::var_os("PLANGRAPH_PYTHON")
            .filter(|value| !value.is_empty())
            .map(|value| {
                let specified = PathBuf::from(&value);
                if specified.components().count() > 1 || specified.is_absolute() {
                    root.join(specified)
                } else {
                    explicit_program(&path, value).unwrap_or(specified)
                }
            }),
    );
    paths.extend(first_on_path);
    paths.dedup();
    for python in &paths {
        if !python.is_file() {
            continue;
        }
        let mut command = Command::new(python);
        command
            .current_dir(root)
            .args(["-I", "-c", "import pytest"]);
        if pg_worker_core::host_command::capture(&mut command, Duration::from_secs(10))
            .is_ok_and(|output| output.status.success())
        {
            return Ok(python.clone());
        }
    }
    let tried = paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!("pytest is unavailable in {tried}. Install pytest in the checkout virtualenv or set PLANGRAPH_PYTHON to an interpreter with pytest."))
}

/// Look up a bare explicit program in the existing PATH without reordering its entries.
fn explicit_program(path: &std::ffi::OsStr, name: OsString) -> Option<PathBuf> {
    env::split_paths(path)
        .map(|dir| dir.join(&name))
        .find(|path| path.is_file())
}
