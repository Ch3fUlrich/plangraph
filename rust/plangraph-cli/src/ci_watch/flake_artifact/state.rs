use super::{logs, read, save, Evidence, Result, MAX_NEW_LESSONS_PER_SCAN};
use crate::ci_watch::atomic;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Deserialize, Serialize)]
pub(super) struct FirstSighting {
    pub evidence: Evidence,
    delivered: bool,
    #[serde(default)]
    verified_repo: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Ledger {
    pub lessons: BTreeMap<String, FirstSighting>,
    pub archives: BTreeMap<String, ArchiveSightings>,
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct ArchiveSightings {
    pub ids: BTreeSet<u64>,
    pub corroborated: Corroborated,
}
pub(super) type Corroborated = BTreeMap<u64, BTreeSet<String>>;
pub(super) const STATE: &str = "flake-sightings.json";

/// Pending lessons survive a newer run or a lost create response.
pub(in crate::ci_watch) fn deliver(
    dir: &Path,
    repo: &str,
    mut define: impl FnMut(&Evidence) -> Result<bool>,
) -> Result<Vec<String>> {
    let path = dir.join(STATE);
    let _lock = atomic::lock(&dir.join("scan")).map_err(|error| error.to_string())?;
    let mut ledger: Ledger = read(&path)?;
    let mut output = Vec::new();
    let mut changed = false;
    for sighting in ledger
        .lessons
        .values_mut()
        .filter(|sighting| !sighting.delivered && sighting.verified_for(repo))
        .take(MAX_NEW_LESSONS_PER_SCAN)
    {
        match define(&sighting.evidence) {
            Ok(true) => {
                sighting.delivered = true;
                changed = true;
            }
            Ok(false) => (),
            Err(error) => output.push(format!(
                "keeper delivery pending: plangraph:{}: {}",
                sighting.evidence.id,
                logs::scrub(&error)
            )),
        }
    }
    if changed {
        save(&path, &ledger)?;
    }
    Ok(output)
}

impl FirstSighting {
    pub(super) fn new(evidence: Evidence, repo: &str) -> Self {
        Self {
            evidence,
            delivered: false,
            verified_repo: Some(repo.into()),
        }
    }

    pub(super) fn verified_for(&self, repo: &str) -> bool {
        self.verified_repo
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(repo))
    }
}
