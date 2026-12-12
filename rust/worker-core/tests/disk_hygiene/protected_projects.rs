use super::*;

/// A linked checkout located outside its protected repository keeps its caches.
#[test]
fn disk_hygiene_keeps_external_worktree_of_protected_project() {
    let (_tmp, repo, root) = fixture();
    let protected = repo.with_file_name("basic-analysis");
    fs::rename(&repo, &protected).unwrap();
    for name in ["pinned", "dirty", "live", "clean"] {
        git(
            &protected,
            &["worktree", "repair", root.join(name).to_str().unwrap()],
        );
    }
    for apply in [false, true] {
        let report = sweep(
            &protected,
            &root,
            &Guards::default(),
            SystemTime::now() + Duration::from_secs(90_000),
            0,
            Thresholds::default(),
            apply,
        )
        .unwrap();
        assert!(root.join("clean/target/cache").is_file());
        assert!(report.actions.is_empty(), "{report:?}");
        assert!(report
            .skipped
            .iter()
            .any(|line| line.contains("protected project")));
    }
}

/// The scheduled Rust reaper finds native worktrees outside the timer's primary repository.
#[test]
fn scheduled_run_reaper_keeps_protected_projects_and_removes_eligible_siblings() {
    let (tmp, repo, _) = fixture();
    let state = tmp.path().join("state");
    let protected = repo.with_file_name("basic-analysis");
    let normal = run_checkout(&repo, &state, "run-disposable");
    git(
        &repo,
        &[
            "clone",
            "--quiet",
            "--no-local",
            ".",
            protected.to_str().unwrap(),
        ],
    );
    let kept = run_checkout(&protected, &state, "run-protected");
    let pins = tmp.path().join("pins.json");
    fs::write(&pins, "[]").unwrap();
    let now = SystemTime::now();
    for apply in [false, true] {
        let end = std::time::Instant::now() + Duration::from_secs(20);
        let report = pg_worker_core::disk_hygiene::sweep_finished_runs(
            &state,
            &pins,
            now,
            end,
            apply,
            |_| Ok(Default::default()),
        )
        .unwrap();
        assert!(kept.exists(), "{report:?}");
        assert_eq!(normal.exists(), !apply, "{report:?}");
        assert!(report
            .actions
            .iter()
            .any(|action| action.contains("run-disposable")));
        assert!(report
            .skipped
            .iter()
            .any(|line| line.contains("protected project")));
        assert!(state.join("runs/run-disposable/record.json").is_file());
    }
}

/// Register an aged, clean terminal worktree with a contained detached head.
fn run_checkout(repo: &Path, state: &Path, id: &str) -> std::path::PathBuf {
    let run = state.join("runs").join(id);
    fs::create_dir_all(&run).unwrap();
    let tree = run.join("worktree");
    git(repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(
        repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            tree.to_str().unwrap(),
        ],
    );
    fs::write(
        run.join("record.json"),
        serde_json::to_vec(&serde_json::json!({"status":"completed","repo":repo,"checkout":tree}))
            .unwrap(),
    )
    .unwrap();
    for path in [&tree, &tree.join(".git"), &tree.join(".gitignore")] {
        fs::File::open(path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(4 * 86_400))
            .unwrap();
    }
    tree
}
