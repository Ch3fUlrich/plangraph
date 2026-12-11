"""Hermetic host doctor checks: subprocesses and HTTP stay local."""
import asyncio
import contextlib
import http.server
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
from types import SimpleNamespace

import pytest

from plangraph.spawner import doctor as d
from plangraph.spawner.service import SpawnService as RealService


@pytest.fixture(autouse=True)
def watchdog_state():
    environment, values = dict(os.environ), set(d._watchdog_values)
    try:
        yield
    finally:
        os.environ.clear()
        os.environ.update(environment)
        d._watchdog_values.clear()
        d._watchdog_values.update(values)


@pytest.fixture
def host(tmp_path, monkeypatch):
    from plangraph.planner import legs
    from plangraph.spawner import service, leg_probe
    monkeypatch.setenv('HOME', str(tmp_path))
    monkeypatch.setenv('XDG_CONFIG_HOME', str(tmp_path / '.config'))
    config = tmp_path / '.config/plangraph'
    config.mkdir(parents=True)
    (config / 'ps-hosts.json').write_text('{"hosts": []}')
    monkeypatch.setenv('PATH', str(tmp_path))
    (token := tmp_path / 'credential').write_text('planted-credential-value')
    token.chmod(0o600)
    monkeypatch.setenv('PG_TOKEN_FILE', str(token))
    monkeypatch.setenv('PG_URL', 'http://unused.invalid')
    monkeypatch.setenv('PLANTED_SECRET', 'planted-private-environment')
    monkeypatch.setattr(legs, 'HARNESSES', ('fake', 'missing'))
    (binary := tmp_path / 'fake').write_text(f'#!{sys.executable}\nprint("fake version 1")\n')
    binary.chmod(0o700)
    (helper := tmp_path / 'pg-spawnd').write_text(f'#!{sys.executable}\nprint("[]")\n')
    helper.chmod(0o700)
    monkeypatch.setattr(d, '__file__', str(tmp_path / 'src/plangraph/spawner/doctor.py'))
    class Service:
        runner = object()
        leg_reader = None

        def route(self, card, role, **kwargs):
            if role == 'review':
                from plangraph.review.family import writer_key
                assert writer_key(kwargs['writer_families'][0])
            assert card and role in ('implement', 'review')
            return SimpleNamespace(legs=[SimpleNamespace(id=role + '-one'),
                                         SimpleNamespace(id=role + '-two')])
    monkeypatch.setattr(service, 'SpawnService', Service)
    async def no_probe(*args, **kwargs):
        pytest.fail('default must not call probe')
    monkeypatch.setattr(leg_probe, 'probe_many', no_probe)
    return tmp_path


def watchdog_env(host, text):
    path = host / '.config/plangraph/watchdog.env'
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    return path


@pytest.mark.parametrize('existing', [None, '', 'shell-choice'])
def test_watchdog_env_precedence(host, monkeypatch, existing):
    monkeypatch.delenv('DOCTOR_SETTING', raising=False)
    if existing is not None:
        monkeypatch.setenv('DOCTOR_SETTING', existing)
    watchdog_env(host, 'DOCTOR_SETTING=file-choice\n')
    d.load_watchdog_env()
    assert os.environ['DOCTOR_SETTING'] == ('file-choice' if existing is None else existing)


def test_watchdog_env_missing(host):
    before = dict(os.environ)
    d.load_watchdog_env()
    assert dict(os.environ) == before


@pytest.mark.parametrize('value', ['1', 'info', '1234567', 'a.b'])
def test_watchdog_env_short_value_preserves_output(host, monkeypatch, value):
    monkeypatch.delenv('DOCTOR_SETTING', raising=False)
    watchdog_env(host, f'DOCTOR_SETTING={value}\n')
    d.load_watchdog_env()
    text = f'python3.11 x{value} {value}x _{value} {value}-'
    assert d.clean(text) == text
    assert d.clean(f'({value})') == '([REDACTED])'
    if value == 'a.b':
        assert d.clean('aXb') == 'aXb'


