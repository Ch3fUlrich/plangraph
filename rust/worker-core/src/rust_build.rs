//! The one description of how Rust builds run: incremental compilation, the job count per
//! build and the dev debug info. The defaults live in `configuration/rust_build.toml`; a host
//! overrides single keys through `PLANGRAPH_RUST_BUILD_*` (host profile, unit environment) or
//! its `~/.config/plangraph/rust-build.env`. CI never builds incrementally.
use serde::Deserialize;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::process::Command;

/// The repository's configuration, embedded so a host without a checkout builds the same way.
pub const DEFAULTS: &str = include_str!("../../../configuration/rust_build.toml");
/// The user-level file `plangraph setup apply` writes on a host (relative to the home).
pub const HOST_FILE: &str = ".config/plangraph/rust-build.env";

pub const ENV_INCREMENTAL: &str = "PLANGRAPH_RUST_BUILD_INCREMENTAL";
pub const ENV_MIN_JOBS: &str = "PLANGRAPH_RUST_BUILD_MIN_JOBS";
pub const ENV_DEBUG_INFO: &str = "PLANGRAPH_RUST_BUILD_DEBUG_INFO";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RustBuild {
    pub incremental: bool,
    pub min_jobs: usize,
    #[serde(default)]
    pub debug_info: String,
}

#[derive(Deserialize)]
struct File {
    rust_build: RustBuild,
}

impl RustBuild {
    pub fn parse(text: &str) -> Result<Self, String> {
        let file: File = toml::from_str(text).map_err(|e| {
            format!(
                "rust_build invalid: {}",
                e.message().lines().next().unwrap_or("")
            )
        })?;
        if file.rust_build.min_jobs == 0 {
            return Err("rust_build invalid: min_jobs must be at least 1".into());
        }
        Ok(file.rust_build)
    }

    /// The repository defaults.
    pub fn defaults() -> Self {
        Self::parse(DEFAULTS).expect("configuration/rust_build.toml is valid")
    }

    /// Defaults, then the host's file, then the environment, then CI (incremental off).
    pub fn resolve(host_file: Option<&str>, var: &dyn Fn(&str) -> Option<String>) -> Self {
        let mut found = Self::defaults();
        let file = host_file
            .and_then(|text| crate::remote_steps::parse_env_file(text).ok())
            .unwrap_or_default()
            .into_iter()
            .collect::<BTreeMap<_, _>>();
        let pick = |key: &str| var(key).or_else(|| file.get(key).cloned());
        if let Some(value) = pick(ENV_INCREMENTAL).and_then(|v| flag(&v)) {
            found.incremental = value;
        }
        if let Some(value) = pick(ENV_MIN_JOBS).and_then(|v| v.parse().ok().filter(|n| *n > 0)) {
            found.min_jobs = value;
        }
        if let Some(value) = pick(ENV_DEBUG_INFO) {
            found.debug_info = value;
        }
        if var("CI").is_some_and(|v| v == "true" || v == "1") {
            found.incremental = false;
        }
        found
    }

    /// The settings of this process: the host's file under its home, then the environment.
    pub fn current() -> Self {
        let text = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .and_then(|home| {
                std::fs::read_to_string(std::path::Path::new(&home).join(HOST_FILE)).ok()
            });
        Self::resolve(text.as_deref(), &|key| std::env::var(key).ok())
    }

    /// `CARGO_INCREMENTAL` for a build.
    pub fn incremental_flag(&self) -> &'static str {
        if self.incremental {
            "1"
        } else {
            "0"
        }
    }

    /// Jobs of one build among `running` builds on `cores` threads. `min_jobs` is the floor
    /// while the builds fit. Each build needs at least one job, so the total can exceed the
    /// threads only when there are more builds than threads.
    pub fn jobs(&self, cores: usize, running: usize) -> usize {
        let running = running.max(1);
        let share = (cores / running).max(1);
        if running.saturating_mul(self.min_jobs) <= cores {
            share.max(self.min_jobs)
        } else {
            share
        }
    }

    /// The `PLANGRAPH_RUST_BUILD_*` lines that make a host (or a unit) build as `self`.
    pub fn host_env(&self) -> BTreeMap<&'static str, String> {
        BTreeMap::from([
            (ENV_INCREMENTAL, self.incremental.to_string()),
            (ENV_MIN_JOBS, self.min_jobs.to_string()),
            (ENV_DEBUG_INFO, self.debug_info.clone()),
        ])
    }

    /// Set `CARGO_INCREMENTAL` from the configuration, over whatever the caller's environment holds.
    pub fn force_incremental(&self, command: &mut Command) {
        command.env("CARGO_INCREMENTAL", self.incremental_flag());
    }

    /// The cargo settings of a build as `KEY=VALUE` lines, for a caller that builds its own
    /// child environment (`plangraph rust-build env`). `primary` is the cargo pool whose busy
    /// builds share the host's threads.
    pub fn env_lines(&self, primary: Option<&std::path::Path>) -> Vec<String> {
        let running = primary.map_or(1, |path| crate::cargo_pool::busy_slots(path).unwrap_or(1));
        let mut command = Command::new("cargo");
        self.apply(
            &mut command,
            self.jobs(crate::cargo_pool::host_cores(), running + 1),
        );
        command
            .get_envs()
            .filter_map(|(key, value)| Some(format!("{}={}", key.to_str()?, value?.to_str()?)))
            .collect()
    }

    /// Put the cargo settings on a build command. The configured incremental choice (and
    /// debug info) always replaces the caller's value; only the job count and the test
    /// threads keep a value the caller already set.
    pub fn apply(&self, command: &mut Command, jobs: usize) {
        let set = |command: &Command, key: &str| {
            command
                .get_envs()
                .find(|(name, _)| *name == OsStr::new(key))
                .map_or_else(
                    || std::env::var_os(key).is_some(),
                    |(_, value)| value.is_some(),
                )
        };
        self.force_incremental(command);
        let wanted = vec![
            ("CARGO_BUILD_JOBS", jobs.to_string()),
            ("RUST_TEST_THREADS", jobs.to_string()),
        ];
        if !self.debug_info.is_empty() {
            command.env("CARGO_PROFILE_DEV_DEBUG", &self.debug_info);
        }
        for (key, value) in wanted {
            if !set(command, key) {
                command.env(key, value);
            }
        }
    }
}

fn flag(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}
