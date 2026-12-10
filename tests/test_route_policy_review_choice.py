import pytest

from dataclasses import replace
from pathlib import Path

from plangraph.planner.legs import DEFAULT_LEGS, REVIEW_REQUIRED, REVIEW_SEAT_LEGS
from plangraph.planner.route_policy import load_route_policy
from plangraph.planner.routing import plan_spawn, route_card
from plangraph.routing_errors import SpawnRefused


# D-7192: the Claude seat serves only once both required slots and their substitutes are out.
REQUIRED_MODELS = {leg.model for leg in DEFAULT_LEGS if leg.id in REVIEW_SEAT_LEGS}


def test_gpt_exact_diff_mimo_repository_seat(tmp_path):
    from plangraph.planner.legs import (REVIEW_AGY_SONNET, REVIEW_HYDROGEN, REVIEW_MIMO_PRO,
                                        REVIEW_SONNET)
    from plangraph.planner.route_policy import DEFAULT_POLICY_PATH
    from registry_route_util import _repo

    repo, base, head = _repo(tmp_path)
    diff = dict(repo=str(repo), base=base, head=head)
    models = {leg.id: leg.model for leg in DEFAULT_LEGS}
    policy = load_route_policy(DEFAULT_POLICY_PATH)

    def plan(card, down=()):
        return plan_spawn(dict(estimate_tokens=1000, **card), role="review", policy=policy,
                          writer_families=("gpt",), catalog_rows=(), installed=lambda _: True,
                          leg_reader=lambda model, **_: {
                              "state": "limited" if model in down else "available", "evidence": None})

    ordinary = plan({"diff_ref": diff})
    ids = [leg.id for leg in ordinary.legs]
    assert ids[:2] == list(REVIEW_REQUIRED)
    assert ids.index(REVIEW_HYDROGEN) < ids.index(REVIEW_MIMO_PRO)
    assert ordinary.legs[ids.index(REVIEW_MIMO_PRO)].tool_mode == "tools"
    assert all(not leg.claude_family for leg in ordinary.legs)
    # MiMo Pro reads the checkout itself: no diff needed, repository reviews admitted.
    assert REVIEW_MIMO_PRO in {leg.id for leg in plan({}).legs}
    assert REVIEW_MIMO_PRO in {leg.id for leg in plan(
        {"diff_ref": diff, "repository_review_required": True}).legs}

    for extra, down in (({"risk_tags": ["auth"]}, set()), ({}, REQUIRED_MODELS)):
        card = dict(diff_ref=diff, **extra)
        ineligible = {REVIEW_AGY_SONNET, REVIEW_SONNET}
        assert ineligible.isdisjoint(leg.id for leg in plan(card, down).legs)
        without_hydrogen = down | {models[REVIEW_HYDROGEN]}
        assert REVIEW_MIMO_PRO in {leg.id for leg in plan(card, without_hydrogen).legs}
        assert ineligible.isdisjoint(leg.id for leg in plan(card, without_hydrogen).legs)
        fallback = without_hydrogen | {models[REVIEW_MIMO_PRO]}
        assert REVIEW_AGY_SONNET in {leg.id for leg in plan(card, fallback).legs}
        assert REVIEW_SONNET in {leg.id for leg in plan(card, fallback | {"agy/" + REVIEW_SONNET}).legs}


def test_mimo_pro_reviews_with_repository_tools_not_inline():
    from plangraph.planner.legs import REVIEW_MIMO_PRO, mimo_pro_review, role_leg
    from plangraph.planner.route_policy import has_repository_review_tools, opencode_repository_review
    registered = next(l for l in DEFAULT_LEGS if l.id == REVIEW_MIMO_PRO)
    # Implement and orchestrate keep the inline-only leg; only the review role gets tools.
    assert registered.tool_mode == "inline-only"
    assert role_leg(registered, "implement") is registered
    leg = role_leg(registered, "review")
    assert opencode_repository_review(leg) and has_repository_review_tools(leg)
    assert not mimo_pro_review(leg, "review")
    assert mimo_pro_review(registered, "review")
    plan = plan_spawn(dict(estimate_tokens=1000), role="review", writer_families=("anthropic",),
                      catalog_rows=(), installed=lambda _: True,
                      leg_reader=lambda model, **_: {"state": "available", "evidence": None})
    assert REVIEW_MIMO_PRO in {l.id for l in plan.legs}


