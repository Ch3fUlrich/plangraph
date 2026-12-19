//! Build drives from the receiving host's product profile and fleet registry.
use super::{
    configured_mounts, resolve_with_policy, BuildMountProbe, MountProbe, Placement, BUILD_MOUNTS,
    BUILD_SELECTION, FREE_PERCENT,
};
use crate::host_profile::{drive_policy::DrivePolicy, expand_home, HostProfile, BUILD_POLICY};
use serde_json::Value;
use std::{
    env,
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
};

pub(super) struct BuildConfig {
    host: Option<String>,
    pub(super) mounts: Option<OsString>,
    policy: Option<OsString>,
    managed_writer: bool,
}

/// Admit a build or revalidate headroom on a saved run's mount.
pub fn resolve(pin: Option<&Placement>) -> io::Result<Placement> {
    crate::disk_pressure::admit()?;
    resolve_local(pin, false)
}

/// Read the build placement without advancing the round-robin cursor.
pub fn preview() -> io::Result<Placement> {
    crate::disk_pressure::admit()?;
    resolve_local(None, true)
}

/// Resolve local placement independently of the host's sampled admission hold.
pub(super) fn resolve_local(pin: Option<&Placement>, preview: bool) -> io::Result<Placement> {
    BuildConfig::local()?.resolve_with(
        pin,
        preview,
        env::var_os(FREE_PERCENT).as_deref(),
        &BuildMountProbe,
    )
}

/// Admit on the receiving host, moving legacy pins onto configured build drives.
pub fn resolve_native(pin: Option<&Placement>, resume: bool, host: &str) -> io::Result<Placement> {
    crate::disk_pressure::admit()?;
    let config = BuildConfig::local()?;
    resolve_native_with(
        &config,
        pin,
        resume,
        host,
        env::var_os(FREE_PERCENT).as_deref(),
        &BuildMountProbe,
    )
}

/// Apply native admission to the receiving host's mount readings.
fn resolve_native_with(
    config: &BuildConfig,
    pin: Option<&Placement>,
    resume: bool,
    host: &str,
    percent: Option<&OsStr>,
    probe: &impl MountProbe,
) -> io::Result<Placement> {
    if let Some(pin) = pin.filter(|pin| pin.mount.is_none()) {
        pin.validate_with(probe)?;
    }
    let retained = if let Some((pin, mount)) = pin.and_then(|pin| Some((pin, pin.mount.as_ref()?)))
    {
        if !configured_mounts(config.mounts.as_deref()).is_some_and(|mounts| mounts.contains(mount))
        {
            return Err(io::Error::other(format!(
                "disk_low: host {}: pinned Cargo mount is absent from {BUILD_MOUNTS}",
                config.host.as_deref().unwrap_or(host)
            )));
        }
        if !resume
            && config
                .policy(false)?
                .is_some_and(|policy| policy.round_robin())
        {
            // A round-robin preview only suggests a mount. Admit from current readings.
            pin.validate_with(probe)?;
            None
        } else {
            Some(pin)
        }
    } else {
        None
    };
    if config.mounts.is_none() {
        return Err(config.missing_mounts(host));
    }
    config.resolve_with(retained, false, percent, probe)
}

/// Read one local JSON configuration file, distinguishing a missing file from a bad one.
fn registry(path: &Path) -> io::Result<Option<Value>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

