import asyncio
import json
import shutil
import subprocess
import time
import uuid
from plangraph.spawner.cli import main
from plangraph.spawner.service import SpawnService
from plangraph.spawner.runner import SpawnerRunner, kill_process_tree, KillIncomplete, JobInfo, spawn_service
from plangraph.spawner.leg_state import LegStateStore
import pytest, sys, os
from fake_pid import FAKE_PID
from pathlib import Path
from mechanics_legs import install_fallthrough_legs
pytestmark = pytest.mark.usefixtures('fake_ownership')   # r3 V3: stub pids owned via the fake provider, never live host pids


@pytest.fixture(autouse=True)
def _gateway_url(monkeypatch):
    monkeypatch.setenv('PLANGRAPH_GATEWAY_URL', 'http://127.0.0.1:9/v1')  # hermetic: I6 refuses a gateway leg with no base URL


@pytest.fixture(autouse=True)
def fake_host_binaries(tmp_path, monkeypatch):
    """Keep real probes (including worker processes) off the host installation."""
    from plangraph.planner.legs import DEFAULT_LEGS
    directory = tmp_path / 'bin'
    directory.mkdir()
    for name in ('opencode', 'agy'):
        models = '\n'.join(leg.model for leg in DEFAULT_LEGS if leg.harness == name)
        binary = directory / name
        binary.write_text('#!' + sys.executable + '\nimport sys\n'
                          'if sys.argv[1:] == ["models"]:\n'
                          '    print(' + repr(models) + ')\n'
                          'else:\n    raise SystemExit("unexpected real harness launch")\n')
        binary.chmod(0o755)
    monkeypatch.setenv('PATH', str(directory) + os.pathsep + os.environ['PATH'])


def test_gateway_envelope_and_redaction(tmp_path):
    async def run():
        runner = SpawnerRunner()
        calls = []
        runner.provider_response = lambda *a, **kw: calls.append(a)
        envelope = {'autoos_provider_response': {'leg': 'cx', 'status': 429,
                    'body': 'quota exhausted', 'headers': {}}}
        async def factory(*args, **kwargs):
            envelope['autoos_provider_response']['nonce'] = json.loads(kwargs['env']['OMNIROUTE_ENVELOPE_HEADERS'])['X-OmniRoute-Run-Nonce']
            code = 'import sys; print("sk-plantedsecret Bearer plantedtoken API_KEY=hidden"); print(' + repr(json.dumps(envelope)) + ', file=sys.stderr)'
            return await asyncio.create_subprocess_exec(sys.executable, '-c', code, **kwargs)
        runner.process_factory = factory
        job = await runner.spawn('task', wait_seconds=3)
        assert len(calls) == 1
        assert 'plantedsecret' not in job.stdout
        assert 'plantedtoken' not in job.stdout
        assert 'hidden' not in job.stdout
    asyncio.run(run())


@pytest.mark.parametrize('stderr', ['429 Too Many Requests',
    json.dumps({'autoos_provider_response': {'leg': 'cx', 'status': 200, 'body': 'ok', 'headers': {}}}),
    json.dumps({'autoos_provider_response': {'leg': 'cx', 'status': 500, 'body': 'error', 'headers': {}}})])
def test_non_evidence(stderr):
    async def run():
        calls = []
        async def factory(*args, **kwargs):
            return await asyncio.create_subprocess_exec(sys.executable, '-c',
                'import sys; print("429"); print(' + repr(stderr) + ', file=sys.stderr)', **kwargs)
        runner = SpawnerRunner(process_factory=factory)
        runner.provider_response = lambda *a, **kw: calls.append(a)
        await runner.spawn('task', wait_seconds=3)
        assert calls == []
    asyncio.run(run())


