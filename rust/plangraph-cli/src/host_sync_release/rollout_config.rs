//! Host-local rollout policy and mirror release readback.
use super::mirrors;
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    pub(super) repo: PathBuf,
    pub(super) shared_state: PathBuf,
    pub(super) github_repo: String,
    pub(super) host: String,
    pub(super) canary: String,
    pub(super) whoami: Vec<String>,
    pub(super) spawn: Vec<String>,
    #[serde(default)]
    pub(super) units: Vec<String>,
    #[serde(default)]
    pub(super) with_keeper_backup: bool,
    pub(super) build_host: Option<super::super::rollout_artifacts::BuildHost>,
    #[serde(default)]
    pub(super) checkout_mirrors: mirrors::Checkouts,
    #[serde(default)]
    pub(super) checkout_search_dirs: Vec<PathBuf>,
}

impl Config {
    /// Locate this repository's receipts in the shared rollout store.
    pub(super) fn shared_dir(&self) -> PathBuf {
        self.shared_state.join(self.github_repo.replace('/', "~"))
    }

    /// Require explicit fleet identity, a mounted receipt store, and safe health probes.
    pub(super) fn validate(&self) -> Result<(), String> {
        if !self.repo.is_absolute() || !self.shared_state.is_absolute() {
            return Err("repo and shared_state must be absolute paths".into());
        }
        if self
            .build_host
            .as_ref()
            .is_some_and(|host| !host.state_dir.is_absolute() || !host.bin_dir.is_absolute())
        {
            return Err("build_host state_dir and bin_dir must be absolute paths".into());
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
        if self
            .checkout_search_dirs
            .iter()
            .any(|root| !root.is_absolute())
        {
            return Err("checkout_search_dirs need absolute paths".into());
        }
        mirrors::validate(&self.checkout_mirrors, &self.repo, safe)
    }
}

/// Verify registered mirrors only when checking the primary checkout of the local policy.
pub(crate) fn check_mirrors(
    repo: &Path,
    home: &Path,
    xdg_config: Option<&Path>,
) -> std::io::Result<()> {
    let file = match std::fs::File::open(super::cli::policy_path(home, xdg_config)) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let config: Config = serde_json::from_reader(file)?;
    if config.checkout_mirrors.is_empty()
        || (config.repo != repo
            && config.repo.canonicalize().ok().as_deref() != Some(&repo.canonicalize()?))
    {
        return Ok(());
    }
    config.validate().map_err(std::io::Error::other)?;
    mirrors::verify(
        &config.checkout_mirrors,
        &super::super::refresh_main::main_tip(repo)?,
    )
    .map_err(std::io::Error::other)
}
