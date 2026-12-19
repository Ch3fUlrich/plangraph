#[path = "../../test_support/python.rs"]
mod test_python;

/// Replay exercises the linked Rust parser through the archive-pinned bridge.
#[test]
fn windows_replay_uses_the_linked_parser_and_reports_landing_errors() {
    let mut python = test_python::command();
    assert!(test_python::use_cargo_binary(&mut python, "plangraph"));
    let parser = test_python::cargo_binary("plangraph").unwrap();
    let result = python
        .env("PLANGRAPH_TEST_FLEET_SPAWND", parser)
        .current_dir(test_python::cargo_manifest::manifest_dir())
        .args([
            "-c",
            r#"
import sys
sys.path.insert(0, '../../tools')
from merge_batch_plan import windows_commands
from merge_batch_util import MergeBatchError

workflow = 'jobs:\n  rust-windows:\n    steps:\n      - run: '
assert windows_commands(workflow + 'cargo test -p demo\n') == [['cargo', 'test', '-p', 'demo']]
for source, expected in [
    ('jobs: [\n', 'cannot parse tests.yml'),
    (workflow + 'echo hi\n', 'zero tests'),
    (workflow + '"cargo test -- bad;arg"\n', 'unsafe Windows Cargo argument'),
]:
    try:
        windows_commands(source)
    except MergeBatchError as exc:
        assert expected in str(exc), str(exc)
    else:
        raise AssertionError(f'accepted {source!r}')
"#,
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}
