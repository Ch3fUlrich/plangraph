"""Writer and review order, including the D-7209 all-role Claude fallback."""
import pytest

from plangraph.planner.legs import (DEFAULT_LEGS, REVIEW_ORDER, REVIEW_REQUIRED, REVIEW_SEAT_LEGS, SONNET_WRITER,
                                    SONNET_WRITER_HARD, SONNET_WRITERS, explicit_only_skips)
from plangraph.planner.route_policy import RoutePolicy
from plangraph.planner.routing import plan_spawn
from plangraph.routing_support.leg_state import LegStateStore

pytestmark = pytest.mark.usefixtures("fixed_catalog_rows")
BY_ID = {leg.id: leg for leg in DEFAULT_LEGS}
REQUIRED_MODELS = {BY_ID[leg_id].model for leg_id in REVIEW_REQUIRED}
SEAT_MODELS = {BY_ID[leg_id].model for leg_id in REVIEW_SEAT_LEGS}
MUSE, META, SUBQ, DEEPSEEK_GO = ("opencode-go-muse-ember", "opencode-meta-muse-ember",
                                 "opencode-go-subq-savant", "opencode-go-deepseek-v4-flash")
AGY_SONNET = "agy-claude-sonnet-5-5-high"
AGY_OPUS = "agy-claude-opus-5-5-high"
SUBSCRIPTION_SONNET = "claude-sonnet-5-5-high"


def reader(down=()):
    return lambda model, **_scope: {"state": "limited" if model in down else "available", "evidence": None}


def implement(card=None, down=()):
    return plan_spawn(dict(estimate_tokens=1000, **(card or {})), role="implement",
                      leg_reader=reader(down), catalog_rows=())


def review(card=None, writers=("gpt",), down=()):
    return plan_spawn(dict(estimate_tokens=1000, **(card or {})), role="review", writer_families=writers,
                      leg_reader=reader(down), catalog_rows=())


CODEX = {"cx-gpt-6.2-sol-medium", "omniroute/cx-gpt-6.2-sol-medium"}
HYDROGEN = {"gemini-4-hydrogen-high", "gemini-4-hydrogen-medium"}
FIRST_CHOICES_OUT = CODEX | HYDROGEN


@pytest.mark.parametrize("role", ("implement", "research", "review", "orchestrate"))
@pytest.mark.parametrize("down", (set(), CODEX, HYDROGEN, FIRST_CHOICES_OUT))
def test_d7209_claude_is_an_all_role_fallback(role, down):
    plan = plan_spawn({"estimate_tokens": 1000}, role=role, writer_families=("gpt",),
                      leg_reader=reader(down), catalog_rows=(), installed=lambda _: True)
    assert [leg.id for leg in plan.legs if leg.claude_family] == (
        [AGY_SONNET, AGY_OPUS, SUBSCRIPTION_SONNET] if down == FIRST_CHOICES_OUT else [])


def test_d7209_claude_review_fence_applies_when_both_preferred_models_are_out():
    assert not any(leg.claude_family for leg in review(writers=("claude",), down=FIRST_CHOICES_OUT).legs)


@pytest.mark.parametrize("model", ("claude-sonnet-5-5", "claude-opus-5-5"))
def test_d7209_antigravity_claude_quota_is_independent_of_hydrogen(tmp_path, model):
    store = LegStateStore(tmp_path / "legs.sqlite")

    def route(now):
        return plan_spawn({"estimate_tokens": 1000}, role="implement", leg_reader=store,
                          now=now, catalog_rows=(), installed=lambda _: True)

    store.record_provider_response(f"agy/{model}-high", 429, "quota",
                                   {"Retry-After": "60"}, "fixture", now=100)
    assert store.leg_status("agy/gemini-4-hydrogen-high", now=101)["state"] != "limited"
    assert "agy-gemini-4-hydrogen-high" in {leg.id for leg in route(101).legs}
    store.record_provider_response("agy/gemini-4-hydrogen-high", 429, "quota",
                                   {"Retry-After": "120"}, "fixture", now=110)
    store.record_provider_response("omniroute/cx-gpt-6.2-sol-medium", 429, "quota",
                                   {"Retry-After": "120"}, "fixture", now=110)
    assert store.leg_status(f"agy/{model}-medium", now=111)["state"] == "limited"
    assert store.leg_status(f"agy/{model}-high", now=160)["state"] != "limited"
    assert {leg.id for leg in route(160).legs if leg.claude_family} == {
        AGY_SONNET, AGY_OPUS, SUBSCRIPTION_SONNET}


