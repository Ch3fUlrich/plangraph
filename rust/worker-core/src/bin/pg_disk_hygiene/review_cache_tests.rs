use super::{tests::slot, *};
use std::{fs, time::Duration};

#[test]
fn execute_with_caps_legacy_review_target_oldest_first_and_respects_its_lease() {
    use std::os::unix::fs::MetadataExt;

    let fixture = tempfile::tempdir().unwrap();
    let path = |name: &str| fixture.path().join(name);
    let repo = path("repo");
    fs::create_dir(&repo).unwrap();
    pg_worker_core::host_command::output(
        pg_worker_core::git_test_support::command(&repo).args(["init", "-q"]),
        Duration::from_secs(10),
    )
    .unwrap();
    fs::write(path("pins.json"), "[]").unwrap();
    let target = path("tmp/plangraph-review-shared-cargo-target");
    let unrelated = path("tmp/unrelated");
    slot(&target);
    slot(&unrelated);
    fs::write(unrelated.join("debug/current"), "unrelated active output").unwrap();
    let build = target.join("debug/build");
    let newest = build.join("foo-2222222222222222");
    fs::rename(
        build.join("foo-1111111111111111"),
        build.join("foo-3333333333333333"),
    )
    .unwrap();
    let younger = build.join("foo-3333333333333333");
    let oldest = build.join("foo-1111111111111111");
    let now = SystemTime::now();
    for (dir, bytes, age) in [
        (&younger, 64 * 1024, 7200),
        (&newest, 4 * 1024, 60),
        (&oldest, 16 * 1024, 10800),
    ] {
        fs::create_dir_all(dir).unwrap();
        let output = dir.join("output");
        fs::write(&output, vec![1; bytes]).unwrap();
        for p in [&output, dir] {
            fs::File::open(p)
                .unwrap()
                .set_modified(now - Duration::from_secs(age))
                .unwrap();
        }
    }
    let allocated = || {
        [&oldest, &younger, &newest]
            .map(|unit| fs::metadata(unit.join("output")).map_or(0, |meta| meta.blocks() * 512))
    };
    let run = || {
        let args = [
            "--repo",
            repo.to_str().unwrap(),
            "--pins",
            path("pins.json").to_str().unwrap(),
            "--root",
            path("tmp").to_str().unwrap(),
            "--alarm-free-bytes",
            "1",
            "--cleanup-free-bytes",
            "2",
            "--shared-target-cap-bytes",
            "73728",
            "--apply",
        ]
        .map(str::to_owned);
        execute_with(
            &args,
            fixture.path(),
            &path("home"),
            &path("units"),
            vec![],
            &Budget::new(Instant::now(), &Instant::now),
            Duration::ZERO,
            |_| Ok(HygieneInventory::default()),
            |_| {
                Ok(disk_runtime::DiskSpace {
                    free: 100,
                    total: 100,
                })
            },
            || Ok((vec![path("tmp")], vec![], None)),
            Default::default(),
        )
        .unwrap()
    };
    let before = allocated();
    let lease = pg_worker_core::cargo_cache::try_shared_lease(&target)
        .unwrap()
        .unwrap();
    let held = run();
    assert_eq!(allocated(), before, "{held:?}");
    drop(lease);
    let swept = run();
    println!("legacy review cache allocated payload (oldest, largest, newest): {before:?} -> {:?}; leased actions {:?}; unleased actions {:?}", allocated(), held.summary.actions, swept.summary.actions);
    assert!(unrelated
        .join("debug/build/foo-1111111111111111/output")
        .exists());
    assert!(!oldest.exists(), "{swept:?}");
    assert_eq!(allocated(), [0, before[1], before[2]], "{swept:?}");
}

