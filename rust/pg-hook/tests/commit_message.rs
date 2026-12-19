#![cfg(unix)]
use std::path::Path;
use std::process::Output;

fn git(root: &Path, args: &[&str]) -> Output {
    pg_worker_core::git_test_support::command(root)
        .args(args)
        .env_remove("PG_WRITER_PLAN_ITEMS")
        .env_remove("PG_WRITER_LANGUAGE_BASE")
        .env_remove("PG_WRITER_LANGUAGE_REFUSAL")
        .env_remove("PLANGRAPH_SCRUB_WORDS")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()
        .unwrap()
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    assert!(git(dir.path(), &["init", "-b", "main"]).status.success());
    let tools = dir.path().join("tools");
    std::fs::create_dir(&tools).unwrap();
    let hooks = tools.join("hooks");
    std::fs::create_dir(&hooks).unwrap();
    pg_worker_core::executable_test_support::write_ready_executable(
        hooks.join("commit-msg"),
        std::fs::read(env!("CARGO_BIN_EXE_commit-msg")).unwrap(),
    );
    assert!(git(
        dir.path(),
        &["config", "core.hooksPath", hooks.to_str().unwrap()]
    )
    .status
    .success());
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/ci_commit_gate.py"),
        tools.join("ci_commit_gate.py"),
    )
    .unwrap();
    dir
}

#[test]
fn real_commits_share_the_ci_trailer_rules() {
    let dir = repo();
    for (message, diagnostic) in [
        ("x", "missing Writer trailer"),
        (
            "x\n\nWriter: codex\n# retained body",
            "missing Writer trailer",
        ),
        ("x\n\nWriter: ", "malformed Writer trailer"),
        ("x\n\nHand-edit: reason", "malformed Hand-Edit trailer"),
        ("x\n\nWriter: codex\nChangelog: skip", "malformed Changelog"),
        (
            "x\n\nWriter: codex\nChangelog: skip ( )",
            "malformed Changelog",
        ),
        (
            "x\n\nWriter: codex\nChangelog: skip ((nested))",
            "malformed Changelog",
        ),
        ("x\n\nWriter: codex\n\nbody", "missing Writer trailer"),
    ] {
        let output = git(dir.path(), &["commit", "--allow-empty", "-m", message]);
        assert!(!output.status.success(), "{message}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(diagnostic),
            "{output:?}"
        );
    }
    for message in [
        "x\n\nWriter: codex",
        "x\n\nHand-Edit: typo",
        "x\n\nWriter: codex\nChangelog: skip (test fixture)",
    ] {
        let output = git(dir.path(), &["commit", "--allow-empty", "-m", message]);
        assert!(output.status.success(), "{output:?}");
    }
}

#[test]
fn actual_merge_commit_needs_no_trailers() {
    let dir = repo();
    for args in [
        vec!["commit", "--allow-empty", "-m", "base\n\nWriter: codex"],
        vec!["checkout", "-b", "other"],
        vec!["commit", "--allow-empty", "-m", "other\n\nWriter: codex"],
        vec!["checkout", "main"],
        vec!["merge", "--no-ff", "other", "-m", "merge without trailers"],
    ] {
        let output = git(dir.path(), &args);
        assert!(output.status.success(), "{output:?}");
    }
    assert_eq!(
        String::from_utf8_lossy(&git(dir.path(), &["rev-list", "--parents", "-1", "HEAD"]).stdout)
            .split_whitespace()
            .count(),
        3
    );
}

#[test]
fn missing_policy_fails_closed() {
    let dir = repo();
    std::fs::remove_file(dir.path().join("tools/ci_commit_gate.py")).unwrap();
    assert!(!git(
        dir.path(),
        &["commit", "--allow-empty", "-m", "x\n\nWriter: codex"]
    )
    .status
    .success());
}

