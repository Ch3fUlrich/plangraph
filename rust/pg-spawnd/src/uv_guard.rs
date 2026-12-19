//! Protect Windows virtual environments from Linux uv processes in WSL.
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs, io,
    path::{Component, Path, PathBuf},
    process::Command,
};

pub const PROJECT_ENV: &str = "UV_PROJECT_ENVIRONMENT";
const ENV_REFUSAL: &str = "uv_windows_project_environment";
const VENV_REFUSAL: &str = "uv_windows_venv_home";

/// Classify all paths in one uv admission using the same WSL mount snapshot.
fn windows_mount(path: &Path) -> bool {
    static MOUNTS: std::sync::LazyLock<(bool, String)> = std::sync::LazyLock::new(|| {
        if cfg!(all(test, target_os = "linux")) {
            return (true, String::new());
        }
        pg_worker_core::wsl::mount_context()
    });
    pg_worker_core::wsl::windows_mount(path, MOUNTS.0, &MOUNTS.1)
}

/// Resolve existing prefixes before checking where uv will write.
fn resolved(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return None;
    }
    resolve_prefix(path)
}

/// Resolve existing parents without normalizing across an unresolved directory.
fn resolve_prefix(path: &Path) -> Option<PathBuf> {
    let prefix = path.ancestors().find(|p| fs::symlink_metadata(p).is_ok())?;
    let suffix = path.strip_prefix(prefix).ok()?;
    if suffix.components().any(|part| part == Component::ParentDir) {
        return None;
    }
    Some(prefix.canonicalize().ok()?.join(suffix))
}

/// Find the containing checkout for a launch from a subdirectory.
fn checkout(cwd: &Path) -> &Path {
    cwd.ancestors()
        .take_while(|path| windows_mount(path))
        .find(|path| path.join(".git").exists())
        .unwrap_or(cwd)
}

/// Give Windows checkouts an absolute project environment on the Linux side.
pub fn project_environment(cwd: &Path, home: &Path) -> Result<Option<PathBuf>, &'static str> {
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    if !windows_mount(&cwd) {
        return Ok(None);
    }
    let identity = Sha256::digest(checkout(&cwd).as_os_str().as_encoded_bytes());
    let env = home.join(".cache/uv-envs").join(format!("{identity:x}"));
    resolved(&env)
        .filter(|path| !windows_mount(path))
        .ok_or(ENV_REFUSAL)?;
    Ok(Some(env))
}

/// Recognize an absolute Windows drive path or UNC path.
fn windows_home(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.starts_with(b"\\\\") && bytes.len() > 2
        || matches!(bytes, [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic())
}

/// Read pyvenv.cfg before uv can create or replace a Windows environment.
fn check_windows_checkout(root: &Path, env: Option<&Path>) -> Result<(), &'static str> {
    let config = root.join(".venv/pyvenv.cfg");
    match fs::read_to_string(config) {
        Ok(contents)
            if contents.lines().find_map(|line| {
                let (key, value) = line.split_once('=')?;
                (key.trim() == "home").then(|| windows_home(value.trim()))
            }) == Some(true) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(VENV_REFUSAL),
    }

    env.and_then(resolved)
        .filter(|path| !path.starts_with(root) && !windows_mount(path))
        .ok_or(ENV_REFUSAL)
        .map(|_| ())
}

/// Refuse uv only for a protected checkout whose configuration would be unsafe.
pub fn guard(cwd: &Path, env: Option<&Path>) -> Result<(), &'static str> {
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    if !windows_mount(&cwd) {
        return Ok(());
    }
    check_windows_checkout(checkout(&cwd), env)
}

/// Split a uv option from an attached value without losing non-Unicode paths.
fn option(arg: &std::ffi::OsStr) -> (&[u8], Option<&Path>) {
    let bytes = arg.as_encoded_bytes();
    let split = if bytes.starts_with(b"--") {
        bytes
            .iter()
            .position(|&byte| byte == b'=')
            .map(|index| (index, index + 1))
    } else if bytes.len() > 2
        && [b"-C", b"-p", b"-t", b"-i"]
            .iter()
            .any(|prefix| bytes.starts_with(*prefix))
    {
        Some((2, if bytes[2] == b'=' { 3 } else { 2 }))
    } else {
        None
    };
    split.map_or((bytes, None), |(key_end, path_start)| {
        // SAFETY: The suffix starts after an ASCII option or delimiter.
        let path = unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(&bytes[path_start..]) };
        (&bytes[..key_end], Some(Path::new(path)))
    })
}

/// Refuse a direct environment write to a drive mount, including a Linux-side alias.
fn guard_target(directory: &Path, target: &Path) -> Result<(), &'static str> {
    if !cfg!(target_os = "linux") {
        return Ok(());
    }
    let target = directory.join(target);
    let canonical = resolve_prefix(&target);
    if windows_mount(&target)
        || canonical.as_deref().is_some_and(windows_mount)
        || (canonical.is_none() && target.components().any(|part| part == Component::ParentDir))
    {
        return Err(ENV_REFUSAL);
    }
    Ok(())
}

