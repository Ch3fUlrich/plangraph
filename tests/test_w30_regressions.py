import asyncio
from dataclasses import replace

from plangraph.planner.legs import DEFAULT_LEGS
from plangraph.planner.routing import SpawnPlan
from plangraph.spawner import resolver
from plangraph.spawner.runner import spawn_service

import json
import os
import pytest


@pytest.mark.parametrize('explicit', [False, True])
def test_real_binary_unavailable_and_secret(tmp_path, monkeypatch, caplog, explicit):
    from plangraph.spawner.runner import SpawnerRunner
    first = replace(DEFAULT_LEGS[0], harness='opencode', model='omniroute/cx-gpt-6.2-sol', disabled=None)
    second = replace(first, id='second', model='opencode-go/deepseek-v4.1-flash')
    binary = tmp_path / 'opencode'
    binary.write_text('#!/bin/sh\ncase "$*" in *cx-gpt*) echo "Error: Model unavailable: x $MY_GATEWAY_TOKEN" >&2; exit 1;; esac\necho success\n')
    binary.chmod(0o755)
    monkeypatch.setenv('PATH', str(tmp_path) + os.pathsep + os.environ['PATH'])
    monkeypatch.setenv('PLANGRAPH_PROVIDERS_FILE', str(tmp_path / 'providers.json'))
    monkeypatch.setenv('MY_GATEWAY_TOKEN', 'opaque-test-SECRET123')
    (tmp_path / 'providers.json').write_text(json.dumps({'providers': {'omniroute': {'env': ['MY_GATEWAY_TOKEN']}}}))
    service = spawn_service(state=tmp_path / 'state', runner=SpawnerRunner(default_cwd=str(tmp_path)))
    monkeypatch.setattr(service, '_route', lambda *a, **kw: SpawnPlan((first, second), (), 'test', (), ()))
    async def continuation(*a):
        pass
    monkeypatch.setattr(service, '_continue_writer', continuation)
    result = asyncio.run(service.spawn(card={'estimate_tokens': 100}, prompt='x',
                                       wait_seconds=None, no_fallthrough=explicit))
    assert result['status'] == ('failed' if explicit else 'completed')
    assert len(result['attempts']) == 2
    assert len([a for a in result['attempts'] if a['status'] != 'skipped']) == (1 if explicit else 2)
    if explicit:
        assert result['attempts'][1]['skip_reason'] == 'run_terminated_before_leg'
    assert 'opaque-test-SECRET123' not in service._path(result['run_id']).read_text() + caplog.text
    assert service.runner._child_envs == {}


def test_dry_run_never_probes(tmp_path, monkeypatch):
    calls = []
    monkeypatch.setattr(resolver, 'served_models', lambda config: calls.append(config) or frozenset())
    service = spawn_service(state=tmp_path)
    result = asyncio.run(service.spawn(card={'estimate_tokens': 100}, prompt='x', dry_run=True))
    assert result['status'] == 'dry_run'
    assert calls == []


def test_free_zen_legs_are_exactly_the_disabled_set():
    free = {l.id: l.disabled for l in DEFAULT_LEGS if l.model.startswith('opencode/')}
    reason = 'D-6310: opencode/glm-5.3-flash-free not served by opencode models (use opencode-go/glm-5.3-flash); never remove (D-3828)'
    assert free == {'opencode-deepseek-v4.1-flash-free': None,
                    'opencode-glm-5.3-flash-free': reason,
                    'opencode-flint-40b-free': None,
                    'opencode-big-pickle': None}


@pytest.mark.parametrize('leg_id', ['opencode-glm-5.3-flash-free'])
def test_explicit_disabled_zen_leg_refused(tmp_path, leg_id):
    leg = next(l for l in DEFAULT_LEGS if l.id == leg_id)  # D-3828: disabled, never removed
    from plangraph.planner.routing import SpawnRefused
    service = spawn_service(state=tmp_path)
    assert leg.disabled
    with pytest.raises(SpawnRefused, match='leg disabled: .*D-6310'):
        asyncio.run(service.spawn(card={'estimate_tokens': 100}, prompt='x',
            leg=leg.id, override_reason='disabled leg must not launch', dry_run=True))
    assert not service.runner.jobs
    assert not (tmp_path / 'spawn-overrides.jsonl').exists()


