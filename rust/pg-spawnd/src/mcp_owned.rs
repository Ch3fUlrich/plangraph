//! Owned stdio MCP subprocesses for sessions launched by a shared background agent.
use pg_spawnd::record_file;
use pg_worker_core::run::{
    group::{
        stop_group, Confinement, LaunchSpec, Launcher, RunLimits, StopOutcome, SystemLauncher,
        RUNS_SLICE,
    },
    group_unix::{leader_exited, proc_start_time, scope_available},
    record::{new_run_id, releases_ownership, valid_run_id, HELPER_OWNER_ENV},
    record_io::atomic_write_private,
};
use serde_json::json;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, Read},
    path::Path,
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) const HELPER_SCOPE_ENV: &str = "PLANGRAPH_MCP_HELPER_SCOPE";

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn request_stop(_: libc::c_int) {
    STOP_REQUESTED.store(true, Ordering::Relaxed);
}

/// Handle normal launcher cancellation before starting any helper.
fn install_signals() -> io::Result<()> {
    // SAFETY: the initialized signal action has a handler that only updates an atomic flag.
    unsafe {
        let mut action = std::mem::zeroed::<libc::sigaction>();
        action.sa_sigaction = request_stop as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        for signal in [libc::SIGINT, libc::SIGTERM] {
            if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

/// Persist the wrapper's identity so a sweep can prove a detached descendant is abandoned.
fn register_scope(owner: &Path) -> io::Result<String> {
    let directory = owner
        .parent()
        .ok_or_else(|| io::Error::other("MCP owner directory missing"))?;
    let id = directory
        .file_name()
        .and_then(|id| id.to_str())
        .filter(|id| valid_run_id(id))
        .ok_or_else(|| io::Error::other("invalid MCP owner run id"))?;
    if !owner.is_absolute()
        || owner.file_name().and_then(|name| name.to_str()) != Some("record.json")
        || directory
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            != Some("runs")
    {
        return Err(io::Error::other("invalid MCP owner record path"));
    }
    let row = record_file::read_json(owner)
        .map_err(|_| io::Error::other("MCP owner record unavailable"))?;
    if row["run_id"] != id
        || row["run_kind"] != "fleet-session"
        || row["status"] != "running"
        || row["ended"].is_number()
    {
        return Err(io::Error::other("MCP owner run is not active"));
    }
    let pid = std::process::id();
    let start = proc_start_time(Path::new("/proc"), pid)
        .ok_or_else(|| io::Error::other("could not verify MCP supervisor process"))?;
    let scope = format!("{pid}-{start}");
    let path = directory.join("mcp-scopes").join(format!("{scope}.json"));
    atomic_write_private(
        &path,
        &serde_json::to_vec(&json!({"pid":pid,"start":start}))?,
    )?;
    Ok(scope)
}

/// Run the helper protocol without letting its descendants outlive the transport.
pub(crate) fn run(args: &[String]) -> Result<i32, String> {
    let [separator, executable, arguments @ ..] = args else {
        return Err("usage: pg-spawnd mcp-owned -- PROGRAM [ARG...]".into());
    };
    if separator != "--" || executable.is_empty() {
        return Err("usage: pg-spawnd mcp-owned -- PROGRAM [ARG...]".into());
    }
    let owner = std::env::var_os(HELPER_OWNER_ENV).ok_or("MCP owner record is missing")?;
    let scope = register_scope(Path::new(&owner)).map_err(|error| error.to_string())?;
    install_signals().map_err(|error| error.to_string())?;
    let mut command = Command::new(executable);
    command.args(arguments).env(HELPER_SCOPE_ENV, scope);
    run_with_input(&command, io::stdin(), Some(Path::new(&owner)))
        .map_err(|error| error.to_string())
}

/// Relay the transport and stop the helper group before releasing the child PID.
fn run_with_input(
    command: &Command,
    input: impl Read + Send + 'static,
    owner: Option<&Path>,
) -> io::Result<i32> {
    let args = command.get_args().map(OsString::from).collect::<Vec<_>>();
    let cwd = command
        .get_current_dir()
        .map(Path::to_path_buf)
        .map_or_else(std::env::current_dir, Ok)?;
    let mut env: BTreeMap<_, _> = std::env::vars_os().collect();
    for (key, value) in command.get_envs() {
        if let Some(value) = value {
            env.insert(key.to_owned(), value.to_owned());
        } else {
            env.remove(key);
        }
    }
    let env = env.into_iter().collect::<Vec<_>>();
    let confinement = if !cfg!(test) && scope_available(RUNS_SLICE) {
        Confinement::default()
    } else {
        Confinement::Plain
    };
    let mut owned = SystemLauncher
        .launch(
            &format!("pg-mcp-{}", new_run_id()),
            &LaunchSpec {
                program: command.get_program(),
                args: &args,
                cwd: &cwd,
                env: &env,
                stdin_piped: true,
            },
            &confinement,
            &RunLimits::default(),
        )
        .map_err(io::Error::other)?;
    let mut readers = Vec::new();
    let lifecycle = (|| -> io::Result<bool> {
        let (ended, eof) = mpsc::channel();
        let mut input = input;
        let mut pipe = owned
            .child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("MCP stdin unavailable"))?;
        thread::Builder::new().spawn(move || {
            let _ = io::copy(&mut input, &mut pipe);
            drop(pipe);
            let _ = ended.send(());
        })?;
        let mut stdout = owned
            .child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("MCP stdout unavailable"))?;
        readers
            .push(thread::Builder::new().spawn(move || io::copy(&mut stdout, &mut io::stdout()))?);
        let mut stderr = owned
            .child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("MCP stderr unavailable"))?;
        readers
            .push(thread::Builder::new().spawn(move || io::copy(&mut stderr, &mut io::stderr()))?);
        let mut next_owner_check = Instant::now();
        loop {
            if leader_exited(&owned.child)? {
                return Ok(false);
            }
            if STOP_REQUESTED.load(Ordering::Relaxed) {
                return Ok(true);
            }
            if let Some(owner) = owner.filter(|_| Instant::now() >= next_owner_check) {
                next_owner_check = Instant::now() + Duration::from_secs(1);
                if record_file::read_json(owner).is_ok_and(|row| {
                    row["run_id"].as_str()
                        == owner
                            .parent()
                            .and_then(Path::file_name)
                            .and_then(|id| id.to_str())
                        && row["ended"].is_number()
                        && row["status"].as_str().is_some_and(releases_ownership)
                }) {
                    return Ok(true);
                }
            }
            if !matches!(
                eof.recv_timeout(Duration::from_millis(25)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                return Ok(true);
            }
        }
    })();
    let disconnected = lifecycle.as_ref().is_ok_and(|stopped| *stopped);
    let grace = if disconnected {
        Duration::from_millis(250)
    } else {
        Duration::ZERO
    };
    if let StopOutcome::Survivors(pids) =
        stop_group(owned.group.as_ref(), grace, Duration::from_secs(5))
    {
        return Err(io::Error::other(format!(
            "MCP helper group still active: {pids:?}"
        )));
    }
    let status = owned.child.wait()?;
    let until = Instant::now() + Duration::from_millis(250);
    while readers.iter().any(|reader| !reader.is_finished()) && Instant::now() < until {
        thread::sleep(Duration::from_millis(10));
    }
    lifecycle?;
    Ok(if disconnected {
        0
    } else {
        status.code().unwrap_or(1)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pg_worker_core::run::group_unix::parse_stat;
    use std::fs;

    #[test]
    fn owned_mcp_kills_the_servers_background_child_on_exit() {
        let tmp = tempfile::tempdir().unwrap();
        let (held, eof) = mpsc::channel::<()>();
        struct OpenInput(mpsc::Receiver<()>);
        impl Read for OpenInput {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                let _ = self.0.recv();
                Ok(0)
            }
        }
        let status = run_with_input(
            Command::new("sh").current_dir(tmp.path()).args([
                "-c",
                "sleep 120 </dev/null >/dev/null 2>&1 & echo \"$!\" > helper.pid",
            ]),
            OpenInput(eof),
            None,
        )
        .unwrap();
        drop(held);
        assert_eq!(status, 0);
        let pid: u32 = fs::read_to_string(tmp.path().join("helper.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let live = fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| parse_stat(&stat))
            .is_some_and(|(state, _, _)| !matches!(state, 'Z' | 'X'));
        if live {
            // SAFETY: only the process started by this temporary fixture is selected.
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
        assert!(!live, "an MCP background child survived its owner");
    }
}