def test_watchdog_state_restores_loaded_values(host, monkeypatch):
    monkeypatch.delenv('DOCTOR_SETTING', raising=False)
    environment, values = dict(os.environ), set(d._watchdog_values)
    state = watchdog_state.__wrapped__()
    next(state)
    try:
        watchdog_env(host, 'DOCTOR_SETTING=isolation-private-value\n')
        d.load_watchdog_env()
        assert os.environ['DOCTOR_SETTING'] == 'isolation-private-value'
        assert 'isolation-private-value' in d._watchdog_values
    finally:
        state.close()
    assert dict(os.environ) == environment
    assert d._watchdog_values == values


def test_watchdog_env_discarded_value_not_redacted(host, monkeypatch):
    monkeypatch.setattr(d, '_watchdog_values', set())
    monkeypatch.setenv('DOCTOR_SETTING', 'shell-choice')
    watchdog_env(host, 'DOCTOR_SETTING=/usr/bin\n')
    d.load_watchdog_env()
    assert os.environ['DOCTOR_SETTING'] == 'shell-choice'
    assert d.clean('executable in /usr/bin') == 'executable in /usr/bin'


@pytest.mark.parametrize('failure', [PermissionError, UnicodeError])
def test_watchdog_env_unreadable(host, monkeypatch, failure):
    def unreadable(*args, **kwargs):
        raise failure()
    monkeypatch.setattr(Path, 'read_text', unreadable)
    before = dict(os.environ)
    d.load_watchdog_env()
    assert dict(os.environ) == before


def test_watchdog_env_parsing(host, monkeypatch, capsys, caplog):
    for key in ('DOCTOR_DOUBLE', 'DOCTOR_SINGLE', 'DOCTOR_BARE'):
        monkeypatch.delenv(key, raising=False)
    watchdog_env(host, '\n  # ignored=yes\nnot an assignment\n'
                 ' DOCTOR_DOUBLE = "double=quoted" \n'
                 "DOCTOR_SINGLE = 'single quoted'\nDOCTOR_BARE = bare=value\n")
    d.load_watchdog_env()
    assert os.environ['DOCTOR_DOUBLE'] == 'double=quoted'
    assert os.environ['DOCTOR_SINGLE'] == 'single quoted'
    assert os.environ['DOCTOR_BARE'] == 'bare=value'
    assert capsys.readouterr() == ('', '')
    assert not caplog.records


@pytest.mark.parametrize('value', ['synthetic-private-setting', 'sh0rt'])
@pytest.mark.parametrize('argv', [['--json'], []])
def test_watchdog_env_json_no_values(isolated, monkeypatch, capsys, caplog, value, argv):
    assert Path.home() == isolated
    monkeypatch.delenv('DOCTOR_SETTING', raising=False)
    watchdog_env(isolated, f'DOCTOR_SETTING={value}\n')
    async def mcp(module):
        assert os.environ['DOCTOR_SETTING'] == value
        raise RuntimeError(os.environ['DOCTOR_SETTING'])
    monkeypatch.setattr(d, 'mcp', mcp)
    assert d.main(argv) == 1
    captured = capsys.readouterr()
    assert value not in captured.out + captured.err + caplog.text
    if argv:
        assert json.loads(captured.out)['checks'][0]['detail'] == 'RuntimeError: [REDACTED]'


def run(coro):
    return asyncio.run(coro)


def fake_mcp(tmp_path, mode):
    script = tmp_path / 'peer.py'
    script.write_text('''import json, sys, time
mode = sys.argv[1]
if mode == 'exit': sys.exit(0)
if mode == 'hang': time.sleep(60)
for line in sys.stdin:
    msg = json.loads(line)
    if msg['method'] == 'initialize':
        result = {'protocolVersion': '2024-11-05', 'capabilities': {}, 'serverInfo': {}}
    elif msg['method'] == 'notifications/initialized':
        continue
    elif msg['method'] == 'tools/list':
        result = {'tools': [] if mode == 'empty' else [{'name': 'ready'}]}
    else: sys.exit(2)
    print(json.dumps({'jsonrpc': '2.0', 'id': msg['id'], 'result': result}), flush=True)
''')
    return [sys.executable, str(script), mode]


