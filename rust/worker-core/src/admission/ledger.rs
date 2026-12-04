//! Commit a placement reservation under the existing fleet lockfile primitive.
use super::{decide, reading::MAX_AGE_S, Choice, Request, Reservation};
use crate::{
    lockfile,
    run::record_io::{atomic_write_private, ensure_private_dir},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io, path::Path};

#[derive(Deserialize, Serialize)]
struct Committed {
    reservation: Reservation,
    reason: String,
    free_mb: Option<u64>,
}

/// Look up or reserve one request while holding the placement ledger lock.
/// A queued choice leaves no reservation. The caller owns launch and release evidence.
pub fn reserve(state: &Path, run_id: &str, mut request: Request) -> io::Result<Choice> {
    if !crate::run::record::valid_run_id(run_id) {
        return Err(io::Error::other("invalid placement run id"));
    }
    ensure_private_dir(state)?;
    let _lock = lockfile::try_lock(&state.join("admission.lock"))
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "placement ledger busy"))?;
    let path = state.join("admission-ledger.json");
    let mut entries: BTreeMap<String, Committed> = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(error),
    };
    if entries
        .values()
        .any(|row| row.reservation.created_at > request.now)
    {
        return Err(io::Error::other("placement ledger clock moved backward"));
    }
    entries.retain(|_, row| request.now - row.reservation.created_at < MAX_AGE_S);
    if let Some(row) = entries.get(run_id) {
        return Ok(Choice {
            host: Some(row.reservation.host.clone()),
            reason: row.reason.clone(),
            free_mb: row.free_mb,
            inputs: BTreeMap::new(),
            refusals: Vec::new(),
            observations: BTreeMap::new(),
            cpu_closed_hosts: request.cpu_closed_hosts,
        });
    }
    request
        .reservations
        .extend(entries.values().map(|row| row.reservation.clone()));
    let choice = decide(&request).map_err(io::Error::other)?;
    if let Some(host) = &choice.host {
        let reading = request
            .hosts
            .iter()
            .find(|reading| &reading.host == host)
            .ok_or_else(|| io::Error::other("placement host has no reading"))?;
        entries.insert(
            run_id.into(),
            Committed {
                reservation: Reservation {
                    host: host.clone(),
                    created_at: request.now,
                    demand: request.demand_on(reading),
                    rss_mb: 0,
                },
                reason: choice.reason.clone(),
                free_mb: choice.free_mb,
            },
        );
        atomic_write_private(&path, &serde_json::to_vec(&entries)?)?;
    }
    Ok(choice)
}
