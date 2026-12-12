"""W1: leg state visibility, probe robustness, and quota-line detection.

Pins the spawner-stall-watchdog fixes: down/limited rows visible to
account/combo readers, two consecutive probe failures before down, failed
probes never fresh evidence, git/gpg/hooks probe infra isolated from leg
failures, timeout mid-spawn cancels the child, single-flight probes per leg,
probe writes through the store the planner reads, and error-shaped/anchored
stderr quota detection.
"""
import asyncio
import os
import sqlite3
import subprocess
import sys
import time
from types import SimpleNamespace

import pytest

from plangraph.routing_support import leg_state
from plangraph.routing_support.leg_state import LegStateStore
from test_cargo_data_drive_target import isolated_cargo_lease_target  # noqa: F401

@pytest.fixture(autouse=True)
def no_head_trailer_lookup(monkeypatch):
    """These cards name placeholder repositories: the head Writer trailer lookup is not under test."""
    monkeypatch.setattr("plangraph.planner.seats.head_writer_families", lambda card: [])


def _leg():
    return SimpleNamespace(model='agy/model', harness='agy')


def test_probe_rows_visible_to_account_combo_readers(tmp_path):
    store = LegStateStore(tmp_path / 'legs.sqlite')
    store.record_probe_fail('agy/model', 'timeout', 'leg-probe', now=100, down_s=60)
    store.record_probe_fail('agy/model', 'timeout', 'leg-probe', now=101, down_s=60)
    state = store.leg_status('agy/model', now=102, account='acct', combo='cmb')
    assert state['state'] == 'down'
    assert state['evidence']['body_excerpt'] == 'timeout'
    store.record_harness_limit('agy/model', 'error: usage limit reached', 'spawner:harness', now=200)
    assert store.leg_status('agy/model', now=201, account='acct', combo='cmb')['state'] == 'limited'
    # Explicitly scoped evidence stays scoped (omitted dimensions are no wildcards).
    store.record_probe_fail('agy/other', 'timeout', 'leg-probe', now=300, down_s=60,
                            account='acct', combo='cmb')
    assert store.leg_status('agy/other', now=301, account='acct', combo='cmb')['state'] == 'reprobe'
    assert store.leg_status('agy/other', now=301, account='acct', combo='other')['state'] == 'ok'


def test_two_consecutive_probe_failures_before_down(tmp_path):
    store = LegStateStore(tmp_path / 'legs.sqlite')
    store.record_probe_fail('agy/m', 'timeout', 'leg-probe', now=100, down_s=60)
    assert store.leg_status('agy/m', now=101)['state'] == 'reprobe'
    store.record_probe_fail('agy/m', 'timeout', 'leg-probe', now=102, down_s=60)
    assert store.leg_status('agy/m', now=103)['state'] == 'down'
    assert store.leg_status('agy/m', now=200)['state'] == 'reprobe'
    store.record_probe_pass('agy/m', 'leg-probe', now=201)
    store.record_probe_fail('agy/m', 'timeout', 'leg-probe', now=202, down_s=60)
    assert store.leg_status('agy/m', now=203)['state'] == 'reprobe'


def test_failed_probe_is_not_fresh_evidence(tmp_path):
    store = LegStateStore(tmp_path / 'legs.sqlite')
    store.record_probe_fail('agy/m', 'timeout', 'leg-probe', now=100, down_s=60)
    assert store.last_probe_ts('agy/m') is None
    store.record_probe_pass('agy/m', 'leg-probe', now=121)
    assert store.last_probe_ts('agy/m') == 121


def test_leg_down_s_env_is_validated(tmp_path, monkeypatch):
    store = LegStateStore(tmp_path / 'legs.sqlite')
    for bad in ('abc', 'nan', '-5', 'inf'):
        monkeypatch.setenv('PLANGRAPH_LEG_DOWN_S', bad)
        store.record_probe_fail('agy/' + bad, 'timeout', 'leg-probe', now=100)
        state = store.leg_status('agy/' + bad, now=101)
        assert state['evidence']['reset_at'] == 1900


def test_probe_writes_through_the_reader_store(tmp_path, monkeypatch):
    """Exercise probe booking with a simulated timeout after dispatch."""
    from plangraph.spawner import leg_probe
    from plangraph.spawner.host_ready_source import CARGO_BUILD
    from plangraph.spawner.probe_cleanup import gate_dispatch

    class Runner:
        async def spawn(self, **kwargs):
            gate_dispatch(enter=True)
            return SimpleNamespace(job_id='fixture', status='running', exit_code=None)

        async def cancel(self, job_id):
            assert job_id == 'fixture'

    async def timeout_after_dispatch(runner, job, deadline):
        assert job.job_id == 'fixture'
        raise asyncio.TimeoutError

    monkeypatch.setattr(leg_probe, '_await_completion', timeout_after_dispatch)
    monkeypatch.setattr(leg_probe, 'resolve_harness_client', lambda harness: ('/fixture/agy', 'fixture'))

    async def probe():
        token = CARGO_BUILD.set({'primary': str(tmp_path / 'target')})
        try:
            return await leg_probe.probe(Runner(), SimpleNamespace(model=model, harness='agy'),
                                         timeout_s=60, store=store)
        finally:
            CARGO_BUILD.reset(token)

    store = LegStateStore(tmp_path / 'legs.sqlite')
    model = 'gemini-4-hydrogen-medium'
    result = asyncio.run(probe())
    assert result['ok'] is False
    assert result['reason'] == 'timeout' and not result['infra']
    assert store.leg_status('agy/' + model)['state'] == 'reprobe'
    assert leg_state.leg_status('agy/' + model)['state'] == 'ok'


