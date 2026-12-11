"""MERGE-CLOSES-ITEMS-NO-AGENT-CALL: a merge into main closes its keeper items by code."""
import json
import os
import subprocess

import pytest

from keeper_util import World, defn, to_claimed, to_in_review
from plangraph.keeper import auth
from plangraph.keeper.errors import Refused
from plangraph.keeper.evidence_git import GitAdapter
from plangraph.keeper.evidence_spawner import SpawnerRecordAdapter


def git(root, *args, message=None):
    return subprocess.check_output(
        ["git", "-c", "user.name=keeper", "-c", "user.email=keeper@example.invalid",
         *args], cwd=root, input=message, text=True).strip()


class Repo:
    def __init__(self, root):
        self.root = root
        git(root, "init", "-q", "-b", "main")
        git(root, "commit", "--allow-empty", "-q", "-m", "base")
        self.heads = {}

    def land(self, name, trailers, pr, *, merge=True):
        """Commit ``trailers`` on a branch and merge it as PR ``pr`` (no-ff)."""
        git(self.root, "checkout", "-q", "-b", name, "main")
        git(self.root, "commit", "--allow-empty", "-q", "-m", f"work {name}\n\n{trailers}\n")
        head = git(self.root, "rev-parse", "HEAD")
        git(self.root, "checkout", "-q", "main")
        if merge:
            git(self.root, "merge", "--no-ff", "-q", "-m", f"Merge pull request #{pr} from x/{name}", name)
            git(self.root, "branch", "-q", "-D", name)
        self.heads[name] = head
        return head


def seat_record(root, run, key, head, model="gemini-test"):
    path = root / "fixture" / run / "record.json"
    path.parent.mkdir(parents=True, mode=0o700)
    for parent in (root, root / "fixture"):
        parent.chmod(0o700)
    path.write_text(json.dumps({
        "run_id": run, "host": "fixture", "item_key": key, "role": "review",
        "status": "completed", "exit_code": 0, "served_model": model,
        "finish_reason": "stop", "attempts": [{}], "completion": {"head_sha": head},
        "stdout_tail": "TEST_GAMING: no\nVERDICT: PASS\n"}), encoding="utf-8")
    path.chmod(0o600)


@pytest.fixture
def env(tmp_path, monkeypatch, request):
    monkeypatch.setattr(auth, "_mint_token", iter(f"fixture-token-{i}" for i in range(99)).__next__)
    (tmp_path / "w").mkdir()
    world = World(tmp_path / "w", backend=getattr(request, "param", "sqlite"))
    world.store.require_seats = True  # the seat tests below run with the gate on
    router = world.p("router")
    world.store.create_items(router, [defn(i) for i in "ABCPSNH"] + [
        defn("G", list("ABCPSNH"), kind="goal")])
    (tmp_path / "repo").mkdir()
    repo = Repo(tmp_path / "repo")
    spawner_token = auth.add_principal(world.conn, "spawner", "spawner", [])
    world.principals["spawner"] = auth.authenticate(world.conn, spawner_token)
    world.store.ctx = {"git": GitAdapter({"demo": str(repo.root)}),
                       "spawner_records": SpawnerRecordAdapter(tmp_path / "mirror")}
    world.repo, world.mirror = repo, tmp_path / "mirror"
    yield world
    world.close()


def set_states(env):
    to_claimed(env, "demo:B")
    to_in_review(env, "demo:C")
    to_in_review(env, "demo:S")
    to_in_review(env, "demo:N")
    env.store.put_card(env.p("router"), "demo:S", {"outcome": "fixture", "risk_tags": ["auth"]})


def seat(env, key, head, run=None):
    run = run or f"run-{key[-1].lower()}"
    seat_record(env.mirror, run, key, head)
    env.store.record_run(env.p("spawner"), key, {
        "run_id": run, "phase": "finished", "rc": 0,
        "seats": [{"model": "gemini-test", "verdict": "pass", "run_id": run}]})


def auto(env, **kw):
    return env.store.close_merged_auto(env.p("system"), **kw)


def state(env, key):
    return env.store._item(key)