#[test]
fn fourth_pass_ranks_ordinary_variants_by_size_and_legacy_variants_by_age() {
    let (fixture, repo, trees) = super::pressure_tests::support::fixture();
    let root = fixture.path();
    let scratch = root.join("scratch");
    let ordinary = root.join("pool/ordinary");
    let legacy = scratch.join("plangraph-review-shared-cargo-target");
    let unrelated = scratch.join("unrelated");
    for target in [&ordinary, &legacy, &unrelated] {
        slot(target);
        // Three bounded ranking passes cannot reach this fresh file. The third
        // pass's full proof marks the profile young and unlocks variant discovery.
        let deep = target.join("debug/deps/a/b/c/d/e/f/g/h");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("live"), "fixture").unwrap();
        let old = SystemTime::now() - Duration::from_secs(10000);
        for dir in deep.ancestors().take_while(|dir| *dir != target) {
            fs::File::open(dir).unwrap().set_modified(old).unwrap();
        }
        fs::File::open(target).unwrap().set_modified(old).unwrap();
        fs::remove_dir_all(target.join("debug/build/foo-1111111111111111")).unwrap();
        fs::remove_dir_all(target.join("debug/build/foo-2222222222222222")).unwrap();
        fs::File::open(target.join("debug/build"))
            .unwrap()
            .set_modified(old)
            .unwrap();
    }

    let now = SystemTime::now();
    let age_unit = |unit: &Path, seconds| {
        for path in [unit.to_path_buf(), unit.join("output")] {
            fs::File::open(path)
                .unwrap()
                .set_modified(now - Duration::from_secs(seconds))
                .unwrap();
        }
    };
    let unit = |target: &Path, id: u64, kib: usize, age| {
        let path = target.join(format!("debug/build/foo-{id:016x}"));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("output"), vec![1; kib * 1024]).unwrap();
        age_unit(&path, age);
        path
    };
    let ordinary_small = unit(&ordinary, 1, 16, 11000);
    let ordinary_large = unit(&ordinary, 2, 64, 9000);
    let ordinary_new = unit(&ordinary, 3, 4, 8000);
    let legacy_first = unit(&legacy, 1, 16, 12000);
    let legacy_small = unit(&legacy, 2, 16, 90);
    let legacy_large = unit(&legacy, 3, 64, 60);
    let legacy_new = unit(&legacy, 4, 4, 30);
    let payload = |units: &[&Path]| {
        use std::os::unix::fs::MetadataExt;
        units
            .iter()
            .map(|unit| fs::metadata(unit.join("output")).map_or(0, |meta| meta.blocks() * 512))
            .sum::<u64>()
    };
    let ordinary_units: [&Path; 3] = [&ordinary_small, &ordinary_large, &ordinary_new];
    let legacy_units: [&Path; 4] = [&legacy_first, &legacy_small, &legacy_large, &legacy_new];
    let before = [payload(&ordinary_units), payload(&legacy_units)];
    for target in [&ordinary, &legacy] {
        fs::File::open(target.join("debug/build"))
            .unwrap()
            .set_modified(now - Duration::from_secs(9000))
            .unwrap();
    }
    let held = pg_worker_core::cargo_cache::try_shared_lease(&unrelated)
        .unwrap()
        .unwrap();
    let pins = root.join("pins.json");
    fs::write(&pins, "[]").unwrap();
    let args = [
        "--repo",
        repo.to_str().unwrap(),
        "--root",
        trees.to_str().unwrap(),
        "--pins",
        pins.to_str().unwrap(),
        "--shared-target-cap-bytes",
        "73728",
        "--apply",
    ]
    .map(str::to_owned);
    let aged = std::cell::Cell::new(false);
    let start = Instant::now();
    let clock = || start;
    let mut budget = Budget::new(start, &clock);
    budget.candidate_entries = 2;
    let report = execute_with(
        &args,
        root,
        &root.join("home"),
        &root.join("units"),
        vec![],
        &budget,
        Duration::ZERO,
        |_| Ok(HygieneInventory::default()),
        |_| {
            if !legacy_first.exists() && !aged.replace(true) {
                // Pass three freed the only eligible legacy unit. Publish two
                // more for the same refresh that discovers the ordinary units.
                age_unit(&legacy_small, 10000);
                age_unit(&legacy_large, 9000);
            }
            Ok(disk_runtime::DiskSpace {
                free: 100 << 30,
                total: 100 << 30,
            })
        },
        || Ok((vec![scratch.clone()], vec![ordinary.clone()], None)),
        Default::default(),
    )
    .unwrap();
    drop(held);

    let actions = &report.summary.actions;
    println!("mixed cap evictions: {actions:?}");
    println!(
        "mixed cap allocated payload (ordinary, legacy): {before:?} -> {:?}",
        [payload(&ordinary_units), payload(&legacy_units)]
    );
    let evictions: Vec<_> = actions
        .iter()
        .filter(|action| action.contains("pool_evict"))
        .collect();
    assert_eq!(evictions.len(), 3, "{report:?}");
    for (action, expected) in evictions
        .iter()
        .zip([&legacy_first, &ordinary_large, &legacy_small])
    {
        assert!(action.contains(expected.to_str().unwrap()), "{report:?}");
        assert!(!expected.exists());
    }
    for path in [&ordinary_small, &ordinary_new, &legacy_large, &legacy_new] {
        assert!(path.join("output").is_file());
    }
    assert!(unrelated.join("debug/deps/a/b/c/d/e/f/g/h/live").is_file());
}

#[test]
fn pressure_reclaims_displaced_default_cache_and_its_idle_pool_slot() {
    let (fixture, repo, trees) = super::pressure_tests::support::fixture();
    let home = fixture.path();
    let legacy = home.join(".cache/plangraph/cargo-target");
    let pool = pg_worker_core::cargo_pool::pool_root(&legacy).unwrap();
    let idle = pool.join("slot-1");
    let busy = pool.join("slot-2");
    let mount = home.join("fixture-build-mount");
    let mounted = mount.join("target");
    for target in [&legacy, &idle, &busy, &mounted] {
        slot(target);
    }
    use std::os::unix::fs::MetadataExt;
    let meta = mount.metadata().unwrap();
    let inventory = vec![BuildRoot {
        mount,
        primary: mounted.clone(),
        device: meta.dev(),
        inode: meta.ino(),
        writable: true,
    }];
    let _lease = pg_worker_core::cargo_cache::try_shared_lease(&busy)
        .unwrap()
        .unwrap();
    let pins = home.join("pins.json");
    fs::write(&pins, "[]").unwrap();
    let args = [
        "--repo",
        repo.to_str().unwrap(),
        "--root",
        trees.to_str().unwrap(),
        "--pins",
        pins.to_str().unwrap(),
        "--alarm-free-bytes",
        "1",
        "--cleanup-free-bytes",
        "2",
        "--apply",
    ]
    .map(str::to_owned);
    let report = execute_with(
        &args,
        home,
        home,
        &home.join("units"),
        vec![],
        &Budget::new(Instant::now(), &Instant::now),
        Duration::ZERO,
        |_| Ok(HygieneInventory::default()),
        |_| {
            Ok(disk_runtime::DiskSpace {
                free: 0,
                total: 100,
            })
        },
        || Ok((vec![], vec![mounted], None)),
        (inventory, vec![]),
    )
    .unwrap();
    assert!(
        legacy.is_dir() && !legacy.join("debug").exists(),
        "{report:?}"
    );
    assert!(idle.is_dir() && !idle.join("debug").exists(), "{report:?}");
    assert!(busy.join("debug").exists());
    assert!(
        report
            .kept
            .iter()
            .any(|row| row.path.starts_with(&busy) && row.reason == "leased"),
        "{report:?}"
    );
}
