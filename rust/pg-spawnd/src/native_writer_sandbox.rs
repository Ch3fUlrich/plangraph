//! Sandbox and environment of the native Codex writer child (AGENT-JAIL step 1).
//!
//! The writer runs `sandbox_mode = "workspace-write"` with network access on (it fetches, builds
//! and starts its own reviewers) and a named list of extra writable roots; its environment is an
//! allowlist, so a host secret that is not named here never reaches Codex or its tools.
pub(crate) use pg_worker_core::host_readiness::{
    writer_git_dirs as git_dirs, writer_sandbox_args as sandbox_args,
};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::{Component, Path, PathBuf},
    process::Command,
};

/// Carry the turn's sandbox settings into its no-model probes.
pub(super) fn sandbox_options(writer: &Command) -> impl Iterator<Item = &OsStr> {
    writer
        .get_args()
        .filter(|arg| arg.to_string_lossy().starts_with("sandbox_"))
}

/// Exercise the mounted directories without taking any Git or Cargo lock.
pub(crate) fn probe_write_paths(args: &[String]) -> Result<(), String> {
    let [common, worktree, target] = args else {
        return Err("preflight_write: expected Git directories and Cargo target".into());
    };
    write_probe_targets([
        ("Git common directory", Path::new(common)),
        ("Git worktree directory", Path::new(worktree)),
        ("Cargo target", Path::new(target)),
        ("temporary directory", &std::env::temp_dir()),
    ])
}

/// Exercise a create and removal under the current sandbox for each directory.
pub(super) fn write_probe_targets<'a>(
    targets: impl IntoIterator<Item = (&'a str, &'a Path)>,
) -> Result<(), String> {
    for (label, path) in targets {
        tempfile::Builder::new()
            .prefix(".pg-write-probe-")
            .tempfile_in(path)
            .and_then(tempfile::NamedTempFile::close)
            .map_err(|error| format!("preflight_write: {label}: {error}"))?;
    }
    Ok(())
}

/// Exact variable names the writer child receives (no prefix match). `PATH` is set separately from the admitted tool path.
/// Harness auth stays (`CODEX_HOME`, `OPENAI_*`); git, ssh, proxy and TLS settings stay because the
/// writer fetches; build variables stay because it builds.
pub(crate) const ENV_ALLOW: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_COLLATE",
    "LC_CTYPE",
    "LC_MESSAGES",
    "LC_MONETARY",
    "LC_NUMERIC",
    "LC_TIME",
    "LC_ADDRESS",
    "LC_IDENTIFICATION",
    "LC_MEASUREMENT",
    "LC_NAME",
    "LC_PAPER",
    "LC_TELEPHONE",
    "TZ",
    "TMPDIR",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "CODEX_HOME",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "SSH_AUTH_SOCK",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_NOSYSTEM",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "all_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "PLANGRAPH_CARGO_TARGET_DIR",
];

fn allowed(name: &OsStr) -> bool {
    name.to_str().is_some_and(|n| {
        ENV_ALLOW.contains(&n)
            || (cfg!(windows)
                && ["SystemRoot", "COMSPEC", "PATHEXT", "USERPROFILE"]
                    .iter()
                    .any(|key| key.eq_ignore_ascii_case(n)))
    })
}

/// Create a directory beneath an admitted root, opening each component without following links.
pub(super) fn create_directory(root: &Path, path: &Path) -> io::Result<()> {
    let relative = path.strip_prefix(root).map_err(io::Error::other)?;
    let parts = relative.components();
    if !parts
        .clone()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(io::Error::other(
            "expected a path beneath the writer directory",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut parent = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(root)?;
        for part in parts {
            parent = pg_worker_core::disk_runtime::create_dir_at(&parent, part.as_os_str())?;
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_SHARE_READ, FILE_SHARE_WRITE,
        };

        // Hold the traversed directories without delete sharing until the leaf is open.
        let open = |directory: &Path| {
            let file = fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(directory)?;
            let meta = file.metadata()?;
            if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(io::Error::other("expected a real writer directory"));
            }
            Ok::<_, io::Error>(file)
        };
        let mut current = root.to_owned();
        let mut handles = vec![open(&current)?];
        for part in parts {
            current.push(part);
            match fs::create_dir(&current) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            handles.push(open(&current)?);
        }
    }
    #[cfg(not(any(unix, windows)))]
    return Err(io::Error::other(
        "writer directory admission requires Unix or Windows",
    ));
    #[cfg(any(unix, windows))]
    Ok(())
}

/// Keep Windows uv cache and managed interpreter writes under the admitted run directory.
pub(super) fn windows_uv(command: &mut Command, run: &Path, tmp: &Path) -> Result<(), String> {
    for (variables, directory) in [
        (&["UV_CACHE_DIR"][..], run.join("uv-cache")),
        (&["UV_PYTHON_INSTALL_DIR"][..], run.join("uv-python")),
        (&["TEMP", "TMP"][..], tmp.to_owned()),
    ] {
        let prepare = || -> std::io::Result<()> {
            create_directory(run, &directory)?;
            tempfile::NamedTempFile::new_in(&directory)?.close()
        };
        prepare().map_err(|error| format!("preflight_uv: {}: {error}", variables[0]))?;
        for variable in variables {
            command.env(variable, &directory);
        }
    }
    Ok(())
}

/// The inherited variables the writer child may keep.
pub(crate) fn allowed_env(
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    inherited
        .into_iter()
        .filter(|(name, _)| allowed(name))
        .collect()
}

/// Replace the command's environment with the allowlisted `inherited` variables and `path`.
pub(crate) fn apply_env(
    command: &mut Command,
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
    path: &str,
) {
    command
        .env_clear()
        .envs(allowed_env(inherited))
        .env("PATH", path);
}

/// Extra writable roots: the shared cargo target, the review directory, the run directory and the
/// git directories (the worktree's commits land there). The worktree itself is the workspace root
/// and is writable by the mode.
pub(crate) fn writable_roots(
    cargo_target: &Path,
    reviews: &Path,
    run_dir: &Path,
    git_dirs: &[PathBuf],
) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for root in [cargo_target, reviews, run_dir]
        .into_iter()
        .chain(git_dirs.iter().map(PathBuf::as_path))
    {
        if !roots.iter().any(|known| known == root) {
            roots.push(root.to_path_buf());
        }
    }
    roots
}

#[cfg(test)]
#[path = "native_writer_sandbox_tests.rs"]
mod tests;
