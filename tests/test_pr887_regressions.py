"""Regression coverage for the first split CI review."""
import ast
import importlib
import json
import os
import re
from pathlib import Path
import runpy
import signal
import subprocess
import sys
import time

import pytest
import yaml

ROOT = Path(__file__).resolve().parents[1]


FORK_GUARD = ("(github.event_name != 'pull_request' || "
              "github.event.pull_request.head.repo.full_name == github.repository)")
LINUX_CONDITION = ("vars.CI_SELF_HOSTED == '1' && "
                   "vars.CI_LINUX_RUNNER_LABELS != '' && " + FORK_GUARD)
WIN_CONDITION = ("vars.CI_SELF_HOSTED_WIN == '1' && "
                 "vars.CI_WIN_RUNNER_LABELS != '' && " + FORK_GUARD)


def test_workstation_runners_require_opt_in_and_trusted_pr_with_hosted_fallback():
    workflow = yaml.safe_load((ROOT / '.github/workflows/tests.yml').read_text())
    expected = {'pytest', 'rust', 'rust-test', 'rust-worker', 'rust-spike', 'rust-windows'}
    actual = set()
    for name, job in workflow['jobs'].items():
        runner = job['runs-on']
        if name in expected:
            actual.add(name)
            windows = name == 'rust-windows'
            labels = 'CI_WIN_RUNNER_LABELS' if windows else 'CI_LINUX_RUNNER_LABELS'
            fallback = 'windows-latest' if windows else 'ubuntu-24.04'
            condition = WIN_CONDITION if windows else LINUX_CONDITION
            assert runner == (f"${{{{ {condition} && fromJSON(vars.{labels}) "
                              f"|| '{fallback}' }}}}"), name
        else:
            assert runner == 'ubuntu-24.04', name
    assert actual == expected


def test_rust_windows_run_steps_use_bash():
    workflow = yaml.safe_load((ROOT / '.github/workflows/tests.yml').read_text())
    job = workflow['jobs']['rust-windows']
    assert job['defaults']['run']['shell'] == 'bash'
    assert all('shell' not in step for step in job['steps'])


def test_workflows_and_tests_keep_runner_labels_in_repository_variables():
    workflows = list((ROOT / '.github/workflows').glob('*.y*ml'))
    generic = {'self-hosted', 'linux', 'windows', 'x64'}
    for path in workflows:
        for job in yaml.safe_load(path.read_text()).get('jobs', {}).values():
            runner = job.get('runs-on')
            if runner is None:
                continue
            if isinstance(runner, list):
                assert set(runner) <= generic, path
            elif runner.startswith('${{'):
                windows = 'vars.CI_WIN_RUNNER_LABELS' in runner
                labels = 'CI_WIN_RUNNER_LABELS' if windows else 'CI_LINUX_RUNNER_LABELS'
                condition = WIN_CONDITION if windows else LINUX_CONDITION
                fallback = 'windows-latest' if windows else 'ubuntu-24.04'
                assert runner == (f"${{{{ {condition} && fromJSON(vars.{labels}) "
                                  f"|| '{fallback}' }}}}"), path
            else:
                assert runner in generic or re.fullmatch(
                    r'(?:ubuntu|windows|macos)-(?:latest|[0-9.]+)', runner), path
    # Check embedded label lists without recording any host label in the test.
    for path in workflows + list((ROOT / 'tests').rglob('*.py')):
        for match in re.finditer(r"\[[^\]\n]*['\"]self-hosted['\"][^\]\n]*\]",
                                 path.read_text()):
            labels = ast.literal_eval(match.group())
            assert set(labels) <= generic, path


def test_workstation_pytest_shard_matrix_matches_count_and_preserves_postgres():
    jobs = yaml.safe_load((ROOT / '.github/workflows/tests.yml').read_text())['jobs']
    assert jobs['pytest']['strategy']['matrix']['shard'] == (
        f"${{{{ fromJSON({LINUX_CONDITION} && '[0,1,2,3]' || '[0,1,2]') }}}}")
    assert jobs['pytest']['env']['PYTEST_SHARD'] == (
        '${{ matrix.shard }}/' + f'${{{{ {LINUX_CONDITION} && 4 || 3 }}}}')
    assert jobs['pytest-postgres']['strategy']['matrix']['shard'] == [0, 1, 2]
    assert jobs['pytest-postgres']['env']['PYTEST_SHARD'] == '${{ matrix.shard }}/3'


