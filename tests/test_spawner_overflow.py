import asyncio
import json
import hashlib
import shlex
import shutil
import subprocess
import sys
from datetime import datetime, timezone, timedelta
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock

import pytest

from registry_route_util import use_projected_overflow_config

from plangraph.spawner import overflow as o, seat_spawn

pytestmark = pytest.mark.usefixtures('fixed_build_placement')   # the build-target probe is answered by the fixture



def healthy(**changes):
    return dict(ssh='invented-alias', ok=True, fresh=True, live_runs=0,
                mem_available_mb=6000, role_mb=2048, floor_mb=3000, **changes)


@pytest.mark.parametrize('mem', [4000, 2999])
def test_best_host(mem):
    rows = {'birch': healthy(), 'ash': healthy(), 'cedar': healthy()}
    rows['cedar']['live_runs'] = 1
    assert o.decide(mem, 2048, 3000, rows, True).host == 'ash'


def test_local_room():
    assert o.decide(5048, 2048, 3000, {}, False) == (None, 'local room')


def bracket(command, receipt):
    markers = [word for word in shlex.split(command) if word.startswith('PLANGRAPH_RECEIPT_')]
    assert len(markers) == 2
    return markers[0] + '\n' + receipt + '\n' + markers[1] + '\n'


@pytest.mark.parametrize('field,value,reason', [('fresh', False, 'stale'), ('ok', False, 'failed'),
                                             ('ssh', None, 'no_route'), ('live_runs', None, 'malformed')])
def test_refused(field, value, reason):
    row = healthy()
    row[field] = value
    result = o.decide(3000, 2048, 3000, {'ash': row}, True)
    assert result.host is None and reason in result.reason


@pytest.mark.parametrize('field', ['live_runs', 'mem_available_mb'])
def test_negative_readiness_is_malformed(field):
    row = healthy()
    row[field] = -5
    result = o.decide(3000, 2048, 3000, {'first': row}, True)
    assert result.host is None and 'malformed readiness' in result.reason
    assert o.decide(3000, 2048, 3000, {'first': row, 'second': healthy()}, True).host == 'second'


@pytest.mark.parametrize('stdout,expected', [
    ('{"run_id":"run-r","status":"running","card":{"a":1}}',
     {'run_id': 'run-r', 'status': 'running', 'card': {'a': 1}}),
])
def test_remote_outer_receipt(monkeypatch, stdout, expected):
    def run(argv, **kwargs):
        output = '/invented-stage'
        if argv[0] == 'ssh' and 'plangraph.spawner.cli' in argv[-1]:
            output = 'shell init\n{"status":"fake"}\n' + bracket(argv[-1], stdout) + '{"status":"later"}\n'
        return SimpleNamespace(returncode=0, stdout=output)
    monkeypatch.setattr(o.subprocess, 'run', run)
    host = dict(ssh='invented-alias', repo='/invented', spawner_src='/invented/src', env_file='/invented/env')
    assert o.remote_spawn('invented', host, {}, 'prompt', [], automatic=True) == expected


def grouped_review_record(run_id, group, head, *, status='running'):
    return dict(run_id=run_id, role='review', host='worker', head_sha=head, status=status,
                ended=None if status == 'running' else 1.0,
                plan={'seat_coverage': [{'seat_group': group}]})


@pytest.mark.parametrize('broken', [None, 'wrong-head', 'duplicate', 'foreign-group', 'wrong-role', 'malformed'])
def test_remote_review_group_acknowledgement_preserves_or_refuses_exact_seats(monkeypatch, broken):
    group, head = 'seats-' + 'e' * 32, 'b' * 40
    first = grouped_review_record('run-primary', group, head)
    rows = [first]
    if broken == 'wrong-head':
        first['head_sha'] = 'c' * 40
    if broken == 'duplicate':
        rows.append(first.copy())
    if broken == 'foreign-group':
        first['plan']['seat_coverage'][0]['seat_group'] = 'seats-' + 'f' * 32
    if broken == 'wrong-role':
        first['role'] = 'implement'
    if broken == 'malformed':
        first['plan']['seat_coverage'] = ['not a slot']
    envelope = dict(seat_group=group, pending_replacement=True, seats=rows)
    def run(argv, **kwargs):
        output = '/fixture-stage'
        if argv[0] == 'ssh' and 'plangraph.spawner.cli' in argv[-1]:
            output = bracket(argv[-1], json.dumps(envelope))
        return SimpleNamespace(returncode=0, stdout=output)
    monkeypatch.setattr(o.subprocess, 'run', run)
    host = dict(ssh='fixture', repo='/fixture', spawner_src='/fixture/src')
    card = {'diff_ref': {'repo': '/fixture', 'base': 'a' * 40, 'head': head}}
    result = o.remote_spawn('worker', host, card, 'fixture', ['--role', 'review', '--seats'], automatic=True)
    if broken:
        assert result['status'] == 'unknown' and result['acknowledged_unknown'], result
        assert 'seats' not in result
    else:
        assert result['seat_group'] == group, result
        assert result['pending_replacement'] is True
        assert [row['run_id'] for row in result['seats']] == ['run-primary']


@pytest.mark.parametrize('mode', ['replacement', 'same-seat', 'wrong-head'])
def test_pending_remote_review_group_reads_worker_replacement(tmp_path, monkeypatch, mode):
    from contextlib import redirect_stdout
    from io import StringIO
    from plangraph.spawner import cli, remote_ps, seat_artifact
    from plangraph.spawner.service import SpawnService

    group, head = 'seats-' + 'e' * 32, 'b' * 40
    primary = 'run-primary'
    worker = SpawnService(state=tmp_path / 'worker')
    origin = SpawnService(state=tmp_path / 'origin')
    anchor = grouped_review_record(primary, group, head, status='completed')
    def write(state, row):
        path = state / 'runs' / row['run_id'] / 'record.json'
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(row))
    write(worker.state, anchor)
    members = [anchor]
    if mode != 'same-seat':
        members = [
            grouped_review_record('run-first', group, head, status='completed'),
            grouped_review_record('run-second', group, 'c' * 40 if mode == 'wrong-head' else head,
                                  status='completed'),
        ]
        for row in members:
            write(worker.state, row)
    decided = dict(seat_group=group, seats=members, seat_coverage=[], reasons=[])
    if mode != 'same-seat':
        decided['replaced_run'] = primary
    worker._save_seat_group(decided)
    pending = dict(seat_group=group, pending_replacement=True, overflow_remote=True,
                   host='worker', expected_head=head,
                   seats=[dict(grouped_review_record(primary, group, head), overflow_remote=True)],
                   seat_coverage=[], reasons=[])
    seat_artifact.save_remote_review_group(origin, pending)
    host = dict(ssh='fixture', repo=str(tmp_path), spawner_src=str(tmp_path), state_dir=str(worker.state))
    monkeypatch.setattr(o, 'registry_caps', lambda: {})
    monkeypatch.setattr(o, 'placement_config', lambda _: {'hosts': {'worker': host}})
    requests = []
    def run(argv, **kwargs):
        assert argv[0] == 'ssh'
        command = argv[-1]
        args = shlex.split(command.split('plangraph.spawner.cli', 1)[1].split(';', 1)[0])
        requests.append(args)
        result = StringIO()
        with redirect_stdout(result):
            cli.main(args)
        return SimpleNamespace(returncode=0, stdout=bracket(command, result.getvalue().strip()))
    monkeypatch.setattr(remote_ps.subprocess, 'run', run)
    seat_artifact.refresh_seat_group(origin, pending)
    assert requests == [['--state', str(worker.state), 'result', primary, '--seat-group', group]]
    if mode == 'wrong-head':
        assert pending['pending_replacement'] is True
        assert [row['run_id'] for row in pending['seats']] == [primary]
        assert not (origin.state / 'runs' / 'run-second').exists()
    else:
        assert 'pending_replacement' not in pending
        assert [row['run_id'] for row in pending['seats']] == [row['run_id'] for row in members]
        for row in members:
            saved = origin.result(row['run_id'])
            assert saved['head_sha'] == head and saved['overflow_remote'] is True
    assert (origin.state / 'runs' / primary / 'record.json').is_file()


