#[path = "../../test_support/build_host.rs"]
mod build_host;
#[path = "fast_checks/paths.rs"]
mod paths;
#[path = "fast_checks/plan.rs"]
mod plan;
#[path = "support/fast_check_paths.rs"]
mod runtime_paths;
#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

use paths::fast_checks_with_fixture_target;
use pg_worker_core::fast_check_stamp::{self as stamp, Check};
use plan::{guard_runs, plan_line};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Resolve the checkout relative to the manifest supplied by the test runner.
fn repo_root() -> PathBuf {
    test_python::cargo_manifest::manifest_dir().join("../..")
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.test")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.test")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

#[cfg(unix)]
fn write_fixture_selector(root: &Path) {
    // Gate selection checks the repository before the Python stand-in runs.
    fs::create_dir(root.join("tools")).unwrap();
    fs::write(
        root.join("tools/ci_select.py"),
        "print('rust-worker=true')\n",
    )
    .unwrap();
}

fn publish_green_receipt(writer: &Path, head: &str) {
    stamp::publish(
        writer,
        head,
        &[Check {
            label: "fmt".into(),
            rc: 0,
            seconds: 1.0,
        }],
    )
    .unwrap();
}

#[test]
fn fast_checks_matches_ci_for_three_fixture_diffs() {
    let root = repo_root();
    let text_only_doc = "docs/fixture.md";
    for path in [
        text_only_doc,
        "rust/worker/src/lib.rs",
        "rust/pg-spawnd/src/lib.rs",
    ] {
        let expected = Command::new(runtime_paths::plangraph_binary())
            .current_dir(&root)
            .args(["ci", "select", "--files", path])
            .output()
            .unwrap();
        assert!(expected.status.success());
        let actual = Command::new(runtime_paths::plangraph_binary())
            .current_dir(&root)
            .args(["fast-checks", "--plan", "--files", path])
            .output()
            .unwrap();
        assert!(
            actual.status.success(),
            "{}",
            String::from_utf8_lossy(&actual.stderr)
        );
        let expected = String::from_utf8(expected.stdout).unwrap();
        let actual = String::from_utf8(actual.stdout).unwrap();
        for line in expected.lines() {
            assert!(actual.lines().any(|row| row == line), "{line}: {actual}");
        }
        if path.contains("worker/") {
            assert!(actual.contains("rust/worker/Cargo.toml"));
        }
        if path == text_only_doc {
            // A text-only change runs the language gate and no Cargo test or lint.
            assert_eq!(
                actual
                    .lines()
                    .filter(|line| line.contains(": cargo "))
                    .collect::<Vec<_>>(),
                [format!(
                    "new-code-lang: {}",
                    plan_line(&actual, "new-code-lang")
                )]
            );
            assert!(!actual.contains("affected-tests"), "{actual}");
        }
    }
}

#[test]
fn fast_checks_includes_reverse_dependents_and_rust_test_preflight() {
    let root = repo_root();
    let result = Command::new(runtime_paths::plangraph_binary())
        .current_dir(&root)
        .args([
            "fast-checks",
            "--plan",
            "--files",
            "rust/worker-core/src/lib.rs",
        ])
        .output()
        .unwrap();
    assert!(result.status.success());
    let plan = String::from_utf8(result.stdout).unwrap();
    assert_eq!(
        guard_runs(&root, &plan, "rust/worker-core/src/lib.rs"),
        1,
        "{plan}"
    );
    for required in [
        "pg-worker-core/",
        "--local --files-only --keep-local-bound --run",
    ] {
        assert!(plan.contains(required), "missing {required}: {plan}");
    }
    // fmt and clippy cover the changed crate only; its dependents are tested in one cargo call.
    assert_eq!(
        plan_line(&plan, "rust/clippy"),
        "cargo clippy --manifest-path rust/Cargo.toml -p pg-worker-core --all-targets -- -D warnings"
    );
    assert!(plan
        .lines()
        .any(|line| line.starts_with("pg-worker-core/") && line.contains("/test:")));
    assert!(!plan.contains("rust/test:"));
    assert!(!plan.contains("pg-worker/clippy:") && !plan.contains("pg-worker/fmt:"));
    assert!(!plan.contains("temporal-spike/test:"));
}

