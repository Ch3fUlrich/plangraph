import asyncio
import json
import sqlite3

import pytest

from historical_legs import without_d4196

from plangraph.planner.legs import DEFAULT_LEGS, LEAD_WRITER
from plangraph.planner.routing import plan_spawn
from plangraph.spawner.cli import main
from plangraph.spawner.mcp import MCPSpawnerServer

pytestmark = pytest.mark.usefixtures("fixed_catalog_rows")

CARD = {'estimate_tokens': 1000}
WRITERS = tuple(l for l in without_d4196() if 'implement' in l.roles)
LEAD = next(l for l in WRITERS if l.id == LEAD_WRITER)


def test_historical_writers_keep_other_disables():
    assert next(l for l in without_d4196() if l.id == 'qodercli-qwen3.8-flash').disabled
    assert not any(l.disabled is None and 'D-3950' in (original.disabled or '')
                   for l in WRITERS for original in DEFAULT_LEGS if original.id == l.id)


def rows():
    return {l.model: {'aa_intelligence': 40 + i * 10,
                     'cost_per_task_usd': 0, 'pool_burn_weight': 0}
            for i, l in enumerate(WRITERS)}


def test_disabled_writer_never_routed():
    from dataclasses import replace
    disabled_writer = replace(LEAD, id='disabled-test-writer', disabled='synthetic disable')
    legs = (*DEFAULT_LEGS, disabled_writer)
    disabled = {l.id for l in legs if l.disabled and 'implement' in l.roles}
    assert disabled
    plan = plan_spawn(CARD, role='implement', benchmark=rows(), legs=legs)
    assert plan.legs and not disabled & {l.id for l in plan.legs}


@pytest.mark.parametrize('gemini_tier', ['free', 'subscription'])
def test_tier_first_and_swap(monkeypatch, gemini_tier):
    from mechanics_legs import install_fallthrough_legs
    writers = tuple(l for l in install_fallthrough_legs(monkeypatch) if 'implement' in l.roles)
    data = {l.model: {'aa_intelligence': 40 + i * 10,
                     'cost_per_task_usd': 0, 'pool_burn_weight': 0}
            for i, l in enumerate(writers)}
    # Sol keeps its prefix; Hydrogen high follows Sol; remaining legs follow cost tiers.
    catalog = () if gemini_tier == 'free' else ({'id': 'agy/gemini-4-neon-medium', 'tier': gemini_tier},)
    plan = plan_spawn(CARD, role='implement', benchmark=data, catalog_rows=catalog)
    free_head = ('openrouter-free', 'opencode-glm-5.3-flash-free')
    sub_tail = ('mimo-v2.6-flash', 'agy-gemini-4-neon-medium')
    expected = (
        'cx-gpt-6.2-sol-medium', 'cx-gpt-6.2-astra', 'agy-gemini-4-hydrogen-high',
        'opencode-deepseek-v4.1-flash-free', 'opencode-go-deepseek-v4-flash',
        'opencode-go-muse-ember', 'opencode-go-glm-5.3-flash',
        *free_head, 'omniroute-muse-spark', 'omniroute-deepseek-flash', 'mimo-v2.6-pro', *sub_tail, 'deepseek')
    assert tuple(l.id for l in plan.legs) == expected
    data[writers[1].model], data[writers[2].model] = data[writers[2].model], data[writers[1].model]
    swapped = plan_spawn(CARD, role='implement', benchmark=data, catalog_rows=catalog)
    a, b = expected.index('openrouter-free'), expected.index('opencode-glm-5.3-flash-free')
    reordered = list(expected)
    reordered[a], reordered[b] = reordered[b], reordered[a]
    assert tuple(l.id for l in swapped.legs) == tuple(reordered)


def test_candidate_json_and_limit(monkeypatch):
    from mechanics_legs import install_fallthrough_legs
    writers = tuple(l for l in install_fallthrough_legs(monkeypatch) if 'implement' in l.roles)
    evidence = {'status': 429, 'body': 'quota exhausted'}
    def reader(model, **kwargs):
        return {'state': 'limited' if model == writers[6].model else 'ok',
                'evidence': evidence if model == writers[6].model else None}
    data = {l.model: {'aa_intelligence': 40, 'cost_per_task_usd': 0, 'pool_burn_weight': 0} for l in writers}
    del data[writers[0].model]
    plan = plan_spawn(CARD, role='implement', benchmark=data, leg_reader=reader, catalog_rows=())
    assert plan.first_leg == LEAD  # D-5206: designated effort-qualified writer.
    assert writers[6] not in plan.legs
    candidates = {c['leg']: c for c in plan.to_dict()['candidates']}
    assert candidates[writers[0].id]['u_core'] is None
    assert candidates[writers[0].id]['p_source'] == 'prior'
    assert isinstance(candidates[writers[5].id]['u_core'], float)
    assert candidates[writers[5].id]['p_source'] == 'measured'
    assert candidates[writers[6].id]['reason'] == 'limited'
    assert candidates[writers[6].id]['evidence'] == evidence
    assert candidates[writers[6].id]['tier'] == writers[6].tier


@pytest.mark.parametrize('probe', [test_tier_first_and_swap, test_candidate_json_and_limit])
def test_exact_tier_checks_ignore_ambient_catalog(monkeypatch, probe):
    def ambient_catalog():
        pytest.fail('exact-tier checks must not read the host catalog')

    monkeypatch.setattr('plangraph.routing_support.resolver.get_catalog_models', ambient_catalog)
    if probe is test_tier_first_and_swap:
        for tier in ('free', 'subscription'):
            probe(monkeypatch, tier)
    else:
        probe(monkeypatch)


def test_default_database_cli_mcp(tmp_path, monkeypatch, capsys):
    path = tmp_path / 'bench.sqlite'
    with sqlite3.connect(path) as conn:
        conn.execute('CREATE TABLE catalog_benchmarks (model_id TEXT, aa_intelligence REAL, cost_per_task_usd REAL, pool_burn_weight REAL)')
        conn.executemany('INSERT INTO catalog_benchmarks VALUES (?, ?, ?, ?)',
                         [(model, r['aa_intelligence'], 0, 0) for model, r in rows().items()])
    monkeypatch.setenv('PLANGRAPH_CATALOG_DB', str(path))
    assert main(['--state', str(tmp_path), 'route', '--card', json.dumps(CARD), '--json']) == 0
    cli = json.loads(capsys.readouterr().out)
    mcp = asyncio.run(MCPSpawnerServer(state=tmp_path).call_tool('plangraph_agent_route', {'card': CARD}))
    for result in (cli, mcp):
        assert result['first_leg']['id'] == LEAD_WRITER
        assert result['p_source'] == 'benchmark'
        for candidate in result['candidates']:
            reason = candidate.get('reason', '')
            unmeasured = (reason.startswith('disabled:')
                          or reason in ('claude_requires_gpt_and_hydrogen_limits', 'claude_requires_codex_limited'))
            assert candidate['p_source'] == ('prior' if unmeasured else 'measured')
            score = candidate['u_core']
            assert score is None if unmeasured else isinstance(score, float)
