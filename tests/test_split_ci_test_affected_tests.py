from pathlib import Path
import subprocess

import pytest
from test_affected_tests import selector


@pytest.mark.parametrize('job', ['pytest', 'pytest-postgres'])
def test_pytest_matrix_finishes_sibling_shards(job):
    import yaml

    workflow = yaml.safe_load((Path(__file__).resolve().parents[1]
                              / '.github/workflows/tests.yml').read_text())
    assert workflow['jobs'][job]['strategy']['fail-fast'] is False
    gate = workflow['jobs']['ci-gate']
    assert job in gate['needs']
    assert gate['if'] == '${{ always() }}'
    gate_step = next(step for step in gate['steps']
                     if 'tools/ci_select.py gate' in step.get('run', ''))
    assert gate_step['if'] == workflow['jobs']['select']['if']


@pytest.mark.parametrize('job', ['pytest', 'pytest-postgres'])
def test_ci_gate_rejects_failed_pytest_matrix(job):
    import json
    import sys

    root = Path(__file__).resolve().parents[1]
    needs = {name: {'result': 'success'} for name in (
        'select', 'scrub', 'file-size', 'new-code-lang', 'changelog-docs', job)}
    needs['select']['outputs'] = {job: 'true'}
    needs[job]['result'] = 'failure'  # GitHub aggregates any failing shard as failure.
    result = subprocess.run([sys.executable, str(root / 'tools/ci_select.py'),
                             'gate', '--needs', json.dumps(needs)],
                            capture_output=True, text=True)
    assert result.returncode == 1
    assert f'{job}: failure' in result.stdout + result.stderr


@pytest.mark.parametrize('changed', ['src/pkg/core.py', 'docs/x.md',
                                   '.github/workflows/tests.yml'])
def test_local_selection_always_includes_repository_policy_tests(tmp_path, changed):
    policies = {'tests/test_spawner_utf8.py', 'tests/test_check_file_size.py',
                'tests/test_check_new_code_lang.py', 'tests/test_check_changelog_docs.py'}
    files = {'src/pkg/core.py': 'VALUE = 1',
             **{f'tests/test_core_{index}.py': 'from pkg.core import VALUE' for index in range(45)},
             **{path: '' for path in policies}}
    for name, text in files.items():
        path = tmp_path / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    module = selector()
    plan = module.select_tests(tmp_path, [changed], local=True, files_only=True)
    assert policies <= set(plan['tests'])
    if changed == 'src/pkg/core.py':
        assert len(plan['tests']) == module.LOCAL_TEST_LIMIT
        assert plan['ci_deferred'] == 45 + len(policies) - module.LOCAL_TEST_LIMIT
        ci_plan = module.select_tests(tmp_path, [changed])
        assert len(ci_plan['tests']) == 45
        assert 'ci_deferred' not in ci_plan
        last = 'tests/test_core_44.py'
        assert last in module.select_tests(tmp_path, [changed, last], local=True,
                                           files_only=True)['tests']
    # Explicit shard/suite restrictions still apply to local selections.
    assert module.select_tests(tmp_path, [changed], local=True, files_only=True,
                               within=['tests/test_spawner_utf8.py'])['tests'] == ['tests/test_spawner_utf8.py']

