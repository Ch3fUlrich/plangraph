//! Operator-owned harness construction. Environments cross pipes only, never records.
#![allow(dead_code)] // Wired into spawn in the third stacked commit.
use crate::errors::{RefusalKind, ToolError};
use pg_worker_core::cargo_build_target::{self, Placement, BUILD_MOUNTS, PIN_ENV};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

#[cfg(not(unix))]
use std::{
    io::{Read, Write},
    time::Instant,
};

const MAX_ADAPTER_BYTES: usize = 16 * 1024 * 1024;
#[cfg(unix)]
#[path = "launch_io.rs"]
mod io;
#[path = "launch_opencode.rs"]
mod opencode;
#[cfg(all(test, unix))]
#[path = "launch_opencode_tests.rs"]
mod opencode_tests;
#[path = "launch_writers.rs"]
mod writers;
use writers::prepare_writers;
pub(crate) use writers::with_head_writers;
#[cfg(all(test, unix))]
use writers::RepoMap;

pub(crate) struct LaunchAdapter {
    program: Option<std::ffi::OsString>,
    python: std::ffi::OsString,
    resolve_review_build: fn() -> std::io::Result<Placement>,
    opencode_config_dirs: Vec<PathBuf>,
}
#[cfg(all(test, unix))]
#[path = "launch_tests.rs"]
mod tests;
#[derive(Clone, Deserialize)]
pub(crate) struct LaunchSpec {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub stdin: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    pub warnings: Option<Vec<String>>,
    pub events: Option<Vec<serde_json::Map<String, Value>>>,
    #[serde(default)]
    pub max_request_tokens: Option<u64>,
    #[serde(default)]
    pub split_inline_diff: bool,
}
fn internal(message: &str) -> ToolError {
    ToolError::Internal(message.into())
}
/// Classify launch refusals that do not make the request parameters invalid.
fn spawn_refused(message: &str) -> ToolError {
    ToolError::Refused {
        kind: RefusalKind::Spawn,
        message: message.to_owned(),
        legs: vec![],
    }
}
fn invalid() -> ToolError {
    internal("launch adapter returned an invalid launch spec")
}
fn parse(bytes: &[u8]) -> Result<LaunchSpec, ToolError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if !value
        .get("stdin")
        .is_some_and(|v| v.is_null() || v.is_string())
    {
        return Err(invalid());
    }
    let spec: LaunchSpec = serde_json::from_value(value).map_err(|_| invalid())?;
    if spec.argv.is_empty()
        || spec.argv.len() > 1024
        || spec.argv[0].is_empty()
        || spec.argv[0].starts_with('-')
        || spec.argv.iter().any(|s| s.contains('\0'))
        || !spec.cwd.is_dir()
        || spec.env.len() > 1024
        || spec
            .env
            .iter()
            .any(|(k, v)| k.is_empty() || k.contains(['=', '\0']) || v.contains('\0'))
        || spec
            .stdin
            .as_ref()
            .is_some_and(|s| s.len() > 8 * 1024 * 1024)
        || spec.events.as_ref().is_some_and(|events| {
            events
                .iter()
                .any(|e| !e.get("event").is_some_and(Value::is_string))
        })
    {
        return Err(invalid());
    }
    Ok(spec)
}
/// Tell launch adapters that Rust owns inline rendering for pinned review parts.
fn defer_inline_rendering(request: &mut Value) -> Result<(), ToolError> {
    let reference = &request["card"]["diff_ref"];
    if reference.get("repo_id").is_some() {
        return Ok(());
    }
    reference["repo"]
        .as_str()
        .map(Path::new)
        .filter(|root| root.is_absolute())
        .ok_or_else(|| crate::placement::parameter("missing local review repository"))?;
    reference["head"]
        .as_str()
        .filter(|head| pg_worker_core::lane_delete::valid_sha(head))
        .ok_or_else(|| crate::placement::parameter("missing pinned local review head"))?;
    // Registered-shaped cards tell the adapter to defer payload rendering. This
    // transport marker stays inside its request and never participates in Rust routing.
    request["card"]["diff_ref"] = serde_json::json!({"repo_id":"review-part"});
    Ok(())
}

/// Require the prepared CLI checkout to match the commit used for writer exclusions.
pub(crate) fn verify_review_head(
    request: &Value,
    review: Option<&crate::cli_review::Dispatch>,
) -> Result<(), ToolError> {
    if let (Some(head), Some(review)) = (resolved_review_head(request), review) {
        if review.head != head {
            return Err(spawn_refused(
                "review head moved after writer families were resolved",
            ));
        }
    }
    Ok(())
}

