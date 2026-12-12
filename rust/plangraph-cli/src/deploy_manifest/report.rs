//! Sample local deployment evidence and report the pinned fleet snapshot.
use super::fleet_view::directory_count;
use super::ledger::{Ledger, Pins, Row};
use super::live::{read_live, HostFacts, Live, UnitProof};
use super::stamp::{git, sha256_bytes, sha256_file, ArtifactRecord, ReleaseReceipt, ReleaseStamp};
use super::systemd::HostSystemctl;
use super::{Manifest, Scope, MANIFEST_PATH};
use crate::host_sync::release::{binary_dir, stamp_path, state_path};
use crate::land::deploy_derive::Index;
use pg_worker_core::hosts::HostRegistry;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

pub(crate) const REPO: &str = "plangraph";

pub(crate) fn is_deploy_repo(repo: &str) -> bool {
    repo.rsplit_once('/')
        .is_some_and(|(_, name)| name.eq_ignore_ascii_case(REPO))
}

struct LocalFacts<'a> {
    home: &'a Path,
    release: &'a ReleaseStamp,
    receipts: Vec<ReleaseReceipt>,
    _lock: Option<File>,
}

impl<'a> LocalFacts<'a> {
    fn new(home: &'a Path, release: &'a ReleaseStamp) -> Self {
        let state = state_path(home);
        let lock = File::open(state.join("release-install.lock"))
            .ok()
            .filter(|file| file.try_lock_shared().is_ok());
        let receipts = [false, true]
            .into_iter()
            .filter_map(|keeper| {
                lock.as_ref()?;
                ReleaseReceipt::load(&stamp_path(&state, keeper), release).ok()
            })
            .collect();
        Self {
            home,
            release,
            receipts,
            _lock: lock,
        }
    }
}

impl HostFacts for LocalFacts<'_> {
    fn read_file(&self, path: &Path) -> Result<Vec<u8>, String> {
        let error = |error| format!("{}: {error}", path.display());
        if !fs::metadata(path).map_err(error)?.is_file() {
            return Err(format!("{} is not a regular file", path.display()));
        }
        fs::read(path).map_err(error)
    }

    fn unit_proof(&self, _: Scope, _: &str) -> Result<Option<UnitProof>, String> {
        // The unit installer owns publication of this proof.
        Ok(None)
    }

    fn home(&self) -> &Path {
        self.home
    }

    fn release_stamp(&self) -> Option<&str> {
        Some(&self.release.digest)
    }

    fn artifact_record(&self, name: &str) -> Option<&ArtifactRecord> {
        let mut choices = self
            .receipts
            .iter()
            .filter_map(|receipt| receipt.binaries.get(name));
        let first = choices.next()?;
        let Some(second) = choices.next().filter(|record| *record != first) else {
            return Some(first);
        };
        // A later install with the other profile can replace the common user artifact.
        let current = self
            .executable_hash(&binary_dir(self.home).join(name))
            .ok()?;
        [first, second]
            .into_iter()
            .find(|record| record.sha256 == current)
    }

    fn executable_hash(&self, path: &Path) -> Result<String, String> {
        if !crate::host_sync::is_executable(path) {
            return Err(format!("{} is missing or not executable", path.display()));
        }
        sha256_file(path)
    }
}

pub(crate) fn config(home: &Path) -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"))
        .join("plangraph")
}

