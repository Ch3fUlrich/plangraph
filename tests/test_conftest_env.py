"""The writer environment is scrubbed before test fixtures execute."""
import os
import re
import subprocess
import sys
from pathlib import Path
import pytest

WRITER_VARIABLES = (
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "OPENCODE_DISABLE_PROJECT_CONFIG",
    "OPENCODE_DISABLE_CLAUDE_CODE",
    "OPENCODE_DISABLE_CLAUDE_CODE_SKILLS",
)


@pytest.fixture(scope="module")
def seeded_writer_env():
    """Module scope sets up before the function-scoped autouse scrub in tests/conftest.py."""
    patch = pytest.MonkeyPatch()
    for name in WRITER_VARIABLES:
        patch.setenv(name, "writer-sentinel")
    yield
    patch.undo()


def test_writer_variables_are_removed_before_test(seeded_writer_env):
    for name in WRITER_VARIABLES:
        assert name not in os.environ, name


@pytest.mark.parametrize("child", ["ops", "bin"])
@pytest.mark.parametrize("damage", ["loop", "permission"])
def test_strict_routing_child_stat_errors(tmp_path, monkeypatch, child, damage):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[1] / "tools"))
    import autoos_refs_roots as roots

    target = tmp_path / child
    if damage == "loop":
        target.symlink_to(child)
    else:
        target.mkdir()
        if os.geteuid() == 0:
            pytest.skip("root can search mode 0444 directories")
        tmp_path.chmod(0o444)
    try:
        with pytest.raises(roots.RootScanError, match="cannot read"):
            roots._scan_routing_tree(tmp_path, True)
    finally:
        tmp_path.chmod(0o700)


def test_gateway_config_is_isolated_from_home(tmp_path, monkeypatch):
    from plangraph.routing_support.clients import effective_gateway_base_url
    from plangraph.spawner import gateway_witness as gw

    # A real-looking HOME has an endpoint, but the shared fixture's XDG root
    # must keep this file out of ordinary endpoint resolution.
    home = tmp_path / "home"
    config = home / ".config"
    planted = config / "plangraph" / "omniroute-base-url"
    planted.parent.mkdir(parents=True)
    endpoint = "https://planted.invalid/v1"
    planted.write_text(endpoint)
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.delenv("PLANGRAPH_GATEWAY_URL")
    isolated = Path(os.environ["XDG_CONFIG_HOME"])
    assert isolated != config
    reads = []
    open_config = os.open

    def record_read(path, *args, **kwargs):
        reads.append(Path(path))
        return open_config(path, *args, **kwargs)

    monkeypatch.setattr(os, "open", record_read)
    assert effective_gateway_base_url() is None
    with pytest.raises(LookupError, match="gateway endpoint not configured"):
        gw.fetch_rows("plangraph-job", dict(os.environ), opener=pytest.fail)
    assert reads and set(reads) == {isolated / "plangraph" / "omniroute-base-url"}
    # Opt in to file configuration explicitly; also cover HOME/.config with
    # an injected environment so no real user's home can ever be consulted.
    monkeypatch.setenv("XDG_CONFIG_HOME", str(config))
    assert effective_gateway_base_url() == endpoint
    assert effective_gateway_base_url({"HOME": str(home)}) == endpoint


def test_session_git_configuration_is_isolated():
    assert os.environ.get('GIT_CONFIG_NOSYSTEM') == '1'
    path = Path(os.environ['GIT_CONFIG_GLOBAL'])
    assert path.name == 'global.gitconfig' and path.is_file()


@pytest.mark.parametrize('worktree', [False, True])
def test_git_config_guard_detects_change_at_teardown(tmp_path, worktree, config_guard):
    repo = tmp_path / 'repo'
    repo.mkdir()
    if worktree:
        metadata = tmp_path / 'metadata'
        gitdir = metadata / 'worktrees/lane'
        gitdir.mkdir(parents=True)
        (repo / '.git').write_text('gitdir: ' + str(gitdir) + '\n')
        (gitdir / 'commondir').write_text('../..\n')
    else:
        metadata = repo / '.git'
        metadata.mkdir()
    config = metadata / 'config'
    config.write_text('[core]\n bare = false\n')
    with pytest.raises(AssertionError, match='repository .git/config changed during pytest session'):
        with config_guard(repo):
            config.write_text('[core]\n bare = true\n')


def test_pytest_shards_preserve_groups_and_cover_every_case(shard_selector):
    from types import SimpleNamespace
    def item(name, group=None):
        return SimpleNamespace(nodeid=name, get_closest_marker=lambda _: SimpleNamespace(args=(group,), kwargs={}) if group else None)
    items = [item('a', 'together'), item('b', 'together'), item('c'), item('d')]
    shards = [shard_selector(items, f'{n}/3') for n in range(3)]
    assert sorted(x.nodeid for shard in shards for x in shard) == ['a', 'b', 'c', 'd']
    assert sum(any(x.nodeid == 'a' for x in shard) and any(x.nodeid == 'b' for x in shard) for shard in shards) == 1
    assert [[x.nodeid for x in shard_selector(list(reversed(items)), f'{n}/3')][::-1] for n in range(3)] == [[x.nodeid for x in shard] for shard in shards]