def test_agy_quota_states_share_the_gemini_pool(tmp_path):
    store = LegStateStore(tmp_path / "legs.sqlite")
    store.record_harness_limit("agy/gemini-4-argon-low", "HTTP 429: quota reached", "fixture", now=100)
    gemini = {"agy-gemini-4-argon-low", "agy-gemini-4-argon-medium",
              "agy-gemini-4-hydrogen-high", "agy-gemini-4-hydrogen-medium"}
    for role in ("review", "research"):
        plan = plan_spawn({"estimate_tokens": 1000}, role=role, writer_families=("gpt",),
                          leg_reader=store, now=101, catalog_rows=())
        assert plan.agy_quota_states["agy:gemini-4-argon"] == plan.agy_quota_states["agy:gemini-4-hydrogen"]
        assert plan.agy_quota_states["agy:gemini-4-argon"]["state"] == "limited"
        assert {entry["leg"] for entry in plan.skipped if entry["reason"] == "limited"} >= gemini
        assert gemini.isdisjoint(leg.id for leg in plan.legs)


def test_with_codex_serving_implement_never_returns_a_claude_leg():
    for card in ({}, {"hard": True}, {"risk_tags": ["secrets"]}):
        plan = implement(card)
        assert (plan.first_leg.id, plan.first_leg.harness) == ("cx-gpt-6.2-sol-medium", "codex"), card
        assert not any(leg.claude_family or leg.family == "claude" for leg in plan.legs), card
        assert "codex_limited" not in plan.reasons
    # Hydrogen alone being limited does not admit Claude either.
    assert not any(leg.claude_family for leg in implement(down={"gemini-4-hydrogen-high"}).legs)


def test_implement_route_unchanged_gpt_first():
    plan = plan_spawn({"estimate_tokens": 1000}, role="implement", leg_reader=reader(),
                      catalog_rows=(), installed=lambda _: True)
    assert (plan.first_leg.id, plan.first_leg.harness) == ("cx-gpt-6.2-sol-medium", "codex")
    assert all(not leg.claude_family for leg in plan.legs)


def test_with_codex_limited_implement_returns_sonnet_high_with_reason_codex_limited():
    assert not any(leg.claude_family for leg in implement(down=CODEX).legs)
    plan = implement(down=FIRST_CHOICES_OUT)
    assert (plan.first_leg.id, plan.first_leg.harness, plan.first_leg.effort) == (
        AGY_SONNET, "agy", "high")
    assert "codex_limited" in plan.reasons
    assert SONNET_WRITER_HARD not in [leg.id for leg in plan.legs]


def test_the_run_record_carries_reason_codex_limited(tmp_path):
    import asyncio

    from plangraph.spawner.service import SpawnService
    for down, expected in ((FIRST_CHOICES_OUT, "codex_limited"), (CODEX, None), ((), None)):
        service = SpawnService(state=tmp_path, leg_reader=reader(down))
        record = asyncio.run(service.spawn(card={"estimate_tokens": 1000}, prompt="x", role="implement",
                                           dry_run=True))
        assert record.get("route_reason") == expected, down


def test_the_route_returns_to_codex_when_codex_serves_again(tmp_path):
    from plangraph.routing_support.leg_state import LegStateStore
    store = LegStateStore(tmp_path / "legs.sqlite")
    card = {"estimate_tokens": 1000}
    def route(now):
        return plan_spawn(card, role="implement", leg_reader=store, now=now, catalog_rows=())

    assert route(100).first_leg.id == "cx-gpt-6.2-sol-medium"
    store.record_provider_response("omniroute/cx-gpt-6.2-sol-medium", 429, "quota",
                                   {"Retry-After": "60"}, "fixture", now=100)
    still_serving = route(110)
    assert "agy-gemini-4-hydrogen-high" in {leg.id for leg in still_serving.legs}
    assert not any(leg.claude_family for leg in still_serving.legs)
    store.record_provider_response("agy/gemini-4-hydrogen-high", 429, "quota",
                                   {"Retry-After": "120"}, "fixture", now=110)
    assert route(110).first_leg.id == AGY_SONNET
    assert route(161).first_leg.id == "cx-gpt-6.2-sol-medium"


