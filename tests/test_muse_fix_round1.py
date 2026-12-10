"""D-7190 fix round 1: the Muse seat on smart reviews, SubQ bounds while a run is alive."""
import pytest

from plangraph.planner.legs import REVIEW_MUSE, REVIEW_MUSE_META
from plangraph.planner.routing import plan_spawn
from plangraph.spawner.run_watchdog_limits import thresholds
from plangraph.spawner.stall_probe import probe_run

SUBQ = "opencode-go-subq-savant"


def _reader(down=()):
    return lambda model, **_scope: {"state": "limited" if model in down else "available", "evidence": None}


@pytest.mark.usefixtures("fixed_catalog_rows")
@pytest.mark.parametrize("writers", [("claude",), ("gemini",)])
def test_a_smart_review_is_one_smart_seat_whose_fallback_pair_holds_the_muse_seat(writers):
    """D-6652 f10 exemption: a smart seat stands alone; a bounded stop falls to the Muse + deepseek pair."""
    from plangraph.planner.seats import complete_weak_review_pair
    plan = plan_spawn({"estimate_tokens": 1000}, role="review", writer_families=writers,
                      leg_reader=_reader(), catalog_rows=())
    assert "smart_review_seat" in plan.reasons and len(plan.review_seats) == 1
    pair = [leg.id for leg in complete_weak_review_pair(plan.legs)]
    assert pair[0] in (REVIEW_MUSE, REVIEW_MUSE_META) and len(pair) == 2


@pytest.mark.usefixtures("fixed_catalog_rows")
def test_a_muse_writer_gets_no_muse_seat():
    plan = plan_spawn({"estimate_tokens": 1000}, role="review", writer_families=("muse",),
                      leg_reader=_reader(), catalog_rows=())
    assert not {REVIEW_MUSE, REVIEW_MUSE_META} & {leg.id for leg in plan.review_seats}


def test_subq_long_bounds_apply_only_to_the_subq_leg():
    assert thresholds({}, role="review", leg=SUBQ)["stall_s"] == 60 * 60
    assert thresholds({}, role="review")["stall_s"] == 20 * 60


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
