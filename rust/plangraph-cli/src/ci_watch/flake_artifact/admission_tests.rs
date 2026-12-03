use super::*;

#[test]
fn unproved_origins_use_the_ordinary_red_path_without_a_download() {
    let passing = format!("PASSED {TEST}\n");
    let same_repo = || Actions::sqlite(77, 1, 1, "fail-pass", &passing);
    let mut cases = [
        same_repo(),
        same_repo(),
        same_repo(),
        same_repo(),
        same_repo(),
    ];
    // A branch called main supplies no repository identity.
    cases[0].run["head_repository"]["full_name"] = json!("fork/plangraph");
    cases[1].run["head_repository"] = Value::Null;
    cases[2].run["head_repository"]["id"] = json!(REPO_ID + 1);
    cases[3].run["repository"]["full_name"] = json!("other/plangraph");
    cases[4].artifacts[0]["workflow_run"]["head_repository_id"] = json!(REPO_ID + 1);
    for mut actions in cases {
        let dir = tempfile::tempdir().unwrap();
        let mut keeper = Keeper::default();
        let (_, tasks) = watch(dir.path(), &mut actions, &mut keeper, true);
        assert_eq!(actions.downloads, 0);
        assert!(keeper.items.is_empty());
        assert_eq!(tasks.len(), 1);
        assert!(!dir.path().join(STATE).exists());
    }
}

#[test]
fn lesson_cap_defers_unseen_evidence_and_resumes_it_on_the_next_scan() {
    let dir = tempfile::tempdir().unwrap();
    let mut keeper = Keeper::default();
    let mut actions = Actions::sqlite(77, 1, 1, "fail-pass", "");
    let tests: Vec<_> = (0..15)
        .map(|n| format!("tests/test_sample.py::test_fixture_{n:02}"))
        .collect();
    let mut evidence = report(77, 1, "sqlite", TEST, "fail-pass");
    evidence["keeper_items"] = json!(tests
        .iter()
        .map(|id| json!({"key": producer::key("sqlite", id), "project": "plangraph"}))
        .collect::<Vec<_>>());
    evidence["tests"] = json!(tests
        .iter()
        .map(|id| json!({"id": id, "first": "failed", "second": "passed", "flaky": true}))
        .collect::<Vec<_>>());
    let first: String = tests.iter().map(|id| format!("FAILED {id}\n")).collect();
    let second: String = tests.iter().map(|id| format!("PASSED {id}\n")).collect();
    actions.archive = zip_bundles(&[("", evidence, &first, &second)]);
    actions.artifacts[0]["size_in_bytes"] = json!(actions.archive.len());
    actions.job_log = first;

    let (rows, tasks) = watch(dir.path(), &mut actions, &mut keeper, true);
    assert_eq!(keeper.items.len(), 10);
    assert_eq!(tasks.len(), 5);
    assert!(rows.iter().any(|row| row.contains("flake lesson cap")));
    let ledger: Ledger = read(&dir.path().join(STATE)).unwrap();
    assert_eq!(ledger.lessons.len(), 10);

    let (_, tasks) = watch(dir.path(), &mut actions, &mut keeper, true);
    assert_eq!(keeper.items.len(), 15);
    assert!(tasks.is_empty());
    assert_eq!(actions.downloads, 2);
    watch(dir.path(), &mut actions, &mut keeper, true);
    assert_eq!(actions.downloads, 2);
}

#[test]
fn legacy_pending_lesson_waits_for_fresh_repository_proof() {
    let dir = tempfile::tempdir().unwrap();
    let retry = format!("PASSED {TEST}\n");
    let mut keeper = Keeper::default();
    let mut actions = Actions::sqlite(77, 1, 1, "fail-pass", &retry);
    watch(dir.path(), &mut actions, &mut keeper, false);
    let path = dir.path().join(STATE);
    let mut legacy: Value = read(&path).unwrap();
    legacy["lessons"][producer::key("sqlite", TEST)]
        .as_object_mut()
        .unwrap()
        .remove("verified_repo");
    let previous_cache = legacy["archives"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone();
    legacy["archives"] = json!({format!("{REPO}:77:1:{SHA}"): previous_cache});
    save(&path, &legacy).unwrap();

    actions.run["head_repository"] = Value::Null;
    let (_, tasks) = watch(dir.path(), &mut actions, &mut keeper, true);
    assert!(keeper.items.is_empty());
    assert_eq!(
        tasks.len(),
        1,
        "legacy corroboration suppressed the failure"
    );
    assert_eq!(actions.downloads, 1);

    actions.run["head_repository"] = json!({"id": REPO_ID, "full_name": REPO});
    let (_, tasks) = watch(dir.path(), &mut actions, &mut keeper, true);
    assert_eq!(keeper.items.len(), 1);
    assert!(tasks.is_empty());
    assert_eq!(actions.downloads, 2);
}
