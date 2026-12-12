use super::platform::Group;
use std::{
    io,
    process::{Command, ExitStatus},
    thread,
    time::{Duration, Instant},
};

/// Run with caller-supplied stdio and reap the child before returning.
pub(crate) fn status_until(command: &mut Command, deadline: Instant) -> io::Result<ExitStatus> {
    status_until_with(command, deadline, Instant::now, thread::sleep)
}

/// Run and reap a child using caller-supplied observations of the deadline.
pub fn status_until_with(
    command: &mut Command,
    deadline: Instant,
    now: impl Fn() -> Instant,
    sleep: impl FnMut(Duration),
) -> io::Result<ExitStatus> {
    wait(
        command,
        || {
            let remaining = deadline.saturating_duration_since(now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "child deadline expired",
                ));
            }
            Ok(remaining.min(Duration::from_millis(5)))
        },
        sleep,
    )
}

/// Preserve the caller's stdio and reap the child group when its owner disappears.
#[cfg(unix)]
pub fn status_with_cancel(
    command: &mut Command,
    cancelled: impl Fn() -> bool,
) -> io::Result<ExitStatus> {
    wait(
        command,
        || {
            if cancelled() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "client disconnected",
                ));
            }
            Ok(Duration::from_millis(50))
        },
        thread::sleep,
    )
}

/// Reap a process group on completion or when the caller stops waiting.
fn wait(
    command: &mut Command,
    delay: impl Fn() -> io::Result<Duration>,
    mut sleep: impl FnMut(Duration),
) -> io::Result<ExitStatus> {
    let _ = delay()?;
    let (group, mut child) = Group::spawn(command)?;
    let result = loop {
        let delay = match delay() {
            Ok(delay) => delay,
            Err(error) => break Err(error),
        };
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => sleep(delay),
            Err(error) => break Err(error),
        }
    };
    group.kill();
    if result.is_err() {
        let _ = child.kill();
        child.wait()?;
    }
    result
}