@pytest.mark.parametrize('wait', [0, .05])
def test_bounded_wait_and_private_record(tmp_path, wait):
    async def run():
        release = asyncio.Event()
        async def factory(*args, **kwargs):
            # Keep the job pending until spawn returns, regardless of host load.
            # A child-side deadline can expire while the parent is descheduled,
            # turning the expected running record into a completed one.
            await release.wait()
            return await asyncio.create_subprocess_exec(sys.executable, '-c',
                'print("sk-plantedsecret API_KEY=hidden")', **kwargs)
        service = spawn_service(SpawnerRunner(process_factory=factory), tmp_path)
        started = asyncio.get_running_loop().time()
        record = await asyncio.wait_for(service.spawn(card={'estimate_tokens': 1000}, wait_seconds=wait), 5)
        assert asyncio.get_running_loop().time() - started < 5
        assert record['status'] == 'running'
        release.set()
        await service.tasks[record['run_id']]
        path = service._path(record['run_id'])
        assert path.stat().st_mode & 0o777 == 0o600
        assert 'plantedsecret' not in path.read_text()
        assert 'hidden' not in path.read_text()
        assert not path.with_suffix('.tmp').exists()
    asyncio.run(run())


def test_harness_quota_falls_through(tmp_path, monkeypatch):
    install_fallthrough_legs(monkeypatch)
    from plangraph.spawner import resolver
    from test_spawner_exit_outcome import QUOTA
    rows = resolver.get_catalog_models()
    monkeypatch.setattr(resolver, 'get_catalog_models', lambda: [
        dict(row, available=1, active=True) for row in rows])
    monkeypatch.setattr('plangraph.routing_support.leg_state.time.time', lambda: 1000)

    async def run():
        store = LegStateStore(tmp_path / 'legs.sqlite')
        calls = []
        runner = SpawnerRunner()
        async def factory(*args, **kwargs):
            calls.append(list(runner.jobs.values())[-1].model_or_combo)
            code = ('import sys; print(' + repr(QUOTA) + ', file=sys.stderr); sys.exit(3)'
                    if len(calls) == 1 else 'print(' + repr(json.dumps({'event': 'result', 'result': {'status': 'SUCCESS', 'response': 'done'}})) + ')')
            return await asyncio.create_subprocess_exec(sys.executable, '-c', code, **kwargs)

        runner.process_factory = factory
        service = spawn_service(runner, tmp_path, store)
        record = await service.spawn(card={'estimate_tokens': 1000}, wait_seconds=None)
        assert record['status'] == 'completed'
        assert len(calls) == 2
        assert record['attempts'][0]['skip_reason'].startswith('harness_limit:')
        model = calls[0] if '/' in calls[0] else 'agy/' + calls[0]
        state = store.leg_status(model, now=1000)
        assert state['state'] == 'limited'
        assert state['evidence']['reset_at'] == 39426
    asyncio.run(run())