def test_ci_uses_affected_on_every_non_full_event_and_has_no_nightly_full_run():
    import yaml

    workflow = yaml.safe_load((Path(__file__).resolve().parents[1]
                              / ".github/workflows/tests.yml").read_text())
    # pytest job runs all affected tests
    pytest_steps = workflow["jobs"]["pytest"]["steps"]
    pytest_checkout = next(s for s in pytest_steps if s.get("uses") == "actions/checkout@v4")
    assert pytest_checkout["with"]["fetch-depth"] == 0
    pytest_cmd = next(s["with"]["command"] for s in pytest_steps if s.get("name", "").startswith("pytest"))
    # Every event that is not the merge candidate, a push to main included, runs the affected selection.
    assert '[ "${{ needs.select.outputs.full }}" != "true" ]' in pytest_cmd and 'pull_request' not in pytest_cmd
    assert 'tools/affected_tests.py --base "$BASE_SHA" --local --files-only --keep-local-bound --skip-postgres --run -n auto' in pytest_cmd
    assert 'python tools/affected_tests.py --base "$BASE_SHA" --full --run -n auto --maxfail 10' in pytest_cmd

    # pytest-postgres job restricts affected tests via --within
    pg_steps = workflow["jobs"]["pytest-postgres"]["steps"]
    pg_checkout = next(s for s in pg_steps if s.get("uses") == "actions/checkout@v4")
    assert pg_checkout["with"]["fetch-depth"] == 0
    pg_cmd = next(s["with"]["command"] for s in pg_steps if s.get("name", "").startswith("pytest"))
    assert '[ "${{ needs.select.outputs.full }}" != "true" ]' in pg_cmd and 'pull_request' not in pg_cmd
    assert '--within tests/contract tests/test_keeper_pg_unit.py tests/test_keeper_pg_parity.py tests/test_keeper_pg_copy.py tests/test_projector_ddl.py tests/test_worker_claim.py tests/test_claim_parity_dispatch.py $FILES' in pg_cmd
    assert 'tools/affected_tests.py --base "$BASE_SHA"' in pg_cmd
    # On a full run, the full PG set also includes claim contract coverage.
    assert 'tests/test_projector_ddl.py tests/test_worker_claim.py tests/test_claim_parity_dispatch.py $FILES' in pg_cmd
    assert 'python tools/affected_tests.py --base "$BASE_SHA" --full --within tests/contract tests/test_keeper_pg_unit.py tests/test_keeper_pg_parity.py tests/test_keeper_pg_copy.py tests/test_projector_ddl.py tests/test_worker_claim.py tests/test_claim_parity_dispatch.py $FILES --run -n auto --maxfail 10' in pg_cmd

    # PyYAML's YAML 1.1 loader treats the GitHub key `on` as boolean True. The full suite runs once, at the
    # merge into main: no nightly schedule runs it a second time.
    assert "schedule" not in workflow.get("on", workflow.get(True))


def test_missing_pytest_has_named_fix(tmp_path, monkeypatch, capsys):
    import sys
    sel = selector()
    monkeypatch.setattr(sel, 'select_tests', lambda *a, **k: {'tests': ['tests/test_x.py']})
    monkeypatch.setattr(sel.importlib.util, 'find_spec', lambda name: None)
    monkeypatch.setattr(sel.subprocess, 'run', lambda *a, **k: pytest.fail('pytest process started'))
    monkeypatch.setattr(sys, 'argv', ['affected_tests.py', '--base', 'HEAD', '--changed', 'src/x.py', '--run'])
    assert sel.main(root=tmp_path) == 1
    out = capsys.readouterr()
    assert out.err.count('FAIL pytest-missing:') == 1
    assert '-m pip install' in out.err


@pytest.mark.parametrize('broad', ['.github/workflows/tests.yml', 'tests/conftest.py', 'tests/helpers.py', 'pyproject.toml'])
def test_local_selection_keeps_changed_tests_and_reverse_consumers(tmp_path, broad):
    files = {'src/pkg/core.py': 'VALUE = 1\n',
             'tests/test_api.py': 'from pkg.core import VALUE\n',
             'tests/test_written.py': 'def test_written(): pass\n',
             'tests/test_contract.py': repr(broad) + '\n',
             'tests/test_unrelated.py': 'def test_unrelated(): pass\n'}
    if broad.endswith('.py'):
        files[broad] = ''  # Existing suite controls; deletions use the base graph.
    for name, text in files.items():
        path = tmp_path / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    module = selector()
    changed = [broad, 'src/pkg/core.py', 'tests/test_written.py']
    assert module.select_tests(tmp_path, changed)['tests'] == ['tests']
    plan = module.select_tests(tmp_path, changed, files_only=True)
    assert set(plan['tests']) == {'tests/test_api.py', 'tests/test_written.py', 'tests/test_contract.py'}
    assert all((tmp_path / path).is_file() for path in plan['tests'])


