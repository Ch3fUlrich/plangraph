"""D-3605/D-3649: the claude child gets an ALLOWLISTED environment (hermetic).

Every assertion here is on variable NAMES.  A failing assert must never print the child env, because
the failure lands in public CI logs: values only ever appear as booleans (``home_ok``), and
``test_failure_message_carries_names_only`` pins the helper that builds the message.
"""
from __future__ import annotations

import asyncio
import os
import sys
from dataclasses import replace
from unittest.mock import Mock

import pytest

from plangraph.planner.legs import DEFAULT_LEGS
from plangraph.planner.routing import plan_spawn
from plangraph.routing_support import resolver
from plangraph.spawner import claude_env, host_ready
from plangraph.spawner.runner import SpawnerRunner

from registry_route_util import CARD, live_policy  # noqa: F401
from test_cargo_data_drive_target import isolated_cargo_lease_target  # noqa: F401

#: The policy restated literally.  Widening claude_env.CLAUDE_ENV_ALLOW has to change this list too.
POLICY = (
    'APPDATA', 'CARGO_BUILD_BUILD_DIR', 'CARGO_HOME', 'CARGO_TARGET_DIR', 'CARGO_INCREMENTAL', 'CLAUDE_CODE_SHELL',
    'CLAUDE_CONFIG_DIR', 'COMSPEC', 'HOME', 'HOMEDRIVE', 'HOMEPATH', 'HTTPS_PROXY', 'HTTP_PROXY',
    'LANG', 'LANGUAGE', 'LOCALAPPDATA', 'LOGNAME', 'NODE_EXTRA_CA_CERTS', 'NO_PROXY',
    'NPM_CONFIG_CACHE', 'PATH', 'PATHEXT', 'PIP_CACHE_DIR', 'PROGRAMDATA', 'PWD',
    'RUSTC_WRAPPER', 'SCCACHE_CACHE_SIZE', 'SCCACHE_DIR', 'SHELL', 'SSL_CERT_DIR', 'SSL_CERT_FILE',
    'SYSTEMDRIVE', 'SYSTEMROOT', 'TEMP', 'TERM', 'TMP', 'TMPDIR', 'TZ', 'USER', 'USERNAME',
    'USERPROFILE', 'UV_CACHE_DIR', 'WINDIR',
)
PREFIXES = ('LC_', 'XDG_')

#: Names that must never reach the claude child: provider switches, session and refresh tokens, cloud and
#: forge credentials, the host's database DSN and gateway keys, plus a lower-case spelling.
UNLISTED = (
    'ANTHROPIC_API_KEY', 'ANTHROPIC_AUTH_TOKEN', 'ANTHROPIC_BASE_URL', 'ANTHROPIC_MODEL', 'anthropic_api_key',
    'Anthropic_Auth_Token', 'CLAUDE_CODE_OAUTH_TOKEN', 'CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR',
    'CLAUDE_CODE_OAUTH_REFRESH_TOKEN', 'CLAUDE_CODE_USE_BEDROCK', 'CLAUDE_CODE_USE_VERTEX',
    'CLAUDE_CODE_USE_FOUNDRY', 'CLAUDE_CODE_USE_MANTLE', 'CLAUDE_CODE_USE_ANTHROPIC_AWS',
    'CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD', 'CLAUDE_CODE_USE_GATEWAY', 'CLAUDE_CODE_SKIP_BEDROCK_AUTH',
    'CLAUDE_CODE_SKIP_VERTEX_AUTH', 'CLAUDE_CODE_SKIP_FOUNDRY_AUTH', 'CLAUDE_CODE_SKIP_MANTLE_AUTH',
    'CLAUDE_CODE_GATEWAY_TOKEN', 'CLAUDE_CODE_API_BASE_URL', 'CLAUDE_CODE_MESSAGING_TOKEN',
    'CLAUDE_CODE_SESSION_ACCESS_TOKEN', 'CLAUDE_CODE_SESSIONS_ACCESS_TOKEN', 'claude_code_use_mantle',
    'AWS_ACCESS_KEY_ID', 'AWS_SECRET_ACCESS_KEY', 'AWS_SESSION_TOKEN', 'AWS_PROFILE', 'AWS_BEARER_TOKEN_BEDROCK',
    'GOOGLE_APPLICATION_CREDENTIALS', 'OPENAI_API_KEY', 'OPENROUTER_API_KEY', 'GEMINI_API_KEY', 'GITHUB_TOKEN',
    'GH_TOKEN', 'NPM_TOKEN', 'HF_TOKEN', 'PG_DSN', 'PGPASSWORD', 'DATABASE_URL', 'AUTOOS_OMNIROUTE_KEY',
    'SSH_AUTH_SOCK', 'OMNIROUTE_BASE_URL', 'PLANGRAPH_GATEWAY_URL', 'PLANGRAPH_GATEWAY_LOG_TOKEN',
    'OPENCODE_CONFIG_CONTENT', 'NODE_OPTIONS', 'LD_PRELOAD', 'PYTHONPATH', 'MY_SERVICE_SECRET', 'x_unrelated',
)


