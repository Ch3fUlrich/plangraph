"""Hermetic artifact transport checks; no harness or network."""
import os
from pathlib import Path
import subprocess
import runpy
import shutil

import pytest

from _split_ci_environment import python_test_env


# A loaded runner can spend more than 20 seconds starting PowerShell alone.
POWERSHELL_TIMEOUT_SECONDS = 90


@pytest.fixture
def store(tmp_path, monkeypatch):
    remote = tmp_path / 'remote.git'
    subprocess.run(['git', 'init', '--bare', str(remote)], check=True, capture_output=True)
    monkeypatch.setenv('PLANGRAPH_ARTIFACT_REMOTE', str(remote))
    def run(*args, code=0):
        result = invoke(*args)
        assert result.returncode == code, result.stderr
        assert b'document-sentinel' not in result.stdout + result.stderr
        return result.stdout.decode().strip()
    run('init', '--confirm-private')
    return tmp_path, remote, run


def invoke(*args):
    python, env = python_test_env()
    return subprocess.run([python, '-m', 'plangraph.fleet_artifact', *map(str, args)],
                          capture_output=True, env=env)


@pytest.mark.parametrize('data', [b'document-sentinel\r\nnext\r\n', b'\xff\xfe\n', b'document-sentinel', b'', b'\0\r\n\x80', 'multilingual: é漢字\n'.encode()])
def test_roundtrip(store, data):
    root, remote, run = store
    source = root / 'brief'
    source.write_bytes(data)
    pointer = run('put', source, '--item', 'plan:ONE')
    assert pointer.startswith('ARTIFACT brief sha256:') and '\n' not in pointer
    before = subprocess.check_output(['git', '--git-dir', str(remote), 'show-ref'])
    assert run('put', source, '--item', 'plan:ONE') == pointer
    assert subprocess.check_output(['git', '--git-dir', str(remote), 'show-ref']) == before
    run('get', pointer, '--out', root / 'out')
    assert (root / 'out/brief').read_bytes() == data
    run('get', pointer.split(' ref=')[1].split()[0], '--out', root / 'out')
    (root / 'out/brief').write_bytes(b'other')
    run('get', pointer, '--out', root / 'out', code=5)
    assert (root / 'out/brief').read_bytes() == b'other'
    for bad in (pointer[:30], pointer.replace('bytes=', 'bytes=9'),
                pointer.replace('lines=', 'lines=9'), pointer.replace('ARTIFACT brief', 'ARTIFACT other'),
                pointer.replace('sha256:', 'sha256:f', 1)):
        run('get', bad, '--out', root / 'bad', code=4)
        assert not (root / 'bad').exists()
    source.write_bytes(data + b'new')
    run('put', source)
    after = subprocess.check_output(['git', '--git-dir', str(remote), 'show-ref'])
    assert len(after.splitlines()) == len(before.splitlines()) + 1
    assert all(line in after.splitlines() for line in before.splitlines())


def test_failures(store, monkeypatch):
    root, remote, run = store
    source = root / 'brief'
    source.write_bytes(b'document-sentinel')
    run('init', code=2)
    run('put', source, '--name', '../x', code=2)
    source.write_bytes(b'x' * (5 * 1024 * 1024 + 1))
    run('put', source, code=6)
    source.write_text('safe\n' + 'gh' + 'p_' + 'examplevalue')
    stderr = invoke('put', source).stderr
    assert b'lines 2' in stderr
    assert b'ghp_examplevalue' not in stderr
    run('put', source, code=7)
    monkeypatch.delenv('PLANGRAPH_ARTIFACT_REMOTE')
    run('put', source, code=2)
    monkeypatch.setenv('PLANGRAPH_ARTIFACT_REMOTE', 'https://user:password@example.invalid/repo')
    run('put', source, code=2)
    monkeypatch.setenv('PLANGRAPH_ARTIFACT_REMOTE', str(root / 'absent'))
    run('put', source, code=3)
    subprocess.run(['git', '--git-dir', str(remote), 'update-ref', '-d', 'refs/heads/artifact-store'], check=True)
    monkeypatch.setenv('PLANGRAPH_ARTIFACT_REMOTE', str(remote))
    run('put', source, code=2)
    assert subprocess.run(['git', '--git-dir', str(remote), 'show-ref'], capture_output=True).stdout == b''