#[test]
fn fast_checks_plan_for_a_rust_test_file_runs_the_bare_python_guard_and_affected_tests() {
    // Cargo alone does not run test_no_bare_python_subprocesses; the plan must.
    let root = repo_root();
    let result = Command::new(runtime_paths::plangraph_binary())
        .current_dir(&root)
        .args([
            "fast-checks",
            "--plan",
            "--files",
            "rust/pg-spawnd/tests/head_gate.rs",
        ])
        .output()
        .unwrap();
    assert!(result.status.success());
    let plan = String::from_utf8(result.stdout).unwrap();
    assert_eq!(
        guard_runs(&root, &plan, "rust/pg-spawnd/tests/head_gate.rs"),
        1,
        "{plan}"
    );
    for required in [
        "affected-tests: python3 tools/affected_tests.py",
        "--run --require-tests --skip-postgres --changed rust/pg-spawnd/tests/head_gate.rs",
    ] {
        assert!(plan.contains(required), "missing {required}: {plan}");
    }
}

#[test]
fn fast_checks_keeps_external_rust_inputs_in_a_mixed_diff() {
    let root = repo_root();
    let output = Command::new(runtime_paths::plangraph_binary())
        .current_dir(root)
        .args([
            "fast-checks",
            "--plan",
            "--files",
            "docs/rust-hooks.md",
            "rust/plangraph-cli/src/main.rs",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let plan = String::from_utf8(output.stdout).unwrap();
    assert!(plan
        .lines()
        .any(|line| line.starts_with("pg-hook/") && line.contains("/test:")));
    assert_eq!(
        plan_line(&plan, "rust/clippy"),
        "cargo clippy --manifest-path rust/Cargo.toml -p plangraph-cli --all-targets -- -D warnings"
    );
    assert!(!plan.contains("pg-worker/test:"));
}

#[test]
#[cfg(unix)]
fn worker_fast_checks_execute_with_fixture_mode_and_visible_output() {
    use pg_worker_core::executable_test_support::write_script;
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git(root, &["init", "-q"]);
    write_fixture_selector(root);
    git(root, &["add", "tools/ci_select.py"]);
    git(root, &["commit", "-qm", "base"]);
    for (path, name) in [
        ("rust/worker", "pg-worker"),
        ("rust/spikes/temporal-spike", "temporal-spike"),
    ] {
        let dir = root.join(path);
        fs::create_dir_all(&dir).unwrap();
        let manifest = format!("[package]\nname = '{name}'\n");
        fs::write(dir.join("Cargo.toml"), manifest).unwrap();
    }
    fs::write(root.join("rust/Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
    fs::create_dir(root.join("rust/worker/tests")).unwrap();
    fs::write(root.join("rust/worker/tests/fixture.rs"), "").unwrap();
    let bin = tempfile::tempdir().unwrap();
    let selector = "#!/bin/sh\ncase \"$1\" in tools/ci_select.py) echo rust-worker=true;; esac\n";
    let cargo = r#"#!/bin/sh
[ "$1" = run ] || exit 0
case "$(printf '[%s]' "$@")" in
    '[run][--quiet][--locked][--manifest-path][rust/Cargo.toml][-p][pg-policy][--][--fast-check][--base]'*) exit 0;;
esac
test "${PG_FAST_CHECK_FIXTURES_ONLY-}|${PG_RECORD_DIR+x}|${PG_TEMPORAL_CLI+x}" = '1||' || exit 7
prefix='[run][--manifest-path][rust/Cargo.toml][-p][pg-spawnd][--bin][ci-temporal][--]'
test "$(printf '[%s]' "$@")" = "$prefix"'[cargo][test][--manifest-path][rust/worker/Cargo.toml][-p][pg-worker][--no-fail-fast][--test][fixture][--][--show-output]' || exit 8
echo worker-fixture-command-verified
printf '%s\n' 'test result: ok. 1 passed; 0 failed; 0 ignored'
"#;
    write_script(bin.path(), "python3", selector);
    write_script(bin.path(), "cargo", cargo);
    let mut path = bin.path().as_os_str().to_owned();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap());
    let output = fast_checks_with_fixture_target(&bin.path().join("target"))
        .current_dir(root)
        .args(["fast-checks", "--base", "HEAD"])
        .env("PATH", path)
        .env("PLANGRAPH_STATE_DIR", bin.path().join("state"))
        .env("PG_FAST_CHECK_FIXTURES_ONLY", "0")
        .env("PG_RECORD_DIR", "inherited-recording")
        .env("PG_TEMPORAL_CLI", "inherited-temporal")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("worker-fixture-command-verified"));
}

#[path = "support/fast_check_pytest.rs"]
mod fixture_pytest;
#[cfg(unix)]
#[path = "fast_checks/nextest.rs"]
mod nextest;
#[path = "support/fast_check_replay.rs"]
mod replay;

#[cfg(unix)]
#[path = "support/fast_check_remap.rs"]
mod remap;

/// The extracted fixture uses both the relocated binary and the relocated manifest.
#[cfg(unix)]
#[test]
fn relocated_fast_check_uses_the_runner_paths() {
    remap::check("relocated_fast_check_uses_the_runner_paths", |root| {
        assert_eq!(
            runtime_paths::plangraph_binary(),
            root.join("archive-plangraph")
        );
        assert_eq!(
            test_python::cargo_manifest::manifest_dir(),
            root.join("rust/plangraph-cli")
        );
    });
}

#[test]
fn fast_checks_scrubs_affected_tests_and_refuses_a_passing_base_replay() {
    let fixture = replay::Fixture::new();
    let root = fixture.root();
    let tools = root.join("tools");
    let base = git(root, &["rev-parse", "HEAD"]);

    fs::write(root.join("changed.txt"), "changed\n").unwrap();
    let output = fixture.run(&base);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("affected environment verified"));

    git(root, &["add", "."]);
    let note = format!("Fails-at-Base: {base} test_example.py::test_example");
    git(
        root,
        &["commit", "-qm", "claimed base failure", "-m", &note],
    );
    let output = fixture.run(&base);
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("passed at base"));
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));

    git(root, &["commit", "--amend", "-qm", "remove false claim"]);
    fs::write(root.join("outcome.txt"), "fail\n").unwrap();
    git(root, &["add", "outcome.txt"]);
    git(root, &["commit", "-qm", "base with failure"]);
    let failing_base = git(root, &["rev-parse", "HEAD"]);
    fs::write(root.join("outcome.txt"), "pass\n").unwrap();
    git(root, &["add", "outcome.txt"]);
    let note = format!("Fails-at-Base: {failing_base} test_example.py::test_example");
    git(
        root,
        &["commit", "-qm", "verified base failure", "-m", &note],
    );
    let output = fixture.run(&failing_base);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout)
        .contains("FAILED test_example.py::test_example - fixture failure"));

    let malformed = "Class-Search: example -> 1 hit, 1 changed (prose after the count)";
    git(
        root,
        &[
            "commit",
            "--allow-empty",
            "-qm",
            "malformed audit",
            "-m",
            malformed,
        ],
    );
    let malformed_commit = git(root, &["rev-parse", "HEAD"]);
    fs::write(
        tools.join("check_new_code_lang.py"),
        concat!(
            "import os, subprocess, sys\n",
            "base = os.environ['CLASS_SEARCH_BASE']\n",
            "commit = subprocess.check_output(['git', 'log', '-1', '--format=%H%n%b', base + '..HEAD'], text=True)\n",
            "assert 'Class-Search:' in commit\n",
            "print(commit)\n",
            "sys.exit(1)\n",
        ),
    ).unwrap();
    let output = fixture.run(&failing_base);
    assert!(!output.status.success(), "{output:?}");
    let log = String::from_utf8_lossy(&output.stdout);
    assert!(
        log.contains(&malformed_commit) && log.contains(malformed),
        "{log}"
    );
}

