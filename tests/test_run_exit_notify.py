import asyncio
import json
import sys

import pytest

from plangraph.spawner.runner import spawn_service
from plangraph.spawner.notify import FileInbox


@pytest.mark.parametrize('item', [None, 'test:item'])
def test_keeper_completion_skip_or_retry(tmp_path, monkeypatch, caplog, item):
    from plangraph.spawner.notify import KeeperSink
    from plangraph.spawner import private_io
    monkeypatch.delenv('PLANGRAPH_SPAWN_ITEM', raising=False)
    monkeypatch.delenv('PLANGRAPH_SPAWN_NOTIFY_CMD', raising=False)
    sink = KeeperSink(url='https://keeper.invalid', token_file='unused')
    calls, writes = [], []
    def fail(recipient, event):
        calls.append((recipient, event))
        raise RuntimeError('delivery unavailable')
    monkeypatch.setattr(sink, 'deliver', fail)
    original = private_io.atomic_write_private
    def write(path, data):
        if path.name == 'keeper.delivered':
            writes.append(path)
        return original(path, data)
    monkeypatch.setattr(private_io, 'atomic_write_private', write)
    service = spawn_service(state=tmp_path, keeper_sink=sink)
    record = dict(run_id='run-keeper', status='completed', exit_code=0,
                  started=1, ended=2, item=item)
    service._save(record)
    marker = service._path(record['run_id']).parent / 'keeper.delivered'
    assert marker.exists() == (item is None)
    first_logs = list(caplog.records)
    service.retry_completions()
    parent = (tmp_path / 'inbox' / 'parent.jsonl').read_text().splitlines()
    assert len(parent) == 1
    if item is None:
        assert calls == []
        assert len(writes) == 1
        assert caplog.records == first_logs
        assert len(first_logs) <= 1
        assert not any(log.exc_info for log in first_logs)
    else:
        assert len(calls) == 2
        assert writes == []
        assert not marker.exists()
        assert len([log for log in caplog.records
                    if log.message == 'completion delivery failed: keeper' and log.exc_info]) == 2


def test_direct_keeper_no_item_still_refused():
    from plangraph.spawner.notify import KeeperSink
    with pytest.raises(ValueError, match='requires PLANGRAPH_SPAWN_ITEM'):
        KeeperSink(url='https://keeper.invalid', token_file='unused').deliver('keeper', {})


@pytest.mark.parametrize('rc,status', [(0, 'completed'), (7, 'failed'), (-9, 'failed'), (124, 'timeout')])
def test_terminal_delivery_once(tmp_path, rc, status):
    service = spawn_service(state=tmp_path, keeper_sink=FileInbox(tmp_path))
    record = dict(run_id='run-test', status=status, exit_code=rc, started=1, ended=2)
    service._save(record)
    service._save(record)
    for recipient in ('parent', 'keeper'):
        events = [json.loads(line) for line in (tmp_path / 'inbox' / (recipient + '.jsonl')).read_text().splitlines()]
        assert len(events) == 1
        assert events[0]['run_id'] == 'run-test'
        assert events[0]['rc'] == rc
        assert events[0]['event'] == ('DONE' if rc == 0 else 'FAILED')
        assert events[0]['head_sha']
        assert events[0]['take_cmd'] and events[0]['discard_cmd']


def test_wait_on_record(tmp_path):
    service = spawn_service(state=tmp_path)
    record = dict(run_id='run-test', status='running', started=1, ended=None)
    service._save(record)

    async def run():
        async def finish():
            await asyncio.sleep(.03)
            record.update(status='completed', exit_code=0, ended=2)
            service._save(record)
        task = asyncio.create_task(finish())
        result = await service.wait('run-test', timeout=1)
        await task
        assert result['exit_code'] == 0
    asyncio.run(run())


def test_wait_timeout_does_not_complete_run(tmp_path):
    service = spawn_service(state=tmp_path)
    service._save(dict(run_id='run-test', status='running', started=1, ended=None))
    with pytest.raises(TimeoutError):
        asyncio.run(service.wait('run-test', timeout=.01))
    assert service.result('run-test')['status'] == 'running'


