use super::{read_local_record_at, reap, supervisors, valid_item, valid_run_id, Path, Value};

/// Iterate durable run record paths without materializing the run inventory.
pub(crate) fn run_record_paths(state: &Path) -> impl Iterator<Item = std::path::PathBuf> {
    ownership_paths(state)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
}

/// List run record paths while preserving directory and per-entry read errors.
fn ownership_paths(
    state: &Path,
) -> std::io::Result<impl Iterator<Item = std::io::Result<std::path::PathBuf>>> {
    let entries = match std::fs::read_dir(state.join("runs")) {
        Ok(entries) => Some(entries),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    Ok(entries
        .into_iter()
        .flatten()
        .filter_map(|entry| match entry {
            Ok(e) if e.file_name().to_string_lossy().starts_with("run-") => {
                Some(Ok(e.path().join("record.json")))
            }
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        }))
}

/// Settle abandoned local supervisors before the daemon starts taking requests.
pub(crate) fn reconcile_supervisors(state: &Path) {
    for path in record_paths(state) {
        let _ = read_local_record_at(state, &path);
    }
}

/// Sort inventory paths for deterministic reconciliation.
pub(super) fn record_paths(state: &Path) -> Vec<std::path::PathBuf> {
    let mut paths: Vec<_> = run_record_paths(state).collect();
    paths.sort_unstable();
    paths
}

/// Read local records after settling abandoned supervisors for admission and ps.
pub(crate) fn list_runs(state: &Path) -> Vec<Value> {
    listed_runs(state, false, |_| true, |_, _| true).unwrap_or_default()
}

/// Read ownership records for admission, refusing if any run cannot be judged.
pub(crate) fn checked_runs(state: &Path) -> Result<Vec<Value>, String> {
    listed_runs(state, true, |_| true, |_, _| true)
}

/// Count live local writers after reconciling detached supervisors.
pub(crate) fn local_writer_records(state: &Path) -> Vec<Value> {
    listed_runs(
        state,
        false,
        crate::native_writer_policy::live_writer,
        |record, dir| crate::native_writer_policy::live_writer(record) && !reap::dead(record, dir),
    )
    .unwrap_or_default()
}

/// Reconcile and project records, preserving read failures for ownership callers.
fn listed_runs(
    state: &Path,
    strict: bool,
    inspect: impl Fn(&Value) -> bool,
    keep: impl Fn(&Value, &Path) -> bool,
) -> Result<Vec<Value>, String> {
    use pg_spawnd::record_file::{read_json, ReadError};
    let mut paths: Vec<_> = if strict {
        ownership_paths(state)
            .map_err(|_| "runs directory")?
            .collect::<Result<_, _>>()
            .map_err(|_| "runs directory entry")?
    } else {
        run_record_paths(state).collect()
    };
    paths.sort_unstable();
    let mut runs = Vec::new();
    for path in paths {
        let directory = path.parent().expect("path names a run record");
        let id = directory
            .file_name()
            .expect("run directory name")
            .to_string_lossy();
        let raw = match read_json(&path) {
            Ok(row)
                if row["run_id"]
                    .as_str()
                    .is_some_and(|run| !strict || (run == id && valid_run_id(run))) =>
            {
                row
            }
            Ok(row) if strict && valid_run_id(&id) && legacy_non_batch(&row) => continue,
            Err(ReadError::Missing) => continue,
            _ if !strict => continue,
            _ => return Err(id.into_owned()),
        };
        if !inspect(&raw) {
            continue;
        }
        let mut record = supervisors::refresh(state, &path, raw);
        if !keep(&record, directory) {
            continue;
        }
        for (source, dest) in [("parent_session", "parent_session"), ("item", "item_key")] {
            if (dest == "item_key" && record[dest].is_null())
                || (dest != "item_key" && record.get(dest).is_none())
            {
                if let Some(value) = record["completion"].get(source).cloned() {
                    if dest != "item_key" || value.as_str().is_some_and(valid_item) {
                        record[dest] = value;
                    }
                }
            }
        }
        if directory.join("parent.delivered").exists() {
            record["_completion_acknowledged"] = true.into();
        }
        runs.push(record);
    }
    runs.sort_by(|a, b| {
        b["started"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&a["started"].as_f64().unwrap_or(0.0))
    });
    Ok(runs)
}

/// Terminal and single-item legacy records do not own a native batch.
fn legacy_non_batch(row: &Value) -> bool {
    row["run_id"].is_null()
        && row["run_kind"].is_null()
        && pg_worker_core::run_finished(row).is_ok_and(|finished| {
            finished
                || (row["item_keys"].is_null() && row["item_key"].as_str().is_some_and(valid_item))
        })
}