@pytest.mark.parametrize("host_line, closes", [
    ("for this rollout tomorrow", False),
    ("fixture-a for this rollout", True),
])
def test_host_sync_closes_a_merged_open_item_when_the_required_hosts_have_it(env, monkeypatch, host_line, closes):
    from types import SimpleNamespace
    from plangraph.keeper.api_routes import MergeRefresh
    from plangraph.keeper.events import read_events

    key = "demo:A"
    env.store.edit_definition(env.p("router"), key, {
        "note": f"Deploy-Hosts: {host_line}",
        "done_criteria": "Live: Verify the running behavior.",
        "criteria_reason": "Exercise release evidence with a live check",
        "criteria_evidence": "Host release fixture",
    })
    base = git(env.repo.root, "rev-parse", "HEAD")
    env.repo.land("release", f"Plan-Item: {key}", 12)
    landed = git(env.repo.root, "rev-parse", "HEAD")
    git(env.repo.root, "commit", "--allow-empty", "-qm", "next release")
    current = git(env.repo.root, "rev-parse", "HEAD")
    env.clock.t = int(git(env.repo.root, "show", "-s", "--format=%ct", "HEAD")) + 1
    env.store.warm_merge_scan(env.store.merge_candidates())
    scan = SimpleNamespace(_warmed={"plangraph": env.store._warmed["demo"]})

    def report(second, first=current):
        receipts = {
            "fixture-a": {"revision": first, "binaries": {}},
            "fixture-b": {"revision": second, "binaries": {}} if second else None,
        }

        def collect(args, **kwargs):
            assert args[1:] == ["host-sync", "--release-receipts", "fixture-roster"]
            return subprocess.CompletedProcess(args, 0, json.dumps(receipts).encode())

        with monkeypatch.context() as patch:
            patch.setenv("PG_LANDING_HOSTS", "fixture-roster")
            patch.setattr(subprocess, "run", collect)
            _, env.store._release_coverage = MergeRefresh._read_release_coverage(scan)
        env.store._release_project = "demo"
        return auto(env, require_seats=False, frozen=True)

    assert bool(report(base)["closed"]) is closes
    if not closes:
        assert state(env, key)["state"] == "open"
        assert not [row for row in env.store._evidence(key) if row["kind"] == "deploy"]
        assert not report(None)["closed"]
        assert [row["key"] for row in report(landed)["closed"]] == [key]
    assert state(env, key)["state"] == "done"
    assert "live-probe: pending" in state(env, key)["note"].splitlines()
    assert report(current)["closed"] == []
    row, = [row for row in env.store._evidence(key) if row["kind"] == "deploy"]
    assert row["verified"] and row["ref"]["id"].startswith("host-sync:")
    assert row["ref"]["landings"] == [landed]
    assert set(row["ref"]["hosts"]) == ({"fixture-a"} if closes else {"fixture-a", "fixture-b"})
    assert not any(event["key"] == key and event["type"] == "claimed" for event in read_events(env.conn))
    assert env.store.verify_integrity() == []


def test_merge_closes_open_claimed_and_in_review_items_without_a_router(env):
    set_states(env)
    for key, pr in (("A", 11), ("B", 12), ("C", 13)):
        head = env.repo.land(key.lower(), f"Plan-Item: demo:{key}", pr)
        if key != "A":  # an open item has no run to record: it closes with seats off
            seat(env, f"demo:{key}", head)
    first = auto(env)
    assert [c["key"] for c in first["closed"]] == ["demo:B", "demo:C"]
    assert [r["key"] for r in first["listed"]] == ["demo:A"]
    pending, = env.store.close_pending(env.p("reader"), "demo")["items"]
    assert pending["key"] == "demo:A"
    assert pending["reason"] == first["listed"][0]["reason"]
    assert pending["command"] == "pg review-missing --project demo"
    result = auto(env, require_seats=False)
    result["closed"] = first["closed"] + result["closed"]
    assert [c["key"] for c in result["closed"]] == ["demo:B", "demo:C", "demo:A"]
    assert env.store.close_pending(env.p("reader"), "demo")["items"] == []
    for key in ("demo:A", "demo:B", "demo:C"):
        item = state(env, key)
        assert (item["state"], item["claimed_by"], item["delegate"], item["lease_until"]) == (
            "done", None, None, None)
        assert item["reviewer"] == "system"
        kinds = env.conn.execute("SELECT kind, verified FROM evidence WHERE key=?", (key,)).fetchall()
        assert ("commit", 1) in [tuple(r) for r in kinds]
        proof = env.store._evidence(key)[-1]["ref"]["prs"][0]
        assert proof["merge_sha"] != proof["head"]
        assert git(env.repo.root, "show", "-s", "--format=%P", proof["merge_sha"]).split()[1] == proof["head"]
    assert env.store.verify_integrity() == []
    assert result["merged_not_done"] == 0
    assert auto(env)["closed"] == []


def test_a_plan_item_part_key_stays_open_and_unmerged_keys_are_not_listed(env):
    env.repo.land("p", "Plan-Item-Part: demo:P", 21)
    part = git(env.repo.root, "rev-parse", "main")
    env.repo.land("x", "Plan-Item: demo:B", 22)
    to_in_review(env, "demo:N")
    result = auto(env, require_seats=False)
    assert [c["key"] for c in result["closed"]] == ["demo:B"]
    assert state(env, "demo:P")["state"] == "open"
    assert state(env, "demo:N")["state"] == "in_review"
    assert result["listed"] == []
    assert result["parts"] == [{"key": "demo:P", "project": "demo", "pr": 21, "merge_sha": part}]
    note = state(env, "demo:P")["note"]
    assert part in note
    auto(env, require_seats=False)
    assert state(env, "demo:P")["note"] == note
    assert env.store.verify_integrity() == []


def test_a_sensitive_key_is_listed_with_its_reason_and_not_closed(env):
    set_states(env)
    head = env.repo.land("s", "Plan-Item: demo:S", 31)
    seat(env, "demo:S", head)
    result = auto(env)
    assert state(env, "demo:S")["state"] == "in_review"
    assert [(r["key"], r["reason"].split(":")[0]) for r in result["listed"]] == [
        ("demo:S", "forbidden")]
    assert "sensitive" in result["listed"][0]["reason"]
    assert result["merged_not_done"] == 1


def test_require_seats_on_lists_a_merge_without_a_seat_run_and_off_closes_it(env):
    set_states(env)
    env.repo.land("c", "Plan-Item: demo:C", 41)
    on = auto(env)
    assert state(env, "demo:C")["state"] == "in_review"
    assert [r["key"] for r in on["listed"]] == ["demo:C"] and "NO-WITNESS" in on["listed"][0]["reason"]
    off = auto(env, require_seats=False)
    assert [c["key"] for c in off["closed"]] == ["demo:C"] and off["listed"] == []


