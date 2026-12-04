//! The host deployment snapshot shared by status and fleet consumers.
use super::live::{Entry, Live};
use super::stamp::ReleaseStamp;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::{fs, io, path::Path};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pins {
    pub manifest_sha256: String,
    pub release_stamp: String,
}

impl Pins {
    pub fn from_repo(repo: &Path) -> io::Result<Self> {
        ReleaseStamp::from_repo(repo).map(|release| Self::from(&release))
    }
}

impl From<&ReleaseStamp> for Pins {
    fn from(release: &ReleaseStamp) -> Self {
        Self {
            manifest_sha256: release.manifest_sha256.clone(),
            release_stamp: release.digest.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    #[serde(flatten)]
    pub entry: Entry,
    #[serde(default)]
    pub landed_at: Option<i64>,
    #[serde(default)]
    pub not_live_since: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ledger {
    pub schema: u32,
    pub host: String,
    pub written_at: i64,
    #[serde(default)]
    pub pins: Option<Pins>,
    pub rows: Vec<Row>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl Ledger {
    pub(crate) fn read(path: &Path) -> io::Result<Self> {
        let file_type = fs::symlink_metadata(path)?.file_type();
        if !file_type.is_file() {
            return Err(io::Error::other("deploy ledger must be a regular file"));
        }
        Ok(serde_json::from_reader(io::BufReader::new(
            fs::File::open(path)?,
        ))?)
    }

    pub(crate) fn complete(&self) -> bool {
        let mut keys = BTreeSet::new();
        self.schema == 1
            && self.reason.is_none()
            && !self.rows.is_empty()
            && self
                .rows
                .iter()
                .all(|row| !row.entry.key.is_empty() && keys.insert(&row.entry.key))
    }

    pub(crate) fn write(mut self, path: &Path) -> io::Result<Self> {
        if let Ok(previous) = Self::read(path) {
            if previous.host == self.host {
                if previous.written_at > self.written_at {
                    return Err(io::Error::other("a newer host sample already exists"));
                }
                self.keep_pending_since(&previous);
            }
        }
        crate::atomic::write(path, &serde_json::to_vec(&self)?)?;
        Ok(self)
    }

    fn keep_pending_since(&mut self, previous: &Self) {
        if !previous.complete() || previous.pins.is_none() {
            return;
        }
        let pending: BTreeMap<_, _> = previous
            .rows
            .iter()
            .filter(|row| row.entry.state != Live::Live)
            .filter_map(|row| {
                row.not_live_since
                    .filter(|age| (1..=previous.written_at).contains(age))
                    .map(|age| (&row.entry.key, age))
            })
            .collect();
        for row in &mut self.rows {
            if row.entry.state != Live::Live {
                if let Some(since) = pending.get(&row.entry.key) {
                    row.not_live_since = Some(*since);
                }
            }
        }
    }
}
