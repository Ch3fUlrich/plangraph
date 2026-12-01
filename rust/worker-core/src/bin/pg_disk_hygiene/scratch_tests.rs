use super::*;
use pg_worker_core::{
    disk_hygiene::Layout,
    disk_runtime::{disk_space, disk_usage},
};

pub(super) fn mark_pytest(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let user = path.join("pytest-of-fixture");
    let current = user.join("pytest-0");
    fs::create_dir_all(&current).unwrap();
    let marker = user.join("pytest-current");
    std::os::unix::fs::symlink(&current, &marker).unwrap();
    let name = std::ffi::CString::new(marker.as_os_str().as_bytes()).unwrap();
    let at = libc::timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    // SAFETY: name is terminated and the times array has two initialized entries.
    let result = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            name.as_ptr(),
            [at, at].as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    assert_eq!(result, 0, "{}", io::Error::last_os_error());
}

#[test]
fn round2_unmarked_dead_pid_directory_does_not_get_pytest_exceptions() {
    let (tmp, repo, _) = support::fixture();
    let shm = tmp.path().join("shm");
    let survivor = shm.join("pg999999999-project");
    let marked = shm.join("pg999999999-fixtures");
    let lost_marker = shm.join("pg999999999-lost-marker");
    let old = SystemTime::now() - Duration::from_secs(7 * 3600);
    for path in [&survivor, &marked, &lost_marker] {
        fs::create_dir_all(path.join("project")).unwrap();
        support::git(&path.join("project"), &["init", "-q"]);
        if path != &survivor {
            mark_pytest(path);
        }
        age_tree(path, old);
    }

    let layout = Layout {
        repo: &repo,
        roots: &[],
        scratch: &[],
        shared: &[],
        home: tmp.path(),
        cache: Some(&tmp.path().join("absent")),
        shm: Some(&shm),
        cap: 1,
    };
    let start = Instant::now();
    let clock = || start;
    let budget = Budget::new(start, &clock);
    let mut report = HygieneReport::new(Duration::ZERO, false);
    let limits = Thresholds {
        cleanup_free_bytes: 1,
        alarm_free_bytes: 1,
    };
    let found = layout
        .discover(&mut report, &budget, limits, disk_space, None)
        .unwrap();
    assert!(found.iter().any(|item| item.path == lost_marker));
    fs::remove_file(lost_marker.join("pytest-of-fixture/pytest-current")).unwrap();
    age_tree(&lost_marker, old);
    let checks = ReclaimChecks {
        inventory: &|_| Ok(HygieneInventory::default()),
        protection: &|item, end| layout.protection(item, tmp.path(), end),
        space: &disk_usage,
    };
    assert!(reclaim(&mut report, found, &budget, &checks));
    assert!(survivor.join("project/.git/HEAD").is_file(), "{report:?}");
    assert!(!marked.exists(), "{report:?}");
    assert!(lost_marker.is_dir(), "{report:?}");
    assert!(report
        .kept
        .iter()
        .any(|item| item.path == lost_marker && item.reason == "unrecognized"));
}

#[test]
fn selector_scratch_reclaim_uses_the_selector_lease_marker() {
    use std::os::unix::fs::DirBuilderExt;

    let (tmp, repo, _) = support::fixture();
    let scratch = [tmp.path().join("scratch")];
    fs::create_dir(&scratch[0]).unwrap();
    let valid = scratch[0].join("pg-affected-valid");
    let invalid = scratch[0].join("pg-affected-invalid");
    for (target, marker) in [
        (&valid, "plangraph-affected-pytest-v1\n"),
        (&invalid, "other lease\n"),
    ] {
        fs::DirBuilder::new().mode(0o700).create(target).unwrap();
        fs::write(target.join(".lease"), marker).unwrap();
        fs::create_dir(target.join("pytest-0")).unwrap();
        age_tree(target, SystemTime::now() - Duration::from_secs(7 * 3600));
    }

    let layout = Layout {
        repo: &repo,
        roots: &[],
        scratch: &scratch,
        shared: &[],
        home: tmp.path(),
        cache: Some(&tmp.path().join("absent")),
        shm: None,
        cap: 1,
    };
    let start = Instant::now();
    let clock = || start;
    let budget = Budget::new(start, &clock);
    let mut report = HygieneReport::new(Duration::ZERO, false);
    let limits = Thresholds {
        cleanup_free_bytes: 1,
        alarm_free_bytes: 1,
    };
    let found = layout
        .discover(&mut report, &budget, limits, disk_space, None)
        .unwrap();
    for target in [&valid, &invalid] {
        assert!(found.iter().any(|item| &item.path == target));
    }
    let checks = ReclaimChecks {
        inventory: &|_| Ok(HygieneInventory::default()),
        protection: &|item, end| layout.protection(item, tmp.path(), end),
        space: &disk_usage,
    };
    assert!(reclaim(&mut report, found, &budget, &checks));
    assert!(!valid.exists(), "{report:?}");
    assert!(invalid.is_dir(), "{report:?}");
    assert!(report
        .kept
        .iter()
        .any(|item| item.path == invalid && item.reason == "unrecognized"));
}

#[test]
fn round2_separately_mounted_shm_uses_the_stable_root_after_reclaim() {
    let (tmp, repo, _) = support::fixture();
    let shm = tempfile::tempdir_in("/dev/shm").unwrap();
    let dev = shm.path().metadata().unwrap().dev();
    assert_ne!(
        dev,
        tmp.path().metadata().unwrap().dev(),
        "fixture needs separate devices"
    );
    let runs = ["pg999999999-one", "pg999999999-two"].map(|name| shm.path().join(name));
    for run in &runs {
        mark_pytest(run);
    }
    // Reclaim the first discovered candidate first, so sampling its path would lose the second.
    let first = fs::read_dir(shm.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(first.join("data"), [1u8; 65_536]).unwrap();
    for run in &runs {
        age_tree(run, SystemTime::now() - Duration::from_secs(7 * 3600));
    }
    let layout = Layout {
        repo: &repo,
        roots: &[],
        scratch: &[],
        shared: &[],
        home: tmp.path(),
        cache: Some(&tmp.path().join("absent")),
        shm: Some(shm.path()),
        cap: 1,
    };
    let start = Instant::now();
    let clock = || start;
    let budget = Budget::new(start, &clock);
    let mut report = HygieneReport::new(Duration::ZERO, false);
    let limits = Thresholds {
        cleanup_free_bytes: 1,
        alarm_free_bytes: 1,
    };
    let found = layout
        .discover(&mut report, &budget, limits, disk_space, None)
        .unwrap();
    let samples = RefCell::new(vec![]);
    let checks = ReclaimChecks {
        inventory: &|_| Ok(HygieneInventory::default()),
        protection: &|item, end| layout.protection(item, tmp.path(), end),
        space: &|path| {
            samples.borrow_mut().push(path.to_path_buf());
            disk_usage(path)
        },
    };
    assert!(reclaim(&mut report, found, &budget, &checks));
    assert!(runs.iter().all(|run| !run.exists()), "{report:?}");
    assert_eq!(report.devices[&dev].root, shm.path());
    assert_eq!(*samples.borrow(), [shm.path(), shm.path()]);
}
