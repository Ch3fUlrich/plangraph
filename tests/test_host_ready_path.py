"""Hermetic CLI coverage: SSH and git are binaries on a temporary PATH."""
import json
import os
from pathlib import Path
import subprocess
import sys

import pytest


@pytest.mark.parametrize('mode', [
    'green', 'low_disk', 'missing', 'behind', 'unreachable', 'unreadable', 'unlisted', 'alias',
    'src_int', 'src_bool', 'spawner_int', 'spawner_bool', 'session_int', 'ps_shape',
    'no_ps', 'empty_ps', 'ps_bad_json', 'ps_unreadable',
])
def test_host_ready_stub_binaries(tmp_path, mode):
    binary = tmp_path / 'bin'
    binary.mkdir()
    ssh = binary / 'ssh'
    ssh.write_text('''#!/bin/sh
if [ "$MODE" = unreachable ]; then exit 255; fi
for arg do script="$arg"; done
case "$script" in
  *"echo src_missing"*)
    case "$script" in
      *deleted*) echo src_missing;;
      *) echo ok;;
    esac;;
  *meminfo*) echo 'MemAvailable: 8000000 kB';;
  *"df -Pk"*)
    if [ "$MODE" = low_disk ]; then echo 'fake 9000000 0 4194304 0% /';
    else echo 'fake 9000000 0 5242880 0% /'; fi;;
  git*) exec sh -c "$script";;
  *"doctor --json"*) echo '{"ok":true,"checks":[{"name":"keeper_whoami","status":"pass"}]}';;
  *"cli ps"*) echo '{"runs":[]}';;
esac
''')
    git = binary / 'git'
    git.write_text('''#!/bin/sh
case "$*" in
  *rev-list*)
    [ "$MODE" = unreadable ] && exit 1
    if [ "$MODE" = behind ]; then echo 3; else echo 0; fi;;
  *rev-parse*) echo aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa;;
esac
''')
    ssh.chmod(0o755)
    git.chmod(0o755)
    cfg = tmp_path / 'hosts.json'
    host = dict(ssh='host-a', repo='/repo', spawner_src='/source',
                run_cap=4, floor_mb=3000, session_unit='worker')
    hosts = {'host-a': host, 'host-b': dict(host, ssh='host-b')}
    if mode.startswith('spawner_'):
        host['spawner_src'] = 123 if mode == 'spawner_int' else True
    if mode == 'session_int':
        host['session_unit'] = 123
    cfg.write_text(json.dumps({'hosts': hosts}))
    ps = tmp_path / 'plangraph'
    ps.mkdir()
    (ps / 'hosts.json').write_text(json.dumps({'self': 'fixture', 'hosts': []}))
    ps_hosts = [dict(name=name, target=name, src='/source') for name in hosts]
    if mode == 'missing':
        ps_hosts[0]['src'] = '/deleted'
    elif mode == 'unlisted':
        ps_hosts.pop()
    elif mode == 'alias':
        ps_hosts[0]['target'] = 'host-a-alias'
    elif mode.startswith('src_'):
        ps_hosts[0]['src'] = 123 if mode == 'src_int' else True
    elif mode == 'empty_ps':
        ps_hosts = []
    if mode == 'ps_unreadable':
        (ps / 'ps-hosts.json').mkdir()
    elif mode == 'ps_bad_json':
        (ps / 'ps-hosts.json').write_text('{')
    elif mode != 'no_ps':
        (ps / 'ps-hosts.json').write_text(json.dumps(
            [] if mode == 'ps_shape' else {'hosts': ps_hosts}))
    env = dict(os.environ, HOME=str(tmp_path), XDG_CONFIG_HOME=str(tmp_path),
               PATH=str(binary) + os.pathsep + os.environ['PATH'], MODE=mode,
               PYTHONPATH=str(Path(__file__).resolve().parents[1] / 'src'))
    fixture_cli = (
        'import json, sys; from pathlib import Path; '
        'from plangraph.spawner import host_ready, overflow; '
        'overflow.placement_config = lambda registry: json.loads(Path(sys.argv[1]).read_text()); '
        'raise SystemExit(host_ready.main(["--json"]))'
    )
    result = subprocess.run([sys.executable, '-c', fixture_cli, str(cfg)],
                            env=env, capture_output=True, text=True, timeout=15)
    rows = json.loads(result.stdout)
    assert result.returncode == (mode != 'green')
    assert 'Traceback' not in result.stderr
    for row in rows:
        if not row['ok']:
            assert f"HOST-NOT-READY {row['host']} " in result.stderr
    if mode == 'green':
        assert all(r['ok'] and r['behind_main'] == 0 for r in rows)
        assert 'HOST-NOT-READY' not in result.stderr
    elif mode == 'low_disk':
        assert all(r['disk_free_gb'] == 4 and r['failures'] == ['disk: disk_low: free 4 GB'] for r in rows)
    elif mode == 'missing':
        assert 'HOST-NOT-READY host-a src_missing failed' in result.stderr
    elif mode == 'behind':
        assert 'HOST-NOT-READY host-a behind_main 3 behind' in result.stderr
        assert all(r['behind_main'] == 3 for r in rows)
    elif mode == 'unreadable':
        assert all(r['behind_main'] is None for r in rows)
        for row in rows:
            assert f"HOST-NOT-READY {row['host']} behind_main command_failed" in result.stderr
    elif mode == 'unlisted':
        assert rows[0]['ok'] and not rows[1]['ok'] and rows[1]['src_ok'] is False
        assert 'HOST-NOT-READY host-b src_config missing_ps_host' in result.stderr
    elif mode == 'alias':
        assert ("HOST-NOT-READY host-a src_config ps target='host-a-alias' and "
                "overflow ssh='host-a' must be the same string") in result.stderr
    elif mode in ('ps_shape', 'ps_bad_json', 'ps_unreadable'):
        assert all(not r['ok'] and r['src_ok'] is False for r in rows)
        assert result.stderr.splitlines() == [
            f"HOST-NOT-READY {row['host']} src_config unreadable" for row in rows]
        assert all(r['failures'] == ['src_config: unreadable'] for r in rows)
    elif mode in ('no_ps', 'empty_ps'):
        assert all(not r['ok'] and r['src_ok'] is False for r in rows)
        assert result.stderr.splitlines() == [
            f"HOST-NOT-READY {row['host']} src_config missing_ps_host" for row in rows]
        assert all(r['failures'] == ['src_config: missing_ps_host'] for r in rows)
    elif mode.startswith(('src_', 'spawner_')):
        assert 'HOST-NOT-READY host-a src_config ' in result.stderr
        assert rows[0]['src_ok'] is False and rows[1]['ok']
    elif mode == 'session_int':
        assert 'HOST-NOT-READY host-a config invalid_response_or_config' in result.stderr
        assert rows[1]['ok']
    else:
        assert 'HOST-NOT-READY host-a unreachable other_checks_unknown' in result.stderr
        assert all(r['behind_main'] is None and r['doctor_ok'] is None
                   and r['src_ok'] is None and r['spawner_session'] is None for r in rows)


