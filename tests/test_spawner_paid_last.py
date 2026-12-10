import asyncio
from dataclasses import replace

import pytest

from plangraph.planner import legs
from plangraph.planner.routing import SpawnRefused
from plangraph.spawner.service import SpawnService


def use_table(monkeypatch, table):
    import plangraph.planner.routing as routing
    original = routing.plan_spawn
    monkeypatch.setattr(legs, 'DEFAULT_LEGS', table)
    monkeypatch.setattr(routing, 'plan_spawn',
        lambda *a, **kw: original(*a, **dict(kw, legs=table)))


def fake_runner(tmp_path, status='completed', stop=None, text='verdict: pass'):
    from types import SimpleNamespace
    calls = []
    async def spawn(**kw):
        calls.append(kw)
        return SimpleNamespace(job_id='job', status=status, exit_code=0 if status in ('completed', 'dry_run') else 1,
            stdout=text, stderr=text, served_model='unwitnessed', served_family='unwitnessed',
            served_witness_reason='test', events=[], command=[])
    return SimpleNamespace(spawn=spawn, calls=calls, default_cwd=str(tmp_path),
        _processes={}, _tasks={}, provider_responses={'job': stop} if stop is not None else {})


@pytest.mark.parametrize('harness', ['opencode', 'agy'])
@pytest.mark.parametrize('pin', ['leg', 'model'])
@pytest.mark.parametrize('free_up,reason', [(True, None), (False, None),
    (True, 'D-4382: no free leg witnesses for this task')])
def test_paid_pin(tmp_path, monkeypatch, harness, pin, free_up, reason):
    paid = replace(legs.DEFAULT_LEGS[0], id='paid-test', model='test/paid',
                   tier='paid', harness=harness, disabled=None,
                   roles=('review',), family='paid-family', tool_mode='tools')
    free = replace(paid, id='free-test', model='test/free', tier='free', family='free-family')
    use_table(monkeypatch, (paid, free))
    runner = fake_runner(tmp_path)
    service = SpawnService(runner=runner, state=tmp_path, leg_reader=lambda model, **kw:
        {'state': 'available' if model != free.model or free_up else 'down', 'evidence': None})
    options = dict(card={'estimate_tokens': 100}, role='review', writer_families=['gpt'],
                   override_reason=reason, wait_seconds=None,
                   **{pin: paid.id if pin == 'leg' else paid.model})
    if free_up and reason is None:
        with pytest.raises(SpawnRefused, match='free-test'):
            asyncio.run(service.spawn(**options))
        assert not (tmp_path / 'spawn-overrides.jsonl').exists()
    else:
        record = asyncio.run(service.spawn(**options))
        assert runner.calls[0]['client'] == harness
        assert not runner.calls[0]['dry_run']
        assert options['override_reason'] == reason
        assert service.result(record['run_id'])['override_reason'] == (
            reason or 'No eligible free leg is up on this host')


def test_only_sol_writes():
    assert legs.WRITER_ORDER == (
        'cx-gpt-6.2-sol-medium', 'cx-gpt-6.2-astra', 'agy-gemini-4-hydrogen-high',
        'opencode-deepseek-v4.1-flash-free', 'opencode-go-deepseek-v4-flash',
        'opencode-go-muse-ember', 'opencode-go-glm-5.3-flash',
    )
    assert [leg.id for leg in legs.DEFAULT_LEGS if 'implement' in leg.roles] == [
        'opencode-deepseek-v4.1-flash-free', 'opencode-glm-5.3-flash-free', 'openrouter-free',
        'cx-gpt-6.2-sol-medium', 'cx-gpt-6.2-astra', 'agy-gemini-4-hydrogen-high',
        'opencode-flint-40b-free', 'opencode-big-pickle', 'mimo-v2.6-flash', 'mimo-v2.6-pro',
        'omniroute-deepseek-flash', 'omniroute-muse-spark', 'opencode-go-beam-free',
        'opencode-go-glm-5.3-flash', 'opencode-go-deepseek-v4-flash',
        'opencode-go-muse-ember', 'opencode-meta-muse-ember', 'deepseek',
    ]
    assert {'deepseek', 'openrouter-free', 'mimo-v2.6-pro'} <= {leg.id for leg in legs.DEFAULT_LEGS}


@pytest.mark.parametrize('reason', ['credit usage limit', 'model not available',
    'Free usage limit reached', 'not_served_on_host'])
