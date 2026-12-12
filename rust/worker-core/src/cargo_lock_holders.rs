//! Best-effort diagnostics for a refused exclusive Cargo-cache lease.
use std::path::Path;

/// Describe observed holders without using the diagnostic to authorize reclamation.
pub(super) fn preflight_refusal(target: &Path) -> String {
    #[cfg(target_os = "linux")]
    if let Some(pids) =
        linux::holder_pids(Path::new("/proc"), target).filter(|pids| !pids.is_empty())
    {
        let ids: Vec<_> = pids.iter().map(u32::to_string).collect();
        return format!("cache lease held (holder pid {})", ids.join(", "));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = target;
    "cache lease held (holder pid unavailable)".into()
}

#[cfg(target_os = "linux")]
mod linux {
    use crate::{cargo_cache::lease_lock_path, run::group_unix::proc_start_time};
    use std::{
        collections::BTreeSet,
        fs::{self, File},
        io::{BufRead, BufReader},
        os::unix::fs::MetadataExt,
        path::Path,
    };

    type Identity = (u32, u32, u64);

    /// Select live flock owners for the lease's exact device and inode.
    pub(super) fn holder_pids(proc_root: &Path, target: &Path) -> Option<BTreeSet<u32>> {
        let lease = fs::metadata(lease_lock_path(target).ok()?).ok()?;
        let identity = (
            libc::major(lease.dev()),
            libc::minor(lease.dev()),
            lease.ino(),
        );
        let snapshot = BufReader::new(File::open(proc_root.join("locks")).ok()?);
        Some(
            snapshot
                .lines()
                .map_while(Result::ok)
                .filter_map(|line| flock_owner(&line, identity))
                .filter(|&pid| confirmed(proc_root, pid, identity))
                .collect(),
        )
    }

    /// Parse held flock rows; a blocked request has an intervening arrow.
    fn flock_owner(row: &str, wanted: Identity) -> Option<u32> {
        let mut fields = row.split_ascii_whitespace();
        fields.next()?;
        if fields.next()? != "FLOCK"
            || fields.next()? != "ADVISORY"
            || !matches!(fields.next()?, "READ" | "WRITE")
        {
            return None;
        }
        let pid = fields.next()?.parse::<u32>().ok().filter(|&pid| pid != 0)?;
        let mut device_inode = fields.next()?.split(':');
        let major = u32::from_str_radix(device_inode.next()?, 16).ok()?;
        let minor = u32::from_str_radix(device_inode.next()?, 16).ok()?;
        let inode = device_inode.next()?.parse().ok()?;
        ((major, minor, inode) == wanted).then_some(pid)
    }

    /// Corroborate the snapshot using a live descriptor and a stable process start time.
    fn confirmed(proc_root: &Path, pid: u32, identity: Identity) -> bool {
        let Some(start) = proc_start_time(proc_root, pid) else {
            return false;
        };
        let fdinfo = proc_root.join(pid.to_string()).join("fdinfo");
        let Ok(descriptors) = fs::read_dir(fdinfo) else {
            return false;
        };
        descriptors.flatten().any(|fd| {
            fs::read_to_string(fd.path()).is_ok_and(|text| {
                text.lines().any(|line| {
                    line.strip_prefix("lock:")
                        .and_then(|row| flock_owner(row, identity))
                        == Some(pid)
                })
            })
        }) && proc_start_time(proc_root, pid) == Some(start)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// A real matching descriptor distinguishes its owner from waiters and stale snapshots.
        #[test]
        fn cargo_lock_holders_require_matching_flock_descriptors() {
            let root = tempfile::tempdir().unwrap();
            let proc_root = root.path().join("proc");
            let target = root.path().join("cargo-target");
            let lease = lease_lock_path(&target).unwrap();
            fs::write(&lease, "").unwrap();
            let metadata = fs::metadata(lease).unwrap();
            let key = format!(
                "{:x}:{:x}:{}",
                libc::major(metadata.dev()),
                libc::minor(metadata.dev()),
                metadata.ino()
            );
            let locks = format!(
                "1: FLOCK ADVISORY READ 42 {key} 0 EOF\n\
                 1: -> FLOCK ADVISORY WRITE 43 {key} 0 EOF\n\
                 2: FLOCK ADVISORY READ 44 {key} 0 EOF\n\
                 3: POSIX ADVISORY READ 45 {key} 0 EOF\n"
            );
            for pid in [42, 43, 44, 45] {
                let process = proc_root.join(pid.to_string());
                fs::create_dir_all(process.join("fdinfo")).unwrap();
                fs::write(
                    process.join("stat"),
                    format!("{pid} (fixture) S {}123", "0 ".repeat(18)),
                )
                .unwrap();
                let descriptor_key = if pid == 44 { "00:00:1" } else { &key };
                fs::write(
                    process.join("fdinfo/3"),
                    format!("lock: 1: FLOCK ADVISORY READ {pid} {descriptor_key} 0 EOF\n"),
                )
                .unwrap();
            }
            fs::write(proc_root.join("locks"), locks).unwrap();
            assert_eq!(holder_pids(&proc_root, &target), Some(BTreeSet::from([42])));
        }
    }
}
