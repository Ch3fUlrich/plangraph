#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

use pg_worker_core::{
    cargo_build_target::{BUILD_MOUNTS, PIN_ENV},
    fast_check_stamp::{self as stamp, Check},
};
use std::{fs, path::Path, process::Command};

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

/// How often a plan runs the bare-Python guard: as its own step, plus once inside the affected
/// tests when their selection holds it.
fn guard_runs(root: &std::path::Path, plan: &str, changed: &str) -> usize {
    let own =
        plan.contains("rust-test-env: python3 -m pytest -q tests/test_spawner_import_guard.py");
    let selection = test_python::command()
        .current_dir(root)
        .args([
            "tools/affected_tests.py",
            "--base",
            "origin/main",
            "--local",
            "--files-only",
        ])
        .args(["--changed", changed])
        .output()
        .unwrap();
    let selected = String::from_utf8_lossy(&selection.stdout)
        .lines()
        .next()
        .unwrap_or_default()
        .contains("\"tests/test_spawner_import_guard.py\"");
    usize::from(own) + usize::from(plan.contains("affected-tests:") && selected)
}

/// The command of the plan step `label`.
fn plan_line<'a>(plan: &'a str, label: &str) -> &'a str {
    plan.lines()
        .find_map(|line| line.strip_prefix(&format!("{label}: ")))
        .unwrap_or_else(|| panic!("no {label} step: {plan}"))
}

#[test]
fn fast_checks_matches_ci_for_three_fixture_diffs() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for path in [
        "README.md",
        "rust/worker/src/lib.rs",
        "rust/pg-spawnd/src/lib.rs",
    ] {
        let expected = test_python::command()
            .current_dir(&root)
            .args(["tools/ci_select.py", "select", "--files", path])
            .output()
            .unwrap();
        assert!(expected.status.success());
        let actual = Command::new(env!("CARGO_BIN_EXE_plangraph"))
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
        if path == "README.md" {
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
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let result = Command::new(env!("CARGO_BIN_EXE_plangraph"))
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
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let result = Command::new(env!("CARGO_BIN_EXE_plangraph"))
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
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = Command::new(env!("CARGO_BIN_EXE_plangraph"))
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

#[path = "support/fast_check_replay.rs"]
mod replay;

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
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("passed at base"));
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));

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
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = Command::new(env!("CARGO_BIN_EXE_plangraph"))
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
    assert!(plan.contains("--fleet-spawnd-prebuilt"), "{plan}");
}

fn fast_checks_with_fixture_target(target: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_plangraph"));
    // The outer gate's placement would bypass the pool the fixture owns.
    command
        .env_remove(PIN_ENV)
        .env_remove(BUILD_MOUNTS)
        .env(
            "FIXTURE_POLICY_PYTHON",
            test_python::command().get_program(),
        )
        .env("PLANGRAPH_CARGO_TARGET_DIR", target);
    command
}