def test_recorded_down_route(tmp_path, monkeypatch, reason):
    import time
    free = replace(legs.DEFAULT_LEGS[1], id='free-test', tool_mode='tools', disabled=None)
    other = replace(free, id='other', model='test/other', tier='paid', family='glm')
    monkeypatch.setattr(legs, 'DEFAULT_LEGS', (free, other))
    import plangraph.planner.routing as routing
    original = routing.plan_spawn
    monkeypatch.setattr(routing, 'plan_spawn', lambda *a, **kw: original(*a, **dict(kw, legs=(free, other))))
    service = SpawnService(state=tmp_path, leg_reader=lambda *a, **k: {'state': 'available'})
    service._save(dict(run_id='run-evidence', status='failed', ended=time.time(),
        attempts=[dict(leg={'id': free.id}, status='failed', skip_reason=reason,
                       down_reason='not_served_on_host')]))
    plan = service.route({'estimate_tokens': 100}, role='review', writer_families=['gpt'])
    assert [l.id for l in plan.legs] == ['other', 'free-test']
    from plangraph.planner import measured_down
    evidence = measured_down.measured_down(tmp_path)
    assert evidence[free.id]['reason'] == 'not_served_on_host'
    monkeypatch.setattr(measured_down.time, 'time', lambda: evidence[free.id]['time'] + measured_down.LEG_DOWN_WINDOW_S)
    plan = service.route({'estimate_tokens': 100}, role='review', writer_families=['gpt'])
    assert [l.id for l in plan.legs] == ['free-test', 'other']


@pytest.mark.parametrize('mode', ['expired', 'test failure', 'timeout', 'other-host', 'missing', 'corrupt'])
def test_no_cooldown(tmp_path, monkeypatch, mode):
    import json
    import os
    from pathlib import Path
    from plangraph.planner.measured_down import measured_down, LEG_DOWN_WINDOW_S
    monkeypatch.setenv('PLANGRAPH_HOST', 'here')
    path = tmp_path / 'runs/run-one/record.json'
    path.parent.mkdir(parents=True)
    record = dict(host='elsewhere' if mode == 'other-host' else 'here',
        ended=100, attempts=[dict(leg='free', status='failed',
        skip_reason=mode if mode in ('test failure', 'timeout') else 'credit usage limit')])
    if mode != 'missing':
        path.write_text('broken' if mode == 'corrupt' else json.dumps(record))
        os.utime(path, (100, 100))
    considered = []
    original = Path.read_text
    def counted(candidate, *args, **kwargs):
        considered.append(candidate)
        return original(candidate, *args, **kwargs)
    monkeypatch.setattr(Path, 'read_text', counted)
    assert measured_down(tmp_path, now=100 + LEG_DOWN_WINDOW_S if mode == 'expired' else 101) == {}
    assert considered == ([] if mode in ('expired', 'missing') else [path])
    # The same record must cool down a leg when its host/reason/window are valid.
    record['host'] = 'here'
    record['attempts'][0]['down_reason'] = 'credit_limit'
    path.write_text(json.dumps(record))
    os.utime(path, (100, 100))
    considered.clear()
    assert measured_down(tmp_path, now=101) == {
        'free': {'reason': 'credit_limit', 'time': 100}}
    assert considered == [path]


@pytest.mark.parametrize('one_up', [False, True])
def test_paid_pin_measured(tmp_path, monkeypatch, one_up):
    import time
    from plangraph.planner.measured_down import measured_down
    paid = replace(legs.DEFAULT_LEGS[1], id='paid', model='test/paid', tier='paid', family='paid', tool_mode='tools', disabled=None)
    free = replace(paid, id='dead-free', model='test/free', tier='free', family='glm')
    up = replace(free, id='up-free', model='test/up')
    use_table(monkeypatch, (paid, free, up) if one_up else (paid, free))
    service = SpawnService(state=tmp_path, leg_reader=lambda *a, **k: {'state': 'available'})
    ended = time.time()
    service._save(dict(run_id='run-dead', status='failed', ended=ended,
        attempts=[dict(leg={'id': free.id}, status='failed', down_reason='not_served_on_host')]))
    assert measured_down(tmp_path)[free.id] == {'reason': 'not_served_on_host', 'time': ended}
    options = dict(card={'estimate_tokens': 100}, role='review', writer_families=['gpt'], leg='paid', dry_run=True)
    if one_up:
        with pytest.raises(SpawnRefused) as exc:
            asyncio.run(service.spawn(**options))
        assert 'up-free' in str(exc.value) and 'dead-free' not in str(exc.value)
    else:
        assert asyncio.run(service.spawn(**options))['status'] == 'dry_run'


