//! Build release artifacts in the admitted shared target and publish them atomically.
use super::{executable, explicit_target, is_executable, plan::Binary};
use crate::atomic;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

/// Build from `source` and hold the target lease through artifact publication.
pub(super) fn with_artifacts<T>(
    repo: &Path,
    source: &Path,
    cargo: &Path,
    args: &[String],
    use_artifacts: impl FnOnce(&Path) -> io::Result<T>,
) -> io::Result<T> {
    let (pin, target) = target(repo)?;
    #[cfg(target_os = "linux")]
    let _lease = pg_worker_core::cargo_cache::build_writer_lease(&pin, &target)?;
    let mut build = Command::new(cargo);
    build
        .current_dir(source.join("rust"))
        .args(args)
        .env("CARGO_TARGET_DIR", &target)
        .env("CARGO_BUILD_BUILD_DIR", &target);
    pin.revalidate()?;
    let status = build.status()?;
    if !status.success() {
        return Err(io::Error::other(format!("release build: {status}")));
    }
    use_artifacts(&target.join("release"))
}

/// Refuse an incomplete build before changing any installed binaries.
pub(super) fn verify_artifacts(artifacts: &Path, binaries: &[Binary]) -> io::Result<()> {
    for (_, name) in binaries {
        let path = artifacts.join(executable(name));
        if !is_executable(&path) {
            return Err(io::Error::other(format!(
                "missing build artifact {}",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Resolve and validate a local build target without creating or leasing it.
pub(super) fn target(
    repo: &Path,
) -> io::Result<(pg_worker_core::cargo_build_target::Placement, PathBuf)> {
    let pin = pg_worker_core::cargo_build_target::resolve_child()?;
    let expected = absolute_target(&pin.primary)?;
    let explicit = absolute_target(&explicit_target(repo)?)?;
    let target = pg_worker_core::cargo_cache::require_writer_target(
        repo,
        Some(explicit.as_os_str()),
        &expected,
    )?;
    Ok((pin, target))
}

/// Resolve an admitted target with any existing symlinks before validating its placement.
fn absolute_target(path: &Path) -> io::Result<PathBuf> {
    let mut target = PathBuf::new();
    for part in path.components() {
        if part == std::path::Component::ParentDir {
            target.pop();
        } else {
            target.push(part);
            if target.is_absolute() && target.try_exists()? {
                target = target.canonicalize()?;
            }
        }
    }
    Ok(target)
}

/// Publish one executable by same-directory replacement and return the installed digest.
pub(super) fn publish(
    source: &Path,
    destination: &Path,
    expected: Option<&str>,
) -> io::Result<String> {
    let mut input = fs::File::open(source)?;
    let mut digest = Sha256::new();
    let mut installed_digest = String::new();
    atomic::publish_executable_with(destination, |staged| {
        let mut buffer = [0; 64 * 1024];
        loop {
            let count = input.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            let bytes = &buffer[..count];
            staged.write_all(bytes)?;
            digest.update(bytes);
        }
        installed_digest = format!("{:x}", digest.finalize());
        if expected.is_some_and(|expected| expected != installed_digest) {
            return Err(io::Error::other(format!(
                "build artifact changed: {}",
                source.display()
            )));
        }
        Ok(())
    })?;
    if !is_executable(destination) {
        return Err(io::Error::other(format!(
            "{} is not executable",
            destination.display()
        )));
    }
    Ok(installed_digest)
}
