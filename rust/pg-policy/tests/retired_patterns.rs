//! The CI entry point ratchets retirement allowances against committed revisions.
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn git(root: &Path, args: &[&str]) -> String {
    let output = pg_worker_core::git_test_support::command(root)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn fixture_repo(source: &str, count: usize, conftest: &str) -> (tempfile::TempDir, String) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let table = |limit| {
        format!(
            r#"[[retired]]
name = "legacy keeper"
decision = "D-123"
date = "2026-12-03"
patterns = ["legacy_driver"]
paths = ["src"]
allowed = {{ "src/backend.txt" = {limit} }}
"#
        )
    };
    git(root, &["init", "-q"]);
    for dir in ["configuration", "tools", "src", "tests"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    fs::write(
        root.join("tools/new_code_allowlist.txt"),
        "tests/conftest.py | fixture\n",
    )
    .unwrap();
    fs::write(root.join("src/backend.txt"), "driver = legacy_driver\n").unwrap();
    fs::write(root.join("configuration/retired.toml"), table(1)).unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "base"]);
    let base = git(root, &["rev-parse", "HEAD"]);
    fs::write(root.join("src/backend.txt"), source).unwrap();
    fs::write(root.join("configuration/retired.toml"), table(count)).unwrap();
    fs::write(root.join("tests/conftest.py"), conftest).unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "candidate"]);
    (tmp, base)
}

fn fixture(source: &str, count: usize, conftest: &str) -> Output {
    let (tmp, base) = fixture_repo(source, count, conftest);
    Command::new(env!("CARGO_BIN_EXE_pg-policy"))
        .current_dir(tmp.path())
        .args(["--base", &base])
        .output()
        .unwrap()
}

#[test]
fn a_retired_match_or_higher_allowance_names_the_decision() {
    for (source, count) in [
        ("new_driver = legacy_driver\n", 1),
        ("driver = legacy_driver\n", 2),
    ] {
        let output = fixture(source, count, "");
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("D-123"));
    }
    assert!(fixture("driver = postgres\n", 0, "").status.success());
}

#[test]
fn fast_check_keeps_test_source_and_retirement_guards() {
    let (repo, base) = fixture_repo("new_driver = legacy_driver\n", 1, "");
    let fast_check = || {
        Command::new(env!("CARGO_BIN_EXE_pg-policy"))
            .current_dir(repo.path())
            .args(["--fast-check", "--base", &base])
            .output()
            .unwrap()
    };
    let output = fast_check();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("D-123"));

    fs::create_dir_all(repo.path().join("rust/example/tests")).unwrap();
    fs::write(
        repo.path().join("rust/example/tests/example.rs"),
        r#"#[test] fn example() {
            let text = std::fs::read_to_string("fixture.txt").unwrap();
            let _ = text.split("\n\n");
        }"#,
    )
    .unwrap();
    let output = fast_check();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("CRLF normalization required"));
}

#[test]
fn fast_check_validates_class_search_for_its_base() {
    let (repo, base) = fixture_repo("driver = postgres\n", 0, "");
    git(
        repo.path(),
        &[
            "commit",
            "--allow-empty",
            "-qm",
            "Follow-up",
            "-m",
            "Class-Search: invalid",
        ],
    );
    let output = Command::new(env!("CARGO_BIN_EXE_pg-policy"))
        .current_dir(repo.path())
        .args(["--fast-check", "--base", &base])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Class-Search: invalid"));
}

#[test]
fn live_keeper_files_cannot_be_ignored_by_content() {
    let broad = "def pytest_ignore_collect(collection_path, config):\n    if 'driver' in collection_path.read_text():\n        return True\n";
    assert!(!fixture("driver = postgres\n", 0, broad).status.success());
    let named = "def pytest_collection_modifyitems(config, items):\n    for item in items:\n        if item.nodeid == 'tests/test_keeper.py::test_sqlite':\n            item.add_marker(pytest.mark.skip(reason='SQLite-only fixture'))\n";
    assert!(fixture("driver = postgres\n", 0, named).status.success());
}

#[test]
fn a_retirement_is_due_at_seven_days_and_disappears_at_zero() {
    use pg_worker_core::retired::overdue;
    let (repo, _) = fixture_repo("driver = legacy_driver\n", 1, "");
    let day = |date: &str| date.parse().unwrap();
    assert!(overdue(repo.path(), "HEAD", day("2026-12-09"))
        .unwrap()
        .is_empty());
    let findings = overdue(repo.path(), "HEAD", day("2026-12-10")).unwrap();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].paths["src/backend.txt"], 1);
    let (cleared, _) = fixture_repo("driver = postgres\n", 0, "");
    assert!(overdue(cleared.path(), "HEAD", day("2026-12-10"))
        .unwrap()
        .is_empty());
}
