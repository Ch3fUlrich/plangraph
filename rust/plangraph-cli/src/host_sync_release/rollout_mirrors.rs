//! Advance source checkouts after the host has activated the approved main revision.
use super::super::refresh_main::{fetch_main_with, verify_current};
use super::{health_checks, Cycle};
use pg_worker_core::lane_repo;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Checkout {
    root: PathBuf,
    git: Option<PathBuf>,
}

pub(super) type Checkouts = BTreeMap<String, Checkout>;

const MAIN: &str = "refs/remotes/origin/main";

impl Checkout {
    /// Invoke the client that owns this checkout, including native Git from WSL.
    fn git(&self, args: &[&str]) -> Result<String, String> {
        let program = self
            .git
            .as_deref()
            .map(Path::as_os_str)
            .unwrap_or(OsStr::new("git"));
        health_checks::command(&self.root, program, args).map(|text| text.trim().to_owned())
    }

    /// Read the named checkout's head, tracking tip and distance from the target tip.
    fn drift(&self, revision: &str) -> Result<(String, String, u64), String> {
        if !self.git(&["rev-parse", "--show-prefix"])?.is_empty() {
            return Err("configured path is inside a checkout".into());
        }
        let head = self.git(&["rev-parse", "HEAD"])?;
        let tip = self.git(&["rev-parse", "--verify", MAIN])?;
        let behind = self
            .git(&["rev-list", "--count", &format!("{head}..{revision}")])
            .map_err(|_| {
                format!("cannot measure checkout at {head} against {revision}, tracking tip {tip}")
            })?
            .parse()
            .map_err(|_| "Git returned an invalid drift count")?;
        Ok((head, tip, behind))
    }
}

/// Validate names and executable paths before the rollout can change a checkout.
pub(super) fn validate(
    checkouts: &Checkouts,
    primary: &Path,
    safe_name: impl Fn(&str) -> bool,
) -> Result<(), String> {
    if checkouts.is_empty() {
        return Ok(());
    }
    let primary = primary
        .canonicalize()
        .map_err(|error| format!("primary checkout: {error}"))?;
    let mut roots = std::collections::BTreeSet::from([primary]);
    for (name, checkout) in checkouts {
        if !safe_name(name)
            || !checkout.root.is_absolute()
            || checkout.git.as_ref().is_some_and(|git| !git.is_absolute())
        {
            return Err("checkout_mirrors need safe names, separate absolute roots and absolute Git executables".into());
        }
        let root = checkout
            .root
            .canonicalize()
            .map_err(|error| format!("checkout mirror {name}: {error}"))?;
        if !roots.insert(root) {
            return Err(format!(
                "checkout mirror {name}: duplicate canonical checkout root"
            ));
        }
    }
    Ok(())
}

/// Sync each mirror independently and verify the primary before reporting a current cycle.
pub(super) fn sync(cycle: &mut Cycle<'_>) -> Result<(), String> {
    cycle.step = "checkout-mirrors";
    let revision = &cycle.sha;
    let mut failures = Vec::new();
    if let Err(error) = discover(cycle) {
        failures.push(format!("checkout discovery: {error}"));
    }
    for (name, checkout) in &cycle.config.checkout_mirrors {
        match advance(checkout, revision) {
            Ok(behind) => {
                let status = if behind == 0 { "current" } else { "advanced" };
                println!("CHECKOUT {name} {status} behind={behind} head={revision}");
            }
            Err(error) => failures.push(format!("{name}: {error}")),
        }
    }
    if !failures.is_empty() {
        return Err(failures.join(" | "));
    }
    cycle.step = "freshness";
    verify_current(&cycle.config.repo, revision).map_err(|error| error.to_string())
}

/// Verify mirror heads using local Git metadata, without fetching or editing the checkout.
pub(super) fn verify(checkouts: &Checkouts, revision: &str) -> Result<(), String> {
    let mut failures = Vec::new();
    for (name, checkout) in checkouts {
        match checkout.drift(revision) {
            Ok((head, tip, behind)) if head != revision || tip != revision => {
                failures.push(format!(
                    "{name}: head={head} origin/main={tip} expected={revision} behind={behind}"
                ));
            }
            Err(error) => failures.push(format!("{name}: {error}")),
            _ => {}
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join(" | "))
    }
}

