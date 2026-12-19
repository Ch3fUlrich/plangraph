//! Check when the reader last installed its signed Keeper snapshot.

use plangraph_cli::site::config::{expand, Resume};
use serde::Deserialize;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Deserialize)]
struct ReaderConfig {
    snapshot: Option<String>,
}

/// Find the snapshot path relative to the reader config, with home expansion.
fn snapshot_path(config_path: &Path) -> Result<PathBuf, String> {
    let config_path =
        fs::canonicalize(config_path).map_err(|err| format!("reader config: {err}"))?;
    let bytes = fs::read(&config_path).map_err(|err| format!("reader config: {err}"))?;
    let config: ReaderConfig =
        serde_json::from_slice(&bytes).map_err(|_| "invalid reader config".to_string())?;
    let snapshot = config
        .snapshot
        .as_deref()
        .filter(|value| !value.is_empty())
        .unwrap_or("plan.snapshot.json");
    let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let base = config_path.parent().ok_or("reader config has no parent")?;
    Ok(base.join(expand(&home, snapshot)))
}

/// Refuse a missing copy or a copy whose last successful installation is too old.
fn check(config_path: &Path) -> Result<(), String> {
    let path = snapshot_path(config_path)?;
    let metadata =
        fs::symlink_metadata(path).map_err(|err| format!("snapshot unavailable: {err}"))?;
    if !metadata.is_file() {
        return Err("snapshot is not a regular file".into());
    }
    let age = metadata
        .modified()
        .map_err(|err| format!("snapshot modification time: {err}"))?
        .elapsed()
        .map_err(|_| "snapshot modification time is in the future")?;
    let limit = Duration::from_secs(Resume::default().stale_minutes as u64 * 60);
    if age > limit {
        return Err(format!(
            "stale age_seconds={} limit_seconds={}",
            age.as_secs(),
            limit.as_secs()
        ));
    }
    Ok(())
}

/// Print a single alert reason when a failed pull leaves an unusable or stale local copy.
pub(crate) fn run(args: &[String]) -> i32 {
    let [config] = args else {
        eprintln!("usage: plangraph snapshot-health READER_CONFIG");
        return 2;
    };
    match check(Path::new(config)) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("snapshot-health: {err}");
            1
        }
    }
}