def test_qoder_off_for_review_even_with_old_active_leg():
    leg = next(l for l in DEFAULT_LEGS if l.harness == 'qodercli')
    policy = load_route_policy(Path('src/plangraph/planner/route_policy.json'))
    assert policy.skip_reason(replace(leg, disabled=None), 'review') == 'paused_harness'


def test_disabled_leg_never_a_route_option():
    disabled = next(l for l in DEFAULT_LEGS if l.harness == 'qodercli')
    later = next(l for l in DEFAULT_LEGS if l.id == 'agy-gemini-4-hydrogen-medium')
    route = route_card({'estimate_tokens': 1000}, legs=(disabled, later), role='review')
    assert route.legs == (later,)
    assert 'excluded 1 legs: disabled' in route.reasons


def test_large_review_falls_through_small_window_with_reason():
    small = next(l for l in DEFAULT_LEGS if l.id == 'opencode-deepseek-v4.1-flash-free')
    large = next(l for l in DEFAULT_LEGS if l.id == 'agy-gemini-4-hydrogen-medium')
    route = route_card({'estimate_tokens': 200000, 'window_class': '128k'},
                       legs=(small, large), role='review')
    assert route.legs == (large,)
    assert route.window_class == '1m'
    assert 'excluded 1 legs: window_class' in route.reasons


def test_review_route_never_offers_qwen_max():
    route = plan_spawn({'estimate_tokens': 1000}, role='review', writer_families=('gpt',), catalog_rows=())
    assert 'opencode-go-qwen3.8-max' not in [leg.id for leg in route.legs]


def test_glm_is_an_admitted_review_option():
    policy = load_route_policy(Path('src/plangraph/planner/route_policy.json'))
    assert 'muse' not in policy.off_families
    route = plan_spawn({'estimate_tokens': 1000}, role='review',
                       writer_families=('gpt',), policy=policy, catalog_rows=())
    assert 'opencode-go-muse-ember' in {leg.id for leg in route.legs}
    assert {s['leg']: s['reason'] for s in route.skipped}['opencode-big-pickle'] == 'low_risk_only'


def test_d6550_routes_native_writer_hydrogen_and_sensitive_review():
    def available(model, **kwargs):
        return {"state": "available", "evidence": None}

    card = {"estimate_tokens": 1000}

    def plan(role, data=card, reader=available):
        return plan_spawn(data, role=role, writer_families=("gpt",) if role == "review" else (),
                          leg_reader=reader, catalog_rows=())

    writer = plan("implement")
    review = plan("review")
    sensitive = plan("review", dict(card, paths=["src/auth/session.rs"]))
    assert (writer.first_leg.id, writer.first_leg.harness) == ("cx-gpt-6.2-sol-medium", "codex")
    assert all(not leg.claude_family for leg in writer.legs)
    assert [leg.id for leg in review.review_seats] == list(REVIEW_REQUIRED)
    assert all(not leg.claude_family for leg in review.legs)
    assert (sensitive.first_leg.id, sensitive.first_leg.harness) == ("agy-claude-sonnet-5-5-high", "agy")

    def limited(model, **kwargs):
        state = available(model)
        if model in {"gpt-6.2-sol-medium", "gemini-4-hydrogen-high", "omniroute/cx-gpt-6.2-sol-medium"}:
            state["state"] = "limited"
        return state

    def required_out(model, **kwargs):
        state = available(model)
        if model in REQUIRED_MODELS:
            state["state"] = "limited"
        return state

    assert not any(leg.claude_family for leg in plan("review", reader=limited).legs)
    assert any(leg.claude_family for leg in plan("review", reader=required_out).legs)
    limited_writer = plan("implement", reader=limited)
    assert limited_writer.first_leg.id == "claude-sonnet-5-5-high"   # Codex limited: Sonnet high writes
    assert any(leg.id == "agy-claude-sonnet-5-5-high" for leg in limited_writer.legs)
    assert not any(leg.id == "agy-claude-sonnet-5-5-high" for leg in writer.legs)