@pytest.mark.parametrize('mode', ['good', 'exit', 'hang', 'empty'])
@pytest.mark.parametrize('component', ['spawner', 'keeper'])
def test_mcp_real_exchange_and_reap(host, monkeypatch, mode, component):
    children = []
    original = asyncio.create_subprocess_exec
    async def record(*args, **kwargs):
        child = await original(*args, **kwargs)
        children.append(child)
        return child
    monkeypatch.setattr(asyncio, 'create_subprocess_exec', record)
    monkeypatch.setattr(d, 'TIMEOUT', 0.2)
    coro = d.mcp('plangraph.' + component + '.mcp', fake_mcp(host, mode))
    if mode == 'good':
        assert run(coro) == ('pass', '1 tools')
    else:
        with pytest.raises(Exception):
            run(coro)
    assert len(children) == 1 and children[0].returncode is not None


@contextlib.contextmanager
def server(status):
    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            assert self.path == '/v1/whoami'
            assert self.headers['Authorization'].split() == ['Bearer', 'planted-credential-value']
            self.send_response(status)
            if status == 302:
                self.send_header('Location', '/must-not-follow')
            self.end_headers()
            self.wfile.write(json.dumps(dict(name='doctor', role='spawner')).encode())

        def log_message(self, *args):
            pass
    httpd = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    thread = threading.Thread(target=httpd.serve_forever)
    thread.start()
    try:
        yield f'http://127.0.0.1:{httpd.server_port}'
    finally:
        httpd.shutdown()
        thread.join()
        httpd.server_close()


@pytest.mark.parametrize('status', [200, 401, 302])
def test_whoami_http(host, monkeypatch, status):
    operation = d.whoami
    with server(status) as url:
        monkeypatch.setenv('PG_URL', url)
        if status == 200:
            assert d.whoami() == ('pass', 'principal=doctor role=spawner')
        else:
            with pytest.raises(Exception):
                operation()


@pytest.mark.parametrize('broken', ['PG_URL', 'PG_TOKEN_FILE', 'mode', 'unreadable', 'empty', 'unreachable'])
def test_whoami_broken(host, monkeypatch, broken):
    operation = d.whoami
    if broken.startswith('PG_'):
        monkeypatch.delenv(broken)
    elif broken == 'mode':
        Path(os.environ['PG_TOKEN_FILE']).chmod(0o644)
    elif broken == 'unreadable':
        Path(os.environ['PG_TOKEN_FILE']).unlink()
    elif broken == 'empty':
        Path(os.environ['PG_TOKEN_FILE']).write_text('')
    else:
        monkeypatch.setenv('PG_URL', 'http://127.0.0.1:1')
    with pytest.raises(Exception):
        operation()


@pytest.mark.parametrize('missing', [None, 'PG_URL', 'PG_TOKEN_FILE'])
def test_completion_configuration(host, monkeypatch, missing):
    from plangraph.spawner.notify import KeeperNotConfigured, KeeperSink
    monkeypatch.setattr(KeeperSink, 'deliver', lambda *a: pytest.fail('no delivery'))
    if missing:
        monkeypatch.delenv(missing)
        with pytest.raises(KeeperNotConfigured, match='PG_URL and PG_TOKEN_FILE'):
            d.completion()
    else:
        assert d.completion()[0] == 'pass'


@pytest.mark.parametrize('mode', ['good', 'empty', 'exit', 'hang', 'missing'])
def test_harness(host, monkeypatch, mode):
    monkeypatch.setattr(d, 'TIMEOUT', 0.2)
    binary = host / 'fake'
    if mode == 'exit':
        binary.write_text(f'#!{sys.executable}\nraise SystemExit(1)\n')
    elif mode == 'hang':
        binary.write_text(f'#!{sys.executable}\nimport time; time.sleep(60)\n')
    elif mode == 'empty':
        binary.write_text(f'#!{sys.executable}\n')
    if mode in ('exit', 'hang'):
        with pytest.raises(Exception):
            run(d.harness('fake'))
    else:
        assert run(d.harness('missing' if mode == 'missing' else 'fake'))[0] == (
            'skip' if mode == 'missing' else 'pass')


@pytest.fixture
def isolated(host, monkeypatch):
    async def mcp(module):
        assert module in ('plangraph.spawner.mcp', 'plangraph.keeper.mcp')
        return 'pass', '1 tools'
    monkeypatch.setattr(d, 'mcp', mcp)
    monkeypatch.setattr(d, 'whoami', lambda: ('pass', 'principal=doctor role=spawner'))
    monkeypatch.setenv('CLAUDE_CODE_SHELL', '/bin/bash')  # the claude_shell check reads this
    return host