@pytest.mark.parametrize('linked', [False, True])
@pytest.mark.parametrize('change', ['add', 'remove', 'relocate'])
def test_guard_detects_worktree_registry_changes(tmp_path, config_guard, linked, change):
    repo, common = tmp_path / 'repo', tmp_path / 'metadata'
    repo.mkdir()
    (common / 'worktrees/old').mkdir(parents=True)
    (common / 'config').write_text('[core]\n')
    entry = common / 'worktrees/old/gitdir'
    entry.write_text(str(tmp_path / 'old/tree/.git') + '\n')
    if linked:
        (repo / '.git').write_text('gitdir: ' + str(common / 'worktrees/old') + '\n')
        (common / 'worktrees/old/commondir').write_text('../..\n')
    else:
        (repo / '.git').symlink_to(common, target_is_directory=True)
    with pytest.raises(AssertionError, match='worktree registry changed'):
        with config_guard(repo, registry_roots=(tmp_path,)):
            if change == 'add':
                (common / 'worktrees/new').mkdir()
                (common / 'worktrees/new/gitdir').write_text(str(tmp_path / 'new/tree/.git') + '\n')
            elif change == 'remove':
                entry.unlink()
            else:
                entry.write_text(str(tmp_path / 'moved/tree/.git') + '\n')


def test_guard_ignores_other_sessions_worktree_moves(tmp_path, config_guard, monkeypatch):
    repo = tmp_path / 'repo'
    metadata = repo / '.git'
    other = metadata / 'worktrees/other'
    other.mkdir(parents=True)
    (metadata / 'config').write_text('[core]\n')
    (metadata / 'HEAD').write_text('ref: refs/heads/main\n')
    (other / 'gitdir').write_text(str(tmp_path / 'other/.git'))
    with config_guard(repo, registry_roots=(tmp_path / 'test-owned',)):
        (metadata / 'HEAD').write_text('ref: refs/heads/another-session\n')
        (other / 'HEAD').write_text('b' * 40)
        (other / 'gitdir').write_text(str(tmp_path / 'elsewhere/.git'))
        read_text = Path.read_text
        def disappearing(path, *args, **kwargs):
            if path == other / 'gitdir': path.unlink()
            return read_text(path, *args, **kwargs)
        monkeypatch.setattr(Path, 'read_text', disappearing)


@pytest.mark.parametrize('boundary', ['preflight', 'selector', 'pytest'])
def test_test_environment_uses_git_discovery_and_removes_config_prefix(tmp_path, monkeypatch, boundary, request):
    import runpy
    from test_affected_tests import selector
    root = Path(__file__).resolve().parents[1]
    # Nested suites register their own conftest under the same Python module name.
    # Exercise that collision even when this file is selected without those suites.
    monkeypatch.setitem(sys.modules, 'conftest', object())
    root_conftest = request.config.pluginmanager.get_plugin(str(root / 'tests/conftest.py'))
    assert root_conftest is not None
    helper = (runpy.run_path(str(root / 'tools/preflight.py'))['test_environment'] if boundary == 'preflight'
              else selector().test_environment if boundary == 'selector' else root_conftest._test_environment)
    inherited = dict(GIT_DIR='caller', GIT_FUTURE_BINDING='caller', GIT_PREFIX='prefix/',
                     GIT_CONFIG='caller', GIT_CONFIG_GLOBAL='caller', GIT_CONFIG_NOSYSTEM='1',
                     GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_7='caller', GIT_CONFIG_VALUE_7='caller',
                     git_config_future='caller', PATH='preserved', GIT_SSH_COMMAND='preserved')
    before = dict(inherited)
    def discover(command, **kwargs):
        assert command == ['git', 'rev-parse', '--local-env-vars']
        assert kwargs['env'] == inherited
        return 'GIT_DIR\nGIT_FUTURE_BINDING\n'
    monkeypatch.setattr(subprocess, 'check_output', discover)
    assert helper(tmp_path, inherited) == {'PATH': 'preserved', 'GIT_SSH_COMMAND': 'preserved'}
    assert inherited == before  # Hook-owned Git calls retain their original context.


def test_selector_git_discovery_failure_never_launches_tests(tmp_path, monkeypatch):
    from test_affected_tests import selector
    (tmp_path / 'tests').mkdir()
    (tmp_path / 'tests/test_fixture.py').touch()
    def unavailable(*args, **kwargs):
        raise subprocess.CalledProcessError(1, args[0])
    monkeypatch.setattr(subprocess, 'check_output', unavailable)
    monkeypatch.setattr(subprocess, 'run', lambda *a, **k: pytest.fail('test process launched'))
    module = selector()
    monkeypatch.setattr(module, 'select_tests', lambda *a, **k: {'tests': ['tests/test_fixture.py']})
    monkeypatch.setattr(sys, 'argv', ['affected_tests', '--base', 'HEAD', '--changed',
                                   'tests/test_fixture.py', '--run'])
    assert module.main(root=tmp_path) == 1


