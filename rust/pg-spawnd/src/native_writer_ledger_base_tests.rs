use super::*;

#[test]
fn writer_ledger_uses_only_proven_clean_main_for_initial_line_attribution() {
    const FIXTURE: &str = "PG_NATIVE_LEDGER_BASE_FIXTURE";
    let Some(root) = std::env::var_os(FIXTURE) else {
        let root = tempfile::tempdir().unwrap();
        let name = std::thread::current();
        let mut child = Command::new(std::env::current_exe().unwrap());
        pg_worker_core::git_test_support::configure(&mut child, root.path());
        let result = child
            .args(["--exact", name.name().unwrap(), "--nocapture"])
            .env(FIXTURE, root.path())
            .output()
            .unwrap();
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    };
    let state = PathBuf::from(root);
    let repo = state.join("repo");
    let run = state.join("runs/run-ledgerbase");
    fs::create_dir(&repo).unwrap();
    fs::create_dir_all(&run).unwrap();
    let mut host = Host {
        cargo_slot: Default::default(),
        fixture_build: Default::default(),
        lab: Default::default(),
        repo: repo.clone(),
        cwd: repo.clone(),
        run_id: "run-ledgerbase".into(),
        reviews: state.join("reviews"),
        record_path: run.join("record.json"),
        base_ref: "refs/heads/main".into(),
        tool_path: std::env::var("PATH").unwrap(),
        effort: WRITER_EFFORT.into(),
        state,
        brief: "brief".into(),
        push_ref: None,
        fast_checks_stand_in: None,
        reviews_started: 0,
        review_override: None,
        review_cli: vec!["false".into()],
        python_src: None,
    };
    host.git(&["init", "-q", "-b", "main"]).unwrap();
    host.git(&["commit", "-qm", "admitted base", "--allow-empty"])
        .unwrap();
    let base = host.head().unwrap();
    let commit_file = |host: &Host, path: &str, message: &str| {
        fs::write(repo.join(path), "one line\n").unwrap();
        host.git(&["add", "--", path]).unwrap();
        host.git(&["commit", "-qm", message]).unwrap();
        host.git(&["rev-parse", "HEAD"]).unwrap()
    };
    let main = commit_file(&host, "fresh.txt", "upstream");
    host.git(&["checkout", "-qb", "topic", &base]).unwrap();
    commit_file(&host, "partial.txt", "partial work");
    let unmerged = commit_file(&host, "writer.txt", "writer work");
    host.git(&["merge", "--no-edit", &main]).unwrap();
    let previous = host.head().unwrap();
    let head = commit_file(
        &host,
        "writer-last.txt",
        "writer completion\n\nPlan-Item: plangraph:FIXTURE",
    );
    let record = json!({
        "run_id": host.run_id, "started": 60, "ended": 120, "exit_code": 0,
        "base_sha": base, "final_head": head, "item_key": "plangraph:FIXTURE",
        "review_base": {"head": head, "base": base, "mode": "clean",
                        "main": main, "observed_main": main},
        "review": {"head": head, "verdict": "ACCEPT"}
    });
    let assert_lines = |case: &str, record: &Value, expected: u64| {
        let row = host.ledger_row(record).unwrap();
        assert_eq!(row["changed_lines"], expected, "{case}: {row}");
    };

    let mut without_main = record.clone();
    without_main["final_head"] = json!(unmerged);
    without_main["review_base"]["head"] = json!(unmerged);
    assert_lines("head does not contain main", &without_main, 2);

    let mut topic_package = record.clone();
    topic_package["base_sha"] = json!(unmerged);
    topic_package["review_base"]["base"] = json!(unmerged);
    assert_lines("main does not contain package base", &topic_package, 2);

    for (case, field, value) in [
        ("missing main", "main", Value::Null),
        ("unavailable main", "main", json!("1".repeat(main.len()))),
        ("mutable main ref", "main", json!("refs/heads/main")),
        ("conflicted review", "mode", json!("conflict")),
        ("stale review head", "head", json!(unmerged)),
    ] {
        let mut fallback = record.clone();
        fallback["review_base"][field] = value;
        assert_lines(case, &fallback, 4);
    }

    let mut resumed = record.clone();
    resumed["resume_from"] = json!({"head": previous});
    resumed["resume_number"] = json!(1);
    assert_lines("resume starts at the previous writer head", &resumed, 1);

    host.save(&record).unwrap();
    let row: Value =
        serde_json::from_str(&fs::read_to_string(run.join("ledger.jsonl")).unwrap()).unwrap();
    assert_eq!(row["changed_lines"], 3, "only topic and writer lines");
    assert_eq!(row["items_done"], 1);
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(&host.record_path).unwrap()).unwrap();
    for field in ["base_sha", "final_head", "review_base", "review"] {
        assert_eq!(saved[field], record[field]);
    }
}