#[test]
fn editor_comments_do_not_hide_valid_trailers() {
    let dir = repo();
    for (key, comment_char) in [
        ("core.commentChar", "#"),
        ("core.commentChar", ";"),
        ("core.commentChar", "auto"),
        ("core.commentString", "//"),
    ] {
        assert!(git(dir.path(), &["config", key, comment_char])
            .status
            .success());
        std::fs::write(dir.path().join("staged.txt"), comment_char).unwrap();
        assert!(git(dir.path(), &["add", "staged.txt"]).status.success());
        let output = pg_worker_core::git_test_support::command(dir.path())
            .args([
                "commit",
                "--allow-empty",
                "--edit",
                "--verbose",
                "-m",
                "editor commit\n\n# body forces auto to choose another prefix\n\nWriter: codex",
            ])
            .env("GIT_EDITOR", "true")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
}

#[test]
fn installed_validator_works_in_an_older_linked_worktree() {
    let dir = repo();
    assert!(git(
        dir.path(),
        &["commit", "--allow-empty", "-m", "base\n\nWriter: codex"]
    )
    .status
    .success());
    let linked = tempfile::tempdir().unwrap();
    assert!(git(
        dir.path(),
        &[
            "worktree",
            "add",
            "--detach",
            linked.path().to_str().unwrap()
        ]
    )
    .status
    .success());
    // No gate script exists in this older worktree. The installed pair owns policy.
    assert!(!linked.path().join("tools/ci_commit_gate.py").exists());
    let output = git(
        linked.path(),
        &["commit", "--allow-empty", "-m", "x\n\nWriter: codex"],
    );
    assert!(output.status.success(), "{output:?}");
    let output = git(linked.path(), &["commit", "--allow-empty", "-m", "x"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("missing Writer trailer"));
}

#[test]
fn a_new_commit_after_a_merge_still_requires_attribution() {
    let dir = repo();
    for args in [
        vec!["commit", "--allow-empty", "-m", "base\n\nWriter: codex"],
        vec!["checkout", "-b", "other"],
        vec!["commit", "--allow-empty", "-m", "other\n\nWriter: codex"],
        vec!["checkout", "main"],
        vec!["merge", "--no-ff", "other", "-m", "merge without trailers"],
    ] {
        assert!(git(dir.path(), &args).status.success());
    }
    let output = git(
        dir.path(),
        &["commit", "--allow-empty", "-m", "merge without trailers"],
    );
    assert!(!output.status.success());
    let output = git(
        dir.path(),
        &["commit", "--allow-empty", "--amend", "--no-edit"],
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("missing Writer trailer"));
}

#[test]
fn automatic_comments_without_scissors_match_the_final_message() {
    let dir = repo();
    assert!(git(dir.path(), &["config", "core.commentChar", "auto"])
        .status
        .success());
    for (message, valid) in [
        ("subject\n\n# body\n\nWriter: codex", true),
        (
            "subject\n\n# leading body\n\nWriter: codex\n\n# retained body",
            false,
        ),
    ] {
        let output = pg_worker_core::git_test_support::command(dir.path())
            .args(["commit", "--allow-empty", "--edit", "-m", message])
            .env("GIT_EDITOR", "true")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .unwrap();
        assert_eq!(output.status.success(), valid, "{output:?}");
    }
}

#[test]
fn attribution_paragraphs_and_misplaced_known_trailers() {
    let dir = repo();
    let message = "fix typo\n\nExplain the correction.\n\nPlan-Item: plangraph:TEST\nHand-Edit: typo correction\nChangelog: skip (typo correction)\n\nCo-Authored-By: Claude <claude@example.invalid>\nClaude-Session: session_test";
    let output = git(dir.path(), &["commit", "--allow-empty", "-m", message]);
    assert!(output.status.success(), "{output:?}");
    for key in ["Plan-Item", "Writer", "Hand-Edit", "Changelog", "Gate-Edit"] {
        let value = match key {
            "Changelog" => "skip (typo correction)",
            "Gate-Edit" => "D-1234",
            _ => "codex",
        };
        for separator in ["\n", "\n\n"] {
            let message =
                format!("subject\n\n{key}: {value}{separator}Prose follows.\n\nWriter: codex");
            let output = git(dir.path(), &["commit", "--allow-empty", "-m", &message]);
            assert!(!output.status.success(), "{message}: {output:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains(&format!("line 3: {key}")), "{stderr}");
            assert!(
                stderr.contains("outside trailing trailer block"),
                "{stderr}"
            );
        }
    }
}

/// A native writer's staged whitespace and item assignment are commit-time policy.
#[test]
fn writer_commits_refuse_staged_whitespace_and_unassigned_items() {
    let dir = repo();
    let root = dir.path();
    assert!(git(
        root,
        &["commit", "--allow-empty", "-m", "base\n\nWriter: codex"]
    )
    .status
    .success());
    let attempt = |item: &str| {
        pg_worker_core::git_test_support::command(root)
            .args([
                "commit",
                "-m",
                &format!("fixture\n\nPlan-Item: plangraph:{item}\nWriter: codex"),
            ])
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .env("PG_WRITER_PLAN_ITEMS", "[\"plangraph:ASSIGNED\"]")
            .output()
            .unwrap()
    };
    let path = root.join("note.txt");
    std::fs::write(&path, "line \n").unwrap();
    assert!(git(root, &["add", "note.txt"]).status.success());
    let whitespace = attempt("ASSIGNED");
    assert!(!whitespace.status.success(), "{whitespace:?}");
    assert!(String::from_utf8_lossy(&whitespace.stderr).contains("trailing whitespace"));
    std::fs::write(&path, "line\n").unwrap();
    assert!(git(root, &["add", "note.txt"]).status.success());
    let outside = attempt("OTHER");
    assert!(!outside.status.success(), "{outside:?}");
    assert!(String::from_utf8_lossy(&outside.stderr).contains("Plan-Item outside writer brief"));
    let accepted = attempt("ASSIGNED");
    assert!(accepted.status.success(), "{accepted:?}");
}

/// A freeze refusal is visible to the writer supervisor until a corrected commit passes.
#[test]
fn writer_language_freeze_writes_and_clears_the_resume_receipt() {
    let dir = repo();
    let root = dir.path();
    writer_language::activate_policy(root);
    assert!(git(root, &["commit", "-m", "base\n\nWriter: codex"])
        .status
        .success());
    let base = String::from_utf8(git(root, &["rev-parse", "HEAD"]).stdout).unwrap();
    let receipt = root.join("language-refusal.json");
    let attempt = || {
        pg_worker_core::git_test_support::command(root)
            .args([
                "commit",
                "-m",
                "fixture\n\nPlan-Item: plangraph:ASSIGNED\nWriter: codex",
            ])
            .env("PG_WRITER_PLAN_ITEMS", "[\"plangraph:ASSIGNED\"]")
            .env("PG_WRITER_LANGUAGE_BASE", base.trim())
            .env("PG_WRITER_LANGUAGE_REFUSAL", &receipt)
            .env("CLASS_SEARCH_BASE", "fixture-ambient-base")
            .env_remove("PLANGRAPH_SCRUB_WORDS")
            .output()
            .unwrap()
    };
    std::fs::write(root.join("frozen.py"), "# frozen source\n").unwrap();
    assert!(git(root, &["add", "frozen.py"]).status.success());
    let refused = attempt();
    assert!(!refused.status.success(), "{refused:?}");
    let saved: String = serde_json::from_slice(&std::fs::read(&receipt).unwrap()).unwrap();
    assert!(saved.contains("FAIL frozen.py in "), "{saved}");
    assert!(saved.contains(pg_policy::PYTHON_FREEZE), "{saved}");
    assert!(
        saved.contains("Port the capability and its tests to Rust"),
        "{saved}"
    );
    assert!(String::from_utf8_lossy(&refused.stderr).contains(&saved));
    assert_eq!(git(root, &["rev-parse", "HEAD"]).stdout, base.as_bytes());
    assert!(git(root, &["rm", "-f", "frozen.py"]).status.success());
    std::fs::write(root.join("allowed.txt"), "allowed\n").unwrap();
    assert!(git(root, &["add", "allowed.txt"]).status.success());
    let accepted = attempt();
    assert!(accepted.status.success(), "{accepted:?}");
    assert!(!receipt.exists());
}

/// The writer's commit goes through the same range validators and staged formatter.
#[test]
fn writer_gate_refuses_removed_tests_missing_docs_private_words_and_unformatted_rust() {
    let dir = repo();
    let root = dir.path();
    let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools");
    std::fs::create_dir(root.join("tools/split")).unwrap();
    for file in [
        "check_changelog_docs.py",
        "preflight_private_scrub.py",
        "split/scrub_check.py",
        "split/make_public.py",
        "split/manifest.toml",
        "split/scrub_ci.toml",
    ] {
        std::fs::copy(tools.join(file), root.join("tools").join(file)).unwrap();
    }
    std::fs::create_dir(root.join("tests")).unwrap();
    std::fs::create_dir_all(root.join("rust/src")).unwrap();
    std::fs::write(
        root.join("rust/Cargo.toml"),
        "[package]\nname = 'fixture'\nversion = '0.1.0'\nedition = '2021'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("rust/src/lib.rs"),
        "pub fn answer() -> i32 {\n    1\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("tests/test_fixture.py"),
        "def test_fixture():\n    assert True\n",
    )
    .unwrap();
    std::fs::write(
        root.join(".docs-map"),
        "# enforce-after: 2026-01-01\nmapped.txt -> docs/fixture.md\n",
    )
    .unwrap();
    assert!(git(root, &["add", "."]).status.success());
    assert!(git(root, &["commit", "-m", "base\n\nWriter: codex"])
        .status
        .success());

    let words = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(words.path(), "fixture-private-sample\n").unwrap();
    let attempt = |message: &str| {
        let mut command = pg_worker_core::git_test_support::command(root);
        command
            .args(["commit", "-m", message])
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .env("PG_WRITER_PLAN_ITEMS", "[\"plangraph:ASSIGNED\"]")
            .env("PLANGRAPH_SCRUB_WORDS", words.path());
        pg_worker_core::host_command::capture(&mut command, std::time::Duration::from_secs(10))
            .unwrap()
    };
    let message = "fixture\n\nPlan-Item: plangraph:ASSIGNED\nWriter: codex\nChangelog: skip (isolated fixture)";
    let refusal = |out: Output, diagnostic: &str| {
        assert!(!out.status.success(), "{out:?}");
        let streams = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(streams.contains(diagnostic), "{streams}");
    };
    std::fs::write(root.join("misc.txt"), "fixture\n").unwrap();
    assert!(git(root, &["add", "misc.txt"]).status.success());
    refusal(
        attempt("fixture\n\nPlan-Item: plangraph:ASSIGNED\nWriter: "),
        "malformed Writer trailer",
    );
    refusal(
        attempt("fixture\n\nWriter: codex"),
        "missing Plan-Item trailer",
    );
    assert!(git(root, &["rm", "tests/test_fixture.py"]).status.success());
    refusal(
        attempt(message),
        "test removal without Test-Removal trailer",
    );
    assert!(git(
        root,
        &[
            "restore",
            "--source=HEAD",
            "--staged",
            "--worktree",
            "tests/test_fixture.py"
        ]
    )
    .status
    .success());
    std::fs::write(root.join("mapped.txt"), "fixture\n").unwrap();
    assert!(git(root, &["add", "mapped.txt"]).status.success());
    refusal(attempt(message), "docs/fixture.md");
    assert!(git(root, &["rm", "-f", "mapped.txt"]).status.success());
    std::fs::write(root.join("misc.txt"), "fixture-private-sample\n").unwrap();
    assert!(git(root, &["add", "misc.txt"]).status.success());
    refusal(attempt(message), "private-word");
    std::fs::write(root.join("misc.txt"), "fixture\n").unwrap();
    std::fs::write(root.join("rust/src/lib.rs"), "pub fn answer()->i32{2}\n").unwrap();
    assert!(git(root, &["add", "misc.txt", "rust/src/lib.rs"])
        .status
        .success());
    std::fs::write(
        root.join("rust/src/lib.rs"),
        "pub fn answer() -> i32 {\n    2\n}\n",
    )
    .unwrap();
    refusal(attempt(message), "cargo fmt --check failed");
}

#[path = "commit_message/writer_language.rs"]
mod writer_language;
