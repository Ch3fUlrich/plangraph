//! `gh` as `wait ci` runs it: bounded by the time left, named by its first error line on failure.
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const GH_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const GH_TIMED_OUT: &str = "gh timed out";

/// `gh`, killed after `budget` (at most `GH_TIMEOUT`): a hung `gh` must not outlive the deadline.
pub(crate) fn gh(args: &[String], budget: Duration) -> Result<String, String> {
    let mut command = Command::new("gh");
    command.args(args);
    let (status, text, stderr) = run_limited(&mut command, budget.min(GH_TIMEOUT))?;
    if status.success() {
        Ok(text)
    } else {
        Err(gh_failure(&stderr))
    }
}

/// A failed `gh` named by the first line of its error output (gh lists more detail after it).
pub(super) fn gh_failure(stderr: &str) -> String {
    match stderr.lines().map(str::trim).find(|line| !line.is_empty()) {
        Some(line) => format!(
            "gh request failed: {}",
            line.chars().take(200).collect::<String>()
        ),
        None => "gh request failed".into(),
    }
}

/// How long the process poll may sleep: 50 ms, never more than the time left.
pub(super) fn nap(limit: Duration, elapsed: Duration) -> Duration {
    Duration::from_millis(50).min(limit.saturating_sub(elapsed))
}

/// Read `pipe` to its end on a thread; the receiver gets the text (never awaited past a limit).
fn drain(
    mut pipe: impl Read + Send + 'static,
) -> std::sync::mpsc::Receiver<std::io::Result<String>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = sender.send(pipe.read_to_string(&mut text).map(|_| text));
    });
    receiver
}

/// Run `command` within `limit`, counted from before it is spawned (its startup is part of the
/// budget). The child is killed at the limit; its output is read on a thread and awaited with the
/// same limit, so a descendant that keeps the pipe open cannot hold the caller, and output that
/// arrives after the limit does not count. The error output is returned only for a failed command
/// and only as far as it arrived within the limit.
pub(super) fn run_limited(
    command: &mut Command,
    limit: Duration,
) -> Result<(std::process::ExitStatus, String, String), String> {
    let started = Instant::now();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "cannot execute gh".to_string())?;
    let receiver = drain(child.stdout.take().ok_or("no gh stdout")?);
    let errors = drain(child.stderr.take().ok_or("no gh stderr")?);
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break status,
            None if started.elapsed() >= limit => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(GH_TIMED_OUT.into());
            }
            None => std::thread::sleep(nap(limit, started.elapsed())),
        }
    };
    let text = receiver
        .recv_timeout(limit.saturating_sub(started.elapsed()))
        .map_err(|_| GH_TIMED_OUT.to_string())?
        .map_err(|e| e.to_string())?;
    if started.elapsed() > limit {
        return Err(GH_TIMED_OUT.into());
    }
    let stderr = if status.success() {
        String::new()
    } else {
        errors
            .recv_timeout(limit.saturating_sub(started.elapsed()))
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    };
    Ok((status, text, stderr))
}
