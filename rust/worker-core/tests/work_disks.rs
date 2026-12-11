use pg_worker_core::disk_runtime::DiskSpace;
use pg_worker_core::work_disks::{select_with, worktree_disk_with};
use std::{ffi::OsStr, io, path::Path};

#[cfg(target_os = "linux")]
mod builds {
    use super::*;
    use pg_worker_core::cargo_build_target as build;
    use std::{cell::Cell, env::join_paths, fs, os::unix::fs::symlink, path::PathBuf};

    const GIB: u64 = 1 << 30;

    struct Probe {
        mounts: Vec<PathBuf>,
        free: Cell<[u64; 2]>,
        total: Cell<u64>,
        inode: Cell<u64>,
        samples: Cell<usize>,
    }

    impl build::MountProbe for Probe {
        fn mount_points(&self) -> io::Result<Vec<PathBuf>> {
            Ok(self.mounts.clone())
        }

        fn identity(&self, path: &Path) -> io::Result<(u64, u64)> {
            let name = path.file_name().and_then(OsStr::to_str).unwrap_or("");
            let mounted = ["build-a", "build-b", "read-only", "unlisted"].contains(&name);
            Ok((u64::from(mounted), self.inode.get()))
        }

        fn writable(&self, path: &Path, _: bool) -> bool {
            !path.ends_with("read-only")
        }

        fn sample(&self, path: &Path) -> io::Result<DiskSpace> {
            self.samples.set(self.samples.get() + 1);
            Ok(DiskSpace {
                free: self.free.get()[usize::from(path.ends_with("build-b"))],
                total: self.total.get(),
            })
        }
    }

    fn fixture() -> (tempfile::TempDir, Probe) {
        let temp = tempfile::tempdir().unwrap();
        let mounts = ["build-a", "build-b"].map(|name| temp.path().join(name));
        for mount in &mounts {
            fs::create_dir(mount).unwrap();
        }
        (
            temp,
            Probe {
                mounts: mounts.into(),
                free: Cell::new([15 * GIB, 30 * GIB]),
                total: Cell::new(100 * GIB),
                inode: Cell::new(7),
                samples: Cell::new(0),
            },
        )
    }

    fn resolve(
        probe: &Probe,
        list: Option<&OsStr>,
        percent: Option<&str>,
        pin: Option<&build::Placement>,
    ) -> io::Result<build::Placement> {
        let legacy = || Ok(PathBuf::from("/legacy"));
        build::resolve_with(list, percent.map(OsStr::new), pin, legacy, probe)
    }

    #[test]
    fn build_target_chooses_greatest_free_bytes_and_pins_choice() {
        let (_temp, probe) = fixture();
        let list = join_paths(&probe.mounts).unwrap();
        let admit = || resolve(&probe, Some(&list), None, None).unwrap();
        let pin = admit();
        assert_eq!(pin.primary, probe.mounts[1].join("plangraph/cargo-target"));
        assert_eq!(probe.samples.get(), 2);
        probe.free.set([40 * GIB, 15 * GIB]);
        let other = admit();
        assert_eq!(other.mount.as_ref(), Some(&probe.mounts[0]));
        assert_eq!(resolve(&probe, Some(&list), None, Some(&pin)).unwrap(), pin);
        assert_eq!(probe.samples.get(), 5);
        probe.free.set([30 * GIB, 30 * GIB]);
        assert_eq!(admit().primary, other.primary);

        // Exercise descriptor-anchored slot allocation under the saved synthetic mount.
        let directory = |path: &Path| {
            assert!(path.starts_with(pin.mount.as_ref().unwrap()));
            fs::create_dir_all(path)?;
            fs::File::open(path).map(Some)
        };
        let acquire = |run| {
            pg_worker_core::cargo_pool::acquire_check_slot_with(
                &pin.primary,
                2,
                run,
                None,
                directory,
            )
        };
        let lease = acquire("pinned").unwrap();
        assert_eq!(
            lease.path,
            probe.mounts[1].join("plangraph/cargo-target-pool/slot-1")
        );
        assert!(lease.exclusive());
        assert!(!probe.mounts[0].join("plangraph").exists());
        let full = acquire("full").unwrap_err();
        assert_eq!(full.kind(), std::io::ErrorKind::WouldBlock);
        assert!(!pin.primary.exists());
    }

    #[test]
    fn build_target_reports_every_mount_below_floor() {
        let (_temp, probe) = fixture();
        let list = join_paths(&probe.mounts).unwrap();
        let admit = |percent| resolve(&probe, Some(&list), percent, None);
        let (a, b) = (probe.mounts[0].display(), probe.mounts[1].display());
        probe.free.set([4 * GIB, 8 * GIB]);
        assert_eq!(admit(None).unwrap_err().to_string(), format!("disk_low: no work mount meets 5 GiB and 10% free ({a}: 4294967296 of 107374182400 bytes free; {b}: 8589934592 of 107374182400 bytes free)"));
        for (percent, reason) in [
            ("ten", "invalid free percentage"),
            ("0", "free percentage must be in 1..=99"),
            ("100", "free percentage must be in 1..=99"),
        ] {
            assert_eq!(
                admit(Some(percent)).unwrap_err().to_string(),
                format!("disk_low: {reason}")
            );
        }
        probe.free.set([5 * GIB, 10 * GIB]);
        assert_eq!(admit(None).unwrap().mount.as_ref(), Some(&probe.mounts[1]));
        probe.total.set(50 * GIB);
        probe.free.set([5 * GIB, 4 * GIB]);
        assert_eq!(admit(None).unwrap().mount.as_ref(), Some(&probe.mounts[0]));
    }