def workflow_env(tmp_path, **extra):
    """Environment whose `python` is the preflight interpreter, as in the hook.

    A host's bare `python` may lack pytest; the workflow steps must run with the
    interpreter the pre-push hook chose (PREFLIGHT_PYTHON), put first on PATH.
    """
    shim = tmp_path / 'preflight-bin'
    shim.mkdir(exist_ok=True)
    interpreter = os.environ.get('PREFLIGHT_PYTHON') or sys.executable
    (shim / 'python').write_text(f'#!/bin/sh\nexec {json.dumps(interpreter)} "$@"\n')
    (shim / 'python').chmod(0o755)
    return dict(os.environ, PATH=str(shim) + os.pathsep + os.environ['PATH'], **extra)


def test_workflow_env_python_ignores_a_bare_python_without_pytest(tmp_path, monkeypatch):
    bare = tmp_path / 'bare-bin'
    bare.mkdir()
    (bare / 'python').write_text('#!/bin/sh\necho "No module named pytest" >&2\nexit 1\n')
    (bare / 'python').chmod(0o755)
    monkeypatch.setenv('PATH', str(bare) + os.pathsep + os.environ['PATH'])
    result = subprocess.run(['bash', '-e', '-c', 'python -c "import pytest"'],
                            env=workflow_env(tmp_path), capture_output=True, text=True)
    assert result.returncode == 0, result.stderr


@pytest.mark.parametrize('job', ['pytest', 'pytest-postgres'])
def test_unsharded_collection_check_rejects_empty_suite(tmp_path, job):
    workflow = yaml.safe_load((ROOT / '.github/workflows/tests.yml').read_text())
    for candidate in workflow['jobs'][job]['steps']:
        if candidate.get('uses') == './.github/actions/bounded-step':
            candidate['run'] = candidate['with']['command']
    step_name = 'Check nonempty selection' if job == 'pytest' else 'Check nonempty collection'
    step = next((s for s in workflow['jobs'][job]['steps']
                 if s.get('name') == step_name), None)
    assert step is not None
    assert step['if'] == 'matrix.shard == 0'
    if job == 'pytest':
        assert step['timeout-minutes'] == 3
        assert 'pytest' not in step['run']
        assert '--run' not in step['run']
        assert '--collect-only' not in step['run']
        (tmp_path / 'tools').mkdir()
        for event, selected, expected in [('pull_request', [], 5),
                                          ('pull_request', ['tests/test_hidden.py'], 0),
                                          ('push', ['tests'], 0)]:
            plan = {'tests': selected}
            (tmp_path / 'tools/affected_tests.py').write_text(
                'import sys\nassert sys.argv[1:] == ["--base", "base-sha", "--local", "--files-only", "--keep-local-bound"]\n'
                f'print({json.dumps(plan)!r})\n')
            command = step['run'].replace('${{ github.event_name }}', event).replace('${{ needs.select.outputs.full }}', 'false')
            env = workflow_env(tmp_path, RUNNER_TEMP=str(tmp_path), BASE_SHA='base-sha')
            result = subprocess.run(['bash', '-e', '-c', command], cwd=tmp_path,
                                    env=env, capture_output=True, text=True)
            assert result.returncode == expected, result.stdout + result.stderr
            assert json.loads(result.stdout) == plan
            if expected == 5:
                assert 'Empty test selection' in result.stderr
        return
    (tmp_path / 'tests').mkdir()
    (tmp_path / 'tests/test_hidden.py').write_text('# keeper_util\ndef test_hidden(): pass\n')
    (tmp_path / 'tests/conftest.py').write_text(
        "def pytest_collection_modifyitems(items): items.clear()\n")
    if job == 'pytest-postgres':
        import re
        for name in set(re.findall(r'tests/[a-zA-Z0-9_/.]+', step['run'])):
            path = tmp_path / name
            if name.endswith('.py'):
                path.write_text('')
            else:
                path.mkdir(exist_ok=True)
        steps = workflow['jobs'][job]['steps']
        run = next(s['run'] for s in steps if s.get('name', '').startswith('pytest'))
        # Both PR and push guards must collect the exact Postgres execution selection.
        within = run.split('--within ', 1)[1].split(' --run', 1)[0]
        assert '--within ' + within + ' --run --collect-only' in step['run']
        assert '--collect-only ' + within in step['run']
        assert step['run'].split('if [', 1)[0].strip() in run
    command = step['run'].replace('${{ github.event_name }}', 'push').replace('${{ needs.select.outputs.full }}', 'true')
    env = workflow_env(tmp_path, PYTEST_SHARD='0/3', RUNNER_TEMP=str(tmp_path))
    result = subprocess.run(['bash', '-e', '-c', command], cwd=tmp_path, env=env,
                            capture_output=True, text=True)
    assert result.returncode == 5, result.stdout + result.stderr