impl BuildConfig {
    /// Resolve the physical host from registry self. The incoming card cannot select its profile.
    pub(super) fn local() -> io::Result<Self> {
        let home = env::var("HOME").unwrap_or_default();
        let config = env::var_os("XDG_CONFIG_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| (!home.is_empty()).then(|| Path::new(&home).join(".config")));
        let mut result = Self {
            host: env::var("PLANGRAPH_HOST_NAME").ok(),
            mounts: env::var_os(BUILD_MOUNTS).filter(|value| !value.is_empty()),
            policy: env::var_os(BUILD_POLICY).filter(|value| !value.is_empty()),
            managed_writer: false,
        };
        #[cfg(all(target_os = "linux", debug_assertions, feature = "test-support"))]
        if result.mounts.is_none() {
            result.mounts = super::probe::test_build_mount().map(PathBuf::into_os_string);
        }
        let Some(config) = config else {
            return Ok(result);
        };
        let Some(registry) = registry(&config.join("plangraph/hosts.json"))? else {
            return Ok(result);
        };
        let Some(me) = registry["self"].as_str() else {
            return Ok(result);
        };
        let Some(entry) = registry["hosts"].as_array().and_then(|hosts| {
            hosts.iter().find(|host| {
                host["id"]
                    .as_str()
                    .is_some_and(|id| id.eq_ignore_ascii_case(me))
                    || host["aliases"].as_array().is_some_and(|aliases| {
                        aliases.iter().any(|alias| {
                            alias
                                .as_str()
                                .is_some_and(|alias| alias.eq_ignore_ascii_case(me))
                        })
                    })
            })
        }) else {
            return Ok(result);
        };
        let id = entry["id"]
            .as_str()
            .ok_or_else(|| io::Error::other("local fleet host id missing"))?;
        result.host = Some(id.to_owned());
        result.managed_writer = entry["roles"]
            .as_array()
            .is_some_and(|roles| roles.iter().any(|role| role == "implement"));
        if let Some(mounts) = entry["env"][BUILD_MOUNTS]
            .as_str()
            .filter(|value| !value.is_empty())
        {
            let paths =
                env::split_paths(mounts).map(|path| expand_home(&path.to_string_lossy(), &home));
            let mounts = env::join_paths(paths).map_err(io::Error::other)?;
            if result.mounts.as_ref() != Some(&mounts) {
                result.policy = None;
            }
            result.mounts = Some(mounts);
            if let Some(policy) = entry["env"][BUILD_POLICY].as_str() {
                result.policy = Some(policy.into());
            }
        }
        if let Some(checkout) = entry["repos"]["plangraph"]["root"].as_str() {
            if !id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.'))
            {
                return Err(io::Error::other("invalid local fleet host id"));
            }
            let checkout = PathBuf::from(expand_home(checkout, &home));
            if !checkout.is_absolute() {
                return Err(io::Error::other("local product checkout must be absolute"));
            }
            let path = HostProfile::path_in(&checkout, id);
            if path.try_exists()? {
                let profile = HostProfile::load(&path)
                    .map_err(|error| io::Error::other(format!("disk_low: host {id}: {error}")))?;
                if profile.host != id {
                    return Err(io::Error::other(format!(
                        "disk_low: host {id}: host profile id differs"
                    )));
                }
                let mut generated = profile.env(&home, 0, &|_| None);
                if let Some(mounts) = generated.remove(BUILD_MOUNTS) {
                    result.mounts = Some(mounts.into());
                    result.policy = generated.remove(BUILD_POLICY).map(Into::into);
                }
            }
        }
        Ok(result)
    }

    /// Resolve placement using the supplied free-space floor and mount probe.
    fn resolve_with(
        &self,
        pin: Option<&Placement>,
        preview: bool,
        percent: Option<&OsStr>,
        probe: &impl MountProbe,
    ) -> io::Result<Placement> {
        resolve_with_policy(
            self.mounts.as_deref(),
            percent,
            self.policy(preview)?,
            pin,
            crate::work_disks::ordered_rule(BUILD_SELECTION),
            || {
                if self.managed_writer {
                    return Err(self.missing_mounts("local"));
                }
                Ok(crate::cargo_cache::shared_cache_roots()?.remove(0))
            },
            probe,
        )
    }

    /// Parse the drive rule and mount floors emitted together by the profile.
    fn policy(&self, preview: bool) -> io::Result<Option<DrivePolicy>> {
        self.policy
            .as_deref()
            .map(|value| {
                let count =
                    configured_mounts(self.mounts.as_deref()).map_or(0, |mounts| mounts.len());
                let policy = DrivePolicy::parse(value, count)?;
                Ok(if preview { policy.preview() } else { policy })
            })
            .transpose()
    }

    /// Identify the receiving host when required build drives are absent.
    fn missing_mounts(&self, fallback: &str) -> io::Error {
        io::Error::other(format!(
            "disk_low: host {}: missing build drives in host profile or {BUILD_MOUNTS}",
            self.host.as_deref().unwrap_or(fallback)
        ))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::disk_runtime::DiskSpace;
    use std::cell::Cell;

    const GIB: u64 = 1 << 30;

    struct Drives {
        paths: [PathBuf; 2],
        free: Cell<[u64; 2]>,
    }

    impl MountProbe for Drives {
        fn mount_points(&self) -> io::Result<Vec<PathBuf>> {
            Ok(self.paths.to_vec())
        }

        fn identity(&self, path: &Path) -> io::Result<(u64, u64)> {
            Ok((u64::from(self.paths.iter().any(|mount| mount == path)), 7))
        }

        fn writable(&self, _: &Path, _: bool) -> bool {
            true
        }

        fn sample(&self, path: &Path) -> io::Result<DiskSpace> {
            Ok(DiskSpace {
                free: self.free.get()[usize::from(path == self.paths[1])] * GIB,
                total: 100 * GIB,
            })
        }
    }

    fn fixture(home: &Path, first: &str, rule: &str) -> (BuildConfig, Drives) {
        let paths = [home.to_owned(), home.with_extension("other")];
        fs::create_dir_all(&paths[1]).unwrap();
        let profile = HostProfile::parse(&format!(
            "host = 'fixture'\n[selection]\nbuild = '{rule}'\n[[drives]]\npath = '{first}'\nroles = ['build']\norder = 1\nmin_free_gb = 15\n[[drives]]\npath = '{}'\nroles = ['build']\norder = 2\nmin_free_gb = 1",
            paths[1].display(),
        )).unwrap();
        let mut generated = profile.env(home.to_str().unwrap(), 0, &|_| None);
        (
            BuildConfig {
                host: Some(profile.host),
                mounts: generated.remove(BUILD_MOUNTS).map(Into::into),
                policy: generated.remove(BUILD_POLICY).map(Into::into),
                managed_writer: true,
            },
            Drives {
                paths,
                free: Cell::new([20, 30]),
            },
        )
    }

    fn resolve_profile(
        config: &BuildConfig,
        drives: &Drives,
        advance: bool,
    ) -> io::Result<PathBuf> {
        let chosen = config.resolve_with(None, !advance, Some(OsStr::new("10")), drives)?;
        Ok(chosen.mount.unwrap())
    }

    #[test]
    fn fresh_native_pin_rechecks_current_headroom() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("home");
        fs::create_dir(&home).unwrap();
        let (config, drives) = fixture(&home, home.to_str().unwrap(), "ordered");
        let percent = Some(OsStr::new("18"));
        let pin = config.resolve_with(None, true, percent, &drives).unwrap();
        let admit = |resume, floor| {
            resolve_native_with(
                &config,
                Some(&pin),
                resume,
                "fixture",
                Some(OsStr::new(floor)),
                &drives,
            )
        };
        for (free, floor) in [(14, "10"), (17, "18")] {
            drives.free.set([free, 30]);
            for resume in [false, true] {
                let error = admit(resume, floor).unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains("pinned build mount below configured floor"),
                    "{error}"
                );
            }
        }
        drives.free.set([19, 30]);
        assert_eq!(admit(false, "18").unwrap(), pin);
    }