def policy_allows(name):
    key = name.upper()
    return name.isascii() and (key in POLICY or key.startswith(PREFIXES))


def check_env(env):
    """Assert the child env holds allowlisted NAMES only; the message carries names, never values."""
    stray = sorted(name for name in env if not policy_allows(name))
    assert not stray, 'names outside the allowlist reached the claude child: ' + ', '.join(stray)


def fake_binary(directory, name):
    directory.mkdir(exist_ok=True)
    path = directory / name
    path.write_text('#!/bin/sh\nexit 0\n')
    path.chmod(0o755)
    return directory


def test_allowlist_is_pinned():
    assert sorted(claude_env.CLAUDE_ENV_ALLOW) == sorted(POLICY)
    assert claude_env.CLAUDE_ENV_ALLOW_PREFIXES == PREFIXES


def test_filter_drops_every_unlisted_name_in_any_case():
    kept = {'HOME': '/h', 'Path': '/bin', 'https_proxy': 'p', 'No_Proxy': 'q', 'LC_ALL': 'C', 'xdg_data_home': '/d',
            'CLAUDE_CONFIG_DIR': '/cfg', 'PWD': '/w', 'SystemRoot': 'r'}
    out = claude_env.claude_child_env({**dict.fromkeys(UNLISTED, 'v'), **kept})
    assert sorted(out) == sorted(kept)
    values_kept = all(out[name] == value for name, value in kept.items())
    assert values_kept


def test_lookalike_and_non_ascii_names_are_dropped():
    odd = {'ſystemroot': 'v', 'HOMEı': 'v', 'PATH ': 'v', ' PATH': 'v', 'XDG': 'v', 'LC': 'v', '': 'v'}
    assert sorted(claude_env.claude_child_env(odd)) == []


def test_failure_message_carries_names_only():
    sentinel = 'sentinel-value-0042'
    with pytest.raises(AssertionError) as caught:
        check_env({'HOME': '/h-value', 'SOME_UNLISTED_NAME': sentinel})
    text = str(caught.value)
    assert 'SOME_UNLISTED_NAME' in text
    assert sentinel not in text and '/h-value' not in text


def drive_spawn(monkeypatch, tmp_path, *, extra_env=None, path_dirs=(), system_path=True, role='review'):
    """Run SpawnerRunner.spawn for the claude harness up to the exec boundary; return (env passed, job)."""
    for name in UNLISTED:
        monkeypatch.setenv(name, 'v')
    monkeypatch.setenv('HOME', '/h')
    monkeypatch.setenv('PATH', os.pathsep.join([*map(str, path_dirs), *(['/bin', '/usr/bin'] if system_path else [])]))
    monkeypatch.setenv('CLAUDE_CONFIG_DIR', '/cfg')
    monkeypatch.setenv('XDG_CONFIG_HOME', '/xdg')
    monkeypatch.setenv('LC_ALL', 'C')
    monkeypatch.setenv('https_proxy', 'p')
    monkeypatch.delenv('PLANGRAPH_SPAWN_RUN_TIMEOUT', raising=False)
    seen = {}

    class Stop(Exception):
        pass

    async def factory(exe, *args, **kw):
        seen['env'] = dict(kw['env'])
        raise Stop

    runner = SpawnerRunner(default_cwd=str(tmp_path), process_factory=factory)
    job = None
    try:
        job = asyncio.run(runner.spawn('review this', 'claude-haiku-5-5', role=role, client='claude',
                                       cwd=str(tmp_path), extra_env=extra_env))
    except Stop:
        pass
    return seen.get('env'), job