def test_shared_shapes(monkeypatch):
    from plangraph import fleet_artifact
    shared = runpy.run_path('tools/hooks/redact_common.py')['_SHAPES']
    calls = []
    def load(path):
        calls.append(Path(path).resolve())
        return {'_SHAPES': shared}
    monkeypatch.setattr(runpy, 'run_path', load)
    namespace = dict(__file__=fleet_artifact.__file__, __name__='shape_test')
    exec(compile(Path(fleet_artifact.__file__).read_text(), fleet_artifact.__file__, 'exec'),
         namespace)
    assert calls == [Path('tools/hooks/redact_common.py').resolve()]
    assert namespace['_SHAPES'] is shared


@pytest.mark.parametrize('separator', [b'\x0b', b'\x0c', b'\x1c', b'\x1d', b'\x1e', b'\x85'])
def test_secret_line_boundaries(store, separator):
    root, remote, run = store
    source = root / 'brief'
    data = b'a' + separator + b'ghp_' + b'A' * 20
    source.write_bytes(data)
    before = subprocess.check_output(['git', '--git-dir', str(remote), 'show-ref'])
    p = invoke('put', source)
    assert p.returncode == 7 and p.stdout == b''
    assert p.stderr == b'fleet-artifact: secret shape on lines 1\n'
    assert data.count(b'\n') == 0
    assert subprocess.check_output(['git', '--git-dir', str(remote), 'show-ref']) == before


def test_shims():
    # Undo only the approved native dispatch delta before comparing the Python launchers.
    posix_dispatch = (
        '# fleet-msg forwards the delivery commands to the native CLI.\n'
        'case "${1-}" in\n'
        '  ack|status|unanswered)\n'
        '    exec "${PLANGRAPH_BIN:-plangraph}" fleet-msg "$@"\n'
        '    ;;\n'
        'esac\n'
    )
    powershell_dispatch = (
        '# fleet-msg forwards the delivery commands to the native CLI.\n'
        "if ($args.Count -gt 0 -and $args[0] -cin @('ack', 'status', 'unanswered')) {\n"
        "  $native = if ($env:PLANGRAPH_BIN) { $env:PLANGRAPH_BIN } else { 'plangraph' }\n"
        '  if (-not (Get-Command -Name $native -ErrorAction SilentlyContinue)) {\n'
        "    [Console]::Error.WriteLine('fleet-msg: native plangraph executable not found')\n"
        '    exit 127\n'
        '  }\n'
        '  & $native fleet-msg @args\n'
        '  exit $LASTEXITCODE\n'
        '}\n'
    )
    cmd_dispatch = (
        "sys.exit(subprocess.call([os.environ.get('PLANGRAPH_BIN') or 'plangraph','fleet-msg']+a[1:]))"
        " if a[1:2] in (['ack'],['status'],['unanswered']) else "
    )
    for suffix, changes in {
        '': ((posix_dispatch,
              '# fleet-msg: thin POSIX shim for the Python bus client; forwards every argument.\n', 1),),
        '.cmd': (('rem fleet-msg: forwards Windows arguments to the matching client.\n',
                  'rem fleet-msg: thin Windows shim for the Python bus client.\n', 1),
                 ('import os,runpy,subprocess,sys;', 'import os,runpy,sys;', 2),
                 (cmd_dispatch, '', 2)),
        '.ps1': ((powershell_dispatch,
                  '# fleet-msg: thin Windows shim for the Python bus client.\n', 1),),
    }.items():
        launcher = Path('tools/fleet-msg' + suffix).read_text(encoding='utf-8')
        for native, shared, count in changes:
            assert launcher.count(native) == count
            launcher = launcher.replace(native, shared)
        artifact = Path('tools/fleet-artifact' + suffix).read_text(encoding='utf-8')
        assert artifact == launcher.replace('plangraph.fleet_bus.client', 'plangraph.fleet_artifact')


@pytest.mark.parametrize('verb', ['ack', 'status', 'unanswered'])
def test_powershell_shim_refuses_missing_native_cli(tmp_path, verb):
    """Require the native-only PowerShell verbs to fail clearly without a CLI."""
    shell = shutil.which('pwsh') or (shutil.which('powershell') if os.name == 'nt' else None)
    if shell is None:
        pytest.skip('PowerShell is unavailable')
    shim = Path(__file__).resolve().parents[1] / 'tools' / 'fleet-msg.ps1'
    env = {**os.environ, 'PLANGRAPH_BIN': str(tmp_path / 'unavailable-native.exe')}
    result = subprocess.run([shell, '-NoProfile', '-NonInteractive', '-File', str(shim), verb],
                            capture_output=True, text=True, env=env, timeout=POWERSHELL_TIMEOUT_SECONDS)
    assert result.returncode == 127, result.stderr
    assert 'native plangraph executable not found' in result.stderr


