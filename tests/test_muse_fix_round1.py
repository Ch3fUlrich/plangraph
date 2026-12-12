"""D-7190 fix round 1: the Muse seat on smart reviews, SubQ bounds while a run is alive."""
import pytest

from plangraph.planner.legs import REVIEW_MUSE, REVIEW_MUSE_META
from plangraph.planner.routing import plan_spawn
from plangraph.planner.seats import smart_review_legs
from plangraph.spawner.run_watchdog_limits import thresholds
from plangraph.spawner.stall_probe import probe_run

SUBQ = "opencode-go-subq-savant"
MUSE_GO_MODEL = "opencode-go/muse-ember-1.1-free"


def _reader(down=()):
    return lambda model, **_scope: {"state": "limited" if model in down else "available", "evidence": None}


@pytest.mark.usefixtures("fixed_catalog_rows")
@pytest.mark.parametrize("writers", [("claude",), ("gemini",)])
@pytest.mark.parametrize("down,muse", [((), REVIEW_MUSE), ((MUSE_GO_MODEL,), REVIEW_MUSE_META)])
def test_a_smart_review_is_joined_by_the_muse_seat_never_replaced(writers, down, muse, monkeypatch):
    """D-7192: the smart seat stays and the Muse seat (go leg, Meta leg as fallback) joins it."""
    monkeypatch.setenv("META_API_KEY", "test-key-not-real")
    if writers == ("gemini",):
        down = (*down, "gpt-6.2-sol-medium", "gemini-4-hydrogen-high")
    plan = plan_spawn({"estimate_tokens": 1000}, role="review", writer_families=writers,
                      leg_reader=_reader(down), catalog_rows=())
    ids = [leg.id for leg in plan.review_seats]
    assert len(ids) == 2 and ids[1] == muse and ids[0] in {leg.id for leg in plan.legs}, plan.reasons
    assert ids[0] in set(smart_review_legs()) and plan.error is None
    assert "smart_review_muse_seat" in plan.reasons and "smart_review_seat" not in plan.reasons


@pytest.mark.usefixtures("fixed_catalog_rows")
def test_a_muse_writer_gets_no_muse_seat():
    plan = plan_spawn({"estimate_tokens": 1000}, role="review", writer_families=("muse",),
                      leg_reader=_reader(), catalog_rows=())
    assert not {REVIEW_MUSE, REVIEW_MUSE_META} & {leg.id for leg in plan.review_seats}


def test_subq_long_bounds_apply_only_to_the_subq_leg():
    assert thresholds({}, role="review", leg=SUBQ)["stall_s"] == 60 * 60
    assert thresholds({}, role="review")["stall_s"] == 20 * 60


@pytest.mark.parametrize("leg", [REVIEW_MUSE, REVIEW_MUSE_META])
def test_muse_legs_get_the_long_silent_reasoning_bounds(leg):
    """Muse reasons silently for minutes before it writes (measured): same bounds as SubQ."""
    assert thresholds({}, role="review", leg=leg)["stall_s"] == thresholds({}, role="review", leg=SUBQ)["stall_s"] == 3600
    assert thresholds({}, role="review", leg=leg)["max_s"] == thresholds({}, role="review", leg=SUBQ)["max_s"]


def test_the_stall_probe_applies_the_subq_bound_while_the_run_is_alive(tmp_path):
    import os
    run = tmp_path / "runs" / "r1"
    run.mkdir(parents=True)
    log = run / "live.log"
    log.write_text("x")
    os.utime(log, (1000, 1000))
    record = dict(run_id="r1", status="running", role="review", pid=os.getpid(), live_log=str(log),
                  chosen_leg=None, attempts=[], plan=dict(legs=[dict(id=SUBQ)]))
    # 30 minutes silent: past the ordinary 20-minute review stall, inside SubQ's 60.
    event = probe_run(tmp_path, record, 1000 + 30 * 60, dry_run=True)
    assert event is None or event.get("rule") != "run-silent"
    record["plan"] = dict(legs=[dict(id="opencode-go-deepseek-v4-flash")])
    event = probe_run(tmp_path, record, 1000 + 30 * 60, dry_run=True)
    assert event and event["rule"] == "run-silent"


SUBQ_MODEL = "opencode-go/subq-savant-1.4-free"
DEEPSEEK_GO = "opencode-go-deepseek-v4-flash"