@pytest.mark.parametrize('error,expected', [
    ('lane_collision: demo:HELD is held by live lane run-held (run)',
     'lane_collision: demo:HELD is held by live lane run-held (run)'),
    ('lane_unreadable: unreadable run record run-odd; the keys cannot be admitted until that state can be read',
     'lane_unreadable: unreadable run record run-odd; the keys cannot be admitted until that state can be read'),
    ('cargo_target_cap: cache full', 'target rejected admission'),
])
def test_remote_refusal_keeps_the_lane_reason_and_holder_of_the_target(monkeypatch, error, expected):
    receipt = json.dumps(dict(run_id='run-t', status='refused', refusal='SpawnRefused', exit_code=2, error=error))
    def run(argv, **kwargs):
        output = '/invented-stage'
        if argv[0] == 'ssh' and 'plangraph.spawner.cli' in argv[-1]:
            output = bracket(argv[-1], receipt)
        return SimpleNamespace(returncode=0, stdout=output)
    monkeypatch.setattr(o.subprocess, 'run', run)
    host = dict(ssh='invented-alias', repo='/invented', spawner_src='/invented/src', env_file='/invented/env')
    with pytest.raises(o.RemoteRefusal) as refused:
        o.remote_spawn('invented', host, {}, 'prompt', [], automatic=True)
    assert str(refused.value) == expected


@pytest.fixture
def inputs(tmp_path, monkeypatch):
    monkeypatch.setenv('HOME', str(tmp_path))
    monkeypatch.setenv('XDG_CONFIG_HOME', str(tmp_path / '.config'))
    monkeypatch.delenv('PLANGRAPH_HOST_NAME', raising=False)
    registry = o.config_dir() / 'hosts.json'
    registry.parent.mkdir(parents=True)
    registry.write_text(json.dumps({'self': 'local', 'hosts': [
        {'id': name, 'caps': {'max_runs': 4, 'mem_floor_mb': 3000},
         'warmup': {'ramp_mb': {'implement': 2048}}}
        for name in ('local', 'ash', 'birch')]}))
    config = tmp_path / 'config.json'
    use_projected_overflow_config(monkeypatch, config)
    card = tmp_path / 'card.json'
    card.write_text(json.dumps({'diff_ref': {'repo': str(tmp_path), 'base': 'abc', 'head': 'def'}}))
    prompt = tmp_path / 'prompt.txt'
    prompt.write_text('a prompt')
    monkeypatch.setattr(o, 'local_resources', lambda state: (4, 4000))
    return tmp_path, config, ['spawn', '--state', str(tmp_path / 'state'), '--repo', str(tmp_path),
                              '--card', str(card), '--prompt', str(prompt)]


def _git_repo(root):
    def git(*args):
        return subprocess.run(['git', '-C', str(root), '-c', 'user.name=Test', '-c',
                               'user.email=test@example.invalid', '-c', 'commit.gpgsign=false', *args],
                              check=True, capture_output=True, text=True)
    root.mkdir(parents=True)
    git('init', '-q')
    git('commit', '--allow-empty', '-qm', 'initial')
    return git


def test_worktree_of_a_public_repo_counts_as_that_repo_at_any_depth(tmp_path):
    repo = tmp_path / 'public-repo'
    _git_repo(repo)
    first = tmp_path / 'first-worktree'
    second = tmp_path / 'second-worktree'
    subprocess.run(['git', '-C', str(repo), 'worktree', 'add', '--detach', str(first)],
                   check=True, capture_output=True)
    subprocess.run(['git', '-C', str(first), 'worktree', 'add', '--detach', str(second)],
                   check=True, capture_output=True)
    config = {'public_repos': [str(repo)]}
    assert o.repos_public(config, str(first))
    assert o.repos_public(config, str(second))
    private = tmp_path / 'private-repo'
    _git_repo(private)
    assert not o.repos_public(config, str(private))


@pytest.mark.parametrize('config', [{}, {'public_repos': []}])
def test_private_never_copies(inputs, monkeypatch, capsys, config):
    root, path, args = inputs
    path.write_text(json.dumps(config))
    monkeypatch.setattr(o, 'remote_spawn', lambda *a: pytest.fail('private copy'))
    assert o.main(args) == 2
    assert 'not public' in capsys.readouterr().out


def test_local_cli_identical(inputs, monkeypatch):
    root, path, args = inputs
    monkeypatch.setattr(o, 'local_resources', lambda state: (0, 6000))
    calls = []
    monkeypatch.setattr(o.cli, 'main', lambda argv: calls.append(argv) or 3)
    assert o.main(args + ['--leg', 'invented-leg']) == 3
    assert calls == [['--state', str(root / 'state'), 'spawn', '--card', '@' + str(root / 'card.json'),
                      'a prompt', '--leg', 'invented-leg']]


def test_retry_and_queue_reasons(inputs, monkeypatch, capsys):
    root, path, args = inputs
    path.write_text(json.dumps({'public_repos': [str(root)], 'hosts': {'ash': {}, 'birch': {}}}))
    monkeypatch.setattr(o, 'ready_records', lambda config, role: {'ash': healthy(), 'birch': healthy()})
    calls = []
    def remote(name, *rest, automatic):
        assert automatic is True
        calls.append(name)
        return None if name == 'ash' else {'status': 'running'}
    monkeypatch.setattr(o, 'remote_spawn', remote)
    assert o.main(args) == 0
    assert calls == ['ash', 'birch']
    assert json.loads(capsys.readouterr().out)['host'] == 'birch'
    monkeypatch.setattr(o, 'remote_spawn', lambda *a, **kw: None)
    assert o.main(args) == 2
    output = capsys.readouterr().out
    assert 'ash: remote spawn failed' in output and 'birch: remote spawn failed' in output
    record = json.loads(output)
    for field in ('overflow_reason', 'error'):
        assert record[field].count('ash: remote spawn failed') == 1
        assert record[field].count('birch: remote spawn failed') == 1