@pytest.mark.parametrize("filename", ["docker.sock", "anchor.sock", "silent.sock"])
def test_short_socket_dir_ignores_long_tmpdir(tmp_path, monkeypatch, request, filename):
    import socket
    import tempfile
    long_root = tmp_path / ("long-user-" * 12)
    long_root.mkdir()
    monkeypatch.setenv("TMPDIR", str(long_root))
    monkeypatch.setattr(tempfile, "tempdir", str(long_root))
    directory = request.getfixturevalue("short_socket_dir")
    address = directory / filename
    assert directory.parent == Path("/tmp")
    assert len(os.fsencode(address)) < 100
    with socket.socket(socket.AF_UNIX) as server:
        server.bind(str(address))
        server.listen()
        with socket.socket(socket.AF_UNIX) as client:
            client.connect(str(address))


@pytest.mark.parametrize("encoded", [False, True])
def test_unix_socket_guard_rejects_tmp_path(tmp_path, encoded):
    import socket
    address = tmp_path / "bad.sock"
    with socket.socket(socket.AF_UNIX) as server:
        with pytest.raises(AssertionError, match="use short_socket_dir"):
            server.bind(os.fsencode(address) if encoded else str(address))


@pytest.mark.parametrize("encoded", [False, True])
def test_unix_socket_guard_rejects_long_paths(encoded):
    import socket
    address = "/tmp/" + "é" * 48
    assert len(address) < 100 <= len(os.fsencode(address))
    with socket.socket(socket.AF_UNIX) as server:
        with pytest.raises(AssertionError, match="use short_socket_dir"):
            server.bind(os.fsencode(address) if encoded else address)


def test_pytest_shards_balance_recorded_durations(tmp_path, monkeypatch, shard_selector):
    import json
    from types import SimpleNamespace

    timings = {'a': 9, 'b': 6, 'c': 4, 'd': 3, 'e': 2}
    path = tmp_path / 'durations.json'
    path.write_text(json.dumps(timings))
    monkeypatch.setenv('PYTEST_SHARD_DURATIONS_FILE', str(path))
    items = [
        SimpleNamespace(
            nodeid=name,
            get_closest_marker=lambda _, name=name: (
                SimpleNamespace(args=('group',), kwargs={}) if name in ('c', 'e') else None
            ),
        )
        for name in 'abcde'
    ]
    shards = [shard_selector(items, f'{index}/2') for index in range(2)]
    assert [[item.nodeid for item in shard] for shard in shards] == [['a', 'd'], ['b', 'c', 'e']]
    assert [sum(timings[item.nodeid] for item in shard) for shard in shards] == [12, 12]


@pytest.mark.parametrize(('now', 'mode', 'expected'), [
    ('2026-11-24T09:00:00+00:00', 'blocking', ['test_regular']),
    ('2026-11-24T09:00:00+00:00', 'quarantine', ['test_flaky[user@example.invalid]']),
    ('2026-11-25T09:00:00+00:00', 'blocking', ['test_regular', 'test_flaky[user@example.invalid]']),
    ('2026-11-25T09:00:00+00:00', 'quarantine', []),
])
def test_pytest_quarantine_expires(tmp_path, now, mode, expected):
    import json
    from datetime import datetime
    from types import SimpleNamespace

    from _split_ci_environment import quarantine_items

    ledger = tmp_path / 'quarantine.json'
    ledger.write_text(json.dumps({
        'test_flaky[user@example.invalid]': {
            'owner': 'plangraph:FIX-THE-FLAKE',
            'starts': '2026-11-23T09:00:00+00:00',
            'expires': '2026-11-25T09:00:00+00:00',
        }
    }))
    items = [SimpleNamespace(nodeid=nodeid) for nodeid in ['test_regular', 'test_flaky[user@example.invalid]@contract']]
    selected, active = quarantine_items(items, ledger, mode, datetime.fromisoformat(now))
    assert [item.nodeid.removesuffix('@contract') for item in selected] == expected
    assert active == ({'test_flaky[user@example.invalid]': 'plangraph:FIX-THE-FLAKE'} if now.startswith('2026-11-24') else {})


def _quarantine_entry(**overrides):
    entry = {
        'owner': 'plangraph:FIX-THE-FLAKE',
        'starts': '2026-11-23T09:00:00+00:00',
        'expires': '2026-11-25T09:00:00+00:00',
    }
    entry.update(overrides)
    return entry


