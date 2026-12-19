use super::*;

/// Stage the markers that enable the Rust language policy at the writer's base.
pub(super) fn activate_policy(root: &Path) {
    std::fs::create_dir_all(root.join("rust/pg-policy/src")).unwrap();
    std::fs::write(
        root.join("rust/pg-policy/src/line_policy.rs"),
        "// activation\n",
    )
    .unwrap();
    std::fs::write(root.join("tools/new_code_allowlist.txt"), "").unwrap();
    assert!(git(
        root,
        &[
            "add",
            "rust/pg-policy/src/line_policy.rs",
            "tools/new_code_allowlist.txt"
        ]
    )
    .status
    .success());
}

/// Git returns the port instruction before it advances the writer's head.
#[test]
fn writer_commit_refuses_frozen_python_with_port_instruction_in_the_same_turn() {
    let dir = repo();
    let root = dir.path();
    activate_policy(root);
    std::fs::write(root.join("existing.py"), "# old\n# second\n# third\n").unwrap();
    assert!(git(root, &["add", "existing.py"]).status.success());
    let initial = git(root, &["commit", "-qm", "base\n\nWriter: codex"]);
    assert!(initial.status.success(), "{initial:?}");
    let original = git(root, &["rev-parse", "HEAD"]).stdout;
    let base = String::from_utf8(original.clone()).unwrap();
    let refusal = root.join("refusal.txt");
    let commit = |message: &str| {
        pg_worker_core::git_test_support::command(root)
            .args(["commit", "-m", message])
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .env("PG_WRITER_PLAN_ITEMS", "[\"plangraph:PORT\"]")
            .env_remove("PLANGRAPH_SCRUB_WORDS")
            .env("PG_WRITER_LANGUAGE_BASE", base.trim())
            .env("PG_WRITER_LANGUAGE_REFUSAL", &refusal)
            .output()
            .unwrap()
    };
    std::fs::write(root.join("existing.py"), "# new\n# second\n# third\n").unwrap();
    assert!(git(root, &["add", "existing.py"]).status.success());
    let result = commit("edit Python\n\nPlan-Item: plangraph:PORT\nWriter: codex");
    assert!(!result.status.success(), "{result:?}");
    let stderr = String::from_utf8_lossy(&result.stderr);
    for required in [
        "existing.py",
        "D-7207",
        "Port",
        "Rust",
        "delete",
        "Python-Edit: port",
    ] {
        assert!(stderr.contains(required), "{stderr}");
    }
    assert_eq!(git(root, &["rev-parse", "HEAD"]).stdout, original);
    assert!(std::fs::read_to_string(&refusal)
        .unwrap()
        .contains("existing.py"));

    std::fs::write(
        root.join("existing.py"),
        "subprocess.run([\"plangraph\", \"example\"])\n",
    )
    .unwrap();
    assert!(git(root, &["add", "existing.py"]).status.success());
    let result = commit(
        "port the caller\n\nPlan-Item: plangraph:PORT\nWriter: codex\nPython-Edit: port example",
    );
    assert!(result.status.success(), "{result:?}");
    assert!(!refusal.exists());
}
