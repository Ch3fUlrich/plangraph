"""LE-BATCH-LAND-CLOSE-PATH-REFUSED: a landed batch closes its parts and its batch item in one step."""
import json

import pytest

from door_util import Doors
from keeper_util import World, defn, seed, to_in_review
from plangraph.keeper import auth, context_sources
from plangraph.keeper.evidence_decisions import DecisionsAdapter
from plangraph.keeper.evidence_git import GitAdapter
from plangraph.keeper.evidence_spawner import SpawnerRecordAdapter
from plangraph.keeper.errors import Refused
from test_keeper_merge_close_auto import Repo, git


def seat_record(root, run, key, head):
    path = root / "fixture" / run / "record.json"
    path.parent.mkdir(parents=True, mode=0o700, exist_ok=True)
    for parent in (root, root / "fixture"):
        parent.chmod(0o700)
    path.write_text(json.dumps({
        "run_id": run, "host": "fixture", "item_key": key, "role": "review", "status": "completed",
        "exit_code": 0, "served_model": "gemini-test", "finish_reason": "stop", "attempts": [{}],
        "head_sha": head, "completion": {"head_sha": head},
        "stdout_tail": "TEST_GAMING: no\nVERDICT: PASS\n"}), encoding="utf-8")
    path.chmod(0o600)


@pytest.mark.parametrize("dependency_in_train", [False, True])
def test_verified_landing_records_unmet_dependency_and_can_settle(tmp_path, dependency_in_train):
    w = World(tmp_path, backend="sqlite")
    try:
        seed(w, [("PARENT", []), ("CHILD", ["PARENT"])])
        router = w.p("router")
        repo, head, merge = "example/repo", "c" * 40, "d" * 40
        lease = w.store.land(router, dict(repo=repo, action="acquire", owner="fixture"))

        def journal(action, **fields):
            return w.store.land(router, dict(lease, repo=repo, pr=100, action=action, **fields))

        parts = [dict(pr=2, head="b" * 40, items=["demo:CHILD"])]
        if dependency_in_train:
            parts.insert(0, dict(pr=1, head="a" * 40, items=["demo:PARENT"]))
        early = w.store.land(router, dict(repo=repo, action="preflight", parts=parts))["problems"]
        assert any("part #2 lacks a keeper-bound review" in problem for problem in early)
        assert ("demo:CHILD cannot land before demo:PARENT (run pg show demo:PARENT)" in early) != dependency_in_train
        assert journal("show")["train"] is None
        journal("prepare", base="0" * 40, head=head, mode="train-pr-merge", parts=parts)
        warning = "demo:CHILD cannot land before demo:PARENT"
        if dependency_in_train:
            journal("check_dependencies", head=head)
        else:
            with pytest.raises(Refused, match=warning) as refusal:
                journal("check_dependencies", head=head)
            assert refusal.value.code == "conflict"
        assert journal("show")["train"]["merge"] is None

        # The host already confirms the merge. Only the child actually landed.
        landed = journal("landed", merge=merge, included=[2])
        assert (landed["merge"], landed["included"], landed["dependency_warning"]) == (merge, [2], warning)
        assert journal("landed", merge=merge, included=[2]) == landed
        assert journal("show")["train"] == landed
        assert "evidence" not in journal("advance", merge=merge, step="evidence")["open_steps"]
    finally:
        w.close()