def test_dry_run_changes_nothing_and_counts_the_merged_not_done(env):
    set_states(env)
    env.repo.land("c", "Plan-Item: demo:C", 51)
    before = env.conn.execute("SELECT COUNT(*) FROM events").fetchone()[0]
    result = auto(env, require_seats=False, apply=False)
    assert [c["key"] for c in result["would_close"]] == ["demo:C"]
    assert result["merged_not_done"] == 1
    assert env.conn.execute("SELECT COUNT(*) FROM events").fetchone()[0] == before


def test_an_item_with_an_open_lane_stays_open_and_is_listed(env):
    set_states(env)
    env.repo.land("c", "Plan-Item: demo:C", 61)
    env.repo.land("c-more", "Plan-Item: demo:C", 0, merge=False)
    git(env.repo.root, "branch", "-f", "c-more", env.repo.heads["c-more"])
    result = auto(env, require_seats=False)
    assert state(env, "demo:C")["state"] == "in_review"
    assert "unmerged_work_or_lanes_unknown" in result["listed"][0]["reason"]


def test_only_system_and_router_may_run_it_and_flags_must_be_booleans(env):
    with pytest.raises(Refused) as caught:
        auto_as(env, "l1main")
    assert caught.value.code == "forbidden"
    with pytest.raises(Refused) as caught:
        env.store.close_merged_auto(env.p("system"), require_seats="yes")
    assert caught.value.code == "validation"


def auto_as(env, who):
    return env.store.close_merged_auto(env.p(who))


def test_the_http_route_passes_the_switches_and_admits_system(env):
    from plangraph.keeper import api_routes

    assert "close_merged_auto" in api_routes.WRITE_VERBS
    route = api_routes.ROLE_CHECKED_VERBS["close_merged_auto"]
    env.repo.land("c", "Plan-Item: demo:B", 71)
    env.store.warm_merge_scan(env.store.merge_candidates())  # the API does this before its lock; the route runs frozen
    result = route(env.store, env.p("system"), {"require_seats": False, "apply": False}, None)
    assert [c["key"] for c in result["would_close"]] == ["demo:B"]
    assert state(env, "demo:B")["state"] == "open"


def two_repos(env, scan=None):
    """Project ``demo`` has its repository and the keeper names a second one, ``data``."""
    other = env.repo.root.parent / "data"
    other.mkdir()
    env.data_repo = Repo(other)
    env.store.ctx["git"] = GitAdapter({"demo": str(env.repo.root), "data": str(other)}, merge_scan=scan)
    return env.data_repo


def test_a_merge_in_another_scanned_repository_closes_the_item_and_the_repos_are_printed(env):
    set_states(env)
    data = two_repos(env)
    # the real shape: a merge commit without trailers, the trailers on the branch commits
    data.land("w1", "Plan-Item: demo:C", 400)
    data.land("w2", "Plan-Item: demo:B", 401)
    assert auto(env, repos_only=True) == {"repos": ["data", "demo"]}
    result = auto(env, require_seats=False)
    assert sorted(c["key"] for c in result["closed"]) == ["demo:B", "demo:C"]
    assert result["repos"] == ["data", "demo"] and result["listed"] == []
    assert state(env, "demo:C")["state"] == "done"


@pytest.mark.parametrize("frozen", [False, True])
def test_one_malformed_key_does_not_fail_the_scan_of_any_repository(env, frozen):
    set_states(env)
    data = two_repos(env)
    env.repo.land("valid-c", "Plan-Item: demo:C", 401)
    data.land("valid-b", "Plan-Item: demo:B", 402)
    env.repo.land("pending-demo", "unmerged fixture", 403, merge=False)
    data.land("pending-data", "unmerged fixture", 404, merge=False)
    malformed = "demo:[REDACTED]"
    env.conn.execute("UPDATE items SET key=?, id=? WHERE key='demo:N'", (malformed, "[REDACTED]"))
    if frozen:
        env.store.warm_merge_scan(env.store.merge_candidates())
        assert env.store.__dict__["_merge_scan_errors"] == {}
    result = auto(env, frozen=frozen, require_seats=False)
    assert sorted(row["key"] for row in result["closed"]) == ["demo:B", "demo:C"]
    assert result["listed"] == [
        {"key": malformed, "state": "in_review", "reason": "evidence_unverified: malformed_key"}
    ]


@pytest.mark.parametrize("explicit", [False, True])
def test_the_router_verb_also_finds_the_merge_in_another_scanned_repository(env, explicit):
    set_states(env)
    data = two_repos(env, scan=["demo"] if explicit else None)
    head = data.land("w1", "Plan-Item: demo:C", 400)
    env.store.record_run(env.p("spawner"), "demo:C", {
        "run_id": "fixture-seats", "phase": "finished", "rc": 0,
        "seats": [{"model": "gemini-test", "verdict": "pass"}]})
    path = env.repo.root.parent / "DECISIONS.md"
    path.write_text(f"| D-1 | demo | GO {head} |\n", encoding="utf-8")
    from plangraph.keeper.evidence_decisions import DecisionsAdapter
    env.store.ctx["decisions"] = DecisionsAdapter(path)
    router = env.p("router")
    if explicit:
        with pytest.raises(Refused, match="merged_on_default_missing"):
            env.store.close_merged(router, "demo:C", "D-1", ["google"])
        assert state(env, "demo:C")["state"] == "in_review"
        env.store.edit_definition(router, "demo:C", {"note": "no deploy needed: test fixture\nMerge-Repo: data"})
    assert env.store.close_merged(env.p("router"), "demo:C", "D-1", ["google"])["state"] == "done"