def test_d6550_claude_fallback_reads_booked_provider_quotas(tmp_path):
    from plangraph.routing_support.leg_state import LegStateStore

    for gpt_key in ("omniroute/cx-gpt-6.2-sol-medium", "cx-gpt-6.2-sol-medium",
                    "gpt-6.2-sol-medium"):
        store = LegStateStore(tmp_path / (gpt_key.replace("/", "-") + ".sqlite"))

        def fallback_admitted(role, *, agy_installed=True):
            writers = ("gpt",) if role == "review" else ()
            plan = plan_spawn({"estimate_tokens": 1000}, role=role, writer_families=writers,
                              leg_reader=store, now=100, catalog_rows=(),
                              installed=lambda harness: agy_installed or harness != "agy")
            return any(leg.claude_family for leg in plan.legs)

        def agy_writer_admitted():
            plan = plan_spawn({"estimate_tokens": 1000}, role="implement", leg_reader=store, now=100,
                              catalog_rows=(), installed=lambda harness: True)
            return any(leg.id == "agy-claude-sonnet-5-5-high" for leg in plan.legs)

        store.record_provider_response(gpt_key, 429, "quota", {"Retry-After": "60"}, "fixture", now=100)
        assert not agy_writer_admitted()
        assert not fallback_admitted("review")
        store.record_provider_response("agy/gemini-4-hydrogen-high", 429, "quota",
                                       {"Retry-After": "60"}, "fixture", now=100)
        assert agy_writer_admitted(), gpt_key   # the agy Sonnet fallback keeps the dual quota guard
        assert not fallback_admitted("review"), gpt_key   # D-6652: Claude review needs both required seats out


def test_d6550_spawn_dry_run_reads_credential_diff(tmp_path, monkeypatch, capsys):
    import json
    import subprocess

    from plangraph.spawner.cli import main

    repo = tmp_path / "repo"
    repo.mkdir()

    def git(*args):
        subprocess.run(["git", "-C", str(repo), "-c", "user.name=Fixture",
                        "-c", "user.email=fixture@example.invalid", *args],
                       check=True, capture_output=True)

    git("init")
    git("commit", "--allow-empty", "-m", "base")
    (repo / "ordinary.rs").touch()
    git("add", "ordinary.rs")
    git("commit", "-m", "ordinary diff")
    (repo / "credential_store.rs").touch()
    git("add", "credential_store.rs")
    git("commit", "-m", "credential diff")
    monkeypatch.setenv("PLANGRAPH_OWN_HARNESS", "off")

    for role, base, head, expected in (
        ("implement", None, None, ("cx-gpt-6.2-sol-medium", "codex")),
        ("review", "HEAD~2", "HEAD~1", ("opencode-go-muse-ember", "opencode")),
        ("review", "HEAD~1", "HEAD", ("opencode-go-muse-ember", "opencode")),
    ):
        card = {"estimate_tokens": 1000}
        if base:
            card["diff_ref"] = {"repo": str(repo), "base": base, "head": head}
        args = ["--state", str(tmp_path / "state"), "spawn", "--dry-run", "--json",
                "--card", json.dumps(card), "--role", role, "routing test"]
        if role == "review":
            args.extend(("--writer-family", "gpt"))
        assert main(args) == 0
        selected = json.loads(capsys.readouterr().out)["chosen_leg"]
        assert (selected["id"], selected["harness"]) == expected
        if role == "review" and head == "HEAD":
            assert main([*args, "--seats"]) == 0
            group = json.loads(capsys.readouterr().out)
            seat = group["seats"][0]["chosen_leg"]
            assert (seat["id"], seat["harness"]) == expected
            assert group["seat_coverage"][0]["leg"] == seat["id"]
            assert {row["chosen_leg"]["id"] for row in group["seats"]} == set(REVIEW_REQUIRED)


