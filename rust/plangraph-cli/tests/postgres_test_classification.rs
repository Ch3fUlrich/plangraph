#[path = "../../test_support/python.rs"]
mod test_python;

/// The source-only compatibility verb uses the backend predicate without path classification.
#[test]
fn legacy_postgres_source_uses_the_backend_predicate() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    for (source, expected) in [("import sys", "true"), ("import sqlite3", "false")] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .arg("postgres-keeper-source")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(source.as_bytes())
            .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success(), "{result:?}");
        assert_eq!(String::from_utf8(result.stdout).unwrap().trim(), expected);
    }
}

/// The native bridge uses the inventory classifier for explicit and inferred test paths.
#[test]
fn native_classifier_returns_the_expected_boolean() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    for (path, source, expected) in [
        (
            "tests/test_fixture.py",
            "from plangraph.keeper import db",
            "true",
        ),
        (
            "tests/test_fixture.py",
            "import sqlite3\nimport keeper_util",
            "false",
        ),
        ("tests/contract/test_fixture.py", "import sqlite3", "true"),
        (
            "nested/tests/test_fixture.py",
            "import keeper_util",
            "false",
        ),
    ] {
        let mut child = Command::new(test_python::cargo_binary("plangraph").unwrap())
            .args(["postgres-test-source", path])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(source.as_bytes())
            .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success(), "{result:?}");
        assert_eq!(String::from_utf8(result.stdout).unwrap().trim(), expected);
    }
}

/// Check both selectors where an import-based match should stay SQLite-only.
#[test]
fn sqlite_import_heuristic_does_not_send_tests_to_postgres() {
    let mut python = test_python::command();
    assert!(test_python::use_cargo_binary(&mut python, "plangraph"));
    let output = python
        .env(
            "PLANGRAPH_TEST_FLEET_SPAWND",
            test_python::cargo_binary("plangraph").unwrap(),
        )
        .current_dir(test_python::cargo_manifest::manifest_dir())
        .args([
            "-c",
            r#"
import sys
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch
sys.path.insert(0, '../../tools')
from pgtest import keeper_postgres_files, postgres_test_source
import merge_batch_plan

path = 'tests/test_fixture.py'
with TemporaryDirectory() as root:
    fixture = Path(root, path)
    fixture.parent.mkdir()
    for source, expected in [
        ('import sqlite3\nfrom plangraph.keeper import db', False),
        ('import sqlite3\nimport keeper_util', False),
        ('import sqlite3\nimport door_util', False),
        ('from plangraph import keeper\nimport sqlite3', False),
        ('from plangraph.keeper import db', True),
        ('import sys', False),
    ]:
        fixture.write_text(source, encoding='utf-8')
        assert keeper_postgres_files(root, [path]) == ([path] if expected else []), source
        with patch.object(merge_batch_plan, 'git') as git:
            git.return_value.stdout = source
            assert merge_batch_plan._postgres_test(root, 'head', path) == expected, source
assert postgres_test_source('tests/contract/test_fixture.py', 'import sqlite3')
assert postgres_test_source('tests/test_keeper_explicit.py', 'import sqlite3')
assert not postgres_test_source('nested/tests/test_fixture.py', 'import keeper_util')
"#,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