def test_replan_and_all_limited(tmp_path, monkeypatch):
    from plangraph.planner.routing import plan_spawn
    monkeypatch.setitem(plan_spawn.__kwdefaults__, 'catalog_rows', ())
    install_fallthrough_legs(monkeypatch)
    async def run():
        store = LegStateStore(tmp_path / 'legs.sqlite')
        runner = SpawnerRunner()
        async def factory(*args, **kwargs):
            model = list(runner.jobs.values())[-1].model_or_combo
            if len(runner.jobs) <= 2:
                runner.provider_response(list(runner.jobs)[-1], model,
                    429 if len(runner.jobs) == 1 else 402, 'provider quota exhausted', {}, store=store,
                    source='gateway_adapter', adapter_token=runner._adapter_tokens[list(runner.jobs)[-1]])
            return await asyncio.create_subprocess_exec(sys.executable, '-c',
                'print(' + repr(json.dumps({'event': 'result', 'result': {'status': 'SUCCESS', 'response': 'done'}})) + ')', **kwargs)
        runner.process_factory = factory
        service = spawn_service(runner, tmp_path, store)
        record = await service.spawn(card={'estimate_tokens': 1000}, wait_seconds=None)
        models = [a['leg']['model'] for a in record['attempts'] if isinstance(a['leg'], dict)]
        assert 'error' not in record, record.get('error')
        assert len(models) == 14, record  # Preserve every registered non-Claude utility input.
        assert len(runner.jobs) == 3
        assert next(a for a in record['attempts'] if isinstance(a['leg'], dict)
                    and a['leg']['model'] == 'openrouter/free')['skip_reason'] == 'earlier_leg_succeeded'
        assert models[:5] == ['omniroute/cx-gpt-6.2-sol-medium', 'omniroute/cx-gpt-6.2-astra', 'gemini-4-hydrogen-high',
                              'opencode/deepseek-v4.1-flash-free', 'opencode-go/deepseek-v4.1-flash']
        attempted_ids = {a['leg']['id'] for a in record['attempts'] if isinstance(a['leg'], dict)}
        for leg in service.route({'estimate_tokens': 1000}).legs:
                store.record_provider_response(leg.model if '/' in leg.model else 'agy/' + leg.model,
                    429, 'provider quota exhausted', {}, 'test')
        count = len(runner.jobs)
        record = await service.spawn(card={'estimate_tokens': 1000}, wait_seconds=None)
        assert record['exit_code'] == 4
        assert record['evidence']
        limited_attempts = [a for a in record['attempts'] if a['skip_reason'] == 'limited']
        assert len(limited_attempts) == 14
        assert {a['leg'] for a in limited_attempts} == attempted_ids
        assert all(a['status'] == 'skipped' for a in limited_attempts)
        assert len(runner.jobs) == count
    asyncio.run(run())


def test_cancel_injected_windows_killer(tmp_path):
    async def run():
        calls = []
        async def killer(pid):
            calls.append(pid)
        runner = SpawnerRunner(tree_killer=killer)
        runner.jobs['fake'] = JobInfo('fake', 'running', '', '')
        runner._owned = {'fake': dict(pid=FAKE_PID, pid_start='fake-token', job_object=False)}   # r3 V3: never a live host pid
        class Process:
            pid = FAKE_PID
        runner._processes['fake'] = Process()
        assert (await runner.cancel('fake'))['status'] == 'cancelled'
        assert calls == [FAKE_PID]
    asyncio.run(run())


@pytest.mark.parametrize('wait', ['0', '0.05'])
def test_cli_wait_detaches_sleeping_child(tmp_path, monkeypatch, capsys, wait):
    import plangraph.spawner.cli as cli
    import threading
    import io
    threads = []
    class Supervisor:
        def __init__(self, *a, **kw):
            self.stdin = io.StringIO()
            self.stdout = self
        def readline(self):
            payload = json.loads(self.stdin.getvalue())
            ready = threading.Event()
            result = []
            def worker():
                async def run():
                    async def factory(*a, **kw):
                        return await asyncio.create_subprocess_exec(sys.executable, '-c',
                            'import signal, time\n'
                            'signal.signal(signal.SIGTERM, signal.SIG_IGN)\n'   # Q21/M14
                            'time.sleep(.4); print("done")', **kw)
                    service = spawn_service(SpawnerRunner(process_factory=factory), payload.pop('state'))
                    record = await service.spawn(**payload)
                    result.append(record)
                    ready.set()
                    await service.tasks[record['run_id']]
                asyncio.run(run())
            thread = threading.Thread(target=worker)
            threads.append(thread)
            thread.start()
            assert ready.wait(3)
            return json.dumps(result[0])
        def close(self):
            pass
    class Input(io.StringIO):
        def close(self):
            pass
    old_init = Supervisor.__init__
    def init(self, *a, **kw):
        old_init(self, *a, **kw)
        self.stdin = Input()
    Supervisor.__init__ = init
    monkeypatch.setattr(cli, '_start_supervisor', Supervisor)
    started = time.monotonic()
    assert main(['--state', str(tmp_path), 'spawn', 'task', '--card',
                 '{"estimate_tokens":1000}', '--wait', wait]) == 0
    assert time.monotonic() - started < float(wait) + 1   # Q21/M14: within ~wait_seconds+1
    record = json.loads(capsys.readouterr().out)
    assert record['status'] == 'running'
    for thread in threads:
        thread.join(3)
        assert not thread.is_alive()
    final = spawn_service(state=tmp_path).result(record['run_id'])
    assert final['status'] == 'completed', {k: final.get(k) for k in ('exit_code', 'reason', 'error', 'events')}