@pytest.mark.parametrize("legacy", [False, True])
def test_deploy_step_is_journaled_between_evidence_and_close_parts(tmp_path, legacy):
    """Require a deploy receipt for new trains and preserve the legacy cursor."""
    w = World(tmp_path, backend="sqlite")
    try:
        seed(w, [("ONE", [])])
        router = w.p("router")
        repo, head, merge = "example/repo", "c" * 40, "d" * 40
        lease = w.store.land(router, dict(repo=repo, action="acquire", owner="fixture"))

        def journal(action, **fields):
            return w.store.land(router, dict(lease, repo=repo, pr=100, action=action, **fields))

        journal("prepare", base="0" * 40, head=head, mode="train-pr-merge", parts=[dict(pr=1, head="a" * 40, items=["demo:ONE"])])
        if legacy:
            row = w.store.conn.execute("SELECT manifest FROM landing_trains WHERE repo=? AND pr=100", (repo,)).fetchone()
            manifest = json.loads(row["manifest"])
            manifest.pop("deploy_required", None)
            w.store.conn.execute("UPDATE landing_trains SET manifest=? WHERE repo=? AND pr=100", (json.dumps(manifest), repo))
        landed = journal("landed", merge=merge, included=[1])
        if legacy:
            assert journal("advance", merge=merge, step="evidence")["open_steps"] == ["close_parts", "host_sync", "cleanup"]
            closed = journal("advance", merge=merge, step="close_parts")
            assert closed["open_steps"] == ["host_sync", "cleanup"] and "deploy" not in closed
            with pytest.raises(Refused, match="deploy receipt"):
                journal("advance", merge=merge, step="deploy", deploy={"outcome": "maybe"})
            with pytest.raises(Refused, match="deploy step"):
                journal("advance", merge=merge, step="deploy", deploy={"outcome": "skipped"})
            return
        assert landed["open_steps"] == ["evidence", "deploy", "close_parts", "host_sync", "cleanup"]
        with pytest.raises(Refused, match="cursor is out of order"):
            journal("advance", merge=merge, step="deploy", deploy={"outcome": "skipped"})
        pending = journal("advance", merge=merge, step="evidence")
        assert pending["open_steps"] == ["deploy", "close_parts", "host_sync", "cleanup"]
        with pytest.raises(Refused, match="deploy receipt"):
            journal("advance", merge=merge, step="close_parts")
        assert journal("show")["train"] == pending
        with pytest.raises(Refused, match="deploy receipt"):
            journal("advance", merge=merge, step="deploy")
        with pytest.raises(Refused, match="deploy receipt"):
            journal("advance", merge=merge, step="deploy", deploy={"outcome": "maybe"})
        done = journal("advance", merge=merge, step="deploy", deploy={"outcome": "applied", "plan": "e" * 64})
        assert done["open_steps"] == ["close_parts", "host_sync", "cleanup"]
        assert done["deploy"] == {"outcome": "applied", "plan": "e" * 64}
        # A repeated advance keeps the first receipt.
        assert journal("advance", merge=merge, step="deploy", deploy={"outcome": "skipped"})["deploy"] == done["deploy"]
        with pytest.raises(Refused, match="deploy receipt"):
            journal("advance", merge=merge, step="deploy", deploy={"outcome": "maybe"})
        assert journal("advance", merge=merge, step="close_parts")["open_steps"] == ["host_sync", "cleanup"]
        with pytest.raises(Refused, match="deploy receipt"):
            journal("advance", merge=merge, step="deploy", deploy={"outcome": "applied", "plan": "junk"})
        assert journal("advance", merge=merge, step="deploy", deploy=done["deploy"])["deploy"] == done["deploy"]
    finally:
        w.close()


def test_train_receipts_cover_only_verified_heads_with_every_manifest_item(batch):
    router = batch.p("router")
    repo = "example/repo"
    lease = batch.store.land(router, dict(repo=repo, action="acquire", owner="fixture"))
    start = int(batch.clock()) - 1
    head = batch.parts["A"]
    run = "run-train-a"
    part = dict(pr=1, head=head, items=["demo:A"], review_runs={"demo:A": run})

    def prepare(parts):
        return batch.store.land(router, dict(lease, repo=repo, pr=100, action="prepare",
                                           base="0" * 40, head=batch.batch_head, parts=parts))

    seat_record(batch.mirror, run, "demo:A", batch.parts["B"])
    with pytest.raises(Refused, match="no explicit ACCEPT"):
        prepare([part])
    assert batch.store.review_receipts(router, start, int(batch.clock()) + 1)["head_acceptances"] == []

    seat_record(batch.mirror, run, "demo:A", head)
    prepare([dict(part, items=["demo:A", "demo:B"])])
    assert batch.store.review_receipts(router, start, int(batch.clock()) + 1)["head_acceptances"] == []

    prepare([part])
    accepted_at = batch.clock()
    batch.clock.advance(1)
    prepare([part])
    assert batch.store.review_receipts(router, start, int(batch.clock()) + 1)["head_acceptances"] == [
        dict(head=head, seat_runs=[run], accepted_at=accepted_at),
    ]