def test_command_hook_and_injected_sink(tmp_path, monkeypatch):
    from plangraph.spawner.notify import CommandSink
    calls = []
    monkeypatch.setenv('PLANGRAPH_SPAWN_NOTIFY_CMD', 'fleet-notify --json')
    monkeypatch.setattr(CommandSink, 'deliver', lambda self, recipient, event: calls.append((recipient, event)))
    class Sink:
        def __init__(self):
            self.events = []
        def deliver(self, recipient, event):
            self.events.append((recipient, event))
    sink = Sink()
    service = spawn_service(state=tmp_path, completion_sink=sink, keeper_sink=sink)
    record = dict(run_id='run-hook', status='failed', exit_code=9, started=1, ended=2)
    service._save(record)
    service._save(record)
    assert [recipient for recipient, _ in calls] == ['parent', 'keeper']
    assert [recipient for recipient, _ in sink.events] == ['parent', 'keeper']
    assert calls[0][1]['event_id'] == calls[1][1]['event_id']


def test_inbox_concurrent_supervisors(tmp_path):
    from concurrent.futures import ThreadPoolExecutor
    from plangraph.spawner.notify import FileInbox
    sink = FileInbox(tmp_path)
    events = [dict(event_id=f'run-{i}:completion') for i in range(20)]
    with ThreadPoolExecutor(max_workers=8) as pool:
        list(pool.map(lambda event: sink.deliver('parent', event), events * 2))
    lines = (tmp_path / 'inbox' / 'parent.jsonl').read_text().splitlines()
    assert len(lines) == 20
    assert {json.loads(line)['event_id'] for line in lines} == {event['event_id'] for event in events}


@pytest.mark.parametrize('script,rc', [('raise SystemExit(0)', 0), ('raise SystemExit(7)', 7),
    ('import os,signal; os.kill(os.getpid(), signal.SIGKILL)', -9),
    ('import time; time.sleep(60)', 124)])
def test_real_child_exit(tmp_path, monkeypatch, script, rc):
    from plangraph.spawner.runner import SpawnerRunner
    if rc == 124:
        monkeypatch.setenv('PLANGRAPH_SPAWN_RUN_TIMEOUT', '.03')
    monkeypatch.setattr('plangraph.spawner.runner.build_command', lambda **kw: [sys.executable, '-c', script])
    runner = SpawnerRunner()
    service = spawn_service(runner=runner, state=tmp_path, keeper_sink=FileInbox(tmp_path))
    async def run():
        job = await runner.spawn('test', model_or_combo='omniroute/cx-gpt-6.2-sol-medium')
        await runner._tasks[job.job_id]
        assert job.exit_code == rc
        record = dict(run_id='run-child', status=job.status, exit_code=job.exit_code, started=1, ended=job.end_time)
        service._save(record)
        service._save(record)
        for recipient in ('parent', 'keeper'):
            events = (tmp_path / 'inbox' / (recipient + '.jsonl')).read_text().splitlines()
            assert len(events) == 1
            assert json.loads(events[0])['rc'] == rc
    asyncio.run(run())


class _Refusing:
    """A keeper sink double that answers every delivery with one HTTP status."""

    def __init__(self, status):
        self.status = status
        self.calls = 0

    def deliver(self, recipient, event):
        from plangraph.spawner.notify import KeeperRefused
        self.calls += 1
        raise KeeperRefused(self.status)


def _terminal(service, run_id='run-refused'):
    record = dict(run_id=run_id, status='completed', exit_code=0, started=1, ended=2, item='p:item')
    service._save(record)
    return service._path(run_id).parent


def test_conflict_refused_completion_is_not_sent_again(tmp_path, monkeypatch):
    monkeypatch.delenv('PLANGRAPH_SPAWN_NOTIFY_CMD', raising=False)
    sink = _Refusing(409)
    service = spawn_service(state=tmp_path, keeper_sink=sink)
    folder = _terminal(service)
    assert (folder / 'keeper.delivered').read_text() == 'refused: HTTP 409\n'
    for _ in range(3):
        service.retry_completions()
    assert sink.calls == 1