def test_local_shared_controls_keep_all_named_consumers(tmp_path):
    directory = tmp_path / 'tests'
    directory.mkdir()
    (directory / 'conftest.py').write_text('')
    for index in range(30):
        (directory / f'test_ref_{index:02}.py').write_text('"tests/conftest.py"\n')
    (directory / 'test_written.py').write_text('def test_written(): pass\n')
    module = selector()
    plan = module.select_tests(tmp_path, ['tests/conftest.py', 'tests/test_written.py'], files_only=True)
    assert 'tests/test_written.py' in plan['tests']
    assert len(plan['tests']) == 31
    assert 'tests' not in plan['tests']


def test_local_unreadable_graph_refuses_instead_of_full_collection(tmp_path, monkeypatch, capsys):
    import sys
    (tmp_path / 'tests').mkdir()
    (tmp_path / 'tests/test_broken.py').write_text('def invalid(\n')
    module = selector()
    monkeypatch.setattr(module.subprocess, 'run', lambda *a, **k: pytest.fail('unreadable graph launched pytest'))
    monkeypatch.setattr(sys, 'argv', ['affected_tests.py', '--base', 'HEAD', '--changed', 'tests/test_broken.py', '--files-only', '--run'])
    assert module.main(root=tmp_path) == 1
    assert 'local-selection' in capsys.readouterr().err


@pytest.mark.parametrize('durations', [False, True])
def test_three_shards_cover_only_affected_selection(tmp_path, request, durations):
    import inspect
    import os
    import sys
    affected = selector()
    package = tmp_path / 'src/pkg'
    package.mkdir(parents=True)
    (package / '__init__.py').write_text('')
    (package / 'one.py').write_text('VALUE = 1\n')
    tests = tmp_path / 'tests'
    tests.mkdir()
    (tests / 'test_selected.py').write_text('from pkg.one import VALUE\ndef test_selected():\n    assert VALUE == 1\n')
    (tests / 'test_unselected.py').write_text('raise RuntimeError("unaffected file must never be collected")\n')
    plan = affected.select_tests(tmp_path, ['src/pkg/one.py'])
    assert plan['tests'] == ['tests/test_selected.py']
    conftest = request.config.pluginmanager.getplugin(str(Path(__file__).with_name('conftest.py')))
    assert conftest is not None
    hooks = vars(conftest)
    source = 'import os, sys, hashlib, pytest\nfrom pathlib import Path\n_PG = False\n'
    source += "_COMMITTED_QUARANTINE = Path('quarantine.json')  # absent in tmp_path: no ledger applies\n"
    source += '\n'.join(inspect.getsource(hooks[name]) for name in (
        'shard_items', 'pytest_collection_modifyitems', 'pytest_sessionfinish'))
    source += '\ndef pytest_runtest_logreport(report):\n    if report.when == "call":\n        with Path(os.environ["SHARD_TRACE"]).open("a") as stream:\n            stream.write(report.nodeid + "\\n")\n'
    (tmp_path / 'conftest.py').write_text(source)
    (tmp_path / 'pytest.ini').write_text('[pytest]\n')
    executed, empty = [], 0
    for index in range(3):
        trace = tmp_path / f'trace-{index}'
        env = dict(os.environ, PYTEST_SHARD=f'{index}/3', PYTEST_DISABLE_PLUGIN_AUTOLOAD='1',
                   PYTHONPATH=os.pathsep.join((str(tmp_path / 'src'), str(Path(__file__).resolve().parent))), SHARD_TRACE=str(trace))
        env.pop('PYTEST_SHARD_DURATIONS_FILE', None)
        if durations:
            weights = tmp_path / 'durations.json'
            weights.write_text('{"tests/test_selected.py::test_selected": 2.5}\n')
            env['PYTEST_SHARD_DURATIONS_FILE'] = str(weights)
        result = subprocess.run([sys.executable, '-m', 'pytest', '-q', '-c', str(tmp_path / 'pytest.ini'),
            '--confcutdir', str(tmp_path), *plan['tests']], cwd=tmp_path, env=env,
            capture_output=True, text=True, timeout=20)
        assert result.returncode == 0, result.stdout + result.stderr
        ran = trace.read_text().splitlines() if trace.exists() else []
        empty += not ran
        executed.extend(ran)
    assert empty == 2
    assert executed == ['tests/test_selected.py::test_selected']


