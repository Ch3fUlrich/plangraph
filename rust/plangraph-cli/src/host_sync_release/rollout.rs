//! Gate and activate the exact landed release on one host.
use super::refresh_main::{fetch_main, main_tip};
use super::{binary_dir, git, install_with, plan, readback, stamp_path, state_path};
use crate::{
    atomic,
    ci_watch::github::Gh,
    land::keeper_schema,
    oversight::{self, release_gate},
};
use pg_worker_core::redact;
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::Command,
};

#[path = "rollout_health.rs"]
mod health_checks;
#[path = "rollout_restore.rs"]
mod restore;
use health_checks::{binary_health, failed_units, health};
#[path = "rollout_cli.rs"]
mod cli;
#[path = "rollout_revert.rs"]
mod revert;
pub(in crate::host_sync) use cli::run;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    repo: PathBuf,
    shared_state: PathBuf,
    github_repo: String,
    host: String,
    canary: String,
    whoami: Vec<String>,
    spawn: Vec<String>,
    #[serde(default)]
    units: Vec<String>,
    #[serde(default)]
    with_keeper_backup: bool,
}

impl Config {
    /// Require explicit fleet identity, a mounted receipt store, and safe health probes.
    fn validate(&self) -> Result<(), String> {
        if !self.repo.is_absolute() || !self.shared_state.is_absolute() {
            return Err("repo and shared_state must be absolute paths".into());
        }
        let slug_words = self.github_repo.split('/').collect::<Vec<_>>();
        let safe = |word: &str| {
            !word.is_empty()
                && !word.starts_with(['.', '-'])
                && word
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        };
        if !safe(&self.host)
            || !safe(&self.canary)
            || slug_words.len() != 2
            || !slug_words.iter().all(|word| safe(word))
        {
            return Err("invalid host, canary or GitHub repository identifier".into());
        }
        if self.whoami.first().is_none_or(String::is_empty)
            || !self.whoami.iter().any(|arg| arg == "whoami")
            || self.spawn.first().is_none_or(String::is_empty)
            || !self.spawn.iter().any(|arg| arg == "--dry-run")
        {
            return Err("health argv must include keeper whoami and spawn --dry-run".into());
        }
        if self.units.iter().any(|unit| {
            !safe(unit)
                || unit.contains("keeper")
                || !unit.ends_with(".service") && !unit.ends_with(".timer")
        }) {
            return Err("rollout units must be release services or timers outside Keeper".into());
        }
        Ok(())
    }
}

struct Cycle<'a> {
    config: &'a Config,
    home: &'a Path,
    sha: String,
    step: &'static str,
}