@pytest.mark.parametrize('entry', [
    _quarantine_entry(expires='2026-11-25T10:00:00+00:00'),  # 49 h window
    _quarantine_entry(expires='2026-11-23T09:00:00+00:00'),  # zero-length window
    _quarantine_entry(expires='2026-11-22T09:00:00+00:00'),  # negative window
    _quarantine_entry(owner='FIX-THE-FLAKE'),
    _quarantine_entry(owner='plangraph:'),
    _quarantine_entry(owner=None),
    {key: value for key, value in _quarantine_entry().items() if key != 'owner'},
    _quarantine_entry(starts='2026-11-23T09:00:00'),  # naive timestamp
    _quarantine_entry(expires='2026-11-25T09:00:00'),
    _quarantine_entry(starts='2026-11-23T10:00:00+01:00', expires='2026-11-25T10:00:00+01:00'),  # not UTC
], ids=['49h', 'zero', 'negative', 'bare-owner', 'empty-owner', 'null-owner', 'missing-owner',
        'naive-starts', 'naive-expires', 'non-utc'])
def test_pytest_quarantine_rejects_unsafe_ledger_entries(tmp_path, entry):
    import json
    from datetime import datetime, timezone
    from types import SimpleNamespace

    from _split_ci_environment import quarantine_items

    ledger = tmp_path / 'quarantine.json'
    ledger.write_text(json.dumps({'test_flaky': entry}))
    with pytest.raises(pytest.UsageError, match='PYTEST_QUARANTINE_FILE'):
        quarantine_items([SimpleNamespace(nodeid='test_flaky')], ledger, 'blocking',
                         datetime(2026, 11, 24, 9, tzinfo=timezone.utc))


def test_pytest_quarantine_accepts_a_window_of_exactly_48_hours(tmp_path):
    import json
    from datetime import datetime, timezone
    from types import SimpleNamespace

    from _split_ci_environment import quarantine_items

    ledger = tmp_path / 'quarantine.json'
    ledger.write_text(json.dumps({'test_flaky': _quarantine_entry()}))
    selected, active = quarantine_items([SimpleNamespace(nodeid='test_flaky')], ledger, 'quarantine',
                                        datetime(2026, 11, 24, 9, tzinfo=timezone.utc))
    assert [item.nodeid for item in selected] == ['test_flaky'] and active == {'test_flaky': 'plangraph:FIX-THE-FLAKE'}


@pytest.mark.parametrize(('mode', 'expected'), [('blocking', ['test_flaky']), ('quarantine', [])])
def test_pytest_quarantine_window_that_has_not_begun_stays_blocking(tmp_path, mode, expected):
    import json
    from datetime import datetime, timezone
    from types import SimpleNamespace

    from _split_ci_environment import quarantine_items

    ledger = tmp_path / 'quarantine.json'
    ledger.write_text(json.dumps({'test_flaky': _quarantine_entry(
        starts='2026-11-25T09:00:00+00:00', expires='2026-11-26T09:00:00+00:00')}))
    selected, active = quarantine_items([SimpleNamespace(nodeid='test_flaky')], ledger, mode,
                                        datetime(2026, 11, 24, 9, tzinfo=timezone.utc))
    assert [item.nodeid for item in selected] == expected and active == {}


def test_pytest_quarantine_rejects_a_naive_run_timestamp(tmp_path):
    import json
    from datetime import datetime
    from types import SimpleNamespace

    from _split_ci_environment import quarantine_items

    ledger = tmp_path / 'quarantine.json'
    ledger.write_text(json.dumps({'test_flaky': _quarantine_entry()}))
    with pytest.raises(pytest.UsageError, match='PYTEST_QUARANTINE_FILE'):
        quarantine_items([SimpleNamespace(nodeid='test_flaky')], ledger, 'blocking', datetime(2026, 11, 24, 9))


@pytest.mark.parametrize('parallel', [False, True])
def test_pytest_writes_shard_durations_through_conftest(tmp_path, parallel):
    import json
    import subprocess

    root = Path(__file__).resolve().parents[1]
    nodeid = 'tests/test_conftest_env.py::test_pytest_shards_preserve_groups_and_cover_every_case'
    data = tmp_path / 'durations.json'
    worker_args = []
    if parallel:
        pytest.importorskip('xdist')
        worker_args = ['-n', '2', '--dist', 'loadgroup']
    result = subprocess.run(
        [sys.executable, '-m', 'pytest', '-q', *worker_args, nodeid],
        cwd=root, env=dict(_nested_pytest_env(), PYTEST_SHARD_DURATIONS_OUT=str(data)),
        capture_output=True, text=True, timeout=30,
    )
    assert result.returncode == 0, result.stdout + result.stderr
    durations = json.loads(data.read_text(encoding='utf-8'))
    assert list(durations) == [nodeid]
    assert durations[nodeid] > 0


def test_pytest_shard_durations_sum_setup_call_and_teardown(tmp_path, monkeypatch):
    import json
    from types import SimpleNamespace

    from _pytest.reports import TestReport
    from _split_ci_environment import pytest_terminal_summary

    def report(nodeid, when, duration):
        return TestReport(nodeid, ('f.py', 0, 't'), {}, 'passed', None, when, duration=duration)

    stats = {'passed': [report('t.py::a@grp', 'setup', 0.5), report('t.py::a@grp', 'call', 2.0),
                        report('t.py::a@grp', 'teardown', 0.25)]}
    out = tmp_path / 'durations.json'
    monkeypatch.setenv('PYTEST_SHARD_DURATIONS_OUT', str(out))
    pytest_terminal_summary(SimpleNamespace(stats=stats), pytest.ExitCode.OK)
    assert json.loads(out.read_text(encoding='utf-8')) == {'t.py::a': 2.75}


