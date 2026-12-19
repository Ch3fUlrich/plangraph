//! Observe rollout prerequisites and describe the effects that require a live cycle.
use super::{atomic, cycle_lock, git, health_checks, redact, restore, BuildRelease, Cycle};
use std::{
    fmt::Display,
    fs,
    fs::File,
    path::{Path, PathBuf},
};

impl Cycle<'_> {
    /// In preview mode inspect lock availability without creating state or holding the lock.
    pub(super) fn lock(&self, dir: &Path, name: &str) -> Result<(bool, Option<File>), String> {
        let path = dir.join(name);
        if self.dry_run {
            if dir.try_exists().map_err(|error| error.to_string())? && !dir.is_dir() {
                return Err(format!("{} is not a directory", dir.display()));
            }
            let available = atomic::lock_available(&path).map_err(|error| error.to_string())?;
            self.trace(
                "CHECK lock",
                format!("{} available = {available}", path.display()),
            );
            if available {
                self.trace(
                    "PLAN lock",
                    format!("ensure {} and acquire {name}", dir.display()),
                );
            }
            return Ok((available, None));
        }
        fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        let file = cycle_lock(&path)?;
        Ok((file.is_some(), file))
    }

    /// Print the result of an observation or a deferred effect in a preview.
    pub(super) fn trace(&self, step: &str, detail: impl Display) {
        if self.dry_run {
            println!("DRY-RUN {step} {detail}");
        }
    }

    /// Report the post-activation work without updating registered checkouts.
    pub(super) fn preview_finish(&self) {
        if !self.config.checkout_mirrors.is_empty() || !self.config.checkout_search_dirs.is_empty()
        {
            self.trace(
                "PLAN checkout-mirrors",
                "advance clean registered checkouts and report drift",
            );
        }
        self.trace(
            "PLAN freshness",
            format!("verify HEAD and refreshed origin/main match {}", self.sha),
        );
        self.trace("PLAN clear-findings", &self.config.host);
    }

    /// Verify the release source and show the activation steps with their concrete inputs.
    pub(super) fn preview_install(
        &self,
        base: &str,
        pending: &Path,
        bin: &Path,
        source: Option<&BuildRelease<'_>>,
        receipt: &Path,
        prior_good: bool,
    ) -> Result<(), String> {
        let config = self.config;
        let mut hook_install = "install candidate hooks before advancing the checkout".to_owned();
        let install = if let Some(source) = source {
            self.trace(
                "OK build-host-release",
                format!(
                    "verified release {} from {} with checksums for {:?}",
                    source.receipt.activated_head(),
                    source.bin.display(),
                    source.receipt.binaries.keys().collect::<Vec<_>>()
                ),
            );
            if super::super::claude_hooks::needs_local_build(
                &config.repo,
                &self.sha,
                self.home,
                source,
            )
            .map_err(|error| error.to_string())?
            {
                let (cargo, target) = self.local_build_target("hook build")?;
                hook_install = format!(
                    "build candidate hooks with {} and target {} before advancing the checkout",
                    cargo.display(),
                    target.display()
                );
            }
            format!("copy verified binaries to {}", bin.display())
        } else {
            self.trace(
                "OK build-host-release",
                "no matching release; select local Cargo fallback",
            );
            let (cargo, target) = self.local_build_target("local fallback")?;
            self.trace("OK cargo-target", target.display());
            format!(
                "use {} and target {}; resolve marked binaries from candidate Cargo metadata and install to {} (Keeper backup = {})",
                cargo.display(), target.display(), bin.display(), config.with_keeper_backup
            )
        };
        self.trace(
            "PLAN snapshot",
            format!(
                "save {base}, release stamp, installed binaries and configured units to {}",
                pending.display()
            ),
        );
        self.trace("PLAN install-hooks", hook_install);
        self.trace(
            "PLAN advance",
            format!(
                "git merge --ff-only {} in {}",
                self.sha,
                config.repo.display()
            ),
        );
        self.trace("PLAN install", install);
        self.trace(
            "PLAN projections",
            "refresh generated host registry projections if configured",
        );
        if !config.units.is_empty() {
            self.trace(
                "PLAN install-units",
                format!(
                    "copy {:?} from deploy/systemd to {} and run systemctl --user daemon-reload",
                    config.units,
                    restore::unit_dir(self.home).display()
                ),
            );
        }
        self.trace(
            "PLAN readback",
            format!(
                "verify {} checkout, stamp and installed binary checksums",
                self.sha
            ),
        );
        self.trace(
            "PLAN binary-health",
            format!("probe candidate binaries in {}", bin.display()),
        );
        self.trace(
            "PLAN keeper-whoami",
            format!(
                "{} in {}",
                redact::redact(&format!("{:?}", config.whoami)),
                config.repo.display()
            ),
        );
        let route = health_checks::research_route(&config.spawn);
        self.trace(
            "PLAN dry-run-spawn",
            format!(
                "{} in {}",
                redact::redact(&format!("{:?}", route.as_ref().unwrap_or(&config.spawn))),
                config.repo.display()
            ),
        );
        self.trace(
            "PLAN failed-units-after",
            "compare systemctl --user list-units --state=failed with baseline",
        );
        self.trace(
            "PLAN publish-receipt",
            format!("write {} to {}", self.sha, receipt.display()),
        );
        self.trace(
            "PLAN finish",
            format!("remove {} and the snapshot copies", pending.display()),
        );
        self.preview_finish();
        self.trace(
            "PLAN rollback on failure",
            format!(
                "restore from {} and record a finding for {}",
                pending.display(),
                config.host
            ),
        );
        if prior_good {
            self.trace(
                "PLAN record failed health cycle",
                format!(
                    "write {}.pending on the first cycle and fence and request a revert in {} on the second",
                    self.sha, config.github_repo,
                ),
            );
        }
        Ok(())
    }

    /// Preflight the Cargo executable and pinned target used by a local build.
    fn local_build_target(&self, purpose: &str) -> Result<(PathBuf, PathBuf), String> {
        let cargo = super::super::cargo_path(self.home, std::env::var_os("PATH").as_deref());
        if !super::super::is_executable(&cargo) {
            return Err(format!(
                "{purpose} Cargo is unavailable at {}",
                cargo.display()
            ));
        }
        let (_, target) =
            super::super::build_target(&self.config.repo).map_err(|error| error.to_string())?;
        Ok((cargo, target))
    }
}

/// Read the remote tip without updating the checkout's tracking ref or object store.
pub(super) fn remote_tip(repo: &Path) -> Result<String, String> {
    let reference = "refs/heads/main";
    let result = git(repo, &["ls-remote", "--exit-code", "origin", reference])
        .map_err(|error| error.to_string())?;
    // Git also advertises refs whose names end in the requested pattern.
    let mut exact = result
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(sha, name)| (name == reference).then_some(sha));
    match (exact.next(), exact.next()) {
        (Some(sha), None) if super::super::object_id(sha) => Ok(sha.to_owned()),
        _ => Err("origin/main has no full revision".into()),
    }
}