@pytest.mark.parametrize('status,stop,unavailable,expected', [
    ('failed', {'status': 402}, True, 'credit_limit'),
    ('failed', {'status': 429}, True, 'usage_limit'),
    ('failed', {'status': 402}, False, 'credit_limit'),
    ('failed', {'status': 429}, False, 'usage_limit'),
    ('failed', {'status': 500}, True, 'not_served_on_host'),
    ('failed', {'message': 'unexpected'}, True, 'not_served_on_host'),
    ('failed', 'unexpected', True, 'not_served_on_host'),
    ('failed', {}, True, 'not_served_on_host'),
    ('failed', '', True, 'not_served_on_host'),
    ('failed', {'status': 500}, False, None),
    ('failed', 'unexpected', False, None),
    ('skipped', {'status': 402}, False, 'credit_limit'),
    ('skipped', {'status': 429}, False, 'usage_limit'),
    ('completed', {'status': 402}, False, None),
    ('completed', {'status': 429}, False, None),
    ('dry_run', {'status': 402}, False, None),
    ('dry_run', {'status': 429}, False, None),
    ('failed', None, True, 'not_served_on_host'),
    ('failed', None, False, None), ('completed', None, False, None)])
@pytest.mark.parametrize('detail', ['', ': node busy'])
def test_live_evidence(tmp_path, monkeypatch, status, stop, unavailable, expected, detail):
    from plangraph.planner.measured_down import measured_down
    free = replace(legs.DEFAULT_LEGS[1], id='free', model='test/free', family='glm',
                   tier='free', tool_mode='tools', disabled=None, roles=('review',))
    use_table(monkeypatch, (free, replace(free, id='other', model='test/other', family='other')))
    text = 'prompt: usage limit; credit usage limit; not_served_on_host; model not available'
    runner = fake_runner(tmp_path, status, stop, text)
    if unavailable:
        runner = fake_runner(tmp_path, status, stop, 'not_served_on_host' + detail)
    service = SpawnService(runner=runner, state=tmp_path,
        leg_reader=lambda *a, **k: {'state': 'available', 'evidence': None})
    record = asyncio.run(service.spawn(card={'estimate_tokens': 100}, prompt=text,
        role='review', writer_families=['gpt'], wait_seconds=None, dry_run=status == 'dry_run'))
    assert runner.calls and record['host']
    assert record['attempts'][0]['down_reason'] == expected
    assert bool(measured_down(tmp_path)) == bool(expected)
    if expected:
        assert measured_down(tmp_path)[free.id]['reason'] == expected


@pytest.mark.parametrize('free_up', [True, False])
@pytest.mark.parametrize('reason', [' ', 'x', '  sufficiently long reason  '])
def test_reason_normalization(tmp_path, monkeypatch, free_up, reason):
    paid = replace(legs.DEFAULT_LEGS[1], id='paid', model='test/paid', tier='paid',
                   family='glm', tool_mode='tools', disabled=None)
    free = replace(paid, id='free', model='test/free', tier='free')
    use_table(monkeypatch, (paid, free) if free_up else (paid,))
    service = SpawnService(state=tmp_path, leg_reader=lambda *a, **k: {'state': 'available'})
    options = dict(card={'estimate_tokens': 100}, role='review', writer_families=['gpt'],
                   leg='paid', override_reason=reason, dry_run=True)
    if len(reason.strip()) < 10:
        with pytest.raises(SpawnRefused):
            asyncio.run(service.spawn(**options))
    else:
        assert asyncio.run(service.spawn(**options))['override_reason'] == reason.strip()


def test_record_window_and_corruption(tmp_path, monkeypatch):
    import os
    import time
    from pathlib import Path
    from plangraph.planner.measured_down import LEG_DOWN_WINDOW_S
    free = replace(legs.DEFAULT_LEGS[1], id='free', model='test/free', family='glm',
                   tier='free', tool_mode='tools', disabled=None)
    paid = replace(free, id='paid', model='test/paid', tier='paid', family='other')
    use_table(monkeypatch, (free, paid))
    service = SpawnService(state=tmp_path, leg_reader=lambda *a, **k: {'state': 'available'})
    now = time.time()
    for i in range(3000):
        path = service._path('run-' + str(i))
        path.parent.mkdir(parents=True)
        path.write_text('{}')
        os.utime(path, (now - LEG_DOWN_WINDOW_S - 10,) * 2)
    for name, text in [('broken', '{'), ('nested', '[' * 10000 + ']' * 10000),
                       ('nohost', '{"ended": %s, "attempts": [{"leg":"free", "status":"failed", "down_reason":"usage_limit"}]}' % now)]:
        path = service._path('run-' + name)
        path.parent.mkdir()
        path.write_text(text)
    opened = []
    original = Path.open
    def counted(path, *a, **kw):
        if path.name == 'record.json':
            opened.append(path)
        return original(path, *a, **kw)
    monkeypatch.setattr(Path, 'open', counted)
    assert service.route({'estimate_tokens': 100}, role='review', writer_families=['gpt']).first_leg == free
    assert len(opened) == 3
    with pytest.raises(SpawnRefused, match='paid pin refused; free legs up: free; --override-reason required'):
        asyncio.run(service.spawn(card={'estimate_tokens': 100}, role='review',
            writer_families=['gpt'], leg=paid.id, override_reason='x', dry_run=True))


