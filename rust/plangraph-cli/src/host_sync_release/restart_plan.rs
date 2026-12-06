//! Plan from a verified installation and an owner-supplied process snapshot, and apply the
//! plan: an idle process older than the install is restarted through the systemd user unit
//! that owns it; a busy one is drained (listed with its runs, never signalled) and restarted by
//! a later run once its runs have ended.
use super::{readback, Env};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::File,
    io,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Process {
    pid: u32,
    checkout: PathBuf,
    started_at_ms: u64,
    active_runs: Option<Vec<String>>,
    /// The systemd user unit that owns the process; without one a restart is held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unit: Option<String>,
}

#[derive(Serialize)]
struct PlanRow {
    #[serde(flatten)]
    process: Process,
    action: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<String>,
}

/// Restarts one systemd user unit.
trait Restarter {
    fn restart(&mut self, unit: &str) -> Result<(), String>;
}

struct SystemctlUser;

impl Restarter for SystemctlUser {
    fn restart(&mut self, unit: &str) -> Result<(), String> {
        let output = std::process::Command::new("systemctl")
            .args(["--user", "restart", "--", unit])
            .output()
            .map_err(|error| format!("systemctl: {error}"))?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!(
            "systemctl {}: {}",
            output.status,
            stderr.lines().last().unwrap_or("").trim()
        ))
    }
}

fn valid_unit(unit: &str) -> bool {
    !unit.is_empty()
        && !unit.starts_with('-')
        && unit.len() <= 255
        && unit
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"@._:-".contains(&byte))
}

pub(super) fn modified_ms(stamp: &File) -> io::Result<u64> {
    let modified = stamp
        .metadata()?
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    u64::try_from(modified.as_millis()).map_err(io::Error::other)
}

fn plan(
    repo: &Path,
    head: &str,
    inventory: &Path,
    home: &Path,
    keeper: bool,
) -> io::Result<(u64, Vec<PlanRow>)> {
    let repo = repo.canonicalize()?;
    let receipt = readback(&repo, head, home, keeper)?;
    let installed_at_ms = receipt["installed_at_ms"]
        .as_u64()
        .ok_or_else(|| io::Error::other("release readback has no install marker time"))?;
    let processes: Vec<Process> = serde_json::from_reader(File::open(inventory)?)?;
    let mut pids = BTreeSet::new();
    let mut rows = Vec::with_capacity(processes.len());
    for process in processes {
        if process.pid == 0
            || !pids.insert(process.pid)
            || process.started_at_ms == 0
            || process
                .unit
                .as_deref()
                .is_some_and(|unit| !valid_unit(unit))
        {
            return Err(io::Error::other(format!(
                "invalid process identity in release inventory: {}",
                process.pid
            )));
        }
        let action = match process.checkout.canonicalize() {
            Err(_) => "hold_unknown_checkout",
            Ok(_) if !process.checkout.is_absolute() => "hold_unknown_checkout",
            Ok(checkout) if checkout != repo => "refuse_checkout",
            Ok(_) if process.started_at_ms > installed_at_ms => "keep",
            Ok(_) if process.started_at_ms == installed_at_ms => "hold_ambiguous_start",
            Ok(_) => match &process.active_runs {
                None => "hold_unknown_work",
                Some(runs) if runs.is_empty() => "restart",
                Some(_) => "drain",
            },
        };
        rows.push(PlanRow {
            process,
            action,
            result: None,
        });
    }
    Ok((installed_at_ms, rows))
}

/// Restart each unit whose every process is planned for restart, once. A unit that also owns
/// a drained or held process is not restarted, because the restart would stop that process.
/// Returns whether every attempted restart succeeded.
fn apply(rows: &mut [PlanRow], restarter: &mut dyn Restarter) -> bool {
    let mut units: BTreeMap<&str, bool> = BTreeMap::new();
    for row in rows.iter() {
        if let Some(unit) = row.process.unit.as_deref() {
            *units.entry(unit).or_insert(true) &= row.action == "restart";
        }
    }
    let outcomes: BTreeMap<String, Result<(), String>> = units
        .into_iter()
        .filter(|(_, restartable)| *restartable)
        .map(|(unit, _)| (unit.to_owned(), restarter.restart(unit)))
        .collect();
    let mut clean = true;
    for row in rows.iter_mut() {
        row.result = Some(match (row.action, row.process.unit.as_deref()) {
            ("restart", None) => "hold_no_restart_path".into(),
            ("restart", Some(unit)) => match outcomes.get(unit) {
                Some(Ok(())) => "restarted".into(),
                Some(Err(error)) => {
                    clean = false;
                    format!("restart_failed: {error}")
                }
                None => "hold_unit_busy".into(),
            },
            ("drain", _) => "drained".into(),
            (action, _) => action.into(),
        });
    }
    clean
}

fn command(args: &[OsString], verb: &str, restarter: Option<&mut dyn Restarter>) -> i32 {
    let (repo, head, inventory, keeper) = match args {
        [repo, head, inventory] => (repo, head, inventory, false),
        [repo, head, inventory, flag] if flag == "--with-keeper-backup" => {
            (repo, head, inventory, true)
        }
        _ => {
            eprintln!("usage: host-sync {verb} REPO HEAD INVENTORY [--with-keeper-backup]");
            return 2;
        }
    };
    let result = Env::from_process()
        .home
        .zip(head.to_str())
        .ok_or_else(|| io::Error::other("HOME and a full checkout commit ID are required"))
        .and_then(|(home, head)| plan(Path::new(repo), head, Path::new(inventory), &home, keeper));
    let (installed_at_ms, mut rows) = match result {
        Ok(planned) => planned,
        Err(error) => {
            eprintln!("FAIL release restart plan: {error}");
            return 1;
        }
    };
    let clean = restarter.is_none_or(|restarter| apply(&mut rows, restarter));
    println!(
        "{}",
        json!({
            "head": head.to_string_lossy(),
            "installed_at_ms": installed_at_ms,
            "processes": rows,
        })
    );
    i32::from(!clean)
}

/// `--plan-release-restart`: print the plan; changes nothing.
pub(in crate::host_sync) fn run(args: &[OsString]) -> i32 {
    command(args, "--plan-release-restart", None)
}

/// `--apply-release-restart`: restart the units of idle processes older than the install,
/// list drained ones with their runs, and print the plan with each row's result; exits 1 when
/// a restart failed.
pub(in crate::host_sync) fn apply_run(args: &[OsString]) -> i32 {
    command(args, "--apply-release-restart", Some(&mut SystemctlUser))
}