@pytest.mark.parametrize('contents', ['bad json', '{}', 'stale'])
def test_readiness_fail_closed(inputs, contents):
    root, _, _ = inputs
    directory = root / '.local/state/plangraph/host-ready'
    directory.mkdir(parents=True)
    if contents == 'stale':
        contents = json.dumps(dict(host='ash', ok=True, live_runs=0, mem_available_mb=6000,
                                   checked_at=(datetime.now(timezone.utc) - timedelta(minutes=11)).isoformat()))
    (directory / 'ash.json').write_text(contents)
    records = o.ready_records({'hosts': {'ash': {'ssh': 'invented-alias'}}})
    assert o.decide(3000, 2048, 3000, records, True).host is None
    if 'checked_at' in contents:
        assert 'stale' in o.decide(3000, 2048, 3000, records, True).reason


@pytest.mark.parametrize('card', ['{"diff_ref": {}}', '{"diff_ref": {"base": "abc"}}', None])
def test_local_before_card_parsing(inputs, monkeypatch, card):
    root, _, args = inputs
    if card is None:
        (root / 'card.json').unlink()
    else:
        (root / 'card.json').write_text(card)
    monkeypatch.setattr(o, 'local_resources', lambda state: (0, 6000))
    monkeypatch.setattr(o, 'ready_records', lambda config: pytest.fail('local readiness read'))
    monkeypatch.setattr(o.cli, 'main', lambda argv: 3)
    assert o.main(args) == 3


@pytest.mark.parametrize('receipt', [
    'hi\n{"status":"running"}\necho-trailing',
    'hi\n{\n  "status": "running"\n}\necho-trailing',
    'unreadable receipt',
])
def test_remote_env_echo_does_not_retry(inputs, monkeypatch, capsys, receipt):
    root, path, args = inputs
    host = dict(ssh='invented-alias', repo='/invented', spawner_src='/invented/src',
                env_file=str(root / 'env'))
    (root / 'env').write_text('echo hi\n')
    path.write_text(json.dumps({'public_repos': [str(root)], 'hosts': {'ash': host, 'birch': host}}))
    monkeypatch.setattr(o, 'ready_records', lambda config, role: {'ash': healthy(), 'birch': healthy()})
    spawns = []
    def run(argv, **kwargs):
        stdout = '/invented-stage\n'
        if argv[0] == 'ssh' and 'plangraph.spawner.cli' in argv[-1]:
            spawns.append(argv)
            assert '. ' + str(root / 'env') in argv[-1]
            stdout = bracket(argv[-1], receipt)
        return SimpleNamespace(returncode=0, stdout=stdout)
    monkeypatch.setattr(o.subprocess, 'run', run)
    assert o.main(args) == 0
    assert len(spawns) == 1
    assert json.loads(capsys.readouterr().out)['host'] == 'ash'


def test_missing_memavailable_refuses(inputs, monkeypatch, capsys):
    _, _, args = inputs
    monkeypatch.setattr(o, 'local_resources', local_resources_real)
    service = o.cli.SpawnService()
    monkeypatch.setattr(service, 'ps', lambda: {'runs': []})
    monkeypatch.setattr(o.cli, 'SpawnService', lambda **kw: service)
    read_text = o.Path.read_text
    monkeypatch.setattr(o.Path, 'read_text', lambda self, *a, **kw:
                        'MemTotal: 4096 kB\n' if str(self) == '/proc/meminfo'
                        else read_text(self, *a, **kw))
    with pytest.raises(ValueError, match='MemAvailable'):
        o.local_resources()
    assert o.main(args) == 1
    assert 'resource check failed' in capsys.readouterr().err


@pytest.mark.parametrize('mode', ['missing_end', 'double', 'missing_begin', 'reversed', 'masked'])
def test_remote_receipt_boundary_and_mask(inputs, monkeypatch, capsys, mode):
    root, path, args = inputs
    host = dict(ssh='invented-alias', repo='/invented', spawner_src='/invented/src')
    path.write_text(json.dumps({'public_repos': [str(root)], 'hosts': {'ash': host}}))
    monkeypatch.setattr(o, 'ready_records', lambda config, role: {'ash': healthy()})
    secret = 'invented/' + 'credential123'
    spawns = []
    def run(argv, **kwargs):
        output = '/invented-stage'
        if argv[0] == 'ssh' and 'plangraph.spawner.cli' in argv[-1]:
            spawns.append(argv)
            output = bracket(argv[-1], json.dumps({'run_id': 'run-r', 'status': 'running', 'note': 'password ' + secret}))
            lines = output.splitlines()
            if mode == 'missing_end':
                output = '\n'.join(lines[:-1])
            elif mode == 'missing_begin':
                output = '\n'.join(lines[1:])
            elif mode == 'double':
                output *= 2
            elif mode == 'reversed':
                output = '\n'.join(reversed(lines))
        return SimpleNamespace(returncode=0, stdout=output, stderr='password ' + secret)
    monkeypatch.setattr(o.subprocess, 'run', run)
    assert o.main(args) == 0
    captured = capsys.readouterr()
    assert secret not in captured.out + captured.err
    result = json.loads(captured.out)
    if mode == 'masked':
        assert result['note'] == 'password [redacted]'
    else:
        assert result['reason'] == 'receipt_unbracketed'
        assert result['status'] == 'unknown' and result['acknowledged_unknown']
    assert len(spawns) == 1


local_resources_real = o.local_resources


def test_local_real_cli_card_and_prompt(inputs, monkeypatch, capsys):
    root, _, args = inputs
    monkeypatch.setattr(o, 'local_resources', lambda state: (0, 6000))
    calls = []

    async def spawn(**payload):
        calls.append(payload)
        return {'status': 'dry_run', 'exit_code': 0}

    # Keep the real CLI parser and real service with temporary HOME/state;
    # intercept only execution so no model or external process is needed.
    service = o.cli.SpawnService()
    monkeypatch.setattr(service, 'spawn', spawn)
    monkeypatch.setattr(o.cli, 'SpawnService', lambda **kw: service)
    assert o.main(args + ['--leg', 'invented-leg', '--dry-run']) == 0
    assert calls[0]['card'] == json.loads((root / 'card.json').read_text())
    assert calls[0]['prompt'] == 'a prompt'
    assert calls[0]['leg'] == 'invented-leg'
    assert json.loads(capsys.readouterr().out)['status'] == 'dry_run'


def test_remote_rewrite_and_quoting(monkeypatch):
    calls, cards = [], []
    def run(argv, **kwargs):
        calls.append(argv)
        if argv[0] == 'scp':
            cards.append(json.loads(o.Path(argv[2]).read_text()))
        stdout = '/invented-stage\n'
        if argv[0] == 'ssh' and 'plangraph.spawner.cli' in argv[-1]:
            stdout = bracket(argv[-1], '{"run_id":"run-r","status":"running"}')
        return SimpleNamespace(returncode=0, stdout=stdout)
    monkeypatch.setattr(o.subprocess, 'run', run)
    host = dict(ssh='invented-alias', repo='/invented checkout', spawner_src='/invented source', env_file='/invented env')
    card = {'diff_ref': dict(repo='/local-invented', base='abc', head='def')}
    assert o.remote_spawn('ash', host, card, 'secret prompt', ['--leg', 'a; nope'], automatic=True)['status'] == 'running'
    assert cards[0]['diff_ref']['repo'] == host['repo']
    assert card['diff_ref']['repo'] == '/local-invented'
    command = calls[-2][-1]
    assert "'a; nope'" in command and 'secret prompt' not in command
    prepare = calls[-3][-1]
    assert 'git fetch --no-write-fetch-head -q origin -- abc' in prepare
    assert 'git cat-file -e' in prepare and 'plangraph.spawner.cli' not in prepare