@pytest.fixture
def batch(tmp_path):
    """Parts A, B and C (standard) and the batch item BATCH (tier none), all in review, landed as one batch PR."""
    (tmp_path / "w").mkdir()
    (tmp_path / "repo").mkdir()
    w = World(tmp_path / "w", backend="sqlite")
    w.store.require_seats = True  # the refusal tests below run with the seat gate on
    token = auth.add_principal(w.conn, "spawner", "spawner", [])
    w.principals["spawner"] = auth.authenticate(w.conn, token)
    w.store.create_items(w.p("router"), [
        defn("A", review_tier="standard"), defn("B", review_tier="standard"),
        defn("C", review_tier="standard"), defn("BATCH", review_tier="none", evidence_kinds=("decision",)),
        defn("G", ["A", "B", "C", "BATCH"], kind="goal")])
    for key in "ABC":
        to_in_review(w, f"demo:{key}")
    to_in_review(w, "demo:BATCH")
    repo = Repo(tmp_path / "repo")
    root = repo.root
    parts = {}
    git(root, "checkout", "-q", "-b", "batch")
    for number, key in ((1, "A"), (2, "B"), (3, "C")):
        git(root, "checkout", "-q", "-b", f"part{key}", "main")
        git(root, "commit", "--allow-empty", "-q", "-m", f"part {key}\n\nPlan-Item: demo:{key}\n")
        parts[key] = git(root, "rev-parse", "HEAD")
        git(root, "checkout", "-q", "batch")
        git(root, "merge", "--no-ff", "-q", "-m", f"Merge PR #{number}: part {key}", f"part{key}")
    w.parts, w.repo, w.mirror = parts, repo, tmp_path / "mirror"
    w.batch_head = git(root, "rev-parse", "HEAD")
    git(root, "checkout", "-q", "main")
    w.store.ctx = {"git": GitAdapter({"demo": str(root)}), "spawner_records": SpawnerRecordAdapter(w.mirror)}
    w.tmp = tmp_path
    yield w
    w.close()


def land(w, cited=("A", "B"), body_keys=("A", "B", "C", "BATCH")):
    lines = [f"Plan-Item: demo:{key}" for key in body_keys]
    for key in cited:
        seat_record(w.mirror, f"run-part-{key.lower()}-0", f"demo:{key}", w.parts[key])
        lines.append(f"Review-Run: demo:{key} run-part-{key.lower()}-0 {w.parts[key]}")
    git(w.repo.root, "merge", "--no-ff", "-q", "-m", "Merge pull request #100 from x/batch\n\n" + "\n".join(lines),
        "batch")


def test_a_landed_batch_closes_every_part_and_the_batch_item_without_manual_evidence(batch):
    land(batch)
    result = batch.store.close_merged_auto(batch.p("system"))
    closed = {c["key"] for c in result["closed"]}
    assert closed == {"demo:A", "demo:B", "demo:BATCH"}
    assert [(r["key"], "NO-WITNESS" in r["reason"]) for r in result["listed"]] == [("demo:C", True)]
    for key in ("demo:A", "demo:B", "demo:BATCH"):
        assert batch.store._item(key)["state"] == "done"
    assert batch.store._item("demo:C")["state"] == "in_review"
    assert batch.store.verify_integrity() == []