@pytest.mark.parametrize('mode', ['good', 'no-harness', 'no-leg', 'crash', 'completion'])
def test_aggregate_exit_and_independence(isolated, monkeypatch, capsys, mode):
    from plangraph.spawner import service
    if mode == 'no-harness':
        (isolated / 'fake').unlink()
    elif mode == 'no-leg':
        monkeypatch.setattr(service.SpawnService, 'route', lambda *a, **k: SimpleNamespace(legs=[]))
    elif mode == 'crash':
        def crash():
            raise RuntimeError('planted-credential-value planted-private-environment')
        monkeypatch.setattr(d, 'whoami', crash)
    elif mode == 'completion':
        monkeypatch.delenv('PG_URL')
    assert d.main(['--json']) == (0 if mode == 'good' else 1)
    output = capsys.readouterr().out
    assert 'planted-credential-value' not in output
    assert 'planted-private-environment' not in output
    result = json.loads(output)
    rows = {row['name']: row for row in result['checks']}
    assert result['ok'] == (mode == 'good')
    assert rows['probe_review']['status'] == 'skip'
    assert rows['harness_missing']['status'] == 'skip'
    assert rows['route_review']['status'] == ('fail' if mode == 'no-leg' else 'pass')
    if mode == 'no-harness':
        assert rows['harness_any']['status'] == 'fail'
    if mode == 'crash':
        assert rows['keeper_whoami']['detail'].startswith('RuntimeError:')


@pytest.mark.parametrize('answer', [False, True])
def test_opt_in_probe(isolated, monkeypatch, capsys, answer):
    from plangraph.spawner import leg_probe
    calls = []
    async def probe(runner, legs, *, role=None):
        calls.append(legs)
        return dict(probes=[dict(id=leg, ok=answer and i == 1,
            reason='Free usage limit reached' if i == 0 else 'Model unavailable')
            for i, leg in enumerate(legs)])
    monkeypatch.setattr(leg_probe, 'probe_many', probe)
    assert d.main(['--json', '--probe']) == (0 if answer else 1)
    result = json.loads(capsys.readouterr().out)
    rows = [row for row in result['checks'] if row['name'].startswith('probe_')]
    assert len(calls) == len(rows) == 2
    for row in rows:
        assert row['status'] == ('pass' if answer else 'fail')
        assert 'Free usage limit reached' in row['detail']
        assert ('answered' if answer else 'Model unavailable') in row['detail']


def test_text_output(isolated, capsys):
    assert d.main([]) == 0
    lines = capsys.readouterr().out.splitlines()
    assert len(lines) == 11
    assert all(': pass ' in line or ': skip ' in line for line in lines)


def test_malformed_token_does_not_abort(isolated, capsys):
    Path(os.environ['PG_TOKEN_FILE']).write_bytes(b'\xff')
    assert d.main(['--json']) == 0
    assert json.loads(capsys.readouterr().out)['checks'][-1]['name'] == 'probe_review'


@pytest.mark.parametrize('target', ['mcp', 'whoami', 'completion', 'harness'])
def test_each_check_crash_is_failure(isolated, monkeypatch, capsys, target):
    def crash(*args):
        raise RuntimeError('planted-credential-value planted-private-environment')
    monkeypatch.setattr(d, target, crash)
    assert d.main(['--json']) == 1
    output = capsys.readouterr().out
    assert 'planted-credential-value' not in output
    assert 'planted-private-environment' not in output
    rows = json.loads(output)['checks']
    assert any(row['status'] == 'fail' and row['detail'].startswith('RuntimeError:') for row in rows)
    assert rows[-1]['name'] == 'probe_review'