def test_a_merge_scan_list_limits_the_repositories_read(env):
    set_states(env)
    two_repos(env, scan=["demo"]).land("w1", "Plan-Item: demo:C", 400)
    result = auto(env, require_seats=False)
    assert result["repos"] == ["demo"] and result["closed"] == []
    assert state(env, "demo:C")["state"] == "in_review"


def test_a_key_merged_in_two_scanned_repositories_is_listed_not_guessed(env):
    set_states(env)
    data = two_repos(env)
    data.land("w1", "Plan-Item: demo:C", 400)
    env.repo.land("w1", "Plan-Item: demo:C", 11)
    result = auto(env, require_seats=False)
    assert result["closed"] == []
    assert "merge_repo_ambiguous: demo, data" in result["listed"][0]["reason"]
    assert state(env, "demo:C")["state"] == "in_review"


def test_the_config_names_the_scanned_repositories_in_one_place(tmp_path):
    from plangraph.keeper.config import Config, ConfigError
    repos = {"demo": str(tmp_path), "data": str(tmp_path)}
    assert Config({"repos": repos, "merge_scan": ["data"]}, tmp_path).merge_scan == ["data"]
    assert Config({"repos": repos}, tmp_path).merge_scan is None
    with pytest.raises(ConfigError):
        Config({"repos": repos, "merge_scan": ["elsewhere"]}, tmp_path)


def test_a_seat_of_the_family_that_wrote_the_landed_commit_does_not_close_it(env):
    set_states(env)
    head = env.repo.land("c", "Plan-Item: demo:C\nWriter: gemini-test session_abc123", 81)
    seat(env, "demo:C", head)      # a google seat reviews a google-written commit
    result = auto(env)
    assert state(env, "demo:C")["state"] == "in_review"
    assert "writer_seat_family" in result["listed"][0]["reason"]


def test_a_merge_repo_note_naming_another_items_merge_does_not_close_the_item(env):
    set_states(env)
    other = env.repo.land("x", "Plan-Item: demo:N", 91)
    merge = git(env.repo.root, "rev-parse", "HEAD")
    env.conn.execute("UPDATE items SET description=? WHERE key='demo:C'", (f"Merge-Repo: demo {merge}",))
    git(env.repo.root, "branch", "c-lane", other)  # C's own lane is still open
    result = auto(env, require_seats=False)
    assert "demo:C" not in {c["key"] for c in result["closed"]}
    assert state(env, "demo:C")["state"] == "in_review"


def test_a_merge_that_exists_only_on_origin_is_listed_with_the_configured_ref_named(env, tmp_path):
    set_states(env)
    clone = tmp_path / "clone"
    git(tmp_path, "clone", "-q", str(env.repo.root), str(clone))
    env.store.ctx["git"] = GitAdapter({"demo": str(clone)})
    env.repo.land("c", "Plan-Item: demo:C", 71)   # lands after the clone: only origin/main has it
    result = auto(env, require_seats=False)
    assert result["closed"] == [] and state(env, "demo:C")["state"] == "in_review"
    assert [r["key"] for r in result["listed"]] == ["demo:C"]
    assert "merged_on_default_missing" in result["listed"][0]["reason"]


def test_a_scan_list_without_the_items_repository_closes_nothing_from_it(env):
    set_states(env)
    two_repos(env, scan=["data"])
    env.repo.land("c", "Plan-Item: demo:C", 11)
    result = auto(env, require_seats=False)
    assert result["repos"] == ["data"] and result["closed"] == []
    assert state(env, "demo:C")["state"] == "in_review"


def test_items_whose_commits_end_in_a_separate_coauthor_paragraph_close_from_a_merge_without_trailers(env):
    """The shape of #1077 and #1080: Plan-Item and Writer in one paragraph, Co-Authored-By in the last."""
    set_states(env)
    two_repos(env)
    shape = "Plan-Item: demo:{key}\nWriter: gpt-test session_abc\n\nCo-Authored-By: A <a@example.invalid>"
    env.repo.land("w1", shape.format(key="C"), 1080)
    env.data_repo.land("w2", shape.format(key="B"), 400)
    result = auto(env, require_seats=False, apply=False)
    assert sorted(c["key"] for c in result["would_close"]) == ["demo:B", "demo:C"]
    assert result["listed"] == []


def test_an_empty_scan_list_still_bounds_a_hinted_repository(env):
    set_states(env)
    other = two_repos(env, scan=[])
    head = other.land("w1", "Plan-Item: demo:C", 400)
    env.conn.execute("UPDATE items SET description=? WHERE key='demo:C'", (f"Merge-Repo: data {head}",))
    result = auto(env, require_seats=False)
    assert result["repos"] == [] and result["closed"] == []
    assert "merge_repo_not_scanned" in result["listed"][0]["reason"]


def test_the_merge_commits_own_writer_trailer_counts_as_a_writer(env):
    set_states(env)
    head = env.repo.land("c", "Plan-Item: demo:C", 82)
    git(env.repo.root, "commit", "--amend", "-q", "-m", "Merge pull request #82\n\nPlan-Item: demo:C\nWriter: gemini-test session_abc")
    seat(env, "demo:C", head)
    result = auto(env)
    assert state(env, "demo:C")["state"] == "in_review"
    assert "writer_seat_family" in result["listed"][0]["reason"]