@pytest.mark.parametrize('role', ['review', 'implement'])
def test_cargo_target_and_shared_lease_at_spawn(monkeypatch, tmp_path, role):
    shared, leased = (str(tmp_path / name) for name in ('shared', 'leased'))
    monkeypatch.setenv('PLANGRAPH_CARGO_TARGET_DIR', shared)
    monkeypatch.setenv('CARGO_BUILD_BUILD_DIR', str(tmp_path / 'ambient'))
    shared_lease = Mock()
    cargo_lease = Mock(return_value=shared_lease)
    monkeypatch.setattr('plangraph.spawner.host_ready.cargo_lease', cargo_lease)
    env, _ = drive_spawn(monkeypatch, tmp_path, role=role,
                         path_dirs=[fake_binary(tmp_path / 'bin', 'claude')],
                         extra_env={'CARGO_TARGET_DIR': leased})
    if role == 'review':
        cargo_lease.assert_not_called()
        assert env['CARGO_TARGET_DIR'] == leased
        assert env.get('CARGO_BUILD_BUILD_DIR') == leased
    else:
        cargo_lease.assert_called_once_with()
        shared_lease.close.assert_called_once_with()
        assert env['CARGO_TARGET_DIR'] == shared
        assert env.get('CARGO_BUILD_BUILD_DIR') == shared   # the ambient value never wins over the admitted target


@pytest.mark.parametrize('render_target', [True, False], ids=['rendered-target', 'configured-target'])
def test_writer_cargo_lease_lasts_until_verified_exit(monkeypatch, tmp_path, render_target):
    from plangraph.spawner.host_ready import cargo_lease
    from test_leg_probe_w1 import _child_runner

    if not render_target:
        def without_target(env, *, pin_configured, target=None):
            return {key: value for key, value in env.items() if key != 'CARGO_TARGET_DIR'}
        monkeypatch.setattr(host_ready, 'cargo_child_env', without_target)
    runner = _child_runner(tmp_path, monkeypatch, 'import time; time.sleep(60)', 'claude')

    async def exercise():
        job = await runner.spawn('test task', 'claude-haiku-5-5', role='implement',
                                 client='claude', cwd=str(tmp_path))
        child = runner._processes[job.job_id]
        assert child.returncode is None
        with pytest.raises(OSError):
            cargo_lease(exclusive=True)
        await runner.cancel(job.job_id)
        assert child.returncode is not None and not job.survivors
        with cargo_lease(exclusive=True):
            pass

    asyncio.run(exercise())


def test_native_writer_keeps_local_lease_failure(monkeypatch, tmp_path):
    from unittest.mock import AsyncMock
    from plangraph.spawner import host_ready, overflow
    from plangraph.spawner.service import SpawnService

    monkeypatch.setattr('plangraph.fleet_snapshot._projection_binary', lambda: 'pg-spawnd')
    monkeypatch.setattr(overflow, 'lane_admit', lambda service, card, prompt: card)
    monkeypatch.setattr(overflow, 'native_writer_profile', lambda *args: {'writer_places': 1})
    tools = AsyncMock(returncode=0)
    tools.communicate.return_value = (b'{"tool_path":"fixture","resolved_tools":{},"sandbox_ok":true}', b'')
    factory = AsyncMock(side_effect=[tools])
    monkeypatch.setattr(asyncio, 'create_subprocess_exec', factory)
    service = SpawnService(state=tmp_path / 'state')
    card = dict(run_kind='native-codex', repo=str(tmp_path), item='project:item')
    lease = host_ready.cargo_lease
    with lease(exclusive=True):
        monkeypatch.setattr(host_ready, 'cargo_lease', lambda: lease(wait=0.025))
        reply = asyncio.run(overflow.native_spawn(service, card, dict(prompt='test task')))
    record = service.result(reply['run_id'])
    assert (record['status'], record['exit_code'], record['reason']) == ('failed', 6, 'cargo_lease_timeout')
    assert record['local_fault']['contention_observed'] is True
    assert record['item_key'] == 'project:item'
    assert factory.await_count == 1  # Only the sandbox capability check reached exec.