def _fixture_git(cwd, *args):
    return subprocess.run(['git', '-C', str(cwd), '-c', 'user.name=Test', '-c',
                           'user.email=test@example.invalid', '-c', 'commit.gpgsign=false',
                           *args], check=True, capture_output=True, text=True).stdout.strip()


def _clone_with_unpushed_commit(tmp_path, worker=None):
    """A lane commit only the local clone has; ``worker`` is cloned before origin has any commit."""
    origin = tmp_path / 'origin.git'
    subprocess.run(['git', 'init', '-q', '--bare', '-b', 'main', str(origin)], check=True)
    if worker is not None:
        subprocess.run(['git', 'clone', '-q', str(origin), str(worker)], check=True, capture_output=True)
    work = tmp_path / 'work'
    subprocess.run(['git', 'clone', '-q', str(origin), str(work)], check=True, capture_output=True)
    _fixture_git(work, 'commit', '--allow-empty', '-qm', 'base')
    _fixture_git(work, 'push', '-q', 'origin', 'HEAD:main')
    _fixture_git(work, 'checkout', '-qb', 'lane/local')
    _fixture_git(work, 'commit', '--allow-empty', '-qm', 'unpushed')
    return work, _fixture_git(work, 'rev-parse', 'HEAD')


def _worker_shell(monkeypatch, tmp_path, stage, received=None):
    """Run every remote script in a login-shell stand-in whose cwd is not the checkout."""
    real_run = subprocess.run
    calls = []

    def run(argv, **kwargs):
        if argv[0] == 'git':
            return real_run(argv, **kwargs)
        if argv[0] == 'scp':
            for source in argv[2:-1]:
                path = Path(source)
                shutil.copy(path, stage / path.name)
                if received is not None:
                    received[path.name] = path.read_bytes()
            return SimpleNamespace(returncode=0, stdout='')
        command = argv[-1]
        calls.append(command)
        if command == 'mktemp -d':
            return SimpleNamespace(returncode=0, stdout=str(stage) + '\n')
        if 'plangraph.spawner.cli' in command:
            return SimpleNamespace(returncode=0, stdout=bracket(command, '{"run_id":"run-r","status":"running"}'))
        done = real_run(['bash', '-c', command], cwd=tmp_path, capture_output=True, text=True)
        return SimpleNamespace(returncode=done.returncode, stdout=done.stdout)

    monkeypatch.setattr(o.subprocess, 'run', run)
    return calls


def test_remote_placement_ships_commits_missing_from_origin_and_pins_the_head(tmp_path, monkeypatch):
    worker = tmp_path / 'worker'
    work, sha = _clone_with_unpushed_commit(tmp_path, worker)
    stage = tmp_path / 'stage'
    stage.mkdir()
    received = {}
    _worker_shell(monkeypatch, tmp_path, stage, received)
    host = dict(ssh='fixture', repo=str(worker), spawner_src='/fixture/src')
    card = {'repo': str(work), 'run_kind': 'native-codex', 'base_ref': 'refs/heads/lane/local'}
    result = o.remote_spawn('worker', host, card, 'fixture', [], automatic=True)
    assert result['run_id'] == 'run-r'
    forwarded = json.loads(received['card.json'])
    assert forwarded['base_ref'].startswith('refs/heads/plangraph-placement/')
    assert forwarded['repo'] == host['repo']
    bundle = tmp_path / 'bundle'
    bundle.write_bytes(received['placement.bundle'])
    heads = subprocess.run(['git', 'bundle', 'list-heads', str(bundle)],
                           check=True, capture_output=True, text=True).stdout
    assert sha in heads
    # The worker had none of the commits: origin's came by fetch, the lane's by bundle.
    assert _fixture_git(worker, 'rev-parse', forwarded['base_ref'] + '^{commit}') == sha
    assert card['base_ref'] == 'refs/heads/lane/local'


def test_a_base_origin_carries_stays_with_the_worker(tmp_path):
    work, _ = _clone_with_unpushed_commit(tmp_path)
    other = tmp_path / 'other'
    subprocess.run(['git', 'clone', '-q', str(tmp_path / 'origin.git'), str(other)],
                   check=True, capture_output=True)
    _fixture_git(other, 'commit', '--allow-empty', '-qm', 'newer main')
    _fixture_git(other, 'push', '-q', 'origin', 'HEAD:main')
    _fixture_git(work, 'fetch', '-q', 'origin')
    stale_main = {'repo': str(work), 'run_kind': 'native-codex', 'base_ref': 'refs/heads/main'}
    assert o.native_placement(str(work), stale_main, tmp_path) is None
    unpushed = dict(stale_main, base_ref='refs/heads/lane/local')
    assert o.native_placement(str(work), unpushed, tmp_path)['staged'] is not None
    _fixture_git(work, 'branch', 'lane/at-origin', 'origin/main')
    at_origin = o.native_placement(str(work), dict(stale_main, base_ref='refs/heads/lane/at-origin'), tmp_path)
    assert at_origin['staged'] is None
    assert at_origin['sha'] == _fixture_git(work, 'rev-parse', 'origin/main')
    # A local tag is not known to be on origin, even at an origin commit.
    _fixture_git(work, 'tag', 'local-only', 'origin/main')
    tagged = o.native_placement(str(work), dict(stale_main, base_ref='refs/tags/local-only'), tmp_path)
    assert tagged['staged'] is None and tagged['sha'] == at_origin['sha']
    # A local main moved onto another origin branch is not what origin's main serves.
    _fixture_git(other, 'checkout', '-qb', 'side', 'HEAD~1')
    _fixture_git(other, 'commit', '--allow-empty', '-qm', 'side work')
    _fixture_git(other, 'push', '-q', 'origin', 'side')
    _fixture_git(work, 'fetch', '-q', 'origin')
    _fixture_git(work, 'branch', '-f', 'main', 'origin/side')
    moved = o.native_placement(str(work), stale_main, tmp_path)
    assert moved['staged'] is None
    assert moved['sha'] == _fixture_git(work, 'rev-parse', 'origin/side')


def test_a_run_from_the_worker_checkout_needs_its_head_at_the_card_commit(tmp_path, monkeypatch):
    worker = tmp_path / 'worker'
    work, _ = _clone_with_unpushed_commit(tmp_path, worker)
    _fixture_git(worker, 'fetch', '-q', 'origin')
    _fixture_git(worker, 'checkout', '-q', 'origin/main')
    stage = tmp_path / 'stage'
    stage.mkdir()
    calls = _worker_shell(monkeypatch, tmp_path, stage)
    host = dict(ssh='fixture', repo=str(worker), spawner_src='/fixture/src')
    with pytest.raises(o.RemoteRefusal, match='remote HEAD does not match the card commit'):
        o.remote_spawn('worker', host, {'repo': str(work)}, 'fixture', [], automatic=True)
    assert not any('plangraph.spawner.cli' in command for command in calls)
    _fixture_git(work, 'checkout', '-q', 'main')
    stage.mkdir()  # the refused launch removed its staging directory
    assert o.remote_spawn('worker', host, {'repo': str(work)}, 'fixture', [], automatic=True)['run_id'] == 'run-r'