def test_pytest_quarantine_is_applied_during_collection(tmp_path):
    import json
    import subprocess

    root = Path(__file__).resolve().parents[1]
    nodeid = 'tests/test_conftest_env.py::test_pytest_shards_preserve_groups_and_cover_every_case'
    ledger = tmp_path / 'quarantine.json'
    ledger.write_text(json.dumps({
        nodeid: {
            'owner': 'plangraph:FIX-THE-FLAKE',
            'starts': '2026-11-23T09:00:00+00:00',
            'expires': '2026-11-25T09:00:00+00:00',
        },
    }), encoding='utf-8')
    env = dict(_nested_pytest_env(), PYTEST_QUARANTINE_FILE=str(ledger),
               PYTEST_QUARANTINE_AS_OF='2026-11-24T09:00:00+00:00')
    for mode, code, outcome in [('blocking', 5, '1 deselected'), ('quarantine', 0, '1 passed')]:
        result = subprocess.run(
            [sys.executable, '-m', 'pytest', '-q', nodeid], cwd=root,
            env=dict(env, PYTEST_QUARANTINE_MODE=mode),
            capture_output=True, text=True, timeout=30,
        )
        assert result.returncode == code, result.stdout + result.stderr
        assert outcome in result.stdout
        assert f'QUARANTINED {nodeid} owner=plangraph:FIX-THE-FLAKE mode={mode}' in result.stdout


def _nested_pytest_env():
    return {key: value for key, value in os.environ.items() if not key.startswith('PYTEST_')}


HANGING = '''
import time
import pytest
from _split_ci_environment import timeout_extended


@pytest.fixture
def stuck():
    time.sleep(60)


def test_hangs():
    time.sleep(60)


@pytest.mark.timeout(1)
def test_marker_budget():
    time.sleep(60)


def test_stuck_setup(stuck):
    pass


def test_extended_step_has_its_own_budget():
    with timeout_extended(5):
        time.sleep(2.5)


def test_quick():
    pass
'''


def _plugin_run(tmp_path, *args, **env):
    import time
    root = Path(__file__).resolve().parents[1]
    run_env = dict(_nested_pytest_env(),
                   PYTHONPATH=os.pathsep.join(str(root / part) for part in ('tests', 'src')), **env)
    start = time.monotonic()
    result = subprocess.run([sys.executable, '-m', 'pytest', '-q', '-p', 'no:cacheprovider',
                             '-p', '_split_ci_environment', *args], cwd=tmp_path, env=run_env,
                            capture_output=True, text=True, timeout=120)
    return result, time.monotonic() - start


def test_a_hanging_test_fails_by_name_within_its_timeout(tmp_path):
    (tmp_path / 'test_hang.py').write_text(HANGING)
    result, elapsed = _plugin_run(tmp_path, 'test_hang.py', PYTEST_TEST_TIMEOUT='2')
    out = result.stdout + result.stderr
    assert result.returncode == 1, out
    assert 'TEST-TIMEOUT test_hang.py::test_hangs (call) exceeded 2s' in out
    assert 'TEST-TIMEOUT test_hang.py::test_marker_budget (call) exceeded 1s' in out
    assert 'TEST-TIMEOUT test_hang.py::test_stuck_setup (setup) exceeded 2s' in out
    assert re.search(r'2 failed, 2 passed, (1 warning, )?1 error', out), out
    assert elapsed < 60


def test_test_timeout_rejects_a_budget_that_is_not_seconds():
    from types import SimpleNamespace
    from _split_ci_environment import phase_timeout_seconds

    item = SimpleNamespace(nodeid='t::x', get_closest_marker=lambda name: None)
    assert phase_timeout_seconds(item, {}) == 300
    assert phase_timeout_seconds(item, {'PYTEST_TEST_TIMEOUT': '0'}) == 0
    for raw in ('soon', '-1', 'inf', 'nan'):
        with pytest.raises(pytest.UsageError, match='not a number of seconds'):
            phase_timeout_seconds(item, {'PYTEST_TEST_TIMEOUT': raw})