def test_an_idle_native_run_supervisor_holds_no_cargo_lease_and_a_trim_then_runs(monkeypatch, tmp_path):
    from unittest.mock import AsyncMock
    from plangraph.spawner import overflow
    from plangraph.spawner.service import SpawnService

    monkeypatch.setattr('plangraph.fleet_snapshot._projection_binary', lambda: 'pg-spawnd')
    monkeypatch.setattr(overflow, 'lane_admit', lambda service, card, prompt: card)
    monkeypatch.setattr(overflow, 'native_writer_profile', lambda *args: {'writer_places': 1})
    refill = Mock()
    monkeypatch.setattr(host_ready, 'refill_writer_host', refill)
    tools = AsyncMock(returncode=0)
    tools.communicate.return_value = (b'{"tool_path":"fixture","resolved_tools":{},"sandbox_ok":true}', b'')

    async def exercise():
        writer_done = asyncio.Event()
        writer = AsyncMock(returncode=0, pid=os.getpid())

        async def communicate():
            await writer_done.wait()   # the native writer between cargo steps
            return b'', b''
        writer.communicate.side_effect = communicate
        monkeypatch.setattr(asyncio, 'create_subprocess_exec', AsyncMock(side_effect=[tools, writer]))
        monkeypatch.setattr('plangraph.spawner.proc_kill.root_identity', lambda pid: None)
        service = SpawnService(state=tmp_path / 'state')
        card = dict(run_kind='native-codex', repo=str(tmp_path), item='project:item')
        reply = await overflow.native_spawn(service, card, dict(prompt='test task', wait_seconds=0.01))
        assert service.tasks[reply['run_id']].done() is False
        with host_ready.cargo_lease(exclusive=True, wait=0):   # what a post-run trim takes
            pass
        service._save(dict(reply, status='completed', ended=overflow.time.time()))
        writer_done.set()
        await service.tasks[reply['run_id']]
        refill.assert_called_once_with()

    asyncio.run(exercise())


def test_a_cargo_cap_refusal_names_the_pid_holding_the_lease(monkeypatch, tmp_path):
    target = host_ready.shared_cargo_target()
    target.mkdir(parents=True)
    monkeypatch.setenv('PLANGRAPH_CARGO_TARGET_CAP_GB', '1')
    monkeypatch.setattr(host_ready, 'disk_free_gb', lambda path: 100)
    monkeypatch.setattr(host_ready, 'cargo_target_size_gb', lambda path: 3.0)
    with host_ready.cargo_lease():
        reason = host_ready.running_disk_refusal(str(tmp_path))
    assert reason.startswith('cargo_target_cap: measured 3.00 GB')
    if sys.platform.startswith('linux'):
        assert reason.endswith(f'; lease held by pid {os.getpid()}'), reason


@pytest.mark.parametrize('cache_mode', ['configured', 'blank-discovered', 'blank-unavailable'])
def test_spawn_path_child_env_is_exactly_the_allowlist(monkeypatch, tmp_path, cache_mode):
    monkeypatch.setenv('RUSTC_WRAPPER', 'sccache')
    monkeypatch.setenv('SCCACHE_CACHE_SIZE', '12G')
    cache = str(tmp_path / 'sccache') if cache_mode == 'configured' else ''
    monkeypatch.setenv('SCCACHE_DIR', cache)
    monkeypatch.delenv('PLANGRAPH_SCCACHE', raising=False)
    which = host_ready.shutil.which

    def find_binary(name, *args, **kwargs):
        if os.path.basename(name) == 'sccache':
            return str(tmp_path / 'bin' / 'sccache') if cache_mode == 'blank-discovered' else None
        return which(name, *args, **kwargs)

    monkeypatch.setattr(host_ready.shutil, 'which', find_binary)
    env, _ = drive_spawn(monkeypatch, tmp_path, path_dirs=[fake_binary(tmp_path / 'bin', 'claude')],
                         extra_env={'SMUGGLED_BY_CALLER': 'v', 'XDG_DATA_HOME': '/d'})
    assert env is not None
    check_env(env)
    configured_cache_reaches_child = env.get('RUSTC_WRAPPER') == 'sccache' and env.get('SCCACHE_CACHE_SIZE') == '12G'
    assert configured_cache_reaches_child
    expected = {name for name in os.environ if policy_allows(name)} | {'PWD', 'XDG_DATA_HOME', 'CARGO_TARGET_DIR', 'CARGO_BUILD_BUILD_DIR', 'CARGO_INCREMENTAL'}
    if cache_mode == 'blank-unavailable':
        expected.remove('SCCACHE_DIR')
    elif cache_mode == 'blank-discovered':
        cache_ok = env.get('SCCACHE_DIR') == str(host_ready.Path.home() / '.cache/plangraph/sccache')
        assert cache_ok
    else:
        cache_ok = env.get('SCCACHE_DIR') == cache
        assert cache_ok
    if sys.platform != 'win32':  # the runner pins the agent shell even when the parent has none
        expected.add('CLAUDE_CODE_SHELL')
        assert env['CLAUDE_CODE_SHELL'] == '/bin/bash'
    assert set(env) == expected, 'allowlisted name mismatch: ' + ', '.join(sorted(set(env) ^ expected))
    home_ok, cfg_ok = env.get('HOME') == '/h', env.get('CLAUDE_CONFIG_DIR') == '/cfg'
    pwd_ok, xdg_ok = env.get('PWD') == str(tmp_path), env.get('XDG_DATA_HOME') == '/d'
    assert home_ok and cfg_ok and pwd_ok and xdg_ok


