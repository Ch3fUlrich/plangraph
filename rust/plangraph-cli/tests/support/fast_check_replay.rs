use super::{fast_checks_with_fixture_target, fixture_pytest::install_pytest_fixture, git};
use std::{fs, path::Path, process::Output};
use tempfile::TempDir;

#[cfg(unix)]
#[path = "../fast_checks/pytest_policy.rs"]
mod pytest_policy;

const NODE: &str = "test_example.py::test_example";

/// Install a Cargo fixture at the policy command's production entry point.
pub(super) fn install_policy_fixture(root: &Path) {
    let rust = root.join("rust");
    fs::create_dir_all(rust.join("src")).unwrap();
    fs::write(
        rust.join("Cargo.toml"),
        "[package]\nname = 'pg-policy'\nversion = '0.1.0'\nedition = '2021'\n",
    )
    .unwrap();
    fs::write(
        rust.join("Cargo.lock"),
        "version = 3\n[[package]]\nname = 'pg-policy'\nversion = '0.1.0'\n",
    )
    .unwrap();
    fs::write(
        rust.join("src/main.rs"),
        r#"fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [mode, flag, base] = args.as_slice() else { panic!("unexpected policy args: {args:?}") };
    assert_eq!(mode, "--fast-check");
    assert_eq!(flag, "--base");
    let interpreter = std::env::var_os("FIXTURE_POLICY_PYTHON").expect("fixture interpreter");
    let status = std::process::Command::new(interpreter)
        .arg("tools/check_new_code_lang.py")
        .env("CLASS_SEARCH_BASE", base)
        .status()
        .unwrap();
    std::process::exit(status.code().unwrap_or(1));
}
"#,
    )
    .unwrap();
}

pub(super) struct Fixture {
    dir: TempDir,
    cargo_cache: TempDir,
}

impl Fixture {
    pub(super) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cargo_cache = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"]);
        install_policy_fixture(root);
        let tools = root.join("tools");
        fs::create_dir_all(tools.join("split")).unwrap();
        for path in [
            "split/scrub_check.py",
            "check_file_size.py",
            "check_new_code_lang.py",
            "check_changelog_docs.py",
            "ci_commit_gate.py",
        ] {
            fs::write(tools.join(path), "pass\n").unwrap();
        }
        fs::write(tools.join("ci_select.py"), "print('pytest=true')\n").unwrap();
        fs::write(tools.join("affected_tests.py"),
            "import os\nassert 'AUTOOS_CTX_HARD' not in os.environ\nassert 'CLAUDE_JOB_DIR' not in os.environ\nassert 'CLASS_SEARCH_BASE' not in os.environ\nprint('affected environment verified')\n").unwrap();
        fs::write(root.join("outcome.txt"), "pass\n").unwrap();
        fs::write(
            root.join("test_example.py"),
            concat!(
                "from pathlib import Path\n",
                "def test_example():\n",
                "    result = Path(__file__).with_name('outcome.txt').read_text().strip()\n",
                "    assert result == 'pass', result\n",
            ),
        )
        .unwrap();
        fs::write(
            root.join("pytest.py"),
            concat!(
                "import os, sys, test_example\n",
                "assert 'AUTOOS_CTX_HARD' not in os.environ\n",
                "assert 'CLAUDE_JOB_DIR' not in os.environ\n",
                "assert sys.argv[-2:] == ['--', 'test_example.py::test_example']\n",
                "try:\n",
                "    test_example.test_example()\n",
                "except AssertionError as failure:\n",
                "    print('FAILED test_example.py::test_example - fixture failure')\n",
                "    print(failure)\n",
                "    sys.exit(1)\n",
                "print('1 passed')\n",
            ),
        )
        .unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        Self { dir, cargo_cache }
    }

    pub(super) fn root(&self) -> &Path {
        self.dir.path()
    }

    /// Run fast checks with the fixture interpreter and a checkout-specific Cargo pool.
    pub(super) fn run(&self, base: &str) -> Output {
        let pytest = install_pytest_fixture(self.cargo_cache.path());
        fast_checks_with_fixture_target(&self.cargo_cache.path().join("target"))
            .current_dir(self.dir.path())
            .args(["fast-checks", "--base", base])
            .env("PLANGRAPH_PYTHON", pytest)
            .env("HOME", self.cargo_cache.path())
            .env("PLANGRAPH_STATE_DIR", self.cargo_cache.path().join("state"))
            .env("AUTOOS_CTX_HARD", "1")
            .env("CLAUDE_JOB_DIR", "fixture")
            .env("CLASS_SEARCH_BASE", "outer checkout base")
            .output()
            .unwrap()
    }

    fn commit_result(&self, result: &str) -> String {
        let root = self.dir.path();
        fs::write(root.join("outcome.txt"), format!("{result}\n")).unwrap();
        git(root, &["add", "outcome.txt"]);
        git(root, &["commit", "-qm", result]);
        git(root, &["rev-parse", "HEAD"])
    }

    fn claim(&self, pin: &str) {
        let note = format!("Fails-at-Base: {pin} {NODE}");
        git(
            self.dir.path(),
            &[
                "commit",
                "--allow-empty",
                "-qm",
                "claim base failure",
                "-m",
                &note,
            ],
        );
    }

    fn claim_three_historical_pins(&self, integration_outcome: &str) -> String {
        let pins =
            ["fail first", "fail second", "fail third"].map(|outcome| self.commit_result(outcome));
        let base = self.commit_result(integration_outcome);
        for pin in pins {
            self.claim(&pin);
        }
        base
    }
}