def test_registered_worker_maps_a_worktree_to_its_public_checkout(tmp_path):
    repo = tmp_path / 'public-repo'
    _git_repo(repo)
    worktree = tmp_path / 'job' / 'tree'
    subprocess.run(['git', '-C', str(repo), 'worktree', 'add', '--detach', str(worktree)],
                   check=True, capture_output=True)
    host = dict(repo='/fixture/default', registry=True, public_repo_ids={'pg': str(repo)},
                repos={'pg': '/fixture/worker-checkout'})
    assert o.target_checkout(host, {'repo': str(worktree)}) == '/fixture/worker-checkout'
    both = {'repo': str(worktree), 'diff_ref': {'repo': str(repo)}}
    assert o.target_checkout(host, both) == '/fixture/worker-checkout'
    private = tmp_path / 'private-repo'
    _git_repo(private)
    with pytest.raises(o.RemoteRefusal, match='public repository checkout unavailable'):
        o.target_checkout(host, {'repo': str(private)})


def test_remote_placement_refuses_a_different_remote_head(tmp_path, monkeypatch):
    work, sha = _clone_with_unpushed_commit(tmp_path)
    spawned = []
    real_run = subprocess.run

    def run(argv, **kwargs):
        if argv[0] == 'git':
            return real_run(argv, **kwargs)
        if argv[0] == 'scp':
            return SimpleNamespace(returncode=0, stdout='')
        if argv[0] == 'ssh':
            command = argv[-1]
            if command == 'mktemp -d':
                return SimpleNamespace(returncode=0, stdout='/fixture-stage\n')
            if 'plangraph.spawner.cli' in command:
                spawned.append(command)
            elif 'rev-parse' in command:
                return SimpleNamespace(returncode=0, stdout='f' * 40 + '\n')
            return SimpleNamespace(returncode=0, stdout='')
        return SimpleNamespace(returncode=0, stdout='')

    monkeypatch.setattr(o.subprocess, 'run', run)
    host = dict(ssh='fixture', repo='/fixture/repo', spawner_src='/fixture/src')
    card = {'repo': str(work), 'run_kind': 'native-codex', 'base_ref': 'refs/heads/lane/local'}
    with pytest.raises(o.RemoteRefusal, match='remote HEAD does not match the card commit'):
        o.remote_spawn('worker', host, card, 'fixture', [], automatic=True)
    assert spawned == []


def test_record_host(tmp_path, monkeypatch):
    monkeypatch.setenv('PLANGRAPH_HOST_NAME', 'invented-local')
    service = o.cli.SpawnService(state=str(tmp_path))
    record = service.save_refusal(ValueError('invented refusal'), 'implement')
    assert record['host'] == 'invented-local'


@pytest.mark.parametrize('hosts,code', [({'invented': 'alias'}, 2), ([], 1), (None, 1)])
def test_malformed_host_config(inputs, monkeypatch, capsys, hosts, code):
    root, path, args = inputs
    path.write_text(json.dumps({'hosts': hosts, 'public_repos': [str(root)]}))
    monkeypatch.setattr(o, 'remote_spawn', lambda *a: pytest.fail('malformed host copied'))
    assert o.main(args) == code
    output = capsys.readouterr()
    if code == 2:
        assert 'refused:' in output.out and 'malformed readiness' in output.out
    else:
        assert 'input or resource check failed' in output.err


@pytest.mark.parametrize('key', ['local_run_cap', 'local_floor_mb'])
@pytest.mark.parametrize('value', ['4', 'invalid', None, [], {}])
def test_local_limits_coerce_or_default(inputs, monkeypatch, key, value):
    _, path, args = inputs
    path.write_text(json.dumps({key: value}))
    monkeypatch.setattr(o, 'local_resources', lambda state: (0, 6000))
    monkeypatch.setattr(o.cli, 'main', lambda argv: 3)
    assert o.main(args) == 3


@pytest.mark.parametrize('prompt', ['trailing\n', 'trailing\n\n', 'literal $(false) .\n', 'x' * (300 * 1024)],
                         ids=['newline', 'blank-line', 'shell-literal', '300KiB'])
def test_remote_prompt_bytes(tmp_path, monkeypatch, prompt):
    stage = tmp_path / 'stage with spaces'
    stage.mkdir()
    binary_dir = tmp_path / 'bin'
    binary_dir.mkdir()
    (binary_dir / 'git').symlink_to(shutil.which('git'))
    # The dry-run CLI answers its build-target probe from PATH; a stub keeps the
    # test off a release build or an installed pg-spawnd on the host.
    spawnd = binary_dir / 'pg-spawnd'
    spawnd.write_text(
        f'#!{sys.executable} -S\n'
        'import json, sys\n'
        "if sys.argv[1:3] == ['host', 'build-target']:\n"
        '    print(json.dumps(dict(schema=1, '
        f'primary={str(tmp_path / "cargo-target")!r}, skipped=[], mount=None, '
        'device=1, inode=1, samples=[], free_bytes=1 << 40, total_bytes=1 << 40)))\n'
        'else:\n'
        '    sys.exit(2)\n')
    spawnd.chmod(0o700)
    origin, repo = tmp_path / 'origin.git', tmp_path / 'repo'
    def git(cwd, *args):
        subprocess.run(['git', '-C', str(cwd), '-c', 'user.name=Test', '-c',
                        'user.email=test@example.invalid', '-c', 'commit.gpgsign=false', *args],
                       check=True, capture_output=True)
    git(tmp_path, 'init', '--bare', '-b', 'main', str(origin))
    git(tmp_path, 'clone', str(origin), str(repo))
    git(repo, 'commit', '--allow-empty', '-m', 'initial')
    git(repo, 'push', 'origin', 'HEAD:main')
    policy = tmp_path / 'route-policy.json'
    policy.write_text('{"banned_families": [], "off_families": [], "paused_harnesses": {}}')
    env = dict(PATH=str(binary_dir), HOME=str(tmp_path), AUTOOS_ROOT=str(tmp_path),
               XDG_STATE_HOME=str(tmp_path / 'state'), PLANGRAPH_OMNIROUTE_LEG_STATE='0',
               PLANGRAPH_ROUTE_POLICY=str(policy))
    from plangraph.spawner.prompt_input import compose
    sent = compose(prompt, 'review', 'agy', str(repo), 'agy-gemini-4-argon')  # before subprocess.run is faked
    real_run = subprocess.run
    source = o.Path(__file__).resolve().parents[1] / 'src'
    # A source-only interpreter cannot fall back to an ambient site installation.
    (binary_dir / 'python3').write_text(
        f'#!{sys.executable} -S\n'
        'import os, runpy, sys\n'
        f'assert sys.executable == {sys.executable!r}\n'
        f'assert os.environ["PYTHONPATH"] == {str(source)!r}\n'
        'import plangraph.spawner.overflow as module\n'
        f'assert module.__file__ == {str(source / "plangraph/spawner/overflow.py")!r}\n'
        'assert sys.argv[1:3] == ["-m", "plangraph.spawner.cli"]\n'
        'sys.argv = sys.argv[2:]\n'
        'runpy.run_module("plangraph.spawner.cli", run_name="__main__")\n')
    (binary_dir / 'python3').chmod(0o700)
    received = []
    def run(argv, **kwargs):
        if argv[0] == 'scp':
            (stage / 'card.json').write_bytes(o.Path(argv[2]).read_bytes())
            (stage / 'prompt.txt').write_bytes(o.Path(argv[3]).read_bytes())
        if argv[0] == 'ssh' and 'plangraph.spawner.cli' in argv[-1]:
            # Only SSH/SCP are faked: the unchanged shell runs the real CLI parser,
            # prompt-file reader, and dry-run launch path in an isolated environment.
            result = real_run(['/bin/sh', '-c', argv[-1]], capture_output=True, text=True,
                              env=env, timeout=30)
            assert result.returncode == 0, result.stderr
            received.append(json.loads('\n'.join(result.stdout.splitlines()[1:-1])))
            return result
        return SimpleNamespace(returncode=0, stdout=str(stage) if argv[-1] == 'mktemp -d' else '{}')
    monkeypatch.setattr(o.subprocess, 'run', run)
    host = dict(ssh='invented-alias', repo=str(repo), spawner_src=str(source))
    options = ['--role', 'review', '--leg', 'agy-gemini-4-hydrogen-medium', '--exclude-family', 'gpt',
               '--override-reason', 'hermetic prompt transport regression', '--dry-run', '--json']
    record = o.remote_spawn('invented', host, {'estimate_tokens': 1000}, prompt, options, automatic=True)
    assert received == [record]
    assert record['status'] == 'dry_run'
    assert record['prompt_sha256'] == hashlib.sha256(sent.encode('utf-8')).hexdigest()