def test_records_and_review(tmp_path, monkeypatch):
    install_fallthrough_legs(monkeypatch)  # Known writer families in this mechanics table.
    async def run():
        service = SpawnService(state=tmp_path)
        record = await service.spawn(card={'estimate_tokens': 1000}, prompt='task', dry_run=True)
        assert service.result(record['run_id'])['status'] == 'dry_run'
        assert service.ps()['runs'][0]['run_id'] == record['run_id']
        plan = service.route({'estimate_tokens': 1000}, role='review', review_of=record['run_id'])
        assert all(l.family != record['writer_family'] for l in plan.legs)
    asyncio.run(run())


@pytest.mark.parametrize('provider_stop', [True, False])
def test_transport_only_fallthrough(tmp_path, provider_stop, monkeypatch):
    install_fallthrough_legs(monkeypatch)
    async def run():
        store = LegStateStore(tmp_path / 'legs.sqlite')
        runner = SpawnerRunner()
        async def factory(*args, **kwargs):
            if provider_stop and len(runner.jobs) == 1:
                job_id = next(iter(runner.jobs))
                first_model = runner.jobs[job_id].model_or_combo
                runner.provider_response(job_id, first_model, 429,
                    'provider quota exhausted', {}, store=store, source='gateway_adapter',
                    adapter_token=runner._adapter_tokens[job_id])
            return await asyncio.create_subprocess_exec(sys.executable, '-c',
                'print(' + repr(json.dumps({'event': 'result', 'result': {'status': 'SUCCESS', 'response': '429'}})) + ')', **kwargs)
        runner.process_factory = factory
        service = SpawnService(runner, tmp_path, store)
        record = await service.spawn(card={'estimate_tokens': 1000}, prompt='task', wait_seconds=None)
        assert len(record["attempts"]) == 19
        launched = [a for a in record['attempts'] if a['status'] != 'skipped']
        assert (len(launched), len(runner.jobs)) == ((2, 2) if provider_stop else (1, 1))
        spares = [a for a in record['attempts'] if a['status'] == 'skipped' and a['skip_reason'] != 'low_risk_only'
                 and not a['skip_reason'].startswith(('missing_key', 'disabled'))]  # route-level rows: no Meta key, retired glm
        assert all(isinstance(a['leg'], dict) for a in spares)
        assert all(a['skip_reason'] == 'earlier_leg_succeeded' for a in spares)
        first_model = list(runner.jobs.values())[0].model_or_combo
        assert store.leg_status(first_model if '/' in first_model else 'agy/' + first_model)['state'] == ('limited' if provider_stop else 'ok')
        if provider_stop:
            assert service.route({'estimate_tokens': 1000}).first_leg.model != first_model
    asyncio.run(run())