def test_a_part_without_a_seat_run_still_refuses_with_no_witness(batch):
    land(batch, cited=("A",))
    result = batch.store.close_merged_auto(batch.p("system"))
    assert {c["key"] for c in result["closed"]} == {"demo:A", "demo:BATCH"}
    assert sorted(r["key"] for r in result["listed"]) == ["demo:B", "demo:C"]
    assert all("NO-WITNESS" in r["reason"] for r in result["listed"])


def test_off_closes_a_part_without_a_seat_run_and_flags_it(batch):
    batch.store.require_seats = False
    land(batch, cited=("A",))
    result = batch.store.close_merged_auto(batch.p("system"))
    assert {c["key"] for c in result["closed"]} == {"demo:A", "demo:B", "demo:C", "demo:BATCH"}
    assert result["listed"] == []
    flagged = {c["key"] for c in result["closed"] if "seats_missing" in c.get("flags", {})}
    assert flagged == {"demo:B", "demo:C"}


def test_off_flag_cites_run_ids_from_the_landed_review_run_trailers(batch):
    batch.store.require_seats = False
    land(batch, cited=("A",))
    (batch.mirror / "fixture/run-part-a-0/record.json").unlink()  # the cited review's record is gone
    result = batch.store.close_merged_auto(batch.p("system"))
    flags = {c["key"]: c["flags"]["seats_missing"]["run_ids"] for c in result["closed"] if "flags" in c}
    assert flags["demo:A"] == ["run-part-a-0"]
    assert flags["demo:B"] == []


def test_a_citation_for_another_part_head_is_not_a_seat(batch):
    land(batch, cited=("A",))
    # the merge cites A's run with B's head: the head is no head of A's work
    git(batch.repo.root, "commit", "--amend", "-q", "-m", "Merge pull request #100\n\nPlan-Item: demo:A\n"
        f"Review-Run: demo:A run-part-a-0 {batch.parts['B']}")
    result = batch.store.close_merged_auto(batch.p("system"))
    assert "demo:A" not in {c["key"] for c in result["closed"]}


def test_the_router_verb_closes_a_part_on_the_batch_go_row(batch):
    land(batch)
    path = batch.tmp / "DECISIONS.md"
    path.write_text(f"| D-6070 | demo | GO {batch.batch_head[:8]} |\n", encoding="utf-8")
    batch.store.ctx["decisions"] = DecisionsAdapter(path)
    assert batch.store.close_merged(batch.p("router"), "demo:A", "D-6070")["state"] == "done"
    with pytest.raises(Refused, match="NO-WITNESS"):
        batch.store.close_merged(batch.p("router"), "demo:C", "D-6070")


def test_a_merge_commit_carrying_the_trailer_binds_its_own_second_parent_after_later_merges(batch):
    land(batch)
    git(batch.repo.root, "checkout", "-q", "-b", "later", "main")
    git(batch.repo.root, "commit", "--allow-empty", "-q", "-m", "later")
    git(batch.repo.root, "checkout", "-q", "main")
    git(batch.repo.root, "merge", "--no-ff", "-q", "-m", "Merge pull request #101 from x/later", "later")
    commits = context_sources.plan_item_commits(
        GitAdapter({"demo": str(batch.repo.root)}), "demo", "demo:BATCH", fetch=False, limit=None)
    assert [c["merge"]["pr"] for c in commits] == [100]
    merge = commits[0]["merge"]["sha"]
    assert git(batch.repo.root, "rev-parse", f"{merge}^2") == batch.batch_head


