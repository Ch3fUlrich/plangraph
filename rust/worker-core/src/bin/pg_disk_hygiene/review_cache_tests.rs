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
