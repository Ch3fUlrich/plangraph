"""Placement gaps stay explicit until admission samples host resources."""
import asyncio
from unittest.mock import Mock

import pytest

from plangraph.planner.routing import SpawnPlan, SpawnRefused, plan_spawn
from plangraph.spawner import overflow, seat_spawn
from test_admission_overflow import orchestration


def test_direct_plan_records_placement_gap():
    plan = plan_spawn({'estimate_tokens': 100}, role='implement')
    assert plan.to_dict()['placement'] == dict(
        host=None, reason='placement_not_evaluated', free_mb=None)


def test_native_writer_places_use_the_host_profile_before_hardware(tmp_path):
    profile = tmp_path / 'configuration' / 'hosts' / 'fixture.toml'
    profile.parent.mkdir(parents=True)
    profile.write_text('host = "fixture"\nwriter_places = 6\n')
    registry = {'self': 'fixture', 'hosts': [
        {'id': 'fixture', 'repos': {'plangraph': {'root': str(tmp_path)}}},
    ]}
    assert overflow.writer_places({}, 31, 36 * 1024 - 1) == 2
    assert overflow.writer_places(overflow.native_writer_profile(registry, 'fixture'), 8, 12 * 1024) == 6
    assert overflow.writer_places({'orchestration_only': True}, 96, 192 * 1024) == 0


@pytest.mark.parametrize('legs', [(), None])
def test_direct_plan_accepts_sampled_placement(legs):
    placement = dict(host='host-b', reason='remote_most_free_ram', free_mb=9000)
    options = {} if legs is None else {'legs': legs}
    plan = plan_spawn({'estimate_tokens': 100}, role='implement',
                      placement=placement, **options)
    assert plan.to_dict()['placement'] == placement


def test_route_does_not_sample_admission(orchestration, monkeypatch):
    service, _, remote, _, _ = orchestration
    monkeypatch.setattr(service, '_route', lambda *args, **kwargs: SpawnPlan((), (), '', (), ()))
    blocked = Mock(side_effect=AssertionError('planning must not perform admission I/O'))
    for name in ('registry_caps', 'ready_records', 'available_memory_mb', 'swap_used_pct'):
        monkeypatch.setattr(overflow, name, blocked)
    assert service.route({}).to_dict()['placement']['reason'] == 'placement_not_evaluated'
    blocked.assert_not_called()
    remote.assert_not_called()


def test_benchmark_bearing_spawn_still_places_on_a_ready_remote(orchestration):
    # The controller's catalog database routes the legs; the remote run needs only card and prompt.
    service, _, remote, _, _ = orchestration
    placement = seat_spawn.admit(service, {'benchmark': object()}, preview=True)
    assert placement['host'] == 'host-b' and placement['reason'] == 'remote_most_free_ram'
    record = service.admit_spawn({'benchmark': object(), 'role': 'implement', 'prompt': 'task'})
    assert record['placement'] == dict(host='host-b', reason='remote_most_free_ram', free_mb=9000)
    remote.assert_called_once()


def test_forwarded_benchmark_spawn_drops_the_strict_bench_flag(orchestration):
    # The remote reads no benchmark database; the controller's strict routing already decided.
    service, _, remote, _, _ = orchestration
    service.admit_spawn({'benchmark': object(), 'require_bench': True, 'seats': True,
                         'role': 'implement', 'prompt': 'task'})
    flags = remote.call_args.args[-1]
    assert '--seats' in flags and '--require-bench' not in flags
    service.admit_spawn({'require_bench': True, 'role': 'implement', 'prompt': 'task'})
    assert '--require-bench' in remote.call_args.args[-1]


def test_fallback_refusal_preserves_original_and_placement(orchestration, monkeypatch):
    service, rows, _, _, _ = orchestration
    rows['host-b']['ok'] = False
    original = SpawnRefused('named spawn refusal')

    async def refuse(card=None, prompt='', role='implement', **kwargs):
        raise original

    monkeypatch.setattr(service, '_spawn', refuse)
    with pytest.raises(SpawnRefused) as caught:
        asyncio.run(service.spawn({'estimate_tokens': 100}, 'task', 'review'))
    assert caught.value is original
    records = service.ps()['runs']
    assert len(records) == 1
    record = service.result(records[0]['run_id'])
    assert record['status'] == 'refused' and record['error'] == str(original)
    assert record['role'] == 'review'
    assert record['host'] == record['placement']['host'] == 'host-a'
    assert record['placement'] == dict(host='host-a', reason='local_fallback_no_remote', free_mb=8000)


