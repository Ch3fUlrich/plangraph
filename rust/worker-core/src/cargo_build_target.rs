//! Cargo placement for a build run.
pub use crate::cargo_target_links::native_directory;
use crate::{
    disk_runtime::DiskSpace,
    host_profile::{
        drive_policy::{minimum_percent, DrivePolicy},
        Selection,
    },
    work_disks as disks,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    env,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

pub const BUILD_MOUNTS: &str = "PLANGRAPH_BUILD_MOUNTS";
pub const BUILD_SELECTION: &str = "PLANGRAPH_BUILD_MOUNT_SELECTION";
pub const PIN_ENV: &str = "PLANGRAPH_ADMITTED_CARGO_TARGET";
const FREE_PERCENT: &str = "PLANGRAPH_DISK_MIN_FREE_PERCENT";
const PRIMARY: &str = "plangraph/cargo-target";
pub(crate) const UNAVAILABLE: &str = "work mount unavailable";

#[path = "cargo_build_mount_probe.rs"]
mod probe;
#[path = "cargo_build_profile.rs"]
mod profile;
pub(crate) use probe::BuildMountProbe;
pub use profile::{preview, resolve, resolve_native};

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Placement {
    pub schema: u8,
    pub primary: PathBuf,
    pub mount: Option<PathBuf>,
    pub device: Option<u64>,
    pub inode: Option<u64>,
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub skipped: Vec<Sample>,
    pub samples: Option<Vec<Sample>>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Sample {
    pub mount: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eligible: Option<bool>,
}

/// A configured filesystem verified for maintenance independently of build headroom.
#[derive(Clone, Debug, Serialize)]
pub struct BuildRoot {
    pub mount: PathBuf,
    pub primary: PathBuf,
    pub device: u64,
    pub inode: u64,
    pub writable: bool,
}

/// Discover configured mounts for maintenance, even if the host profile cannot be read.
pub fn inventory() -> (Vec<BuildRoot>, Vec<Sample>) {
    let mounts = profile::BuildConfig::local()
        .map(|config| config.mounts)
        .unwrap_or_else(|_| env::var_os(BUILD_MOUNTS));
    disks::build_inventory_with(mounts.as_deref(), &BuildMountProbe)
}
pub trait MountProbe {
    fn mount_points(&self) -> io::Result<Vec<PathBuf>>;
    fn identity(&self, path: &Path) -> io::Result<(u64, u64)>;
    fn writable(&self, path: &Path, directory: bool) -> bool;
    fn sample(&self, path: &Path) -> io::Result<DiskSpace> {
        crate::disk_runtime::disk_space(path)
    }
}

/// Resolve a trusted child invocation. An explicit pin is checked without sampling headroom.
pub fn resolve_child() -> io::Result<Placement> {
    crate::disk_pressure::admit()?;
    resolve_child_with(|| profile::resolve_local(None, false))
}

/// Get the target for startup writability checks independently of build admission.
pub fn preview_child() -> io::Result<Placement> {
    resolve_child_with(|| profile::resolve_local(None, true))
}

/// Revalidate an inherited pin or use the requested placement operation.
fn resolve_child_with(select: impl FnOnce() -> io::Result<Placement>) -> io::Result<Placement> {
    match inherited_pin()? {
        Some(pin) => {
            pin.revalidate()?;
            Ok(pin)
        }
        None => select(),
    }
}

pub fn inherited_pin() -> io::Result<Option<Placement>> {
    env::var_os(PIN_ENV)
        .map(|value| {
            value
                .to_str()
                .and_then(|s| serde_json::from_str(s).ok())
                .ok_or_else(invalid_pin)
        })
        .transpose()
}

fn invalid_pin() -> io::Error {
    io::Error::other("disk_low: invalid admitted cargo target")
}

/// Export the pinned build paths for a native child which invokes Cargo directly.
pub fn pinned_environment(pin: &Placement) -> io::Result<[(&'static str, String); 4]> {
    let target = pin.primary.to_str().ok_or_else(invalid_pin)?;
    Ok([
        ("CARGO_TARGET_DIR", target.into()),
        ("CARGO_BUILD_BUILD_DIR", target.into()),
        ("PLANGRAPH_CARGO_TARGET_DIR", target.into()),
        (
            PIN_ENV,
            serde_json::to_string(pin).map_err(io::Error::other)?,
        ),
    ])
}

impl Placement {
    pub fn legacy(primary: PathBuf) -> Self {
        Self {
            schema: 1,
            primary,
            ..Self::default()
        }
    }

    /// Check a trusted pin at an operation boundary without changing the admission record.
    pub fn revalidate(&self) -> io::Result<()> {
        self.validate_with(&BuildMountProbe)
    }

    pub fn lost_mount(&self) -> io::Error {
        io::Error::other(format!(
            "disk_low: pinned work mount unavailable: {}",
            self.mount.as_deref().unwrap_or(&self.primary).display()
        ))
    }

    fn validate_with(&self, probe: &impl MountProbe) -> io::Result<()> {
        if self.schema != 1 || !self.primary.is_absolute() {
            return Err(invalid_pin());
        }
        if let Some(mount) = &self.mount {
            let (Some(device), Some(inode)) = (self.device, self.inode) else {
                return Err(invalid_pin());
            };
            if !valid_path(mount)
                || mount.join(PRIMARY).as_os_str() != self.primary.as_os_str()
                || self.samples.is_none()
                || self.free_bytes.is_none()
                || self.total_bytes.is_none()
            {
                return Err(invalid_pin());
            }
            let points = probe.mount_points();
            if verify(mount, &points, probe, true).ok() != Some((device, inode)) {
                return Err(self.lost_mount());
            }
        } else if self.device.is_some()
            || self.inode.is_some()
            || self.samples.is_some()
            || self.free_bytes.is_some()
            || self.total_bytes.is_some()
            || !self.skipped.is_empty()
        {
            return Err(invalid_pin());
        }
        Ok(())
    }
}

pub fn resolve_with(
    list: Option<&OsStr>,
    percent: Option<&OsStr>,
    pin: Option<&Placement>,
    legacy: impl FnOnce() -> io::Result<PathBuf>,
    probe: &impl MountProbe,
) -> io::Result<Placement> {
    resolve_with_rule(list, percent, pin, Selection::MostFree, legacy, probe)
}

/// Admit a build from a legacy mount list with an explicit drive preference.
pub fn resolve_with_rule(
    list: Option<&OsStr>,
    percent: Option<&OsStr>,
    pin: Option<&Placement>,
    rule: Selection,
    legacy: impl FnOnce() -> io::Result<PathBuf>,
    probe: &impl MountProbe,
) -> io::Result<Placement> {
    resolve_with_policy(list, percent, None, pin, rule, legacy, probe)
}

/// Admit a build against a generated drive policy or the legacy mount rule.
fn resolve_with_policy(
    list: Option<&OsStr>,
    percent: Option<&OsStr>,
    policy: Option<DrivePolicy>,
    pin: Option<&Placement>,
    rule: Selection,
    legacy: impl FnOnce() -> io::Result<PathBuf>,
    probe: &impl MountProbe,
) -> io::Result<Placement> {
    let paths = configured_mounts(list);
    if let Some(pin) = pin {
        pin.validate_with(probe)?;
        if let Some(mount) = &pin.mount {
            if let Some(policy) = &policy {
                let i = paths
                    .as_ref()
                    .and_then(|paths| paths.iter().position(|path| path == mount))
                    .ok_or_else(|| pin.lost_mount())?;
                if !probe
                    .sample(mount)?
                    .meets_floor(policy.floor(i), minimum_percent(percent, true)?)
                {
                    return Err(io::Error::other(format!(
                        "disk_low: pinned build mount below configured floor: {}",
                        mount.display()
                    )));
                }
            } else {
                disks::select_with(&[mount], minimum_percent(percent, false)?, |path| {
                    probe.sample(path)
                })?;
            }
        }
        return Ok(pin.clone());
    }
    let Some(paths) = paths else {
        let primary = legacy()?;
        validate_legacy_links(&primary, probe)?;
        return Ok(Placement::legacy(primary));
    };
    let percent = minimum_percent(percent, policy.is_some())?;
    let policy = policy.or_else(|| DrivePolicy::legacy(rule));
    let points = probe.mount_points();
    let paths: Vec<_> = paths.iter().map(PathBuf::as_path).collect();
    let mut samples = Vec::new();
    let mut skipped = Vec::new();
    let mut identities = HashMap::new();
    let (mount, space) =
        disks::select_with_policy(&paths, percent, policy.as_ref(), "build", |mount| {
            let result = verify(mount, &points, probe, true)
                .map_err(io::Error::other)
                .and_then(|identity| {
                    let space = probe
                        .sample(mount)
                        .map_err(|_| io::Error::other(UNAVAILABLE))?;
                    identities.insert(mount.to_path_buf(), identity);
                    Ok(space)
                });
            let mut sample = Sample {
                mount: PathBuf::from(mount.to_string_lossy().as_ref()),
                ..Sample::default()
            };
            match &result {
                Ok(space) => {
                    sample.free_bytes = Some(space.free);
                    sample.total_bytes = Some(space.total);
                    let floor = policy
                        .as_ref()
                        .map_or(disks::MIN_FREE_BYTES, |policy| policy.floor(samples.len()));
                    sample.eligible = Some(space.meets_floor(floor, percent));
                }
                Err(error) => sample.reason = Some(error.to_string()),
            }
            if sample.eligible != Some(true) {
                let reason = sample
                    .reason
                    .clone()
                    .or_else(|| Some("below disk floor".into()));
                skipped.push(Sample {
                    reason,
                    eligible: None,
                    ..sample.clone()
                });
            }
            samples.push(sample);
            result
        })?;
    let (device, inode) = identities[mount];
    Ok(Placement {
        schema: 1,
        primary: mount.join(PRIMARY),
        mount: Some(mount.into()),
        device: Some(device),
        inode: Some(inode),
        free_bytes: Some(space.free),
        total_bytes: Some(space.total),
        skipped,
        samples: Some(samples),
    })
}

/// Check relocated legacy cache paths without imposing mounted-layout rules on normal directories.
fn validate_legacy_links(primary: &Path, probe: &impl MountProbe) -> io::Result<()> {
    let inspect = |path: &Path, directory| {
        if directory && path.symlink_metadata().is_ok_and(|meta| meta.is_symlink()) {
            crate::cargo_target_links::directory(path, &probe.mount_points()?, probe, true)
                .map_err(|error| io::Error::other(format!("disk_low: {error}")))
        } else {
            Ok(path.to_owned())
        }
    };
    inspect(primary, true)?;
    let pool = inspect(&crate::cargo_pool::pool_root(primary)?, true)?;
    // A regular-file ancestor cannot contain relocated slots. Checks that never
    // start Cargo can still use this legacy placement.
    if pool
        .symlink_metadata()
        .is_err_and(|error| error.kind() == io::ErrorKind::NotADirectory)
    {
        return Ok(());
    }
    crate::cargo_pool_trim::validate_mounted_slots(&pool, |path, directory| {
        inspect(path, directory)
            .map(drop)
            .map_err(|error| error.to_string())
    })
    .map_err(io::Error::other)
}

pub(crate) fn configured_mounts(list: Option<&OsStr>) -> Option<Vec<PathBuf>> {
    let mut seen = HashSet::new();
    disks::configured_list(list).map(|mut paths| {
        paths.retain(|path| seen.insert(path.as_os_str().to_owned()));
        paths
    })
}

fn valid_path(path: &Path) -> bool {
    path.to_str()
        .and_then(|s| s.strip_prefix('/'))
        .is_some_and(|rest| {
            !rest.chars().any(char::is_control)
                && rest.split('/').all(|part| !matches!(part, "" | "." | ".."))
        })
}

pub(crate) fn verify(
    mount: &Path,
    points: &io::Result<Vec<PathBuf>>,
    probe: &impl MountProbe,
    writable: bool,
) -> Result<(u64, u64), String> {
    if !valid_path(mount) {
        return Err("invalid mount path".into());
    }
    let canonical = mount.canonicalize().map_err(|_| UNAVAILABLE)?;
    if canonical.as_os_str() != mount.as_os_str() {
        return Err("invalid mount path".into());
    }
    if !fs::symlink_metadata(mount)
        .map_err(|_| UNAVAILABLE)?
        .is_dir()
    {
        return Err(UNAVAILABLE.into());
    }
    let points = points.as_ref().map_err(|_| UNAVAILABLE)?;
    let (device, inode) = probe.identity(mount).map_err(|_| UNAVAILABLE)?;
    let (parent_device, _) = probe
        .identity(mount.parent().expect("absolute non-root mount"))
        .map_err(|_| UNAVAILABLE)?;
    if !points
        .iter()
        .any(|point| point.as_os_str() == mount.as_os_str())
        || parent_device == device
    {
        return Err("work mount is not a separate filesystem".into());
    }
    if writable && !probe.writable(mount, true) {
        return Err("work mount is not writable".into());
    }
    validate_build_layout(&mount.join(PRIMARY), points, probe, device, writable)?;
    Ok((device, inode))
}

/// Validate mounted Cargo directories, including the destination of relocated pool entries.
fn validate_build_layout(
    primary: &Path,
    points: &[PathBuf],
    probe: &impl MountProbe,
    device: u64,
    writable: bool,
) -> Result<(), String> {
    const UNSAFE: &str = "unsafe build cache layout";
    let parent = primary.parent().expect("mounted primary has parent");
    let pool = crate::cargo_pool::pool_root(primary).map_err(|_| UNSAFE)?;
    let lock = primary.with_file_name("cargo-target.plangraph-lock");
    if points
        .iter()
        .any(|p| p == parent || p.starts_with(primary) || p.starts_with(&pool) || p == &lock)
    {
        return Err(UNSAFE.into());
    }
    let check = |path: &Path, dir: bool, device: u64| match fs::symlink_metadata(path) {
        Ok(meta)
            if (if dir { meta.is_dir() } else { meta.is_file() })
                && probe.identity(path).map_err(|_| UNAVAILABLE)?.0 == device
                && (!writable || probe.writable(path, dir)) =>
        {
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(meta) if dir && meta.is_symlink() && path != parent => {
            crate::cargo_target_links::directory(path, points, probe, writable)
                .map(drop)
                .map_err(|error| format!("{UNSAFE}: {error}"))
        }
        Ok(_) => Err(format!("{UNSAFE}: {}", path.display())),
        Err(_) => Err(UNAVAILABLE.into()),
    };
    for path in [parent, primary] {
        check(path, true, device)?;
    }
    check(&lock, false, device)?;
    let real_pool = crate::cargo_target_links::directory(&pool, points, probe, writable)
        .map_err(|error| format!("{UNSAFE}: {error}"))?;
    let pool_device = if pool == real_pool {
        check(&pool, true, device)?;
        device
    } else {
        probe.identity(&real_pool).map_err(|_| UNAVAILABLE)?.0
    };
    crate::cargo_pool_trim::validate_mounted_slots(&real_pool, |path, dir| {
        check(path, dir, pool_device)
    })
}