def test_breaker_503_fails_run_without_same_leg_retry(tmp_path):
    """D-2791: a gateway breaker 503 / circuit-open counts as a failed run.

    It is never retried in a loop on the same leg and is not a provider stop
    (only 429/402 advance the leg state); the next writer picks the card up.
    """
    async def run():
        store = LegStateStore(tmp_path / 'legs.sqlite')
        runner = SpawnerRunner()
        async def factory(*args, **kwargs):
            job_id = next(iter(runner.jobs))
            runner.provider_response(job_id, runner.jobs[job_id].model_or_combo, 503,
                'circuit open', {}, store=store, source='gateway_adapter',
                adapter_token=runner._adapter_tokens[job_id])
            return await asyncio.create_subprocess_exec(sys.executable, '-c',
                'import sys; print("503 circuit open", file=sys.stderr); raise SystemExit(1)', **kwargs)
        runner.process_factory = factory
        service = SpawnService(runner, tmp_path, store)
        record = await service.spawn(card={'estimate_tokens': 1000}, prompt='task', wait_seconds=None)
        launched = [a for a in record['attempts'] if a['status'] != 'skipped']
        assert len(launched) == 1
        assert len(runner.jobs) == 1
        assert record['status'] == 'failed'
        assert not runner.provider_responses
        first_model = list(runner.jobs.values())[0].model_or_combo
        first_key = first_model if '/' in first_model else 'agy/' + first_model
        assert store.leg_status(first_key)['state'] == 'ok'
    asyncio.run(run())


def test_windows_killer():
    async def run():
        calls = []
        class Process:
            async def communicate(self, input=None): return b'', b''
        async def factory(*args, **kwargs):
            calls.append(args)
            return Process()
        with pytest.raises(KillIncomplete): await kill_process_tree(123, platform='nt', command_factory=factory)
        assert calls == []
        await kill_process_tree(123, platform='nt', command_factory=factory, members={123: None})
        assert calls == [('taskkill', '/PID', '123', '/T', '/F')]
    asyncio.run(run())


@pytest.mark.skipif(os.name == 'nt', reason='POSIX process group integration')
def test_cancel_real_child(tmp_path):
    async def run():
        async def factory(*args, **kwargs):
            return await asyncio.create_subprocess_exec(sys.executable, '-c', 'import time; time.sleep(60)', **kwargs)
        runner = SpawnerRunner(process_factory=factory)
        service = SpawnService(runner, tmp_path)
        record = await service.spawn(card={'estimate_tokens': 1000}, prompt='task', wait_seconds=0)
        for _ in range(500):  # D-3520: a fixed 0.05 s wait raced the child start on a loaded host
            record = service.result(record['run_id'])
            if record.get('job_id') in runner._processes: break
            await asyncio.sleep(0.01)
        assert record.get('job_id') in runner._processes, ('child never registered', record)
        process = runner._processes[record['job_id']]
        assert process.pid and process.returncode is None
        assert (await service.cancel(record['run_id']))['status'] == 'cancelled'
        await asyncio.wait_for(process.wait(), 3)
        assert process.returncode != 0
    asyncio.run(run())


def test_override_and_unknown_review(tmp_path):
    async def run():
        service = SpawnService(state=tmp_path)
        with pytest.raises(ValueError, match='unknown run'):
            await service.spawn(card={'estimate_tokens': 1000}, review_of='run-unknown', dry_run=True)
        await service.spawn(card={'estimate_tokens': 1000}, role='review', writer_families=('gpt',), model='mimo/mimo-v2.6-pro', override_reason='explicit test override', dry_run=True)
        assert json.loads((tmp_path / 'spawn-overrides.jsonl').read_text())['reason'] == 'explicit test override'
        with pytest.raises(ValueError):
            await service.spawn(model='omniroute/mimo-v2.6-pro', override_reason='explicit test override', dry_run=True)
    asyncio.run(run())