@pytest.mark.usefixtures("fixed_catalog_rows")
@pytest.mark.parametrize("down,second", [((), SUBQ), ((SUBQ_MODEL,), DEEPSEEK_GO)])
def test_d7192_second_seat_is_subq_then_deepseek(down, second):
    """A gemini-written head (witness required, so no smart seat) plans Muse + SubQ; SubQ limited -> deepseek."""
    plan = plan_spawn({"estimate_tokens": 1000, "witness_required": True}, role="review",
                      writer_families=("gemini",), leg_reader=_reader(down), catalog_rows=())
    assert [leg.id for leg in plan.review_seats] == [REVIEW_MUSE, second], plan.reasons


@pytest.mark.usefixtures("fixed_catalog_rows")
def test_d7192_a_subq_writer_gets_deepseek_as_second_seat():
    plan = plan_spawn({"estimate_tokens": 1000, "witness_required": True}, role="review",
                      writer_families=("subq",), leg_reader=_reader(), catalog_rows=())
    assert [leg.id for leg in plan.review_seats] == [REVIEW_MUSE, DEEPSEEK_GO]


def test_d7192_subq_is_refused_for_implement():
    from plangraph.planner.legs import DEFAULT_LEGS
    assert "implement" not in next(l for l in DEFAULT_LEGS if l.id == SUBQ).roles


def test_the_stall_probe_follows_the_recorded_leg_when_the_service_skipped_one_without_an_attempt(tmp_path):
    import os
    run = tmp_path / "runs" / "r1"
    run.mkdir(parents=True)
    log = run / "live.log"
    log.write_text("x")
    os.utime(log, (1000, 1000))
    # Plan [deepseek, subq]; deepseek was skipped (spent family) with no attempt row, SubQ is in flight.
    record = dict(run_id="r1", status="running", role="review", pid=os.getpid(), live_log=str(log),
                  chosen_leg=None, attempts=[], launching_leg=SUBQ,
                  plan=dict(legs=[dict(id="opencode-go-deepseek-v4-flash"), dict(id=SUBQ)]))
    event = probe_run(tmp_path, record, 1000 + 30 * 60, dry_run=True)
    assert event is None or event.get("rule") != "run-silent"
    del record["launching_leg"]  # the old guess takes the skipped first leg and fires too early
    event = probe_run(tmp_path, record, 1000 + 30 * 60, dry_run=True)
    assert event and event["rule"] == "run-silent"


@pytest.mark.parametrize("leg_id,stall", [(SUBQ, 3600), (REVIEW_MUSE, 3600), (REVIEW_MUSE_META, 3600),
                                          ("opencode-go-deepseek-v4-flash", 1200)])
def test_the_spawn_service_hands_the_leg_bounds_to_the_launch(tmp_path, monkeypatch, leg_id, stall):
    """Reverting service.py to the leg-blind limits makes this fail."""
    import asyncio
    import json
    from types import SimpleNamespace
    from plangraph.planner.legs import DEFAULT_LEGS
    from plangraph.planner.routing import SpawnPlan
    from plangraph.spawner.service import SpawnService
    chosen = next(leg for leg in DEFAULT_LEGS if leg.id == leg_id)
    plan = SpawnPlan((chosen,), (), "test", (), ())
    runner = SimpleNamespace(default_cwd=str(tmp_path), jobs={}, provider_responses={}, _tasks={}, _processes={})
    service = SpawnService(runner, state=tmp_path / "state")
    monkeypatch.setattr(service, "_annotate_spawn", lambda *a, **kw: None)

    async def prepare(*a, **kw):
        return "review fixture"
    seen = {}

    async def launch(record, leg, **kwargs):
        seen.update(stall=kwargs["watchdog"]["stall_s"], launching=record.get("launching_leg"))
        raise RuntimeError("stop after the limits were read")
    monkeypatch.setattr(service, "_prepare_leg_prompt", prepare)
    monkeypatch.setattr(service, "_launch_leg", launch)
    try:
        asyncio.run(service._spawn(card={"title": "bounds"}, role="review", writer_families=["openai"],
                                   _plan=plan, wait_seconds=None))
    except RuntimeError:
        pass
    assert seen == dict(stall=stall, launching=leg_id)