def test_quarantined_test_runs_but_cannot_fail_the_run(tmp_path):
    import json
    (tmp_path / 'test_q.py').write_text('def test_flaky():\n    assert False\n\ndef test_ok():\n    pass\n')
    ledger = tmp_path / 'quarantine.json'
    ledger.write_text(json.dumps({'test_q.py::test_flaky': {
        'owner': 'plangraph:FIX-THE-FLAKE', 'starts': '2026-11-23T09:00:00+00:00',
        'expires': '2026-11-25T09:00:00+00:00'}}), encoding='utf-8')
    (tmp_path / 'conftest.py').write_text(
        'import os\nfrom pathlib import Path\nfrom datetime import datetime\n'
        'from _split_ci_environment import quarantine_items\n'
        'def pytest_collection_modifyitems(config, items):\n'
        "    quarantine_items(items, Path(os.environ['LEDGER']), 'xfail',\n"
        "                     datetime.fromisoformat('2026-11-24T09:00:00+00:00'))\n")
    result, _ = _plugin_run(tmp_path, '-rx', 'test_q.py', LEDGER=str(ledger))
    assert result.returncode == 0, result.stdout + result.stderr
    assert '1 passed, 1 xfailed' in result.stdout
    assert 'QUARANTINED owner=plangraph:FIX-THE-FLAKE' in result.stdout


def test_the_committed_quarantine_ledger_applies_in_xfail_mode_by_default():
    from datetime import datetime, timezone
    from _split_ci_environment import quarantine_items

    ledger = Path(__file__).resolve().parent / 'quarantine.json'
    quarantine_items([], ledger, 'xfail', datetime.now(timezone.utc))
    hook = (ledger.parent / 'conftest.py').read_text().split('def pytest_collection_modifyitems', 1)[1]
    assert "'blocking' if ledger else 'xfail'" in hook and 'ledger = ledger or _COMMITTED_QUARANTINE' in hook


@pytest.mark.parametrize('budget', [0, 301])
def test_timeout_exemption_needs_a_reason(tmp_path, budget):
    (tmp_path / 'test_exempt.py').write_text(
        'import pytest\n' f'@pytest.mark.timeout({budget}, reason="  ")\n'
        'def test_exempt():\n    pass\n')
    result, _ = _plugin_run(tmp_path, 'test_exempt.py')
    assert result.returncode != 0
    assert 'timeout exemption requires a nonempty reason' in result.stdout + result.stderr


@pytest.mark.skipif(os.name != 'posix', reason='uses a disposable executable on PATH')
def test_cold_train_cli_fixture_keeps_its_own_budget_under_xdist(tmp_path):
    pytest.importorskip('xdist')
    marker = tmp_path / 'cargo-ran'
    executable = tmp_path / 'plangraph'
    executable.write_text('#!/bin/sh\nexit 0\n')
    executable.chmod(0o700)
    cargo = tmp_path / 'cargo'
    cargo.write_text(f'#!{sys.executable}\n'
                     'import json, time\nfrom pathlib import Path\n'
                     f'with Path({str(marker)!r}).open("a") as log:\n'
                     '    log.write("build\\n")\n'
                     'time.sleep(1.4)\n'
                     'print(json.dumps({"reason": "compiler-artifact", '
                     f'"target": {{"name": "plangraph"}}, "executable": {str(executable)!r}}}))\n')
    cargo.chmod(0o700)
    tests = tmp_path / 'tests'
    tests.mkdir()
    (tests / 'conftest.py').write_text('from merge_batch_env import train_cli\n')
    (tests / 'test_cold.py').write_text(
        'def test_a(train_cli):\n    assert train_cli.is_file()\n\n'
        'def test_b(train_cli):\n    assert train_cli.is_file()\n')
    result, elapsed = _plugin_run(
        tmp_path, '-n', '2', '--dist', 'loadgroup', 'tests',
        PATH=os.pathsep.join((str(tmp_path), os.environ['PATH'])),
        PYTEST_TEST_TIMEOUT='0.8', PYTEST_TIMEOUT_BACKSTOP_GRACE='0.5',
        PLANGRAPH_TEST_CLI='')
    assert result.returncode == 0, result.stdout + result.stderr
    assert '2 passed' in result.stdout
    assert marker.read_text().splitlines() == ['build']
    assert elapsed < 8


@pytest.mark.skipif(not sys.platform.startswith('linux'), reason='checks the Linux process tree')
def test_train_cli_build_deadline_reaps_cargo_and_its_child(tmp_path, monkeypatch):
    """A fixture Cargo build gets its own deadline and never publishes a partial path."""
    import merge_batch_env
    from plangraph.spawner.proc_kill import alive

    cargo = tmp_path / 'cargo'
    marker = tmp_path / 'build-processes'
    cargo.write_text(
        f'#!{sys.executable}\n'
        'import os, signal, subprocess, sys, time\n'
        'from pathlib import Path\n'
        'signal.signal(signal.SIGTERM, signal.SIG_IGN)\n'
        'child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(8)"],\n'
        '                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)\n'
        f'Path({str(marker)!r}).write_text(f"{{os.getpid()}} {{child.pid}}")\n'
        'time.sleep(2)\n'
        'child.terminate()\n'
        'child.wait()\n',
    )
    cargo.chmod(0o700)
    monkeypatch.setenv('PATH', os.pathsep.join((str(tmp_path), os.environ['PATH'])))
    monkeypatch.setattr(merge_batch_env, 'TRAIN_CLI_BUILD_TIMEOUT', 1, raising=False)
    with pytest.raises(pytest.fail.Exception, match='HUNG train-cli fixture: Cargo build exceeded 1s'):
        merge_batch_env.build_train_cli(tmp_path)
    assert not (tmp_path / 'train-cli-path').exists()
    assert not any(alive(int(pid), None) for pid in marker.read_text().split())