def test_same_other_refusal_twice_is_final_and_transient_refusals_retry(tmp_path, monkeypatch):
    monkeypatch.delenv('PLANGRAPH_SPAWN_NOTIFY_CMD', raising=False)
    sink = _Refusing(422)
    service = spawn_service(state=tmp_path / 'a', keeper_sink=sink)
    folder = _terminal(service)
    assert not (folder / 'keeper.delivered').exists()
    service.retry_completions()
    assert (folder / 'keeper.delivered').read_text() == 'refused: HTTP 422\n'
    service.retry_completions()
    assert sink.calls == 2
    auth = _Refusing(403)
    service = spawn_service(state=tmp_path / 'b', keeper_sink=auth)
    folder = _terminal(service)
    for _ in range(3):
        service.retry_completions()
    assert auth.calls == 4 and not (folder / 'keeper.delivered').exists()


def test_keeper_sink_maps_4xx_to_a_refusal(monkeypatch, tmp_path):
    import io
    import urllib.error
    from plangraph.spawner.notify import KeeperRefused, KeeperSink
    token = tmp_path / 'token'
    token.write_text('t')
    sink = KeeperSink(url='https://keeper.invalid', token_file=str(token))

    class Opener:
        def open(self, request, timeout):
            raise urllib.error.HTTPError(request.full_url, 409, 'conflict', {}, io.BytesIO(b''))

    monkeypatch.setattr('urllib.request.build_opener', lambda *a: Opener())
    with pytest.raises(KeeperRefused) as exc:
        sink.deliver('keeper', {'item': 'p:i', 'run_id': 'r', 'rc': 0})
    assert exc.value.status == 409


def _fleet(tmp_path, monkeypatch, **env):
    """Isolated fleet state; env names the spawning session as a caller would."""
    monkeypatch.setenv('FLEET_STATE_DIR', str(tmp_path / 'fleet'))
    for name in ('FLEET_SESSION_NAME', 'PLANGRAPH_SPAWN_PARENT_SESSION', 'PLANGRAPH_SPAWN_NOTIFY_CMD'):
        monkeypatch.delenv(name, raising=False)
    for name, value in env.items():
        monkeypatch.setenv(name, value)
    return tmp_path / 'fleet' / 'inbox'


def _rows(path):
    return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []


def test_failed_run_reaches_the_spawning_session_inbox(tmp_path, monkeypatch):
    inbox = _fleet(tmp_path, monkeypatch, FLEET_SESSION_NAME='routing-0412')
    service = spawn_service(state=tmp_path / 'state')
    record = dict(run_id='run-limit', status='running', started=1, ended=None,
                  chosen_leg={'id': 'cx-gpt-6.1-sol', 'harness': 'codex'})
    service._save(record)
    record.update(status='failed', exit_code=7, ended=2, reason='harness_limit',
                  error='harness_limit: HTTP 429 Too Many Requests, resets in 2h')
    service._save(record)
    service._save(record)
    service.retry_completions()
    saved = service.result('run-limit')
    assert (saved['parent_session'], saved['parent_role']) == ('routing-0412', 'routing')
    [row] = _rows(inbox / 'routing.jsonl')
    assert (row['from'], row['status'], row['to'], row['run_id']) == ('spawner', 'FAILED', 'routing-0412', 'run-limit')
    line = row['line']
    assert line.startswith('FAILED run-limit leg=cx-gpt-6.1-sol reason=harness_limit')
    assert '429' in line and 'next: ' in line and len(line) <= 300
    assert len(_rows(tmp_path / 'state' / 'inbox' / 'parent.jsonl')) == 1  # the shared sink keeps its line


@pytest.mark.parametrize('status,rc,question,event,fleet_status', [
    ('completed', 0, None, 'DONE', 'DONE'),
    ('needs_input', 0, {'text': 'Which database?'}, 'NEEDS_INPUT', 'BLOCKED'),
    ('refused', 2, None, 'FAILED', 'FAILED')])
