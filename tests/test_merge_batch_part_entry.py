"""Batch assembly applies the part-entry predicate to every part (LAND-PART-ENTRY-CHECKS)."""
import os
import subprocess
import sys
from pathlib import Path

import pytest

from merge_batch_env import env_fixture

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
import merge_batch_build as build  # noqa: E402

pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="POSIX shell stubs")


@pytest.fixture
def env(tmp_path):
    yield from env_fixture(tmp_path)


def recording(code=0, out=""):
    calls = []

    def runner(argv):
        calls.append(argv)
        return code, out, ""

    return runner, calls


def test_each_part_is_checked_against_the_base_its_parent_and_the_heads_outside_its_chain():
    runner, calls = recording()
    heads = {1: "a" * 40, 2: "b" * 40, 3: "c" * 40, 4: "d" * 40}
    parent = {2: 1}                                   # 2 is stacked on 1; 3 and 4 stand alone
    assert build.part_entry_problems("main", [1, 2, 3, 4], heads, parent, runner) == []
    by_head = {c[2]: c for c in calls}
    assert by_head[heads[1]] == ["--part-entry", "origin/main", heads[1], "-", heads[3], heads[4]]
    assert by_head[heads[2]] == ["--part-entry", "origin/main", heads[2], heads[1], heads[3], heads[4]]
    assert by_head[heads[3]] == ["--part-entry", "origin/main", heads[3], "-", heads[1], heads[2], heads[4]]


def test_a_refusal_is_reported_per_part_with_its_reason():
    runner, _ = recording(1, "refused imported_history: merge abc takes def\n")
    problems = build.part_entry_problems("main", [7], {7: "e" * 40}, {}, runner)
    assert problems == ["PR #7: refused imported_history: merge abc takes def"]


def test_build_refuses_a_part_the_predicate_refuses_and_force_set_logs_it(env, tmp_path):
    env.branch_pr(1, {"app/a.py": "a = 1\n"})
    refusing = tmp_path / "refuse-policy"
    refusing.write_text("#!/bin/sh\necho 'refused shared_history: shares commits'\nexit 1\n")
    refusing.chmod(0o755)
    env.env["PG_POLICY_BIN"] = str(refusing)
    refused = env.run("build", "--name", "pe", "--prs", "1")
    assert refused.returncode != 0
    assert "part entry refused" in refused.stderr and "shared_history" in refused.stderr
    assert not env.calls("push")
    forced = env.run("build", "--name", "pe2", "--prs", "1", "--force-set")
    assert forced.returncode == 0, forced.stderr
    assert "FORCE-SET: building despite part entry" in forced.stderr


@pytest.mark.parametrize("path,runner_wide", [
    ("tests/conftest.py", True),
    ("tools/pgtest.py", True),
    ("rust-toolchain.toml", True),
    ("rust/worker-core/src/run/group_windows.rs", True),
    ("rust/worker-core/src/run/supervise.rs", True),
    ("rust/worker-core/src/stall/deadline.rs", True),
    ("src/plangraph/spawner/proc_kill.py", True),
    ("src/plangraph/planner/provider_stop.py", False),
])
def test_runner_wide_part_requires_full_ci_before_build(env, path, runner_wide):
    # The former runner-wide forge requirement is covered by the receipt reader
    # below. A build uses the writer gate for both change classes.
    env.branch_pr(1, {path: "value = 1\n"}, ci="none")
    result = env.run("build", "--name", "runner-wide", "--prs", "1", "--force-set")
    from merge_batch_plan import runner_wide_path

    assert runner_wide_path(path) == runner_wide
    assert result.returncode == 0, result.stderr
    assert not [call for call in env.calls("api") if "/actions/" in " ".join(call)]


@pytest.mark.parametrize("case", ["dispatch", "pull_request", "affected-only", "wrong-head",
                                 "wrong-tree", "failed-job"])
