use super::Alert;
use std::{fs, os::unix::fs::MetadataExt, path::Path};

const MIN_AGE_SECONDS: f64 = 7200.0;

pub(super) fn alerts(proc: &Path) -> Vec<Alert> {
    match scan(proc) {
        Some(alerts) => alerts,
        None => vec!["deleted-cwd-shell unknown=proc".to_owned().into()],
    }
}

fn scan(proc: &Path) -> Option<Vec<Alert>> {
    let uptime: f64 = fs::read_to_string(proc.join("uptime"))
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    // SAFETY: sysconf takes a constant selector and returns the clock frequency.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if hz <= 0 || !uptime.is_finite() || uptime < 0.0 {
        return None;
    }
    let processes = fs::read_dir(proc)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| inspect(&entry.path(), uptime, hz as f64));
    let mut alerts = Vec::new();
    let mut review_processes = 0;
    for process in processes {
        if review_tool(&process.name) {
            review_processes += 1;
        } else {
            alerts.push(process.shell_alert());
        }
    }
    if review_processes > 0 {
        let host = pg_worker_core::cargo_pool::host_name();
        alerts.push(Alert {
            active: format!("deleted-cwd-review-processes host={host}"),
            message: format!("deleted-cwd-review-processes host={host} count={review_processes}"),
            recipient: None,
        });
    }
    alerts.sort_by(|a, b| a.active.cmp(&b.active));
    Some(alerts)
}

struct StaleProcess {
    pid: u32,
    name: String,
    start: u64,
    age: f64,
}

impl StaleProcess {
    /// Preserve the individual episode identity for each stale shell.
    fn shell_alert(self) -> Alert {
        let Self {
            pid,
            name,
            start,
            age,
        } = self;
        Alert {
            active: format!("deleted-cwd-shell pid={pid} start_ticks={start}"),
            message: format!(
                "deleted-cwd-shell pid={pid} shell={name} age_seconds={}",
                age.ceil()
            ),
            recipient: None,
        }
    }
}

/// Observe only a live process with an unlinked cwd and a stable kernel identity.
fn inspect(entry: &Path, uptime: f64, hz: f64) -> Option<StaleProcess> {
    let pid: u32 = entry.file_name()?.to_str()?.parse().ok()?;
    let stat_path = entry.join("stat");
    let stat = fs::read_to_string(&stat_path).ok()?;
    let (name, start) = process_identity(&stat)?;
    let age = uptime - start as f64 / hz;
    // A cwd can have a literal " (deleted)" suffix and still be linked.
    if age <= MIN_AGE_SECONDS || fs::metadata(entry.join("cwd")).ok()?.nlink() != 0 {
        return None;
    }
    if process_identity(&fs::read_to_string(stat_path).ok()?)? != (name, start) {
        return None;
    }
    Some(StaleProcess {
        pid,
        name: name.into(),
        start,
        age,
    })
}

/// Linux limits the command name in stat to 15 characters.
fn review_tool(name: &str) -> bool {
    matches!(
        name,
        "codex" | "codex-linux-san" | "cargo" | "pytest" | "py.test"
    )
}

/// Read the command name and start time for shell and review-tool processes.
fn process_identity(stat: &str) -> Option<(&str, u64)> {
    let (command, fields) = stat.rsplit_once(')')?;
    let (_, name) = command.split_once('(')?;
    if !matches!(
        name,
        "bash" | "sh" | "dash" | "zsh" | "ksh" | "ash" | "fish"
    ) && !review_tool(name)
    {
        return None;
    }
    let mut fields = fields.split_whitespace();
    if matches!(fields.next()?, "Z" | "X" | "x") {
        return None;
    }
    Some((name, fields.nth(18)?.parse().ok()?))
}