def test_real_service_review_family(isolated, monkeypatch):
    from plangraph.spawner import service
    from plangraph.planner import routing
    from plangraph.review.family import writer_key
    # Use the real service method, but replace planning's host catalog/state I/O.
    seen = []
    def plan(card, role, writer_families, **kwargs):
        if role == 'review':
            seen.extend(writer_key(family) for family in writer_families)
        return routing.SpawnPlan((SimpleNamespace(id='local-leg', model='test/local-leg', disabled=None),), (), 'doctor-test', (), ())
    monkeypatch.setattr(routing, 'plan_spawn', plan)
    # Cooldown ordering reads service state and replaces the dataclass plan.
    real = RealService(state=isolated, runner=object())
    monkeypatch.setattr(service, 'SpawnService', lambda: real)
    result = run(d.diagnose())
    assert result['ok'], result
    assert seen


def test_doctor_probe_passes_review_role(isolated, monkeypatch):
    from plangraph.spawner import leg_probe
    calls = []

    async def probe(runner, legs, *, role=None):
        calls.append((legs, role))
        return dict(probes=[dict(id=leg, ok=True, reason='') for leg in legs])

    monkeypatch.setattr(leg_probe, 'probe_many', probe)
    result = run(d.diagnose(probe=True))
    assert result['ok'], result
    assert calls == [(calls[0][0], None), (calls[1][0], 'review')]


def test_memory_probe_is_opt_in(isolated, monkeypatch, capsys):
    original = d.subprocess.run
    calls = []
    success = b'HealthOk AuthenticatedReadOk plangraph HTTP 0.13'

    def local_run(args, **kwargs):
        if args[0] != 'og-memory':
            return original(args, **kwargs)
        calls.append((args, kwargs))
        return subprocess.CompletedProcess(args, 0, success + b'\n', b'')

    monkeypatch.setattr(d.subprocess, 'run', local_run)
    assert d.main(['--json']) == 0
    assert not calls
    assert all(row['name'] != 'omnigraph_access'
               for row in json.loads(capsys.readouterr().out)['checks'])
    assert d.main(['--json', '--memory-probe']) == 0
    assert calls == [(['og-memory', 'probe-access'], dict(
        check=False, stdin=subprocess.DEVNULL, capture_output=True, timeout=2 * d.TIMEOUT + 2))]
    assert dict(name='omnigraph_access', status='pass', detail=success.decode()) in (
        json.loads(capsys.readouterr().out)['checks'])


@pytest.mark.parametrize('reason', [
    'HttpUnconfigured', 'HttpConfigurationUnavailable', 'HealthUnavailable', 'HealthTimeout',
    'WrongGraph', 'MissingHub', 'Unauthorized', 'Forbidden', 'UnsupportedApi',
    'ReadUnavailable', 'ReadTimeout',
])
def test_memory_probe_preserves_fixed_failure(monkeypatch, reason):
    def failure(args, **kwargs):
        return subprocess.CompletedProcess(args, 1, b'', reason.encode() + b'\n')
    monkeypatch.setattr(d.subprocess, 'run', failure)
    assert d._memory_access() == ('fail', reason)


@pytest.mark.parametrize(('error', 'detail'), [
    (FileNotFoundError(), 'og-memory unavailable'),
    (subprocess.TimeoutExpired(['og-memory', 'probe-access'], 22), 'og-memory probe timed out'),
    (PermissionError(), 'og-memory probe unavailable'),
])
def test_memory_probe_handles_process_failures(monkeypatch, error, detail):
    def failure(*args, **kwargs):
        raise error
    monkeypatch.setattr(d.subprocess, 'run', failure)
    assert d._memory_access() == ('fail', detail)


@pytest.mark.parametrize(('code', 'stdout', 'stderr'), [
    (0, b'HealthOk AuthenticatedReadOk plangraph HTTP 0.13\n', b'private diagnostic'),
    (1, b'private diagnostic', b'Unauthorized\n'),
    (2, b'', b'Unauthorized\n'),
    (1, b'private diagnostic', b'Unauthorized\nprivate diagnostic'),
])
def test_memory_probe_rejects_unexpected_child_output(isolated, monkeypatch, capsys, code, stdout, stderr):
    original = d.subprocess.run

    def local_run(args, **kwargs):
        if args[0] == 'og-memory':
            return subprocess.CompletedProcess(args, code, stdout, stderr)
        return original(args, **kwargs)

    monkeypatch.setattr(d.subprocess, 'run', local_run)
    assert d.main(['--json', '--memory-probe']) == 1
    output = capsys.readouterr().out
    assert 'private diagnostic' not in output
    assert dict(name='omnigraph_access', status='fail', detail='unexpected og-memory probe response') in (
        json.loads(output)['checks'])


