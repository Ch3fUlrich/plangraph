//! Shared parts of the role lifecycle: roster reading, the one launch of a role from a
//! handoff, its confirmation (an assistant turn and a live agents row) and the role lock.
//! The successor step of `ready` and the boot resume both start a role through `start_role`.

use crate::session::role_of;
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::LazyLock,
};

/// What the lifecycle steps need from the machine; tests supply a scripted one.
pub trait Host {
    fn roster(&self) -> io::Result<Vec<Value>>;
    /// Whether a roster row is a running session (see `row_is_live`).
    fn live(&self, row: &Value) -> bool;
    /// Run a command; (exit code, stdout).
    fn run(&self, argv: &[String]) -> io::Result<(i32, String)>;
    /// Run a command; (exit code, stdout, stderr). Defaults to `run` with no stderr.
    fn run_captured(&self, argv: &[String]) -> io::Result<(i32, String, String)> {
        self.run(argv).map(|(code, out)| (code, out, String::new()))
    }
    /// Whether the session's transcript holds an assistant turn.
    fn assistant_turn(&self, session_id: &str) -> bool;
    /// Admit a handoff against the current oversight inbox.
    /// Whether the owner typed into the session within `window_s` seconds.
    fn attended(&self, _session_id: &str, _window_s: u64) -> bool {
        false
    }
    fn handoff_check(&self) -> Result<(), String>;
    fn alert(&self, line: &str);
    fn now(&self) -> f64;
    fn wait(&self, seconds: f64);
}

pub struct Ctx {
    /// The routing state directory (launch specs, role locks, boot records).
    pub state: PathBuf,
    /// Program and leading arguments of the session launcher (`pg-spawnd session`).
    pub launcher: Vec<String>,
    /// Longest wait for a started session to show a turn and a live row.
    pub confirm_s: f64,
    pub step_s: f64,
    /// This machine's fleet host name; a role placed on another host is not ours to start.
    pub host: String,
}

/// Whether a launch spec places the role on `local`: no host, or a host the placement code calls local.
pub fn spec_host_is_local(spec: &Value, local: &str) -> bool {
    let Some(name) = spec["host"].as_str().filter(|h| !h.is_empty()) else {
        return true;
    };
    crate::session::placement::name_is_local(local, name)
}

/// A launch confirmation that fails after this many seconds triggers the one retry.
pub const CONFIRM_S: f64 = 180.0;
/// One launch per role and handoff inside this window, as the watchdog keeps it.
const QUIET_S: f64 = 180.0;

static STARTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^fleet-launch: started ([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\s*$")
        .unwrap()
});

/// One definition of "this `claude agents --json` row is a live session" (the fleet's
/// `fleet_hosts.is_live_row`): an interactive row carries `status` and is live until `done`;
/// a background row carries `state` only, and the daemon keeps its record after the worker
/// died, so it is live only when the daemon roster has a running worker for it. `workers` is
/// the daemon roster's worker map; `start_of` reads the start time of a process id.
pub fn row_is_live(row: &Value, workers: &Value, start_of: &dyn Fn(i64) -> Option<String>) -> bool {
    if row["status"].as_str().is_some_and(|s| !s.is_empty()) {
        return row["state"] != "done";
    }
    if !matches!(row["state"].as_str(), Some("working" | "blocked")) {
        return false;
    }
    worker_is_live(row, workers, start_of)
}

/// Verify a session's process identity against the daemon roster or its interactive row.
pub(super) fn worker_is_live(
    row: &Value,
    workers: &Value,
    start_of: &dyn Fn(i64) -> Option<String>,
) -> bool {
    let by_id = row["id"].as_str().and_then(|id| workers.get(id));
    let worker = by_id.or_else(|| {
        let sid = row["sessionId"].as_str()?;
        workers
            .as_object()?
            .values()
            .find(|w| w["sessionId"] == sid)
    });
    let process = match worker {
        Some(worker) => worker,
        None if row["status"]
            .as_str()
            .is_some_and(|status| !status.is_empty()) =>
        {
            row
        }
        None => return false,
    };
    let Some(pid) = process["pid"].as_i64().filter(|pid| *pid > 0) else {
        return false;
    };
    match (start_of(pid), process["procStart"].as_str()) {
        (None, _) => false,
        (Some(_), None | Some("")) => true,
        (Some(found), Some(recorded)) => found == recorded,
    }
}

/// Whether `row` belongs to `role`: by its counter name (a resumed or renamed session keeps
/// the `<role>-NNNN` prefix) or as the session the role's launch record names.
pub fn in_role(row: &Value, role: &str, record_session: Option<&str>) -> bool {
    row_role(row) == role
        || counter_of(row, role).is_some()
        || record_session.is_some_and(|sid| sid == session_id(row))
}

