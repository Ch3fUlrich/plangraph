//! Classify one revision-pinned ledger per expected host.
use super::ledger::{Ledger, Pins};
use super::live::Live;
use pg_worker_core::hosts::{HostEntry, HostRegistry};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub const LEDGER_MAX_AGE_SECONDS: i64 = 3600;

/// A deployment host of `repo_id`: it holds the checkout and is not an inventory-only entry.
pub(crate) fn deploy_host(host: &HostEntry, repo_id: &str) -> bool {
    !host.inventory_only() && host.repo(repo_id).is_some()
}

/// A ledger written at `written_at` is fresh at `now` when it is at most one hour old.
pub(crate) fn fresh(written_at: i64, now: i64) -> bool {
    written_at > 0
        && now
            .checked_sub(written_at)
            .is_some_and(|age| (0..=LEDGER_MAX_AGE_SECONDS).contains(&age))
}

#[derive(Clone, Copy)]
pub struct Candidate<'a> {
    pub name: &'a str,
    pub ledger: &'a Ledger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Classification {
    Counted,
    Missing,
    Stale,
    Outdated,
}

pub struct HostView<'a> {
    pub host: String,
    pub class: Classification,
    pub candidate: Option<&'a str>,
    pub ledger: Option<&'a Ledger>,
}

pub struct FleetView<'a> {
    pub hosts: Vec<HostView<'a>>,
}

impl FleetView<'_> {
    pub fn not_live(&self) -> Option<usize> {
        self.hosts.iter().try_fold(0, |total, host| {
            if host.class != Classification::Counted {
                return None;
            }
            let ledger = host.ledger?;
            Some(
                total
                    + ledger
                        .rows
                        .iter()
                        .filter(|row| row.entry.state != Live::Live)
                        .count(),
            )
        })
    }
}

/// Select by canonical ID, newest timestamp and then ascending candidate name.
pub fn fleet_view<'a>(
    registry: &HostRegistry,
    repo_id: &str,
    pins: &Pins,
    now: i64,
    candidates: &[Candidate<'a>],
) -> Result<FleetView<'a>, String> {
    registry.validate().map_err(|error| error.to_string())?;
    let expected: BTreeMap<_, _> = registry
        .hosts
        .iter()
        .filter(|host| deploy_host(host, repo_id))
        .map(|host| (host.id.as_str(), host))
        .collect();
    if expected.is_empty() {
        return Err(format!("no registry hosts for {repo_id}"));
    }
    let mut selected: BTreeMap<&str, Candidate<'a>> = BTreeMap::new();
    for candidate in candidates {
        let Some(host) = registry
            .resolve(&candidate.ledger.host)
            .filter(|host| expected.contains_key(host.id.as_str()))
        else {
            continue;
        };
        let rank = |record: &Candidate<'a>| {
            (
                record.ledger.host == host.id,
                record.ledger.written_at.max(0),
                std::cmp::Reverse(record.name),
            )
        };
        let current = selected.entry(&host.id).or_insert(*candidate);
        if rank(candidate) > rank(current) {
            *current = *candidate;
        }
    }
    let hosts = expected
        .into_keys()
        .map(|id| {
            let candidate = selected.get(id);
            let ledger = candidate.map(|candidate| candidate.ledger);
            let class = match ledger {
                None => Classification::Missing,
                Some(ledger) if ledger.pins.as_ref() != Some(pins) || !ledger.complete() => {
                    Classification::Outdated
                }
                Some(ledger) if !fresh(ledger.written_at, now) => Classification::Stale,
                Some(_) => Classification::Counted,
            };
            HostView {
                host: id.into(),
                class,
                candidate: candidate.map(|row| row.name),
                ledger,
            }
        })
        .collect();
    Ok(FleetView { hosts })
}

pub(crate) fn directory_count(
    directory: &Path,
    registry: &HostRegistry,
    repo_id: &str,
    pins: &Pins,
    now: i64,
) -> Option<usize> {
    let records = directory_records(directory, registry, repo_id)?;
    let candidates: Vec<_> = records
        .iter()
        .map(|(name, ledger)| Candidate { name, ledger })
        .collect();
    fleet_view(registry, repo_id, pins, now, &candidates)
        .ok()?
        .not_live()
}

/// Read ledger candidates for the deterministic fleet view.
pub(crate) fn directory_records(
    directory: &Path,
    registry: &HostRegistry,
    repo_id: &str,
) -> Option<Vec<(String, Ledger)>> {
    let mut records = Vec::new();
    for entry in fs::read_dir(directory).ok()? {
        let path = entry.ok()?.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("json") {
            let name = path.file_name()?.to_str()?.to_owned();
            match Ledger::read(&path) {
                Ok(ledger) => records.push((name, ledger)),
                Err(_)
                    if path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .and_then(|id| registry.resolve(id))
                        .is_some_and(|host| deploy_host(host, repo_id)) =>
                {
                    return None
                }
                Err(_) => {}
            }
        }
    }
    Some(records)
}
