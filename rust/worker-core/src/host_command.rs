//! Bounded host commands with isolated Git environment and file-backed output.
use std::{
    fs::File,
    io::{self, Read, Seek},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

/// Build a bounded SSH route from an ASCII host/alias or IP, optionally prefixed by a user.
pub fn ssh(destination: &str) -> io::Result<Command> {
    fn name(value: &str) -> bool {
        !value.is_empty()
            && value.len() <= 255
            && value.as_bytes()[0].is_ascii_alphanumeric()
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    }
    let hostname = match destination.split_once('@') {
        Some((user, host)) if name(user) => host,
        Some(_) => return Err(io::Error::other("invalid SSH route")),
        None => destination,
    };
    let ip = hostname
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(hostname);
    if !name(hostname) && ip.parse::<std::net::Ipv6Addr>().is_err() {
        return Err(io::Error::other("invalid SSH route"));
    }
    let mut command = Command::new("ssh");
    command.args([
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=5",
        "--",
        destination,
    ]);
    Ok(command)
}

/// A distribution name is passed through the Windows SSH default shell.
pub fn valid_wsl_distro(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || b"._".contains(byte))
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

/// Build WSL guest argv up to the program, with PATH set before the guest looks up the tool.
pub fn wsl_exec(distro: &str, path: Option<&str>) -> io::Result<Vec<String>> {
    if !valid_wsl_distro(distro) {
        return Err(io::Error::other("invalid WSL distribution"));
    }
    let mut args = Vec::from(["wsl.exe", "--distribution", distro, "--exec"].map(str::to_owned));
    if let Some(path) = path {
        // SSH joins the arguments for the Windows shell. Accept only plain absolute guest paths.
        if !path.split(':').all(|dir| {
            dir.starts_with('/')
                && dir
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_./+-".contains(&byte))
        }) {
            return Err(io::Error::other("invalid WSL PATH"));
        }
        args.extend(["/usr/bin/env".into(), format!("PATH={path}")]);
    }
    Ok(args)
}

pub fn isolate_git(command: &mut Command) {
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command.env("GIT_TERMINAL_PROMPT", "0").stdin(Stdio::null());
}
pub fn output(command: &mut Command, timeout: Duration) -> io::Result<Vec<u8>> {
    output_before(command, timeout, None)
}

/// A host probe with its usual operation cap and an optional absolute work cutoff.
pub fn output_before(
    command: &mut Command,
    timeout: Duration,
    work: Option<Instant>,
) -> io::Result<Vec<u8>> {
    let stdout = tempfile::tempfile()?;
    isolate_git(command);
    command.stdout(stdout.try_clone()?).stderr(Stdio::null());
    let window = work.map(|end| {
        let end = end.min(Instant::now() + timeout);
        (end, end)
    });
    run_bounded(
        command,
        Some(timeout),
        window,
        &mut false,
        false,
        |status| {
            if status.success() {
                read_bounded(stdout)
            } else {
                Err(io::Error::other("command failed"))
            }
        },
    )
}

/// Run one command within the supplied deadline and preserve its exit status.
pub fn capture(command: &mut Command, timeout: Duration) -> io::Result<Output> {
    let stdout = tempfile::tempfile()?;
    let stderr = tempfile::tempfile()?;
    isolate_git(command);
    command
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?);
    run_bounded(command, Some(timeout), None, &mut false, false, |status| {
        Ok(Output {
            status,
            stdout: read_bounded(stdout)?,
            stderr: read_bounded(stderr)?,
        })
    })
}

/// Keep caller stdin. The window gives the latest spawn and completion instants.
pub fn capture_until<T>(
    command: &mut Command,
    window: Option<(Instant, Instant)>,
    started: &mut bool,
    preserve_group: bool,
    decode: impl FnOnce(Output) -> io::Result<T>,
) -> io::Result<T> {
    let mut stdout = tempfile::tempfile()?;
    command.stdout(stdout.try_clone()?).stderr(Stdio::null());
    run_bounded(command, None, window, started, preserve_group, |status| {
        let bytes = if preserve_group {
            read_bounded(stdout)?
        } else {
            // Ready/snapshot have no fixed payload contract. Read only the completed file extent.
            stdout.rewind()?;
            let extent = stdout.metadata()?.len();
            let mut bytes = Vec::new();
            stdout.take(extent).read_to_end(&mut bytes)?;
            bytes
        };
        decode(Output {
            status,
            stdout: bytes,
            stderr: Vec::new(),
        })
    })
}

fn run_bounded<T>(
    command: &mut Command,
    timeout: Option<Duration>,
    window: Option<(Instant, Instant)>,
    started: &mut bool,
    preserve_group: bool,
    finish: impl FnOnce(std::process::ExitStatus) -> io::Result<T>,
) -> io::Result<T> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let expired = || io::Error::new(io::ErrorKind::TimedOut, "command timed out");
    let mut child = crate::stall::spawn_retrying_with(
        || {
            if window.is_some_and(|(spawn, _)| Instant::now() >= spawn) {
                return Err(expired());
            }
            command.spawn()
        },
        |pause| {
            std::thread::sleep(window.map_or(pause, |(spawn, _)| {
                pause.min(spawn.saturating_duration_since(Instant::now()))
            }))
        },
    )?;
    *started = true;
    let end = window
        .map(|(_, end)| end)
        .or_else(|| timeout.map(|cap| Instant::now() + cap));
    let status = if let Some(end) = end {
        loop {
            if window.is_some() && Instant::now() >= end {
                break Err(expired());
            }
            match child.try_wait() {
                Ok(None) if Instant::now() < end => std::thread::sleep(
                    Duration::from_millis(25).min(end.saturating_duration_since(Instant::now())),
                ),
                Ok(None) => break Err(expired()),
                Ok(Some(status)) => break Ok(status),
                Err(error) => break Err(error),
            }
        }
    } else {
        child.wait()
    };
    let kill_group = |child: &mut std::process::Child| {
        #[cfg(unix)]
        // SAFETY: this process placed its child in an isolated process group.
        unsafe {
            libc::killpg(child.id() as i32, libc::SIGKILL);
        }
        let _ = child.kill();
        let _ = child.wait();
    };
    if !preserve_group || status.is_err() {
        kill_group(&mut child);
    }
    let result = finish(status?);
    if preserve_group && result.is_err() {
        kill_group(&mut child);
    }
    result
}

fn read_bounded(mut file: File) -> io::Result<Vec<u8>> {
    file.rewind()?;
    let mut bytes = Vec::new();
    file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 1024 * 1024 {
        return Err(io::Error::other("command output too large"));
    }
    Ok(bytes)
}

#[cfg(test)]
#[path = "host_command_tests.rs"]
mod tests;