def test_writer_identity_reaches_the_claude_writer(monkeypatch, tmp_path):
    """The no-change check and the Writer attribution need the run's own git identity in the child."""
    identity = {'GIT_AUTHOR_NAME': 'w', 'GIT_AUTHOR_EMAIL': 'run-x@writer.plangraph.invalid',
                'GIT_COMMITTER_NAME': 'w', 'GIT_COMMITTER_EMAIL': 'run-x@writer.plangraph.invalid'}
    env, _ = drive_spawn(monkeypatch, tmp_path, role='implement', path_dirs=[fake_binary(tmp_path / 'bin', 'claude')],
                         extra_env=dict(identity, SMUGGLED_BY_CALLER='v'))
    assert env is not None
    identity_ok = all(env.get(name) == value for name, value in identity.items())
    assert identity_ok
    check_env({name: value for name, value in env.items() if name not in identity})


def test_missing_claude_binary_is_a_harness_missing_skip_not_an_exec_failure(monkeypatch, tmp_path):
    empty = tmp_path / 'empty'
    empty.mkdir()
    env, job = drive_spawn(monkeypatch, tmp_path, path_dirs=[empty], system_path=False)   # no claude: the factory must never run
    launched = env is not None   # a bool: a failing assert must not print the env
    assert not launched, 'the claude binary was launched on a host without it'
    assert job.status == 'failed' and job.stderr == 'harness_missing: claude'


def test_host_skip_reason_names_a_missing_claude_binary(monkeypatch, tmp_path):
    row = dict(model='claude-haiku-5-5', harness='claude')
    empty = tmp_path / 'empty'
    empty.mkdir()
    monkeypatch.setenv('PATH', str(empty))
    assert resolver.host_skip_reason(row) == 'harness_missing: claude'
    monkeypatch.setenv('PATH', str(fake_binary(tmp_path / 'bin', 'claude')))
    assert resolver.host_skip_reason(row) is None
    assert resolver.host_skip_reason(row, env={'PATH': str(empty)}) == 'harness_missing: claude'   # the child's PATH decides
    assert resolver.host_skip_reason(row, env={'PATH': ''}) == 'harness_missing: claude'   # empty is the child's PATH, not the host's
    monkeypatch.setattr(os, 'defpath', str(empty))   # hermetic: a host claude in /usr/bin must not decide
    assert resolver.host_skip_reason(row, env={'PATH': None}) == 'harness_missing: claude'   # removed: exec searches os.defpath
    assert resolver.host_skip_reason(row, env={'OTHER': '1'}) is None   # no PATH key: the host PATH is inherited


def test_launch_plan_skips_the_haiku_leg_on_a_host_without_claude(monkeypatch, tmp_path):
    plan = plan_spawn(dict(CARD, paths=['src/auth/session.rs']), role='review', writer_families=('mimo',),
                      leg_reader=lambda model, **kw: {'state': 'available', 'evidence': None},
                      installed=lambda name: name not in ('agy', 'codex'))
    # A credential review can take the subscription fallback when Codex and Antigravity are absent.
    only = replace(plan, legs=tuple(l for l in plan.legs if l.id == 'claude-sonnet-5-5-high'))
    assert [l.harness for l in only.legs] == ['claude']
    monkeypatch.setenv('PATH', str(tmp_path))
    launch = resolver.plan_for_launch(only)
    assert launch.legs == ()
    assert [s['reason'] for s in launch.skipped if s['leg'] == 'claude-sonnet-5-5-high'] == ['harness_missing: claude']
    monkeypatch.setenv('PATH', str(fake_binary(tmp_path / 'bin', 'claude')))
    assert [l.id for l in resolver.plan_for_launch(only).legs] == ['claude-sonnet-5-5-high']
    from plangraph.planner.legs import spawnable_legs
    assert any(l.id == 'claude-sonnet-5-5-high' for l in spawnable_legs())
