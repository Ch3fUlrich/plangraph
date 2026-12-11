//! The one site configuration file (docs/site-config.md): every host-specific value a
//! product command needs and the repository must not hold (host names, user paths,
//! keeper URL, token file paths). Data only; read from `$PLANGRAPH_SITE_CONFIG`, else
//! `~/.config/plangraph/site.toml`. A missing file yields the defaults below; a command
//! that needs an unset value names the key it looked for. Values are never printed.
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const ENV_VAR: &str = "PLANGRAPH_SITE_CONFIG";
pub const DEFAULT_PATH: &str = ".config/plangraph/site.toml";

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SiteConfig {
    pub paths: Paths,
    pub host_run: HostRun,
    pub keeper: Keeper,
    pub resume: Resume,
    pub site_check: SiteCheck,
    pub lab: pg_worker_core::lab_profile::Lab,
}

/// Local paths; `~/` expands to the home directory.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Paths {
    /// The product checkout on this host (the keeper client runs its `src`).
    pub checkout: String,
    /// The host registry read by `pg_worker_core::hosts`.
    pub hosts: String,
    pub keeper_snapshot: String,
}

impl Default for Paths {
    fn default() -> Self {
        Self {
            checkout: "~/code/plangraph".into(),
            hosts: "~/.config/plangraph/hosts.json".into(),
            keeper_snapshot: "~/.local/share/plangraph/plan.snapshot.json".into(),
        }
    }
}

/// `plangraph host-run`: the remote side. `$HOME` in a value expands on the remote host.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HostRun {
    /// Registry id or alias used when `--host` is absent.
    pub host: Option<String>,
    /// Registry repo id whose `root` is the remote main checkout.
    pub repo: String,
    /// Remote-tracking ref a pushed HEAD is compared with; also fetched remotely.
    pub base: String,
    pub jobs: u32,
    pub target_dir: String,
    pub work_dir: String,
    pub path_prepend: Vec<String>,
    pub tail_lines: u32,
}

impl Default for HostRun {
    fn default() -> Self {
        Self {
            host: None,
            repo: "plangraph".into(),
            base: "origin/main".into(),
            jobs: 16,
            target_dir: "$HOME/.cache/plangraph/cargo-target".into(),
            work_dir: "$HOME/.cache/plangraph".into(),
            path_prepend: vec!["$HOME/.cargo/bin".into()],
            tail_lines: 45,
        }
    }
}

/// `plangraph keeper --as ROLE`: one profile per keeper principal instead of a script each.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Keeper {
    pub url: Option<String>,
    pub python: String,
    pub timeout_s: u64,
    pub profiles: BTreeMap<String, KeeperProfile>,
}

impl Default for Keeper {
    fn default() -> Self {
        Self {
            url: None,
            python: "python3".into(),
            timeout_s: 60,
            profiles: BTreeMap::new(),
        }
    }
}

/// A principal names its token file only; the token itself never sits in this file.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeeperProfile {
    pub token_file: String,
    pub url: Option<String>,
    pub timeout_s: Option<u64>,
}

/// `plangraph resume-digest --role`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Resume {
    pub stale_minutes: i64,
    /// Role -> keeper project whose ready list the digest shows.
    pub projects: BTreeMap<String, String>,
    /// Session name -> role, for names that do not follow `<role>-NNNN`.
    pub role_aliases: BTreeMap<String, String>,
}

impl Default for Resume {
    fn default() -> Self {
        Self {
            stale_minutes: 30,
            projects: BTreeMap::new(),
            role_aliases: BTreeMap::new(),
        }
    }
}

/// `plangraph doctor site`: where executables may not appear unless installed from the repo.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SiteCheck {
    pub dirs: Vec<ScanDir>,
    /// File names of third-party tools (not plangraph code) that may sit in a scanned dir.
    pub allow: Vec<String>,
}

impl Default for SiteCheck {
    fn default() -> Self {
        let dir = |path: &str, depth| ScanDir {
            path: path.into(),
            depth,
        };
        Self {
            dirs: vec![
                dir("~/.local/bin", 1),
                dir("~/.local/libexec", 1),
                dir("~/.local/share/plangraph/handoffs", 3),
            ],
            allow: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanDir {
    pub path: String,
    #[serde(default = "one")]
    pub depth: usize,
}

fn one() -> usize {
    1
}

impl SiteConfig {
    pub fn parse(text: &str) -> Result<Self, String> {
        // toml's message quotes the offending line, which may hold a value: keep only the key path.
        let config: Self = toml::from_str(text).map_err(|e: toml::de::Error| {
            let msg = e.message().to_owned();
            format!("site config invalid: {}", msg.lines().next().unwrap_or(""))
        })?;
        config.lab.validate()?;
        Ok(config)
    }

    /// The configured file, or the defaults when it does not exist.
    pub fn load(home: &Path) -> Result<Self, String> {
        Self::load_from(&path(home))
    }

    pub fn load_from(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(_) => Err("site config unreadable".into()),
        }
    }
}

pub fn path(home: &Path) -> PathBuf {
    std::env::var_os(ENV_VAR)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(DEFAULT_PATH))
}

/// `~` and `~/x` relative to `home`; anything else unchanged.
pub fn expand(home: &Path, value: &str) -> PathBuf {
    match value.strip_prefix('~') {
        Some("") => home.to_path_buf(),
        Some(rest) if rest.starts_with('/') => home.join(&rest[1..]),
        _ => PathBuf::from(value),
    }
}

/// Resolve the landing hosts registry path from `PG_LANDING_HOSTS` or the site config.
pub fn resolve_hosts_path(env_get: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if let Some(p) = env_get("PG_LANDING_HOSTS").filter(|v| !v.trim().is_empty()) {
        return Some(PathBuf::from(p));
    }
    let home = env_get("HOME")
        .or_else(|| env_get("USERPROFILE"))
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)?;
    let cfg_path = env_get(ENV_VAR)
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(DEFAULT_PATH));
    let cfg = SiteConfig::load_from(&cfg_path).ok()?;
    Some(expand(&home, &cfg.paths.hosts))
}