def test_harness_limit_stderr_is_error_shaped_or_anchored():
    from plangraph.spawner.env_redact import harness_limit_line
    assert harness_limit_line(1, '', 'Error: usage limit reached') == 'Error: usage limit reached'
    assert harness_limit_line(1, '', 'usage limit reached') == 'usage limit reached'
    assert harness_limit_line(1, '', 'HTTP 429: too many requests') == 'HTTP 429: too many requests'
    # Mid-line mentions in tracebacks / logs / prose are not quota evidence.
    assert harness_limit_line(1, '', 'the rate limit parser raised') is None
    assert harness_limit_line(1, '', 'tests are green; quota reached marker in docs') is None
    assert harness_limit_line(1, '',
        'Traceback (most recent call last):\n  File "x.py", line 3, in retry\n'
        '    raise after rate limits reset\nDone') is None
    assert harness_limit_line(1, '', 'a run of tests mentioning resets in the docs') is None


def test_harness_limit_omniroute_reset_after_line():
    """D-3685: OmniRoute's quota line ends in '(reset after 3h 12m 5s)' and must
    mark the leg; prose stays out (error-shaped or start-anchored only)."""
    from plangraph.spawner.env_redact import harness_limit_line
    line = 'Error: [codex/zz-model] quota threshold (reset after 3h 12m 5s)'
    assert harness_limit_line(1, '', '\x1b[1m' + line + '\x1b[0m') == line
    assert harness_limit_line(0, '', line) is None
    assert harness_limit_line(1, '', 'backoff (reset after 5 s of uptime)') is None
    # The "(reset after N)" suffix alone is no quota evidence: prose that merely
    # starts with it never marks, while an error-shaped line still does.
    assert harness_limit_line(1, '', '(reset after 5s) still running') is None
    assert harness_limit_line(1, '', 'Error: model busy (reset after 5s)') == \
        'Error: model busy (reset after 5s)'
    assert harness_limit_line(1, '', 'Error: the model exhausted their quota') == \
        'Error: the model exhausted their quota'