def test_a_hard_card_gets_sonnet_xhigh_first_while_codex_is_limited():
    plan = implement({"hard": True}, down=FIRST_CHOICES_OUT)
    assert [(leg.id, leg.effort) for leg in plan.legs if leg.claude_family] == [
        (AGY_SONNET, "high"), (AGY_OPUS, "high"),
        (SONNET_WRITER_HARD, "xhigh"), (SONNET_WRITER, "high")]
    assert set(SONNET_WRITERS) <= {leg.id for leg in plan.legs}
    with pytest.raises(Exception, match="hard must be boolean"):
        implement({"hard": "yes"})


def test_review_route_returns_the_two_required_opencode_seats_with_tools():
    plan = review({"repository_review_required": True})
    assert [leg.id for leg in plan.review_seats] == list(REVIEW_REQUIRED)
    assert all(leg.harness == "opencode" and leg.tool_mode == "tools" for leg in plan.review_seats)
    assert [leg.id for leg in plan.legs[:2]] == list(REVIEW_REQUIRED) == [MUSE, SUBQ]
    assert list(REVIEW_ORDER[:4]) == [MUSE, META, SUBQ, DEEPSEEK_GO]  # D-7192 slots with their substitutes
    assert not any(leg.claude_family for leg in plan.legs)


def test_review_needs_two_seats_on_a_standard_head_too():
    plan = review()
    assert len(plan.review_seats) == 2 and plan.error is None


def test_review_route_excludes_neon_on_operator_cost_hold():
    neon = "agy-gemini-4-neon-medium"
    plan = review({"risk_tags": ["auth"]})
    assert neon not in {leg.id for leg in (*plan.legs, *plan.review_seats)}
    skipped = next(row for row in plan.skipped if row["leg"] == neon)
    assert skipped["reason"] == "disabled: D-6957 operator cost hold"


def test_review_route_agy_sonnet_before_subscription():
    plan = review({"risk_tags": ["auth"]}, down=FIRST_CHOICES_OUT)
    index = REVIEW_ORDER.index(SUBSCRIPTION_SONNET)
    assert REVIEW_ORDER[index - 2:index] == (AGY_SONNET, AGY_OPUS)
    assert (plan.first_leg.id, plan.first_leg.harness) == (AGY_SONNET, "agy")
    assert plan.review_seats[0] == plan.first_leg
    assert plan.seat_coverage[0] == {"leg": AGY_SONNET, "covers": ["openai"]}
    assert [leg.id for leg in plan.legs if leg.claude_family] == [AGY_SONNET, AGY_OPUS, SUBSCRIPTION_SONNET]
    assert AGY_SONNET not in {row["leg"] for row in explicit_only_skips("review")}


def test_review_route_subscription_when_agy_sonnet_limited(tmp_path):
    store = LegStateStore(tmp_path / "legs.sqlite")
    for model in ("omniroute/cx-gpt-6.2-sol-medium", "agy/gemini-4-hydrogen-high"):
        store.record_provider_response(model, 429, "quota", {"Retry-After": "120"}, "fixture", now=100)
    store.record_provider_response("agy:claude-sonnet-5-5", 429, "quota",
                                   {"Retry-After": "60"}, "fixture", now=100)
    card = {"estimate_tokens": 1000, "risk_tags": ["auth"]}

    def route(now):
        return plan_spawn(card, role="review", writer_families=("gpt",),
                          leg_reader=store, now=now, catalog_rows=(), installed=lambda _: True)

    assert route(101).first_leg.id == AGY_OPUS
    store.record_provider_response("agy:claude-opus-5-5", 429, "quota",
                                   {"Retry-After": "60"}, "fixture", now=102)
    limited = route(103)
    assert (limited.first_leg.id, limited.first_leg.harness) == (SUBSCRIPTION_SONNET, "claude")
    assert limited.review_seats[0] == limited.first_leg
    assert limited.seat_coverage[0]["leg"] == SUBSCRIPTION_SONNET
    blocked = next(row for row in limited.skipped if row["leg"] == AGY_SONNET)
    assert blocked["evidence"]["status"] == 429
    assert route(160).first_leg.id == AGY_SONNET


