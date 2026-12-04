//! A full host-suite receipt is separate from the affected-check lane receipt.
use super::{full_oid, object_id};
use crate::git::git_bytes;
use crate::{hosts::HostRegistry, worktree};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const VERSION: u32 = 1;
const MAX_BYTES: u64 = 64 * 1024;
/// Environment variable naming the host registry; the registry is never a caller argument.
pub const REGISTRY_ENV: &str = "PG_LANDING_HOSTS";
/// Tracked policy at the stamped head: the suites a full host run must cover.
pub const POLICY_PATH: &str = "configuration/full-host-suites.json";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Full,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    RegisteredHost,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Suite {
    id: String,
    cases: u64,
    exit: i32,
}

/// Receipt metadata returned after the full evidence has been checked.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FullStamp {
    #[serde(rename = "kind")]
    _kind: Kind,
    #[serde(rename = "source")]
    _source: Source,
    version: u32,
    pub head: String,
    pub tree: String,
    pub host: String,
    pub run_id: String,
    pub job_id: String,
    exit: i32,
    required_suites: Vec<String>,
    suites: Vec<Suite>,
    pub finished_at: i64,
    pub expires_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    required_suites: Vec<String>,
}

/// Required suite IDs from the tracked policy file at `head`; the caller supplies none.
pub fn policy_suites(repo: &Path, head: &str) -> Result<Vec<String>, String> {
    if !full_oid(head) {
        return Err("policy lookup requires a full head object ID".into());
    }
    // Resolve the policy from the same commit object used to validate the receipt's tree.
    let bytes = git_bytes(
        repo,
        &[
            "--no-replace-objects",
            "show",
            &format!("{head}:{POLICY_PATH}"),
        ],
    )
    .map_err(|error| format!("{POLICY_PATH} at {head}: {error}"))?;
    let policy: Policy = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{POLICY_PATH} at {head}: {error}"))?;
    suite_set(policy.required_suites.iter().map(String::as_str))?;
    Ok(policy.required_suites)
}

/// Independently trusted facts from the host admission and receipt delivery.
/// The expected digest must come from that delivery, not from the input file.
/// Required suites are never an input: they come from the tracked policy at the head.
pub struct Expected<'a> {
    pub repo_id: &'a str,
    pub head: &'a str,
    pub host: &'a str,
    pub run_id: &'a str,
    pub job_id: &'a str,
    pub sha256: &'a str,
    /// Current Unix time in seconds.
    pub now: i64,
}

fn stamp_path(repo: &Path, head: &str) -> Result<PathBuf, String> {
    worktree::fast_check_stamp(repo, head)
        .map(|path| path.with_extension("full.json"))
        .map_err(|error| error.to_string())
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    let read = || -> std::io::Result<_> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(path)?;
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::other("expected a regular file"));
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(std::io::Error::other("receipt exceeds 64 KiB"));
        }
        Ok(bytes)
    };
    read().map_err(|error| format!("{}: {error}", path.display()))
}

fn suite_set<'a>(ids: impl IntoIterator<Item = &'a str>) -> Result<BTreeSet<&'a str>, String> {
    let mut set = BTreeSet::new();
    for id in ids {
        if id.is_empty()
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.-/:".contains(&byte))
            || !set.insert(id)
        {
            return Err(format!("invalid or repeated required suite ID {id:?}"));
        }
    }
    if set.is_empty() {
        return Err("required suites cannot be empty".into());
    }
    Ok(set)
}

fn check_suites(stamp: &FullStamp, expected: &[&str]) -> Result<(), String> {
    let expected = suite_set(expected.iter().copied())?;
    if suite_set(stamp.required_suites.iter().map(String::as_str))? != expected {
        return Err("receipt required suites differ from the tracked suite policy".into());
    }
    let mut seen = BTreeSet::new();
    for suite in &stamp.suites {
        let id = suite.id.as_str();
        if !expected.contains(id) || !seen.insert(id) {
            return Err(format!("unexpected or repeated suite evidence for {id:?}"));
        }
        if suite.exit != 0 {
            return Err(format!("suite {id} failed with exit {}", suite.exit));
        }
        if suite.cases == 0 {
            return Err(format!("suite {id} reported zero cases"));
        }
    }
    if seen != expected {
        let missing: Vec<_> = expected.difference(&seen).copied().collect();
        return Err(format!("missing suite evidence for {}", missing.join(", ")));
    }
    Ok(())
}

fn validate(
    repo: &Path,
    registry: &HostRegistry,
    expected: &Expected<'_>,
    bytes: &[u8],
) -> Result<FullStamp, String> {
    if !format!("{:x}", Sha256::digest(bytes)).eq_ignore_ascii_case(expected.sha256) {
        return Err("full host-suite receipt SHA256 mismatch".into());
    }
    let stamp: FullStamp = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    if stamp.version != VERSION {
        return Err(format!(
            "unsupported full host-suite version {}",
            stamp.version
        ));
    }
    if !full_oid(expected.head)
        || stamp.head != expected.head
        || object_id(repo, &format!("{}^{{commit}}", expected.head))? != expected.head
        || object_id(repo, &format!("{}^{{tree}}", expected.head))? != stamp.tree
    {
        return Err(format!(
            "full host-suite receipt head/tree differs from {}",
            expected.head
        ));
    }
    if stamp.host != expected.host
        || stamp.run_id != expected.run_id
        || stamp.job_id != expected.job_id
        || stamp.run_id.trim().is_empty()
        || stamp.job_id.trim().is_empty()
    {
        return Err("full host-suite receipt host/run/job differs from admission".into());
    }
    if !registry.resolve(expected.host).is_some_and(|host| {
        host.id == expected.host && !host.inventory_only() && host.repo(expected.repo_id).is_some()
    }) {
        return Err(format!(
            "host {} is not registered for {}",
            expected.host, expected.repo_id
        ));
    }
    if stamp.finished_at <= 0 || stamp.finished_at > expected.now {
        return Err("invalid finished_at for full host-suite receipt".into());
    }
    if stamp
        .expires_at
        .is_some_and(|expires| expires <= expected.now)
    {
        return Err("full host-suite receipt is past expires_at".into());
    }
    if stamp.exit != 0 {
        return Err(format!(
            "full host-suite run failed with exit {}",
            stamp.exit
        ));
    }
    let required = policy_suites(repo, expected.head)?;
    let required: Vec<&str> = required.iter().map(String::as_str).collect();
    check_suites(&stamp, &required)?;
    Ok(stamp)
}

/// Validate a trusted runner report and atomically publish its original bytes.
pub fn publish(
    repo: &Path,
    registry: &HostRegistry,
    expected: &Expected<'_>,
    report_path: &Path,
) -> Result<PathBuf, String> {
    let path = stamp_path(repo, expected.head)?;
    let bytes = read(report_path)?;
    validate(repo, registry, expected, &bytes)?;
    let _lock = worktree::mutation_lock(repo).map_err(|error| error.to_string())?;
    let state = path
        .parent()
        .ok_or("full host-suite stamp directory missing")?;
    fs::create_dir_all(state).map_err(|error| error.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(state).map_err(|error| error.to_string())?;
    file.write_all(&bytes).map_err(|error| error.to_string())?;
    file.as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    file.persist(&path).map_err(|error| error.to_string())?;
    Ok(path)
}

/// Require the full host-suite receipt for the admitted head and runner job.
pub fn verify(
    repo: &Path,
    registry: &HostRegistry,
    expected: &Expected<'_>,
) -> Result<FullStamp, String> {
    let path = stamp_path(repo, expected.head)?;
    validate(repo, registry, expected, &read(&path)?)
}
