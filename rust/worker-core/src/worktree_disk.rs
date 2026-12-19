//! Reclaim legacy per-worktree Cargo output during the worktree sweep.
use std::{fs, io, path::Path};

/// Reclaim a terminal worktree's local Cargo output under its target lease.
pub(crate) fn remove_legacy_target(worktree: &Path) -> io::Result<()> {
    let rust = worktree.join("rust");
    match fs::symlink_metadata(&rust) {
        Ok(meta) if !meta.is_dir() => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        _ => {}
    }
    let target = rust.join("target");
    let repo = crate::cleanup_policy::enclosing_repo(worktree)?;
    match fs::symlink_metadata(&target) {
        Ok(meta) if meta.is_dir() => {
            let checkout = worktree.canonicalize()?;
            let target = checkout.join("rust/target");
            let lock_path = crate::cargo_cache::lease_lock_path(&target)?;
            let busy = || {
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "worktree Cargo target is busy or process evidence unavailable",
                )
            };
            #[cfg(target_os = "linux")]
            let _lease = crate::cargo_cache::try_mounted_lease(&target, true)?.ok_or_else(busy)?;
            #[cfg(not(target_os = "linux"))]
            let _lease = crate::cargo_cache::try_exclusive_lease(&target)?.ok_or_else(busy)?;
            let removed = crate::cargo_pool_trim::remove_guarded_if(
                worktree,
                &target,
                true,
                (repo, None, "legacy-worktree-target"),
                |path| {
                    crate::cargo_pool_trim::same_target_directory(path, &meta)
                        && crate::cargo_pool_trim::no_references_except_lease(&checkout, &lock_path)
                },
            )?;
            removed.then_some(()).ok_or_else(busy)
        }
        Ok(_) => {
            crate::cleanup_policy::remove(&target, repo, None, "legacy-worktree-target", || {
                fs::remove_file(&target)
            })
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
#[path = "worktree_disk_tests.rs"]
mod tests;
