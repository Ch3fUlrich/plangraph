"""Production writers use Sol then agy; explicit disabled writers are refused."""
import asyncio

import pytest

pytestmark = pytest.mark.usefixtures("fixed_catalog_rows")

from plangraph.planner.legs import DEFAULT_LEGS, WRITER_ORDER
from plangraph.planner.routing import SpawnRefused, plan_spawn
from plangraph.spawner.service import SpawnService


@pytest.mark.parametrize('leg', [l for l in DEFAULT_LEGS
                               if 'implement' not in l.roles and l.disabled is None])
def test_disabled_writer_refusal(tmp_path, leg):
    with pytest.raises(SpawnRefused, match=r'writer disabled \(D-3828\)'):
        asyncio.run(SpawnService(state=tmp_path).spawn(
            card={'estimate_tokens': 100}, leg=leg.id,
            override_reason='writer policy regression', dry_run=True))


def test_sol_xhigh_then_agy_fallback_and_all_limited_refused():
    assert WRITER_ORDER == (
        'cx-gpt-6.2-sol-medium', 'cx-gpt-6.2-astra', 'agy-gemini-4-hydrogen-high',
        'opencode-deepseek-v4.1-flash-free', 'opencode-go-deepseek-v4-flash',
        'opencode-go-muse-ember', 'opencode-go-glm-5.3-flash',
    )
    plan = plan_spawn({'estimate_tokens': 100}, role='implement')
    from test_route_free_first import WRITERS
    assert [l.id for l in plan.legs] == WRITERS
    limited = plan_spawn({'estimate_tokens': 100}, role='implement',
                         leg_reader=lambda *a, **kw: {'state': 'limited', 'evidence': {'status': 429}})
    assert not limited.legs


def test_sol_only_and_no_fallback():
    # Keep main's test name and exhaustion coverage under the merged writer order.
    assert WRITER_ORDER[0] == 'cx-gpt-6.2-sol-medium'
    plan = plan_spawn({'estimate_tokens': 100}, role='implement')
    from test_route_free_first import WRITERS
    assert [l.id for l in plan.legs] == WRITERS
    limited = plan_spawn({'estimate_tokens': 100}, role='implement',
                         leg_reader=lambda *a, **kw: {'state': 'limited', 'evidence': {'status': 429}})
    assert not limited.legs