def test_missing_swap_refuses_only_local_fallback(orchestration, monkeypatch):
    service, rows, remote, _, _ = orchestration
    monkeypatch.setattr(overflow, 'swap_used_pct', Mock(side_effect=ValueError('swap readings missing')))
    record = service.admit_spawn({})
    assert record['placement']['host'] == 'host-b'
    rows['host-b']['ok'] = False
    record = service.admit_spawn({})
    assert record['status'] == 'refused' and record['reason'] == 'local_swap_unavailable'
    assert service.result(record['run_id'])['placement'] == dict(
        host='host-a', reason='local_swap_unavailable', free_mb=8000)
    remote.assert_called_once()


@pytest.mark.parametrize('failure', [False, True])
def test_orchestration_remote_retry_or_private_fallback(orchestration, failure):
    service, _, remote, _, _ = orchestration
    if failure:
        remote.side_effect = overflow.RemoteRefusal('remote command failed')
    options = {}
    record = seat_spawn.admit(service, options, card=None if failure else {'diff_ref': {'repo': '/private'}})
    assert record is None and options['_placement']['reason'] == 'local_fallback_no_remote'
    assert remote.call_count == int(failure)


@pytest.mark.parametrize('override', [False, True])
def test_orchestration_production_local_record(orchestration, monkeypatch, override):
    from registry_route_util import _Runner
    from plangraph.planner.legs import DEFAULT_LEGS, LEAD_WRITER
    from plangraph.spawner.runner import spawn_service
    service, rows, _, path, _ = orchestration
    rows['host-b']['ok'] = False
    runner = _Runner()
    runner.default_cwd = str(path.parent)
    service = spawn_service(runner, state=path.parent / 'dispatch-state')
    lead = next(leg for leg in DEFAULT_LEGS if leg.id == LEAD_WRITER)
    monkeypatch.setattr(service, '_route', lambda *args, **kwargs: SpawnPlan((lead,), (), '', (), ()))
    options = dict(leg=lead.id, override_reason='test placement fallback') if override else {}
    record = asyncio.run(service.spawn(card={'estimate_tokens': 100}, prompt='task',
        wait_seconds=None, **options))
    assert service.result(record['run_id'])['placement'] == dict(
        host='host-a', reason='local_fallback_no_remote', free_mb=8000)
    assert record['plan']['placement'] == record['placement']


def test_research_uses_orchestrate_model_policy():
    from dataclasses import replace
    from plangraph.planner.legs import DEFAULT_LEGS, LEAD_WRITER
    from plangraph.planner.route_policy import RoutePolicy

    sol = next(leg for leg in DEFAULT_LEGS if leg.id == LEAD_WRITER)
    shared = replace(sol, roles=('research', 'orchestrate'))
    for role in shared.roles:
        plan = plan_spawn({'estimate_tokens': 100}, role=role, legs=(shared,),
                          catalog_rows=(), policy=RoutePolicy(banned_families=('gpt',)))
        assert not plan.legs
        assert [(row['leg'], row['reason']) for row in plan.skipped] == [
            (shared.id, 'banned_family')]


@pytest.mark.parametrize('estimate', [400_000, 850_000, 900_000])
def test_research_admits_large_requests(estimate, monkeypatch):
    from plangraph.planner.route_policy import DEFAULT_POLICY_PATH
    monkeypatch.setenv('PLANGRAPH_ROUTE_POLICY', str(DEFAULT_POLICY_PATH))
    def available(model, **scope):
        return {'state': 'available', 'evidence': None}
    plan = plan_spawn({'estimate_tokens': estimate}, role='research',
                      leg_reader=available, catalog_rows=(), installed=lambda _: True)
    assert plan.error is None
    assert plan.first_leg.id == 'cx-gpt-6.2-sol-medium'
    assert all('research' in leg.roles and leg.max_request_tokens >= estimate for leg in plan.legs)
    assert {leg.id for leg in plan.legs} >= {
        'agy-gemini-4-hydrogen-high', 'agy-gemini-4-argon-medium',
        'opencode-go-subq-savant', 'opencode-go-deepseek-v4-flash',
        'claude-sonnet-5-5-high',
    }
    # SubQ (4M window) joins a large research route; the Claude leg still ends the rest.
    assert [leg for leg in plan.legs if leg.family != 'subq'][-1].claude_family