def test_review_probe_systemd_units():
    import configparser
    import shlex
    units = Path(__file__).resolve().parents[1] / 'deploy' / 'systemd'
    svc_path = units / 'plangraph-review-probe.service'
    tim_path = units / 'plangraph-review-probe.timer'
    assert svc_path.is_file() and tim_path.is_file()
    for path in (svc_path, tim_path):
        text = path.read_text(encoding='utf-8')
        assert '/home/' not in text and '/Users/' not in text
    svc = configparser.ConfigParser(strict=False, interpolation=None)
    svc.optionxform = str
    svc.read_string(svc_path.read_text(encoding='utf-8'))
    assert svc.get('Service', 'Type') == 'oneshot'
    assert not svc.has_section('Install')
    assert svc.get('Service', 'ExecStartPre') == '-%h/.local/bin/pg-spawnd check-manage-key --state %S/plangraph --json'
    assert shlex.split(svc.get('Service', 'ExecStart')) == [
        '/usr/bin/python3', '-m', 'plangraph.spawner.cli', '--state', '%S/plangraph', 'probe', '--all-reviewers', '--timeout', '120', '--json',
    ]
    from plangraph.planner.legs import REVIEW_ORDER
    exec_args = shlex.split(svc.get('Service', 'ExecStart'))
    per_leg = int(exec_args[exec_args.index('--timeout') + 1])
    start_timeout = svc.get('Service', 'TimeoutStartSec')
    assert start_timeout.endswith('min')
    assert int(start_timeout[:-3]) * 60 >= len(REVIEW_ORDER) * per_leg + 30
    tim = configparser.ConfigParser(strict=False, interpolation=None)
    tim.optionxform = str
    tim.read_string(tim_path.read_text(encoding='utf-8'))
    assert tim.get('Timer', 'Unit') == 'plangraph-review-probe.service'
    assert tim.get('Timer', 'Persistent') == 'true'
    assert tim.get('Install', 'WantedBy') == 'timers.target'
    readme = (units / 'README.md').read_text(encoding='utf-8')
    assert 'plangraph-review-probe.service' in readme


def test_harness_units_supply_tool_resolution(tmp_path, monkeypatch):
    import re
    import shlex

    units = Path(__file__).resolve().parents[1] / 'deploy' / 'systemd'
    direct = re.compile(
        r'^Exec\w*=[@:\-+!]*(?:\S*/)?'
        r'(?:codex|opencode|claude|agy|qodercli|gemini|qwen|node|npm|npx|pnpm|yarn|corepack)(?:\s|$)')
    covered = set()
    for unit in units.rglob('*.service*'):
        if not unit.is_file():
            continue
        lines = unit.read_text(encoding='utf-8').splitlines()
        if any(direct.match(line) for line in lines):
            assert any(line.startswith('Environment=PATH=%h/.local/bin:') for line in lines), unit
            covered.add(unit.name)
        probe = next((line for line in lines if 'plangraph.spawner.cli' in line and ' probe ' in line), None)
        if probe:
            from plangraph import _loaded_identity
            from plangraph.routing_support import clients
            from plangraph.spawner import cli
            resolved = []
            searched = []
            empty_bin = str(tmp_path / 'empty-bin')
            manager_path = '/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin'

            def harness_path(env):
                resolved.append(env['PATH'])
                return empty_bin

            def which(name, *, path=None):
                searched.append(path)
                return None

            monkeypatch.setenv('PATH', manager_path)
            monkeypatch.setattr(_loaded_identity, 'harness_path', harness_path)
            monkeypatch.setattr(clients.shutil, 'which', which)
            monkeypatch.setattr(cli, 'SpawnService', lambda **kwargs: SimpleNamespace(runner=object()))
            args = shlex.split(probe.split('=', 1)[1])[3:]
            assert cli.main([arg.replace('%S', str(tmp_path)) for arg in args]) == 3
            assert resolved and set(resolved) == {manager_path}
            assert set(searched) - {None} == {empty_bin}  # other tools search the unpatched path
            covered.add(unit.name)
    assert {'claude-daemon.service', 'plangraph-review-probe.service'} <= covered