/// A Python interpreter version or name is a selector. Validate explicit paths.
fn interpreter_path(python: &Path) -> bool {
    let bytes = python.as_os_str().as_encoded_bytes();
    python.is_absolute() || bytes.contains(&b'/') || bytes.contains(&b'\\')
}

/// Validate the launch, selected project and explicit environment write targets.
fn guard_args_with_project(
    cwd: &Path,
    env: Option<&Path>,
    args: &[OsString],
    default_directory: Option<&Path>,
    default_project: Option<&Path>,
    env_targets: &[&Path],
) -> Result<(), &'static str> {
    let mut directory = default_directory;
    let mut project = default_project;
    let mut command: Option<&[u8]> = None;
    let mut subcommand: Option<&[u8]> = None;
    let mut venv_paths = Vec::new();
    let mut pip_targets = Vec::new();
    let mut args = args.iter();
    let mut options = true;
    while let Some(arg) = args.next() {
        if options && arg == "--" {
            options = false;
            continue;
        }
        if !options || !arg.as_encoded_bytes().starts_with(b"-") {
            match command {
                None if matches!(arg.as_encoded_bytes(), b"pip" | b"venv") => {
                    command = Some(arg.as_encoded_bytes())
                }
                None if matches!(
                    arg.as_encoded_bytes(),
                    b"run"
                        | b"tool"
                        | b"python"
                        | b"init"
                        | b"lock"
                        | b"sync"
                        | b"add"
                        | b"remove"
                        | b"build"
                        | b"publish"
                        | b"cache"
                        | b"self"
                        | b"export"
                        | b"tree"
                        | b"version"
                        | b"help"
                        | b"auth"
                ) =>
                {
                    command = Some(arg.as_encoded_bytes())
                }
                Some(b"venv") => venv_paths.push(Path::new(arg)),
                Some(b"pip")
                    if subcommand.is_none()
                        && matches!(
                            arg.as_encoded_bytes(),
                            b"install"
                                | b"sync"
                                | b"uninstall"
                                | b"compile"
                                | b"list"
                                | b"show"
                                | b"check"
                                | b"tree"
                                | b"freeze"
                        ) =>
                {
                    subcommand = Some(arg.as_encoded_bytes())
                }
                _ => {}
            }
            continue;
        }
        let (flag, attached) = option(arg);
        let mut value = || attached.or_else(|| args.next().map(Path::new));
        match flag {
            b"--directory" | b"-C" => directory = value(),
            b"--project" => project = value(),
            b"--python" | b"-p" => {
                pip_targets.extend(value().filter(|path| interpreter_path(path)))
            }
            b"--target" | b"-t" | b"--prefix" => pip_targets.extend(value()),
            b"--python-preference"
            | b"--activators"
            | b"--color"
            | b"--allow-insecure-host"
            | b"--cert"
            | b"--config-file"
            | b"--prompt"
            | b"--link-mode"
            | b"--index"
            | b"--default-index"
            | b"--index-url"
            | b"-i"
            | b"--extra-index-url"
            | b"--find-links"
            | b"-f"
            | b"--index-strategy"
            | b"--keyring-provider"
            | b"--exclude-newer"
            | b"--exclude-newer-package"
            | b"--log-level"
            | b"--refresh-package"
            | b"--cache-dir" => {
                value();
            }
            _ => {}
        }
    }
    let directory = directory.map_or_else(|| cwd.to_path_buf(), |dir| cwd.join(dir));
    guard(&directory, env)?;
    if let Some(project) = project {
        guard(&directory.join(project), env)?;
    }
    for path in venv_paths {
        guard_target(&directory, path)?;
    }
    if matches!(subcommand, Some(b"install" | b"sync" | b"uninstall")) {
        for path in pip_targets.into_iter().chain(env_targets.iter().copied()) {
            guard_target(&directory, path)?;
        }
    }
    Ok(())
}

/// Run the uv executable after validating its checkout and environment.
pub fn run(args: Vec<OsString>) -> i32 {
    let result = (|| -> io::Result<_> {
        let cwd = std::env::current_dir()?;
        let target = std::env::var_os(PROJECT_ENV).map(PathBuf::from);
        let directory = std::env::var_os("UV_WORKING_DIRECTORY")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from);
        let project = std::env::var_os("UV_PROJECT")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from);
        let venv = std::env::var_os("VIRTUAL_ENV").filter(|path| !path.is_empty());
        let python = std::env::var_os("UV_PYTHON").filter(|path| interpreter_path(Path::new(path)));
        let env_targets: Vec<_> = [venv.as_deref(), python.as_deref()]
            .into_iter()
            .flatten()
            .map(Path::new)
            .collect();
        guard_args_with_project(
            &cwd,
            target.as_deref(),
            &args,
            directory.as_deref(),
            project.as_deref(),
            &env_targets,
        )
        .map_err(io::Error::other)?;
        Command::new("uv").args(args).status()
    })();
    match result {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            eprintln!("uv-guard: {error}");
            2
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "uv_guard_tests.rs"]
mod tests;
