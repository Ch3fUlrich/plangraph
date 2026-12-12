//! Windows sharing modes for the sibling Cargo lease file used by the launcher.
use super::{lease_lock_path, ExclusiveLease};
use std::{fs::OpenOptions, io, os::windows::fs::OpenOptionsExt, path::Path};
use windows_sys::Win32::{
    Foundation::{ERROR_SHARING_VIOLATION, GENERIC_READ, GENERIC_WRITE},
    Storage::FileSystem::FILE_SHARE_READ,
};

/// Take a nonblocking lease that excludes all other holders until the file closes.
pub fn try_exclusive_lease(target: &Path) -> io::Result<Option<ExclusiveLease>> {
    try_lease(target, GENERIC_READ | GENERIC_WRITE, 0)
}

/// Take a nonblocking lease that permits other readers until the file closes.
pub fn try_shared_lease(target: &Path) -> io::Result<Option<ExclusiveLease>> {
    try_lease(target, GENERIC_READ, FILE_SHARE_READ)
}

/// Open the sibling lock file with the same access and sharing modes as `windows_cargo_lease`.
fn try_lease(target: &Path, access: u32, share: u32) -> io::Result<Option<ExclusiveLease>> {
    let path = lease_lock_path(target)?;
    match OpenOptions::new()
        // Rust requires the write flag for OPEN_ALWAYS. access_mode sets the actual access.
        .write(true)
        .create(true)
        .truncate(false)
        .access_mode(access)
        .share_mode(share)
        .open(path)
    {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_and_exclusive_cargo_leases_exclude_each_other() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("cargo-target");
        let first = try_shared_lease(&target).unwrap().unwrap();
        let second = try_shared_lease(&target).unwrap().unwrap();
        assert!(try_exclusive_lease(&target).unwrap().is_none());
        drop(first);
        assert!(try_exclusive_lease(&target).unwrap().is_none());
        drop(second);

        let exclusive = try_exclusive_lease(&target).unwrap().unwrap();
        assert!(try_shared_lease(&target).unwrap().is_none());
        assert!(try_exclusive_lease(&target).unwrap().is_none());
        drop(exclusive);
        assert!(try_shared_lease(&target).unwrap().is_some());
        assert!(lease_lock_path(&target).unwrap().is_file());
    }
}
