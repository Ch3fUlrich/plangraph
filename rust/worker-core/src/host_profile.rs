//! One profile per work host in `configuration/hosts/<host>.toml`: its drives with roles, order and
//! selection rule, its traits and its python environment. Placement, the build pool, host
//! readiness and `host-run` read the profile; the unit environment is generated from it.
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// What a drive is used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriveRole {
    Build,
    Worktree,
    Tmp,
    Cache,
}

impl DriveRole {
    pub const ALL: [DriveRole; 4] = [Self::Build, Self::Worktree, Self::Tmp, Self::Cache];

    pub fn name(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Worktree => "worktree",
            Self::Tmp => "tmp",
            Self::Cache => "cache",
        }
    }
}

/// How one role picks among its drives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Selection {
    /// The eligible drive with the most free space.
    #[default]
    MostFree,
    /// The eligible drives in turn, one per pick.
    RoundRobin,
    /// The first eligible drive in `order`.
    Ordered,
    /// Always the first drive in `order`; it is refused rather than replaced when it lacks room.
    Pinned,
}

impl Selection {
    pub fn name(self) -> &'static str {
        match self {
            Self::MostFree => "most-free",
            Self::RoundRobin => "round-robin",
            Self::Ordered => "ordered",
            Self::Pinned => "pinned",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Drive {
    /// Absolute mount path; `~/` and `$HOME/` stand for the home directory of the host.
    pub path: String,
    pub roles: Vec<DriveRole>,
    /// Position in the host's drive order; unique within the profile.
    pub order: u32,
    #[serde(default)]
    pub min_free_gb: u64,
}

/// What the host is, for placement beside its free CPU, RAM and disk.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Traits {
    pub arch: Option<String>,
    pub cpus: Option<u32>,
    pub ram_gb: Option<u32>,
    #[serde(default)]
    pub gpu: bool,
    /// Link class, e.g. `fast` or `slow`.
    pub net: Option<String>,
    #[serde(default)]
    pub low_power: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostProfile {
    pub host: String,
    /// Directory of the python environment the test tools live in (`bin/python` inside).
    pub python_env: Option<String>,
    /// Configured writer cap, independent of the hardware.
    pub max_writers: Option<u32>,
    /// Fleet limit, taking precedence over the legacy profile key.
    pub writer_places: Option<u32>,
    /// Projects admitted against their own limit rather than the fleet limit.
    #[serde(default)]
    pub project_writer_places: BTreeMap<String, u32>,
    /// Configured cargo pool size; wins over the cores-and-RAM rule.
    pub pool_slots: Option<u32>,
    #[serde(default)]
    pub traits: Traits,
    #[serde(default)]
    pub selection: BTreeMap<DriveRole, Selection>,
    #[serde(default)]
    pub drives: Vec<Drive>,
    /// Repository id -> the host's checkout of it, for `host-run` and readiness.
    #[serde(default)]
    pub checkouts: BTreeMap<String, String>,
    /// Keys of the repository's `[rust_build]` this host sets differently.
    #[serde(default)]
    pub rust_build: RustBuildOverride,
}

/// A host's own values of the repository's `[rust_build]`; absent keys keep the default.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RustBuildOverride {
    pub incremental: Option<bool>,
    pub min_jobs: Option<usize>,
    pub debug_info: Option<String>,
}

/// Where a profile and its configured state disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Drift {
    Missing(String),
    BelowMinFree {
        path: String,
        free_gb: u64,
        min_gb: u64,
    },
}

impl std::fmt::Display for Drift {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(path) => write!(f, "drive missing: {path}"),
            Self::BelowMinFree {
                path,
                free_gb,
                min_gb,
            } => {
                write!(
                    f,
                    "drive below min_free_gb: {path}: free {free_gb} GB, need {min_gb} GB"
                )
            }
        }
    }
}