def test_review_route_subscription_when_agy_client_missing():
    plan = plan_spawn({"estimate_tokens": 1000, "risk_tags": ["auth"]}, role="review",
                      writer_families=("gpt",), leg_reader=reader(CODEX), catalog_rows=(),
                      installed=lambda name: name != "agy")
    assert (plan.first_leg.id, plan.first_leg.harness) == (SUBSCRIPTION_SONNET, "claude")
    assert any(row["leg"] == AGY_SONNET and row["reason"] == "client_missing" for row in plan.skipped)


def test_review_route_does_not_use_subscription_for_a_paused_agy_client():
    plan = plan_spawn({"estimate_tokens": 1000, "risk_tags": ["auth"]}, role="review",
                      writer_families=("gpt",), leg_reader=reader(), catalog_rows=(),
                      policy=RoutePolicy(paused_harnesses={"agy": ()}), installed=lambda _: True)
    assert not any(leg.claude_family for leg in plan.legs)


def test_a_credential_tagged_diff_gets_the_claude_seat():
    for card in ({"risk_tags": ["secrets"]}, {"risk_tags": ["auth"]}, {"paths": ["src/auth/session.rs"]}):
        assert not any(leg.claude_family for leg in review(card).legs)
        plan = review(card, down=FIRST_CHOICES_OUT)
        assert plan.first_leg.id == AGY_SONNET, card
    assert not any(leg.claude_family for leg in review().legs)


def test_a_credential_diff_keeps_both_required_seats_and_adds_sonnet():
    # SubQ trains on data (prompts retained): a secrets-tagged head gives its slot to the deepseek substitute.
    for card, second in (({"risk_tags": ["secrets"]}, DEEPSEEK_GO), ({"paths": ["src/auth/session.rs"]}, SUBQ)):
        plan = review(card, down=FIRST_CHOICES_OUT)
        ids = [leg.id for leg in plan.review_seats]
        assert ids == [AGY_SONNET, MUSE, second] and plan.error is None, (card, ids)
    # A deepseek-written credential diff fences that required seat; the other stays beside Sonnet.
    plan = review({"risk_tags": ["secrets"]}, writers=("deepseek",), down=FIRST_CHOICES_OUT)
    ids = [leg.id for leg in plan.review_seats]
    assert ids[0] == AGY_SONNET and MUSE in ids and SUBQ not in ids and DEEPSEEK_GO not in ids
    plan_muse = review({"risk_tags": ["secrets"]}, writers=("muse",), down=FIRST_CHOICES_OUT)
    ids_muse = [leg.id for leg in plan_muse.review_seats]
    assert ids_muse == [AGY_SONNET, DEEPSEEK_GO]
    # Without a credential tag the seats stay the two required ones.
    assert [leg.id for leg in review().review_seats] == list(REVIEW_REQUIRED)


def test_the_claude_seat_serves_only_when_both_required_seats_and_their_substitutes_are_out():
    assert not any(leg.claude_family for leg in review(down=REQUIRED_MODELS).legs)  # substitutes still serve
    assert not any(leg.claude_family for leg in review(down=SEAT_MODELS - {BY_ID[DEEPSEEK_GO].model}).legs)
    assert not any(leg.claude_family for leg in review(down=SEAT_MODELS).legs)
    assert [leg.id for leg in review(down=SEAT_MODELS | FIRST_CHOICES_OUT).legs if leg.claude_family] == [
        AGY_SONNET, AGY_OPUS, SUBSCRIPTION_SONNET]
    # A witness-required deepseek-written diff fences one required seat; its older route stays in force.
    plan = review({"witness_required": True}, writers=("deepseek",))
    assert plan.legs[0].id == MUSE
    assert not any(leg.claude_family for leg in plan.legs)
    # A claude-written diff never gets the Claude seat, even with both required seats out.
    assert not any(leg.claude_family for leg in review(writers=("claude",), down=REQUIRED_MODELS).legs)


def test_f10_routes_one_independent_smart_seat_joined_by_muse_on_ordinary_heads():
    for writer, down, expected in (("claude", set(), "agy-gemini-4-hydrogen-high"),
                                   ("gemini", FIRST_CHOICES_OUT, AGY_SONNET),
                                   ("deepseek", FIRST_CHOICES_OUT, AGY_SONNET)):
        plan = review(writers=(writer,), down=down)
        assert plan.error is None
        assert [leg.id for leg in plan.review_seats] == [expected, MUSE]  # D-7192: Muse joins, never replaces
        assert plan.first_leg.id == expected
        assert plan.seat_coverage[0]["covers"]
        assert all(leg.family != writer for leg in plan.legs)


