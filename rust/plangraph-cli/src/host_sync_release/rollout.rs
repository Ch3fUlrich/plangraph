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
    ffi::OsString,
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
#[path = "rollout_revert.rs"]
mod revert;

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
    fn run(&mut self) -> Result<String, String> {
        self.config.validate()?;
        let config = self.config;
        let repo = &config.repo;
        let state = state_path(self.home);
        fs::create_dir_all(&state).map_err(|e| e.to_string())?;
        self.step = "lock";
        let _local = atomic::try_lock(&state.join("host-rollout")).map_err(|e| e.to_string())?;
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
        let _fleet = atomic::try_lock(&shared.join("rollout")).map_err(|e| e.to_string())?;

        self.step = "checkout";
        if git(repo, &["symbolic-ref", "--quiet", "HEAD"]).map_err(|e| e.to_string())?
            != "refs/heads/main"
        {
            return Err("host checkout must be on main".into());
        }
        let pending = state.join("rollout-restore.json");
        self.recover(&pending, &shared, &mut gh)?;
        self.step = "fetch";
        self.sha = fetch_main(repo).map_err(|e| e.to_string())?;
        if !super::object_id(&self.sha) {
            return Err("origin/main has no full revision".into());
        }
        let prefix = shared.join(&self.sha);
        self.step = "bad-release";
        if prefix
            .with_extension("bad")
            .try_exists()
            .map_err(|e| e.to_string())?
        {
            return Err("fleet has marked this release bad or held".into());
        }
        self.step = "checks";
        release_gate(&mut gh, &self.sha)?;
        self.step = "canary";
        if config.host != config.canary && !receipt(&shared, &self.sha, &config.canary)? {
            return Err(format!(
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
                &prefix.with_extension("bad"),
                b"held for Keeper schema change",
            )
            .map_err(|e| e.to_string())?;
            return Err(format!(
                "held release with Keeper schema change {before} to {after}"
            ));
        }
        let bin = binary_dir(self.home);
        let installed = || readback(repo, &self.sha, self.home, config.with_keeper_backup);
        if base == self.sha && receipt(&shared, &self.sha, &config.host)? {
            self.step = "readback";
            return self.finish_cycle(tree(&installed().map_err(|e| e.to_string())?)?);
        }

        self.step = "failed-units-before";
        let failed_before = failed_units(repo)?;
        self.step = "snapshot";
        let mut snapshot = restore::Snapshot::start(&pending, config, self.home, &base, &self.sha)?;
        let release = self
            .activate(&mut snapshot, &failed_before, &bin)
            .inspect_err(|error| self.fail_install(&snapshot, &shared, &mut gh, error))?;
        self.step = "publish-receipt";
        if let Err(error) = atomic::write(
            &receipt_path(&shared, &self.sha, &config.host),
            self.sha.as_bytes(),
        ) {
            let error = error.to_string();
            self.fail_install(&snapshot, &shared, &mut gh, &error);
            return Err(error);
        }
        snapshot.finish()?;
        self.finish_cycle(release)
    }

    /// Report a moved tracking ref without condemning an activation that passed health.
    fn finish_cycle(&mut self, release: String) -> Result<String, String> {
        self.step = "tip-readback";
        if main_tip(&self.config.repo).map_err(|e| e.to_string())? != self.sha {
            return Err("origin/main advanced during release install".into());
        }
        Ok(release)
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
            return Err(format!("units newly failed: {}", newly_failed.join(", ")));
        }
        tree(&release)
    }

    /// Restore a cycle that never published its receipt before evaluating another release.
    fn recover(&mut self, pending: &Path, shared: &Path, gh: &mut Gh) -> Result<(), String> {
        self.step = "recovery";
        let Some(snapshot) = restore::Snapshot::load(pending)? else {
            return Ok(());
        };
        self.sha = snapshot.sha().into();
        if receipt(shared, &self.sha, &self.config.host)? {
            return snapshot.finish();
        }
        let error = "previous rollout stopped before publishing a receipt";
        self.fail_install(&snapshot, shared, gh, error);
        Err(error.into())
    }

    /// Deny the bad revision before restoring it, and reserve at most one revert request.
    fn fail_install(&self, snapshot: &restore::Snapshot, shared: &Path, gh: &mut Gh, error: &str) {
        let bad = shared.join(format!("{}.bad", self.sha));
        let denied = atomic::write(&bad, redact::redact(error).as_bytes());
        if let Err(error) = &denied {
            self.finding("mark-bad", &error.to_string());
        }
        let restored = snapshot.restore(self.config, self.home);
        self.finding(
            "rollback",
            &match &restored {
                Ok(()) => format!("restored previous release after {error}"),
                Err(error) => format!("restore failed: {error}"),
            },
        );
        if denied.is_ok() {
            let requested = shared.join(format!("{}.revert-requested", self.sha));
            if let Err(error) = revert::request_once(gh, &self.sha, &requested) {
                self.finding("revert", &error);
            }
            if restored.is_ok() {
                if let Err(error) = snapshot.finish() {
                    self.finding("restore-cleanup", &error);
                }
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

/// Run one timer cycle with the local rollout policy or an explicit fixture config.
pub(in crate::host_sync) fn run(args: &[OsString]) -> i32 {
    let env = super::Env::from_process();
    let Some(home) = env.home else {
        eprintln!("FAIL host-sync configuration: HOME is not set");
        return 2;
    };
    let path = match args {
        [] => env
            .xdg_config_home
            .unwrap_or_else(|| home.join(".config"))
            .join("plangraph/host-sync.json"),
        [path] => PathBuf::from(path),
        _ => {
            eprintln!("usage: host-sync run [CONFIG]");
            return 2;
        }
    };
    let config =
        File::open(path).and_then(|file| serde_json::from_reader(file).map_err(io::Error::other));
    let config = match config {
        Ok(config) => config,
        Err(error) => {
            let error = error.to_string();
            eprintln!("FAIL host-sync configuration: {error}");
            if let Err(error) = oversight::release_failure(
                &home,
                env.host_name.as_deref().unwrap_or("local"),
                "unknown",
                "configuration",
                &error,
            ) {
                eprintln!("FAIL host-sync inbox: {error}");
            }
            return 1;
        }
    };
    let mut cycle = Cycle {
        config: &config,
        home: &home,
        sha: "unknown".into(),
        step: "configuration",
    };
    match cycle.run() {
        Ok(release) => {
            println!("at {} installed {release}", cycle.sha);
            0
        }
        Err(error) => {
            cycle.finding(cycle.step, &error);
            1
        }
    }
}