#[test]
fn fast_checks_builds_spawnd_before_affected_tests() {
    let root = repo_root();
    let output = Command::new(runtime_paths::plangraph_binary())
        .current_dir(root)
        .args([
            "fast-checks",
            "--plan",
            "--files",
            "rust/pg-spawnd/src/lib.rs",
            "tests/test_fleet_snapshot.py",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let plan = String::from_utf8(output.stdout).unwrap();
    let build = plan
        .find("cargo build --locked --manifest-path rust/Cargo.toml -p pg-spawnd --bin pg-spawnd")
        .expect(&plan);
    assert!(build < plan.find("affected-tests:").expect(&plan), "{plan}");
    let policy = plan
        .find(
            "cargo build --locked --manifest-path rust/Cargo.toml -p plangraph-cli --bin plangraph",
        )
        .expect(&plan);
    assert!(
        policy < plan.find("affected-tests:").expect(&plan),
        "{plan}"
    );
    assert!(plan.contains("--fleet-spawnd-prebuilt"), "{plan}");
}

#[path = "fast_checks/pool.rs"]
mod pool;
#[path = "fast_checks/red_results.rs"]
mod red_results;

#[test]
fn stamp_green_accepts_only_a_green_receipt_of_that_head() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git(root, &["init", "-q"]);
    git(root, &["commit", "--allow-empty", "-qm", "base"]);
    let head = git(root, &["rev-parse", "HEAD"]);
    let ask = |head: &str| {
        Command::new(runtime_paths::plangraph_binary())
            .current_dir(root)
            .args(["fast-checks", "--stamp-green", head])
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(!ask(&head), "no receipt");
    let state = root.join(".git/plangraph-state/fast-checks");
    fs::create_dir_all(&state).unwrap();
    fs::write(
        state.join(&head),
        format!("head {head}\nresult red\ncheck fmt rc=1 wall=1.000\n"),
    )
    .unwrap();
    assert!(!ask(&head), "red receipt");
    fs::write(
        state.join(&head),
        format!("head {head}\nresult green\ncheck fmt rc=0 wall=1.000\n"),
    )
    .unwrap();
    assert!(ask(&head), "green receipt");
    assert!(!ask(&"0".repeat(40)), "another head");
}

#[test]
fn a_receipt_pushed_with_the_lane_head_is_read_green_from_a_second_clone() {
    let dir = tempfile::tempdir().unwrap();
    let remote = dir.path().join("remote.git");
    let writer = dir.path().join("writer");
    let orchestrator = dir.path().join("orchestrator");
    git(
        dir.path(),
        &["init", "-q", "--bare", remote.to_str().unwrap()],
    );
    fs::create_dir_all(&writer).unwrap();
    git(&writer, &["init", "-q"]);
    git(
        &writer,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&writer, &["commit", "--allow-empty", "-qm", "item"]);
    let head = git(&writer, &["rev-parse", "HEAD"]);
    publish_green_receipt(&writer, &head);
    let lane = "refs/heads/lane/x";
    // The designated receipt ref of the lane comes from the one mapping.
    let designated = Command::new(runtime_paths::plangraph_binary())
        .current_dir(&writer)
        .args(["fast-checks", "--receipt-ref", lane])
        .output()
        .unwrap();
    let designated = String::from_utf8(designated.stdout)
        .unwrap()
        .trim()
        .to_owned();
    assert_eq!(designated, "refs/notes/plangraph-fast-checks-lane%2fx");
    let pushed = Command::new(runtime_paths::plangraph_binary())
        .current_dir(&writer)
        .args(["fast-checks", "--push-lane", &head, lane])
        .output()
        .unwrap();
    assert!(pushed.status.success(), "{pushed:?}");
    assert_eq!(git(&remote, &["rev-parse", lane]), head);
    let receipt = git(&remote, &["rev-parse", &designated]);
    assert_eq!(
        receipt,
        git(&writer, &["rev-parse", &stamp::local_receipt_ref(&head)])
    );
    git(
        dir.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            orchestrator.to_str().unwrap(),
        ],
    );
    let ask = |extra: &[&str]| {
        Command::new(runtime_paths::plangraph_binary())
            .current_dir(&orchestrator)
            .args(["fast-checks", "--stamp-green", &head])
            .args(extra)
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(!ask(&[]), "the lane head alone carries no local receipt");
    assert!(
        ask(&["--fetch-lane", lane]),
        "the fetched lane has a canonical green receipt of that head"
    );
}

/// A per-ref `update` hook rejects each half of the publication independently. Without
/// `--atomic` the accepted ref lands alone, and the receipt reader refuses a lane without its receipt.
#[cfg(unix)]
#[test]
fn an_atomic_push_moves_both_refs_or_neither_and_a_split_lane_has_no_green_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let remote = dir.path().join("remote.git");
    let writer = dir.path().join("writer");
    git(
        dir.path(),
        &["init", "-q", "--bare", remote.to_str().unwrap()],
    );
    fs::create_dir_all(&writer).unwrap();
    git(&writer, &["init", "-q"]);
    git(
        &writer,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&writer, &["commit", "--allow-empty", "-qm", "item"]);
    let head = git(&writer, &["rev-parse", "HEAD"]);
    publish_green_receipt(&writer, &head);
    let lane = "refs/heads/lane/x";
    let receipt = stamp::receipt_ref_for(lane);
    let push = |atomic: bool| {
        stamp::push_with_receipt(&writer, &head, lane, |args| {
            if args.contains(&"push") {
                assert!(args.contains(&"--atomic"));
            }
            let output = Command::new("git")
                .current_dir(&writer)
                .args(args.iter().filter(|arg| atomic || **arg != "--atomic"))
                .output()
                .unwrap();
            if output.status.success() {
                Ok(String::from_utf8(output.stdout).unwrap())
            } else {
                Err(String::from_utf8_lossy(&output.stderr).into_owned())
            }
        })
    };
    let refs = || git(&remote, &["for-each-ref", "--format=%(refname)"]);
    let hook = remote.join("hooks/update");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    for (rejected, accepted) in [(lane, receipt.as_str()), (receipt.as_str(), lane)] {
        pg_worker_core::executable_test_support::write_executable(
            &hook,
            format!("#!/bin/sh\nif [ \"$1\" = '{rejected}' ]; then exit 1; fi\nexit 0\n"),
        );
        let atomic = push(true).unwrap_err();
        assert!(atomic.contains("hook declined"), "{rejected}: {atomic}");
        assert_eq!(refs(), "", "atomic push with {rejected} rejected");
        let plain = push(false).unwrap_err();
        assert!(plain.contains("hook declined"), "{rejected}: {plain}");
        assert_eq!(refs(), accepted, "plain push with {rejected} rejected");
        if accepted == receipt.as_str() {
            git(&remote, &["update-ref", "-d", accepted]);
        }
    }
    // The consumer refuses the split lane: a fetched head with no receipt is not green.
    let clone = dir.path().join("clone");
    git(
        dir.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    let green = Command::new(runtime_paths::plangraph_binary())
        .current_dir(&clone)
        .args(["fast-checks", "--stamp-green", &head, "--fetch-lane", lane])
        .status()
        .unwrap();
    assert!(
        !green.success(),
        "a lane head without its receipt must not be green"
    );
    // Nothing rejected: both refs land together.
    fs::remove_file(&hook).unwrap();
    git(&remote, &["update-ref", "-d", lane]);
    push(true).unwrap();
    assert_eq!(refs(), format!("{lane}\n{receipt}"));
}

#[test]
fn fast_checks_plan_for_a_spawner_python_change_tests_pg_spawnd() {
    let root = repo_root();
    for path in [
        "src/plangraph/spawner/target.py",
        "src/plangraph/planner/legs.py",
    ] {
        let result = Command::new(runtime_paths::plangraph_binary())
            .current_dir(&root)
            .args(["fast-checks", "--plan", "--files", path])
            .output()
            .unwrap();
        assert!(result.status.success());
        let plan = String::from_utf8(result.stdout).unwrap();
        assert!(
            plan.lines()
                .any(|line| line.starts_with("pg-spawnd/") && line.contains("/test:")),
            "{path}: {plan}"
        );
        // No Rust source changed: nothing to format or lint.
        assert!(
            !plan.contains("/clippy:") && !plan.contains("/fmt:"),
            "{path}: {plan}"
        );
    }
}

/// A shared input keeps local selection bounded, and full selection requires a train ref.
#[test]
fn shared_input_defers_full_until_a_train_ref() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git(root, &["init", "-b", "codex/part"]);
    git(root, &["commit", "--allow-empty", "-m", "fixture"]);
    fs::create_dir(root.join("tools")).unwrap();
    fs::write(
        root.join("tools/ci_select.py"),
        "print('full=' + ('true' if '--full' in __import__('sys').argv else 'false'))\n",
    )
    .unwrap();
    let plan = |train| {
        let mut command = Command::new(runtime_paths::plangraph_binary());
        command.current_dir(root).args(["fast-checks", "--plan"]);
        if train {
            command.arg("--train");
        }
        command
            .args(["--files", "pyproject.toml"])
            .output()
            .unwrap()
    };
    let refused = plan(true);
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("full_run_only_for_a_train"),
        "{refused:?}"
    );
    let checkout = repo_root();
    let local = Command::new(runtime_paths::plangraph_binary())
        .current_dir(checkout)
        .args(["fast-checks", "--plan", "--files", "pyproject.toml"])
        .output()
        .unwrap();
    assert!(local.status.success(), "{local:?}");
    assert!(String::from_utf8_lossy(&local.stderr).contains("full run deferred to the train:"));
    let local_plan = String::from_utf8_lossy(&local.stdout);
    assert!(local_plan.contains("full=false") && local_plan.contains("--files-only"));
    git(root, &["branch", "-m", "batch/train"]);
    let train = plan(true);
    assert!(train.status.success(), "{train:?}");
    let stdout = String::from_utf8_lossy(&train.stdout);
    assert!(stdout.contains("full=true"), "{stdout}");
    for lint in [
        "scrub",
        "file-size",
        "new-code-lang",
        "changelog-docs",
        "commit-gate",
        "diff-check",
    ] {
        assert!(stdout.contains(&format!("{lint}: ")), "{stdout}");
    }
}

