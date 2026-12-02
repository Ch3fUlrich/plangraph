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
mod tests {
    use super::*;

    #[test]
    fn wsl_hop_sets_path() {
        let base = ["wsl.exe", "--distribution", "Ubuntu-24.04", "--exec"];
        assert_eq!(wsl_exec("Ubuntu-24.04", None).unwrap(), base);
        let path = "/srv/worker/.local/bin:/usr/bin:/bin";
        let args = wsl_exec("Ubuntu-24.04", Some(path)).unwrap();
        assert_eq!(args[..4], base);
        assert_eq!(
            args[4..],
            ["/usr/bin/env", "PATH=/srv/worker/.local/bin:/usr/bin:/bin"]
        );
    }

    #[test]
    fn wsl_hop_refuses_invalid_paths() {
        for path in [
            "/bin;&echo",
            "/bin:%TEMP%",
            "/bin:$HOME/bin",
            "/bin\n/bin",
            "/bin::/usr/bin",
            "bin:/usr/bin",
            "",
        ] {
            assert_eq!(
                wsl_exec("Ubuntu", Some(path)).unwrap_err().to_string(),
                "invalid WSL PATH"
            );
        }
        assert!(wsl_exec("Ubuntu & invalid", None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn capture_preserves_the_exit_and_stderr_after_an_executable_stops_being_busy() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fixture");
        crate::executable_test_support::write_private_executable(
            &script,
            "#!/bin/sh\nprintf '%s\\n' 'sandbox diagnostic' >&2\nexit 1\n",
        );
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&script)
            .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            drop(writer);
        });

        let result = capture(&mut Command::new(&script), Duration::from_secs(2));
        release.join().unwrap();
        let output = result.expect("retry a temporarily busy executable");
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stderr, b"sandbox diagnostic\n");
    }

    #[cfg(unix)]
    #[test]
    fn output_until_kills_a_child_at_its_deadline() {
        let fixture = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let mut cmd = Command::new("sh");
        cmd.current_dir(fixture.path())
            .args(["-c", "(sleep 1; touch leaked) & wait"]);
        let end = now + Duration::from_millis(200);
        let mut started = false;
        let error = capture_until(&mut cmd, Some((end, end)), &mut started, false, Ok).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started);
        assert!(now.elapsed() < Duration::from_secs(2));
        let mut large = Command::new("sh");
        large.args(["-c", "head -c 262144 /dev/zero"]);
        let end = Instant::now() + Duration::from_secs(2);
        let output = capture_until(&mut large, Some((end, end)), &mut false, false, Ok).unwrap();
        assert_eq!(output.stdout.len(), 262144);
        std::thread::sleep(Duration::from_secs(1));
        assert!(!fixture.path().join("leaked").exists());
    }
    #[cfg(unix)]
    #[test]
    fn absolute_capture_preserves_input_and_reports_whether_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("input");
        std::fs::write(&path, vec![b'x'; 262_144]).unwrap();
        let mut command = Command::new("sh");
        command
            .args(["-c", "cat; exit 5"])
            .stdin(File::open(path).unwrap());
        let now = Instant::now();
        let mut started = false;
        let out = capture_until(
            &mut command,
            Some((now + Duration::from_secs(1), now + Duration::from_secs(2))),
            &mut started,
            false,
            Ok,
        )
        .unwrap();
        assert!(started);
        assert_eq!(out.status.code(), Some(5));
        assert_eq!(out.stdout, vec![b'x'; 262_144]);

        let mut started = false;
        let mut missing = Command::new(dir.path().join("absent"));
        assert!(capture_until(&mut missing, None, &mut started, false, Ok).is_err());
        assert!(!started);
    }

    #[cfg(unix)]
    #[test]
    fn oversized_spawner_output_keeps_start_attribution() {
        let mut command = Command::new("sh");
        command.args(["-c", "head -c 1048577 /dev/zero"]);
        let end = Instant::now() + Duration::from_secs(2);
        let mut started = false;
        let error =
            capture_until(&mut command, Some((end, end)), &mut started, true, Ok).unwrap_err();
        assert_eq!(error.to_string(), "command output too large");
        assert!(started);
    }

    #[test]
    fn ssh_routes_preserve_destination_after_option_terminator() {
        // IPv6 destinations are assembled so no address literal sits in the source.
        let gap = ":".repeat(2);
        for destination in [
            "worker-1".to_owned(),
            "worker.example.invalid".to_owned(),
            "worker_alias".to_owned(),
            "build.user@192.0.2.1".to_owned(),
            format!("user@{gap}1"),
            format!("user@[2001:db8{gap}1]"),
        ] {
            let command = ssh(&destination).unwrap();
            let args: Vec<_> = command.get_args().map(|s| s.to_str().unwrap()).collect();
            assert_eq!(
                args,
                [
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ConnectTimeout=5",
                    "--",
                    destination.as_str()
                ]
            );
        }
    }

    #[test]
    fn ssh_routes_reject_options_shell_characters_and_malformed_names() {
        for destination in [
            "",
            "-oProxyCommand=evil",
            "user@-worker",
            "@worker",
            "user@",
            "a@b@c",
            "worker other",
            "worker\nother",
            "worker\0other",
            "worker;evil",
            "$(evil)",
            "`evil`",
            "worker'",
            "worker\"",
            "worker\\evil",
            "worker/evil",
            "wörker",
            "[worker]",
            "worker:22",
            "user;evil@worker",
        ] {
            assert!(ssh(destination).is_err(), "accepted {destination:?}");
        }
    }
}