def test_cli_wait_returns_after_the_dispatcher_died(tmp_path):
    """Q21/M14: `wait` must return once the supervisor that owned the run is
    gone (its child may ignore SIGTERM and hold its group), not spin on 'running'."""
    run_id = 'run-' + uuid.uuid4().hex
    log = tmp_path / ('supervisor-' + uuid.uuid4().hex + '.stderr.log')
    child = subprocess.Popen([sys.executable, '-c',
        'import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(30)'],
        start_new_session=True)
    try:
        dead = subprocess.Popen([sys.executable, '-c', 'pass'])
        dead.wait()
        (tmp_path / (log.name + '.pid')).write_text(str(dead.pid))
        spawn_service(state=tmp_path)._save(dict(
            run_id=run_id, status='running', started=time.time(), ended=None, attempts=[],
            job_id='j-' + run_id, pid=child.pid, supervisor_stderr_path=str(log)))
        started = time.monotonic()
        src = str(Path(__file__).resolve().parents[1] / 'src')   # the CLI child imports this checkout
        out = subprocess.run([sys.executable, '-m', 'plangraph.spawner.cli', '--state',
                              str(tmp_path), 'wait', run_id],
                             capture_output=True, text=True, timeout=8,
                             env={**os.environ, 'PYTHONPATH': os.pathsep.join(filter(None, [src, os.environ.get('PYTHONPATH')]))})
        assert time.monotonic() - started < 3
        final = json.loads(out.stdout)
        assert final['status'] != 'running' and final['ended'] is not None
    finally:
        child.kill()
        child.wait()


def test_route_and_refusal(tmp_path, capsys):
    from test_route_free_first import test_route_and_refusal as check
    check(tmp_path, capsys)


def _fake_check_binary(tmp_path, head, *, status='completed', exit_code=0, error=None, preflight='ok', rc=0):
    """A stand-in pg-spawnd that records its stdin card, argv and Cargo target and prints one result."""
    capture = tmp_path / 'check-card.json'
    seen = tmp_path / 'check-seen.json'
    binary = tmp_path / 'pg-spawnd'
    payload = {'run_kind': 'check', 'head_sha': head, 'status': status, 'exit_code': exit_code,
               'preflight': preflight, 'checks': [{'label': 'command-1', 'rc': rc, 'seconds': 0.1}],
               'tail': 'checked', 'output_hash': 'hash', 'stamp': '/state/stamp', 'error': error}
    binary.write_text('#!' + sys.executable + '\n'
                      'import json, os, sys\n'
                      f'open({str(capture)!r}, "w").write(sys.stdin.read())\n'
                      f'open({str(seen)!r}, "w").write(json.dumps(dict(argv=sys.argv[1:], '
                      'target=os.environ.get("CARGO_TARGET_DIR"))))\n'
                      f'print(json.dumps({payload!r}))\n'
                      f'raise SystemExit({exit_code})\n')
    binary.chmod(0o755)
    return binary, capture


def _which(binary, plangraph='/opt/tools/plangraph'):
    """shutil.which with only the fake pg-spawnd and a plangraph CLI on PATH."""
    return lambda name, *args, **kwargs: {'pg-spawnd': str(binary), 'plangraph': plangraph}.get(name)


def test_check_role_needs_no_model_leg_and_saves_the_result(tmp_path, monkeypatch, build_probe_argv):
    from plangraph.spawner import overflow
    head = 'a' * 40
    repo = tmp_path / 'repo'
    repo.mkdir()
    binary, capture = _fake_check_binary(tmp_path, head)
    monkeypatch.setattr(shutil, 'which', _which(binary))
    monkeypatch.setattr(overflow, 'repo_interpreter', lambda registry, path: sys.executable)
    service = spawn_service(SpawnerRunner(), tmp_path)
    record = asyncio.run(service._spawn(card={'sha': head, 'commands': [['true']]}, role='check',
                                        cwd=str(repo), wait_seconds=None))
    assert record['run_kind'] == 'check' and record['role'] == 'check'
    assert record['status'] == 'completed' and record['exit_code'] == 0
    assert record['head_sha'] == head and record['check_preflight'] == 'ok'
    assert record['checks'] == [{'label': 'command-1', 'rc': 0, 'seconds': 0.1}]
    assert record['base_admitted'] is True   # the detached admission handshake returns at once
    assert record.get('chosen_leg') is None
    assert json.loads(capture.read_text()) == {'sha': head, 'commands': [['true']]}
    assert service.result(record['run_id'])['status'] == 'completed'   # wait/result read it
    seen = json.loads((tmp_path / 'check-seen.json').read_text())
    assert seen['argv'] == ['check', '--repo', str(repo.resolve()), '--python', sys.executable,
                            '--plangraph', '/opt/tools/plangraph']
    from plangraph.spawner.host_ready import shared_cargo_target
    assert seen['target'] == str(shared_cargo_target())   # the host's shared build, not a fresh one
    assert build_probe_argv and all(argv[1:3] == ('host', 'build-target') for argv in build_probe_argv)