def test_f10_limited_hydrogen_routes_the_complete_weak_pair():
    plan = review(writers=("claude",), down={"gemini-4-hydrogen-high"})
    assert plan.error is None
    assert [leg.id for leg in plan.review_seats] == list(REVIEW_REQUIRED)
    assert [leg.id for leg in plan.legs[:2]] == list(REVIEW_REQUIRED)


def test_muse_ember_required_seat_and_order():
    by_id = {leg.id: leg for leg in DEFAULT_LEGS}
    assert "opencode-go-muse-ember" in by_id
    assert "opencode-meta-muse-ember" in by_id
    assert by_id["opencode-go-muse-ember"].model == "opencode-go/muse-ember-1.1-free"
    assert by_id["opencode-meta-muse-ember"].model == "meta/muse-ember-1.1"
    assert set(REVIEW_REQUIRED) == {MUSE, SUBQ}  # D-7192: Meta Muse and deepseek flash are the slot substitutes
    # opencode-go-muse-ember precedes both deepseek flash legs; meta fallback sits right after it.
    assert REVIEW_ORDER.index("opencode-go-muse-ember") < REVIEW_ORDER.index("opencode-go-deepseek-v4-flash")
    assert REVIEW_ORDER.index("opencode-go-muse-ember") < REVIEW_ORDER.index("opencode-deepseek-v4.1-flash-free")
    assert REVIEW_ORDER.index("opencode-meta-muse-ember") == REVIEW_ORDER.index(MUSE) + 1
    assert REVIEW_ORDER.index("opencode-meta-muse-ember") < REVIEW_ORDER.index("opencode-deepseek-v4.1-flash-free")

    # Non-meta writer gets a muse seat; meta/muse writers get none.
    plan = review({"repository_review_required": True}, writers=("gpt",))
    assert any(leg.family == "muse" and leg.id == "opencode-go-muse-ember" for leg in plan.review_seats)
    for writer in ("meta", "muse", "opencode-go/muse-ember-1.1-free", "meta/muse-ember-1.1"):
        meta_plan = review({"repository_review_required": True}, writers=(writer,))
        assert not any(leg.family == "muse" for leg in (*meta_plan.legs, *meta_plan.review_seats)), writer


def test_meta_muse_ember_fallback_requires_key_and_skips_cleanly_without_it(tmp_path, monkeypatch):
    # Without META_API_KEY or meta-api.key, the fallback leg is skipped with a named reason and never fails.
    plan = review({"repository_review_required": True}, writers=("gpt",),
                  down={"opencode-go/muse-ember-1.1-free"})
    assert plan.error is None
    skipped = {row["leg"]: row["reason"] for row in plan.skipped}
    assert skipped["opencode-meta-muse-ember"] == "missing_key: META_API_KEY"
    assert "opencode-meta-muse-ember" not in [leg.id for leg in plan.legs]

    # With a 0600 meta-api.key file and go leg limited, the meta fallback routes as the muse seat.
    key_dir = tmp_path / "xdg-config" / "plangraph"
    key_dir.mkdir(parents=True)
    key_dir.chmod(0o700)
    key_file = key_dir / "meta-api.key"
    key_file.write_text("synthetic-meta-test-key\n", encoding="utf-8")
    key_file.chmod(0o600)
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path / "xdg-config"))

    fallback = review({"repository_review_required": True}, writers=("gpt",),
                      down={"opencode-go/muse-ember-1.1-free"})
    assert fallback.error is None
    assert "opencode-meta-muse-ember" in [leg.id for leg in fallback.legs]
    assert "opencode-meta-muse-ember" in [leg.id for leg in fallback.review_seats]
    assert fallback.first_leg.id == "opencode-meta-muse-ember"