def test_a_later_unreviewed_merge_of_the_same_item_keeps_it_open(batch):
    land(batch)
    git(batch.repo.root, "checkout", "-q", "-b", "follow", "main")
    git(batch.repo.root, "commit", "--allow-empty", "-q", "-m", "follow up\n\nPlan-Item: demo:A\n")
    git(batch.repo.root, "checkout", "-q", "main")
    git(batch.repo.root, "merge", "--no-ff", "-q", "-m", "Merge pull request #101 from x/follow", "follow")
    result = batch.store.close_merged_auto(batch.p("system"))
    assert "demo:A" not in {c["key"] for c in result["closed"]}
    assert any(r["key"] == "demo:A" and "insufficient_seat_families" in r["reason"] for r in result["listed"])


def test_a_cited_head_that_never_landed_is_not_a_seat(batch):
    git(batch.repo.root, "checkout", "-q", "-b", "offshoot", "main")
    git(batch.repo.root, "commit", "--allow-empty", "-q", "-m", "orphan\n\nPlan-Item: demo:A\n")
    orphan = git(batch.repo.root, "rev-parse", "HEAD")
    git(batch.repo.root, "checkout", "-q", "main")
    batch.parts["A"] = orphan          # the seat record and the citation name a branch that is no part of the merge
    land(batch, cited=("A",), body_keys=("A",))
    result = batch.store.close_merged_auto(batch.p("system"))
    assert "demo:A" not in {c["key"] for c in result["closed"]}
    assert any(r["key"] == "demo:A" and "NO-WITNESS" in r["reason"] for r in result["listed"])


def test_a_batch_that_brought_more_of_the_item_than_its_cited_parts_needs_its_own_seat(batch):
    # a second commit of A inside the batch that no citation covers
    git(batch.repo.root, "checkout", "-q", "batch")
    git(batch.repo.root, "commit", "--allow-empty", "-q", "-m", "more of A\n\nPlan-Item: demo:A\n")
    batch.batch_head = git(batch.repo.root, "rev-parse", "HEAD")
    git(batch.repo.root, "checkout", "-q", "main")
    land(batch)
    result = batch.store.close_merged_auto(batch.p("system"))
    assert "demo:A" not in {c["key"] for c in result["closed"]}
    assert any(r["key"] == "demo:A" and "NO-WITNESS" in r["reason"] for r in result["listed"])


def test_a_nested_merge_carrying_the_item_must_be_covered_by_a_cited_part(batch):
    git(batch.repo.root, "checkout", "-q", "-b", "inner", "main")
    git(batch.repo.root, "commit", "--allow-empty", "-q", "-m", "inner work")
    git(batch.repo.root, "checkout", "-q", "batch")
    git(batch.repo.root, "merge", "--no-ff", "-q", "-m", "Merge inner\n\nPlan-Item: demo:A\n", "inner")
    batch.batch_head = git(batch.repo.root, "rev-parse", "HEAD")
    git(batch.repo.root, "checkout", "-q", "main")
    land(batch)
    result = batch.store.close_merged_auto(batch.p("system"))
    assert "demo:A" not in {c["key"] for c in result["closed"]}
    assert any(r["key"] == "demo:A" and "NO-WITNESS" in r["reason"] for r in result["listed"])


# --- a merge closes its items by code (MERGE-CLOSES-ITEMS-NO-AGENT-CALL and its lessons) ---
from test_keeper_deploy_gate_paths import frozen  # noqa: E402
from test_keeper_merge_close_auto import auto, env, set_states, state, two_repos  # noqa: E402,F401 - env is a fixture


def commit_files(root, branch, key, paths, base="main"):
    git(root, "checkout", "-q", "-b", branch, base)
    for path in paths:
        (root / path).parent.mkdir(parents=True, exist_ok=True)
        (root / path).write_text(f"{branch}\n")
    git(root, "add", "-A")
    git(root, "commit", "-q", "-m", f"work {branch}\n\nPlan-Item: {key}\n")