def test_runner_wide_receipt_proves_a_full_run_on_the_part_head(env, monkeypatch, case):
    from merge_batch_land import JOB_DISPLAY, SHARD_DISPLAY, render_body
    from merge_batch_plan import runner_wide_receipts

    head = env.branch_pr(1, {"tests/conftest.py": "value = 1\n"})
    tree = env.git("rev-parse", f"{head}^{{tree}}")
    monkeypatch.chdir(env.repo)
    event = "pull_request" if case in ("pull_request", "affected-only", "wrong-tree") else "workflow_dispatch"
    run = {"id": 51, "event": event, "head_sha": head if case != "wrong-head" else "f" * 40,
           "head_branch": "lane/p1", "status": "completed", "conclusion": "success",
           "run_attempt": 2, "pull_requests": [{"number": 1}]}
    names = [*JOB_DISPLAY.values(), *(f"{name} (shard {i} of 3)" for name in SHARD_DISPLAY.values()
                                     for i in range(1, 4))]
    jobs = [{"name": name, "status": "completed", "conclusion": "success"} for name in names]
    if case == "failed-job":
        jobs[-1]["conclusion"] = "skipped"

    def api(_verb, endpoint):
        if "/workflows/" in endpoint:
            return {"workflow_runs": [run]}
        if "/statuses?" in endpoint:
            if case == "affected-only":
                return []
            tested = "e" * 40 if case == "wrong-tree" else tree
            return [{"context": "ci-full", "state": "success",
                     "description": f"run 51 attempt 2 tree {tested}"}]
        assert "/runs/51/attempts/2/jobs?" in endpoint
        return {"jobs": jobs, "total_count": len(jobs)}

    pr = {"head": head, "ref": "lane/p1", "title": "Part", "own_paths": ["tests/conftest.py"]}
    if case in ("dispatch", "pull_request"):
        receipts = runner_wide_receipts("o/p", {1: pr}, [1], api=api)
        assert receipts == {1: 51}
        env.git("checkout", "-q", "main")
        env.git("merge", "--no-ff", "-m", "Merge fixture", head)
        merge = env.git("rev-parse", "HEAD")
        state = {"name": "train", "base": "main", "merged": [
            {"pr": 1, "head": head, "merge": merge, "items": [], "resolved": False}],
            "prs": {"1": dict(pr, full_ci_run=receipts[1])}, "skipped": [], "worktree": env.repo}
        assert "Full CI run 51" in render_body(state)
    else:
        with pytest.raises(build.MergeBatchError, match=f"runner-wide part {head} needs green full CI"):
            runner_wide_receipts("o/p", {1: pr}, [1], api=api)


def test_open_pull_requests_outside_the_batch_are_compared_too():
    runner, calls = recording()
    heads = {1: "a" * 40}
    opens = {9: {"head": "f" * 40, "ref": "other", "base": "main"}}
    build.part_entry_problems("main", [1], heads, {}, runner, opens=opens, refs={1: "mine"})
    assert calls == [["--part-entry", "origin/main", heads[1], "-", "f" * 40]]


def test_a_part_stacked_on_an_open_pull_request_outside_the_batch_names_it_as_its_parent():
    runner, calls = recording()
    heads = {2: "b" * 40}
    opens = {1: {"head": "a" * 40, "ref": "parent-branch", "base": "main"},
             3: {"head": "c" * 40, "ref": "alone", "base": "main"}}
    build.part_entry_problems("main", [2], heads, {}, runner, opens={**opens, 2: {"head": heads[2], "ref": "child", "base": "parent-branch"}},
                              refs={2: "child"})
    assert calls == [["--part-entry", "origin/main", heads[2], "a" * 40, "c" * 40]]


def info(head="a" * 40, ci="green", files=("src/plangraph/planner/provider_stop.py",), labels=()):
    return {"head": head, "ci": ci, "files": list(files), "truncated": False, "labels": list(labels)}


@pytest.fixture
def no_changed_tests(monkeypatch):
    # These status fixtures do not model a Git tree. The build CLI fixture below does.
    monkeypatch.setattr(build, "replay_facts", lambda *_: {"replay_inventory": {}})
    return {1: "b" * 40}