def test_native_review_route_requires_repository_tools():
    plan = plan_spawn({"estimate_tokens": 1000, "repository_review_required": True},
                      role="review", writer_families=("gpt",), installed=lambda _: True,
                      leg_reader=lambda *_args, **_kwargs: {"state": "available", "evidence": None},
                      catalog_rows=())
    assert plan.first_leg.id == "opencode-go-muse-ember"
    assert all(leg.tool_mode == "tools" for leg in plan.legs)
    assert {leg.id for leg in plan.legs if leg.harness == "opencode"} == {
        "opencode-go-muse-ember", "opencode-go-subq-savant", "opencode-go-deepseek-v4-flash", "mimo-v2.6-pro",
    }


def test_native_review_cli_preview_retains_opencode_repository_legs(tmp_path, monkeypatch, capsys):
    import json

    from plangraph.planner import legs
    from plangraph.spawner.cli import main

    monkeypatch.delenv("PLANGRAPH_OWN_HARNESS", raising=False)
    monkeypatch.setattr(legs, "client_installed", lambda name: name == "opencode")
    card = {"estimate_tokens": 1000, "repository_review_required": True}
    assert main(["--state", str(tmp_path), "route", "--role", "review", "--writer-family", "gpt",
                 "--json", "--card", json.dumps(card)]) == 0
    plan = json.loads(capsys.readouterr().out)
    assert {leg["id"] for leg in plan["legs"]} == {
        "opencode-go-muse-ember", "opencode-go-subq-savant", "opencode-go-deepseek-v4-flash", "mimo-v2.6-pro",
    }
    reasons = {row["leg"]: row["reason"] for row in plan["skipped"]}
    assert reasons["agy-gemini-4-hydrogen-high"] == "client_missing"


def test_native_review_cli_preview_reports_empty_route_with_causes(tmp_path, monkeypatch, capsys):
    import json

    from plangraph.planner import legs, route_policy
    from plangraph.spawner.cli import main

    monkeypatch.delenv("PLANGRAPH_OWN_HARNESS", raising=False)
    monkeypatch.setattr(legs, "client_installed", lambda name: name == "opencode")
    monkeypatch.setattr(route_policy, "opencode_repository_review", lambda _: False)
    card = {"estimate_tokens": 1000, "repository_review_required": True}
    assert main(["--state", str(tmp_path), "route", "--role", "review", "--writer-family", "gpt",
                 "--json", "--card", json.dumps(card)]) == 0
    plan = json.loads(capsys.readouterr().out)
    assert plan["legs"] == []
    reasons = {row["leg"]: row["reason"] for row in plan["skipped"]}
    assert reasons["agy-gemini-4-hydrogen-high"] == "client_missing"
    assert reasons["opencode-go-deepseek-v4-flash"] == "repository_review_tools_unavailable"


SANDBOX_SENTINEL = "SENTINEL-sandbox-value-7f3a"
# The Python and Rust (`card_sandbox::tests::card_sandbox_contract`) cases are the same table.
SANDBOX_CASES = [
    ({}, None), ({"sandbox": None}, None), ({"sandbox": "workspace-write"}, None),
    ({"sandbox": "danger-full-access"}, "danger-full-access"),
    ({"sandbox": SANDBOX_SENTINEL}, "unsupported"), ({"sandbox": ""}, "unsupported"),
    ({"sandbox": "read-only"}, "unsupported"), ({"sandbox": 7}, "unsupported"),
    ({"sandbox": True}, "unsupported"), ({"sandbox": [SANDBOX_SENTINEL]}, "unsupported"),
    ({"sandbox": {"k": SANDBOX_SENTINEL}}, "unsupported"),
]