def test_every_terminal_event_names_run_and_next_action(tmp_path, monkeypatch, status, rc, question, event, fleet_status):
    inbox = _fleet(tmp_path, monkeypatch, FLEET_SESSION_NAME='build-L1-0007')
    service = spawn_service(state=tmp_path / 'state')
    record = dict(run_id='run-end', status=status, exit_code=rc, started=1, ended=2,
                  **({'question': question} if question else {}))
    service._save(record)
    [row] = _rows(inbox / 'build-L1.jsonl')
    assert row['status'] == fleet_status and row['event'] == event
    assert row['line'].startswith(event + ' run-end') and 'next: ' in row['line']
    if question:
        # resume serves native writers only (remote_ps.resume_run): this run is answered by a new spawn
        assert 'Which database?' in row['line'] and 'spawn the same card again' in row['line']
        assert 'resume' not in row['line']


def test_native_question_names_the_resume_command():
    from plangraph.spawner.notify import next_action
    step = next_action({'event': 'NEEDS_INPUT', 'run_id': 'run-native', 'run_kind': 'native-codex'})
    assert 'resume run-native --prompt-file' in step


def test_the_session_hook_reads_what_the_spawner_wrote(tmp_path, monkeypatch):
    """Writer (SessionInbox) and reader (tools/hooks/fleet_inject.py) name one inbox for <role>-NNNN."""
    import os
    import subprocess
    from pathlib import Path
    _fleet(tmp_path, monkeypatch, FLEET_SESSION_NAME='build-L1-0007')
    service = spawn_service(state=tmp_path / 'state')
    service._save(dict(run_id='run-seen', status='failed', exit_code=7, started=1, ended=2, reason='harness_limit'))
    (tmp_path / 'launch').mkdir()
    hook = Path(__file__).resolve().parents[1] / 'tools' / 'hooks' / 'fleet_inject.py'
    env = dict(os.environ, FLEET_SESSION_NAME='build-L1-0007', FLEET_LAUNCH_DIR=str(tmp_path / 'launch'))
    done = subprocess.run([sys.executable, str(hook)], input=json.dumps({'session_id': 's-1', 'hook_event_name': 'PostToolUse'}),
                          capture_output=True, text=True, env=env, timeout=60)
    context = json.loads(done.stdout)['hookSpecificOutput']['additionalContext']
    assert 'spawner FAILED: FAILED run-seen reason=harness_limit' in context


def test_explicit_parent_wins_over_the_session_env(tmp_path, monkeypatch):
    inbox = _fleet(tmp_path, monkeypatch, FLEET_SESSION_NAME='replan-0001',
                   PLANGRAPH_SPAWN_PARENT_SESSION='plan-order-0042')
    service = spawn_service(state=tmp_path / 'state')
    service._save(dict(run_id='run-x', status='failed', exit_code=1, started=1, ended=2))
    assert [r['to'] for r in _rows(inbox / 'plan-order.jsonl')] == ['plan-order-0042']
    assert not (inbox / 'replan.jsonl').exists()


def test_unknown_parent_warns_in_the_record_and_keeps_the_shared_inbox(tmp_path, monkeypatch):
    inbox = _fleet(tmp_path, monkeypatch)
    service = spawn_service(state=tmp_path / 'state')
    service._save(dict(run_id='run-orphan', status='running', started=1, ended=None))
    monkeypatch.setenv('FLEET_SESSION_NAME', 'reader-0001')   # a later reader is not the parent
    record = service.result('run-orphan')
    record.update(status='failed', exit_code=1, ended=2)
    service._save(record)
    saved = service.result('run-orphan')
    assert saved['parent_session'] is None and 'no parent session' in saved['parent_warning']
    assert not inbox.exists()
    folder = service._path('run-orphan').parent
    assert (folder / 'session.delivered').read_text() == 'not-applicable: no parent session\n'
    assert len(_rows(tmp_path / 'state' / 'inbox' / 'parent.jsonl')) == 1