/// Fast-forward clean main to the approved revision only if the mirror tracks that revision.
fn advance(checkout: &Checkout, revision: &str) -> Result<u64, String> {
    let git = |args: &[&str]| checkout.git(args);
    if !git(&["rev-parse", "--show-prefix"])?.is_empty() {
        return Err("configured path is inside a checkout".into());
    }
    fetch_main_with(|args| git(args).map_err(io::Error::other))
        .map_err(|error| error.to_string())?;
    let (head, tip, behind) = checkout.drift(revision)?;
    if tip != revision {
        return Err(format!(
            "origin/main is {tip}, expected {revision}, behind={behind}"
        ));
    }
    let branch = git(&["rev-parse", "--abbrev-ref", "HEAD"])?;
    if branch == "HEAD" {
        return Err(format!("detached HEAD at {head}, behind={behind}"));
    }
    if branch != "main" {
        return Err(format!(
            "checkout on {branch} at {head} must be on main, behind={behind}"
        ));
    }
    git(&["merge-base", "--is-ancestor", &head, revision]).map_err(|_| {
        format!("checkout at {head} cannot fast-forward to {revision}, behind={behind}")
    })?;
    if !git(&["status", "--porcelain", "--untracked-files=normal"])?.is_empty() {
        return Err(format!(
            "tracked local changes or untracked files at {head}, behind={behind}"
        ));
    }
    if behind != 0 {
        git(&["merge", "--ff-only", "--no-autostash", revision])?;
    }
    if git(&["rev-parse", "HEAD"])? != revision || git(&["rev-parse", MAIN])? != revision {
        return Err(format!(
            "checkout or origin/main moved while syncing {revision}"
        ));
    }
    Ok(behind)
}

/// Report each unlisted checkout once from the directories explicitly selected for discovery.
fn discover(cycle: &Cycle<'_>) -> Result<(), String> {
    let config = cycle.config;
    let roots: BTreeSet<_> = config
        .checkout_mirrors
        .values()
        .filter_map(|checkout| checkout.root.parent())
        .chain(config.checkout_search_dirs.iter().map(PathBuf::as_path))
        .collect();
    if roots.is_empty() {
        return Ok(());
    }
    let origin = super::git(&config.repo, &["remote", "get-url", "origin"])
        .map_err(|error| error.to_string())?;
    let origin = lane_repo::parse(&origin).ok_or("primary checkout has an invalid origin")?;
    let mut known: BTreeSet<_> = config
        .checkout_mirrors
        .values()
        .map(|checkout| &checkout.root)
        .chain(std::iter::once(&config.repo))
        .filter_map(|root| root.canonicalize().ok())
        .collect();
    for root in roots {
        let git = config
            .checkout_mirrors
            .values()
            .find(|checkout| checkout.root.starts_with(root) && checkout.git.is_some())
            .and_then(|checkout| checkout.git.clone());
        for entry in fs::read_dir(root).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            if !entry.path().join(".git").exists() {
                continue;
            }
            let root = entry
                .path()
                .canonicalize()
                .map_err(|error| error.to_string())?;
            if !known.insert(root.clone()) {
                continue;
            }
            let checkout = Checkout {
                root,
                git: git.clone(),
            };
            if checkout
                .git(&["remote", "get-url", "origin"])
                .ok()
                .and_then(|url| lane_repo::parse(&url))
                .as_ref()
                == Some(&origin)
            {
                report_unlisted(cycle, &checkout)?;
            }
        }
    }
    Ok(())
}

/// Claim the report atomically so repeated timer runs do not repeat the advisory.
fn report_unlisted(cycle: &Cycle<'_>, checkout: &Checkout) -> Result<(), String> {
    let directory = super::super::state_path(cycle.home).join("unlisted-checkouts");
    fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let id = format!(
        "{:x}",
        Sha256::digest(checkout.root.as_os_str().as_encoded_bytes())
    );
    match fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(directory.join(id))
    {
        Ok(_) => {
            let drift = checkout.drift(&cycle.sha).map_or_else(
                |reason| format!("drift unknown ({reason})"),
                |(head, _, behind)| format!("head={head} behind={behind}"),
            );
            println!("CHECKOUT unregistered {:?} {drift}", checkout.root);
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

/// Compare filesystem identities for the primary and all explicitly registered mirrors.
#[test]
fn rejects_alternate_paths_to_the_same_mirror_root() {
    let temp = tempfile::tempdir().unwrap();
    let primary = temp.path().join("primary");
    let mirror = temp.path().join("mirror");
    std::fs::create_dir(&primary).unwrap();
    std::fs::create_dir(&mirror).unwrap();
    let alias = primary.join("../primary");
    let make_checkout = |root| Checkout { root, git: None };
    let primary_alias = Checkouts::from([("alias".into(), make_checkout(alias))]);
    assert!(validate(&primary_alias, &primary, |_| true).is_err());
    let duplicate = Checkouts::from([
        ("mirror".into(), make_checkout(mirror.clone())),
        ("alias".into(), make_checkout(mirror.join("../mirror"))),
    ]);
    assert!(validate(&duplicate, &primary, |_| true).is_err());
}