def test_one_repository_registered_under_two_names_closes_instead_of_refusing_ambiguous(env):  # noqa: F811
    set_states(env)
    data = two_repos(env)
    env.store.ctx["git"] = GitAdapter({"demo": str(env.repo.root), "data": str(data.root),
                                       "data-alias": str(data.root) + "/."})
    data.land("w1", "Plan-Item: demo:C", 400)
    result = auto(env, require_seats=False)
    assert [c["key"] for c in result["closed"]] == ["demo:C"] and result["listed"] == []
    assert env.store._scan_projects(state(env, "demo:B")) == ["demo", "data"]


def test_a_train_lands_on_one_approval_and_closes_items_that_ship_no_runtime_without_a_deploy_line(env):  # noqa: F811
    """APPROVED-BY train: no GO row, no seat run, no deploy line; a part that ships code waits for deploy proof."""
    for key in ("A", "B", "C"):
        env.store.edit_definition(env.p("router"), f"demo:{key}", {"note": ""})
        to_in_review(env, f"demo:{key}")
    root = env.repo.root
    git(root, "checkout", "-q", "-b", "train", "main")
    parts = ((1, "A", ["tests/test_a.py", "docs/a.md"]), (2, "B", ["changelog.d/b.md", "skills/b/SKILL.md"]),
             (3, "C", ["src/plangraph/c.py", "tests/test_c.py"]))
    for number, key, paths in parts:
        commit_files(root, f"part{key}", f"demo:{key}", paths, base="train")
        git(root, "checkout", "-q", "train")
        git(root, "merge", "--no-ff", "-q", "-m", f"Merge PR #{number}: part {key}", f"part{key}")
    git(root, "checkout", "-q", "main")
    git(root, "merge", "--no-ff", "-q", "-m", "batch att: #1 #2 #3 (#100)\n\n"
        + "\n".join(f"Plan-Item: demo:{k}" for k in "ABC"), "train")
    result = auto(env, require_seats=False)
    assert sorted(c["key"] for c in result["closed"]) == ["demo:A", "demo:B"]
    assert [(r["key"], "live_evidence_missing" in r["reason"]) for r in result["listed"]] == [("demo:C", True)]
    assert {p["pr"] for c in result["closed"] for p in c["prs"]} == {100}
    assert state(env, "demo:C")["state"] == "in_review"


def lane_merge(env, decisions_row):
    """``demo:B`` lands through ``Merge lane/b into main (D-123 ...)``: a merge without a pull request."""
    to_in_review(env, "demo:B")
    head = env.repo.land("b", "Plan-Item: demo:B", None, merge=False)
    git(env.repo.root, "merge", "--no-ff", "-q", "-m", "Merge lane/b into main (D-123 lane merge)", "b")
    merge = git(env.repo.root, "rev-parse", "HEAD")
    path = env.repo.root.parent / "DECISIONS.md"
    path.write_text(decisions_row(merge, head), encoding="utf-8")
    env.store.ctx["decisions"] = DecisionsAdapter(path)
    return merge


@pytest.mark.parametrize("run", [auto, frozen])
def test_a_lane_merge_without_a_pr_closes_on_the_decision_row_naming_its_merge(env, run):  # noqa: F811
    merge = lane_merge(env, lambda merge, head: f"| D-123 | demo | merged lane/b as {merge[:12]} |\n")
    result = run(env, require_seats=False)
    assert [c["key"] for c in result["closed"]] == ["demo:B"]
    proof = result["closed"][0]["prs"][0]
    assert (proof["pr"], proof["decision_id"], proof["lane_merge"], proof["merge_sha"]) == (None, "D-123", True, merge)
    assert "go_row_missing" not in result["closed"][0].get("landing_flags", {})


@pytest.mark.parametrize("row", [lambda merge, head: f"| D-123 | demo | merged lane/b as {head[:12]} |\n",
                                 lambda merge, head: f"| D-124 | demo | merged lane/b as {merge[:12]} |\n"])
def test_a_lane_merge_without_a_row_naming_its_merge_still_refuses(env, row):  # noqa: F811
    lane_merge(env, row)
    result = auto(env, require_seats=False)
    assert result["closed"] == [] and "merged_pr_missing" in result["listed"][0]["reason"]


