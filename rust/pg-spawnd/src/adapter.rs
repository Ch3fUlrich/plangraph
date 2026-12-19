use crate::errors::ToolError;
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) const COMMAND_TIMEOUT: &str = "route adapter timed out";

pub(crate) struct Adapter<'a>(pub &'a Path);

/// Build the configured route adapter, optionally scoping a detached spawn.
pub(crate) fn command(scoped_spawn: bool) -> Result<Command, ToolError> {
    command_with_python(scoped_spawn, None)
}

#[cfg(target_os = "linux")]
#[path = "adapter_scope.rs"]
mod scope;

/// Build a seat launcher with the caller's command settings, scoped when invoked by serve.
pub(crate) fn scoped_spawn_command(
    program: &OsStr,
    make: impl FnOnce(&OsStr) -> Command,
) -> io::Result<Command> {
    #[cfg(target_os = "linux")]
    {
        scope::scope_spawn(
            program,
            std::env::var_os("PLANGRAPH_SUPERVISOR_SCOPE").as_deref(),
            || std::fs::read_to_string("/proc/self/cgroup"),
            make,
        )
    }
    #[cfg(not(target_os = "linux"))]
    Ok(make(program))
}

fn drain(mut reader: impl Read, cap: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buf = [0; 8192];
    while let Ok(n) = reader.read(&mut buf) {
        if n == 0 {
            break;
        }
        kept.extend_from_slice(&buf[..n.min(cap - kept.len())]);
    }
    kept
}
impl Adapter<'_> {
    pub(crate) fn run(
        &self,
        args: &[String],
        timeout: Duration,
    ) -> Result<(i32, Vec<u8>, String), ToolError> {
        self.run_input(args, timeout, None)
    }

    pub(crate) fn run_input(
        &self,
        args: &[String],
        timeout: Duration,
        input: Option<&str>,
    ) -> Result<(i32, Vec<u8>, String), ToolError> {
        let card = args
            .windows(2)
            .find(|pair| pair[0] == "--card")
            .and_then(|pair| serde_json::from_str(&pair[1]).ok());
        let python = card
            .as_ref()
            .map(|card| crate::placement::split_review_python(self.0, card))
            .transpose()?
            .flatten();
        let mut cmd = command_with_python(
            args.first().is_some_and(|verb| verb == "spawn"),
            python.as_ref(),
        )?;
        cmd.arg("--state").arg(self.0).args(args);
        run_command_input(cmd, timeout, input)
    }
}

/// Build the adapter with the interpreter selected for the owning review.
fn command_with_python(
    scoped_spawn: bool,
    python: Option<&pg_worker_core::writer_families::ReviewPython>,
) -> Result<Command, ToolError> {
    let (program, python_adapter) = if let Some(program) = std::env::var_os("PG_SPAWND_ADAPTER") {
        if !Path::new(&program).is_absolute() {
            return Err(ToolError::Internal("route adapter could not start".into()));
        }
        (program, false)
    } else if let Some(python) = python {
        (python.program.clone().into_os_string(), true)
    } else {
        (
            std::env::var_os("PG_SPAWND_PYTHON")
                .unwrap_or_else(|| if cfg!(windows) { "python" } else { "python3" }.into()),
            true,
        )
    };
    let mut cmd = if scoped_spawn {
        scoped_spawn_command(&program, |program| Command::new(program)).map_err(|error| {
            ToolError::Internal(format!("cannot determine spawn adapter cgroup: {error}"))
        })?
    } else {
        Command::new(&program)
    };
    if let Some(python) = python {
        python.apply(&mut cmd);
    }
    if python_adapter {
        if python.is_some()
            || pg_worker_core::writer_families::inherited_python_env(&mut cmd, &program)
        {
            cmd.args(["-P", "-s"]);
        }
        cmd.args(["-m", "plangraph.spawner.cli"]);
    }
    Ok(cmd)
}

/// Run `cmd` in its own process group with piped, bounded output: `(exit code, stdout, last
/// stderr line)`. A command past `timeout` is killed with its group.
pub(crate) fn run_command(
    cmd: Command,
    timeout: Duration,
) -> Result<(i32, Vec<u8>, String), ToolError> {
    run_command_input(cmd, timeout, None)
}