fn assert_single_replay(stdout: &str, base: &str) {
    let command = format!("Fails-at-Base {base}: python3 -m pytest -q --color=no -- {NODE:?}");
    let replays: Vec<_> = stdout
        .lines()
        .filter(|line| line.starts_with("Fails-at-Base "))
        .collect();
    assert_eq!(replays, [command.as_str()], "{stdout}");
}

#[test]
fn fast_checks_replays_stacked_claims_once_at_the_integration_base() {
    let fixture = Fixture::new();
    let base = fixture.claim_three_historical_pins("fail integration");
    let output = fixture.run(&base);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_single_replay(&stdout, &base);
    assert!(stdout.contains(&format!(
        "FAILED {NODE} - fixture failure\nfail integration\n"
    )));
}

#[test]
fn fast_checks_refuses_stacked_claims_when_the_integration_base_passes() {
    let fixture = Fixture::new();
    let base = fixture.claim_three_historical_pins("pass");
    let output = fixture.run(&base);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("{NODE} passed at base {base}")),
        "{stderr}"
    );
    assert_single_replay(&String::from_utf8(output.stdout).unwrap(), &base);
}

#[test]
fn fast_checks_refuses_a_trailer_for_a_non_ancestor_base() {
    let fixture = Fixture::new();
    let failing = fixture.commit_result("fail outside");
    let root = fixture.root();
    let outsider = git(
        root,
        &[
            "commit-tree",
            &format!("{failing}^{{tree}}"),
            "-m",
            "outside",
        ],
    );
    let base = fixture.commit_result("pass");
    fixture.claim(&outsider);

    let output = fixture.run(&base);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains(&format!(
            "Fails-at-Base {outsider} is not an ancestor of integration base {base}"
        )),
        "{stderr}"
    );
    assert!(!String::from_utf8(output.stdout)
        .unwrap()
        .contains("Fails-at-Base "));
}