def test_review_missing_facts_use_exact_counted_witnesses_and_report_the_count(batch, monkeypatch):
    land(batch, cited=())
    store = batch.store
    store.warm_merge_scan(store.merge_candidates())
    since = "2026-01-01T00:00:00Z"
    calls = []

    def project(facts):
        calls.append(facts)
        return {"since": since, "count": 1, "heads": [], "unavailable": facts["unavailable"]}

    monkeypatch.setattr("plangraph.keeper.store_worker_helpers.project_review_missing", project)
    router = batch.p("router")
    assert store.review_missing(router, "demo", since)["count"] == 1
    assert {row["key"] for row in calls[-1]["landings"]} == {"demo:A", "demo:B", "demo:C"}
    assert {row["head"] for row in calls[-1]["landings"]} == {batch.batch_head}
    assert calls[-1]["counted"] == []
    for run, head in [("run-stale", batch.parts["A"]), ("run-exact", batch.batch_head)]:
        seat_record(batch.mirror, run, "demo:A", head)
        store.record_run(batch.p("spawner"), "demo:A", {"run_id": run, "phase": "finished", "rc": 0})
        store.review_missing(router, "demo", since)
        assert calls[-1]["counted"] == ([] if run == "run-stale" else [
            {"repo": "demo", "head": batch.batch_head, "key": "demo:A"}])
    for run, head, passed in [("run-oldbound", batch.parts["B"], 1),
                              ("run-refused", batch.batch_head, 0),
                              ("run-bound", batch.batch_head, 1),
                              ("run-repeat", batch.batch_head, 1)]:
        with store._write():
            store._record_seat(run, "admission", "demo:B", {"key": "demo:B", "head": head})
            store._record_seat(run, "outcome", "demo:B", {"key": "demo:B", "reviews_passed": passed})
        store.review_missing(router, "demo", since)
        expect = {"demo:A", "demo:B"} if run in ("run-bound", "run-repeat") else {"demo:A"}
        assert len(calls[-1]["counted"]) == len(expect)
        assert {row["key"] for row in calls[-1]["counted"]} == expect
    assert store.alerts(router, "demo")["review_missing"]["count"] == 1
    assert store.digest(router)["review_missing"]["demo"]["count"] == 1
    assert store.verify_integrity() == []
    doors = Doors(batch, batch.tmp)
    try:
        code, stdout, stderr = doors.pg("router", "review-missing", "--project", "demo", "--since", since, json_out=True)
        assert code == 0, stderr
        assert json.loads(stdout)["count"] == 1
        status, response = doors.http("reader", "GET", "/v1/review_missing?project=demo")
        assert status == 403 and response["error"] == "forbidden"
    finally:
        doors.close()


def test_review_missing_preserves_prs_when_an_octopus_landing_is_unverified(batch):
    land(batch, cited=())
    root = batch.repo.root
    main = git(root, "rev-parse", "HEAD")
    tree = git(root, "rev-parse", "HEAD^{tree}")
    side_a = git(root, "commit-tree", tree, "-p", main, "-m", "octopus part\n\nPlan-Item: demo:A")
    side_b = git(root, "commit-tree", tree, "-p", main, "-m", "other octopus part")
    octopus = git(root, "commit-tree", tree, "-p", main, "-p", side_a, "-p", side_b,
                  "-m", "octopus landing")
    git(root, "update-ref", "refs/heads/main", octopus, main)

    store = batch.store
    store.warm_merge_scan(store.merge_candidates())
    facts = store._review_missing_facts("demo", 0, store.now())
    assert facts["unavailable"] == {"demo": "landing_proof_unavailable"}
    assert {(row["pr"], row["head"], row["key"]) for row in facts["landings"]} == {
        (100, batch.batch_head, f"demo:{key}") for key in "ABC"
    }
