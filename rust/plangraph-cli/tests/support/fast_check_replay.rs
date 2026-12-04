use super::{fast_checks_with_fixture_target, git};
use std::{fs, path::Path, process::Output};
use tempfile::TempDir;

const NODE: &str = "test_example.py::test_example";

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

    pub(super) fn run(&self, base: &str) -> Output {
        fast_checks_with_fixture_target(&self.cargo_cache.path().join("target"))
            .current_dir(self.dir.path())
            .args(["fast-checks", "--base", base])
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
}

#[test]
fn fast_checks_replays_stacked_trailers_at_three_historical_bases() {
    let fixture = Fixture::new();
    let versions = ["fail first", "fail second", "fail third"];
    let pins = versions.map(|version| fixture.commit_result(version));
    let base = fixture.commit_result("pass");
    let test_blob = |rev: &str| {
        git(
            fixture.root(),
            &["rev-parse", &format!("{rev}:test_example.py")],
        )
    };
    let base_blob = test_blob(&base);
    for pin in &pins {
        assert_eq!(test_blob(pin), base_blob);
        fixture.claim(pin);
    }

    let output = fixture.run(&base);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    for (pin, version) in pins.iter().zip(versions) {
        let command = format!("Fails-at-Base {pin}: python3 -m pytest -q --color=no -- {NODE:?}");
        let failed = format!("FAILED {NODE} - fixture failure");
        assert!(
            stdout.contains(&format!("{command}\n{failed}\n{version}\n")),
            "{stdout}"
        );
    }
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
        stderr.contains(&format!("base {outsider} is not an ancestor")),
        "{stderr}"
    );
    assert!(!String::from_utf8(output.stdout)
        .unwrap()
        .contains("Fails-at-Base "));
}

#[test]
fn fast_checks_refuses_stale_test_files_at_the_claim_or_head() {
    for change_before_claim in [true, false] {
        let fixture = Fixture::new();
        let pin = fixture.commit_result("fail stale");
        let root = fixture.root();
        let original = fs::read(root.join("test_example.py")).unwrap();
        let write_test = |source: &[u8]| {
            fs::write(root.join("test_example.py"), source).unwrap();
            git(root, &["add", "test_example.py"]);
            git(root, &["commit", "-qm", "change test file"]);
        };
        let changed = b"def test_example():\n    pass\n";
        if change_before_claim {
            write_test(changed);
        }
        fixture.claim(&pin);
        let claim = git(root, &["rev-parse", "HEAD"]);
        if change_before_claim {
            // Restoring the test at HEAD must not erase the mismatch at the claim.
            write_test(&original);
        } else {
            write_test(changed);
        }

        let output = fixture.run(&pin);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!("invalid Fails-at-Base trailer on {claim}"))
                && stderr.contains("test file test_example.py differs"),
            "{output:?}"
        );
        assert!(!output.status.success(), "{output:?}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("Fails-at-Base "));
    }
}

#[test]
fn fast_checks_refuses_a_self_pinned_trailer() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let base = git(root, &["rev-parse", "HEAD"]);
    let pin = fixture.commit_result("fail self");
    let note = format!("Fails-at-Base: {pin} {NODE}");
    // A replacement supplies the trailer without a self-referential commit hash.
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
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("base {pin} is not a strict ancestor")),
        "{output:?}"
    );
    assert!(!output.status.success(), "{output:?}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("Fails-at-Base "));
}
