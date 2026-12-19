//! Lightweight systemd tick, separate from the potentially long reclamation pass.
use pg_worker_core::{
    cargo_build_target, cleanup_policy, disk_pressure, disk_runtime, host_command, work_disks,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, UNIX_EPOCH},
};

/// Measure each configured work filesystem once and request the existing cleanup service.
pub(super) fn tick() -> io::Result<()> {
    let state = cleanup_policy::site_state()?;
    let roots = [PathBuf::from("/"), state.clone()];
    let env_roots = ["HOME", "PG_REPO", "PG_WORKTREES"]
        .into_iter()
        .filter_map(env::var_os)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    let (builds, skipped) = cargo_build_target::inventory();
    let mut complete = skipped.is_empty();
    for mount in skipped {
        eprintln!(
            "disk pressure: build mount {} unavailable: {}",
            mount.mount.display(),
            mount.reason.unwrap_or_default()
        );
    }
    let top = work_disks::configured_mounts();
    let verified: BTreeSet<_> = builds.into_iter().map(|row| row.mount).collect();
    let readings = roots
        .into_iter()
        .chain(env_roots)
        .chain(verified.iter().cloned())
        .map(|path| (path, false))
        .chain(
            top.into_iter()
                .filter(|path| !verified.contains(path))
                .map(|path| (path, true)),
        );
    let mut free = BTreeMap::new();
    for (path, needs_mount_proof) in readings {
        if let Err(error) = sample(&path, needs_mount_proof, &mut free) {
            complete &= error.kind() == io::ErrorKind::NotFound
                && !needs_mount_proof
                && !verified.contains(&path);
            eprintln!("disk pressure: {} unavailable: {error}", path.display());
        }
    }
    let at = UNIX_EPOCH.elapsed().map_err(io::Error::other)?.as_secs();
    let snapshot = disk_pressure::record_with(
        &state,
        at,
        free,
        disk_pressure::Limits::configured()?,
        complete,
        |snapshot| snapshot.publish(&state),
    )?;
    println!(
        "disk pressure at={at} cleanup_needed={}",
        snapshot.cleanup_needed()
    );
    if snapshot.cleanup_needed() {
        host_command::output(
            Command::new("systemctl").args([
                "--user",
                "start",
                "--no-block",
                "pg-disk-hygiene.service",
            ]),
            Duration::from_secs(3),
        )?;
    }
    Ok(())
}

/// Accept only a stable device identity across the free-space measurement.
fn sample(path: &Path, needs_mount_proof: bool, free: &mut BTreeMap<u64, u64>) -> io::Result<()> {
    let device = fs::metadata(path)?.dev();
    if needs_mount_proof {
        let space = work_disks::mounted_space(path)?;
        require_device(path, device)?;
        free.entry(device).or_insert(space.free);
    } else if let std::collections::btree_map::Entry::Vacant(entry) = free.entry(device) {
        let space = disk_runtime::disk_space(path)?;
        require_device(path, device)?;
        entry.insert(space.free);
    }
    Ok(())
}

/// Invalidate the sample if a mount moved while it was measured.
fn require_device(path: &Path, device: u64) -> io::Result<()> {
    if fs::metadata(path)?.dev() == device {
        Ok(())
    } else {
        Err(io::Error::other(
            "filesystem identity changed during measurement",
        ))
    }
}