def test_a_warmed_scan_is_not_fetched_again_under_the_lock(env, monkeypatch):
    from plangraph.keeper import context_sources

    set_states(env)
    env.repo.land("c", "Plan-Item: demo:C", 83)
    calls = []
    real = context_sources.work_index
    monkeypatch.setattr(context_sources, "work_index",
                        lambda git, project, *, fresh=False, **kw:
                        calls.append(fresh) or real(git, project, fresh=fresh, **kw))
    env.store.warm_merge_scan()
    assert calls == [True]
    result = auto(env, require_seats=False)
    assert calls == [True, False] and [c["key"] for c in result["closed"]] == ["demo:C"]


@pytest.mark.parametrize("env", ["sqlite", pytest.param("postgres", marks=pytest.mark.skipif(
    not os.environ.get("PG_DSN"), reason="PG_DSN not set"))], indirect=True)
def test_over_http_the_scan_is_warmed_before_the_request_lock_and_the_verb_closes(env, tmp_path, monkeypatch):
    import threading
    from door_util import Doors
    from plangraph.keeper import api_routes

    set_states(env)
    env.repo.land("c", "Plan-Item: demo:C", 84)
    tick = [100.0]
    monkeypatch.setattr(api_routes, "monotonic", lambda: tick[0], raising=False)
    doors = Doors(env, tmp_path)
    held = []
    started = threading.Event()
    unblock = threading.Event()
    real = type(env.store).warm_merge_scan

    def warm(store, candidates):
        held.append(doors.server.lock._is_owned())
        started.set()
        assert unblock.wait(5)
        return real(store, candidates)

    monkeypatch.setattr(type(env.store), "warm_merge_scan", warm)
    path = "/v1/close_merged_auto"
    try:
        status, body = doors.http("system", "POST", path, {"require_seats": False})
        assert status == 200 and body["closed"] == [] and not held
        assert doors.http("l1main", "POST", path, {"refresh": "start"})[0] == 403
        assert doors.http("system", "POST", path, {"refresh": "start"}) == (200, {"scan": "running"})
        assert started.wait(2)
        assert doors.http("system", "POST", path, {"refresh": "status"}) == (200, {"scan": "running"})
        assert doors.http("system", "POST", path, {}) == (
            409, {"error": "merge_index_running", "msg": "merge index refresh is running"})
        worker = next(thread for thread in threading.enumerate() if thread.name == "keeper-merge-index")
        unblock.set()
        worker.join(5)
        assert doors.http("system", "POST", path, {"refresh": "status"}) == (200, {"scan": "ready"})
        assert doors.http("system", "POST", path, {"refresh": "start"}) == (200, {"scan": "ready"})
        status, body = doors.http("system", "POST", path, {
            "require_seats": False, "limit": 1, "after": "demo:B"})
        assert status == 200 and [c["key"] for c in body["closed"]] == ["demo:C"]
        assert body["next_after"] == "demo:C"
        status, body = doors.http("system", "POST", path, {"after": body["next_after"]})
        assert status == 200 and body["next_after"] is None
        tick[0] += 300
        assert doors.http("system", "POST", path, {}) == (
            409, {"error": "merge_index_expired", "msg": "merge index expired; start a refresh"})
        started.clear()
        unblock.clear()
        assert doors.http("system", "POST", path, {"refresh": "start"}) == (200, {"scan": "running"})
        assert started.wait(2)
        worker = next(thread for thread in threading.enumerate() if thread.name == "keeper-merge-index")
        unblock.set()
        worker.join(5)
        assert doors.http("system", "POST", path, {"refresh": "status"}) == (200, {"scan": "ready"})
        assert doors.http("system", "POST", path, {"apply": False})[0] == 200
        assert held == [False, False]
    finally:
        unblock.set()
        doors.close()


def test_a_failed_refresh_does_not_leave_the_earlier_warm_snapshot_valid(env, monkeypatch):
    set_states(env)
    env.repo.land("c", "Plan-Item: demo:C", 85)
    env.store.warm_merge_scan()
    assert env.store._warm("demo")
    monkeypatch.setattr(type(env.store), "_refresh_merged_default_ref", staticmethod(lambda git, project: False))
    env.store.warm_merge_scan()
    assert not env.store._warm("demo")
    result = auto(env, require_seats=False)
    assert result["closed"] == [] and "merged_default_ref_refresh_failed" in result["listed"][0]["reason"]


def test_the_hosted_lane_lookup_is_done_while_warming_and_not_again_under_the_lock(env, tmp_path, monkeypatch):
    from plangraph.keeper import context_sources

    set_states(env)
    env.repo.land("c", "Plan-Item: demo:C", 86)
    env.repo.land("c-lane", "side work", 0, merge=False)  # an unmerged lane of C: a closed PR is behind it
    bare = tmp_path / "origin.git"
    git(tmp_path, "clone", "-q", "--bare", str(env.repo.root), str(bare))
    git(env.repo.root, "remote", "add", "origin", str(bare))
    asked = []
    monkeypatch.setattr(context_sources, "_github_repo", lambda origin: "o/r")
    monkeypatch.setattr(context_sources, "_closed_lane_pr", lambda *a: asked.append(a[3]) or 77)
    real = context_sources.work_index
    monkeypatch.setattr(context_sources, "work_index", lambda git, project, **kw: dict(
        real.__wrapped__(git, project, **kw) if hasattr(real, "__wrapped__") else {
            "commits": {"demo:C": [{"sha": "a" * 40}]}, "origin_stale": False, "prs": {}, "branches": [], "order": {}}))
    env.store.warm_merge_scan(env.store.merge_candidates())
    during_warm = list(asked)
    assert during_warm, "the warm step looks the hosted lanes up"
    result = auto(env, require_seats=False)
    assert asked == during_warm and [c["key"] for c in result["closed"]] == ["demo:C"]