impl Cycle<'_> {
    /// Serialize changes to the host and shared release state for the whole cycle.
    fn run(&mut self) -> Result<Option<String>, String> {
        self.config.validate()?;
        let config = self.config;
        let repo = &config.repo;
        let state = state_path(self.home);
        fs::create_dir_all(&state).map_err(|e| e.to_string())?;
        self.step = "lock";
        let Some(_local) = cycle_lock(&state.join("host-rollout"))? else {
            return defer("another local rollout is running");
        };
        let mut gh = Gh {
            repo: config.github_repo.clone(),
        };
        let shared = config
            .shared_state
            .join(config.github_repo.replace('/', "~"));
        self.step = "shared-state";
        if !config.shared_state.is_dir() {
            return Err("the configured shared_state directory is unavailable".into());
        }
        fs::create_dir_all(&shared).map_err(|e| e.to_string())?;
        let Some(_fleet) = cycle_lock(&shared.join("rollout"))? else {
            return defer("another fleet rollout is running");
        };

        self.step = "checkout";
        if git(repo, &["symbolic-ref", "--quiet", "HEAD"]).map_err(|e| e.to_string())?
            != "refs/heads/main"
        {
            return Err("host checkout must be on main".into());
        }
        let pending = state.join("rollout-restore.json");
        self.recover(&pending, &shared)?;
        self.step = "fetch";
        self.sha = fetch_main(repo).map_err(|e| e.to_string())?;
        if !super::object_id(&self.sha) {
            return Err("origin/main has no full revision".into());
        }
        let prefix = shared.join(&self.sha);
        self.step = "bad-release";
        match fs::read_to_string(prefix.with_extension("bad")) {
            Ok(reason) if reason == "held for Keeper schema change" => {
                return Err("fleet has held this Keeper schema change".into());
            }
            Ok(_) => {
                self.request_revert(&shared, &mut gh);
                return Err("fleet has marked this release bad".into());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        if prefix
            .with_extension("held")
            .try_exists()
            .map_err(|e| e.to_string())?
        {
            return Err("fleet has held this Keeper schema change".into());
        }
        self.step = "checks";
        if !release_gate(&mut gh, &self.sha)? {
            return defer("required checks are pending");
        }
        self.step = "canary";
        if config.host != config.canary && !receipt(&shared, &self.sha, &config.canary)? {
            return defer(&format!(
                "waiting for the canary receipt from {}",
                config.canary
            ));
        }
        self.step = "checkout";
        let base = git(repo, &["rev-parse", "HEAD"]).map_err(|e| e.to_string())?;
        if !git(repo, &["status", "--porcelain", "--untracked-files=no"])
            .map_err(|e| e.to_string())?
            .is_empty()
        {
            return Err("host checkout has tracked local changes".into());
        }
        git(repo, &["merge-base", "--is-ancestor", &base, &self.sha])
            .map_err(|_| "origin/main is not a fast-forward of the host checkout")?;
        self.step = "schema";
        let python = || Command::new(if cfg!(windows) { "python" } else { "python3" });
        let before = keeper_schema::at(repo, &base, &python)?;
        let after = keeper_schema::at(repo, &self.sha, &python)?;
        if before != after {
            atomic::write(
                &prefix.with_extension("held"),
                b"held for Keeper schema change",
            )
            .map_err(|e| e.to_string())?;
            return Err(format!(
                "held release with Keeper schema change {before} to {after}"
            ));
        }
        let bin = binary_dir(self.home);
        let local_receipt = receipt_path(&shared, &self.sha, &config.host);
        if base == self.sha && receipt(&shared, &self.sha, &config.host)? {
            self.step = "readback";
            if let Ok(release) = readback(repo, &self.sha, self.home, config.with_keeper_backup)
                .map_err(|error| error.to_string())
                .and_then(|value| tree(&value))
            {
                return Ok(Some(self.finish_cycle(release)));
            }
            fs::remove_file(&local_receipt).map_err(|error| error.to_string())?;
        }

        self.step = "failed-units-before";
        let failed_before = failed_units(repo)?;
        self.step = "snapshot";
        let mut snapshot = restore::Snapshot::start(&pending, config, self.home, &base, &self.sha)?;
        let release = self
            .activate(&mut snapshot, &failed_before, &bin)
            .inspect_err(|error| self.fail_install(&snapshot, &shared, &mut gh, error))?;
        self.step = "publish-receipt";
        if let Err(error) = atomic::write(&local_receipt, self.sha.as_bytes()) {
            let error = error.to_string();
            self.fail_install(&snapshot, &shared, &mut gh, &error);
            return Err(error);
        }
        snapshot.finish()?;
        Ok(Some(self.finish_cycle(release)))
    }

    /// Report a moved tracking ref without condemning an activation that passed health.
    fn finish_cycle(&self, release: String) -> String {
        if main_tip(&self.config.repo).as_deref().ok() != Some(self.sha.as_str()) {
            println!("host-sync: origin/main changed or became unavailable after activation");
        }
        if let Err(error) = oversight::release_recovered(self.home, &self.config.host) {
            eprintln!("FAIL host-sync inbox: {error}");
        }
        release
    }

    /// Apply the release using the established installer and check what the unit will run.
    fn activate(
        &mut self,
        snapshot: &mut restore::Snapshot,
        failed_before: &BTreeSet<String>,
        bin: &Path,
    ) -> Result<String, String> {
        let config = self.config;
        let repo = &config.repo;
        self.step = "advance";
        git(repo, &["merge", "--ff-only", &self.sha]).map_err(|e| e.to_string())?;
        if git(repo, &["rev-parse", "HEAD"]).map_err(|e| e.to_string())? != self.sha {
            return Err("checkout HEAD differs from the release".into());
        }
        self.step = "install";
        let mut names = Vec::new();
        install_with(
            repo,
            self.home,
            config.with_keeper_backup,
            plan::plan,
            |binaries| {
                snapshot
                    .capture_binaries(bin, &binaries)
                    .map_err(io::Error::other)?;
                names = binaries;
                Ok(())
            },
        )
        .map_err(|e| e.to_string())?;
        self.step = "install-units";
        snapshot.install_units(config, self.home)?;
        self.step = "readback";
        let release = readback(repo, &self.sha, self.home, config.with_keeper_backup)
            .map_err(|e| e.to_string())?;
        self.step = "binary-health";
        binary_health(repo, bin, &names)?;
        self.step = "keeper-whoami";
        health(repo, &config.whoami)?;
        self.step = "dry-run-spawn";
        health(repo, &config.spawn)?;
        self.step = "failed-units-after";
        let failed = failed_units(repo)?;
        let newly_failed = failed
            .difference(failed_before)
            .cloned()
            .collect::<Vec<_>>();
        if !newly_failed.is_empty() {
            self.step = "newly-failed-units";
            return Err(format!("units newly failed: {}", newly_failed.join(", ")));
        }
        tree(&release)
    }

    /// Restore a cycle that never published its receipt before evaluating another release.
    fn recover(&mut self, pending: &Path, shared: &Path) -> Result<(), String> {
        self.step = "recovery";
        let Some(snapshot) = restore::Snapshot::load(pending)? else {
            return Ok(());
        };
        self.sha = snapshot.sha().into();
        if receipt(shared, &self.sha, &self.config.host)? {
            return snapshot.finish();
        }
        let error = "previous rollout stopped before publishing a receipt";
        self.restore(&snapshot, error);
        Err(error.into())
    }

    /// Fence a release only after a failed health probe.
    fn fail_install(&self, snapshot: &restore::Snapshot, shared: &Path, gh: &mut Gh, error: &str) {
        let mut fenced = false;
        if matches!(
            self.step,
            "binary-health" | "keeper-whoami" | "dry-run-spawn" | "newly-failed-units"
        ) {
            let bad = shared.join(format!("{}.bad", self.sha));
            match atomic::write(&bad, redact::redact(error).as_bytes()) {
                Ok(()) => fenced = true,
                Err(error) => self.finding("mark-bad", &error.to_string()),
            }
        }
        self.restore(snapshot, error);
        if fenced {
            self.request_revert(shared, gh);
        }
    }

    /// Reconcile the revert request before leaving an already-fenced release.
    fn request_revert(&self, shared: &Path, gh: &mut Gh) {
        let requested = shared.join(format!("{}.revert-requested", self.sha));
        if let Err(error) = revert::request_once(gh, &self.sha, &requested) {
            self.finding("revert", &error);
        }
    }

    /// Restore the previous installation and retire its local journal after success.
    fn restore(&self, snapshot: &restore::Snapshot, error: &str) {
        let restored = snapshot.restore(self.config, self.home);
        self.finding(
            "rollback",
            &match &restored {
                Ok(()) => format!("restored previous release after {error}"),
                Err(error) => format!("restore failed: {error}"),
            },
        );
        if restored.is_ok() {
            if let Err(error) = snapshot.finish() {
                self.finding("restore-cleanup", &error);
            }
        }
    }

    /// Deliver one finding per host, revision and failed step.
    fn finding(&self, step: &str, error: &str) {
        let error = redact::redact(error);
        eprintln!(
            "FAIL host-sync {} {} {step}: {error}",
            self.config.host, self.sha
        );
        if let Err(error) =
            oversight::release_failure(self.home, &self.config.host, &self.sha, step, &error)
        {
            eprintln!("FAIL host-sync inbox: {error}");
        }
    }
}

/// Distinguish an occupied lock from an unavailable rollout store.
fn cycle_lock(path: &Path) -> Result<Option<File>, String> {
    match atomic::try_lock(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// Report a quiet deferral to the timer without opening an inbox finding.
fn defer(reason: &str) -> Result<Option<String>, String> {
    println!("DEFER host-sync: {reason}");
    Ok(None)
}

/// Read the Rust tree from the verified release receipt.
fn tree(release: &serde_json::Value) -> Result<String, String> {
    release["rust_tree"]
        .as_str()
        .map(str::to_owned)
        .ok_or("release has no Rust tree".into())
}

/// Isolate the per-host receipt for a verified revision.
fn receipt_path(shared: &Path, sha: &str, host: &str) -> PathBuf {
    shared.join(format!("{sha}.{host}.good"))
}

/// Verify the canary or local host published a receipt for this exact revision.
fn receipt(shared: &Path, sha: &str, host: &str) -> Result<bool, String> {
    match fs::read_to_string(receipt_path(shared, sha, host)) {
        Ok(value) => Ok(value == sha),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.to_string()),
    }
}
