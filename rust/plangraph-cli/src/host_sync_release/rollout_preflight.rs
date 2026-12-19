//! Gate a candidate revision and choose its activation source.
use super::super::{object_id, refresh_main::fetch_main, ReleaseStamp};
use super::{
    atomic, binary_dir, defer, failed_units, git, markers, preview, readback, receipt,
    receipt_path, restore, state_path, Cycle, Gh,
};
use crate::{land::keeper_schema, oversight::release_gate};
use std::{fs, io, path::Path, process::Command};

impl Cycle<'_> {
    /// Serialize changes to the host and shared release state for the whole cycle.
    pub(super) fn run(&mut self) -> Result<Option<String>, String> {
        self.config.validate()?;
        let config = self.config;
        let repo = &config.repo;
        let state = state_path(self.home);
        self.step = "lock";
        let (local_available, _local) = self.lock(&state, "host-rollout")?;
        if !local_available {
            return defer("another local rollout is running");
        }
        let shared = config.shared_dir();
        self.step = "checkout";
        if git(repo, &["symbolic-ref", "--quiet", "HEAD"]).map_err(|e| e.to_string())?
            != "refs/heads/main"
        {
            return Err("host checkout must be on main".into());
        }
        self.trace("OK checkout", format!("{} is on main", repo.display()));
        let pending = state.join("rollout-restore.json");
        self.recover(&pending, &shared)?;

        self.step = "shared-state";
        let shared = config.shared()?;
        let (fleet_available, _fleet) = self.lock(&shared, "rollout")?;
        if !fleet_available {
            return defer("another fleet rollout is running");
        }
        let mut gh = Gh {
            repo: config.github_repo.clone(),
        };
        if !self.dry_run {
            self.step = "host-profile";
            crate::host_sync::host_profile::observe_rollout(repo, self.home, &config.host);
        }
        self.step = "fetch";
        self.sha = if self.dry_run {
            preview::remote_tip(repo)?
        } else {
            fetch_main(repo).map_err(|e| e.to_string())?
        };
        if !object_id(&self.sha) {
            return Err("origin/main has no full revision".into());
        }
        self.trace("OK fetch precheck", format!("origin main = {}", self.sha));
        self.trace(
            "PLAN fetch",
            format!("update origin/main in {}", repo.display()),
        );
        let prefix = shared.join(&self.sha);
        self.step = "bad-release";
        match fs::read_to_string(prefix.with_extension("bad")) {
            Ok(reason) if reason == markers::SCHEMA_HOLD => {
                return Err("fleet has held this Keeper schema change".into());
            }
            Ok(_) => {
                if self.dry_run {
                    self.trace(
                        "PLAN revert",
                        format!(
                            "reconcile request in {} for {}",
                            config.github_repo, self.sha
                        ),
                    );
                } else {
                    self.request_revert(&shared, &mut gh);
                }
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
        self.trace(
            "OK bad-release",
            format!("{} has no bad or held marker", prefix.display()),
        );
        self.step = "checks";
        if !release_gate(&mut gh, &self.sha)? {
            return defer("required checks are pending");
        }
        self.trace(
            "OK checks",
            format!(
                "{} required checks green on {}",
                config.github_repo, self.sha
            ),
        );
        self.step = "canary";
        if config.host != config.canary && !receipt(&shared, &self.sha, &config.canary)? {
            return defer(&format!(
                "waiting for the canary receipt from {}",
                config.canary
            ));
        }
        self.trace(
            "OK canary",
            if config.host == config.canary {
                format!("{} is the canary", config.host)
            } else {
                format!(
                    "verified {}",
                    receipt_path(&shared, &self.sha, &config.canary).display()
                )
            },
        );
        self.step = "checkout";
        let base = git(repo, &["rev-parse", "HEAD"]).map_err(|e| e.to_string())?;
        if !git(
            repo,
            &[
                "--no-optional-locks",
                "status",
                "--porcelain",
                "--untracked-files=no",
            ],
        )
        .map_err(|e| e.to_string())?
        .is_empty()
        {
            return Err("host checkout has tracked local changes".into());
        }
        self.trace("OK checkout", format!("tracked files clean at {base}"));
        if self.dry_run
            && git(
                repo,
                &["cat-file", "-e", &format!("{}^{{commit}}", self.sha)],
            )
            .is_err()
        {
            return Err(format!("{} is unavailable locally; the live fetch is required before ancestry and schema can be checked", self.sha));
        }
        git(repo, &["merge-base", "--is-ancestor", &base, &self.sha])
            .map_err(|_| "origin/main is not a fast-forward of the host checkout")?;
        self.trace(
            "OK checkout",
            format!("{base} can fast-forward to {}", self.sha),
        );
        self.step = "schema";
        let python = || {
            let mut command = Command::new(if cfg!(windows) { "python" } else { "python3" });
            command.arg("-B");
            command
        };
        let before = keeper_schema::at(repo, &base, &python)?;
        let after = keeper_schema::at(repo, &self.sha, &python)?;
        if before != after {
            let held = prefix.with_extension("held");
            if self.dry_run {
                self.trace("PLAN hold", held.display());
            } else {
                atomic::write(&held, markers::SCHEMA_HOLD.as_bytes()).map_err(|e| e.to_string())?;
            }
            return Err(format!(
                "held release with Keeper schema change {before} to {after}"
            ));
        }
        self.trace(
            "OK schema",
            format!("Keeper schema version {after} unchanged"),
        );
        let bin = binary_dir(self.home);
        let local_receipt = receipt_path(&shared, &self.sha, &config.host);
        self.step = "host-receipts";
        let prior_good = has_good_receipt(&shared, &config.host)?;
        self.trace(
            "OK host-receipts",
            format!("{} prior good receipt = {prior_good}", config.host),
        );
        if base == self.sha && receipt(&shared, &self.sha, &config.host)? {
            self.step = "readback";
            match readback(
                repo,
                &self.sha,
                self.home,
                config.with_keeper_backup,
                !self.dry_run,
            )
            .map_err(|error| error.to_string())
            {
                Ok(release) => {
                    let tree = release["rust_tree"].as_str().unwrap_or_default();
                    self.trace("OK readback", format!("verified local release {tree}"));
                    return self.finish_cycle(&release);
                }
                Err(error) => self.trace(
                    "PLAN invalidate-receipt",
                    format!(
                        "{}: {}",
                        local_receipt.display(),
                        super::redact::redact(&error)
                    ),
                ),
            }
            if !self.dry_run {
                fs::remove_file(&local_receipt).map_err(|error| error.to_string())?;
            }
        }

        self.step = "build-host-release";
        let source = config
            .build_host
            .as_ref()
            .map(|host| host.release(repo, &self.sha, config.with_keeper_backup))
            .transpose()
            .map_err(|error| error.to_string())?
            .flatten();
        // Sample the running system before advancing HEAD or replacing release files.
        self.step = "failed-units-before";
        let failed_before = failed_units(repo)?;
        self.trace(
            "OK failed-units-before",
            format!("systemctl --user list-units --state=failed: {failed_before:?}"),
        );
        if self.dry_run {
            self.step = "install-precheck";
            let release =
                ReleaseStamp::from_revision(repo, &self.sha).map_err(|error| error.to_string())?;
            self.trace(
                "OK release-inputs",
                format!("Rust tree {} at {}", release.rust_tree, release.head),
            );
            self.preview_install(
                &base,
                &pending,
                &bin,
                source.as_ref(),
                &local_receipt,
                prior_good,
            )?;
            return Ok(None);
        }
        self.step = "snapshot";
        let mut snapshot = restore::Snapshot::start(
            &pending,
            config,
            self.home,
            &base,
            &self.sha,
            &local_receipt,
        )?;
        let release = self
            .activate(&mut snapshot, &failed_before, &bin, source)
            .inspect_err(|error| {
                self.fail_install(&snapshot, &shared, &mut gh, error, prior_good)
            })?;
        self.step = "publish-receipt";
        // Clear the failed health cycle before the receipt commits this activation.
        let publish = markers::clear_pending(&shared, &self.sha)
            .map_err(|error| format!("clear pending health failure: {error}"))
            .and_then(|()| {
                atomic::write(&local_receipt, self.sha.as_bytes())
                    .map_err(|error| error.to_string())
            });
        if let Err(error) = publish {
            self.fail_install(&snapshot, &shared, &mut gh, &error, prior_good);
            return Err(error);
        }
        snapshot.finish()?;
        self.finish_cycle(&release)
    }
}

/// Look for a valid receipt from this host, including revisions other than the candidate.
fn has_good_receipt(shared: &Path, host: &str) -> Result<bool, String> {
    let entries = match fs::read_dir(shared) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.to_string()),
    };
    let suffix = format!(".{host}.good");
    for entry in entries {
        let name = entry.map_err(|error| error.to_string())?.file_name();
        let Some(sha) = name
            .to_str()
            .and_then(|name| name.strip_suffix(&suffix))
            .filter(|sha| object_id(sha))
        else {
            continue;
        };
        if receipt(shared, sha, host)? {
            return Ok(true);
        }
    }
    Ok(false)
}