@pytest.mark.parametrize("extra,refusal", SANDBOX_CASES)
def test_plan_spawn_card_sandbox_contract(extra, refusal):
    card = {"estimate_tokens": 1000, **extra}
    if refusal is None:
        plan_spawn(card, role="implement", catalog_rows=())
        return
    with pytest.raises(SpawnRefused, match="^sandbox_refused: ") as caught:
        plan_spawn(card, role="implement", catalog_rows=())
    text = str(caught.value)
    assert SANDBOX_SENTINEL not in text
    assert ("danger-full-access" in text) == (refusal == "danger-full-access")


def test_plan_spawn_danger_full_access_precedes_client_probe():
    def installed(name):
        raise AssertionError("client probed before the sandbox refusal")
    with pytest.raises(SpawnRefused, match="^sandbox_refused: danger-full-access"):
        plan_spawn({"estimate_tokens": 1000, "sandbox": "danger-full-access"}, role="implement",
                   catalog_rows=(), installed=installed)


def test_route_card_danger_full_access_is_refused():
    with pytest.raises(SpawnRefused, match="^sandbox_refused: danger-full-access"):
        route_card({"estimate_tokens": 1000, "sandbox": "danger-full-access"}, role="implement")


@pytest.mark.parametrize("bounded_stop", ["timeout", "stalled"])
@pytest.mark.parametrize("contaminated", [False, True])
@pytest.mark.parametrize("card_minutes", [5, 60])
def test_f10_native_workspace_uses_the_weak_pair_after_a_bounded_stop(
        tmp_path, monkeypatch, bounded_stop, contaminated, card_minutes):
    import asyncio
    import time

    from plangraph.spawner.runner import spawn_service
    from plangraph.spawner.service import SpawnService
    from registry_route_util import _Runner, _repo

    class Runner(_Runner):
        async def spawn(self, **kwargs):
            job = await super().spawn(**kwargs)
            model = kwargs["model_or_combo"]
            if "gemini-4" in model:
                self.primary_launched_at = time.time()
                stopped = "timeout" if bounded_stop == "timeout" else "stalled"
                job.status, job.exit_code = stopped, 124 if stopped == "timeout" else 6
                job.stdout = ""
                if contaminated:
                    (Path(kwargs["cwd"]) / "review-output").write_text("untracked")
                job.events = [dict(event=f"watchdog_{stopped}", rule="max" if stopped == "timeout" else "stuck")]
            else:
                job.exit_code = 0
                job.response_finish_reason = "stop"
                job.stdout = "FILES READ: src/example.rs\nVERDICT: REQUEST_CHANGES\nTEST-GAMING: no\n"
            return job

    repo, base, head = _repo(tmp_path)
    monkeypatch.setattr(SpawnService, "_leg_prompt", lambda *args, **kwargs: "review")
    runner = Runner()
    service = spawn_service(runner, state=tmp_path / "state",
                            leg_reader=lambda *_args, **_kwargs: {"state": "available", "evidence": None})
    card = {"estimate_tokens": 1000, "review_workspace": True, "max_min": card_minutes,
            "diff_ref": {"repo": str(repo), "base": base, "head": head}}

    answer = asyncio.run(service._spawn(card=card, prompt="review this change", role="review",
                                        writer_families=["claude"], seats=True, wait_seconds=None))
    if contaminated:
        first = answer["seats"][0]  # D-7192: the smart seat and the Muse seat run side by side
        assert first["status"] == "failed", first
        assert first["reason"] == "review_checkout_dirty", first
        assert len(runner.calls) == 2
        assert "replaced_run" not in answer
    else:
        assert {row["chosen_leg"]["id"] for row in answer["seats"]} == set(REVIEW_REQUIRED)
        first = service.result(answer["seats"][0]["run_id"])
        assert first["attempts"][0]["status"] == bounded_stop
        assert len([call for call in runner.calls if "gemini-4" in call["model_or_combo"]]) == 1
        assert all(row["head_sha"] == head for row in answer["seats"])

    watchdog = next(call for call in runner.calls if "gemini-4" in call["model_or_combo"])["watchdog"]
    assert watchdog["hard_max"] is True and watchdog["max_s"] == card_minutes * 60
    assert first["expected_end"] == first["started"] + card_minutes * 60
    deadline = watchdog["deadline"]
    if card_minutes == 5:
        assert deadline == first["expected_end"]
    else:
        assert first["started"] + 1200 <= deadline <= runner.primary_launched_at + 1200
        assert deadline < first["expected_end"]


