use super::*;
use std::fs;

const NODE: &str = "test_replay_fixture.py::test_behavior";

// Keep the Rust fixtures independent of a pytest installation. The adapter runs
// the requested test from the detached checkout and reports its unittest outcome.
const PYTEST_FIXTURE: &str = r#"
import runpy
import sys
import unittest

assert sys.argv[1:4] == ['-q', '--color=no', '--']
node, = sys.argv[4:]
path, name = node.split('::')
test = runpy.run_path(path)[name]
case = type('ReplayCase', (unittest.TestCase,), {name: staticmethod(test)})
result = unittest.TestResult()
case(name).run(result)
assert result.testsRun == 1
if result.failures:
    _, traceback = result.failures[0]
    print(f'FAILED {node} - {traceback.strip().splitlines()[-1]}')
    sys.exit(1)
if result.unexpectedSuccesses:
    print(f'FAILED {node} - [XPASS(strict)]')
    sys.exit(1)
if result.errors:
    _, traceback = result.errors[0]
    print(f'ERROR {node} - {traceback.strip().splitlines()[-1]}')
    sys.exit(1)
print('1 skipped' if result.skipped else '1 passed')
"#;

fn commit(root: &Path, args: &[&str]) -> String {
    let output = pg_worker_core::git_test_support::command(root)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    commit(root.path(), &["init", "-qb", "integration"]);
    fs::write(root.path().join("pytest.py"), PYTEST_FIXTURE).unwrap();
    commit(root.path(), &["add", "pytest.py"]);
    commit(root.path(), &["commit", "-qm", "historical"]);
    root
}

fn revision(root: &Path) -> String {
    commit(root, &["rev-parse", "HEAD"])
}

fn add_test(root: &Path, expression: &str) -> String {
    fs::write(
        root.join("test_replay_fixture.py"),
        format!("import unittest\ndef test_behavior():\n    {expression}\n"),
    )
    .unwrap();
    commit(root, &["add", "test_replay_fixture.py"]);
    commit(root, &["commit", "-qm", "integration test behavior"]);
    revision(root)
}

fn claim(root: &Path, pin: &str) {
    commit(
        root,
        &[
            "commit",
            "-qm",
            "writer claims base failure",
            "--allow-empty",
            "-m",
            &format!("Fails-at-Base: {pin} {NODE}"),
        ],
    );
}

fn warnings(root: &Path, base: &str) -> String {
    let warnings = std::cell::RefCell::new(Vec::new());
    verify_with_warning(root, base, |warning| {
        warnings.borrow_mut().push(warning.to_owned())
    })
    .unwrap();
    let warnings = warnings.into_inner();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    warnings.into_iter().next().unwrap()
}

#[test]
fn historical_claim_replays_failure_from_integration_base() {
    let fixture = fixture();
    let root = fixture.path();
    let historical = revision(root);
    let base = add_test(root, "assert False, 'integration failure'");
    claim(root, &historical);
    add_test(root, "assert True");
    verify(root, &base).unwrap();
}

#[test]
fn historical_claim_refuses_unrelated_pin_even_when_integration_test_fails() {
    let fixture = fixture();
    let root = fixture.path();
    commit(root, &["checkout", "--orphan", "unrelated"]);
    commit(root, &["commit", "-qm", "unrelated", "--allow-empty"]);
    let unrelated = revision(root);
    commit(root, &["checkout", "integration"]);
    let base = add_test(root, "assert False, 'integration failure'");
    claim(root, &unrelated);
    let error = warnings(root, &base);
    assert!(
        error.contains("not an ancestor") && error.contains(&unrelated) && error.contains(&base),
        "{error}"
    );
}

#[test]
fn historical_claim_requires_behavioral_failure_at_integration_base() {
    for (expression, expected) in [
        ("assert True", "passed at base"),
        (
            "raise unittest.SkipTest('skipped at base')",
            "passed at base",
        ),
    ] {
        let fixture = fixture();
        let root = fixture.path();
        let historical = add_test(root, "assert False, 'historical failure'");
        let base = add_test(root, expression);
        claim(root, &historical);
        let error = warnings(root, &base);
        assert!(error.contains(expected) && error.contains(&base), "{error}");
    }
}

#[test]
fn historical_claim_refuses_strict_xpass_at_integration_base() {
    let fixture = fixture();
    let root = fixture.path();
    let historical = add_test(root, "assert False, 'historical failure'");
    let base = add_test(
        root,
        concat!(
            "assert True\n",
            "test_behavior = unittest.expectedFailure(test_behavior)"
        ),
    );
    claim(root, &historical);
    let error = warnings(root, &base);
    assert!(
        error.contains("strict XPASS") && error.contains(&base),
        "{error}"
    );
}
