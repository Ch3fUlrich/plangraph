//! Admission for a configured pool of mounted worktree filesystems.
use crate::disk_runtime::DiskSpace;
use std::{
    env,
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};

pub const WORKTREE_MOUNTS: &str = "PLANGRAPH_WORKTREE_MOUNTS";
pub const MIN_FREE_BYTES: u64 = 5 << 30;

pub fn select_with<'a>(
    mounts: &[&'a Path],
    min_free_percent: u8,
    mut sample: impl FnMut(&Path) -> io::Result<DiskSpace>,
) -> io::Result<(&'a Path, DiskSpace)> {
    if !(1..100).contains(&min_free_percent) {
        return Err(io::Error::other(
            "disk_low: free percentage must be in 1..=99",
        ));
    }
    let mut best = None;
    let mut failures = Vec::new();
    for &mount in mounts {
        match sample(mount) {
            Ok(space) if space.meets_floor(MIN_FREE_BYTES, min_free_percent) => {
                if best.is_none_or(|(_, previous): (&Path, DiskSpace)| space.free > previous.free) {
                    best = Some((mount, space));
                }
            }
            Ok(space) => failures.push(format!(
                "{}: {} of {} bytes free",
                mount.display(),
                space.free,
                space.total
            )),
            Err(error) => failures.push(format!("{}: {error}", mount.display())),
        }
    }
    best.ok_or_else(|| {
        io::Error::other(format!(
            "disk_low: no work mount meets 5 GiB and {min_free_percent}% free ({})",
            failures.join("; ")
        ))
    })
}

pub fn worktree_root(mount: &Path) -> PathBuf {
    mount.join("plangraph/worktrees")
}

/// Worktree roots corresponding to every configured mount, including offline mounts.
pub fn configured_roots() -> impl Iterator<Item = PathBuf> {
    configured_mounts()
        .into_iter()
        .map(|mount| worktree_root(&mount))
}

pub fn configured_mounts() -> Vec<PathBuf> {
    configured_list(env::var_os(WORKTREE_MOUNTS).as_deref()).unwrap_or_default()
}

pub(crate) fn configured_list(value: Option<&OsStr>) -> Option<Vec<PathBuf>> {
    value
        .filter(|value| !value.is_empty())
        .map(|value| env::split_paths(value).collect())
}

pub fn build_inventory_with(
    list: Option<&OsStr>,
    probe: &impl crate::cargo_build_target::MountProbe,
) -> (
    Vec<crate::cargo_build_target::BuildRoot>,
    Vec<crate::cargo_build_target::Sample>,
) {
    use crate::cargo_build_target::{configured_mounts, verify, BuildRoot, Sample};
    let (mut roots, mut skipped) = (Vec::new(), Vec::new());
    let Some(mounts) = configured_mounts(list) else {
        return (roots, skipped);
    };
    let points = probe.mount_points();
    for mount in mounts {
        match verify(&mount, &points, probe, false) {
            Ok((device, inode)) => roots.push(BuildRoot {
                primary: mount.join("plangraph/cargo-target"),
                writable: verify(&mount, &points, probe, true).is_ok(),
                mount,
                device,
                inode,
            }),
            Err(reason) => skipped.push(Sample {
                mount: PathBuf::from(mount.to_string_lossy().as_ref()),
                reason: Some(reason.into()),
                ..Sample::default()
            }),
        }
    }
    (roots, skipped)
}

pub fn mounted_space(mount: &Path) -> io::Result<DiskSpace> {
    mounted_space_before(mount, None, None)
}

#[cfg(unix)]
pub fn mounted_space_before(
    mount: &Path,
    deadline: Option<std::time::Instant>,
    command_path: Option<&OsStr>,
) -> io::Result<DiskSpace> {
    use std::os::unix::fs::MetadataExt;
    use std::{
        process::Command,
        time::{Duration, Instant},
    };
    if deadline.is_some_and(|end| Instant::now() >= end) {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "work mount deadline",
        ));
    }
    if !mount.is_absolute()
        || mount.parent().is_none()
        || mount.canonicalize()?.as_os_str() != mount.as_os_str()
    {
        return Err(io::Error::other("expected a canonical absolute mount path"));
    }
    let mut command = Command::new("mountpoint");
    if let Some(path) = command_path {
        command.env("PATH", path);
    }
    crate::host_command::output_before(
        command.args(["-q", "--"]).arg(mount),
        Duration::from_secs(5),
        deadline,
    )
    .map_err(|_| io::Error::other("work mount unavailable"))?;
    let root = worktree_root(mount);
    let metadata = root.metadata()?;
    if !metadata.is_dir()
        || root.canonicalize()? != root
        || metadata.dev() != mount.metadata()?.dev()
    {
        return Err(io::Error::other(
            "worktree root is outside its work filesystem",
        ));
    }
    crate::disk_runtime::disk_space(&root)
}

#[cfg(not(unix))]
pub fn mounted_space_before(
    _: &Path,
    _: Option<std::time::Instant>,
    _: Option<&OsStr>,
) -> io::Result<DiskSpace> {
    Err(io::Error::other("configured work mounts require Unix"))
}

/// Return the worktree root on the largest eligible disk.
pub fn worktree_disk() -> io::Result<Option<(PathBuf, DiskSpace)>> {
    worktree_disk_with(
        env::var_os(WORKTREE_MOUNTS).as_deref(),
        env::var_os("PLANGRAPH_DISK_MIN_FREE_PERCENT").as_deref(),
        mounted_space,
    )
}

/// Resolve a mount list and percentage from host configuration using the supplied disk probe.
pub fn worktree_disk_with(
    configured: Option<&OsStr>,
    percent: Option<&OsStr>,
    sample: impl Fn(&Path) -> io::Result<DiskSpace>,
) -> io::Result<Option<(PathBuf, DiskSpace)>> {
    let Some(mounts) = configured_list(configured) else {
        return Ok(None);
    };
    let candidates: Vec<_> = mounts.iter().map(PathBuf::as_path).collect();
    let (mount, space) = select_with(&candidates, minimum_percent(percent)?, sample)?;
    Ok(Some((worktree_root(mount), space)))
}

pub(crate) fn minimum_percent(percent: Option<&OsStr>) -> io::Result<u8> {
    let percent = match percent {
        Some(value) => value
            .to_str()
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| io::Error::other("disk_low: invalid free percentage"))?,
        None => 10,
    };
    Ok(percent)
}
