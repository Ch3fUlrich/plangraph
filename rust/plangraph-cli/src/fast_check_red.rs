//! Test failures reported by Cargo and pytest.

use std::io::{self, BufRead, BufReader, Write};
use std::process::{Command, ExitStatus, Stdio};

/// The observations from Cargo's streamed libtest output, grouped by test binary.
#[derive(Default)]
pub(super) struct RustFailures {
    pub(super) positive: bool,
    pub(super) groups: Vec<Vec<String>>,
    pending: Vec<String>,
}

impl RustFailures {
    /// Record live libtest results, retaining failure names after each binary finishes.
    pub(super) fn observe(&mut self, line: &str) {
        let line = line.trim();
        if let Some(name) = line
            .strip_prefix("test ")
            .and_then(|line| line.strip_suffix(" ... FAILED"))
        {
            self.pending.push(name.to_owned());
        }
        if let Some(result) = line.strip_prefix("test result: ") {
            if let Some(passed) = result
                .strip_prefix("ok. ")
                .and_then(|value| value.split_once(" passed;"))
            {
                self.positive |= passed.0.parse::<u64>().is_ok_and(|count| count > 0);
            }
            if result.starts_with("FAILED.") {
                self.groups.push(std::mem::take(&mut self.pending));
            }
        }
    }
}

/// Decode Cargo's replay hint to the package and binary kind and name.
pub(super) fn cargo_target(line: &str) -> Option<String> {
    let line = line.trim();
    let line = line
        .strip_prefix("error: test failed, to rerun pass ")
        .unwrap_or(line)
        .trim_start_matches("- ");
    let hint = line.strip_prefix('`')?.strip_suffix('`')?;
    let mut parts = hint.split_whitespace().peekable();
    let mut package = None;
    let mut target = None;
    while let Some(arg) = parts.next() {
        match arg {
            "-p" | "--package" => package = parts.next(),
            "--lib" => target = Some("lib".to_owned()),
            "--test" | "--bin" => target = Some(format!("{}/{}", &arg[2..], parts.next()?)),
            _ => {}
        }
    }
    Some(
        format!("{}/{}", package.unwrap_or(""), target?)
            .trim_start_matches('/')
            .into(),
    )
}

/// Run a pytest step with the caller's environment, forwarding output and retaining failing nodes.
pub(super) fn pytest(command: &mut Command, failures: &mut Vec<String>) -> io::Result<ExitStatus> {
    let mut child = pg_worker_core::stall::spawn_retrying(command.stdout(Stdio::piped()))?;
    let mut stdout = BufReader::new(child.stdout.take().expect("piped pytest stdout"));
    let mut line = Vec::new();
    let mut found = Vec::new();
    while stdout.read_until(b'\n', &mut line)? != 0 {
        let _ = io::stdout().write_all(&line);
        let text = String::from_utf8_lossy(&line);
        let trimmed = text.trim();
        // A timeout has no replay: a second run would meet the same hang without the watchdog.
        let (prefix, node) = if let Some(node) = trimmed.strip_prefix("TIMED OUT: ") {
            ("pytest-timeout", Some(node))
        } else {
            ("pytest", trimmed.strip_prefix("FAILED "))
        };
        if let Some(node) = node {
            let node = node.split_once(" - ").map_or(node, |(node, _)| node);
            if node.contains("::") {
                let row = format!("{prefix} {node}");
                if !found.contains(&row) {
                    found.push(row);
                }
            }
        }
        line.clear();
    }
    let status = child.wait()?;
    if !status.success() {
        failures.extend(found);
    }
    Ok(status)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A timed-out node is recorded under its own prefix, which the replay never accepts.
    #[test]
    fn pytest_timeouts_are_recorded_apart_from_failures() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "printf 'FAILED t.py::a - x\\nTIMED OUT: t.py::b\\n'; exit 1",
        ]);
        let mut failures = Vec::new();
        pytest(&mut command, &mut failures).unwrap();
        assert_eq!(failures, ["pytest t.py::a", "pytest-timeout t.py::b"]);
    }
}