pub(crate) fn run_command_input(
    mut cmd: Command,
    timeout: Duration,
    input: Option<&str>,
) -> Result<(i32, Vec<u8>, String), ToolError> {
    {
        pg_worker_core::host_command::child_stdin(&mut cmd, input.is_some().then(Stdio::piped))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = pg_worker_core::stall::spawn_retrying(&mut cmd)
            .map_err(|e| ToolError::Internal(format!("route adapter could not start: {e}")))?;
        if let Some(input) = input {
            let bytes = input.as_bytes().to_vec();
            let mut stdin = child.stdin.take().unwrap();
            std::thread::spawn(move || {
                let _ = stdin.write_all(&bytes);
            });
        }
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let out_send = send.clone();
        std::thread::spawn(move || {
            let _ = out_send.send((true, drain(stdout, 4 * 1024 * 1024)));
        });
        std::thread::spawn(move || {
            let _ = send.send((false, drain(stderr, 8192)));
        });
        let start = Instant::now();
        let status = loop {
            if let Ok(Some(status)) = child.try_wait() {
                break Some(status);
            }
            if start.elapsed() >= timeout {
                #[cfg(unix)]
                unsafe {
                    libc::killpg(child.id() as i32, libc::SIGKILL);
                }
                #[cfg(windows)]
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        for _ in 0..2 {
            // Detach blocked readers: escaped descendants can keep their pipes open.
            let (is_stdout, bytes) = receive
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .map_err(|_| ToolError::Internal(COMMAND_TIMEOUT.into()))?;
            if is_stdout {
                stdout = bytes;
            } else {
                stderr = bytes;
            }
        }
        let status = status.ok_or_else(|| ToolError::Internal(COMMAND_TIMEOUT.into()))?;
        let line = pg_worker_core::redact::redact(
            String::from_utf8_lossy(&stderr)
                .lines()
                // The CLI prints its refusal last; host banners and warnings come first.
                .rev()
                .find(|line| !line.trim().is_empty())
                .unwrap_or(""),
        )
        .chars()
        .take(300)
        .collect();
        Ok((status.code().unwrap_or(-1), stdout, line))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    // PG_SPAWND_ADAPTER is process-global: the tests that set it run one at a time.
    static ADAPTER_ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn timeout_kills_group_and_bounds_capture() {
        let _env = ADAPTER_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let script = dir.join("adapter");
        let pidfile = dir.join("pid");
        let pipe = dir.join("group");
        let pipe_name = std::ffi::CString::new(pipe.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(pipe_name.as_ptr(), 0o600) }, 0);
        let pipe = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(pipe)
            .unwrap();
        pg_worker_core::executable_test_support::write_executable(
            &script,
            "#!/bin/sh\nexec 3>\"$2/group\" || exit 1\nsleep 30 &\necho $$ > \"$2/pid\"\nwait\n",
        );
        // Retry if the timeout arrived before the shell published that it started the child.
        let mut checked = false;
        for timeout in [300, 1_000, 3_000, 10_000].map(Duration::from_millis) {
            let _ = std::fs::remove_file(&pidfile);
            std::env::set_var("PG_SPAWND_ADAPTER", &script);
            let start = Instant::now();
            let result = Adapter(dir).run(&[], timeout);
            let elapsed = start.elapsed();
            std::env::remove_var("PG_SPAWND_ADAPTER");
            let error = result.unwrap_err();
            assert!(matches!(error, ToolError::Internal(ref s) if s == "route adapter timed out"));
            assert!(elapsed < timeout + Duration::from_secs(10), "{elapsed:?}");
            let Some(pid) = std::fs::read_to_string(&pidfile)
                .ok()
                .and_then(|text| text.trim().parse::<libc::id_t>().ok())
            else {
                continue;
            };
            // A recycled PID can belong to an unrelated process. Probe child status
            // without consuming it, and exclude children of sibling tests on Linux.
            let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
            #[cfg(target_os = "linux")]
            let options = options | libc::__WNOTHREAD;
            let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::uninit();
            let wait = unsafe { libc::waitid(libc::P_PID, pid, info.as_mut_ptr(), options) };
            assert_eq!(
                (wait, std::io::Error::last_os_error().raw_os_error()),
                (-1, Some(libc::ECHILD)),
                "adapter shell was not reaped"
            );
            // The background child inherits the FIFO writer. Hangup proves that
            // the group closed its copies, even if a killed child is still a zombie.
            let mut group = libc::pollfd {
                fd: pipe.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = unsafe { libc::poll(&mut group, 1, 2_000) };
            assert!(
                ready == 1 && group.revents & libc::POLLHUP != 0,
                "adapter group still holds the fixture pipe"
            );
            checked = true;
            break;
        }
        assert!(checked, "the adapter script never started");
        assert_eq!(drain(&b"abcdef"[..], 3), b"abc");
    }
    fn escaped_descendant_is_bounded(timeout: Duration) {
        let _env = ADAPTER_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(pg_worker_core::run::record::new_run_id());
        std::fs::create_dir(&dir).unwrap();
        let script = dir.join("adapter");
        {
            pg_worker_core::executable_test_support::write_executable(
                &script,
                format!(
                    "#!/bin/sh\nsetsid sleep 30 &\necho $! > '{}'\nprintf '{{}}'\n{}\n",
                    dir.join("escaped-pid").display(),
                    if timeout.as_secs() == 30 {
                        "exit 0"
                    } else {
                        "sleep 30"
                    }
                ),
            );
            std::env::set_var("PG_SPAWND_ADAPTER", &script);
            let start = Instant::now();
            let result = Adapter(&dir).run(&[], timeout);
            std::env::remove_var("PG_SPAWND_ADAPTER");
            let elapsed = start.elapsed();
            let pid: i32 = std::fs::read_to_string(dir.join("escaped-pid"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
            assert!(
                matches!(result, Err(ToolError::Internal(ref s)) if s == "route adapter timed out")
            );
            assert!(elapsed < Duration::from_secs(4));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn escaped_descendant_after_exit_is_bounded() {
        escaped_descendant_is_bounded(Duration::from_secs(30));
    }
    #[test]
    fn escaped_descendant_after_timeout_is_bounded() {
        escaped_descendant_is_bounded(Duration::from_millis(300));
    }
    #[test]
    fn refusal_is_the_last_stderr_line() {
        let _env = ADAPTER_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(pg_worker_core::run::record::new_run_id());
        std::fs::create_dir(&dir).unwrap();
        let script = dir.join("adapter");
        pg_worker_core::executable_test_support::write_executable(
            &script,
            "#!/bin/sh\necho \"host banner\" >&2\necho \"deprecated config\" >&2\necho \"refused: accepted names: codex\" >&2\necho >&2\nexit 2\n",
        );
        std::env::set_var("PG_SPAWND_ADAPTER", &script);
        let result = Adapter(&dir).run(&[], Duration::from_secs(5));
        std::env::remove_var("PG_SPAWND_ADAPTER");
        let Ok((code, _, line)) = result else {
            panic!("adapter failed")
        };
        assert_eq!((code, line.as_str()), (2, "refused: accepted names: codex"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
