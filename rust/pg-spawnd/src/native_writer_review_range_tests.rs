/// Review-fix inventory follows the writer history when it merges an integration branch.
#[test]
fn review_regression_fix_inventory_excludes_integrated_commits() {
    let directory = tempfile::tempdir().unwrap();
    let (mut host, _, cwd) = super::sandbox_tests::fixture_host(&directory);
    let git = |args: &[&str]| {
        let result = pg_worker_core::git_test_support::command(&cwd)
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    };
    let commit = |message| {
        git(&["commit", "--allow-empty", "-qm", message]);
        git(&["rev-parse", "HEAD"])
    };
    let base = git(&["rev-parse", "HEAD"]);
    git(&["switch", "-qc", "writer"]);
    let previous = commit("reviewed writer commit");
    let fix = commit("writer fix");
    git(&["switch", "-qc", "alpha", &base]);
    let integrated = commit("integrated work from another writer");
    git(&["switch", "-q", "writer"]);
    git(&["merge", "-q", "--no-ff", "-m", "Merge alpha", "alpha"]);
    let head = commit("another writer fix");
    let prompt = host
        .review_prompt(
            (&base, &previous, &serde_json::Value::Null),
            &head,
            Some((&previous, "previous review")),
            &["openai".into()],
            "Fixture brief",
            "Fixture skill",
        )
        .unwrap();
    assert!(prompt.contains(&format!("- {fix}\n- {head}\n")), "{prompt}");
    assert!(!prompt.contains(&integrated), "{prompt}");
}
