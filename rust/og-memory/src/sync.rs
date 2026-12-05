//! Scheduled scan of Claude memory directories through the same verified import
//! path. Off by default: a run does nothing until `enabled` exists in the state
//! directory (`og-memory sync-enable`; `og-memory sync-disable` is the rollback).
//!
//! State files (all in the state directory, never next to the memory files):
//! `lock` (one runner), `checkpoint.json` (input -> verified hash; advances only
//! after a verified or duplicate outcome), `blocked.json` (retained-blocked inputs
//! with reason and attempts), `pending.json` (first time each unsaved input was
//! seen, for lag), `status.json` (last run) and `last-manifest.json`.
use crate::{
    claude_dir::{memory_dirs, memory_files},
    import::{import_dir, Entry, Status},
    io::{Memory, Transport},
    manifest::{write_json_atomic, Manifest, ProjectReport},
    memory_file::content_hash,
    Capabilities,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

pub const ENABLED: &str = "enabled";
pub const PROJECT_MAP: &str = "project-map.json";
/// Content refusals are retried this many times per unchanged file, then only
/// reported; transport failures are retried on every run.
pub const MAX_ATTEMPTS: u32 = 3;

pub struct Config {
    pub root: PathBuf,
    pub state: PathBuf,
    pub actor: String,
    pub home: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedInput {
    pub hash: String,
    pub reason: String,
    pub attempts: u32,
    pub project: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub checkpoint: BTreeMap<String, String>,
    pub blocked: BTreeMap<String, BlockedInput>,
    pub pending: BTreeMap<String, u64>,
}

#[derive(Debug)]
pub enum Outcome {
    Disabled,
    Busy,
    Ran {
        manifest: Manifest,
        lag_seconds: u64,
    },
}

fn read_json<T: Default + for<'de> Deserialize<'de>>(path: &Path) -> io::Result<T> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e),
    }
}

impl State {
    pub fn load(dir: &Path) -> io::Result<Self> {
        Ok(Self {
            checkpoint: read_json(&dir.join("checkpoint.json"))?,
            blocked: read_json(&dir.join("blocked.json"))?,
            pending: read_json(&dir.join("pending.json"))?,
        })
    }
    fn save(&self, dir: &Path) -> io::Result<()> {
        write_json_atomic(&dir.join("checkpoint.json"), &self.checkpoint)?;
        write_json_atomic(&dir.join("blocked.json"), &self.blocked)?;
        write_json_atomic(&dir.join("pending.json"), &self.pending)
    }
    /// Retained-blocked inputs of one project, for recall: (input, reason).
    pub fn retained(&self, project: &str) -> Vec<(String, String)> {
        self.blocked
            .iter()
            .filter(|(_, b)| b.project.as_deref() == Some(project))
            .map(|(k, b)| (k.clone(), b.reason.clone()))
            .collect()
    }
    fn record(
        &mut self,
        key: String,
        hash: String,
        entry: &Entry,
        project: Option<&str>,
        now: u64,
    ) {
        if matches!(entry.status, Status::Verified | Status::Duplicate) {
            self.checkpoint.insert(key.clone(), hash);
            self.blocked.remove(&key);
            self.pending.remove(&key);
            return;
        }
        let attempts = match self.blocked.get(&key) {
            Some(b) if b.hash == hash => b.attempts + 1,
            _ => 1,
        };
        self.blocked.insert(
            key.clone(),
            BlockedInput {
                hash,
                reason: entry.reason.clone().unwrap_or_default(),
                attempts,
                project: project.map(str::to_owned),
            },
        );
        self.pending.entry(key).or_insert(now);
    }
    /// An unresolved project is retried every run (no network is involved), so a
    /// later `project-map.json` entry takes effect without a file change.
    fn exhausted(&self, key: &str, hash: &str) -> bool {
        self.blocked.get(key).is_some_and(|b| {
            b.hash == hash
                && b.attempts >= MAX_ATTEMPTS
                && b.reason != crate::import::UNRESOLVED
                && !Entry::blocked("", b.reason.clone()).transport_failure()
        })
    }
}

pub fn enabled(state: &Path) -> bool {
    state.join(ENABLED).is_file()
}
pub fn set_enabled(state: &Path, on: bool) -> io::Result<()> {
    fs::create_dir_all(state)?;
    let flag = state.join(ENABLED);
    if on {
        fs::write(flag, b"on\n")
    } else {
        match fs::remove_file(flag) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// One scan. Inputs whose hash matches the checkpoint are skipped; the rest go
/// through `import_dir` and update the state per outcome.
pub fn run<T: Transport>(
    m: &mut Memory<T>,
    caps: &Capabilities,
    cfg: &Config,
    now: impl Fn() -> u64,
) -> io::Result<Outcome> {
    if !enabled(&cfg.state) {
        return Ok(Outcome::Disabled);
    }
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cfg.state.join("lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(Outcome::Busy),
        Err(fs::TryLockError::Error(e)) => return Err(e),
    }
    let started = now();
    let mut state = State::load(&cfg.state)?;
    let mut manifest = Manifest::new("sync", &cfg.actor, started);
    // Directories without transcripts cannot name their project; `project-map.json`
    // ({"<Claude project dir>": "<slug>"}) names it explicitly.
    let map: BTreeMap<String, String> = read_json(&cfg.state.join(PROJECT_MAP))?;
    for mut dir in memory_dirs(&cfg.root, &cfg.home)? {
        if let Some(slug) = map.get(&dir.dir_name) {
            dir.project = Some(slug.clone());
        }
        let (files, excluded) = memory_files(&dir.path)?;
        let mut keys = Vec::new();
        let mut changed = Vec::new();
        for (name, bytes) in files {
            let key = format!("{}:{name}", dir.dir_name);
            let hash = content_hash(&bytes);
            if state.checkpoint.get(&key) == Some(&hash) || state.exhausted(&key, &hash) {
                continue;
            }
            keys.push((key, hash));
            changed.push((name, bytes));
        }
        if changed.is_empty() {
            continue;
        }
        let entries = import_dir(Some(&mut *m), caps, &dir, &cfg.actor, &changed, false);
        for ((key, hash), entry) in keys.into_iter().zip(&entries) {
            state.record(key, hash, entry, dir.project.as_deref(), started);
        }
        manifest.projects.push(ProjectReport {
            dir: dir.dir_name.clone(),
            project: dir.project.clone(),
            entries,
            excluded,
        });
    }
    let finished = now();
    manifest.finish(finished);
    state.save(&cfg.state)?;
    let lag_seconds = state
        .pending
        .values()
        .min()
        .map_or(0, |first| finished.saturating_sub(*first));
    let status = serde_json::json!({
        "last_run_unix": finished, "counts": manifest.counts,
        "pending": state.pending.len(), "oldest_pending_age_s": lag_seconds,
    });
    write_json_atomic(&cfg.state.join("status.json"), &status)?;
    write_json_atomic(&cfg.state.join("last-manifest.json"), &manifest)?;
    Ok(Outcome::Ran {
        manifest,
        lag_seconds,
    })
}

#[cfg(test)]
#[path = "sync_tests.rs"]
mod tests;