def test_glm_53_flash_retired_from_all_routes(tmp_path):
    import asyncio
    from pathlib import Path
    import pytest
    from plangraph.catalog_data import SEED_MODELS
    from plangraph.planner.legs import DEFAULT_LEGS, REVIEW_ORDER, REVIEW_REQUIRED, WRITER_ORDER
    from plangraph.planner.route_policy import load_route_policy
    from plangraph.planner.routing import SpawnRefused, plan_spawn
    from plangraph.routing_support.catalog_seed import (
        OPERATOR_REVIEW_CHEAP_LEGS, OPERATOR_ROUTE_ORDERS, SEED_ROUTE_LEGS,
    )
    from plangraph.spawner.service import SpawnService

    glm_leg = next(leg for leg in DEFAULT_LEGS if leg.id == "opencode-go-glm-5.3-flash")
    assert glm_leg.disabled == "D-7190: owner retired glm-5.3-flash 2026-12-10; never remove (D-3828)"
    assert glm_leg.expires is None

    # route() never returns a glm-5.3-flash leg for any role.
    svc = SpawnService(state=tmp_path, leg_reader=lambda *a, **kw: {"state": "available", "evidence": None})
    for role in ("implement", "review", "research", "orchestrate"):
        for card in ({"estimate_tokens": 1000}, {"estimate_tokens": 1000, "risk": "low", "is_pure_doc": True}):
            if role == "orchestrate":
                continue
            plan = svc.route(card, role=role, writer_families=("gpt",) if role == "review" else ())
            assert not any("glm-5.3-flash" in leg.id or "glm-5.3-flash" in leg.model
                           for leg in (*plan.legs, *plan.review_seats)), (role, card)

    # Explicit spawn pinned to it refuses with the D-3828 disabled reason.
    with pytest.raises(SpawnRefused, match=r"D-7190: owner retired glm-5\.3-flash 2026-12-10; never remove \(D-3828\)"):
        asyncio.run(svc.spawn(card={"estimate_tokens": 1000}, leg="opencode-go-glm-5.3-flash",
                              override_reason="retirement probe", dry_run=True))

    # No required-pair, order, or policy list names it.
    assert "opencode-go-glm-5.3-flash" not in REVIEW_REQUIRED
    assert "opencode-go-glm-5.3-flash" not in REVIEW_ORDER
    assert "opencode-go-glm-5.3-flash" not in WRITER_ORDER
    assert "opencode-go-glm-5.3-flash" not in OPERATOR_REVIEW_CHEAP_LEGS
    assert "opencode-go-glm-5.3-flash" not in OPERATOR_ROUTE_ORDERS["implement"]
    for rows in OPERATOR_ROUTE_ORDERS["review"].values():
        assert "opencode-go-glm-5.3-flash" not in rows
    assert all(row["model_id"] != "opencode-go/glm-5.3-flash" for row in SEED_ROUTE_LEGS)
    from plangraph.planner.route_policy import opencode_repository_review
    assert not opencode_repository_review(glm_leg)

    # Catalog row stays retired with D-3828.
    row = next(r for r in SEED_MODELS if r["model_id"] == "opencode-go/glm-5.3-flash")
    assert row["status"] == "retired" and row["available"] == 0
    assert "D-7190" in (row["unavailable_reason"] or "") and "D-3828" in (row["unavailable_reason"] or "")

    # Non-test source files in src/ and rust/ mention glm-5.3-flash only in disabled legs and retired catalog rows.
    repo_root = Path(__file__).resolve().parents[1]
    allowed = {
        repo_root / "src/plangraph/planner/legs.py",
        repo_root / "src/plangraph/catalog_data.py",
    }
    hits = []
    for base_dir in (repo_root / "src", repo_root / "rust"):
        for path in base_dir.rglob("*"):
            if not path.is_file() or path.suffix not in {".py", ".rs", ".json"}:
                continue
            name = path.name
            if name.endswith("_tests.rs") or name.endswith("_fixture.rs") or "tests" in path.parts:
                continue
            text = path.read_text(encoding="utf-8", errors="replace")
            if "glm-5.3-flash" in text and path not in allowed:
                hits.append(str(path.relative_to(repo_root)))
    assert hits == [], hits