@pytest.mark.parametrize('status', ['failed', 'skipped', 'completed'])
@pytest.mark.parametrize('reason', ['not_served_on_host', 'not_served_on_host: free-test'])
def test_saved_structured_skip(tmp_path, status, reason):
    import time
    from plangraph.planner.measured_down import measured_down
    service = SpawnService(state=tmp_path)
    record = dict(run_id='run-skip', ended=time.time(), status='failed',
        plan={'skipped': [{'leg': 'free', 'reason': reason}]})
    service._save(record)
    saved = service.result(record['run_id'])
    assert saved['host'] and measured_down(tmp_path)['free']['reason'] == 'not_served_on_host'
    saved['attempts'][0]['status'] = status
    service._save(saved)
    assert bool(measured_down(tmp_path)) == (status != 'completed')


def test_paid_pin_uses_route_exclusions(tmp_path, monkeypatch):
    paid = replace(legs.DEFAULT_LEGS[1], id='paid', model='test/paid', tier='paid',
                   family='glm', tool_mode='tools', disabled=None)
    excluded = replace(paid, id='excluded-free', model='test/free', tier='free', family='gpt')
    use_table(monkeypatch, (paid, excluded))
    service = SpawnService(state=tmp_path, leg_reader=lambda *a, **k: {'state': 'available', 'evidence': None})
    record = asyncio.run(service.spawn(card={'estimate_tokens': 100}, role='review',
        writer_families=['gpt'], leg='paid', dry_run=True))
    assert record['override_reason'] == 'No eligible free leg is up on this host'


QUOTA = 'error: Individual quota reached. Resets in 2h'


def pin_table(monkeypatch):
    """A pinned leg, an excluded writer-family leg and one eligible route leg."""
    pin = replace(legs.DEFAULT_LEGS[0], id='pin-test', model='test/pin', tier='free', harness='opencode',
                  disabled=None, roles=('review',), family='pin-family', tool_mode='tools')
    writer = replace(pin, id='writer-test', model='test/writer', family='gpt')
    other = replace(pin, id='next-test', model='test/next', family='next-family')
    use_table(monkeypatch, (writer, pin, other))
    return pin, other


def leg_runner(tmp_path, stderr_by_model):
    """Each model fails with its stderr line, or completes with a review verdict."""
    from types import SimpleNamespace
    calls = []
    async def spawn(**kw):
        calls.append(kw['model_or_combo'])
        stderr = stderr_by_model.get(kw['model_or_combo'], '')
        return SimpleNamespace(job_id='job-%d' % len(calls), status='failed' if stderr else 'completed',
            exit_code=1 if stderr else 0, stdout='' if stderr else 'FILES READ: src/lib.rs\nVERDICT: pass\n',
            stderr=stderr, served_model='unwitnessed', served_family='unwitnessed',
            served_witness_reason='test', events=[], command=[], survivors=[])
    return SimpleNamespace(spawn=spawn, calls=calls, default_cwd=str(tmp_path),
        _processes={}, _tasks={}, jobs={}, provider_responses={})


def pin_service(tmp_path, kind, runner):
    from types import SimpleNamespace
    from plangraph.routing_support.leg_state import LegStateStore
    from plangraph.spawner.runner import spawn_service
    store = LegStateStore(tmp_path / 'legs.sqlite')
    sink = SimpleNamespace(deliver=lambda *a: None)
    options = dict(runner=runner, state=tmp_path / 'state', leg_reader=store)
    service = (SpawnService(**options) if kind == 'base'
               else spawn_service(**options, completion_sink=sink, keeper_sink=sink))
    return service, store


def pin_options(**extra):
    return dict(card={'estimate_tokens': 100}, role='review', writer_families=['gpt'], leg='pin-test',
                override_reason='pinned for the fallthrough fixture', wait_seconds=None, **extra)


