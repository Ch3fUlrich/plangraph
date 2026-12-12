//! Persist the carrier for the shadow quota source.
use super::{Env, Result};
use crate::feeder::quota::{identity, remaining_for, shadow_rows};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Instant,
};

/// Time after which the quota source reports an absent refresh.
pub(super) const MAX_AGE_SECONDS: u64 = 600;
const SNAPSHOT_MAX_AGE_SECONDS: i64 = 10_800;

/// Update the role's quota file using the same snapshot source as the quota readout.
pub(super) fn refresh(path: &Path, env: &Env, repo: &Path, now: i64, end: Instant) -> Result<()> {
    write_levels(path, &shadow_rows(env, repo, end)?, now)
}

/// Publish fresh provider levels atomically. An unavailable snapshot leaves the prior file to age.
fn write_levels(path: &Path, rows: &Value, now: i64) -> Result<()> {
    let providers: BTreeSet<_> = rows
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| identity(row).map(|(provider, _)| provider))
        .collect();
    let levels: BTreeMap<_, _> = providers
        .into_iter()
        .filter_map(|provider| {
            remaining_for(rows, provider, now, SNAPSHOT_MAX_AGE_SECONDS)
                .map(|level| (provider, level))
        })
        .collect();
    if levels.is_empty() {
        return Err("no fresh provider quota observations".into());
    }
    let bytes = serde_json::to_vec(&json!({"remaining_percent": levels}))
        .map_err(|_| "cannot encode quota status")?;
    pg_worker_core::run::record_io::atomic_write_private(path, &bytes)
        .map_err(|_| "cannot write quota status".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_provider_observation_emits_a_quota_event() {
        let dir = tempfile::tempdir().unwrap();
        let config = super::super::fixture(dir.path());
        let rows = |agy_level| {
            json!([
                {"provider":"agy:a","window_key":"day","created_at":1000,"remaining_percentage":agy_level},
                {"provider":"codex:b","window_key":"day","created_at":1000,"remaining_percentage":78}
            ])
        };
        write_levels(&config.quota, &rows(32), 1000).unwrap();
        let (cursor, first, _) = super::super::local::quota(&config, Value::Null).unwrap();
        assert_eq!(
            first[0].data["remaining_percent"],
            json!({"agy":32.0,"codex":78.0})
        );
        write_levels(&config.quota, &rows(0), 1000).unwrap();
        let (_, changed, _) = super::super::local::quota(&config, cursor.clone()).unwrap();
        assert_eq!(changed[0].data["remaining_percent"]["agy"], 0.0);
        assert!(write_levels(&config.quota, &rows(70), 100_000).is_err());
        let (_, retained, _) = super::super::local::quota(&config, cursor).unwrap();
        assert_eq!(retained[0].data["remaining_percent"]["agy"], 0.0);
    }
}