def test_real_launch_plan_skips_unserved(monkeypatch):
    # Pin a present (empty) providers file so the reason does not depend on host config.
    from plangraph.routing_support import opencode_overlay
    monkeypatch.setattr(opencode_overlay, '_load_root_providers', lambda: ({}, None))
    first = replace(DEFAULT_LEGS[0], harness='opencode', model='test/absent')
    second = replace(first, id='second', model='test/present')
    plan = SpawnPlan((first, second), (), 'test', (), ())
    filtered = resolver.plan_for_launch(plan, probe=lambda env: {'test/present'})
    assert filtered.legs == (second,)
    assert filtered.skipped[0]['skip_reason'] == 'not_served_on_host: test/absent'


def test_explicit_leg_unavailable_one_attempt(tmp_path, monkeypatch):
    from plangraph.spawner.runner import SpawnerRunner
    leg = next(l for l in DEFAULT_LEGS if l.id == 'cx-gpt-6.2-sol-medium')
    binary = tmp_path / 'opencode'
    # Admission and version probes do not count as launch attempts.
    binary.write_text('#!/bin/sh\n'
        'case "$1" in\n'
        f'  models) echo "{leg.model}"; exit 0;;\n'
        '  --version) echo fixture-version; exit 0;;\nesac\n'
        f'echo launched >> "{tmp_path / "launches"}"\n'
        'echo "Model unavailable: fixture" >&2\nexit 1\n')
    binary.chmod(0o755)
    monkeypatch.setenv('PATH', str(tmp_path) + os.pathsep + os.environ['PATH'])
    monkeypatch.setenv('PLANGRAPH_PROVIDERS_FILE', str(tmp_path / 'providers.json'))
    (tmp_path / 'providers.json').write_text('{"providers":{}}')
    monkeypatch.setattr(resolver, 'host_skip_reason', lambda *a, **kw: None)
    service = spawn_service(state=tmp_path, runner=SpawnerRunner(default_cwd=str(tmp_path)))
    service.client_probe = lambda harness: harness == 'opencode'
    result = asyncio.run(service.spawn(card={'estimate_tokens': 100}, prompt='x',
        leg=leg.id, override_reason='W30 unavailable model regression', wait_seconds=None,
        no_fallthrough=True))   # --leg-only: the strict pin keeps one attempt; a plain pin falls through
    assert result['status'] == 'failed'
    assert len(result['attempts']) == 1
    assert 'Model unavailable: fixture' in result['stderr_tail']
    assert (tmp_path / 'launches').read_text().splitlines() == ['launched']


def test_agy_does_not_receive_overlay(tmp_path, monkeypatch):
    from plangraph.spawner.runner import SpawnerRunner
    binary = tmp_path / 'agy'
    binary.write_text('#!/bin/sh\nif [ -n "$OPENCODE_CONFIG_CONTENT" ]; then echo overlay-leaked; exit 1; fi\necho \'{"event":"result","result":{"status":"SUCCESS","response":"clean"}}\'\n')
    binary.chmod(0o755)
    monkeypatch.setenv('PATH', str(tmp_path) + os.pathsep + os.environ['PATH'])
    monkeypatch.delenv('OPENCODE_CONFIG_CONTENT', raising=False)
    monkeypatch.setenv('PLANGRAPH_PROVIDERS_FILE', str(tmp_path / 'providers.json'))
    (tmp_path / 'providers.json').write_text('{"providers":{"fixture":{}}}')
    async def run():
        runner = SpawnerRunner(default_cwd=str(tmp_path))
        job = await runner.spawn('x', 'gemini-4-hydrogen-medium', client='agy')
        await runner._tasks[job.job_id]
        return job
    job = asyncio.run(run())
    assert job.exit_code == 0
    assert 'clean' in job.stdout