def test_check_role_refuses_before_any_command_when_the_preflight_fails(tmp_path, monkeypatch):
    from plangraph.spawner import overflow
    head = 'b' * 40
    repo = tmp_path / 'repo'
    repo.mkdir()
    binary, capture = _fake_check_binary(
        tmp_path, head, status='refused', exit_code=20, preflight='failed:venv',
        error='env check failed: venv: interpreter missing', rc=20)
    monkeypatch.setattr(shutil, 'which', _which(binary))
    monkeypatch.setattr(overflow, 'repo_interpreter', lambda registry, path: sys.executable)
    service = spawn_service(SpawnerRunner(), tmp_path)
    record = asyncio.run(service._spawn(card={'sha': head, 'commands': [['true']]}, role='check',
                                        cwd=str(repo), wait_seconds=None))
    assert record['status'] == 'refused' and record['exit_code'] == 20
    assert record['check_preflight'] == 'failed:venv'
    assert 'venv' in record['error']
    assert capture.exists()   # pg-spawnd received the card and named the failing check


def test_check_role_refuses_without_a_registry_interpreter(tmp_path, monkeypatch):
    from plangraph.spawner import overflow
    repo = tmp_path / 'repo'
    repo.mkdir()
    monkeypatch.setattr(overflow, 'repo_interpreter', lambda registry, path: None)
    service = spawn_service(SpawnerRunner(), tmp_path)
    record = asyncio.run(service._spawn(card={'sha': 'c' * 40, 'commands': [['true']]}, role='check',
                                        cwd=str(repo), wait_seconds=None))
    assert record['status'] == 'refused' and record['exit_code'] == 20
    assert record['check_preflight'] == 'failed:venv' and 'venv' in record['error']


def test_check_role_refuses_without_a_plangraph_cli_for_the_preflight(tmp_path, monkeypatch):
    from plangraph.spawner import overflow
    head = 'f' * 40
    repo = tmp_path / 'repo'
    repo.mkdir()
    binary, capture = _fake_check_binary(tmp_path, head)
    monkeypatch.setattr(shutil, 'which', _which(binary, plangraph=None))
    monkeypatch.setattr(overflow, 'repo_interpreter', lambda registry, path: sys.executable)
    service = spawn_service(SpawnerRunner(), tmp_path)
    record = asyncio.run(service._spawn(card={'sha': head, 'commands': [['true']]}, role='check',
                                        cwd=str(repo), wait_seconds=None))
    assert record['status'] == 'refused' and record['exit_code'] == 20
    assert record['check_preflight'] == 'failed:cli' and 'plangraph' in record['error']
    assert not capture.exists()   # nothing ran without the preflight CLI


def test_check_role_cli_needs_no_prompt_or_model_leg(tmp_path, capsys):
    code = main(['--state', str(tmp_path), 'spawn', '--card',
                 json.dumps({'sha': 'd' * 40, 'commands': [['true']]}),
                 '--role', 'check', '--dry-run'])
    assert code == 0
    record = json.loads(capsys.readouterr().out)
    assert record['role'] == 'check' and record['run_kind'] == 'check'
    assert record['status'] == 'dry_run' and record['head_sha'] == 'd' * 40
    assert record.get('chosen_leg') is None