PATCHED_CLOCK = '''
import time
import pytest


@pytest.fixture
def frozen_clock(monkeypatch):
    # The way tests/test_cost_context.py freezes the clock for the whole process.
    monkeypatch.setattr(time, 'monotonic', lambda: 0)


def test_with_a_frozen_monotonic_clock(frozen_clock):
    time.sleep(1.5)
'''


@pytest.mark.skipif(not sys.platform.startswith('linux'), reason='the hang watchdog is Linux only')
def test_the_hang_watchdog_ignores_a_test_that_patches_time_monotonic(tmp_path):
    (tmp_path / 'test_clock.py').write_text(PATCHED_CLOCK)
    result, _ = _plugin_run(tmp_path, 'test_clock.py', PYTEST_TEST_TIMEOUT='30')
    out = result.stdout + result.stderr
    assert 'HUNG' not in out and 'TEST-TIMEOUT' not in out, out
    assert result.returncode == 0 and '1 passed' in out, out


def test_pytest_shard_split_tool_enforces_70_percent_bound(tmp_path, monkeypatch, shard_selector):
    import json
    from types import SimpleNamespace

    timings = {'a': 6.0, 'b': 5.0, 'c': 5.0}
    path = tmp_path / 'durations.json'
    path.write_text(json.dumps(timings), encoding='utf-8')
    monkeypatch.setenv('PYTEST_SHARD_DURATIONS_FILE', str(path))
    items = [SimpleNamespace(nodeid=name, get_closest_marker=lambda _: None) for name in ('a', 'b', 'c')]

    monkeypatch.setenv('CI_STEP_SECONDS', '15')
    shards = [shard_selector(items, f'{index}/2') for index in range(2)]
    assert [[item.nodeid for item in shard] for shard in shards] == [['a'], ['b', 'c']]

    monkeypatch.setenv('CI_STEP_SECONDS', '14')
    with pytest.raises(pytest.UsageError, match='70%'):
        shard_selector(items, '0/2')

    monkeypatch.setenv('PYTEST_SHARD_WORKERS', '2')
    assert [item.nodeid for item in shard_selector(items, '1/2')] == ['b', 'c']

    script = Path(__file__).resolve().with_name('_split_ci_environment.py')
    ok = subprocess.run(
        [sys.executable, str(script), '--split-check', '--shards', '2',
         '--durations', str(path), '--bound', '15'],
        capture_output=True, text=True, timeout=15,
    )
    assert ok.returncode == 0, ok.stdout + ok.stderr
    payload = json.loads(ok.stdout)
    assert payload['estimates'] == [6.0, 10.0]
    assert payload['limit_seconds'] == pytest.approx(10.5)

    bad = subprocess.run(
        [sys.executable, str(script), '--split-check', '--shards', '2',
         '--durations', str(path), '--bound', '14'],
        capture_output=True, text=True, timeout=15,
    )
    assert bad.returncode == 1
    assert '70%' in bad.stderr