def test_research_refusal_names_token_limits_and_each_limited_leg(tmp_path):
    from plangraph.spawner.service import SpawnService
    def status(state):
        return lambda model, **scope: {'state': state, 'evidence': None}
    service = SpawnService(state=tmp_path, leg_reader=status('available'))
    with pytest.raises(SpawnRefused, match='max_request_tokens'):
        service.route({'estimate_tokens': 5_000_000}, role='research')  # past SubQ's 4M window
    expected = service.route({'estimate_tokens': 400_000}, role='research').legs
    service = SpawnService(state=tmp_path, leg_reader=status('limited'))
    with pytest.raises(SpawnRefused) as caught:
        service.route({'estimate_tokens': 400_000}, role='research')
    for leg in expected:
        assert f'skip {leg.id}: limited' in str(caught.value)


def test_research_uses_declared_limit_in_a_smaller_window():
    from dataclasses import replace
    from plangraph.planner.legs import DEFAULT_LEGS, LEAD_WRITER
    from plangraph.planner.routing import RouteError, route_card
    sol = next(leg for leg in DEFAULT_LEGS if leg.id == LEAD_WRITER)
    legs = (replace(sol, windows=('128k',), max_request_tokens=120_000),)
    plan = route_card({'estimate_tokens': 120_000}, legs=legs, role='research')
    assert plan.window_class == '128k'
    with pytest.raises(RouteError, match='max_request_tokens'):
        route_card({'estimate_tokens': 120_001}, legs=legs, role='research')


def test_research_web_gate_uses_resolved_harness(tmp_path):
    import json
    from plangraph.planner.legs import load_legs
    common = dict(tier='subscription', windows=['1m'], max_request_tokens=900_000,
                  trains_on_data=False, roles=['research'])
    config = tmp_path / 'legs.json'
    config.write_text(json.dumps({'legs': [
        dict(common, id='codex', harness='codex', family='gpt', web_access=True,
             model='omniroute/cx-gpt-6.2-sol-medium'),
        dict(common, id='open-code', harness='opencode', family='glm',
             model='opencode-go/glm-5.3-flash'),
    ]}))
    legs = load_legs(config)
    def available(model, **scope):
        return {'state': 'available', 'evidence': None}
    options = dict(role='research', legs=legs, leg_reader=available, catalog_rows=())
    card = {'estimate_tokens': 850_000, 'web_required': True}
    plan = plan_spawn(card, **options)
    assert [leg.id for leg in plan.legs] == ['codex']
    assert [(row['leg'], row['reason']) for row in plan.skipped] == [
        ('open-code', 'web_access_unavailable')]
    fallback = plan_spawn(card, installed=lambda client: client == 'opencode', **options)
    assert not fallback.legs
    assert {row['leg']: row['reason'] for row in fallback.skipped} == {
        'codex': 'web_access_unavailable', 'open-code': 'web_access_unavailable'}


@pytest.mark.parametrize('placed', [False, True])
@pytest.mark.parametrize('memory,swap,reason', [
    (4095, 0, 'local_min_available_mb'), (8000, 90.1, 'local_max_swap_used_pct'),
    (4096, 90, 'local_fallback_no_remote'),
])
def test_repository_review_stays_local_and_checks_orchestration_health(
        orchestration, monkeypatch, placed, memory, swap, reason):
    service, rows, remote, _, _ = orchestration
    if placed:
        monkeypatch.setenv('PLANGRAPH_PLACED_HOST', 'host-a')
    else:
        monkeypatch.delenv('PLANGRAPH_PLACED_HOST', raising=False)
    monkeypatch.setattr(overflow, 'available_memory_mb', lambda: memory)
    monkeypatch.setattr(overflow, 'swap_used_pct', lambda: swap)
    monkeypatch.setattr(overflow, 'ready_records',
                        lambda config, role: {name: rows[name] for name in config['hosts']})
    options = {'role': 'review', 'cwd': service.runner.default_cwd}
    record = service.admit_spawn(options, card={'repository_review_required': True})

    if reason == 'local_fallback_no_remote':
        assert record is None
        placement = options['_placement']
    else:
        assert record is not None and record['status'] == 'refused'
        assert record['exit_code'] == 2 and record['reason'] == reason
        placement = service.result(record['run_id'])['placement']
    assert placement == dict(host='host-a', reason=reason, free_mb=memory)
    remote.assert_not_called()