#[test]
fn owned_fast_checks_removes_checkout_and_keeps_exact_head_stamp() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let cache = tempfile::tempdir().unwrap();
    git(root, &["init", "-q"]);
    fs::write(root.join(".gitignore"), "/generated\n").unwrap();
    replay::install_policy_fixture(root);
    let tools = root.join("tools");
    fs::create_dir_all(tools.join("split")).unwrap();
    for name in [
        "split/scrub_check.py",
        "check_file_size.py",
        "check_new_code_lang.py",
        "check_changelog_docs.py",
        "ci_commit_gate.py",
    ] {
        fs::write(tools.join(name), "pass\n").unwrap();
    }
    fs::write(tools.join("ci_select.py"), "print('pytest=true')\n").unwrap();
    fs::write(tools.join("affected_tests.py"),
        "import os, pathlib, sys\nassert pathlib.Path.cwd() != pathlib.Path(os.environ['ORIGINAL_CHECKOUT'])\npathlib.Path('generated').write_text('test output')\nprint('fixture-owned-stdout')\nprint('fixture-owned-stderr', file=sys.stderr)\nsys.exit(int(os.environ.get('FIXTURE_FAIL', '0')))\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "base"]);
    let base = git(root, &["rev-parse", "HEAD"]);
    // A host with a data drive configures the one setting; the home cache is never created.
    let home = tempfile::tempdir().unwrap();
    let run = |fail: &str| {
        fast_checks_with_fixture_target(&cache.path().join("cargo"))
            .current_dir(root)
            .args(["fast-checks", "--owned-worktree", "--base", &base])
            .env("HOME", home.path())
            .env("ORIGINAL_CHECKOUT", root)
            .env("FIXTURE_FAIL", fail)
            .output()
            .unwrap()
    };
    let before = git(root, &["worktree", "list", "--porcelain"]);
    for fail in ["0", "1"] {
        git(root, &["commit", "--allow-empty", "-qm", fail]);
        let commit = git(root, &["rev-parse", "HEAD"]);
        let output = run(fail);
        assert_eq!(output.status.success(), fail == "0", "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line == "fixture-owned-stdout"));
        assert!(String::from_utf8_lossy(&output.stderr)
            .lines()
            .any(|line| line == "fixture-owned-stderr"));
        // Completed checks leave a receipt for the head, green only when they pass.
        let receipt =
            fs::read_to_string(root.join(".git/plangraph-state/fast-checks").join(&commit))
                .unwrap();
        let verdict = if fail == "0" { "green" } else { "red" };
        assert!(
            receipt.starts_with(&format!("head {commit}\nresult {verdict}\n")),
            "{receipt}"
        );
        assert!(
            receipt.contains(&format!("check affected-tests rc={fail} wall=")),
            "{receipt}"
        );
        // The receipt also travels as one parentless commit holding only that receipt.
        let local = format!("refs/plangraph/receipts/{commit}");
        assert_eq!(
            git(root, &["show", &format!("{local}:{commit}")]),
            receipt.trim()
        );
        assert_eq!(git(root, &["rev-list", "--count", &local]), "1");
        // Nothing disposable stays; the leased slot keeps its own checkout, moved to this head.
        let listed = git(root, &["worktree", "list", "--porcelain"]);
        let (kept, others): (Vec<_>, Vec<_>) = listed
            .split("\n\n")
            .partition(|block| block.lines().next().is_some_and(|l| l.ends_with(".src")));
        assert_eq!(others.join("\n\n").replace(&commit, &base), before);
        assert_eq!(kept.len(), 1, "{listed}");
        assert!(kept[0].contains(&format!("HEAD {commit}")), "{listed}");
        assert!(!root.join("generated").exists());
    }
    assert!(!home.path().join(".cache/plangraph").exists());
    // A check leases its own pool slot of that cache, never the writers' primary.
    assert!(cache
        .path()
        .join("cargo-pool/slot-1.plangraph-lock")
        .exists());
    assert!(!cache.path().join("cargo.lease.json").exists());
}

#[cfg(unix)]
#[path = "fast_checks/pool.rs"]
mod pool;

#[test]
fn stamp_green_accepts_only_a_green_receipt_of_that_head() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git(root, &["init", "-q"]);
    git(root, &["commit", "--allow-empty", "-qm", "base"]);
    let head = git(root, &["rev-parse", "HEAD"]);
    let ask = |head: &str| {
        Command::new(env!("CARGO_BIN_EXE_plangraph"))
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
    let designated = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .current_dir(&writer)
        .args(["fast-checks", "--receipt-ref", lane])
        .output()
        .unwrap();
    let designated = String::from_utf8(designated.stdout)
        .unwrap()
        .trim()
        .to_owned();
    assert_eq!(designated, "refs/notes/plangraph-fast-checks-lane%2fx");
    let pushed = Command::new(env!("CARGO_BIN_EXE_plangraph"))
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
        Command::new(env!("CARGO_BIN_EXE_plangraph"))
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
    let green = Command::new(env!("CARGO_BIN_EXE_plangraph"))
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
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for path in [
        "src/plangraph/spawner/target.py",
        "src/plangraph/planner/legs.py",
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_plangraph"))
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
        let mut command = Command::new(env!("CARGO_BIN_EXE_plangraph"));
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
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let local = Command::new(env!("CARGO_BIN_EXE_plangraph"))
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

/// An early Rust failure still runs pytest and records both failing nodes.
#[cfg(unix)]
#[test]
fn red_test_steps_report_every_failure_but_clippy_stops_the_tests() {
    use pg_worker_core::executable_test_support::write_script;
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let build = tempfile::tempdir().unwrap();
    git(root, &["init", "-q"]);
    fs::create_dir_all(root.join("tools")).unwrap();
    fs::write(root.join("tools/ci_select.py"), "").unwrap();
    for (path, text) in [
        ("rust/Cargo.toml", "[workspace]\nmembers = ['case']\n"),
        ("rust/case/Cargo.toml", "[package]\nname = 'case'\n"),
        ("rust/worker/Cargo.toml", "[package]\nname = 'pg-worker'\n"),
        (
            "rust/spikes/temporal-spike/Cargo.toml",
            "[package]\nname = 'temporal-spike'\n",
        ),
        ("rust/case/tests/red.rs", ""),
    ] {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    write_script(
        &bin,
        "python3",
        r#"#!/bin/sh
case "$1 $*" in
-I*) exit 0;;
tools/ci_select.py*) echo rust=true; echo pytest=true;;
tools/affected_tests.py*--run*) echo 'FAILED tests/test_red.py::test_python'; exit 1;;
tools/affected_tests.py*) echo '{"tests": ["tests/test_spawner_import_guard.py"]}';;
esac
"#,
    );
    write_script(
        &bin,
        "cargo",
        r#"#!/bin/sh
case "$1" in
clippy) test -z "$FAIL_CLIPPY";;
test)
    case " $* " in *' --no-fail-fast '*) ;; *) exit 4;; esac
    case " $* " in *' --no-run '*) exit 0;; esac
    echo 'test red_fixture ... FAILED'
    echo 'test result: FAILED. 0 passed; 1 failed'
    echo 'error: test failed, to rerun pass `-p case --test red`' >&2
    exit 1;;