def test_the_lane_cache_is_per_repository_and_a_frozen_cache_never_asks_the_forge(env, tmp_path, monkeypatch):
    from plangraph.keeper import context_sources

    first = env.repo
    first.land("c-lane", "side work", 0, merge=False)
    clone = tmp_path / "clone"
    git(tmp_path, "clone", "-q", str(first.root), str(clone))          # same branch name, same tip
    git(clone, "branch", "-f", "c-lane", git(first.root, "rev-parse", "c-lane"))
    adapter = GitAdapter({"x": str(first.root), "y": str(clone)})
    answers = {str(first.root): 77, str(clone): 0}                     # closed there, open here
    asked = []
    monkeypatch.setattr(context_sources, "_github_repo", lambda origin: "o/r")
    monkeypatch.setattr(context_sources, "_closed_lane_pr", lambda g, repo, hosted, branch, tip:
                        asked.append(repo) or answers[repo])
    cache = {}
    assert context_sources.open_lanes(adapter, "x", "demo:C", cache=cache) == []
    assert context_sources.open_lanes(adapter, "y", "demo:C", cache=cache) == ["c-lane"]
    assert len(asked) == 2
    assert context_sources.open_lanes(adapter, "x", "demo:C", cache={}, frozen=True) is None
    assert len(asked) == 2 and context_sources.open_lanes(adapter, "x", "demo:C", cache=cache, frozen=True) == []


def test_a_lane_answer_is_per_origin_and_an_expired_warm_snapshot_asks_the_forge_nothing(env, tmp_path, monkeypatch):
    from plangraph.keeper import context_sources

    set_states(env)
    env.repo.land("c", "Plan-Item: demo:C", 87)
    env.repo.land("c-lane", "side work", 0, merge=False)
    slug = ["o/closed"]
    asked = []
    monkeypatch.setattr(context_sources, "_github_repo", lambda origin: slug[0])
    monkeypatch.setattr(context_sources, "_closed_lane_pr", lambda g, repo, hosted, branch, tip:
                        asked.append(hosted) or (77 if hosted == "o/closed" else 0))
    adapter = env.store.ctx["git"]
    cache = {}
    assert context_sources.open_lanes(adapter, "demo", "demo:C", cache=cache) == []
    slug[0] = "o/open"    # the checkout's origin changed: the old forge's answer says nothing about the new one
    assert context_sources.open_lanes(adapter, "demo", "demo:C", cache=cache) == ["c-lane"]
    assert asked == ["o/closed", "o/open"]
    run = subprocess.run
    monkeypatch.setattr(subprocess, "run", lambda argv, *a, **kw:
                        subprocess.CompletedProcess(argv, 0, "[]") if argv[0] == "gh"
                        else run(argv, *a, **kw))
    # the API's run is frozen: warm, with the cache emptied (a tip that moved) the lane is unknown; unwarmed, the run refuses
    asked.clear()
    env.store.warm_merge_scan(env.store.merge_candidates())
    warmed = len(asked)
    env.store.__dict__["_lanes"].clear()
    result = auto(env, require_seats=False, frozen=True)
    assert len(asked) == warmed and result["closed"] == []
    assert "unmerged_work_or_lanes_unknown" in result["listed"][0]["reason"]
    env.store.__dict__["_warmed"] = {}
    result = auto(env, require_seats=False, frozen=True)
    assert result["closed"] == [] and all("merge_index_not_warm" in r["reason"] for r in result["listed"])
    assert len(asked) == warmed


class RecordingGit(GitAdapter):
    """A git adapter that remembers every fetch it was asked to run."""

    def __init__(self, *a, **kw):
        super().__init__(*a, **kw)
        self.fetches = []

    def _run(self, repo, args, **kw):
        if "fetch" in args:
            self.fetches.append(list(args))
        return super()._run(repo, args, **kw)


def test_an_old_index_at_the_current_tip_closes_without_a_fetch(env):
    set_states(env)
    env.repo.land("c", "Plan-Item: demo:C", 88)
    env.store.ctx["git"] = recorder = RecordingGit({"demo": str(env.repo.root)})
    env.store.warm_merge_scan(env.store.merge_candidates())
    recorder.fetches.clear()
    for key, (stamp, index) in list(recorder._context_work_index.items()):
        recorder._context_work_index[key] = (stamp - 61, index)      # the index is 61 s old, the marker 0 s
    assert env.store._warm("demo")
    result = auto(env, require_seats=False, frozen=True)
    assert [row["key"] for row in result["closed"]] == ["demo:C"]
    assert recorder.fetches == []