def test_registry_guard_detects_added_worktree(tmp_path, config_guard):
    repo = tmp_path / 'repo'
    subprocess.run(['git', 'init', '-q', str(repo)], check=True)
    subprocess.run(['git', '-C', str(repo), '-c', 'user.name=Test',
                    '-c', 'user.email=test@example.invalid', 'commit', '-qm',
                    'initial', '--allow-empty'], check=True)
    with pytest.raises(AssertionError, match='worktree registry changed'):
        with config_guard(repo):
            subprocess.run(['git', '-C', str(repo), 'worktree', 'add', '--detach',
                            str(tmp_path / 'added')], check=True, capture_output=True)


@pytest.mark.parametrize('name', ['test_split_ci_test_affected_tests',
                                'test_split_ci_test_preflight', 'test_split_ci_hook'])
def test_split_modules_do_not_recollect_imported_tests(name):
    # Later split parts fold these wrappers into their original modules.
    if not (ROOT / 'tests' / (name + '.py')).exists():
        name = {'test_split_ci_test_affected_tests': 'test_affected_tests',
                'test_split_ci_test_preflight': 'test_preflight',
                'test_split_ci_hook': 'test_hooks_prepush'}[name]
    module = importlib.import_module(name)
    duplicates = [key for key, value in vars(module).items()
                  if key.startswith('test_') and callable(value)
                  and value.__module__ != module.__name__]
    assert duplicates == []


@pytest.mark.skipif(os.name != 'posix', reason='POSIX process group regression')
def test_preflight_timeout_kills_pytest_descendants(tmp_path, monkeypatch):
    from test_preflight import preflight
    script = tmp_path / 'affected_tests.py'
    pidfile = tmp_path / 'child.pid'
    script.write_text('import subprocess, sys, time\n'
                      'child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])\n'
                      f'open({str(pidfile)!r}, "w").write(str(child.pid))\n'
                      'time.sleep(30)\n')
    monkeypatch.setattr(preflight, 'TEST_TIMEOUT', 1)
    pid = None
    try:
        code, _ = preflight.run([sys.executable, str(script)], tmp_path, dict(os.environ))
        assert code == 1
        pid = int(pidfile.read_text())
        # A killed orphan can briefly remain a zombie until init reaps it.
        for _ in range(100):
            status = Path(f'/proc/{pid}/stat')
            try:
                if not status.exists() or status.read_text().split()[2] == 'Z':
                    break
            except (FileNotFoundError, ProcessLookupError):
                break
            time.sleep(.01)
        else:
            pytest.fail('pytest descendant survived the preflight timeout')
    finally:
        if pid is None and pidfile.exists():
            pid = int(pidfile.read_text())
        if pid is not None:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass


@pytest.mark.parametrize('ref,expected', [('refs/heads/main', 1), ('refs/heads/topic', 0), ('refs/tags/v1', 0)])
def test_missing_preflight_refuses_only_main(tmp_path, monkeypatch, capsys, ref, expected):
    hook = runpy.run_path(str(ROOT / 'tools/hooks/pre-push'))
    scope = hook['push_main'].__globals__
    from types import SimpleNamespace
    monkeypatch.setattr(sys, 'stdin', __import__('io').StringIO(
        f"{ref} {'1' * 40} {ref} {'0' * 40}\n"))
    monkeypatch.delenv('PREFLIGHT_SKIP', raising=False)
    monkeypatch.setitem(scope, 'git_out', lambda *a: str(tmp_path) if a[0] == 'rev-parse' else '')
    monkeypatch.setitem(scope, 'file_size_gate', lambda head: 0)
    monkeypatch.setitem(scope, 'preflight_checkout', lambda head: __import__('contextlib').nullcontext(tmp_path))
    monkeypatch.setitem(scope, 'commit_gate',
                        lambda head, remote_ref='', remote_sha='', *, open_prs=True: 0)
    monkeypatch.setitem(scope, 'base_commit', lambda remote_sha, local_sha: 'base')
    monkeypatch.setitem(scope, 'main_baselines', lambda local_sha: [])
    monkeypatch.setitem(scope, 'changelog_docs_warn', lambda base, head: None)
    monkeypatch.setitem(scope, 'git', lambda *a: SimpleNamespace(returncode=0, stdout=b''))
    assert hook['push_main']() == expected
    assert ('tools/preflight.py missing: push refused' in capsys.readouterr().err) == bool(expected)