/// The counter of a row named `<role>-NNNN`: four or more digits that end the name or are
/// followed by whitespace (`routing-0001-worker-0009` is not a session of `routing`).
pub fn counter_of(row: &Value, role: &str) -> Option<u64> {
    let rest = row["name"]
        .as_str()?
        .strip_prefix(role)?
        .strip_prefix('-')?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let after = rest[digits..].chars().next();
    (digits >= 4 && after.is_none_or(char::is_whitespace))
        .then(|| rest[..digits].parse().ok())
        .flatten()
}

/// A live session of the role other than `except`, which a launch must not start beside.
pub fn other_live<'a>(
    host: &dyn Host,
    rows: &'a [Value],
    state: &Path,
    role: &str,
    except: &str,
) -> Option<&'a Value> {
    let record = launch_spec(state, role).and_then(|s| s["session_id"].as_str().map(str::to_owned));
    rows.iter()
        .find(|r| session_id(r) != except && in_role(r, role, record.as_deref()) && host.live(r))
}

pub fn session_id(row: &Value) -> &str {
    row["sessionId"].as_str().unwrap_or_default()
}

pub fn started_at(row: &Value) -> f64 {
    row["startedAt"].as_f64().unwrap_or(0.0)
}

/// The role of a roster row: the name before its `-NNNN` counter (a resumed or renamed
/// session keeps it as a prefix), else the role whose launch record names the session.
pub fn own_role(state: &Path, row: &Value) -> String {
    static COUNTED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(.+?)-\d{4,}(?:\s|$)").unwrap());
    let name = row["name"].as_str().unwrap_or_default();
    if let Some(m) = COUNTED.captures(name) {
        return m[1].to_owned();
    }
    let sid = session_id(row);
    let named = fs::read_dir(state.join("launch")).ok().and_then(|dir| {
        dir.flatten().find_map(|entry| {
            let path = entry.path();
            let file = path.file_name()?.to_str()?;
            let stem = file
                .strip_suffix(".json")
                .filter(|s| !s.ends_with(".pending"))?;
            (!sid.is_empty() && read_json(&path)?["session_id"] == sid).then(|| stem.to_owned())
        })
    });
    named.unwrap_or_else(|| row_role(row).to_owned())
}

pub fn row_role(row: &Value) -> &str {
    role_of(row["name"].as_str().unwrap_or_default())
}

pub fn sha256_of(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    Some(
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

pub fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

pub fn write_json(path: &Path, doc: &Value) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec(doc)?)?;
    fs::rename(&tmp, path)
}

/// The launch spec of a role when it names a model, an effort and a prompt file.
pub fn launch_spec(state: &Path, role: &str) -> Option<Value> {
    let spec =
        crate::session::policy::load_newest(&state.join("launch").join(format!("{role}.json")))?;
    ["model", "effort", "prompt_file"]
        .iter()
        .all(|key| spec[key].as_str().is_some_and(|s| !s.is_empty()))
        .then_some(spec)
}

pub fn role_stopped(state: &Path, role: &str) -> bool {
    state
        .join("stopped-roles")
        .join(format!("{role}.json"))
        .exists()
}