def test_probe_isolates_git_config_and_hooks(tmp_path, monkeypatch):
    from plangraph.spawner import leg_probe
    from plangraph.spawner.runner import SpawnerRunner

    caller = tmp_path / 'caller'
    caller.mkdir()
    env = leg_probe.probe_env()
    subprocess.run(['git', 'init', '-q'], cwd=caller, env=env, check=True)
    subprocess.run(['git', '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                    'commit', '-qm', 'initial', '--allow-empty'], cwd=caller, env=env, check=True)
    monkeypatch.chdir(caller)
    hostile = tmp_path / 'hostile.gitconfig'
    hooks = tmp_path / 'hostile-hooks'
    hooks.mkdir()
    failing = hooks / 'pre-commit'
    failing.write_text('#!/bin/sh\nexit 1\n')
    failing.chmod(0o755)
    hostile.write_text('[commit]\n\tgpgsign = true\n[core]\n\thooksPath = ' + str(hooks) + '\n')
    monkeypatch.setenv('GIT_CONFIG_GLOBAL', str(hostile))
    monkeypatch.setenv('GIT_CONFIG_NOSYSTEM', '1')

    async def factory(*args, **kwargs):
        code = ("from pathlib import Path; import json, subprocess; Path('ok.txt').write_text('ok'); "
                "subprocess.run(['git', 'add', 'ok.txt'], check=True); "
                "subprocess.run(['git', 'commit', '-m', 'probe'], check=True); "
                "print(json.dumps({'event': 'result', 'result': {'status': 'SUCCESS', 'response': 'ok'}}))")
        return await asyncio.create_subprocess_exec(sys.executable, '-c', code, **kwargs)

    runner = SpawnerRunner(process_factory=factory)
    # a model the runner's catalog accepts: the probe must reach the child commit
    leg = SimpleNamespace(model='gemini-4-hydrogen-medium', harness='agy')
    result = asyncio.run(leg_probe.probe(runner, leg, timeout_s=20))
    assert result['ok'] is True, result
    assert result['infra'] is False and result['reason'] == ''


def test_probe_infra_failure_is_not_a_leg_failure(tmp_path, monkeypatch):
    from plangraph.spawner import leg_probe

    def broken(*args, **kwargs):
        raise subprocess.CalledProcessError(128, args[0])

    monkeypatch.setattr(subprocess, 'check_output', broken)
    store = LegStateStore(tmp_path / 'legs.sqlite')
    result = asyncio.run(leg_probe.probe(None, _leg(), timeout_s=5, store=store))
    assert result['ok'] is False
    assert result['infra'] is True
    assert store.leg_status('agy/model')['state'] == 'ok'


def test_before_launch_infra_does_not_skip_dispatch(monkeypatch):
    from plangraph.spawner import leg_probe
    monkeypatch.setenv('PLANGRAPH_LEG_PROBE_TTL_S', '1800')

    async def fake(runner, leg, **kwargs):
        return dict(ok=False, infra=True, reason='probe infra: git', seconds=0)

    monkeypatch.setattr(leg_probe, 'probe', fake)
    assert asyncio.run(leg_probe.before_launch(None, _leg(), 'implement', False)) is None


def test_probe_waits_for_unregistered_session(tmp_path):
    from plangraph.spawner import leg_probe

    class Runner:
        _tasks = {}
        jobs = {}
        cancelled = []

        async def spawn(self, **kwargs):
            code = ("from pathlib import Path; import subprocess, time; time.sleep(0.3); "
                    "Path('ok.txt').write_text('ok'); "
                    "subprocess.run(['git', 'add', 'ok.txt'], check=True); "
                    "subprocess.run(['git', '-c', 'commit.gpgsign=false', 'commit', '-m', 'probe'], check=True)")
            proc = await asyncio.create_subprocess_exec(sys.executable, '-c', code, cwd=kwargs['cwd'])
            job = SimpleNamespace(job_id='unregistered', status='running', exit_code=None)
            self.jobs[job.job_id] = job

            async def finish():
                await proc.wait()
                job.status, job.exit_code = 'completed', 0
            asyncio.ensure_future(finish())
            return job

        async def cancel(self, job_id):
            self.cancelled.append(job_id)

    runner = Runner()
    result = asyncio.run(leg_probe.probe(runner, _leg(), timeout_s=10))
    assert result['ok'] is True, result


def test_timeout_mid_spawn_still_cancels_child(tmp_path, monkeypatch):
    from plangraph.spawner import leg_probe
    runner = _child_runner(tmp_path, monkeypatch, 'import time; time.sleep(60)', 'claude')
    factory = runner.process_factory
    children = []

    async def slow_factory(*args, **kwargs):
        await asyncio.sleep(0.5)
        children.append(await factory(*args, **kwargs))
        return children[-1]

    runner.process_factory = slow_factory
    leg = SimpleNamespace(model='claude-haiku-5-5', harness='claude')
    store = LegStateStore(tmp_path / 'legs.sqlite')
    result = asyncio.run(leg_probe.probe(runner, leg, timeout_s=0.25, role='review', store=store))
    assert result['ok'] is False
    assert result['reason'] == 'timeout'
    assert result['infra'] is False
    child, = children
    job, = runner.jobs.values()
    assert child.returncode is not None and job.status == 'cancelled'
    assert _events(store) == [(503, 'review-liveness-probe')]


def test_probe_shared_lease_timeout_does_not_book(tmp_path, monkeypatch, build_probe_argv):
    from test_leg_probe_budget import exercise_local_probe
    exercise_local_probe(tmp_path, monkeypatch, code='cargo_lease_timeout', seed=False,
                         build_probe_argv=build_probe_argv)


def test_probe_outer_wait_for_before_dispatch_does_not_book(tmp_path, monkeypatch, build_probe_argv):
    from test_leg_probe_budget import exercise_local_probe
    exercise_local_probe(tmp_path, monkeypatch, code='probe_pre_dispatch_timeout', isolated=True, seed=False,
                         build_probe_argv=build_probe_argv)


def test_probe_is_single_flight_per_leg(monkeypatch):
    from plangraph.spawner import leg_probe
    monkeypatch.setenv('PLANGRAPH_LEG_PROBE_TTL_S', '1800')
    calls = []

    async def fake(runner, leg, **kwargs):
        calls.append(1)
        await asyncio.sleep(0.15)
        leg_probe.leg_state.record_probe_pass('agy/model', 'leg-probe')
        return dict(ok=True, reason='', seconds=0)

    monkeypatch.setattr(leg_probe, 'probe', fake)

    async def run():
        return await asyncio.gather(
            *(leg_probe.before_launch(None, _leg(), 'implement', False) for _ in range(3)))

    assert asyncio.run(run()) == [None, None, None]
    assert len(calls) == 1


def test_single_flight_reuses_fresh_failure(monkeypatch):
    from plangraph.spawner import leg_probe
    monkeypatch.setenv('PLANGRAPH_LEG_PROBE_TTL_S', '1800')
    calls = []

    async def fake(runner, leg, **kwargs):
        calls.append(1)
        await asyncio.sleep(0.15)
        leg_probe.leg_state.record_probe_fail('agy/model', 'timeout', 'leg-probe')
        return dict(ok=False, reason='timeout', seconds=0)

    monkeypatch.setattr(leg_probe, 'probe', fake)

    async def run():
        return await asyncio.gather(
            *(leg_probe.before_launch(None, _leg(), 'implement', False) for _ in range(3)))

    assert asyncio.run(run()) == ['down: timeout'] * 3
    assert len(calls) == 1


def test_before_launch_skips_a_limited_leg(tmp_path, monkeypatch):
    """D-3685: before_launch consults leg_status before any freshness or probe
    logic: a leg booked limited is skipped -- every role, TTL 0 included, a
    newer failed probe included -- with no probe, spawn, or probe row, and is
    probed again once the booked reset has passed."""
    from plangraph.spawner import leg_probe

    now = [1000.0]
    monkeypatch.setattr(time, 'time', lambda: now[0])
    store = LegStateStore(tmp_path / 'legs.sqlite')
    runner = SimpleNamespace(leg_reader=store)
    calls = []

    async def fake(probe_runner, leg, **kwargs):
        calls.append(1)
        return dict(ok=True, reason='', seconds=0, infra=False)

    monkeypatch.setattr(leg_probe, 'probe', fake)
    store.record_harness_limit('agy/model', 'error: quota threshold (reset after 3h 12m 5s)',
                               'test', now=now[0])
    # A newer failed probe never hides the future limit (the booked reset wins).
    store.record_probe_fail('agy/model', 'timeout', 'leg-probe', now=1010, down_s=60)

    def events():
        return sqlite3.connect(str(store.path)).execute(
            'SELECT count(*) FROM leg_events').fetchone()[0]

    for ttl in ('0', '1800'):
        monkeypatch.setenv('PLANGRAPH_LEG_PROBE_TTL_S', ttl)
        for role in ('implement', 'review', 'fix'):
            assert asyncio.run(leg_probe.before_launch(runner, _leg(), role, False)) == \
                'limited until 1970-01-01T03:28:45+00:00'
            assert asyncio.run(leg_probe.before_launch(runner, _leg(), role, True)) is None
    assert calls == [] and events() == 2  # 0 probes, 0 spawns, 0 writes

    monkeypatch.setenv('PLANGRAPH_LEG_PROBE_TTL_S', '1800')
    now[0] = 1000 + 11525 + 1  # past the booked reset: re-probe and launch
    assert asyncio.run(leg_probe.before_launch(runner, _leg(), 'implement', False)) is None
    assert len(calls) == 1


def test_probe_many_selection_errors():
    from plangraph.routing_errors import ParameterRefused
    from plangraph.spawner.leg_probe import probe_many
    with pytest.raises(ParameterRefused) as nothing:
        asyncio.run(probe_many(None, (), False))
    assert str(nothing.value) == 'select --leg ID, --all-writers or --all-reviewers'
    with pytest.raises(ParameterRefused) as unknown:
        asyncio.run(probe_many(None, 'zz/nope', False))
    assert str(unknown.value) == 'unknown legs: zz/nope'


@pytest.mark.parametrize('scope', [{}, {'account': 'acct'}, {'account': 'acct', 'combo': 'review'}])
@pytest.mark.parametrize('routed', [True, False])
@pytest.mark.parametrize('retry_age', [3600, 3601])
def test_scheduled_agy_probe_clears_a_model_limit_within_an_hour(tmp_path, monkeypatch, scope, routed, retry_age):
    """Only the verified unscoped booking clears on the hourly probe pass."""
    from plangraph.planner import legs
    from plangraph.planner.routing import plan_spawn
    from plangraph.spawner import leg_probe

    leg = next(row for row in legs.routed_review_legs() if row.id == 'agy-gemini-4-argon-low')
    monkeypatch.setattr(legs, 'spawnable_legs', lambda: (leg,))
    monkeypatch.setattr(legs, 'routed_review_legs', lambda: (leg,) if routed else ())
    monkeypatch.setattr(leg_probe.shutil, 'which', lambda name, *, path=None: '/bin/agy' if name == 'agy' else None)
    clock = [10_000]
    monkeypatch.setattr(leg_probe.time, 'time', lambda: clock[0])
    store = LegStateStore(tmp_path / 'legs.sqlite')
    model = leg_probe.key(leg)
    if scope:
        store.record_harness_limit('agy/gemini-4-argon-medium', 'HTTP 429: quota resets in 2h',
                                   'spawner:harness', now=clock[0], harness='agy', **scope)
        assert store.leg_status(model, now=clock[0])['state'] == 'ok'
    else:
        store.record_provider_response(model, 429, 'quota', {'retry-after': '7200'}, 'fixture', now=clock[0])
    assert store.leg_status(model, now=clock[0], **scope)['state'] == 'limited'
    store.record_probe_pass(model, 'other-account', now=clock[0] + 0.5, account='other')
    failed_at = clock[0] + 1
    store.record_probe_fail(model, 'still limited', 'review-probe', now=failed_at)
    calls = []

    async def spawn(**kwargs):
        calls.append((kwargs['client'], kwargs['model_or_combo'], kwargs['prompt']))
        return SimpleNamespace(job_id='probe', status='completed', exit_code=0, stdout='OK')

    async def cancel(job_id):
        pass

    runner = SimpleNamespace(leg_reader=store, spawn=spawn, cancel=cancel)
    clock[0] = failed_at + 3599
    first = asyncio.run(leg_probe.probe_many(runner, all_reviewers=True, timeout=5))
    assert [(row['id'], row.get('skipped')) for row in first['probes']] == (
        [(leg.id, 'limited')] if routed else [])
    assert not calls
    clock[0] = failed_at + retry_age
    second = asyncio.run(leg_probe.probe_many(runner, all_reviewers=True, timeout=5))
    if not routed:
        assert second['ok'] and second['probes'] == []
        assert calls == []
        assert store.agy_probe_status(model, now=clock[0])['state'] == 'limited'
        return
    assert second['probes'][0]['ok']
    assert calls == [('agy', leg.model, leg_probe.REVIEW_PROMPT)]
    assert store.leg_status(model, now=clock[0], **scope)['state'] == ('limited' if scope else 'ok')
    assert store.leg_status(model, now=10_000 + 7200, **scope)['state'] == 'ok'
    plan = plan_spawn({'estimate_tokens': 1000, **scope}, role='review', writer_families=('gpt',),
                      legs=(leg,), leg_reader=store, now=clock[0], catalog_rows=())
    assert plan.agy_quota_states['agy:gemini-4-argon']['last_probe_at'] == clock[0]
    assert plan.candidates[0]['last_probe_at'] == clock[0]
    if not scope:
        assert leg.id in [candidate.id for candidate in plan.legs]


@pytest.mark.parametrize('reply', ['OK', '429', 'concurrent'])
def test_scheduled_agy_reprobe_claims_the_pool_and_preserves_new_limits(tmp_path, monkeypatch, reply):
    """One scheduled call covers the shared pool, including across overlapping sweeps."""
    from plangraph.planner import legs
    from plangraph.spawner import leg_probe

    both = tuple(leg for leg in legs.routed_review_legs() if leg.id in
                 ('agy-gemini-4-argon-low', 'agy-gemini-4-hydrogen-high'))
    assert len(both) == 2
    monkeypatch.setattr(legs, 'routed_review_legs', lambda: both)
    monkeypatch.setattr(leg_probe.shutil, 'which', lambda *a, **kw: '/bin/agy')
    monkeypatch.setattr(leg_probe, '_check_manage_key', lambda runner: None)
    monkeypatch.setattr(leg_probe.time, 'time', lambda: 10_000)
    store = LegStateStore(tmp_path / 'legs.sqlite')
    model = leg_probe.key(both[0])
    store.record_provider_response(model, 429, 'quota', {'retry-after': '7200'}, 'fixture', now=6000)
    calls = []

    async def spawn(**kwargs):
        calls.append(kwargs['model_or_combo'])
        if len(calls) == 1:
            overlap = await leg_probe.probe_many(runner, all_reviewers=True, timeout=5)
            assert overlap['limited_legs'] == [leg.id for leg in both]
        if reply == 'concurrent':
            store.record_provider_response(model, 429, 'quota', {'retry-after': '10800'}, 'fixture')
        if reply == '429':
            return SimpleNamespace(job_id='j', status='failed', exit_code=7, stdout='',
                                   stderr='AGY_ERROR RESOURCE_EXHAUSTED: quota resets in 3h')
        return SimpleNamespace(job_id='j', status='completed', exit_code=0, stdout='OK')

    async def cancel(job_id):
        pass

    runner = SimpleNamespace(leg_reader=store, spawn=spawn, cancel=cancel)
    result = asyncio.run(leg_probe.probe_many(runner, all_reviewers=True, timeout=5))
    assert result['ok']
    assert calls == [both[0].model]
    for leg in both:
        status = store.leg_status(leg_probe.key(leg))
        assert status['state'] == ('ok' if reply == 'OK' else 'limited')
        if reply != 'OK':
            assert status['evidence']['reset_at'] == 20_800


@pytest.mark.parametrize('diagnostic', [
    'AGY_ERROR RESOURCE_EXHAUSTED: quota resets in 2h',
    'AGY_ERROR RESOURCE_EXHAUSTED',
])
def test_scheduled_agy_probe_books_quota_and_skips_next_run(tmp_path, monkeypatch, diagnostic):
    from plangraph.planner import legs
    from plangraph.spawner import leg_probe

    leg = next(row for row in legs.routed_review_legs() if row.id == 'agy-gemini-4-argon-low')
    monkeypatch.setattr(legs, 'routed_review_legs', lambda: (leg,))
    monkeypatch.setattr(leg_probe.shutil, 'which', lambda *args, **kwargs: '/bin/agy')
    monkeypatch.setattr(leg_probe, '_check_manage_key', lambda runner: None)
    monkeypatch.setattr(leg_probe.time, 'time', lambda: 10_000)
    monkeypatch.setenv('PLANGRAPH_LEG_DOWN_S', '1800')
    store = LegStateStore(tmp_path / 'legs.sqlite')
    calls = []

    async def spawn(**kwargs):
        calls.append(kwargs['model_or_combo'])
        return SimpleNamespace(job_id='j', status='failed', exit_code=7,
                               stdout='', stderr=diagnostic)

    async def cancel(job_id):
        pass

    runner = SimpleNamespace(leg_reader=store, spawn=spawn, cancel=cancel)
    first = asyncio.run(leg_probe.probe_many(runner, all_reviewers=True, timeout=5))
    assert first['ok'] and first['limited_legs'] == [leg.id]
    reset = 17_200 if '2h' in diagnostic else 11_800
    evidence = store.agy_probe_status(leg_probe.key(leg))['evidence']
    assert evidence['status'] == 429 and evidence['reset_at'] == reset
    second = asyncio.run(leg_probe.probe_many(runner, all_reviewers=True, timeout=5))
    assert second['ok'] and second['probes'][0]['skipped'] == 'limited'
    assert second['probes'][0]['reset_at'] == reset
    assert calls == [leg.model]


def test_review_probe_reports_spawn_infrastructure_cause(tmp_path, monkeypatch):
    from plangraph.spawner import leg_probe

    monkeypatch.setattr(leg_probe.shutil, 'which', lambda *args, **kwargs: '/bin/claude')
    store = LegStateStore(tmp_path / 'legs.sqlite')
    leg = SimpleNamespace(model='claude-sonnet-5-5-high', harness='claude', roles=('review',))

    async def spawn(**kwargs):
        raise OSError('fixture spawn cause')

    result = asyncio.run(leg_probe.probe(SimpleNamespace(spawn=spawn), leg, timeout_s=5, store=store))
    assert result['infra'] and result['reason'] == 'probe infra: spawn: OSError: fixture spawn cause'
    assert store.leg_status(leg_probe.key(leg))['state'] == 'ok'


def test_probe_many_skips_a_limited_leg(tmp_path, monkeypatch):
    """D-3685: probe_many skips a leg booked limited and writes no row for it;
    an unbooked leg still probes."""
    from plangraph.planner import legs as planner_legs
    from plangraph.spawner import leg_probe

    store = LegStateStore(tmp_path / 'legs.sqlite')
    monkeypatch.setattr(planner_legs, 'DEFAULT_LEGS', (
        planner_legs.Leg('zz-limited', 'free', 'agy', 'zz-model-a', 'other',
                         ('128k',), 1000, False, roles=('implement',)),
        planner_legs.Leg('zz-ok', 'free', 'agy', 'zz-model-b', 'other',
                         ('128k',), 1000, False, roles=('implement',))))

    class Runner:
        leg_reader = store

        async def spawn(self, **kwargs):
            return SimpleNamespace(job_id='probe', status='failed', exit_code=1)

        async def cancel(self, job_id):
            pass

    store.record_harness_limit('agy/zz-model-a',
                               'error: quota threshold (reset after 3h 12m 5s)', 'test')
    reset = store.leg_status('agy/zz-model-a')['evidence']['reset_at']

    def count(leg):
        return sqlite3.connect(str(store.path)).execute(
            'SELECT count(*) FROM leg_events WHERE leg_key=?', (leg,)).fetchone()[0]

    assert count('agy/zz-model-a') == 1
    result = asyncio.run(leg_probe.probe_many(Runner(), ['zz-limited', 'zz-ok']))
    by_id = {row['id']: row for row in result['probes']}
    # A skipped row carries the full probe-row shape (reason/seconds/infra):
    # every probe-row reader keeps working on skipped rows.
    assert by_id['zz-limited'] == dict(id='zz-limited', ok=False, reason='limited', seconds=0.0,
                                       infra=False, skipped='limited', reset_at=reset)
    assert count('agy/zz-model-a') == 1
    assert 'skipped' not in by_id['zz-ok'] and by_id['zz-ok']['ok'] is False
    assert count('agy/zz-model-b') == 1

    # MCP forwards skipped rows unchanged.
    from plangraph.spawner.mcp import MCPSpawnerServer
    server = MCPSpawnerServer(state=tmp_path / 'mcp')
    server.runner.leg_reader = store
    payload = asyncio.run(server.call_tool('plangraph_agent_probe', {'leg': 'zz-limited'}))
    assert payload == dict(ok=True, probes=[by_id['zz-limited']], limited_legs=['zz-limited'])


def test_mcp_probe_string_leg_is_one_leg(tmp_path):
    from plangraph.spawner.mcp import MCPSpawnerServer

    async def run():
        server = MCPSpawnerServer(state=tmp_path)
        result = await server.call_tool('plangraph_agent_probe', {'leg': 'zz/nope'})
        assert result.get('status') == 'refused'
        assert result['error'] == 'unknown legs: zz/nope'
        response = await server.handle_rpc_request({'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call',
            'params': {'name': 'plangraph_agent_probe', 'arguments': {'leg': 'zz/nope'}}})
        assert response['error']['code'] == -32602
        assert response['error']['message'] == 'unknown legs: zz/nope'
    asyncio.run(run())


def test_echoed_tool_output_is_not_a_harness_limit():
    from plangraph.spawner.env_redact import harness_limit_line
    # run-26fc5542: a writer's own test source echoed in tool output marked mimo limited.
    echoed = "    store.record_harness_limit('agy/model', 'error: usage limit reached', 'spawner:harness', now=200)"
    for text in (echoed, echoed.strip(), '+' + echoed):
        assert harness_limit_line(1, text, '') is None
        assert harness_limit_line(1, '', text) is None
    assert harness_limit_line(0, '', 'error: usage limit reached') is None
    assert harness_limit_line(1, '', 'error: usage limit reached') == 'error: usage limit reached'


def test_review_probe_selects_routed_legs_and_excludes_failed_from_route(tmp_path, monkeypatch):
    from plangraph.planner.legs import REVIEW_NEON, REVIEW_ORDER
    from plangraph.planner.routing import plan_spawn
    from plangraph.routing_support import leg_state, resolver
    from plangraph.spawner import leg_probe
    from plangraph.spawner.service import SpawnService

    monkeypatch.setattr(resolver, 'get_catalog_models', lambda: [])
    monkeypatch.setattr(leg_probe.shutil, 'which', lambda name, **kwargs: None if name == 'pg-spawnd' else '/bin/' + name)
    store = LegStateStore(tmp_path / 'legs.sqlite')
    # Argon efforts share one agy quota key (D-5966): a failing argon probes down both.
    failing = {'gemini-4-argon-low', 'gemini-4-argon-medium'}
    seen = []

    class Runner:
        state = tmp_path
        leg_reader = store
        _tasks = {}
        jobs = {}

        async def spawn(self, **kwargs):
            seen.append((kwargs['model_or_combo'], kwargs['role'], kwargs['prompt']))
            fail = kwargs['model_or_combo'] in failing
            return SimpleNamespace(
                job_id=f"j-{len(seen)}",
                status='failed' if fail else 'completed',
                exit_code=1 if fail else 0,
                stdout='' if fail else 'OK',
                stderr='simulated review failure' if fail else '',
                events=[{'event': 'opencode_reasoning_exhausted'}] if fail else [],
            )

        async def cancel(self, job_id):
            pass

    runner = Runner()
    first = asyncio.run(leg_probe.probe_many(runner, all_reviewers=True, timeout=5))
    assert first['ok'] is False
    assert [row['id'] for row in first['probes']] == [
        leg_id for leg_id in REVIEW_ORDER if leg_id not in (REVIEW_NEON, 'opencode-meta-muse-ember')]
    assert all(role == 'review' and prompt == leg_probe.REVIEW_PROMPT for _, role, prompt in seen)
    assert store.leg_status('agy/gemini-4-argon-low')['state'] == 'down'

    card = {'estimate_tokens': 1000, 'diff_ref': {'repo': str(tmp_path), 'base': 'a', 'head': 'b'}}
    plan = plan_spawn(card, role='review', writer_families=('openai',), leg_reader=store, catalog_rows=())
    assert not {'agy-gemini-4-argon-low', 'agy-gemini-4-argon-medium'} & {leg.id for leg in plan.legs}
    assert [leg.id for leg in plan.legs[:4]] == [
        'opencode-go-muse-ember', 'opencode-go-subq-savant', 'opencode-go-deepseek-v4-flash',
        'agy-gemini-4-hydrogen-high']
    assert any(s['leg'] == 'agy-gemini-4-argon-low' and s['reason'] == 'down' for s in plan.skipped)

    # Shared LegAdapter must honor the stored down probe even when the gateway snapshot is healthy.
    provider = SimpleNamespace(snapshot=lambda: {
        'opencode': SimpleNamespace(available=True, stale=False),
        'mimo': SimpleNamespace(available=True, stale=False),
        'omniroute': SimpleNamespace(available=True, stale=False),
        'console-deepseek': SimpleNamespace(available=True, stale=False),
        'opencode-go': SimpleNamespace(available=True, stale=False),
    })
    from plangraph.planner.legs import routed_review_legs
    served = tuple(leg.model for leg in routed_review_legs())
    adapter = leg_state.LegAdapter(store, provider, lambda: served, enabled=True, clock=lambda: 0)
    svc = SpawnService(runner=runner, state=tmp_path, leg_reader=adapter)
    routed = svc.route(card, role='review', writer_families=('openai',), benchmark={})
    assert not {'agy-gemini-4-argon-low', 'agy-gemini-4-argon-medium'} & {leg.id for leg in routed.legs}
    assert [leg.id for leg in routed.legs[:4]] == ['opencode-go-muse-ember', 'opencode-go-subq-savant',
                                                   'opencode-go-deepseek-v4-flash', 'agy-gemini-4-hydrogen-high']

    failing.clear()
    retry_at = store.leg_status('agy/gemini-4-argon-low')['evidence']['reset_at']
    monkeypatch.setattr(leg_probe.time, 'time', lambda: retry_at)
    recovered = asyncio.run(leg_probe.probe_many(runner, all_reviewers=True, timeout=5))
    assert recovered['ok'] is True
    assert store.leg_status('agy/gemini-4-argon-low')['state'] == 'ok'
    after = svc.route(card, role='review', writer_families=('openai',), benchmark={})
    assert after.legs[3].id == 'agy-gemini-4-hydrogen-high'
    assert 'agy-gemini-4-argon-low' in [leg.id for leg in after.legs]


def test_cli_probe_all_reviewers(tmp_path, monkeypatch, capsys):
    import json
    from plangraph.spawner import cli, leg_probe
    calls = []

    async def fake(runner, legs, all_writers, timeout, *, all_reviewers=False):
        calls.append((legs, all_writers, timeout, all_reviewers))
        return dict(ok=True, probes=[dict(id='mimo-v2.6-pro', ok=True, reason='', seconds=0.1)])

    monkeypatch.setattr(leg_probe, 'probe_many', fake)
    monkeypatch.setattr(cli, 'SpawnService', lambda **kw: SimpleNamespace(runner=SimpleNamespace()))
    assert cli.main(['--state', str(tmp_path), 'probe', '--all-reviewers', '--json']) == 0
    assert calls == [([], False, None, True)]
    assert json.loads(capsys.readouterr().out)['ok'] is True


def test_review_probe_flags_caller_repo_leak(tmp_path, monkeypatch):
    from plangraph.spawner import leg_probe
    monkeypatch.setattr(leg_probe.shutil, 'which', lambda name, **kwargs: '/bin/' + name)
    heads = iter([{'cwd': 'a', 'env': 'a'}, {'cwd': 'b', 'env': 'a'}])
    monkeypatch.setattr(leg_probe, 'caller_heads', lambda: next(heads))

    class Runner:
        state = tmp_path
        leg_reader = LegStateStore(tmp_path / 'legs.sqlite')
        _tasks = {}
        jobs = {}

        async def spawn(self, **kwargs):
            return SimpleNamespace(job_id='j', status='completed', exit_code=0, stdout='OK', stderr='', events=[])

        async def cancel(self, job_id):
            pass

    leg = SimpleNamespace(model='mimo/mimo-v2.6-pro', harness='opencode', roles=('review',))
    out = asyncio.run(leg_probe.probe(Runner(), leg, timeout_s=5, role='review'))
    assert out['ok'] is False
    assert out['reason'] == 'probe leaked into caller repo'


def test_review_probe_coverage_equals_review_route(tmp_path, monkeypatch):
    from plangraph.planner.legs import REVIEW_NEON, REVIEW_ORDER, routed_review_legs
    from plangraph.planner.routing import plan_spawn
    from plangraph.routing_support import resolver
    monkeypatch.setattr(resolver, 'get_catalog_models', lambda: [])
    card = {'estimate_tokens': 1000, 'diff_ref': {'repo': str(tmp_path), 'base': 'a', 'head': 'b'}}
    plan = plan_spawn(card, role='review', writer_families=('openai',), leg_reader=LegStateStore(tmp_path / 'l.sqlite'), catalog_rows=())
    assert [leg.id for leg in plan.legs] == [leg.id for leg in routed_review_legs() if leg.family not in {'gpt', 'claude'}]
    assert [leg.id for leg in routed_review_legs()] == [leg_id for leg_id in REVIEW_ORDER
                                                if leg_id not in (REVIEW_NEON, 'opencode-meta-muse-ember')]  # D-7190: no key, no route


def test_named_writer_leg_with_all_reviewers_keeps_writer_probe(tmp_path, monkeypatch):
    from plangraph.planner.legs import DEFAULT_LEGS, REVIEW_ORDER, leg_active
    from plangraph.spawner import leg_probe
    writer = next(leg for leg in DEFAULT_LEGS if 'implement' in leg.roles and leg_active(leg) and leg.id not in REVIEW_ORDER)
    store = LegStateStore(tmp_path / 'legs.sqlite')
    roles = {}

    async def fake_probe(runner, leg, *, timeout_s=None, store=None, role=None):
        roles[leg.id] = role
        if leg.id == writer.id:
            store.record_probe_fail(leg_probe.key(leg), 'boom', 'leg-probe')
        return dict(ok=leg.id != writer.id, reason='' if leg.id != writer.id else 'boom', seconds=0.0)

    monkeypatch.setattr(leg_probe, 'probe', fake_probe)
    monkeypatch.setattr(leg_probe.shutil, 'which', lambda name, **kwargs: '/bin/true')
    monkeypatch.setattr(leg_probe, '_check_manage_key', lambda runner: None)
    runner = SimpleNamespace(leg_reader=store, state=tmp_path)
    asyncio.run(leg_probe.probe_many(runner, [writer.id], all_reviewers=True, timeout=5))
    assert roles[writer.id] is None
    assert all(roles[leg_id] == 'review' for leg_id in roles if leg_id != writer.id) and len(roles) > 1
    assert store.leg_status(leg_probe.key(writer))['state'] != 'down'


COMMIT_OK = ("from pathlib import Path; import subprocess, sys; Path('ok.txt').write_text('ok'); "
             "subprocess.run(['git', 'add', 'ok.txt'], check=True); "
             "subprocess.run(['git', 'commit', '-m', 'probe'], check=True); ")
LIMIT_REPLY = ("ERROR: You've hit your usage limit. Upgrade to Pro or try again at "
               "Dec 30th, 2099 8:24 PM.")


def _events(store, source=None):
    sql = 'SELECT status, source FROM leg_events' + (' WHERE source=?' if source else '')
    return sqlite3.connect(str(store.path)).execute(sql, (source,) if source else ()).fetchall()


def _booked_store(tmp_path, leg):
    """A store holding one provider limit booking for the leg (the original booking)."""
    from plangraph.spawner.exit_outcome import quota_models
    store = LegStateStore(tmp_path / 'legs.sqlite')
    for model in quota_models(leg_state.leg_key(leg), leg.harness):
        store.record_harness_limit(model, LIMIT_REPLY, 'spawner:harness', harness=leg.harness)
    assert store.leg_status(leg_state.leg_key(leg))['state'] == 'limited'
    return store


def _committing_runner(status, exit_code):
    """A runner whose job commits ok.txt into the probe repo, then ends as given."""
    async def spawn(**kwargs):
        subprocess.run([sys.executable, '-c', COMMIT_OK], cwd=kwargs['cwd'], check=True,
                       env={**os.environ, **{k: v for k, v in kwargs['extra_env'].items() if v is not None}})
        return SimpleNamespace(job_id='probe', status=status, exit_code=exit_code, stdout='', stderr='',
                               events=[], command=['fake'])

    async def cancel(job_id):
        pass
    return SimpleNamespace(spawn=spawn, cancel=cancel, jobs={})


def _child_runner(tmp_path, monkeypatch, script, *harnesses):
    """A SpawnerRunner whose child runs ``script``; ``harnesses`` get a stub binary on PATH.

    The stub binary stands in for the real CLI (not installed on the CI runners).
    """
    from plangraph.spawner.runner import SpawnerRunner
    binary = tmp_path / 'bin'
    binary.mkdir()
    for harness in harnesses:
        (binary / harness).write_text('#!/bin/sh\nexit 0\n')
        (binary / harness).chmod(0o755)
    monkeypatch.setenv('PATH', str(binary) + os.pathsep + os.environ['PATH'])
    monkeypatch.setenv('PLANGRAPH_GATEWAY_URL', 'http://127.0.0.1:9/v1')

    async def factory(*args, **kwargs):
        return await asyncio.create_subprocess_exec(sys.executable, '-c', script, **kwargs)
    return SpawnerRunner(process_factory=factory)


def _writer_leg(leg_id):
    from plangraph.planner.legs import DEFAULT_LEGS, EXPLICIT_LEGS
    return next(l for l in (*DEFAULT_LEGS, *EXPLICIT_LEGS) if l.id == leg_id)


def test_failed_writer_probe_preserves_quota_booking(tmp_path, monkeypatch):
    """A commit from a nonzero exit is no pass: the booking stays and a 503 row is written."""
    from plangraph.spawner import leg_probe

    leg = SimpleNamespace(model='gemini-4-hydrogen-high', harness='agy', roles=('implement',), id='probe-leg')
    store = _booked_store(tmp_path, leg)
    before = len(_events(store))
    # exit 3 is reached only after the commit succeeded (check=True), so git did not fail here
    runner = _child_runner(tmp_path, monkeypatch, COMMIT_OK + 'sys.exit(3)')
    result = asyncio.run(leg_probe.probe(runner, leg, timeout_s=20, store=store))
    assert result['ok'] is False and result['infra'] is False, result
    assert result['reason'].startswith('exit 3'), result
    assert store.leg_status(leg_state.leg_key(leg))['state'] == 'limited'
    assert _events(store, 'provider-probe') == []
    assert _events(store)[before:] == [(503, 'liveness-probe')]


def test_zero_exit_refused_writer_probe_is_no_pass(tmp_path, monkeypatch):
    """A Claude refusal the runner marks failed with exit code 0 must not pass on its commit."""
    from plangraph.spawner import leg_probe

    leg = _writer_leg('claude-sonnet-5-5-xhigh')
    store = _booked_store(tmp_path, leg)
    refusal = "print(json.dumps({'type': 'result', 'result': 'no', 'stop_reason': 'refusal'}))"
    runner = _child_runner(tmp_path, monkeypatch, 'import json; ' + COMMIT_OK + refusal, 'claude')
    result = asyncio.run(leg_probe.probe(runner, leg, timeout_s=20, store=store))
    assert result['ok'] is False and result['infra'] is False and result['reason'].startswith('failed'), result
    assert any(j.status == 'failed' and j.exit_code == 0 for j in runner.jobs.values())
    assert store.leg_status(leg_state.leg_key(leg))['state'] == 'limited'
    assert _events(store, 'provider-probe') == []


def test_completed_writer_probe_without_exit_code_is_no_pass(tmp_path):
    from plangraph.spawner import leg_probe

    leg = SimpleNamespace(model='gemini-4-neon-medium', harness='agy', roles=('implement',), id='probe-leg')
    store = LegStateStore(tmp_path / 'legs.sqlite')
    result = asyncio.run(leg_probe.probe(_committing_runner('completed', None), leg, timeout_s=20, store=store))
    assert result['ok'] is False and result['infra'] is False, result
    assert result['reason'].startswith('missing exit code'), result
    assert _events(store, 'provider-probe') == []


def test_committed_codex_probe_books_usage_limit(tmp_path, monkeypatch):
    """A failed Codex writer that already committed still books the account-wide limit."""
    from plangraph.spawner import leg_probe
    from plangraph.spawner.exit_outcome import quota_models

    leg = _writer_leg('cx-gpt-6.2-sol-medium')
    store = LegStateStore(tmp_path / 'legs.sqlite')
    script = COMMIT_OK + f"sys.stderr.write({LIMIT_REPLY!r} + '\\n'); sys.exit(7)"
    runner = _child_runner(tmp_path, monkeypatch, script, 'codex')
    result = asyncio.run(leg_probe.probe(runner, leg, timeout_s=20, store=store))
    assert result['ok'] is False and result['reason'] == 'limited', result
    for model in quota_models(leg_state.leg_key(leg), leg.harness):
        assert store.leg_status(model, harness='codex')['state'] == 'limited', model
    assert _events(store, 'provider-probe') == []


def test_successful_codex_probe_clears_current_unscoped_limit(tmp_path, monkeypatch):
    """A real probe after an upgrade can clear a Codex window before its old reset."""
    from plangraph.spawner import leg_probe
    from plangraph.planner.legs import spawnable_legs

    leg = next(leg for leg in spawnable_legs() if leg.id == 'cx-gpt-6.2-sol')
    monkeypatch.setattr(leg_probe, 'resolve_harness_client', lambda _harness: ('/fixture/codex', None))
    monkeypatch.setattr(leg_probe.time, 'time', lambda: 10_000)
    store = LegStateStore(tmp_path / 'legs.sqlite')
    model = leg_probe.key(leg)
    for account in (None, 'fixture-account'):
        store.record_provider_response(model, 429, 'quota', {'retry-after': '7200'}, 'fixture',
                                       now=6000, account=account)
    calls = []

    async def spawn(**options):
        calls.append(options['model_or_combo'])
        return SimpleNamespace(job_id='j', status='completed', exit_code=0, stdout='OK')

    async def cancel(_job_id):
        pass

    runner = SimpleNamespace(leg_reader=store, spawn=spawn, cancel=cancel)
    result = asyncio.run(leg_probe.probe_many(runner, legs=[leg.id], timeout=45))
    assert calls == [leg.model]
    assert result['ok'] and not result['limited_legs']
    assert store.leg_status(model)['state'] == 'ok'
    assert store.leg_status(model, account='fixture-account')['state'] == 'limited'