def test_subq_savant_large_context_research_and_audit_leg(tmp_path):
    import asyncio
    from types import SimpleNamespace
    import pytest
    from plangraph.planner.legs import DEFAULT_LEGS, REVIEW_REQUIRED, WRITER_ORDER
    from plangraph.planner.routing import SpawnRefused, plan_spawn
    from plangraph.review.family import model_family
    from plangraph.routing_support.leg_state import LegStateStore
    from plangraph.routing_support.resolver import detect_model_family
    from plangraph.spawner.exit_outcome import fallthrough_reason
    from plangraph.spawner.run_watchdog_limits import thresholds
    from plangraph.spawner.service import SpawnService

    assert model_family("subq-savant-1.4-free") == "subq"
    assert model_family("opencode-go/subq-savant-1.4-free") == "subq"
    assert detect_model_family("opencode-go/subq-savant-1.4-free") == "subq"

    subq = next(leg for leg in DEFAULT_LEGS if leg.id == "opencode-go-subq-savant")
    assert subq.model == "opencode-go/subq-savant-1.4-free"
    assert subq.family == "subq"
    assert subq.roles == ("research", "review")
    assert subq.benchmark_optional is True
    assert subq.max_request_tokens == 4194304
    assert subq.id in REVIEW_REQUIRED  # D-7192: SubQ holds the second required review slot
    assert subq.id not in WRITER_ORDER

    # Long stall bound compared to ordinary review legs.
    assert thresholds(role="review", leg=subq)["stall_s"] > thresholds(role="review")["stall_s"]
    assert thresholds(role="review", leg=subq)["stall_s"] >= 3600

    # Refused for implement.
    svc = SpawnService(state=tmp_path, leg_reader=lambda *a, **kw: {"state": "available", "evidence": None})
    with pytest.raises(SpawnRefused, match=r"writer disabled \(D-3828\)"):
        asyncio.run(svc.spawn(card={"estimate_tokens": 20000}, role="implement",
                              leg="opencode-go-subq-savant", override_reason="test implement refusal",
                              dry_run=True))

    # Above 1m class (> 1_048_576): research and review cards prefer opencode-go-subq-savant.
    large = {"estimate_tokens": 2_000_000}
    res_large = svc.route(large, role="research")
    assert res_large.first_leg.id == "opencode-go-subq-savant"
    rev_large = svc.route(large, role="review", writer_families=("gpt",))
    assert rev_large.error is None
    assert rev_large.first_leg.id == "opencode-go-subq-savant"
    assert [leg.id for leg in rev_large.review_seats] == ["opencode-go-subq-savant"]

    # Small card does not prefer opencode-go-subq-savant.
    small = {"estimate_tokens": 20_000}
    res_small = svc.route(small, role="research")
    assert res_small.first_leg.id != "opencode-go-subq-savant"
    rev_small = svc.route(small, role="review", writer_families=("gpt",))
    assert rev_small.first_leg.id != "opencode-go-subq-savant"

    # A 429 or daily-cap reply books a limit via the normal leg-state path and falls through.
    for idx, (status, stderr) in enumerate((
        (429, "HTTP 429: Too Many Requests"),
        (1, "Error: daily request cap reached"),
    )):
        store = LegStateStore(tmp_path / f"legs-{idx}.sqlite")
        job = SimpleNamespace(
            status="failed", exit_code=1, stdout="", stderr=stderr,
            events=[], provider_response=status,
        )
        reason = fallthrough_reason(SimpleNamespace(leg_reader=store), subq, job, {"run_id": f"run-{idx}"})
        assert reason
        assert store.leg_status(subq.model, harness=subq.harness)["state"] == "limited"
        # Falls through on a card where another leg also fits (synthetic 4M peer) or skips cleanly.
        from dataclasses import replace
        peer = replace(next(leg for leg in DEFAULT_LEGS if leg.id == "opencode-go-deepseek-v4-flash"),
                       max_request_tokens=4194304)
        fallback = plan_spawn(large, role="research", legs=(subq, peer), leg_reader=store, catalog_rows=())
        assert fallback.first_leg.id == peer.id
        assert any(row["leg"] == subq.id and row["reason"] == "limited" for row in fallback.skipped)


def test_muse_and_subq_review_at_max_effort():
    """Owner 2026-12-11 (D-7206): the shipped provider file starts both review seats at max."""
    import json
    from pathlib import Path
    shipped = Path(__file__).resolve().parents[1] / "configuration/opencode/providers.json"
    providers = json.loads(shipped.read_text())["providers"]
    for leg_id in ("opencode-go-muse-ember", "opencode-meta-muse-ember", "opencode-go-subq-savant"):
        provider, model = next(leg.model for leg in DEFAULT_LEGS if leg.id == leg_id).split("/", 1)
        assert providers[provider]["models"][model]["settings"] == {"reasoningEffort": "max"}, leg_id