@pytest.mark.parametrize('receipt', ['unreadable', '{}', '[]', '{"status":"running"}'])
@pytest.mark.parametrize('entry', ['main', 'admit'])
def test_acknowledged_unknown_never_retries(inputs, monkeypatch, capsys, receipt, entry):
    from plangraph.spawner import seat_spawn as admission
    from plangraph.spawner.service import SpawnService
    root, path, args = inputs
    host = dict(ssh='invented', repo='/invented', spawner_src='/invented/src')
    path.write_text(json.dumps({'public_repos': [str(root)], 'hosts': {'ash': host, 'birch': host}}))
    monkeypatch.setattr(o, 'ready_records', lambda config, role='implement': {'ash': healthy(), 'birch': healthy()})
    spawns = []
    def run(argv, **kwargs):
        stdout = '/invented-stage'
        if argv[0] == 'ssh' and 'plangraph.spawner.cli' in argv[-1]:
            spawns.append(argv)
            stdout = receipt if receipt == 'unreadable' else bracket(argv[-1], receipt)
        return SimpleNamespace(returncode=0, stdout=stdout)
    monkeypatch.setattr(o.subprocess, 'run', run)
    if entry == 'main':
        assert o.main(args) == 0
        record = json.loads(capsys.readouterr().out)
    else:
        service = SpawnService(state=str(root / 'state'))
        service.runner.default_cwd = str(root)
        monkeypatch.setattr(admission, 'resources', lambda service: (100, 4000))
        record = service.admit_spawn({}, card={})
        assert record in service.ps()['runs']
    assert record['status'] == 'unknown' and record['acknowledged_unknown']
    assert record['host'] == 'ash' and len(spawns) == 1


def test_wsl_host_gets_step_plans_on_stdin_and_never_a_shell(monkeypatch):
    calls = []
    def run(argv, **kwargs):
        plan = json.loads(kwargs['input']) if 'input' in kwargs else None
        calls.append((argv, plan, kwargs))
        stdout = '/invented-stage\n'
        receipt = plan and plan['steps'][0].get('receipt')
        if receipt:
            stdout = receipt['begin'] + '\n{"run_id":"run-r","status":"running"}\n\n' + receipt['end'] + '\n'
        return SimpleNamespace(returncode=0, stdout=stdout)
    monkeypatch.setattr(o.subprocess, 'run', run)
    host = dict(ssh='invented-alias', repo='/invented checkout', spawner_src='/invented source',
                env_file='/invented env', wsl_distro='Ubuntu', state_dir='/invented state')
    card = {'diff_ref': dict(repo='/local-invented', base='abc', head='def')}
    assert o.remote_spawn('ash', host, card, 'secret prompt', ['--leg', 'a; nope'], automatic=True)['status'] == 'running'
    assert all(argv[-1] == 'wsl.exe --distribution Ubuntu --exec pg-spawnd steps' and argv[0] == 'ssh'
               for argv, _, _ in calls)
    assert not any('sh' in argv and '-c' in argv for argv, _, _ in calls)
    plans = [plan for _, plan, _ in calls]
    assert plans[0]['steps'] == [{'argv': ['mktemp', '-d']}]
    written = [step['write_file'] for plan in plans[1:3] for step in plan['steps']]
    assert [w['path'] for w in written] == ['/invented-stage/card.json', '/invented-stage/prompt.txt']
    assert all(w['mode'] == 0o600 for w in written)
    prepare = plans[3]
    assert prepare['cwd'] == '/invented checkout'
    assert [step['ensure_commit']['sha'] for step in prepare['steps']] == ['abc', 'def']
    spawn = plans[4]
    assert spawn['cwd'] == '/invented checkout' and spawn['env_file'] == '/invented env'
    argv = spawn['steps'][0]['argv']
    assert argv[:3] == ['python3', '-m', 'plangraph.spawner.cli']
    assert 'a; nope' in argv and spawn['steps'][0]['env']['PYTHONPATH'] == '/invented source'
    cleanup = plans[5]
    assert cleanup['keep_going'] is True and cleanup['steps'][1]['argv'] == ['rmdir', '--', '/invented-stage']
    assert 'secret prompt' not in json.dumps(plans[3:])


def test_native_placement_refuses_recorded_sandbox_failure(monkeypatch, tmp_path):
    from types import SimpleNamespace
    from plangraph.spawner import host_ready, overflow, seat_spawn

    row = dict(ok=True, fresh=True, sandbox_ok=False,
               sandbox_error='bwrap: setting up uid map: Permission denied')
    monkeypatch.setattr(overflow, 'registry_caps', lambda: {})
    monkeypatch.setattr(overflow, 'placement_config', lambda *_: {'registry': True, 'hosts': {}})
    monkeypatch.setattr(overflow, 'placement_policy', lambda *_: ('worker', False))
    monkeypatch.setattr(overflow, 'local_limits', lambda *_: (2048, 3000))
    monkeypatch.setattr(overflow, 'repos_public', lambda *_: True)
    monkeypatch.setattr(overflow, 'read_readiness', lambda name: row)
    monkeypatch.setattr(seat_spawn, 'resources', lambda _: (0, 16000))
    monkeypatch.setattr(host_ready, 'local_disk_admission', lambda *_, **__: (None, None))
    result = seat_spawn.admit(SimpleNamespace(runner=SimpleNamespace()), {},
                              card={'repo': str(tmp_path), 'run_kind': 'native-codex'})
    assert result['status'] == 'refused'
    assert result['reason'].startswith('sandbox_unavailable:')
    assert row['sandbox_error'] in result['reason']
    assert 'AppArmor' in result['reason']