def test_pytest_records_slowest_tests_incrementally_for_timed_out_run(tmp_path):
    import time
    (tmp_path / 'test_slow_log.py').write_text(
        'import time\n'
        'def test_fast():\n    pass\n'
        'def test_slow():\n    time.sleep(0.35)\n'
        'def test_hang():\n    time.sleep(30)\n'
    )
    slowest = tmp_path / 'slowest.txt'
    root = Path(__file__).resolve().parents[1]
    run_env = dict(_nested_pytest_env(),
                   PYTHONPATH=os.pathsep.join(str(root / part) for part in ('tests', 'src')),
                   PYTEST_SHARD_SLOWEST_OUT=str(slowest),
                   PYTEST_SHARD_SLOWEST_INTERVAL='0.05')
    proc = subprocess.Popen(
        [sys.executable, '-m', 'pytest', '-q', '-p', 'no:cacheprovider',
         '-p', '_split_ci_environment', 'test_slow_log.py'],
        cwd=tmp_path, env=run_env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    try:
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            text = slowest.read_text(encoding='utf-8') if slowest.exists() else ''
            if 'test_slow_log.py::test_slow' in text and 'test_slow_log.py::test_hang' in text:
                break
            time.sleep(0.05)
        else:
            pytest.fail(f'slowest output never recorded completed + in-flight tests: {slowest.read_text() if slowest.exists() else "<missing>"}')
    finally:
        proc.kill()
        proc.communicate(timeout=5)
    recorded = slowest.read_text(encoding='utf-8')
    assert 'test_slow_log.py::test_slow' in recorded
    assert 'test_slow_log.py::test_hang' in recorded


def test_slowest_flusher_is_one_thread_started_at_configure_and_stopped_at_finish(tmp_path, monkeypatch):
    import threading
    from types import SimpleNamespace
    import _split_ci_environment as env

    monkeypatch.setenv('PYTEST_SHARD_SLOWEST_OUT', str(tmp_path / 'slow.txt'))
    monkeypatch.setenv('PYTEST_SHARD_SLOWEST_INTERVAL', '0.01')
    # Leave the live session's slowest state (and its own flusher) untouched: monkeypatch restores it.
    for name, value in (('_SLOWEST_IS_WORKER', False), ('_SLOWEST_LAST_WRITE', 0.0),
                        ('_SLOWEST_THREAD', None), ('_SLOWEST_STOP', None),
                        ('_SLOWEST_IN_FLIGHT', {}), ('_SLOWEST_DURATIONS', {})):
        monkeypatch.setattr(env, name, value)
    named = lambda: [t for t in threading.enumerate() if t.name == 'pytest-slowest-flush']
    outer = len(named())
    config = SimpleNamespace()
    env.pytest_slowest_configure(config)
    try:
        assert len(named()) == outer + 1
        before = set(threading.enumerate())
        assert env._SLOWEST_THREAD in before
        # Events inside a test must never start threads: a test-scope thread guard would call them leaks.
        env.pytest_runtest_logstart('t.py::test_a', None)
        env.pytest_runtest_logreport(SimpleNamespace(nodeid='t.py::test_a', duration=0.2, when='call', failed=False))
        assert set(threading.enumerate()) <= before
    finally:
        env.pytest_slowest_sessionfinish(None, 0)
    assert len(named()) == outer


@pytest.mark.parametrize('xdist_args, extra_env, expect_ok', [
    (['-n', '2'], {}, True),
    (['-n', 'auto'], {'PYTEST_XDIST_AUTO_NUM_WORKERS': '2'}, True),
    # Contrast: one worker (or none) must trip the 70% bound, so worker counting is what passes.
    (['-n', '1'], {}, False),
    ([], {}, False),
])
def test_pytest_shard_xdist_workers_respects_worker_count_for_70_percent_bound(
        tmp_path, request, xdist_args, extra_env, expect_ok):
    pytest.importorskip('xdist')
    import inspect
    import json

    conftest = request.config.pluginmanager.getplugin(str(Path(__file__).with_name('conftest.py')))
    assert conftest is not None
    hooks = vars(conftest)
    source = 'import os, re, sys, hashlib, pytest\nfrom pathlib import Path\n_PG = False\n'
    source += "_COMMITTED_QUARANTINE = Path('quarantine.json')\n"
    source += '\n'.join(inspect.getsource(hooks[name]) for name in (
        '_oom_worker_count', 'shard_items', 'pytest_collection_modifyitems', 'pytest_sessionfinish'))
    (tmp_path / 'conftest.py').write_text(source, encoding='utf-8')
    (tmp_path / 'pytest.ini').write_text('[pytest]\n', encoding='utf-8')
    (tmp_path / 'test_xdist_shard.py').write_text(
        'def test_a(): pass\n'
        'def test_b(): pass\n'
        'def test_c(): pass\n',
        encoding='utf-8',
    )
    durations = tmp_path / 'durations.json'
    # Shard 1 gets test_a (6.0s) and test_c (5.0s): 11.0s > 10.5s (70% of 15s) for 1 worker,
    # but 6.0s <= 10.5s across 2 xdist workers.
    durations.write_text(json.dumps({
        'test_xdist_shard.py::test_a': 6.0,
        'test_xdist_shard.py::test_b': 7.0,
        'test_xdist_shard.py::test_c': 5.0,
    }), encoding='utf-8')
    root = Path(__file__).resolve().parents[1]
    run_env = dict(
        _nested_pytest_env(),
        PYTHONPATH=os.pathsep.join(str(root / part) for part in ('tests', 'src')),
        PYTEST_SHARD='1/2',
        PYTEST_SHARD_DURATIONS_FILE=str(durations),
        CI_STEP_SECONDS='15',
        **extra_env,
    )
    result = subprocess.run(
        [sys.executable, '-m', 'pytest', '-q', *xdist_args, '--dist', 'loadgroup',
         '-c', str(tmp_path / 'pytest.ini'), '--confcutdir', str(tmp_path), 'test_xdist_shard.py'],
        cwd=tmp_path, env=run_env, capture_output=True, text=True, timeout=30,
    )
    if expect_ok:
        assert result.returncode == 0, result.stdout + result.stderr
        assert '2 passed' in result.stdout, result.stdout
    else:
        assert result.returncode != 0, result.stdout + result.stderr
        if not xdist_args:  # an xdist worker crash hides the message, so only the plain run shows it
            assert '70%' in result.stdout + result.stderr, result.stdout + result.stderr


def test_balance_shards_rejects_nonpositive_workers():
    from _split_ci_environment import balance_shards

    with pytest.raises(pytest.UsageError, match='PYTEST_SHARD_WORKERS'):
        balance_shards({'a': 1.0}, 2, workers=0)