def test_a_marker_that_outlives_the_cached_index_is_not_warm_and_nothing_is_fetched(env):
    """An advance of the default ref invalidates a published scan, whatever its age."""
    set_states(env)
    env.repo.land("c", "Plan-Item: demo:C", 88)
    env.store.ctx["git"] = recorder = RecordingGit({"demo": str(env.repo.root)})
    env.store.warm_merge_scan(env.store.merge_candidates())
    assert env.store._warm("demo")
    recorder.fetches.clear()

    env.repo.land("later", "Work after the cached tip", 89)
    assert not env.store._warm("demo")
    result = auto(env, require_seats=False, frozen=True)
    assert result["closed"] == []
    assert result["scan_errors"] == {"demo": "merge_index_tip_changed"}
    assert any(row["key"] == "demo:C" and "merge_index_tip_changed" in row["reason"]
               for row in result["listed"])
    assert recorder.fetches == []


def test_a_revision_qualified_hint_is_held_to_the_warm_index_and_the_proof_never_refreshes(env):
    set_states(env)
    head = env.repo.land("c", "Plan-Item: demo:C", 89)
    merge = git(env.repo.root, "rev-parse", "HEAD")
    env.conn.execute("UPDATE items SET description=? WHERE key='demo:C'", (f"Merge-Repo: demo {merge}",))
    env.store.ctx["git"] = recorder = RecordingGit({"demo": str(env.repo.root)})
    env.store.__dict__["_warmed"] = {}                                 # the marker has expired
    result = auto(env, require_seats=False, frozen=True)
    assert result["closed"] == [] and "merge_index_not_warm" in result["listed"][0]["reason"]
    assert recorder.fetches == []
    with pytest.raises(Refused, match="merge_index_not_warm"):       # nor does the proof path refresh when frozen
        env.store.__dict__["_frozen_lanes"] = True
        try:
            env.store._merged_work_commits(env.store._item("demo:C"))
        finally:
            env.store.__dict__["_frozen_lanes"] = False
    assert recorder.fetches == []


def test_off_closes_a_merge_without_a_review_run_and_flags_it(env):
    """Train case: the merge commit carries Plan-Item trailers and no Review-Run line."""
    set_states(env)
    env.store.require_seats = False
    env.repo.land("c", "Plan-Item: demo:C", 1090)
    result = auto(env)
    assert [c["key"] for c in result["closed"]] == ["demo:C"]
    flag = result["closed"][0]["flags"]["seats_missing"]
    assert flag["run_ids"] == [] and "NO-WITNESS" in flag["reason"]
    assert result["require_seats"] is False
    assert state(env, "demo:C")["state"] == "done"
    assert env.store._evidence("demo:C")[-1]["ref"]["flags"] == result["closed"][0]["flags"]
    assert env.store.verify_integrity() == []


def test_an_explicit_require_seats_true_overrides_the_off_setting(env):
    set_states(env)
    env.store.require_seats = False
    env.repo.land("c", "Plan-Item: demo:C", 1090)
    result = auto(env, require_seats=True)
    assert result["closed"] == [] and result["require_seats"] is True
    assert "NO-WITNESS" in result["listed"][0]["reason"]
    assert state(env, "demo:C")["state"] == "in_review"


def test_off_closes_witnessed_merges_without_a_flag_and_leaves_sensitive_cards(env):
    set_states(env)
    env.store.require_seats = False
    head = env.repo.land("c", "Plan-Item: demo:C", 1)
    seat(env, "demo:C", head)
    env.repo.land("s", "Plan-Item: demo:S", 2)
    result = auto(env)
    assert [c["key"] for c in result["closed"]] == ["demo:C"] and "flags" not in result["closed"][0]
    assert [r["key"] for r in result["listed"]] == ["demo:S"]
    assert state(env, "demo:S")["state"] == "in_review"


@pytest.mark.parametrize("style", ["revert", "drop", "legacy", "bare-drop"])
def test_reverted_delivery_is_ready_and_claimable_until_landed_again(env, style):
    from plangraph.keeper import context_sources as source

    root = env.repo.root
    adapter = env.store.ctx["git"]
    env.repo.land("first", "Plan-Item: demo:A", 57)
    first_merge = git(root, "rev-parse", "main")
    if style == "revert":
        message = f'Revert "work"\n\nThis reverts commit {first_merge}.'
    elif style == "drop":
        message = f"Train 9: drop b41\n\nThis reverts commit {first_merge}.\n\nDropped-Part: demo:A"
    elif style == "legacy":
        message = "Train 9: drop b41 (revert its merge)\n\nPlan-Item: demo:A"
    else:
        message = "Train 9: drop\n\nPlan-Item: demo:A"
    git(root, "commit", "--allow-empty", "-qm", message)
    pinned = git(root, "rev-parse", "main")
    assert source.plan_item_commits(adapter, "demo", "demo:A", head=pinned, limit=None) == []
    index = source.work_index(adapter, "demo", fresh=True)
    assert source.indexed_work(index, "demo:A")["commits"] == []
    assert "demo:A" in env.store.ready(env.p("reader"))
    assert auto(env, require_seats=False)["closed"] == []
    with pytest.raises(Refused, match="merged_on_default_missing"):
        env.store.close_merged(env.p("router"), "demo:A", "D-5504", from_open=True, apply=True)
    to_claimed(env, "demo:A")
    env.repo.land("again", "Plan-Item: demo:A", 58)
    index = source.work_index(adapter, "demo", fresh=True)
    assert [c["merge"]["pr"] for c in source.indexed_work(index, "demo:A")["commits"]] == [58]
    assert [c["key"] for c in auto(env, require_seats=False)["closed"]] == ["demo:A"]