#[test]
fn invalid_claims_warn_once_and_do_not_stop_stacked_fast_checks() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let main = git(root, &["rev-parse", "HEAD"]);
    fixture.claim(&main);
    let landed_claim = git(root, &["rev-parse", "HEAD"]);
    git(
        root,
        &["update-ref", "refs/remotes/origin/main", &landed_claim],
    );
    fixture.claim(&main);
    let passing_claim = git(root, &["rev-parse", "HEAD"]);
    git(root, &["commit", "--allow-empty", "-qm", "train base"]);
    let train_base = git(root, &["rev-parse", "HEAD"]);
    let foreign = git(
        root,
        &["commit-tree", &format!("{main}^{{tree}}"), "-m", "foreign"],
    );
    fixture.claim(&foreign);
    let foreign_claim = git(root, &["rev-parse", "HEAD"]);
    git(
        root,
        &[
            "commit",
            "--allow-empty",
            "-qm",
            "bad claim",
            "-m",
            &format!("Fails-at-Base: invalid {NODE}"),
        ],
    );
    let malformed_claim = git(root, &["rev-parse", "HEAD"]);

    let output = fixture.run(&train_base);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    let warnings: Vec<_> = stderr
        .lines()
        .filter(|line| line.starts_with("warning: Fails-at-Base"))
        .collect();
    assert_eq!(warnings.len(), 3, "{stderr}");
    assert!(stderr.contains("failed: base-replay"), "{stderr}");
    for claim in [passing_claim, foreign_claim, malformed_claim] {
        assert!(
            warnings
                .iter()
                .any(|line| line.contains(&claim) && line.contains(NODE)),
            "{stderr}"
        );
    }
    assert!(!stderr.contains(&landed_claim), "{stderr}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_single_replay(&stdout, &train_base);
    assert!(stdout.contains("affected environment verified"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn an_unreproduced_claim_leaves_the_head_failure_visible() {
    let fixture = Fixture::new();
    let root = fixture.root();
    fs::remove_file(root.join("tools/ci_select.py")).unwrap();
    fs::create_dir(root.join(".plangraph")).unwrap();
    let interpreter = super::test_python::command();
    let program = interpreter
        .get_program()
        .to_str()
        .unwrap()
        .replace('\'', "'\\''");
    pg_worker_core::executable_test_support::write_executable(
        root.join(".plangraph/fast-checks"),
        format!(
            "#!/bin/sh\nunset AUTOOS_CTX_HARD CLAUDE_JOB_DIR\nexec '{program}' -m pytest -q --color=no -- {NODE}\n"
        ),
    );
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "declare the affected test"]);
    let base = git(root, &["rev-parse", "HEAD"]);
    git(root, &["update-ref", "refs/remotes/origin/main", &base]);
    fixture.claim(&base);
    let claim = git(root, &["rev-parse", "HEAD"]);
    fixture.commit_result("fail at head");

    let output = fixture.run(&base);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains(&format!("warning: Fails-at-Base {claim} {NODE}")),
        "{stderr}"
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_single_replay(&stdout, &base);
    assert!(
        stdout.contains(&format!("FAILED {NODE} - fixture failure\nfail at head")),
        "stdout={stdout}\nstderr={stderr}"
    );
}

#[test]
fn fast_checks_ignores_a_trailer_supplied_only_by_a_replacement_commit() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let base = git(root, &["rev-parse", "HEAD"]);
    let pin = fixture.commit_result("fail self");
    let note = format!("Fails-at-Base: {pin} {NODE}");
    // Only the replacement commit carries a trailer.
    let replacement = git(
        root,
        &[
            "commit-tree",
            &format!("{pin}^{{tree}}"),
            "-p",
            &base,
            "-m",
            "self-pinned claim",
            "-m",
            &note,
        ],
    );
    git(root, &["replace", &pin, &replacement]);

    let output = fixture.run(&base);
    assert!(output.status.success(), "{output:?}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("Fails-at-Base "));
}
/// A named failure runs before the repository gate and prevents it from running while red.
#[cfg(unix)]
#[test]
fn previous_failure_runs_before_suite_and_stops_it_if_still_red() {
    use pg_worker_core::executable_test_support::write_script;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init"]);
    fs::create_dir(root.join(".plangraph")).unwrap();
    write_script(
        &root.join(".plangraph"),
        "fast-checks",
        "#!/bin/sh\nprintf 'suite\\n' >> order\n",
    );
    write_script(
        root,
        "python3",
        "#!/bin/sh\n[ \"$1\" != '-I' ] || exit 0\n[ \"$*\" = '-m pytest -q --color=no -rfEp -- test_sample.py::test_failure' ] || exit 3\nprintf 'replay\\n' >> order\nif [ -e fixed ]; then printf 'PASSED test_sample.py::test_failure\\n'; exit 0; fi\nprintf 'FAILED test_sample.py::test_failure - fixture\\n'; exit 1\n",
    );
    fs::write(root.join("test_sample.py"), "").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "fixture"]);
    let path = std::env::join_paths(
        std::iter::once(root.to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let run = || {
        std::process::Command::new(super::runtime_paths::plangraph_binary())
            .current_dir(root)
            .env("PATH", &path)
            .env("PLANGRAPH_PYTHON", root.join("python3"))
            .env(
                "PG_FAST_CHECK_PREVIOUS_RED",
                r#"["pytest test_sample.py::test_failure"]"#,
            )
            .args(["fast-checks", "--base", "HEAD"])
            .output()
            .unwrap()
    };

    let red = run();
    assert!(!red.status.success(), "{red:?}");
    assert_eq!(fs::read_to_string(root.join("order")).unwrap(), "replay\n");
    fs::write(root.join("fixed"), "").unwrap();
    let green = run();
    assert!(green.status.success(), "{green:?}");
    assert_eq!(
        fs::read_to_string(root.join("order")).unwrap(),
        "replay\nreplay\nsuite\n"
    );
}