def test_a_green_part_is_ready_and_a_part_without_green_ci_is_not(no_changed_tests):
    ok = build.part_readiness_problems("o/p", {1: info()}, [1], no_changed_tests, attempts_for=lambda *_: [{"attempt": 1, "conclusion": "success"}])
    assert ok == []
    red = build.part_readiness_problems("o/p", {1: info(ci="red")}, [1], no_changed_tests, attempts_for=lambda *_: [])
    assert any("seconds-fast checks did not pass" in p for p in red) and all(p.startswith("PR #1: ") for p in red)


def test_a_rerun_that_turned_green_needs_the_flake_disposition_label(no_changed_tests):
    rows = lambda *_: [{"attempt": 1, "conclusion": "failure"}, {"attempt": 2, "conclusion": "success"}]  # noqa: E731
    bare = build.part_readiness_problems("o/p", {1: info()}, [1], no_changed_tests, attempts_for=rows)
    assert bare and "no flake disposition recorded" in bare[0]
    labelled = build.part_readiness_problems("o/p", {1: info(labels=[build.FLAKE_LABEL])}, [1], no_changed_tests, attempts_for=rows)
    assert labelled == []


def test_the_attempts_of_a_rerun_run_are_listed_oldest_first(monkeypatch):
    head = "d" * 40
    def api(*args):
        endpoint = args[1]
        if "/jobs" in endpoint:
            return {"jobs": [{"name": "ci-gate", "status": "completed", "conclusion": "success"}]}
        if endpoint.endswith("/attempts/1"):
            return {"status": "completed", "conclusion": "cancelled"}
        return {"workflow_runs": [
            {"id": 5, "head_sha": head, "status": "completed", "conclusion": "success", "run_attempt": 2,
             "pull_requests": [{"number": 1}]},
            {"id": 4, "head_sha": "e" * 40, "status": "completed", "conclusion": "failure",
             "pull_requests": [{"number": 1}]}]}

    monkeypatch.setattr(build, "gh_json", api)
    assert build.ci_attempts("o/p", 1, head) == [{"run_id": 5, "attempt": 1, "conclusion": "cancelled"},
                                                 {"run_id": 5, "attempt": 2, "conclusion": "success"}]


def test_unfetchable_open_pr_uses_its_advertised_local_commit(env, monkeypatch):
    head = env.branch_pr(9, {"outside.py": "a = 1\n"})
    env.git("push", "origin", ":refs/pull/9/head")
    monkeypatch.chdir(env.repo)
    monkeypatch.setattr(build, "gh_json", lambda *args: [
        {"number": 9, "headRefOid": head, "headRefName": "lane/p9", "baseRefName": "main"}])
    assert build.open_pr_heads("pe", "o/p", {})[9]["head"] == head


def test_unavailable_open_pr_refuses_entry(env, monkeypatch):
    monkeypatch.chdir(env.repo)
    monkeypatch.setattr(build, "gh_json", lambda *args: [
        {"number": 9, "headRefOid": "a" * 40, "headRefName": "lane/p9", "baseRefName": "main"}])
    with pytest.raises(build.MergeBatchError, match="open PR #9"):
        build.open_pr_heads("pe", "o/p", {})


def test_green_rollup_without_tests_run_cannot_admit_a_part(monkeypatch, no_changed_tests):
    monkeypatch.setattr(build, "gh_json", lambda *args: {"workflow_runs": []})
    assert "PR #1: no completed attempt on this head" in build.part_readiness_problems("o/p", {1: info()}, [1], no_changed_tests)


def test_green_workflow_without_a_successful_ci_gate_cannot_admit_a_part(monkeypatch, no_changed_tests):
    def api(*args):
        if "/jobs" in args[1]:
            return {"jobs": [{"name": "unrelated", "status": "completed", "conclusion": "success"}]}
        return {"workflow_runs": [{"id": 5, "head_sha": info()["head"], "status": "completed",
                                   "conclusion": "success", "pull_requests": [{"number": 1}]}]}
    monkeypatch.setattr(build, "gh_json", api)
    assert build.part_readiness_problems("o/p", {1: info()}, [1], no_changed_tests)