@pytest.mark.parametrize('shard', ['0/3', '1/3', '2/3'])
def test_empty_affected_selection_never_invokes_default_collection(tmp_path, monkeypatch, shard):
    import sys
    affected = selector()
    monkeypatch.setenv('PYTEST_SHARD', shard)
    monkeypatch.setattr(affected, 'select_tests', lambda *a, **k: {'tests': []})
    monkeypatch.setattr(affected.subprocess, 'run', lambda *a, **k: pytest.fail('empty selection started pytest'))
    monkeypatch.setattr(sys, 'argv', ['affected_tests.py', '--base', 'HEAD', '--changed', 'docs/a.md', '--run'])
    assert affected.main(root=tmp_path) == 0


def _split_full_branches(command):
    """Split a bounded-step command at its `if [ "${{ needs.select.outputs.full }}" != "true" ]; then` branches."""
    marker = 'if [ "${{ needs.select.outputs.full }}" != "true" ]; then'
    assert marker in command
    _, tail = command.split(marker, 1)
    if '\nelse\n' in tail:
        non_full, rest = tail.split('\nelse\n', 1)
        full = rest.rsplit('\nfi', 1)[0]
    else:
        non_full, full = tail.split('\nfi', 1)
    return non_full, full


def test_the_merge_candidate_runs_the_push_entry():
    import re
    import yaml

    workflow = yaml.safe_load((Path(__file__).resolve().parents[1]
                              / ".github/workflows/tests.yml").read_text())
    for job in ("pytest", "pytest-postgres"):
        steps = [s for s in workflow["jobs"][job]["steps"]
                 if s.get("name", "").startswith("pytest (affected_tests.py run")]
        assert len(steps) == 1, (job, [s.get("name") for s in workflow["jobs"][job]["steps"]])
        command = steps[0]["with"]["command"]
        for line in command.splitlines():
            if "python -m pytest" in line:
                assert "--collect-only" in line, (job, line)
        non_full, full = _split_full_branches(command)
        assert "tools/affected_tests.py" in non_full and "tools/affected_tests.py" in full
        assert "--full" not in non_full and "--full" in full
        assert "--run -n auto --maxfail 10" in non_full and "--run -n auto --maxfail 10" in full
        if job == "pytest-postgres":
            non_full_within = re.search(r"--within\s+(.*?)\s+--run\b", non_full).group(1).split()
            full_within = re.search(r"--within\s+(.*?)\s+--run\b", full).group(1).replace("--full", "").split()
            assert non_full_within == full_within


@pytest.mark.parametrize("job", ["pytest", "pytest-postgres"])
def test_the_full_and_the_push_run_share_one_environment(job):
    import yaml

    workflow = yaml.safe_load((Path(__file__).resolve().parents[1]
                              / ".github/workflows/tests.yml").read_text())
    job_def = workflow["jobs"][job]
    assert "PYTEST_SHARD" in job_def["env"]
    steps = [s for s in job_def["steps"]
             if s.get("name", "").startswith("pytest (affected_tests.py run")]
    assert len(steps) == 1
    assert steps[0]["uses"] == "./.github/actions/bounded-step"
    assert steps[0]["env"]["BASE_SHA"] == "${{ needs.select.outputs.base }}"
