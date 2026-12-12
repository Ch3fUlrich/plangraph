use super::*;

#[test]
fn reruns_on_one_train_do_not_promote_a_test_but_two_distinct_trains_do() {
    let test = "tests/test_ci_select_rust_inputs.py::test_repo_rust_inputs_are_classified";
    let mut observations = BTreeMap::new();
    note(&mut observations, 1, test);
    note(&mut observations, 1, test);
    assert!(promoted(&observations).is_empty());
    note(&mut observations, 2, test);
    assert_eq!(promoted(&observations), BTreeSet::from([test.to_owned()]));
}

#[test]
fn recent_train_failures_include_first_sightings_and_keep_older_recurring_cases() {
    let mut observations = RepoFailures::new();
    let old_single = "tests/test_one.py::test_old";
    let old_recurring = "tests/test_one.py::test_recurring";
    note(&mut observations, 1, old_single);
    note(&mut observations, 1, old_recurring);
    note(&mut observations, 2, old_recurring);
    for pr in 3..=12 {
        note(
            &mut observations,
            pr,
            &format!("tests/test_one.py::test_{pr}"),
        );
    }
    note(
        &mut observations,
        12,
        "pg-spawnd::agy_quota tests::quota_refresh",
    );
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join(".local/state/plangraph/ci-watch");
    std::fs::create_dir_all(&state).unwrap();
    let rows = super::super::Reruns {
        train_failures: BTreeMap::from([("example/repo".into(), observations)]),
        ..Default::default()
    };
    super::super::save(&state.join("reruns.json"), &rows).unwrap();
    let selection = super::super::train_regressions(home.path(), "example/repo").unwrap();
    assert_eq!(selection.len(), 12);
    assert!(!selection.contains(old_single));
    assert!(selection.contains(old_recurring));
    assert!(selection.contains("tests/test_one.py::test_12"));
    assert!(selection.contains("pg-spawnd::agy_quota tests::quota_refresh"));
}