def test_newer_red_workflow_overrides_older_green_rerun(no_changed_tests):
    rows = [{"run_id": 5, "attempt": 1, "conclusion": "failure"},
            {"run_id": 5, "attempt": 2, "conclusion": "success"},
            {"run_id": 6, "attempt": 1, "conclusion": "failure"}]
    problems = build.part_readiness_problems("o/p", {1: info(labels=[build.FLAKE_LABEL])}, [1], no_changed_tests,
                                             attempts_for=lambda *args: rows)
    assert any("latest completed attempt" in p and "failure" in p for p in problems)


def test_stacked_readiness_uses_its_parent_receipt(env, tmp_path):
    import json

    parent = env.branch_pr(1, {"app/parent.py": "value = 1\n"})
    child = env.branch_pr(2, {"tests/test_child.py": "def test_child():\n    assert True\n"}, base="lane/p1")
    protected = env.git("rev-parse", "origin/main")
    assert protected != parent
    telemetry = tmp_path / "replay"
    env.env["PLANGRAPH_TELEMETRY_DIR"] = str(telemetry)
    env.env["PYTHONPATH"] = str(Path(pytest.__file__).resolve().parents[1])
    generated = subprocess.run(
        [sys.executable, str(Path(build.__file__).with_name("ci_select.py")), "entry-set",
         "--base", parent, "--head", child, "--replay"],
        cwd=env.repo, env=env.env, capture_output=True, text=True, timeout=60,
    )
    assert generated.returncode == 0, generated.stdout + generated.stderr
    path = telemetry / "entry-replay" / child / "default.json"
    valid = json.loads(path.read_text())
    assert (valid["base"], valid["head"], valid["inventory"]) == (
        parent, child, {"python": ["tests/test_child.py"], "rust": []})

    cases = {"base": protected, "inventory": {"python": [], "rust": []}, "environment": "browser"}
    for key, value in cases.items():
        path.write_text(json.dumps({**valid, key: value}))
        result = env.run("build", "--name", f"wrong-{key}", "--prs", "2,1")
        assert result.returncode == 0, result.stderr
        assert "Dropped PR #2:" in result.stderr and f"replay receipt default {key}" in result.stderr
        assert [row["pr"] for row in json.loads(env.state_file(f"wrong-{key}").read_text())["merged"]] == [1]

    path.write_text(json.dumps({**valid, "flaky": ["tests/test_child.py::test_child"], "ok": False}))
    flaky = env.run("build", "--name", "flaky", "--prs", "2,1")
    assert flaky.returncode == 0, flaky.stderr
    assert "FLAKY (default): tests/test_child.py::test_child" in flaky.stderr
    assert [row["pr"] for row in json.loads(env.state_file("flaky").read_text())["merged"]] == [1]

    path.write_text(json.dumps(valid))
    result = env.run("build", "--name", "own-base", "--prs", "2,1")
    assert result.returncode == 0, result.stderr
    assert [row["pr"] for row in json.loads(env.state_file("own-base").read_text())["merged"]] == [1, 2]


@pytest.mark.parametrize("check_status", ["failed", "running"])
def test_build_drops_unready_part_and_its_child_even_when_forced(env, check_status):
    import json

    bad = env.branch_pr(1, {"app/bad.py": "bad = True\n"})
    receipt = env.part_gate_record(1, bad)
    record = json.loads(receipt.read_text())
    record["fast_checks"]["status"] = check_status
    receipt.write_text(json.dumps(record))
    env.branch_pr(2, {"app/child.py": "child = True\n"}, base="lane/p1")
    env.branch_pr(3, {"app/good.py": "good = True\n"})
    result = env.run("build", "--name", "mixed", "--prs", "2,3,1", "--force-set")
    assert result.returncode == 0, result.stderr
    dropped = [line for line in result.stderr.splitlines() if line.startswith("Dropped PR ")]
    assert len(dropped) == 2
    assert dropped[0].startswith("Dropped PR #1:") and "fast-checks stamp" in dropped[0]
    assert dropped[1] == "Dropped PR #2: depends on dropped PR #1"
    state = json.loads(env.state_file("mixed").read_text())
    assert [part["pr"] for part in state["merged"]] == [3]
    assert [(part["pr"], part["head"]) for part in state["skipped"]][0] == (1, bad)
    assert state["prs"]["3"]["part_receipt"] == "run-writer-3"