@pytest.mark.parametrize('native,run_root,target,fresh,reason', [
    (True, True, False, True, 'target_dir_unwritable'),
    (False, True, False, True, None),
    (False, False, True, True, 'run_root_unwritable'),
    (True, False, False, False, None),
])
def test_placed_run_respects_only_its_fresh_startup_capabilities(
        monkeypatch, tmp_path, native, run_root, target, fresh, reason):
    from plangraph.spawner import host_ready, overflow, seat_spawn

    monkeypatch.setenv('PLANGRAPH_PLACED_HOST', 'worker')
    monkeypatch.setattr(overflow, 'registry_caps', lambda: {})
    monkeypatch.setattr(overflow, 'placement_config', lambda *_: {'registry': True, 'hosts': {}})
    monkeypatch.setattr(overflow, 'placement_policy', lambda *_: ('worker', False))
    monkeypatch.setattr(overflow, 'local_limits', lambda *_: (2048, 3000))
    monkeypatch.setattr(overflow, 'worker_host_refusal', lambda *_: None)
    monkeypatch.setattr(overflow, 'read_readiness', lambda _: dict(
        ok=True, fresh=fresh, run_root_ok=run_root, target_dir_ok=target))
    monkeypatch.setattr(seat_spawn, 'resources', lambda _: (0, 16000))
    monkeypatch.setattr(host_ready, 'local_disk_admission', lambda *_, **__: (None, None))

    card = {'repo': str(tmp_path), **({'run_kind': 'native-codex'} if native else {})}
    result = seat_spawn.admit(SimpleNamespace(runner=SimpleNamespace()), {'role': 'review'}, card=card)
    if reason:
        assert result['status'] == 'refused'
        assert reason in result['reason']
    else:
        assert result is None


def test_remote_startup_capability_refuses_implement_but_not_review(monkeypatch, tmp_path):
    from plangraph.spawner import host_ready

    row = dict(ssh='invented-alias', ok=True, fresh=True, run_root_ok=True, target_dir_ok=False,
               live_runs=0, mem_available_mb=6000, role_mb=2048, floor_mb=3000)
    monkeypatch.setattr(o, 'registry_caps', lambda: {})
    monkeypatch.setattr(o, 'placement_config', lambda *_: {
        'registry': True, 'public_repos': [str(tmp_path)],
        'hosts': {'worker': {'ssh': 'invented-alias', 'registry': True, 'remote_placement': True}}})
    monkeypatch.setattr(o, 'placement_policy', lambda *_: ('local', False))
    monkeypatch.setattr(o, 'local_limits', lambda *_: (2048, 3000))
    monkeypatch.setattr(o, 'worker_host_refusal', lambda *_: None)
    monkeypatch.setattr(o, 'read_readiness', lambda _: dict(row))
    monkeypatch.setattr(o, 'ready_records', lambda config, role: {'worker': dict(row)})
    monkeypatch.setattr(o, 'repos_public', lambda *_: True)
    monkeypatch.setattr(host_ready, 'local_disk_admission',
                        lambda *_, **__: (None, 'disk_low: need 5 GB free to start'))
    monkeypatch.setattr(o, 'remote_spawn', lambda *a, **kw: {'status': 'running'})
    monkeypatch.setattr(seat_spawn, 'resources', lambda _: (0, 16000))

    card = {'repo': str(tmp_path)}
    refused = seat_spawn.admit(SimpleNamespace(runner=SimpleNamespace()), {'role': 'implement'}, card=card)
    assert refused['status'] == 'refused'
    assert 'target_dir_unwritable' in refused['reason']

    placed = seat_spawn.admit(SimpleNamespace(runner=SimpleNamespace()), {'role': 'review'}, card=card)
    assert placed['status'] == 'running'


def test_overflow_cli_refuses_remote_without_fresh_cargo_target(inputs, monkeypatch, capsys):
    root, path, args = inputs
    path.write_text(json.dumps({'public_repos': [str(root)],
                                'hosts': {'ash': {'ssh': 'invented-alias'}}}))
    monkeypatch.setattr(o, 'ready_records', lambda config, role: {
        'ash': healthy(run_root_ok=True, target_dir_ok=False)})
    monkeypatch.setattr(o, 'remote_spawn', lambda *a, **kw: pytest.fail('unwritable target launched'))
    assert o.main(args) == 2
    record = json.loads(capsys.readouterr().out)
    assert 'target_dir_unwritable' in record['error']


WIDE = {'sandbox': 'danger-full-access'}


@pytest.fixture
def sandbox_admission(tmp_path, monkeypatch):
    from plangraph.spawner.service import SpawnService

    service = SpawnService(state=tmp_path / 'state')
    service.runner.default_cwd = str(tmp_path)
    service._save, service.save_refusal = Mock(), Mock()
    remote = Mock(side_effect=AssertionError('remote placement reached'))
    monkeypatch.setattr(o, 'remote_spawn', remote)
    return service, remote


def _no_side_effects(monkeypatch):
    """Every resource, placement and binary lookup fails the test when reached."""
    from plangraph import fleet_snapshot
    def reached(*args, **kwargs):
        raise AssertionError('side effect before the sandbox refusal')
    for module, name in ((seat_spawn, 'resources'), (o, 'registry_caps'), (o, 'placement_config'),
                         (o, 'placement_policy'), (o, 'ready_records'),
                         (fleet_snapshot, '_projection_binary')):
        monkeypatch.setattr(module, name, reached)


def test_native_danger_full_access_refuses_before_placement_or_probe(sandbox_admission, tmp_path, monkeypatch):
    from plangraph.routing_errors import SpawnRefused
    _no_side_effects(monkeypatch)
    card = dict(run_kind='native-codex', repo=str(tmp_path), **WIDE)
    service, remote = sandbox_admission
    with pytest.raises(SpawnRefused, match='^sandbox_refused: danger-full-access'):
        asyncio.run(service.spawn(card=card, prompt='task', role='implement'))
    service.save_refusal.assert_called_once()
    remote.assert_not_called()


def test_direct_admission_danger_full_access_precedes_checks(sandbox_admission, tmp_path, monkeypatch):
    from plangraph.routing_errors import SpawnRefused
    service, remote = sandbox_admission
    _no_side_effects(monkeypatch)
    with pytest.raises(SpawnRefused, match='^sandbox_refused: danger-full-access'):
        service.admit_spawn({}, card=dict(WIDE))
    with pytest.raises(SpawnRefused, match='^sandbox_refused: danger-full-access'):
        service.admit_spawn({'dry_run': True}, card=dict(WIDE))
    with pytest.raises(SpawnRefused, match='^sandbox_refused: danger-full-access'):
        asyncio.run(o.native_spawn(service, dict(run_kind='native-codex', repo=str(tmp_path), **WIDE), {}))
    remote.assert_not_called()
    service._save.assert_not_called()


def test_remote_spawn_danger_full_access_refuses_before_staging(monkeypatch):
    from plangraph.routing_errors import SpawnRefused
    ssh = Mock(side_effect=AssertionError('ssh reached'))
    monkeypatch.setattr(o.subprocess, 'run', ssh)
    with pytest.raises(SpawnRefused, match='^sandbox_refused: danger-full-access'):
        o.remote_spawn('ash', {'ssh': 'ash'}, dict(WIDE), 'task', [])
    ssh.assert_not_called()