def test_powershell_shim_allows_loaded_runner_startup(tmp_path, monkeypatch):
    """Exercise the PowerShell test with a simulated slow shell startup."""
    monkeypatch.setattr(shutil, 'which', lambda executable: executable)

    def finish_after_startup(args, *, timeout, **kwargs):
        assert args[0] == 'pwsh'
        if timeout < 60:
            raise subprocess.TimeoutExpired(args, timeout)
        return subprocess.CompletedProcess(args, 127, '', 'native plangraph executable not found')

    monkeypatch.setattr(subprocess, 'run', finish_after_startup)
    test_powershell_shim_refuses_missing_native_cli(tmp_path, 'ack')


@pytest.mark.skipif(os.name != 'posix', reason='POSIX shim execution requires a POSIX shell')
@pytest.mark.parametrize(('wrapper', 'args', 'code', 'message'), [
    ('fleet-msg', ('ack', '42'), 23, None),
    ('fleet-msg', ('status', '42', '--to', 'literal spaces ; & | $text'), 23, None),
    ('fleet-msg', ('unanswered', '--older-than', '600'), 23, None),
    ('fleet-msg', ('send', '--help'), 0, 'usage: fleet-msg send'),
    ('fleet-msg', ('read', '--help'), 0, 'usage: fleet-msg read'),
    ('fleet-artifact', ('--help',), 0, '{init,put,get}'),
    ('fleet-artifact', ('ack', '42'), 2, "invalid choice: 'ack'"),
])
def test_posix_shims_dispatch_without_shadowing(tmp_path, wrapper, args, code, message):
    # A native CLI stub records argv without contacting any service.
    native = tmp_path / 'native stub'
    native.write_text('#!/bin/sh\nprintf "%s\\n" "$@"\nexit 23\n', encoding='utf-8')
    native.chmod(0o755)
    shadow = tmp_path / 'plangraph'
    shadow.mkdir()
    (shadow / '__init__.py').write_text('raise RuntimeError("cwd package was loaded")\n',
                                       encoding='utf-8')
    _, env = python_test_env()
    env.pop('PYTHONPATH', None)
    env.pop('PYTHONSAFEPATH', None)
    env['PLANGRAPH_BIN'] = str(native)
    shim = Path(__file__).resolve().parents[1] / 'tools' / wrapper
    result = subprocess.run([str(shim), *args], cwd=tmp_path, env=env,
                            capture_output=True, text=True, timeout=20)
    assert result.returncode == code, result.stderr
    if message is None:
        assert result.stdout.splitlines() == ['fleet-msg', *args]
    else:
        assert message in result.stdout + result.stderr


@pytest.mark.parametrize('kind', ['tamper', 'two', '../x', 'a/b'])
def test_hostile_tree(store, kind):
    root, remote, run = store
    source = root / 'brief'
    source.write_bytes(b'document-sentinel')
    pointer = run('put', source)
    ref = 'refs/heads/' + pointer.split(' ref=')[1]
    def git(*args, data=None):
        return subprocess.check_output(['git', '--git-dir', str(remote), *args], input=data)
    blob = git('hash-object', '-w', '--stdin', data=b'changed').strip()
    name = kind if '/' in kind else 'brief'
    # Raw tree objects permit names that normal porcelain would reject.
    tree_data = b'100644 ' + name.encode() + b'\0' + bytes.fromhex(blob.decode())
    if kind == 'two':
        tree_data += b'100644 extra\0' + bytes.fromhex(blob.decode())
    tree = git('hash-object', '--literally', '-w', '-t', 'tree', '--stdin', data=tree_data).strip()
    env = dict(os.environ, GIT_AUTHOR_NAME='test', GIT_COMMITTER_NAME='test',
               GIT_AUTHOR_EMAIL='test@artifact.invalid', GIT_COMMITTER_EMAIL='test@artifact.invalid')
    commit = subprocess.check_output(['git', '--git-dir', str(remote), 'commit-tree', tree.decode()], input=b'test\n', env=env).strip()
    git('update-ref', ref, commit.decode())
    before = git('show-ref')
    run('put', source, code=4)
    assert git('show-ref') == before
    run('get', pointer, '--out', root / 'out', code=4)
    assert not (root / 'out').exists()