/// Holds the role lock the watchdog uses, so only one launcher acts on a role at a time.
pub struct RoleLock(#[allow(dead_code)] fs::File);

#[derive(Debug)]
pub enum LockError {
    /// Another launcher holds the lock.
    Busy,
    /// The lock file could not be opened or locked.
    Io(String),
}

/// Takes the role lock. A lock held by another launcher is retried for a short while first:
/// a forked child of this process can carry a just-released lock a moment longer.
pub fn lock_role(state: &Path, role: &str) -> Result<RoleLock, LockError> {
    let io = |e: io::Error| LockError::Io(e.to_string());
    let dir = state.join("role-locks");
    fs::create_dir_all(&dir).map_err(io)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(format!("{role}.lock")))
        .map_err(io)?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        for attempt in 0..20 {
            // SAFETY: the descriptor is owned by `file` for the whole call.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::WouldBlock {
                return Err(io(error));
            }
            if attempt == 19 {
                return Err(LockError::Busy);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    Ok(RoleLock(file))
}

/// Claims the role's launch stamp (the watchdog's `<role>.last.json`): None when this
/// handoff was launched from a moment ago, else the stamp is written.
pub fn claim_stamp(state: &Path, role: &str, handoff: &Path, now: f64) -> Result<(), String> {
    let path = state.join("role-locks").join(format!("{role}.last.json"));
    if let Some(last) = read_json(&path) {
        let age = now - last["ts"].as_f64().unwrap_or(f64::NEG_INFINITY);
        if last["handoff"].as_str() == handoff.to_str() && (0.0..QUIET_S).contains(&age) {
            return Err(format!(
                "role launched from this handoff {age:.0} s ago; no second launch"
            ));
        }
    }
    let doc = json!({"handoff": handoff, "ts": now, "name": role});
    write_json(&path, &doc).map_err(|e| format!("role launch stamp unwritable: {e}; no launch"))
}

pub fn release_stamp(state: &Path, role: &str) {
    let _ = fs::remove_file(state.join("role-locks").join(format!("{role}.last.json")));
}

/// The prompt a restart starts from: the launch spec's prompt file without an earlier
/// restart line, behind a fresh one naming `handoff`.
fn restart_prompt(role: &str, spec: &Value, handoff: &Path, minimal: bool) -> String {
    let original = spec["prompt_file"]
        .as_str()
        .filter(|_| !minimal)
        .and_then(|p| fs::read_to_string(p).ok())
        .unwrap_or_default();
    let body = if original.starts_with("Restart from handoff ") {
        original.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        original.as_str()
    };
    let body = body.strip_prefix('\n').unwrap_or(body);
    format!(
        "Restart from handoff {}. Run `plangraph resume-digest --role {}` first.\n\n{body}",
        handoff.display(),
        crate::session::paths::shell_quote(role)
    )
}

/// Stops a session: `claude stop` takes the short job id, the first eight characters.
pub fn stop(host: &dyn Host, session_id: &str) {
    let short: String = session_id.chars().take(8).collect();
    let _ = host.run(&["claude".to_owned(), "stop".to_owned(), short]);
}

/// Stops a session and proves it: true only once it is no longer a live roster row within a
/// short wait. `claude stop` ends daemon background jobs only, so an interactive session
/// stays and the caller reports it.
pub fn stop_verified(host: &dyn Host, session_id: &str) -> bool {
    stop(host, session_id);
    let deadline = host.now() + STOP_WAIT_S;
    loop {
        match host.roster() {
            Ok(rows) => {
                if !rows
                    .iter()
                    .any(|r| self::session_id(r) == session_id && host.live(r))
                {
                    return true;
                }
            }
            Err(_) => return false,
        }
        if host.now() >= deadline {
            return false;
        }
        host.wait(1.0);
    }
}

/// Longest wait for a stopped session to leave the roster.
const STOP_WAIT_S: f64 = 5.0;
/// Looks of the retry guard at the roster after a failed launch, and the wait between them.
const GUARD_LOOKS: usize = 3;
const GUARD_WAIT_S: f64 = 2.0;

/// How many trailing stderr lines a failed launch reports.
const STDERR_LINES: usize = 6;

/// Format a launch failure with bounded stderr and unambiguous argument boundaries.
fn launch_error(message: &str, argv: &[String], stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(STDERR_LINES)..].join(" | ");
    let argv = serde_json::json!(argv);
    if tail.is_empty() {
        format!("{message}; argv={argv}")
    } else {
        format!("{message}: {tail}; argv={argv}")
    }
}

/// Starts the role from `handoff` through the session launcher and returns the new session id.
/// The launcher gets the handoff by `--handoff`, so its snapshot pair is found whatever session
/// the launch record names. A `minimal` launch drops the record's prompt body.
pub fn launch(
    host: &dyn Host,
    ctx: &Ctx,
    role: &str,
    spec: &Value,
    handoff: &Path,
    minimal: bool,
) -> Result<String, String> {
    let restart = ctx.state.join("launch").join(format!("{role}.restart.md"));
    let write = fs::create_dir_all(restart.parent().unwrap())
        .and_then(|()| fs::write(&restart, restart_prompt(role, spec, handoff, minimal)));
    write.map_err(|e| format!("restart record unwritable: {e}"))?;
    let cwd = spec["cwd"].as_str().unwrap_or("/");
    let mut argv = ctx.launcher.clone();
    argv.extend([
        role.to_owned(),
        cwd.to_owned(),
        spec["model"].as_str().unwrap_or_default().to_owned(),
        spec["effort"].as_str().unwrap_or_default().to_owned(),
        restart.display().to_string(),
        "--respawn".to_owned(),
        "--handoff".to_owned(),
        handoff.display().to_string(),
    ]);
    for (flag, key) in [("--host", "host"), ("--mcp", "mcp")] {
        if let Some(value) = spec[key].as_str().filter(|v| !v.is_empty()) {
            argv.extend([flag.to_owned(), value.to_owned()]);
        }
    }
    let (code, stdout, stderr) = host
        .run_captured(&argv)
        .map_err(|e| launch_error(&format!("launch failed: {e}"), &argv, ""))?;
    let id = STARTED
        .captures_iter(&stdout)
        .last()
        .map(|m| m[1].to_owned());
    match (code, id) {
        (0, Some(id)) => Ok(id),
        (0, None) => Err(launch_error(
            "launch output has no started session id",
            &argv,
            &stderr,
        )),
        (code, _) => Err(launch_error(
            &format!("launcher exit {code}"),
            &argv,
            &stderr,
        )),
    }
}

