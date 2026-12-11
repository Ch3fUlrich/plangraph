use super::*;

fn check_shard_bindings(wrong_job: bool) {
    for (suite, counts, prefix) in [
        ("sqlite", &[3, 4][..], "Python tests, SQLite keeper"),
        ("sqlite", &[3, 4][..], "Python tests, general"),
        (
            "postgres",
            &[3][..],
            "Python tests, Postgres keeper: contract and storage",
        ),
    ] {
        for &count in counts {
            for index in 0..count {
                let dir = tempfile::tempdir().unwrap();
                let first = format!("FAILED {TEST} - first failure\n");
                let second = format!("PASSED {TEST}\n");
                let report = report(77, 1, suite, TEST, "fail-pass");
                let archive = zip_bundles(&[("", report, &first, &second)]);
                let displayed = if wrong_job {
                    (index + count - 1) % count + 1
                } else {
                    index + 1
                };
                let artifact = format!("flake-{suite}-{index}-1");
                let job = format!("{prefix} (shard {displayed} of {count})");
                let mut actions = Actions::new(77, 1, &artifact, &job, first, archive);
                let mut keeper = Keeper::default();
                let (rows, tasks) = watch(dir.path(), &mut actions, &mut keeper, true);
                let context = format!("{artifact} with {job}: {rows:?}");
                assert_eq!(keeper.items.len(), usize::from(!wrong_job), "{context}");
                assert_eq!(tasks.len(), usize::from(wrong_job), "{context}");
                if wrong_job {
                    assert!(
                        rows.iter()
                            .any(|row| row.contains("no unique failed suite job")),
                        "{context}"
                    );
                }
            }
        }
    }
}

#[test]
fn shard_artifact_binds_zero_based_indices_to_one_based_jobs() {
    check_shard_bindings(false);
}

#[test]
fn shard_artifact_refuses_the_wrong_job() {
    check_shard_bindings(true);
}

#[test]
fn windows_artifact_can_carry_two_suites_without_masking_another_red_test() {
    let first = "test sample::retry ... FAILED\n";
    let second = "test sample::retry ... ok\n";
    let bundles = [
        (
            "flake-windows-spawnd/",
            report(77, 1, "windows-spawnd", "sample::retry", "fail-pass"),
            first,
            second,
        ),
        (
            "flake-windows-worker-core/",
            report(77, 1, "windows-worker-core", "sample::retry", "fail-pass"),
            first,
            second,
        ),
    ];
    // upload-artifact v4 uses both input search paths to pick the root, even if only
    // one directory contains a log. The surviving suite keeps its directory prefix.
    for selected in [&bundles[..], &bundles[..1], &bundles[1..]] {
        let dir = tempfile::tempdir().unwrap();
        let mut actions = Actions::new(
            77,
            1,
            "flake-windows-1",
            "Rust spawner and worker core tests on Windows",
            format!("{first}test sample::persistent ... FAILED\n"),
            zip_bundles(selected),
        );
        let mut keeper = Keeper::default();
        let (rows, tasks) = watch(dir.path(), &mut actions, &mut keeper, true);
        assert!(rows.iter().any(|row| row.contains("red run 77")));
        assert_eq!(keeper.items.len(), selected.len());
        for (prefix, report, _, _) in selected {
            let item = keeper
                .items
                .iter()
                .find(|item| item["id"] == report["keeper_items"][0]["key"])
                .unwrap();
            let description = item["description"].as_str().unwrap();
            assert!(description.contains(&format!("{prefix}first.log")));
            assert!(description.contains(&format!("{prefix}second.log")));
        }
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].test, "sample::persistent");
    }
}