/// Read the commit that supplied the review's Writer trailers.
pub(crate) fn resolved_review_head(request: &Value) -> Option<&str> {
    let reference = &request["card"]["diff_ref"];
    let head = if reference.get("repo_id").is_some() {
        &reference["head_sha"]
    } else {
        &reference["head"]
    };
    head.as_str().filter(|head| {
        matches!(head.len(), 40 | 64) && head.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

/// Admit the local Cargo mount before preparing a review on a mount-managed host.
fn admit_review_build(
    request: &Value,
    resolve: impl FnOnce() -> std::io::Result<Placement>,
) -> Result<Option<Placement>, ToolError> {
    if request["role"] == "review"
        && std::env::var_os(BUILD_MOUNTS).is_some_and(|mounts| !mounts.is_empty())
    {
        let pin = resolve()
            .map_err(|error| spawn_refused(&format!("review Cargo admission: {error}")))?;
        if pin.mount.is_none() {
            return Err(spawn_refused(
                "review Cargo admission: no configured build mount",
            ));
        }
        return Ok(Some(pin));
    }
    Ok(None)
}

/// Hand the verified placement to the adapter's existing pinned-target protocol.
fn export_review_pin(command: &mut Command, pin: &Placement) -> Result<(), ToolError> {
    // The adapter receives an admission rather than discovery inputs. Its
    // build-target --pin call revalidates the same mount before preparing Cargo.
    command
        .env_remove(BUILD_MOUNTS)
        .env(PIN_ENV, serde_json::to_string(pin).map_err(|_| invalid())?);
    Ok(())
}
#[cfg(not(unix))]
fn drain(mut reader: impl Read, cap: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buf = [0; 8192];
    while let Ok(n) = reader.read(&mut buf) {
        if n == 0 {
            break;
        }
        kept.extend_from_slice(&buf[..n.min(cap.saturating_sub(kept.len()))]);
    }
    kept
}
impl LaunchAdapter {
    pub(crate) fn from_env() -> Self {
        Self::from_lookup(&|key| std::env::var_os(key))
    }
    /// Resolve the adapter commands from the supplied environment lookup.
    pub(crate) fn from_lookup(lookup: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Self {
        Self {
            program: lookup("PG_SPAWND_LAUNCH_CMD").filter(|s| !s.is_empty()),
            python: lookup("PG_SPAWND_PYTHON")
                .unwrap_or_else(|| if cfg!(windows) { "python" } else { "python3" }.into()),
            resolve_review_build: || cargo_build_target::resolve(None),
            opencode_config_dirs: opencode::global_config_dirs(lookup),
        }
    }
    /// Exercise the adapter directly without retaining the resolved launch inputs.
    #[cfg(all(test, unix))]
    pub(crate) fn request(
        &self,
        state: &Path,
        request: &Value,
        timeout: Duration,
    ) -> Result<LaunchSpec, ToolError> {
        self.request_for_launch(state, &mut request.clone(), timeout)
    }

    /// Render one launch spec and retain the exact writer exclusions used for the request.
    pub(crate) fn request_for_launch(
        &self,
        state: &Path,
        original: &mut Value,
        timeout: Duration,
    ) -> Result<LaunchSpec, ToolError> {
        // Resolve the head writers and serialise before any child exists: an error here leaves nothing to reap.
        let mut request = prepare_writers(state, original, &crate::prompt::repos())?;
        if request["role"] == "review" {
            original["writer_families"] = request["writer_families"].clone();
            if let Some(head) = request["card"]["diff_ref"]["head"].as_str() {
                original["card"]["diff_ref"]["head"] = head.into();
            }
        }
        let review_build = admit_review_build(&request, self.resolve_review_build)?;
        if crate::muse::is_muse(&request["leg"]) {
            let role = request["role"].as_str().unwrap_or("implement");
            if !crate::muse::role_allowed(role) {
                return Err(spawn_refused(
                    "the route policy pauses the Muse harness for this role",
                ));
            }
            let executable = crate::muse::executable().ok_or_else(crate::muse::missing)?;
            let mut launch = crate::muse::launch(state, &request, executable)?;
            if let Some(pin) = review_build {
                pin.revalidate()
                    .map_err(|error| spawn_refused(&format!("review Cargo admission: {error}")))?;
                launch.env.extend(
                    cargo_build_target::pinned_environment(&pin)
                        .map_err(|_| invalid())?
                        .map(|(key, value)| (key.into(), value)),
                );
            }
            return Ok(launch);
        }
        let python = crate::placement::split_review_python(state, &request["card"])?;
        let defer_inline = request
            .as_object_mut()
            .and_then(|object| object.remove("defer_inline_diff"));
        if defer_inline == Some(Value::Bool(true)) {
            defer_inline_rendering(&mut request)?;
        }
        let bytes = serde_json::to_vec(&request).map_err(|_| invalid())?;
        if self.program.is_none() && bytes.len() > MAX_ADAPTER_BYTES {
            return Err(crate::placement::parameter(
                "launch adapter request exceeds the 16 MiB JSON limit",
            ));
        }
        let mut cmd = if let Some(program) = &self.program {
            if !Path::new(program).is_absolute() {
                return Err(internal("launch adapter could not start"));
            }
            Command::new(program)
        } else {
            let program = python
                .as_ref()
                .map_or(self.python.as_os_str(), |pin| pin.program.as_os_str());
            let mut cmd = Command::new(program);
            if python.is_some()
                || pg_worker_core::writer_families::inherited_python_env(&mut cmd, program)
            {
                cmd.args(["-P", "-s"]);
            }
            cmd.args(["-m", "plangraph.spawner.cli", "--state"])
                .arg(state)
                .arg("launch-spec");
            cmd
        };
        if let Some(python) = &python {
            python.apply(&mut cmd);
        }
        if let Some(pin) = review_build {
            export_review_pin(&mut cmd, &pin)?;
        }
        pg_worker_core::host_command::child_stdin(&mut cmd, Some(Stdio::piped()))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let child = pg_worker_core::stall::spawn_retrying(&mut cmd)
            .map_err(|e| internal(&format!("launch adapter could not start: {e}")))?;
        #[cfg(unix)]
        let (status, stdout, stderr) = {
            let output = io::capture(child, &bytes, timeout).map_err(|error| {
                if error.kind() == std::io::ErrorKind::TimedOut {
                    internal("launch adapter timed out")
                } else {
                    internal(&format!("launch adapter I/O: {error}"))
                }
            })?;
            (output.status, output.stdout, output.stderr)
        };
        #[cfg(not(unix))]
        let (status, stdout, stderr) = collect_piped(child, bytes, timeout)?;
        let code = status
            .code()
            .ok_or_else(|| internal("launch adapter killed by a signal"))?;
        match code {
            0 if stdout.len() <= MAX_ADAPTER_BYTES => {
                let mut spec = parse(&stdout)?;
                if request["role"] == "review" && request["leg"]["harness"] == "opencode" {
                    let managed = opencode::managed_config_dir(&spec.env);
                    opencode::prepare(&mut spec, &self.opencode_config_dirs, &managed).map_err(
                        |error| spawn_refused(&format!("OpenCode review MCP config: {error}")),
                    )?;
                }
                Ok(spec)
            }
            0 => Err(invalid()),
            2 | 10 => {
                let text = String::from_utf8_lossy(&stderr);
                let line = text
                    .lines()
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("launch refused");
                Err(ToolError::Refused {
                    kind: RefusalKind::Spawn,
                    message: pg_worker_core::redact::redact(line)
                        .chars()
                        .take(300)
                        .collect(),
                    legs: vec![],
                })
            }
            n => {
                let text = String::from_utf8_lossy(&stderr);
                let last = text.lines().rev().find(|line| !line.trim().is_empty());
                let detail: String = last
                    .map(|line| {
                        pg_worker_core::redact::redact(line.trim())
                            .chars()
                            .take(300)
                            .collect()
                    })
                    .unwrap_or_default();
                Err(internal(&if detail.is_empty() {
                    format!("launch adapter failed (exit {n})")
                } else {
                    format!("launch adapter failed (exit {n}): {detail}")
                }))
            }
        }
    }
}

/// Preserve the bounded pipe capture on platforms without Unix descriptors.
#[cfg(not(unix))]
fn collect_piped(
    mut child: std::process::Child,
    bytes: Vec<u8>,
    timeout: Duration,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>), ToolError> {
    let mut stdin = child.stdin.take().unwrap();
    std::thread::spawn(move || {
        let _ = stdin.write_all(&bytes);
    });
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let out = tx.clone();
    std::thread::spawn(move || {
        let _ = out.send((true, drain(stdout, MAX_ADAPTER_BYTES + 1)));
    });
    std::thread::spawn(move || {
        let _ = tx.send((false, drain(stderr, 8192)));
    });
    let start = Instant::now();
    let status = loop {
        if let Ok(Some(status)) = child.try_wait() {
            break Some(status);
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let deadline = Instant::now() + Duration::from_secs(1);
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    for _ in 0..2 {
        let (is_out, bytes) = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| internal("launch adapter timed out"))?;
        if is_out {
            stdout = bytes;
        } else {
            stderr = bytes;
        }
    }
    let status = status.ok_or_else(|| internal("launch adapter timed out"))?;
    Ok((status, stdout, stderr))
}