esac
"#,
    );
    let run = |lint| {
        fast_checks_with_fixture_target(&build.path().join("target"))
            .current_dir(root)
            .args(["fast-checks", "--base", "HEAD"])
            .env(
                "PATH",
                std::env::join_paths(
                    std::iter::once(bin.clone())
                        .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
                )
                .unwrap(),
            )
            .env("FAIL_CLIPPY", lint)
            .env("PLANGRAPH_STATE_DIR", root.join("state"))
            .output()
            .unwrap()
    };
    git(root, &["add", "tools/ci_select.py"]);
    git(root, &["commit", "-qm", "base"]);
    let both = run("");
    let stdout = String::from_utf8_lossy(&both.stdout);
    let stderr = String::from_utf8_lossy(&both.stderr);
    assert!(
        stderr.contains("failed: case/integration/test, affected-tests"),
        "{both:?}"
    );
    assert!(stdout.contains("fast-checks red tests:\nrust case/test/red red_fixture\npytest tests/test_red.py::test_python"), "{both:?}");
    let lint = run("1");
    assert!(
        String::from_utf8_lossy(&lint.stderr).contains("failed: rust/clippy"),
        "{lint:?}"
    );
    assert!(
        !String::from_utf8_lossy(&lint.stdout).contains("red_fixture"),
        "{lint:?}"
    );
}

/// A changed test source included by a unit module still selects its Rust tests.
#[test]
fn fast_checks_selects_unit_tests_included_from_a_support_file() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = Command::new(env!("CARGO_BIN_EXE_plangraph"))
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
case " $* " in
  *" test "*" --no-run "*)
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
}