/// Waits until the session has an assistant turn and a live agents row; false at the deadline.
pub fn confirm(host: &dyn Host, ctx: &Ctx, id: &str) -> bool {
    let deadline = host.now() + ctx.confirm_s;
    loop {
        let live = host
            .roster()
            .is_ok_and(|rows| rows.iter().any(|r| session_id(r) == id && host.live(r)));
        if live && host.assistant_turn(id) {
            return true;
        }
        if host.now() >= deadline {
            return false;
        }
        host.wait(ctx.step_s);
    }
}

/// Promotes the role's `.pending.json` (written by a deferred launch) to its launch record once
/// the start is proven, naming the proven session; the record is then what the next restart reads.
fn promote_pending(state: &Path, role: &str, id: &str) {
    let launch = state.join("launch");
    let pending = launch.join(format!("{role}.pending.json"));
    let Some(mut doc) = read_json(&pending).filter(Value::is_object) else {
        return;
    };
    if doc["session_id"]
        .as_str()
        .is_none_or(|s| s.is_empty() || s == id)
    {
        doc["session_id"] = json!(id);
        if write_json(&launch.join(format!("{role}.json")), &doc).is_ok() {
            let _ = fs::remove_file(&pending);
        }
    }
}

/// Starts the role and proves it ran; a start that is not proven in time is stopped
/// and retried once. Returns the proven session id, or why none was.
pub fn start_role(
    host: &dyn Host,
    ctx: &Ctx,
    role: &str,
    spec: &Value,
    handoff: &Path,
) -> Result<String, String> {
    let mut last = String::new();
    // Sessions of the role live before the first launch; any other id that shows up later
    // is a start of this call, whatever its timestamp.
    let record = |ctx: &Ctx| {
        launch_spec(&ctx.state, role).and_then(|s| s["session_id"].as_str().map(str::to_owned))
    };
    let live_ids = |rows: &[Value], record: Option<&str>| -> Vec<String> {
        rows.iter()
            .filter(|r| in_role(r, role, record) && host.live(r))
            .map(|r| session_id(r).to_owned())
            .collect()
    };
    let before = match host.roster() {
        Ok(rows) => live_ids(&rows, record(ctx).as_deref()),
        Err(_) => Vec::new(),
    };
    // A launcher refusal is deterministic: the retry starts from the handoff alone.
    let mut minimal = false;
    for attempt in 0..2 {
        match launch(host, ctx, role, spec, handoff, minimal) {
            Ok(id) if confirm(host, ctx, &id) => {
                promote_pending(&ctx.state, role, &id);
                return Ok(id);
            }
            Ok(id) => {
                last = format!(
                    "session {id} showed no assistant turn and live row in {} s",
                    ctx.confirm_s
                );
                // An unproven start must not stay beside its retry: one live session per role.
                stop(host, &id);
            }
            Err(error) => {
                minimal = error.starts_with("launcher exit");
                last = error;
            }
        }
        // A launch that failed may still have started a session (a timed-out launcher, an
        // output without an id, a row not yet listed): look again for a short while and retry
        // only when no session of the role beyond those from before appeared.
        if attempt == 0 {
            for look in 0..GUARD_LOOKS {
                match host.roster() {
                    Ok(rows) => {
                        let now = live_ids(&rows, record(ctx).as_deref());
                        if now.iter().any(|id| !before.contains(id)) {
                            last = format!("{last}; a session of {role} is still live, no retry");
                            release_stamp(&ctx.state, role);
                            return Err(last);
                        }
                    }
                    Err(e) => {
                        last = format!("{last}; roster unreadable ({e}), no retry");
                        release_stamp(&ctx.state, role);
                        return Err(last);
                    }
                }
                if look + 1 < GUARD_LOOKS {
                    host.wait(GUARD_WAIT_S);
                }
            }
        }
    }
    // A failed start is not a launch: the next launcher must not meet the quiet window.
    release_stamp(&ctx.state, role);
    Err(last)
}
