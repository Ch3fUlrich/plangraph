#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

#[test]
fn python_tool_change_selects_the_rust_integration_test_that_names_it() {
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = test_python::command()
        .current_dir(repo)
        .args(["-c", PYTHON_TOOL_SELECTION])
        .output()
        .expect("run the Rust preflight selector fixture");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

const PYTHON_TOOL_SELECTION: &str = r#"
import os
import subprocess
import sys
import tempfile
from pathlib import Path
sys.path.insert(0, 'tools')
import ci_select
import preflight

with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    git_env = dict(os.environ, GIT_AUTHOR_NAME='Fixture', GIT_AUTHOR_EMAIL='fixture@example.invalid',
                   GIT_COMMITTER_NAME='Fixture', GIT_COMMITTER_EMAIL='fixture@example.invalid')
    def git(*args):
        subprocess.run(['git', *args], cwd=root, env=git_env, check=True, capture_output=True)
    def put(path, text):
        target = root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding='utf-8')
    git('init', '-q')
    put('tools/preflight.py', '# before')
    put('rust/Cargo.toml', '[workspace]\nmembers = ["worker-core"]\n')
    put('rust/worker-core/Cargo.toml', '[package]\nname = "worker-core"\nversion = "0.1.0"\n')
    put('rust/worker-core/src/lib.rs', '')
    put('rust/worker-core/tests/push_shared_target.rs', 'const TOOL: &str = "tools/preflight.py";')
    put('rust/worker-core/tests/unrelated.rs', 'const TOOL: &str = "tools/other.py";')
    put('tests/test_preflight.py', '# exercises preflight')
    git('add', '.')
    git('commit', '-qm', 'baseline')
    put('tools/preflight.py', '# after')
    git('add', '.')
    git('commit', '-qm', 'change tool')
    commands = preflight.rust_commands(root, 'HEAD^', 'HEAD')
    assert commands == [['cargo', 'test', '-p', 'worker-core', '--test', 'push_shared_target']], commands
    entry = ci_select.entry_set(root, 'HEAD^', 'HEAD')
    assert entry['windows'] and entry['rust_packages'] == ['worker-core'], entry
    assert any(command[-2:] == ['--test', 'push_shared_target']
               for command in entry['rust_tests']), entry
    brief_tests = preflight.brief_test_files(root, ['tools/preflight.py'])
    assert brief_tests == ['rust/worker-core/tests/push_shared_target.rs', 'tests/test_preflight.py']
    try:
        preflight.require_brief_test_files(brief_tests, ['tests/test_preflight.py'])
    except preflight.FailFamily as exc:
        assert 'rust/worker-core/tests/push_shared_target.rs' in str(exc), exc
    else:
        raise AssertionError('brief missing the Rust test passed')
    preflight.require_brief_test_files(brief_tests, brief_tests)
"#;

#[cfg(unix)]
#[test]
fn preflight_overrides_private_target_and_holds_shared_lease() {
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tmp = tempfile::tempdir().unwrap();
    // A stand-in for `plangraph rust-build env`: the seat environment carries what it prints.
    let stub = tmp.path().join("stub");
    std::fs::create_dir(&stub).unwrap();
    pg_worker_core::executable_test_support::write_executable(
        stub.join("plangraph"),
        "#!/bin/sh\nprintf 'CARGO_INCREMENTAL=1\\nCARGO_BUILD_JOBS=7\\n'\n",
    );
    let path = format!(
        "{}:{}",
        stub.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = test_python::command()
        .current_dir(&repo)
        .env("PATH", path)
        .env_remove("CI")
        .env_remove("CARGO_INCREMENTAL")
        .env_remove("CARGO_BUILD_JOBS")
        .env("PYTHONPATH", repo.join("src"))
        .env_remove(pg_worker_core::cargo_build_target::PIN_ENV)
        .env_remove(pg_worker_core::cargo_build_target::BUILD_MOUNTS)
        .env("PLANGRAPH_CARGO_TARGET_DIR", tmp.path().join("shared"))
        .env("CARGO_TARGET_DIR", tmp.path().join("private"))
        .args(["-c", r#"
import importlib.util, json, os, tempfile
from pathlib import Path
from unittest.mock import patch
import plangraph.spawner.host_ready as h
from plangraph.spawner.host_ready import cargo_lease, shared_cargo_target
spec = importlib.util.spec_from_file_location('preflight', 'tools/preflight.py')
p = importlib.util.module_from_spec(spec)
spec.loader.exec_module(p)
shared = Path(os.environ['PLANGRAPH_CARGO_TARGET_DIR'])
assert shared_cargo_target() == shared
seen = []
def run(command, cwd, env):
    if command[:2] == ['cargo', 'build']:
        # pg-policy builds in a directory of its own inside the shared target.
        assert Path(env['CARGO_TARGET_DIR']).parent == shared / 'policy-bin'
    else:
        assert env['CARGO_TARGET_DIR'] == str(shared)
    assert env['CARGO_INCREMENTAL'] == '1' and env['CARGO_BUILD_JOBS'] == '7'
    if command[0] == 'cargo':
        try:
            with cargo_lease(exclusive=True):
                raise AssertionError('preflight did not lease shared target')
        except OSError:
            pass
        seen.append(command)
        if command[1] == 'build':
            built = Path(tempfile.mkdtemp()) / 'pg-policy'
            built.write_text('')
            return 0, json.dumps(dict(reason='compiler-artifact', executable=str(built),
                                      target=dict(name='pg-policy', kind=['bin'])))
    return 0, ''
with patch.object(p, 'run', run), patch.object(p, 'rust_commands', return_value=[['cargo', 'test']]):
    assert p.main(['--base', 'HEAD', '--fast']) == 0
# The policy step's one pg-policy build runs first, under the same shared lease.
assert len(seen) == 2 and seen[0][:2] == ['cargo', 'build'], seen
config = Path(p.__file__).resolve().parents[1] / 'rust/.config/nextest.toml'
assert seen[1] == [
    'cargo', 'nextest', 'run', '--config-file', str(config), '--profile', 'default',
    '--no-fail-fast', '--no-tests=warn', '--color', 'never',
], seen
with cargo_lease(exclusive=True):
    # The shared lease has been released and the caller's private target was never used.
    assert not Path(os.environ['CARGO_TARGET_DIR']).exists()
seen.clear()
with patch.dict(os.environ, PLANGRAPH_CARGO_TARGET_CAP_GB='0'), patch.object(p, 'run', run), patch.object(p, 'rust_commands', return_value=[['cargo', 'test']]):
    assert p.main(['--base', 'HEAD', '--fast']) == 1
assert not seen, 'over-cap preflight built anyway'
"#])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