    #[test]
    fn build_target_skips_dangling_non_mount_and_unwritable_entries() {
        let (temp, mut probe) = fixture();
        let [link, plain, bind, unlisted, read_only] =
            ["link", "plain", "bind", "unlisted", "read-only"].map(|name| temp.path().join(name));
        symlink(temp.path().join("missing"), &link).unwrap();
        for directory in [&plain, &bind, &unlisted, &read_only] {
            fs::create_dir(directory).unwrap();
        }
        probe.mounts.extend([bind.clone(), read_only.clone()]);
        let valid = &probe.mounts[0];
        let list = join_paths([&link, &plain, &bind, &unlisted, &read_only, valid, valid]).unwrap();
        let pin = resolve(&probe, Some(&list), None, None).unwrap();
        let expected = [
            (&link, "work mount unavailable"),
            (&plain, "work mount is not a separate filesystem"),
            (&bind, "work mount is not a separate filesystem"),
            (&unlisted, "work mount is not a separate filesystem"),
            (&read_only, "work mount is not writable"),
        ];
        let skipped = pin
            .skipped
            .iter()
            .map(|row| (&row.mount, row.reason.as_deref().unwrap()));
        assert!(skipped.eq(expected));
        assert_eq!(pin.samples.as_ref().unwrap().len(), 6);
        assert_eq!(probe.samples.get(), 1);
        for directory in [&plain, &bind, &unlisted, &read_only, valid] {
            assert_eq!(directory.read_dir().unwrap().count(), 0);
        }
        probe.inode.set(8);
        let error = resolve(&probe, Some(&list), None, Some(&pin)).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "disk_low: pinned work mount unavailable: {}",
                valid.display()
            )
        );
    }

    #[test]
    fn build_target_uses_legacy_env_only_without_list() {
        let (temp, probe) = fixture();
        let root = temp.path();
        for list in [None, Some(OsStr::new(""))] {
            for config in [None, Some(OsStr::new("relative/target"))] {
                let legacy = || pg_worker_core::cargo_cache::shared_target_from(config, root, root);
                let expected = config.unwrap_or(OsStr::new(".cache/plangraph/cargo-target"));
                let placement = build::resolve_with(list, None, None, legacy, &probe).unwrap();
                assert_eq!(placement.primary, root.join(expected));
                assert!(placement.samples.is_none() && placement.mount.is_none());
            }
        }
        assert!(resolve(&probe, Some(OsStr::new("relative::/")), None, None).is_err());
        assert_eq!(probe.samples.get(), 0);
    }
}

#[test]
fn configured_selection_returns_the_largest_worktree_root_and_reports_every_refusal() {
    let mounts = std::env::join_paths(["/small", "/large"]).unwrap();
    let gib = 1 << 30;
    let sample = |path: &Path| {
        Ok(DiskSpace {
            free: if path == Path::new("/small") {
                10 * gib
            } else {
                20 * gib
            },
            total: 100 * gib,
        })
    };
    let (root, space) = worktree_disk_with(Some(&mounts), None, sample)
        .unwrap()
        .unwrap();
    assert_eq!(root, Path::new("/large/plangraph/worktrees"));
    assert_eq!(space.free, 20 * gib);
    let error = worktree_disk_with(Some(&mounts), Some(OsStr::new("21")), sample)
        .unwrap_err()
        .to_string();
    assert_eq!(error, "disk_low: no work mount meets 5 GiB and 21% free (/small: 10737418240 of 107374182400 bytes free; /large: 21474836480 of 107374182400 bytes free)");
}

#[test]
fn chooses_largest_eligible_mount_and_names_failures() {
    const GIB: u64 = 1 << 30;
    let mounts = [
        Path::new("/build-a"),
        Path::new("/build-b"),
        Path::new("/build-c"),
    ];
    let sample = |path: &Path| match path.to_str().unwrap() {
        "/build-a" => Ok(DiskSpace {
            free: 45 * GIB,
            total: 500 * GIB,
        }),
        "/build-b" => Ok(DiskSpace {
            free: 30 * GIB,
            total: 100 * GIB,
        }),
        _ => Err(io::Error::other("mount unavailable")),
    };
    assert_eq!(select_with(&mounts, 10, sample).unwrap().0, mounts[1]);
    let error = select_with(&[mounts[0], mounts[2]], 10, sample)
        .unwrap_err()
        .to_string();
    assert!(error.starts_with("disk_low:"), "{error}");
    assert!(
        error.contains("/build-a") && error.contains("/build-c"),
        "{error}"
    );
}