@pytest.mark.parametrize('kind', ['base', 'dispatch'])
def test_pinned_leg_falls_through_to_the_route_on_a_dead_leg(tmp_path, monkeypatch, kind):
    """ROUTE-HOST-DEAD-LEG-SKIP-BEFORE-SPAWN: a pin keeps the route's other eligible legs, in route
    order and without excluded families, as fallthrough after a harness limit."""
    pin, other = pin_table(monkeypatch)
    runner = leg_runner(tmp_path, {pin.model: QUOTA})
    service, store = pin_service(tmp_path, kind, runner)
    record = service.result(asyncio.run(service.spawn(**pin_options()))['run_id'])
    assert runner.calls == [pin.model, other.model]
    assert [leg['id'] for leg in record['plan']['legs']] == [pin.id, other.id]
    assert record['plan']['p_source'] == 'override'
    assert record['status'] == 'completed', record
    assert 'quota' in record['attempts'][0]['skip_reason']
    assert store.leg_status(pin.model)['state'] == 'limited'


@pytest.mark.parametrize('kind', ['base', 'dispatch'])
@pytest.mark.parametrize('stderr', ['Traceback (most recent call last):\nRuntimeError: harness crashed', ''])
def test_pinned_review_ending_ordinarily_never_launches_the_route(tmp_path, monkeypatch, kind, stderr):
    """A pin falls through only on a dead leg (harness limit, unavailable model, provider stop): a
    pinned review that crashes, or completes without a verdict, ends the run on the pinned leg."""
    pin, _ = pin_table(monkeypatch)
    runner = leg_runner(tmp_path, {pin.model: stderr} if stderr else {})
    if not stderr:   # a clean exit without a verdict
        spawn = runner.spawn
        async def no_verdict(**kw):
            job = await spawn(**kw)
            job.stdout = 'I looked at it.'
            return job
        runner.spawn = no_verdict
    service, store = pin_service(tmp_path, kind, runner)
    record = service.result(asyncio.run(service.spawn(**pin_options()))['run_id'])
    assert runner.calls == [pin.model]
    assert record['status'] == 'failed'
    assert store.leg_status(pin.model)['state'] == 'ok'


@pytest.mark.parametrize('kind', ['base', 'dispatch'])
def test_leg_only_pin_keeps_the_strict_single_leg_plan(tmp_path, monkeypatch, kind):
    pin, _ = pin_table(monkeypatch)
    runner = leg_runner(tmp_path, {pin.model: QUOTA})
    service, _ = pin_service(tmp_path, kind, runner)
    record = service.result(asyncio.run(service.spawn(**pin_options(no_fallthrough=True)))['run_id'])
    assert runner.calls == [pin.model]
    assert [leg['id'] for leg in record['plan']['legs']] == [pin.id]
    assert record['status'] == 'failed'


@pytest.mark.parametrize('kind', ['base', 'dispatch'])
def test_limited_pin_is_skipped_before_spawn_even_after_a_probe_pass(tmp_path, monkeypatch, kind):
    """A real 429 inside its reset window outranks a later provider-probe 200: the pin is skipped
    before launch and the route serves; with --leg-only the spawn is refused."""
    import time
    pin, other = pin_table(monkeypatch)
    runner = leg_runner(tmp_path, {})
    service, store = pin_service(tmp_path, kind, runner)
    store.record_harness_limit(pin.model, QUOTA, 'spawner:harness', now=time.time() - 60)
    store.record_probe_pass(pin.model, 'review-probe', now=time.time() - 30)
    record = service.result(asyncio.run(service.spawn(**pin_options()))['run_id'])
    assert runner.calls == [other.model]
    assert record['status'] == 'completed'
    assert record['attempts'][0]['status'] == 'skipped'
    assert record['attempts'][0]['leg']['id'] == pin.id
    assert record['plan']['skipped'][0]['leg'] == pin.id
    with pytest.raises(SpawnRefused, match='pin-test'):
        asyncio.run(service.spawn(**pin_options(no_fallthrough=True)))
    assert runner.calls == [other.model]


def test_leg_only_needs_a_pin_and_implies_no_fallthrough():
    from plangraph.routing_errors import ParameterRefused
    from plangraph.spawner.target import strict_pin
    assert strict_pin(False, True, pinned=True) is True
    assert strict_pin(True, False, pinned=True) is True
    assert strict_pin(False, False, pinned=True) is False
    with pytest.raises(ParameterRefused, match='--leg-only'):
        strict_pin(False, True, pinned=False)