@pytest.mark.skipif(sys.platform != 'linux', reason='Linux mount table')
def test_doctor_skips_9p_entries_without_probing_them(tmp_path, monkeypatch):
    import asyncio

    from plangraph import _loaded_identity
    from plangraph.spawner import doctor
    from plangraph.spawner import host_ready

    windows = tmp_path / 'windows drive'
    linux = tmp_path / 'bin'
    linux.mkdir()
    tool = linux / 'codex'
    tool.write_text('#!/bin/sh\nprintf "fixture codex\\n"\n')
    tool.chmod(0o755)
    windows_bin = windows / 'bin'
    windows_bin.mkdir(parents=True)
    windows_only = windows_bin / 'windows-only'
    windows_only.write_bytes(tool.read_bytes())
    windows_only.chmod(0o755)
    escaped = str(windows).replace(' ', r'\040')
    mount_reads = []
    original = Path.read_text

    def read_text(path, *args, **kwargs):
        if path == Path('/proc/mounts'):
            mount_reads.append(path)
            return f'fixture {escaped} 9p rw 0 0\n'
        return original(path, *args, **kwargs)

    monkeypatch.setattr(Path, 'read_text', read_text)
    # Scope the cache reset to this test so the fixture cannot affect other lookups.
    _loaded_identity.windows_tool_mounts.cache_clear()
    original_stat = os.stat

    def stat(path, *args, **kwargs):
        if not isinstance(path, int):
            assert not Path(os.fsdecode(path)).is_relative_to(windows)
        return original_stat(path, *args, **kwargs)

    monkeypatch.setattr(os, 'stat', stat)
    monkeypatch.setenv('PATH', os.pathsep.join([str(windows / 'bin'), str(linux)]))
    try:
        assert asyncio.run(doctor.harness('codex')) == (doctor.DoctorStatus.PASS, 'fixture codex')
        assert host_ready.harness_path(os.environ) == str(linux)
        assert asyncio.run(doctor.harness('windows-only')) == (
            doctor.DoctorStatus.SKIP, 'not on Linux PATH (drvfs/9p entries excluded)')
        assert len(mount_reads) == 1
    finally:
        _loaded_identity.windows_tool_mounts.cache_clear()