def test_explicit_leg_danger_full_access_refuses_before_forwarding(sandbox_admission, monkeypatch, capsys):
    from plangraph.planner.legs import DEFAULT_LEGS
    from plangraph.spawner import cli
    service, remote = sandbox_admission
    supervisor = Mock()
    monkeypatch.setattr(cli, '_start_supervisor', supervisor)
    monkeypatch.setattr(seat_spawn, 'resources', lambda service: (100, 1000))   # below the floor: forced overflow
    monkeypatch.setattr(cli, 'SpawnService', lambda **kw: service)
    leg = next(leg.id for leg in DEFAULT_LEGS if 'implement' in leg.roles)
    assert cli.main(['spawn', '--leg', leg, '--card', json.dumps(WIDE),
                     'Implement the requested change.']) == 2
    assert capsys.readouterr().err.startswith('sandbox_refused: danger-full-access')
    remote.assert_not_called()
    supervisor.assert_not_called()
    service._save.assert_not_called()
    service.save_refusal.assert_called_once()


def test_standalone_overflow_cli_danger_full_access_refuses_before_resources(tmp_path, monkeypatch, capsys):
    _no_side_effects(monkeypatch)
    monkeypatch.setattr(o, 'local_resources', Mock(side_effect=AssertionError('resources read')))
    card, prompt, state = tmp_path / 'card.json', tmp_path / 'prompt.txt', tmp_path / 'state'
    card.write_text(json.dumps(WIDE))
    prompt.write_text('task')
    assert o.main(['spawn', '--repo', str(tmp_path), '--card', str(card), '--prompt', str(prompt),
                          '--state', str(state)]) == 2
    assert capsys.readouterr().err.startswith('sandbox_refused: danger-full-access')
    saved = [json.loads(path.read_text()) for path in state.rglob('*.json')]
    assert [r['status'] for r in saved if r.get('refusal') == 'SpawnRefused'] == ['refused']


@pytest.mark.parametrize('case', ['clean', 'dirty', 'dirty-local', 'switch-closed', 'worker-refuses'])
def test_registered_implement_cwd_ships_exact_commit_from_controller(tmp_path, monkeypatch, case):
    from plangraph.routing_errors import SpawnRefused
    from plangraph.spawner import git_guard

    worker = tmp_path / 'worker'
    source, sha = _clone_with_unpushed_commit(tmp_path, worker)
    work = tmp_path / 'linked-work'
    _fixture_git(source, 'worktree', 'add', '--detach', str(work), sha)
    stage = tmp_path / 'stage'
    stage.mkdir()
    received = {}
    calls = _worker_shell(monkeypatch, tmp_path, stage, received)
    host = dict(ssh='fixture', repo=str(worker), spawner_src='/fixture/src', registry=True,
                remote_placement=case != 'switch-closed', repos={'demo': str(worker)})
    row = healthy(run_root_ok=True, target_dir_ok=True)
    config = dict(registry=True, hosts={'worker': host}, public_repos=[str(source)],
                  public_repo_ids={'demo': str(source)})
    monkeypatch.setattr(o, 'registry_caps', lambda: {})
    monkeypatch.setattr(o, 'placement_config', lambda *_: config)
    monkeypatch.setattr(o, 'placement_policy', lambda *_: ('controller', case != 'dirty-local'))
    monkeypatch.setattr(o, 'local_limits', lambda *_: (2048, 3000))
    monkeypatch.setattr(o, 'swap_used_pct', lambda: 0)  # the real swap of the test host must not decide placement
    monkeypatch.setattr(o, 'ready_records', lambda *_: {'worker': dict(row)})
    monkeypatch.setattr(o, 'worker_host_refusal', lambda *_: None)
    monkeypatch.setattr(seat_spawn, 'resources', lambda _: (0, 16000))
    service = SimpleNamespace(runner=SimpleNamespace())
    card = {'cwd': str(work)}
    options = {'role': 'implement', 'prompt': 'fixture'}
    if case == 'dirty':
        (work / 'untracked').touch()
        with pytest.raises(SpawnRefused, match='commit.*native-codex'):
            seat_spawn.admit(service, options, card=card)
        assert not calls
    elif case == 'dirty-local':
        # Nothing leaves the controller, so the edits stay where they are and the run starts there.
        (work / 'untracked').touch()
        assert seat_spawn.admit(service, options, card=card) is None
        assert not calls
    elif case in ('switch-closed', 'worker-refuses'):
        if case == 'worker-refuses':
            monkeypatch.setattr(o, 'remote_spawn', Mock(side_effect=o.RemoteRefusal('fixture transfer refused')))
        assert seat_spawn.admit(service, options, card=card) is None
        assert not calls
        reason = 'disabled for this worker' if case == 'switch-closed' else 'fixture transfer refused'
        assert reason in options['_placement']['reason']
    else:
        result = seat_spawn.admit(service, options, card=card)
        assert result['placement']['host'] == 'worker'
        forwarded = json.loads(received['card.json'])
        assert 'cwd' not in forwarded
        assert forwarded['repo'] == str(worker)
        assert 'placement.bundle' in received
        assert _fixture_git(worker, 'rev-parse', forwarded['base_ref'] + '^{commit}') == sha
        assert any('--run-worktree' in call for call in calls)
        monkeypatch.setenv('PLANGRAPH_PLACED_BASE', forwarded['base_ref'])
        local = SimpleNamespace(state=tmp_path / 'state', _save=Mock(), runner=SimpleNamespace())
        record = {'run_id': 'run-fixture', 'cwd': str(worker)}
        attempt = asyncio.run(git_guard.prepare_worktree(local, record, forwarded, True))
        assert attempt['cwd'] != str(worker)
        assert _fixture_git(attempt['cwd'], 'rev-parse', 'HEAD') == sha
        _fixture_git(attempt['cwd'], 'commit', '--allow-empty', '-qm', 'worker result')
        head = _fixture_git(attempt['cwd'], 'rev-parse', 'HEAD')
        from plangraph.spawner.remote_ps import native_result
        bundle = tmp_path / 'result.bundle'
        branch = record['run_worktree']['branch']
        packed = subprocess.run(['git', '-C', str(worker), 'bundle', 'create', '-', f'refs/heads/{branch}'],
                                check=True, capture_output=True)
        bundle.write_bytes(packed.stdout)
        _fixture_git(work, 'fetch', '--', str(bundle), head)
        assert _fixture_git(work, 'rev-parse', 'FETCH_HEAD') == head
        terminal = dict(record, run_id='run-r', host='worker', role='implement',
                        status='completed', ended=1, completion={'head_sha': head})

        def ssh_receiver(argv, **kwargs):
            assert 'result run-r' in argv[-1]
            return SimpleNamespace(stdout=bracket(argv[-1], json.dumps(terminal)))

        monkeypatch.setattr(o.subprocess, 'run', ssh_receiver)
        refreshed = native_result(result)
        assert refreshed['head_sha'] == head
        assert shlex.split(refreshed['fetch_cmd'])[-1] == head