/// A changed test source included by a unit module still selects its Rust tests.
#[test]
fn fast_checks_selects_unit_tests_included_from_a_support_file() {
    let root = repo_root();
    let output = Command::new(runtime_paths::plangraph_binary())
        .current_dir(root)
        .args([
            "fast-checks",
            "--plan",
            "--files",
            "rust/worker/tests/support/harness_server_regressions.rs",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let plan = String::from_utf8(output.stdout).unwrap();
    let command = plan_line(&plan, "pg-worker/unit/test");
    assert!(
        command.contains("cold_start_has_independent_run_budget"),
        "{command}"
    );
}

/// Cargo admission is distinct from the observed execution of a selected harness.
#[cfg(unix)]
#[test]
fn cargo_preparation_reports_cache_before_a_harness_can_run() {
    use pg_worker_core::executable_test_support::write_script;
    let path = std::env::var_os("PATH").expect("test executable search path");
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let cache = tempfile::tempdir().unwrap();
    git(root, &["init", "-q"]);
    for (name, content) in [
        ("tools/ci_select.py", "print('rust=true')\n"),
        ("tools/split/scrub_check.py", ""),
        ("tools/check_file_size.py", ""),
        ("tools/check_changelog_docs.py", ""),
        ("tools/ci_commit_gate.py", ""),
        ("rust/Cargo.toml", "[workspace]\nmembers = ['demo']\n"),
        ("rust/demo/Cargo.toml", "[package]\nname = 'demo'\n"),
        ("rust/demo/tests/selected.rs", "// base\n"),
        ("rust/worker/Cargo.toml", "[package]\nname = 'pg-worker'\n"),
        (
            "rust/spikes/temporal-spike/Cargo.toml",
            "[package]\nname = 'temporal-spike'\n",
        ),
    ] {
        let file = root.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "base"]);
    let base = git(root, &["rev-parse", "HEAD"]);
    fs::write(root.join("rust/demo/tests/selected.rs"), "// candidate\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "test"]);
    let bin = tempfile::tempdir().unwrap();
    write_script(
        bin.path(),
        "python3",
        "#!/bin/sh\ncase \"$1\" in tools/ci_select.py) echo rust=true;; esac\n",
    );
    write_script(
        bin.path(),
        "cargo",
        r#"#!/bin/sh
if [ "$1" = nextest ]; then
    echo '{"rust-suites":{}}'
    exit 0
fi
if [ "$1" = metadata ]; then
    printf '{"packages":[{"name":"demo","manifest_path":"%s/demo/Cargo.toml"}]}\n' "$PWD"
    exit 0
fi
case " $* " in
  *" test "*" --no-run "*)
    if test "${FIXTURE_COMPILE_HANG:-}" = 1; then exec sleep 30; fi
    if test "${FIXTURE_COMPILE_FAIL:-}" = 1; then
      printf '%s\n' "$*" >> "$FIXTURE_EVENTS"
      printf '%s\n' '{"reason":"compiler-message","package_id":"path+file:///fixture/demo#demo@0.1.0","message":{"level":"error","code":{"code":"E0061"},"message":"fixture compiler error","spans":[]}}'
      exit 1
    fi
    printf '{"reason":"compiler-artifact","fresh":false}\n';;
  *" test "*) printf '     Running tests/selected.rs (selected)\n' >&2
              printf 'running 1 test\ntest result: ok. 1 passed; 0 failed;\n';;
esac
"#,
    );
    let path = std::env::join_paths(
        std::iter::once(bin.path().to_path_buf()).chain(std::env::split_paths(&path)),
    )
    .unwrap();
    let mut launch = fast_checks_with_fixture_target(&cache.path().join("target"));
    launch
        .current_dir(root)
        .args(["fast-checks", "--owned-worktree", "--base", &base])
        .env("PATH", path)
        .env("CARGO_HOME", bin.path())
        .env("HOME", bin.path())
        .env("PG_FAST_CHECK_SLOT_WAIT_S", "90");
    let output = launch.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<serde_json::Value> = text
        .lines()
        .filter_map(|line| line.strip_prefix("FAST-CHECK-PHASE "))
        .map(|row| serde_json::from_str(row).unwrap())
        .collect();
    let cache = rows
        .iter()
        .position(|r| r["cache_readiness"] == "rebuilt")
        .unwrap();
    let test = rows
        .iter()
        .position(|r| r["phase"] == "test" && r["tests_started"] == 1)
        .unwrap();
    assert!(cache < test, "{text}");
    assert_eq!(rows[cache]["slot"], rows[test]["slot"]);
    assert_eq!(rows[test]["binary"], "tests/selected.rs");

    let events = bin.path().join("compiler-events");
    let output = launch
        .env("FIXTURE_COMPILE_FAIL", "1")
        .env("FIXTURE_EVENTS", &events)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let commands = fs::read_to_string(&events).unwrap();
    let commands: Vec<_> = commands.lines().collect();
    assert_eq!(commands.len(), 2, "{commands:?}");
    assert_eq!(commands[0], commands[1], "{commands:?}");
    assert!(commands[0].contains("--test selected"));
    let text = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<serde_json::Value> = text
        .lines()
        .filter_map(|line| line.strip_prefix("FAST-CHECK-COMPILE "))
        .map(|row| serde_json::from_str(row).unwrap())
        .collect();
    assert_eq!(rows.len(), 1, "{text}");
    assert_eq!(rows[0]["outcome"], "shared_baseline_failure", "{text}");
    assert_eq!(rows[0]["tests_started"], 0, "{text}");
    assert_eq!(rows[0]["base"], base, "{text}");
    assert_eq!(rows[0]["diagnostics"][0]["package"], "demo@0.1.0");
    assert_eq!(rows[0]["diagnostics"][0]["code"], "E0061");

    let timeout = launch
        .env_remove("FIXTURE_COMPILE_FAIL")
        .env("FIXTURE_COMPILE_HANG", "1")
        .env("PG_FAST_CHECK_SLOT_WAIT_S", "2")
        .output()
        .unwrap();
    assert_eq!(timeout.status.code(), Some(75), "{timeout:?}");
    let stderr = String::from_utf8_lossy(&timeout.stderr);
    let reason = stderr
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|row| row["reason"] == "host_busy")
        .expect("preparation supplied no busy reason");
    assert_eq!(reason["stage"], "cargo_prepare");
    assert_eq!(reason["tests_started"], 0);
}