def test_unfinished_ci_attempt_overrides_older_green(no_changed_tests):
    rows = [{"run_id": 5, "attempt": 1, "conclusion": "success"},
            {"run_id": 5, "attempt": 2, "conclusion": None}]
    problems = build.part_readiness_problems("o/p", {1: info()}, [1], no_changed_tests,
                                             attempts_for=lambda *args: rows)
    assert any("ci-gate" in p and "unfinished" in p for p in problems)


def test_build_drops_a_part_with_a_bare_plan_item(env):
    import json

    env.branch_pr(1, {"app/bad.py": "bad = True\n"}, trailer="\n\nPlan-Item: BARE-KEY")
    env.branch_pr(2, {"app/good.py": "good = True\n"}, item="GOOD-KEY", trailer="\nPlan-Item: GOOD-KEY")
    result = env.run("build", "--name", "keys", "--prs", "1,2")
    assert result.returncode == 0, result.stderr
    assert "Dropped PR #1: bare Plan-Item BARE-KEY" in result.stderr
    state = json.loads(env.state_file("keys").read_text())
    assert [part["pr"] for part in state["merged"]] == [2]


@pytest.mark.parametrize("defect, message", [
    ("missing", "writer-host receipt"),
    ("stale-checks", "fast-checks stamp"),
    ("red-checks", "fast-checks stamp"),
    ("stale-review", "review ACCEPT"),
    ("rejected", "review ACCEPT"),
    ("unrecorded-accept", "review ACCEPT"),
    ("same-family", "independent review"),
    ("other-writer-family", "independent review"),
])
def test_build_admits_only_parts_with_their_own_writer_gate(env, defect, message):
    import json

    head = env.branch_pr(1, {"bad.txt": "bad\n"}, ci="green",
                         trailer="\n\nWriter: gemini-test" if defect == "other-writer-family" else "")
    good = env.branch_pr(2, {"good.txt": "good\n"}, ci="none")
    good_path = env.part_gate_record(2, good)
    good_record = json.loads(good_path.read_text())
    good_review = good_record["review"]
    model = good_review.pop("served_model")
    good_review["host"] = good_record["host"]
    good_path.write_text(json.dumps(good_record))
    seat_path = good_path.parent.parent / good_review["run_id"] / "record.json"
    seat_path.parent.mkdir()
    seat_path.write_text(json.dumps({
        "run_id": good_review["run_id"], "host": good_review["host"], "role": "review", "head_sha": good,
        "status": "completed", "served_model": model,
    }))
    path = env.part_gate_record(1, head)
    record = json.loads(path.read_text())
    if defect == "missing":
        path.unlink()
    else:
        if defect == "stale-checks":
            record["fast_checks"]["head"] = "a" * 40
        elif defect == "red-checks":
            record["fast_checks"]["status"] = "failed"
        elif defect == "stale-review":
            record["review"]["head"] = "a" * 40
        elif defect == "rejected":
            record["review"]["verdict"] = "REQUEST_CHANGES"
        elif defect == "unrecorded-accept":
            record["reviews"] = []
        elif defect == "same-family":
            record["review"]["served_model"] = "gpt-test"
        path.write_text(json.dumps(record))

    result = env.run("build", "--name", "writer-gate", "--prs", "1,2", "--force-set")
    assert result.returncode == 0, result.stderr
    assert any(line.startswith("Dropped PR #1:") and message in line for line in result.stderr.splitlines())
    state = json.loads(env.state_file("writer-gate").read_text())
    assert [part["pr"] for part in state["merged"]] == [2]
    assert state["prs"]["2"]["part_receipt"] == "run-writer-2"
    assert not [call for call in env.calls("api") if "/actions/" in " ".join(call)]