def test_reverting_a_revert_restores_delivery_on_both_read_paths(env, monkeypatch):
    from plangraph.keeper import context_sources as source

    root = env.repo.root
    adapter = env.store.ctx["git"]
    git(root, "checkout", "-qb", "part")
    (root / "feature.txt").write_text("delivered\n")
    git(root, "add", "feature.txt")
    git(root, "commit", "-qm", "work\n\nPlan-Item: demo:A")
    delivery = git(root, "rev-parse", "HEAD")
    git(root, "checkout", "-q", "main")
    git(root, "merge", "--no-ff", "-qm", "Landing part (#57)", "part")
    git(root, "branch", "-D", "part")
    landing = git(root, "rev-parse", "HEAD")
    git(root, "revert", "--no-edit", "-m", "1", landing)

    def commits():
        tip = git(root, "rev-parse", "HEAD")
        pinned = source.plan_item_commits(adapter, "demo", "demo:A", head=tip, limit=None)
        index = source.work_index(adapter, "demo", fresh=True)
        indexed = source.indexed_work(index, "demo:A")["commits"]
        return [c["sha"] for c in pinned], [c["sha"] for c in indexed]

    assert commits() == ([], [])
    # A newer descendant with an older committer date still takes effect first.
    git(root, "branch", "reverted-tip")
    monkeypatch.setenv("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z")
    git(root, "revert", "--no-edit", "HEAD")
    monkeypatch.delenv("GIT_COMMITTER_DATE")
    assert commits() == ([delivery], [delivery])
    git(root, "revert", "--no-edit", "HEAD")
    assert commits() == ([], [])


def test_a_failed_scan_reports_its_reason_over_http(env, tmp_path, monkeypatch):
    from door_util import Doors

    monkeypatch.setattr(type(env.store), "_refresh_merged_default_ref",
                        staticmethod(lambda git, project: False))
    env.store.warm_merge_scan(env.store.merge_candidates())
    doors = Doors(env, tmp_path)
    try:
        status, body = doors.http("system", "POST", "/v1/close_merged_auto", {"project": "demo"})
        assert status == 200 and body["closed"] == []
        assert body["scan_errors"] == {"demo": "merged_default_ref_refresh_failed"}
        assert all("merged_default_ref_refresh_failed" in row["reason"] for row in body["listed"])
    finally:
        doors.close()


@pytest.mark.parametrize("env", ["sqlite", pytest.param("postgres", marks=pytest.mark.skipif(
    not os.environ.get("PG_DSN"), reason="PG_DSN not set"))], indirect=True)
def test_auto_close_continues_by_key_after_a_page_changes_state(env):
    env.repo.land("a-page", "Plan-Item: demo:A", 91)
    env.repo.land("b-page", "Plan-Item: demo:B", 92)
    first = auto(env, project="demo", require_seats=False, limit=1)
    assert [row["key"] for row in first["closed"]] == ["demo:A"]
    assert first["next_after"] == "demo:A"
    second = auto(env, project="demo", require_seats=False, limit=1, after=first["next_after"])
    assert [row["key"] for row in second["closed"]] == ["demo:B"]


def test_refresh_reads_only_new_commit_history(env, monkeypatch):
    from plangraph.keeper import context_sources

    env.repo.land("old", "Plan-Item: demo:A", 93)
    adapter = env.store.ctx["git"]
    previous = context_sources.work_index(adapter, "demo", fresh=True, incremental=True)
    env.repo.land("new", "Plan-Item: demo:B", 94)
    read = []
    real = adapter._run

    def track(repo, args, **kw):
        result = real(repo, args, **kw)
        if args[:2] == ["log", "--all"]:
            read.append((args, result.stdout))
        return result

    monkeypatch.setattr(adapter, "_run", track)
    index = context_sources.work_index(adapter, "demo", fresh=True, incremental=True)
    assert len(read) == 1 and "^" + previous["target"] in read[0][0]
    assert "Plan-Item: demo:A" not in read[0][1]
    assert [context_sources.indexed_work(index, f"demo:{key}")["commits"][0]["merge"]["pr"]
            for key in "AB"] == [93, 94]
    context_sources.work_index(adapter, "demo", fresh=True, incremental=True)
    assert len(read) == 1


def test_items_from_the_same_merge_share_immutable_proof_metadata(env, monkeypatch):
    env.repo.land("two-keys", "Plan-Item: demo:A\nPlan-Item: demo:B", 95)
    adapter = env.store.ctx["git"]
    reads = []
    real = adapter._run

    def record(repo, args, **kwargs):
        if args[:3] == ["show", "-s", "--format=%P%x20%cI"]:
            reads.append(args[-1])
        return real(repo, args, **kwargs)

    monkeypatch.setattr(adapter, "_run", record)
    env.store.warm_merge_scan(env.store.merge_candidates())
    result = auto(env, require_seats=False, frozen=True)
    assert [row["key"] for row in result["closed"]] == ["demo:A", "demo:B"]
    assert reads == [git(env.repo.root, "rev-parse", "main")]


def test_a_direct_push_with_a_plan_item_trailer_does_not_auto_close(env):
    git(env.repo.root, "commit", "--allow-empty", "-qm", "direct work\n\nPlan-Item: demo:A")
    result = auto(env, require_seats=False)
    assert result["closed"] == []
    assert any(row["key"] == "demo:A" and "merged_pr_missing" in row["reason"]
               for row in result["listed"])