def test_check_role_accepts_the_remote_empty_prompt_file_form(tmp_path, capsys):
    prompt = tmp_path / 'prompt.txt'
    prompt.write_text('')
    code = main(['--state', str(tmp_path), 'spawn', '--card',
                 json.dumps({'sha': 'e' * 40, 'ci_select': 'rust'}),
                 '--role', 'check', '--prompt-file', str(prompt), '--dry-run'])
    assert code == 0
    record = json.loads(capsys.readouterr().out)
    assert record['run_kind'] == 'check' and record['status'] == 'dry_run'


def test_a_check_placed_on_another_host_is_refreshed_from_that_host(tmp_path, monkeypatch):
    from plangraph.spawner import remote_ps
    from plangraph.spawner.service import remote_native_running
    run_id = 'run-' + uuid.uuid4().hex
    receipt = dict(run_id=run_id, role='check', run_kind='check', status='running', ended=None,
                   exit_code=None, started=time.time(), host='worker', overflow_remote=True,
                   head_sha='a' * 40, attempts=[])
    assert remote_native_running(receipt)
    service = spawn_service(SpawnerRunner(), tmp_path)
    service._save(dict(receipt))
    assert service.result(run_id)['origin_receipt'] is True
    finished = dict(service.result(run_id), status='completed', exit_code=0, ended=time.time(),
                    checks=[{'label': 'command-1', 'rc': 0, 'seconds': 0.1}], check_preflight='ok')
    asked = []
    monkeypatch.setattr(remote_ps, 'native_result',
                        lambda record, **kwargs: asked.append(record['run_id']) or dict(finished))
    record = asyncio.run(service.wait(run_id, timeout=5))
    assert asked and asked[0] == run_id
    assert record['status'] == 'completed' and record['checks'][0]['rc'] == 0


def test_the_check_process_path_finds_cargo_in_the_user_cargo_bin(tmp_path, monkeypatch):
    from plangraph.spawner import overflow
    head = '9' * 40
    repo = tmp_path / 'repo'
    repo.mkdir()
    home = tmp_path / 'home'
    (home / '.cargo/bin').mkdir(parents=True)
    binary, _ = _fake_check_binary(tmp_path, head)
    monkeypatch.setattr(shutil, 'which', _which(binary))
    monkeypatch.setattr(overflow, 'repo_interpreter', lambda registry, path: sys.executable)
    monkeypatch.setenv('HOME', str(home))
    monkeypatch.setenv('PATH', '/usr/bin:/bin')   # a bare service PATH without cargo
    from plangraph.spawner import host_ready
    seen = {}
    real = host_ready.harness_path
    monkeypatch.setattr(host_ready, 'harness_path',
                        lambda env, **kwargs: seen.setdefault('path', real(env, **kwargs)))
    service = spawn_service(SpawnerRunner(), tmp_path)
    record = asyncio.run(service._spawn(card={'sha': head, 'commands': [['true']]}, role='check',
                                        cwd=str(repo), wait_seconds=None))
    assert record['status'] == 'completed'
    assert str(home / '.cargo/bin') in seen['path'].split(os.pathsep)


def test_refused_cli_dry_run_has_no_completion(tmp_path, monkeypatch):
    """Preflight refusals keep a preview's no-delivery contract."""

    for name in ("PLANGRAPH_SPAWN_NOTIFY_CMD", "PLANGRAPH_SPAWN_ITEM",
                 "PLANGRAPH_SPAWN_PARENT_SESSION", "FLEET_SESSION_NAME"):
        monkeypatch.delenv(name, raising=False)
    code = main(["--state", str(tmp_path), "spawn", "--dry-run", "--card", "{}", "preview"])
    assert code == 2
    records = list(tmp_path.glob("runs/*/record.json"))
    assert len(records) == 1
    record = json.loads(records[0].read_text())
    assert (record["status"], record.get("dry_run")) == ("refused", True)
    assert "completion" not in record
    assert not (tmp_path / "inbox").exists()