fn valid_host(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && id.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// A path with no quoting or substitution characters; `$HOME/` may lead it and is the only `$`.
fn plain_path(value: &str) -> bool {
    let rest = value.strip_prefix("$HOME/").unwrap_or(value);
    !value.is_empty() && !rest.contains(['\n', '\r', '\0', '"', '`', '\\', '$'])
}

/// `~/x` as `$HOME/x`, the one home form a host's shell expands inside double quotes.
pub fn home_form(value: &str) -> String {
    match value.strip_prefix("~/") {
        Some(rest) => format!("$HOME/{rest}"),
        None => value.to_owned(),
    }
}

/// `$HOME/` and `~/` replaced by `home` at the start of every `:`-separated entry.
fn expand_home(value: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    value
        .split(':')
        .map(|entry| match home_form(entry).strip_prefix("$HOME/") {
            Some(rest) => format!("{home}/{rest}"),
            None => entry.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(":")
}

impl HostProfile {
    /// Resolve the configured fleet limit while accepting profiles in migration.
    pub fn writer_limit(&self) -> Option<u32> {
        self.writer_places.or(self.max_writers)
    }

    /// Parse and schema-check a profile. The error names the first problem only.
    pub fn parse(text: &str) -> Result<Self, String> {
        let profile: Self = toml::from_str(text).map_err(|e| {
            format!(
                "host profile invalid: {}",
                e.message().lines().next().unwrap_or("")
            )
        })?;
        profile.validate()?;
        Ok(profile)
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("host profile {} unreadable: {}", path.display(), e.kind()))?;
        Self::parse(&text)
    }

    fn validate(&self) -> Result<(), String> {
        if !valid_host(&self.host) {
            return Err(format!(
                "host profile: host id {:?} is not a registry id",
                self.host
            ));
        }
        if self.rust_build.min_jobs == Some(0) {
            return Err("host profile: rust_build.min_jobs must be at least 1".into());
        }
        let (mut paths, mut orders) = (BTreeSet::new(), BTreeSet::new());
        for drive in &self.drives {
            let rooted = drive.path.starts_with('/')
                || drive.path.starts_with("~/")
                || drive.path.starts_with("$HOME/");
            if !plain_path(&drive.path) || !rooted || drive.path == "/" {
                return Err(format!(
                    "host profile: drive path {:?} is not a plain absolute path",
                    drive.path
                ));
            }
            if drive.roles.is_empty() {
                return Err(format!("host profile: drive {} has no role", drive.path));
            }
            if !paths.insert(drive.path.trim_end_matches('/')) {
                return Err(format!(
                    "host profile: drive {} is listed twice",
                    drive.path
                ));
            }
            if !orders.insert(drive.order) {
                return Err(format!(
                    "host profile: drive order {} is used twice",
                    drive.order
                ));
            }
            if drive.min_free_gb > 100_000 {
                return Err(format!(
                    "host profile: min_free_gb of {} is not plausible",
                    drive.path
                ));
            }
        }
        for role in self.selection.keys() {
            if self.drives_for(*role).is_empty() {
                return Err(format!(
                    "host profile: selection for {} has no drive with that role",
                    role.name()
                ));
            }
        }
        if self.writer_limit().is_some_and(|count| count > 1024)
            || self
                .pool_slots
                .is_some_and(|count| !(1..=1024).contains(&count))
        {
            return Err(
                "host profile: writer_places are 0 to 1024 and pool_slots are 1 to 1024".into(),
            );
        }
        if self
            .project_writer_places
            .iter()
            .any(|(project, count)| !valid_host(project) || *count > 1024)
        {
            return Err("host profile: project_writer_places requires project ids and limits from 0 to 1024".into());
        }
        for (repo, path) in &self.checkouts {
            let rooted =
                path.starts_with('/') || path.starts_with("~/") || path.starts_with("$HOME/");
            if !valid_host(repo) || !plain_path(path) || !rooted {
                return Err(format!(
                    "host profile: checkout of {repo:?} is not a plain absolute path"
                ));
            }
        }
        if let Some(env) = &self.python_env {
            if !plain_path(env)
                || !(env.starts_with('/') || env.starts_with("~/") || env.starts_with("$HOME/"))
            {
                return Err(format!(
                    "host profile: python_env {env:?} is not a plain absolute path"
                ));
            }
        }
        Ok(())
    }

    /// The drives of `role` in their configured order.
    pub fn drives_for(&self, role: DriveRole) -> Vec<&Drive> {
        let mut drives: Vec<&Drive> = self
            .drives
            .iter()
            .filter(|d| d.roles.contains(&role))
            .collect();
        drives.sort_by_key(|d| d.order);
        drives
    }

    pub fn rule(&self, role: DriveRole) -> Selection {
        self.selection.get(&role).copied().unwrap_or_default()
    }

    /// The drive for `role` under the profile's rule. `free_gb` measures a drive (`None` for a
    /// drive that is absent) and `cursor` is the running pick count that round-robin rotates by.
    /// A drive is eligible when it exists and holds at least its `min_free_gb`.
    pub fn pick(
        &self,
        role: DriveRole,
        cursor: u64,
        free_gb: &dyn Fn(&Drive) -> Option<u64>,
    ) -> Option<&Drive> {
        let all = self.drives_for(role);
        let eligible: Vec<(&Drive, u64)> = all
            .iter()
            .filter_map(|d| free_gb(d).filter(|f| *f >= d.min_free_gb).map(|f| (*d, f)))
            .collect();
        match self.rule(role) {
            Selection::MostFree => eligible
                .iter()
                .rev()
                .max_by_key(|(_, free)| *free)
                .map(|(d, _)| *d),
            Selection::RoundRobin => {
                let at = (cursor % eligible.len().max(1) as u64) as usize;
                eligible.get(at).map(|(d, _)| *d)
            }
            Selection::Ordered => eligible.first().map(|(d, _)| *d),
            Selection::Pinned => {
                let first = all.first()?;
                eligible
                    .iter()
                    .find(|(d, _)| std::ptr::eq(*d, *first))
                    .map(|(d, _)| *d)
            }
        }
    }

    /// Every configured drive that is missing or below its `min_free_gb`, in drive order.
    pub fn drift(&self, free_gb: &dyn Fn(&Drive) -> Option<u64>) -> Vec<Drift> {
        let mut drives: Vec<&Drive> = self.drives.iter().collect();
        drives.sort_by_key(|d| d.order);
        drives
            .into_iter()
            .filter_map(|d| match free_gb(d) {
                None => Some(Drift::Missing(d.path.clone())),
                Some(free) if free < d.min_free_gb => Some(Drift::BelowMinFree {
                    path: d.path.clone(),
                    free_gb: free,
                    min_gb: d.min_free_gb,
                }),
                Some(_) => None,
            })
            .collect()
    }

    /// The environment the host's units run with, from the profile, `home` substituted for `$HOME`
    /// and `~`. For a round-robin role the picks use `free_gb` and `cursor` as in [`pick`].
    pub fn env(
        &self,
        home: &str,
        cursor: u64,
        free_gb: &dyn Fn(&Drive) -> Option<u64>,
    ) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        let list = |role: DriveRole| {
            self.drives_for(role)
                .iter()
                .map(|d| d.path.trim_end_matches('/').to_owned())
                .collect::<Vec<_>>()
        };
        for (key, role) in [
            ("PLANGRAPH_BUILD_MOUNTS", DriveRole::Build),
            ("PLANGRAPH_WORKTREE_MOUNTS", DriveRole::Worktree),
        ] {
            let mounts = list(role);
            if !mounts.is_empty() {
                env.insert(key.into(), mounts.join(":"));
            }
        }
        let root = |role, tail: &str| {
            self.pick(role, cursor, free_gb)
                .map(|d| format!("{}/{tail}", d.path.trim_end_matches('/')))
        };
        if let Some(path) = root(DriveRole::Build, "plangraph/cargo-target") {
            env.insert("PLANGRAPH_CARGO_TARGET_DIR".into(), path);
        }
        if let Some(path) = root(DriveRole::Tmp, "plangraph/tmp") {
            env.insert("TMPDIR".into(), path);
        }
        if let Some(path) = root(DriveRole::Cache, "plangraph/cache") {
            env.insert("XDG_CACHE_HOME".into(), path);
        }
        if let Some(slots) = self.pool_slots {
            env.insert("PLANGRAPH_POOL_SLOTS".into(), slots.to_string());
        }
        if let Some(python) = &self.python_env {
            env.insert(
                "PREFLIGHT_PYTHON".into(),
                format!("{}/bin/python", python.trim_end_matches('/')),
            );
        }
        let rb = &self.rust_build;
        for (key, value) in [
            (
                crate::rust_build::ENV_INCREMENTAL,
                rb.incremental.map(|v| v.to_string()),
            ),
            (
                crate::rust_build::ENV_MIN_JOBS,
                rb.min_jobs.map(|v| v.to_string()),
            ),
            (crate::rust_build::ENV_DEBUG_INFO, rb.debug_info.clone()),
        ] {
            if let Some(value) = value {
                env.insert(key.into(), value);
            }
        }
        env.values_mut()
            .for_each(|value| *value = expand_home(value, home));
        env
    }

    /// `KEY="value"` lines for a systemd `EnvironmentFile=` (whose values are literal, so `home`
    /// is substituted), sorted by key.
    pub fn env_file(
        &self,
        home: &str,
        cursor: u64,
        free_gb: &dyn Fn(&Drive) -> Option<u64>,
    ) -> String {
        self.env(home, cursor, free_gb)
            .iter()
            .map(|(key, value)| format!("{key}=\"{}\"\n", value.replace('"', "\\\"")))
            .collect()
    }

    /// The repository id an origin URL names: its last path segment without `.git`.
    pub fn repo_of_origin(origin: &str) -> Option<&str> {
        let name = origin.trim().trim_end_matches('/');
        let name = name.strip_suffix(".git").unwrap_or(name);
        name.rsplit(['/', ':']).next().filter(|n| !n.is_empty())
    }

    /// The repository id and this host's checkout for a local checkout's origin, when the profile
    /// names one; the host's single default checkout would hold the wrong history.
    pub fn checkout_for_origin(&self, origin: &str) -> Option<(&str, &str)> {
        let repo = Self::repo_of_origin(origin)?;
        self.checkouts
            .get_key_value(repo)
            .map(|(id, path)| (id.as_str(), path.as_str()))
    }

    /// The directory holding the profile's python executables, for a `PATH` prefix.
    pub fn python_bin(&self) -> Option<String> {
        self.python_env
            .as_ref()
            .map(|env| format!("{}/bin", env.trim_end_matches('/')))
    }

    /// The path of this host's profile inside a checkout's configuration directory.
    pub fn path_in(checkout: &Path, host: &str) -> PathBuf {
        checkout
            .join("configuration/hosts")
            .join(format!("{host}.toml"))
    }
}

#[cfg(test)]
mod tests;
