//! Merge local run records and current fleet observations for CLI and MCP ps.
use crate::{
    records,
    run_owner_client::{self, View},
};
use pg_worker_core::run::review_signal::is_origin_copy;
use serde_json::Value;
use std::{collections::BTreeSet, path::Path};

/// List each visible run once, retaining quarantined mirrors and host diagnostics.
pub(crate) fn list(state: &Path, local: bool, active: bool) -> Vec<Value> {
    let owners = if local {
        View::default()
    } else {
        View::refresh(state, run_owner_client::QUERY_BUDGET)
    };
    let records = records::list_runs(state);
    if local {
        return records
            .into_iter()
            .filter(|row| !active || !run_owner_client::settled(row))
            .collect();
    }
    let local_ids: BTreeSet<_> = records
        .iter()
        .filter_map(|row| row["run_id"].as_str().map(str::to_owned))
        .collect();
    let mut rows: Vec<_> = records
        .into_iter()
        .filter_map(|record| {
            let mirror = is_origin_copy(&record);
            let row = owners.project(record);
            (!(active || mirror) || !run_owner_client::settled(&row)).then_some(row)
        })
        .chain(owners.fleet().into_iter().filter(|row| {
            row["run_id"]
                .as_str()
                .is_none_or(|id| !local_ids.contains(id))
        }))
        .collect();
    rows.sort_by(|a, b| {
        b["started"]
            .as_f64()
            .unwrap_or_default()
            .total_cmp(&a["started"].as_f64().unwrap_or_default())
    });
    rows
}
/// Run a local MCP fixture with an empty per-process fleet inventory.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn ran_with_empty_inventory() -> bool {
    const MARKER: &str = "PG_TEST_EMPTY_PS_INVENTORY";
    if std::env::var_os(MARKER).is_some() {
        return false;
    }
    let config = tempfile::tempdir().unwrap();
    let thread = std::thread::current();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", thread.name().unwrap(), "--nocapture"])
        .env("XDG_CONFIG_HOME", config.path())
        .env(MARKER, "1")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    true
}
