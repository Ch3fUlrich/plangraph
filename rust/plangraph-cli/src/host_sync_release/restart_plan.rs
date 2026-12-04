//! Plan from a verified installation and an owner-supplied process snapshot.
use super::{readback, Env};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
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
}

#[derive(Serialize)]
struct PlanRow {
    #[serde(flatten)]
    process: Process,
    action: &'static str,
}

pub(super) fn modified_ms(stamp: &File) -> io::Result<u64> {
    let modified = stamp
        .metadata()?
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    u64::try_from(modified.as_millis()).map_err(io::Error::other)
}

fn plan(repo: &Path, head: &str, inventory: &Path, home: &Path, keeper: bool) -> io::Result<Value> {
    let repo = repo.canonicalize()?;
    let receipt = readback(&repo, head, home, keeper)?;
    let installed_at_ms = receipt["installed_at_ms"]
        .as_u64()
        .ok_or_else(|| io::Error::other("release readback has no install marker time"))?;
    let processes: Vec<Process> = serde_json::from_reader(File::open(inventory)?)?;
    let mut pids = BTreeSet::new();
    let mut rows = Vec::with_capacity(processes.len());
    for process in processes {
        if process.pid == 0 || !pids.insert(process.pid) || process.started_at_ms == 0 {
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
        rows.push(PlanRow { process, action });
    }
    Ok(json!({
        "head": head,
        "installed_at_ms": installed_at_ms,
        "processes": rows,
    }))
}

pub(in crate::host_sync) fn run(args: &[OsString]) -> i32 {
    let (repo, head, inventory, keeper) = match args {
        [repo, head, inventory] => (repo, head, inventory, false),
        [repo, head, inventory, flag] if flag == "--with-keeper-backup" => {
            (repo, head, inventory, true)
        }
        _ => {
            eprintln!("usage: host-sync --plan-release-restart REPO HEAD INVENTORY [--with-keeper-backup]");
            return 2;
        }
    };
    let result = Env::from_process()
        .home
        .zip(head.to_str())
        .ok_or_else(|| io::Error::other("HOME and a full checkout commit ID are required"))
        .and_then(|(home, head)| plan(Path::new(repo), head, Path::new(inventory), &home, keeper));
    match result {
        Ok(plan) => {
            println!("{plan}");
            0
        }
        Err(error) => {
            eprintln!("FAIL release restart plan: {error}");
            1
        }
    }
}
