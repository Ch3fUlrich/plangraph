use std::{
    io::{self, Read, Seek, Write},
    os::unix::process::CommandExt,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(super) const SHARED_SLICE: &str = "app.slice";

/// A lazy Fleet daemon startup must inherit a host scope, even when its caller
/// is running inside a writer or reviewer scope.
pub(super) fn background_command(program: &str, args: &[&str], managed: bool) -> Command {
    if managed {
        let mut command = Command::new("systemd-run");
        command
            .args(["--user", "--scope", "--quiet", "--collect"])
            .arg(format!("--slice={SHARED_SLICE}"))
            .args(["--", program])
            .args(args);
        return command;
    }
    let mut command = Command::new(program);
    command.args(args);
    // SAFETY: setsid is async-signal-safe and changes only the forked child.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
}

pub(super) fn capture(
    command: &mut Command,
    input: Option<&[u8]>,
    timeout: Duration,
) -> io::Result<Output> {
    // The SSH exchange carries both input and output and inherits the caller's
    // environment. File-backed stdio bounds the wait even if a peer holds a descriptor.
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    let stdin = if let Some(bytes) = input {
        let mut stdin = tempfile::tempfile()?;
        stdin.write_all(bytes)?;
        stdin.rewind()?;
        Some(Stdio::from(stdin))
    } else {
        None
    };
    let mut child = pg_worker_core::host_command::child_stdin(command, stdin)
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::TimedOut, "command timed out"));
        }
        thread::sleep(remaining.min(Duration::from_millis(10)));
    };
    stdout.rewind()?;
    stderr.rewind()?;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    stdout.read_to_end(&mut out)?;
    stderr.read_to_end(&mut err)?;
    Ok(Output {
        status,
        stdout: out,
        stderr: err,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fleet_shared_daemon_bootstrap_has_an_independent_session_without_systemd() {
        let output = background_command("sh", &["-c", "echo $$; ps -o sid= -p $$"], false)
            .output()
            .unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8(output.stdout).unwrap();
        let ids: Vec<_> = stdout.split_whitespace().collect();
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0], ids[1]);
    }

    #[test]
    fn fleet_shared_daemon_bootstrap_uses_a_sibling_systemd_slice() {
        let command = background_command("claude", &["--bg", "fixture"], true);
        assert_eq!(command.get_program(), "systemd-run");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "--user",
                "--scope",
                "--quiet",
                "--collect",
                "--slice=app.slice",
                "--",
                "claude",
                "--bg",
                "fixture",
            ]
        );
    }

    /// A session helper can read its finite payload while unrelated caller input stays private.
    #[cfg(unix)]
    #[test]
    fn session_capture_child_gets_eof_after_the_request() {
        const CHILD: &str = "PG_SESSION_STDIN_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            for input in [None, Some(&b"request payload\n"[..])] {
                let result =
                    capture(&mut Command::new("/bin/cat"), input, Duration::from_secs(2)).unwrap();
                assert!(result.status.success());
                assert_eq!(result.stdout, input.unwrap_or_default());
            }
            return;
        }
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "input reserved for the caller\n").unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "session::process::tests::session_capture_child_gets_eof_after_the_request",
            ])
            .env(CHILD, "1")
            .stdin(Stdio::from(file.reopen().unwrap()))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("running 1 test"));
    }

    /// Agent launch code must not explicitly attach the supervisor's stdin.
    #[test]
    fn agent_launch_source_does_not_inherit_stdin() {
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let inherited = ["Stdio::", "inherit()"].concat();
        let mut pending = vec![directory];
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    assert!(
                        !source.contains(&inherited),
                        "launch inherits stdin in {}",
                        path.display()
                    );
                }
            }
        }
    }
}