    #[test]
    fn home_root_drive_paths_expand_before_trimming() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("home");
        fs::create_dir(&home).unwrap();
        for alias in ["~/", "$HOME/"] {
            let (policy, drives) = fixture(&home, alias, "ordered");
            assert_eq!(resolve_profile(&policy, &drives, false).unwrap(), home);
        }
    }

    #[test]
    fn profile_probes_preserve_round_robin_and_resolve_all_rules() {
        const FIXTURE: &str = "PG_TEST_ROUND_ROBIN_STATE";
        if env::var_os(FIXTURE).is_none() {
            let state = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(env::current_exe().unwrap())
                .args(["--exact", "cargo_build_target::profile::tests::profile_probes_preserve_round_robin_and_resolve_all_rules"])
                .env(FIXTURE, state.path())
                .env("PLANGRAPH_SPAWN_STATE", state.path())
                .output().unwrap();
            assert!(output.status.success(), "{output:?}");
            return;
        }
        let cursor =
            PathBuf::from(env::var_os(FIXTURE).unwrap()).join("drive-selection/build.cursor");
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("home");
        fs::create_dir(&home).unwrap();
        for (rule, expected) in [
            ("most-free", 1),
            ("ordered", 0),
            ("pinned", 0),
            ("round-robin", 0),
        ] {
            let (policy, drives) = fixture(&home, home.to_str().unwrap(), rule);
            assert_eq!(
                resolve_profile(&policy, &drives, false).unwrap(),
                drives.paths[expected]
            );
            assert_eq!(
                resolve_profile(&policy, &drives, false).unwrap(),
                drives.paths[expected]
            );
            assert!(!cursor.exists());
            drives.free.set([14, 30]);
            if rule == "pinned" {
                assert!(resolve_profile(&policy, &drives, false).is_err());
            } else {
                assert_eq!(
                    resolve_profile(&policy, &drives, false).unwrap(),
                    drives.paths[1]
                );
            }
            drives.free.set([20, 9]);
            assert_eq!(
                resolve_profile(&policy, &drives, false).unwrap(),
                drives.paths[0]
            );
            if rule == "round-robin" {
                drives.free.set([20, 30]);
                for (advance, selected) in [(true, 0), (false, 1), (false, 1), (true, 1), (true, 0)]
                {
                    assert_eq!(
                        resolve_profile(&policy, &drives, advance).unwrap(),
                        drives.paths[selected]
                    );
                }
                drives.free.set([20, 9]);
                assert_eq!(
                    resolve_profile(&policy, &drives, true).unwrap(),
                    drives.paths[0]
                );
            }
        }
    }
}

#[cfg(all(test, unix))]
#[test]
fn inventory_preserves_environment_mounts_with_malformed_registry() {
    const FIXTURE: &str = "PG_TEST_INVENTORY_MOUNT";
    if let Some(path) = env::var_os(FIXTURE).map(PathBuf::from) {
        assert!(super::inventory().1.iter().any(|entry| entry.mount == path));
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("plangraph");
    fs::create_dir(&config).unwrap();
    fs::write(config.join("hosts.json"), "{").unwrap();
    let offline = temp.path().join("offline");
    let output = std::process::Command::new(env::current_exe().unwrap())
        .args(["--exact", "cargo_build_target::profile::inventory_preserves_environment_mounts_with_malformed_registry"])
        .env("XDG_CONFIG_HOME", temp.path())
        .env(FIXTURE, &offline)
        .env(BUILD_MOUNTS, &offline)
        .output().unwrap();
    assert!(output.status.success(), "{output:?}");
}