def test_wait_cmd_names_a_command_that_runs(tmp_path, monkeypatch):
    import shlex
    import subprocess
    _fleet(tmp_path, monkeypatch)
    service = spawn_service(state=tmp_path / 'state')
    service._save(dict(run_id='run-waitcmd', status='completed', exit_code=0, started=1, ended=2))
    record = service.result('run-waitcmd')
    argv = shlex.split(record['wait_cmd'])
    assert argv[-2:] == ['wait', 'run-waitcmd']
    done = subprocess.run([*argv[:-2], '--state', str(tmp_path / 'state'), 'wait', 'run-waitcmd', '--timeout', '1'],
                          capture_output=True, text=True, timeout=120)
    assert done.returncode == 0, done.stderr[-2000:]
    assert json.loads(done.stdout)['run_id'] == 'run-waitcmd'
    assert shlex.split(record['completion']['discard_cmd'].partition(' #')[0])[:-2] == argv[:-2]


@pytest.mark.parametrize('status,attempts,spawner_checkout,own_head', [
    ('refused', [], False, False),                                     # never launched
    ('completed', [{'status': 'completed', 'leg': 'l'}], True, False),  # ran in the spawner's default cwd
    ('completed', [{'status': 'completed', 'leg': 'l'}], False, True)])  # ran in its own checkout
def test_review_completion_names_the_reviewed_head_not_the_spawner_checkout(tmp_path, monkeypatch, status, attempts,
                                                                            spawner_checkout, own_head):
    from plangraph.spawner import notify
    monkeypatch.setattr(notify.subprocess, 'check_output', lambda *a, **k: 'f' * 40)   # HEAD of cwd
    reviewed = 'a' * 40
    record = dict(run_id='run-review', role='review', status=status, exit_code=0 if attempts else 2,
                  attempts=attempts, request={'review_head': reviewed, 'item_key': 'p:i'})
    head = notify.completion_event(record, str(tmp_path), spawner_checkout=spawner_checkout)['head_sha']
    assert head == ('f' * 40 if own_head else reviewed)
    record['request'] = {'review_head': 'feature-branch'}   # a symbolic head names no commit by itself
    head = notify.completion_event(record, str(tmp_path), spawner_checkout=spawner_checkout)['head_sha']
    assert head == ('f' * 40 if own_head else None)


def test_cli_parent_session_reaches_the_supervisor(tmp_path, monkeypatch):
    import subprocess
    from plangraph.spawner import cli
    _fleet(tmp_path, monkeypatch, FLEET_SESSION_NAME='caller-0001', PLANGRAPH_SPAWN_PARENT_SESSION='stale-0002')
    seen = []

    def start(command, **kw):
        seen.append(kw['env'].get('PLANGRAPH_SPAWN_PARENT_SESSION'))
        return subprocess.Popen([sys.executable, '-c', 'import sys; sys.stdin.readline()'], **kw)
    monkeypatch.setattr(cli, '_start_supervisor', start)
    cli.main(['--state', str(tmp_path / 'state'), 'spawn', 'x', '--card', '{"estimate_tokens":100}', '--leg', 'missing',
              '--override-reason', 'test parent', '--parent-session', 'build-L1-0412'])
    assert seen == ['build-L1-0412']
    with pytest.raises(SystemExit):
        cli.main(['spawn', 'x', '--card', '{"estimate_tokens":100}', '--parent-session', 'bad name'])


def test_dry_run_does_not_publish_completion_or_inbox(tmp_path, monkeypatch):
    """Both initial and retried completion delivery skip plan-only records."""
    monkeypatch.delenv('PLANGRAPH_SPAWN_NOTIFY_CMD', raising=False)
    inbox = FileInbox(tmp_path)
    service = spawn_service(state=tmp_path, completion_sink=inbox,
                            keeper_sink=inbox, session_sink=inbox)
    for run_id, status, dry_run in [
        ('run-dry', 'dry_run', False),
        ('run-refusedpreview', 'refused', True),
        ('run-real', 'completed', False),
    ]:
        service._save(dict(run_id=run_id, status=status, dry_run=dry_run, started=1,
                           ended=2, exit_code=0, item='test:item', parent_role='writer'))
        assert ('completion' in service.result(run_id)) == (run_id == 'run-real')
    service.retry_completions()
    for recipient in ('parent', 'keeper', 'session'):
        rows = (tmp_path / 'inbox' / f'{recipient}.jsonl').read_text().splitlines()
        assert [json.loads(row)['run_id'] for row in rows] == ['run-real']