@pytest.mark.parametrize('ignored', [False, True])
def test_affected_collection_is_unsharded_and_does_not_execute(tmp_path, monkeypatch, ignored):
    from test_affected_tests import selector
    (tmp_path / 'tests').mkdir()
    (tmp_path / 'tests/test_hidden.py').write_text('def test_hidden(): assert False\n')
    (tmp_path / 'tests/conftest.py').write_text(
        "import os\nassert not os.environ.get('PYTEST_SHARD')\n"
        + ("collect_ignore_glob = ['test_*.py']\n" if ignored else ''))
    monkeypatch.setenv('PYTEST_SHARD', '0/3')
    monkeypatch.setattr(sys, 'argv', ['affected_tests.py', '--base', 'HEAD', '--changed',
                                    'tests/conftest.py', '--run', '--collect-only'])
    assert selector().main(root=tmp_path) == (5 if ignored else 0)


def test_empty_shard_still_succeeds(monkeypatch, request):
    from pathlib import Path
    from types import SimpleNamespace
    # Several directories hold a conftest.py; `import conftest` names whichever was loaded last.
    conftest = request.config.pluginmanager.getplugin(str(Path(__file__).with_name('conftest.py')))
    monkeypatch.setenv('PYTEST_SHARD', '0/3')
    session = SimpleNamespace(exitstatus=pytest.ExitCode.NO_TESTS_COLLECTED)
    conftest.pytest_sessionfinish(session, session.exitstatus)
    assert session.exitstatus == pytest.ExitCode.OK


def test_sqlite_pytest_step_records_telemetry_and_slowest_tests_and_has_headroom():
    workflow = yaml.safe_load((ROOT / '.github/workflows/tests.yml').read_text())
    job = workflow['jobs']['pytest']
    assert job['timeout-minutes'] >= 30
    step = next(s for s in job['steps'] if 'PYTEST_SHARD_TELEMETRY_OUT' in s.get('env', {}))
    assert step['timeout-minutes'] >= 25
    assert int(step['with']['seconds']) >= 1485
    assert step['env']['PYTEST_SHARD_SLOWEST_OUT'] == '${{ runner.temp }}/pytest-slowest.txt'
    assert step['env']['PYTEST_SHARD_TELEMETRY_OUT'] == '${{ runner.temp }}/pytest-shard-telemetry.json'
    upload = next(
        s for s in job['steps']
        if str(s.get('uses', '')).startswith('actions/upload-artifact')
        and s.get('with', {}).get('name') == 'pytest-shard-telemetry-${{ matrix.shard }}'
    )
    assert upload['if'] == 'always()'
    assert upload['with']['path'] == '${{ runner.temp }}/pytest-shard-telemetry.json'


def test_bounded_step_keeps_command_status_when_telemetry_write_fails(tmp_path):
    action = yaml.safe_load((ROOT / '.github/actions/bounded-step/action.yml').read_text())
    script = action['runs']['steps'][0]['run']
    bin_dir = tmp_path / 'bin'
    bin_dir.mkdir()
    (bin_dir / 'python3').write_text('#!/bin/sh\nexit 1\n')
    (bin_dir / 'python3').chmod(0o755)
    for command, expected in [('exit 0', 0), ('exit 3', 3)]:
        env = dict(os.environ, PATH=str(bin_dir) + os.pathsep + os.environ['PATH'],
                   RUNNER_TEMP=str(tmp_path), CI_STEP_COMMAND=command, CI_STEP_SECONDS='30',
                   PYTEST_SHARD_TELEMETRY_OUT=str(tmp_path / 'telemetry.json'))
        result = subprocess.run(['bash', '-e', '-c', script], env=env, capture_output=True, text=True)
        assert result.returncode == expected, result.stdout + result.stderr
        assert f'CI step exit status: {expected}' in result.stdout
