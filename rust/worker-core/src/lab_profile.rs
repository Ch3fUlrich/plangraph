//! Host-owned lab settings shared by the Rust router, launcher and site CLI.
use serde::Deserialize;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Lab {
    pub enabled: bool,
    pub public_repos: Vec<PathBuf>,
    pub deny_paths: Vec<PathBuf>,
    pub jail_bin: Option<PathBuf>,
    pub heldout_gate: Option<PathBuf>,
    pub writer_home: Option<PathBuf>,
}

#[derive(Default, Deserialize)]
struct Site {
    #[serde(default)]
    lab: Lab,
}

impl Lab {
    /// Load the operator's site lab section. An absent file uses the normal profile.
    pub fn load() -> Result<Self, String> {
        let file = std::env::var_os("PLANGRAPH_SITE_CONFIG")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(|home| PathBuf::from(home).join(".config/plangraph/site.toml"))
            });
        match file.map(std::fs::read_to_string).transpose() {
            Ok(Some(text)) => {
                let config: Site = toml::from_str(&text).map_err(|_| "invalid lab site config")?;
                config.lab.validate()?;
                Ok(config.lab)
            }
            Ok(None) => Ok(Self::default()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("cannot read lab site config: {}", e.kind())),
        }
    }

    /// Load the lab section for a run that may not use the lab: a broken section is reported on
    /// stderr and reads as the normal profile, so it never refuses an unrelated spawn.
    pub fn load_or_warn() -> Self {
        Self::load().unwrap_or_else(|error| {
            eprintln!("warning: {error}; continuing without the lab profile");
            Self::default()
        })
    }

    /// Require canonicalizable absolute public roots and repository-relative deny prefixes.
    pub fn validate(&self) -> Result<(), String> {
        if self
            .writer_home
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err("lab writer_home must be absolute".into());
        }
        if self.public_repos.iter().any(|path| !path.is_absolute())
            || self.deny_paths.iter().any(|path| {
                path.as_os_str().is_empty()
                    || path
                        .components()
                        .any(|part| !matches!(part, Component::Normal(_)))
            })
        {
            return Err("lab public_repos must be absolute and deny_paths must be repository-relative prefixes".into());
        }
        Ok(())
    }

    /// Resolve the worker's Landlock helper or fail closed before running a lab writer.
    pub fn jail(&self) -> Result<PathBuf, String> {
        if !cfg!(target_os = "linux") {
            return Err("lab writer requires Linux Landlock".into());
        }
        self.jail_bin
            .as_deref()
            .filter(|bin| bin.is_absolute())
            .and_then(|bin| bin.canonicalize().ok())
            .filter(|bin| bin.is_file())
            .ok_or_else(|| "lab profile requires an absolute jail_bin".into())
    }

    /// Apply the private repository policy unless an operator name resolves to this exact root.
    pub fn private(&self, repo: Option<&Path>) -> bool {
        self.enabled
            && !repo
                .and_then(|path| path.canonicalize().ok())
                .is_some_and(|repo| {
                    self.public_repos
                        .iter()
                        .any(|public| public.canonicalize().is_ok_and(|root| root == repo))
                })
    }

    /// Match a path by components so a denied directory does not match a sibling.
    pub fn denies(&self, path: &Path) -> bool {
        self.enabled
            && self
                .deny_paths
                .iter()
                .any(|prefix| path.starts_with(prefix))
    }
}