def test_f10_group_launch_uses_smart_alternates_then_the_other_required_seat(tmp_path, monkeypatch):
    import asyncio
    import json

    from plangraph.spawner.cli import _wait_runs, spawn_exit_code
    from plangraph.spawner.runner import spawn_service
    from plangraph.spawner.service import SpawnService
    from registry_route_util import _Runner

    hydrogen = "agy-gemini-4-hydrogen-high"
    muse_model = "opencode-go/muse-ember-1.1-free"

    class Runner(_Runner):
        def __init__(self, no_verdict):
            super().__init__()
            self.no_verdict = no_verdict

        async def spawn(self, **kwargs):
            job = await super().spawn(**kwargs)
            model = kwargs["model_or_combo"]
            job.exit_code = 0
            job.response_finish_reason = "stop"
            job.stdout = "FILES READ: src/example.rs\nVERDICT: REQUEST_CHANGES\nTEST-GAMING: no\n"
            if self.no_verdict and "gemini-4" in model:
                job.stdout = "No review available."
            return job

    monkeypatch.setattr(SpawnService, "_leg_prompt", lambda *args, **kwargs: "review")
    # D-7192: with a Muse leg routed the smart seat and the Muse seat run as one group; with both Muse legs
    # out the smart seat stands alone and no weak pair can complete.
    for muse, no_verdict, wait in ((True, False, None), (True, True, None), (True, False, 0), (True, True, 0),
                                   (False, False, None), (False, False, 0)):
        runner = Runner(no_verdict)
        service = spawn_service(
            runner, state=tmp_path / f"{muse}-{no_verdict}-{wait}",
            leg_reader=lambda model, *_a, _m=muse, **_k: {
                "state": "available" if _m or model != muse_model else "limited", "evidence": None})

        async def run():
            group = await service.spawn(card={"estimate_tokens": 1000}, prompt="review this change",
                                        role="review", writer_families=["claude"], seats=True,
                                        wait_seconds=wait, benchmark={})
            if wait == 0:
                assert all(row["status"] == "running" for row in group["seats"])
                # The parent only sees the serialized handshake, while the
                # supervisor settles its own in-memory group independently.
                handshake = json.loads(json.dumps(group))
                await asyncio.to_thread(_wait_runs, service, handshake, 10)
                for row in group["seats"]:
                    if row["run_id"] in service.tasks:
                        await service.tasks[row["run_id"]]
                assert handshake["seat_group"] == group["seat_group"]
                assert "replaced_run" not in handshake and "pending_replacement" not in handshake
                assert spawn_exit_code(handshake) == 0
                assert handshake["seat_coverage"] == group["seat_coverage"]
                assert handshake["reasons"] == group["reasons"]
                return handshake
            return group

        answer = asyncio.run(run())
        chosen = [record["chosen_leg"]["id"] for record in answer["seats"] if record.get("chosen_leg")]
        if not muse:
            assert chosen == [hydrogen] and len(runner.calls) == 1
        elif not no_verdict:
            assert chosen == [hydrogen, "opencode-go-muse-ember"] and len(runner.calls) == 2
        else:
            # Hydrogen and its smart alternates give no verdict; the seat falls to the weak pair's other
            # required seat while the Muse seat answers beside it.
            assert set(chosen) == set(REVIEW_REQUIRED) and len(answer["seats"]) == 2
            tried = [call["model_or_combo"] for call in runner.calls]
            assert any("hydrogen" in model for model in tried) and any("argon" in model for model in tried)