pub(crate) fn ledger_dir(home: &Path) -> PathBuf {
    crate::paths::state(home).join("deploy-ledgers")
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn manifest(repo: &Path, release: &ReleaseStamp) -> Result<Manifest, String> {
    let path = repo.join(MANIFEST_PATH);
    let bytes = fs::read(&path).map_err(|error| format!("{MANIFEST_PATH}: {error}"))?;
    if sha256_bytes(&bytes) != release.manifest_sha256 {
        return Err(format!("{MANIFEST_PATH} differs from committed release"));
    }
    Manifest::parse(std::str::from_utf8(&bytes).map_err(|error| error.to_string())?)
}

fn sample(repo: &Path, home: &Path, config: &Path) -> Result<(Pins, Vec<Row>), String> {
    let release = ReleaseStamp::from_repo(repo).map_err(|error| error.to_string())?;
    let manifest = manifest(repo, &release)?;
    let roles = super::this_host_roles(config)?;
    let deploy_unchanged = || {
        git(
            repo,
            &[
                "status",
                "--porcelain",
                "--untracked-files=no",
                "--",
                "deploy",
            ],
        )
        .is_ok_and(|status| status.is_empty())
    };
    if !deploy_unchanged() {
        return Err("deployment sources differ from committed release".into());
    }
    let facts = LocalFacts::new(home, &release);
    let marked = Index::at(repo, &release.head)?.crates.marked;
    let entries = read_live(&manifest, &marked, repo, &roles, &HostSystemctl, &facts);
    let landed: BTreeMap<_, _> = manifest
        .units_for(&roles)
        .into_iter()
        .filter_map(|entry| {
            let sources: Vec<_> = entry
                .files
                .iter()
                .map(|file| format!("{}/{file}", entry.source_dir()))
                .collect();
            let mut args = vec![
                "log",
                "-1",
                "--first-parent",
                "--format=%ct",
                &release.head,
                "--",
            ];
            args.extend(sources.iter().map(String::as_str));
            let when = git(repo, &args).ok()?.parse::<i64>().ok()?;
            Some((super::live::unit_key(&entry.name), when))
        })
        .collect();
    if !deploy_unchanged() || ReleaseStamp::from_repo(repo).ok().as_ref() != Some(&release) {
        return Err("checkout changed during deployment status observation".into());
    }
    let timestamp = now();
    let rows = entries
        .into_iter()
        .map(|entry| Row {
            landed_at: landed.get(entry.key.as_str()).copied(),
            not_live_since: (entry.state != Live::Live).then_some(timestamp),
            entry,
        })
        .collect();
    Ok((Pins::from(&release), rows))
}

/// Publish one atomic sample for the canonical local registry host.
pub fn status_full(home: &Path) -> Result<Ledger, String> {
    let config = config(home);
    let registry = HostRegistry::load(&config.join("hosts.json"))
        .map_err(|error| format!("hosts.json: {error}"))?;
    let host = registry.self_host();
    let repo = host
        .repo(REPO)
        .ok_or("local host registry has no plangraph checkout")?;
    let directory = ledger_dir(home);
    fs::create_dir_all(&directory).map_err(|error| format!("deploy-ledgers: {error}"))?;
    let path = directory.join(format!("{}.json", host.id));
    let _lock = crate::atomic::lock(&path)
        .map_err(|error| format!("deploy ledger for {}: {error}", host.id))?;
    let mut ledger = Ledger {
        schema: 1,
        host: host.id.clone(),
        written_at: 0,
        pins: None,
        rows: Vec::new(),
        reason: None,
    };
    match sample(Path::new(&repo.root), home, &config) {
        Ok((pins, rows)) => {
            ledger.pins = Some(pins);
            ledger.rows = rows;
        }
        Err(reason) => ledger.reason = Some(reason),
    }
    ledger.written_at = now();
    ledger
        .write(&path)
        .map_err(|error| format!("deploy ledger for {}: {error}", host.id))
}

/// Compute the fleet count for the local deployment checkout, optionally matching a report repo.
pub(crate) fn fleet_count(repo: Option<&str>) -> Option<usize> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let home = Path::new(&home);
    let registry = HostRegistry::load(&config(home).join("hosts.json")).ok()?;
    let checkout = registry.self_host().repo(REPO)?;
    if let Some(repo) = repo {
        let configured = crate::ci_watch::github::repository(&checkout.remote).ok()?;
        if !configured.eq_ignore_ascii_case(repo) {
            return None;
        }
    }
    let pins = Pins::from_repo(Path::new(&checkout.root)).ok()?;
    directory_count(&ledger_dir(home), &registry, REPO, &pins, now())
}

pub fn digest_line() -> String {
    count_line(fleet_count(None))
}

fn count_line(count: Option<usize>) -> String {
    match count {
        Some(count) => format!("deploy-not-live {count}"),
        None => "deploy-not-live unknown".into(),
    }
}

/// `deploy-status` writes this host's ledger and prints its rows; `--json` prints the written
/// ledger as one JSON line instead, which is what the fleet form reads from every host.
pub fn run(home: &Path, args: &[String]) -> i32 {
    let json = match args {
        [] => false,
        [flag] if flag == "--json" => true,
        _ => {
            eprintln!("usage: plangraph deploy-status [--json]");
            return 2;
        }
    };
    match status_full(home) {
        Ok(ledger) if json => match serde_json::to_string(&ledger) {
            Ok(line) => {
                println!("{line}");
                0
            }
            Err(error) => {
                eprintln!("deploy-status: {error}");
                1
            }
        },
        Ok(ledger) => {
            for row in &ledger.rows {
                let age = row
                    .not_live_age(ledger.written_at, ledger.written_at)
                    .map(|seconds| format!(" (not live for {seconds}s)"))
                    .unwrap_or_default();
                println!(
                    "{} {:?} {}{age}",
                    row.entry.key, row.entry.state, row.entry.reason
                );
            }
            if let Some(reason) = &ledger.reason {
                println!("{} unknown: {reason}", ledger.host);
            }
            println!(
                "{}",
                count_line((ledger.pins.is_some() && ledger.complete()).then(|| {
                    ledger
                        .rows
                        .iter()
                        .filter(|row| row.entry.state != Live::Live)
                        .count()
                }))
            );
            0
        }
        Err(error) => {
            eprintln!("deploy-status: {error}");
            1
        }
    }
}
