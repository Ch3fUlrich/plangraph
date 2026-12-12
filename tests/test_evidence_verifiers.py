"""Tests for the run-record, semaphore-task and decision verifiers.

Fakes live in ``evidence_fakes``; the real adapters are covered in
``test_evidence_adapters.py``.
"""

from __future__ import annotations

from types import SimpleNamespace

import pytest
from evidence_fakes import ITEM, FakeDecisions, FakeRuns, FakeSemaphore, make_ctx, verify
from plangraph.keeper import evidence as ev
from test_keeper_close_merged_scan import _git


@pytest.mark.parametrize("service_fields,timer_host,timer_state,missing", [
    ({}, "host-a", "active", False),
    ({"result": "exit-code"}, "host-a", "active", True),
    ({"result": "exit-code", "is_active": "active"}, "host-a", "active", True),
    ({"exec_main_exit_timestamp": "2026-11-01T12:00:00Z"}, "host-a", "active", True),
    ({"exec_main_exit_timestamp": "Sun 2026-11-01 12:01:00 UTC"}, "host-a", "active", False),
    ({"exec_main_exit_timestamp": "inf"}, "host-a", "active", True),
    ({}, "host-b", "active", True),
    ({}, "host-a", "inactive", True),
    ({}, None, None, True),
    ({"type": "simple"}, "host-a", "active", True),
    ({"type": "simple", "is_active": "active"}, None, None, False),
])
def test_deploy_gate_oneshot(service_fields, timer_host, timer_state, missing, tmp_path):
    _git(tmp_path, "init", "-b", "main")
    unit, host = "tick.service", "host-a"
    path = tmp_path / "deploy/systemd" / unit
    path.parent.mkdir(parents=True)
    path.write_text("[Service]\nType=oneshot\n")
    _git(tmp_path, "add", str(path))
    _git(tmp_path, "commit", "-m", "Install tick\n\nPlan-Item: fixture:TICK")
    item = {"key": "fixture:TICK", "project": "fixture"}
    ctx = ev.default_context({"repos": {"fixture": {"path": str(tmp_path), "ref": "main"}}})
    service = {"host": host, "unit": unit, "is_active": "inactive", "type": "oneshot",
               "result": "success", "exec_main_exit_timestamp": "2026-11-01T12:01:00Z"}
    service.update(service_fields)
    refs = [service]
    if timer_host:
        refs.append({"host": timer_host, "unit": "tick.timer", "is_active": timer_state})
    rows = [{"kind": "deploy", "ref": ref, "verified": ev.verify("deploy", item, ref, ctx).ok}
            for ref in refs]
    assert ev.deploy_missing([unit], [host], rows) == ([f"{host}:{unit}"] if missing else [])


# --------------------------------------------------------------------------- #
# run-record
# --------------------------------------------------------------------------- #

def test_run_record_pass_title_contains_key():
    ctx = make_ctx(runs=FakeRuns(job={"request": {"title": "x " + ITEM["key"] + " y"}, "task": ""}))
    assert verify("run-record", {"run_id": "run-1"}, ctx).ok is True


def test_run_record_pass_task_contains_id():
    ctx = make_ctx(runs=FakeRuns(job={"request": {"title": "other"}, "task": "do " + ITEM["id"] + " now"}))
    assert verify("run-record", {"run_id": "run-1"}, ctx).ok is True


def test_run_record_missing_run_id():
    res = verify("run-record", {}, make_ctx())
    assert res.ok is False
    assert "run_id" in res.detail


def test_run_record_bad_run_id_traversal():
    ctx = make_ctx(runs=FakeRuns(valid=False))
    res = verify("run-record", {"run_id": "../../etc/passwd"}, ctx)
    assert res.ok is False
    assert "run id" in res.detail.lower() or "invalid" in res.detail.lower()


def test_run_record_for_another_item():
    ctx = make_ctx(runs=FakeRuns(job={"request": {"title": "routing:OTHER"}, "task": "nope"}))
    assert verify("run-record", {"run_id": "run-1"}, ctx).ok is False


def test_run_record_rc_nonzero():
    ctx = make_ctx(runs=FakeRuns(exit={"rc": 1}))
    res = verify("run-record", {"run_id": "run-1"}, ctx)
    assert res.ok is False
    assert "rc" in res.detail.lower()


def test_run_record_missing_job_file():
    ctx = make_ctx(runs=FakeRuns(job_error=FileNotFoundError("no job.json")))
    assert verify("run-record", {"run_id": "run-1"}, ctx).ok is False


def test_run_record_missing_exit_file():
    ctx = make_ctx(runs=FakeRuns(exit_error=FileNotFoundError("no exit.json")))
    assert verify("run-record", {"run_id": "run-1"}, ctx).ok is False


def test_run_record_item_key_matches():
    ctx = make_ctx(runs=FakeRuns(job={"request": {
        "title": "unrelated heading", "item_key": ITEM["key"]}, "task": ""}))
    res = verify("run-record", {"run_id": "run-1"}, ctx)
    assert res.ok is True


def test_run_record_item_key_differs_title_contains_key():
    ctx = make_ctx(runs=FakeRuns(job={"request": {
        "title": "work on " + ITEM["key"], "item_key": "routing:OTHER"}, "task": ""}))
    res = verify("run-record", {"run_id": "run-1"}, ctx)
    assert res.ok is False
    assert ITEM["key"] in res.detail


def test_run_record_item_key_prefix_collision():
    ctx = make_ctx(runs=FakeRuns(job={"request": {
        "title": ITEM["key"], "item_key": ITEM["key"] + "B"}, "task": ""}))
    assert verify("run-record", {"run_id": "run-1"}, ctx).ok is False


def test_run_record_item_key_matched_by_id_only():
    ctx = make_ctx(runs=FakeRuns(job={"request": {
        "title": "unrelated", "item_key": ITEM["id"]}, "task": ""}))
    assert verify("run-record", {"run_id": "run-1"}, ctx).ok is True


def test_run_record_absent_item_key_is_legacy_ok():
    ctx = make_ctx(runs=FakeRuns(job={"request": {
        "title": "x " + ITEM["key"] + " y"}, "task": ""}))
    res = verify("run-record", {"run_id": "run-1"}, ctx)
    assert res.ok is True
    assert "legacy title match" in res.detail


def test_run_record_absent_item_key_is_legacy_fail():
    ctx = make_ctx(runs=FakeRuns(job={"request": {"title": "nothing here"}, "task": ""}))
    res = verify("run-record", {"run_id": "run-1"}, ctx)
    assert res.ok is False
    assert "legacy title match" in res.detail


@pytest.mark.parametrize("value", [None, 7, ["x"], "", "  "])
def test_run_record_present_unusable_item_key_refused(value):
    ctx = make_ctx(
        runs=FakeRuns(
            job={
                "request": {"title": "x " + ITEM["key"], "item_key": value},
                "task": "",
            }
        )
    )
    res = verify("run-record", {"run_id": "run-1"}, ctx)
    assert res.ok is False
    assert "item_key" in res.detail
    assert "usable string" in res.detail


# --------------------------------------------------------------------------- #
# semaphore-task
# --------------------------------------------------------------------------- #

REF = {"task_id": 5, "project_id": 1, "template": 7}


def _sem(**data):
    base = {"status": "success", "id": 5, "project_id": 1, "template_id": 7}
    base.update(data)
    return make_ctx(semaphore=FakeSemaphore(base))


def test_semaphore_pass():
    ctx = make_ctx()
    assert verify("semaphore-task", REF, ctx).ok is True
    assert ctx.semaphore.calls == [(5, 1)]


def test_semaphore_digit_strings_accepted():
    ctx = make_ctx()
    assert verify("semaphore-task", {"task_id": "5", "project_id": "1", "template": "7"}, ctx).ok is True
    assert ctx.semaphore.calls == [(5, 1)]


def test_semaphore_template_id_match_and_mismatch():
    assert verify("semaphore-task", REF, _sem()).ok is True
    assert verify("semaphore-task", {**REF, "template": "7"}, _sem()).ok is True
    res = verify("semaphore-task", {**REF, "template": 8}, _sem())
    assert res.ok is False and "template" in res.detail


def test_semaphore_template_name_refused():
    res = verify("semaphore-task", {**REF, "template": "deploy"}, _sem())
    assert res.ok is False
    assert "template name check unsupported; pass the template id" in res.detail


def test_semaphore_not_success():
    res = verify("semaphore-task", REF, _sem(status="failed"))
    assert res.ok is False
    assert "failed" in res.detail


def test_semaphore_id_and_project_mismatch():
    assert verify("semaphore-task", REF, _sem(id=6)).ok is False
    assert verify("semaphore-task", REF, _sem(project_id=2)).ok is False


@pytest.mark.parametrize("drop", ["id", "project_id", "template_id"])
def test_semaphore_reply_missing_an_id_fails_closed(drop):
    data = {"status": "success", "id": 5, "project_id": 1, "template_id": 7}
    del data[drop]
    assert verify("semaphore-task", REF, make_ctx(semaphore=FakeSemaphore(data))).ok is False


def test_semaphore_positive_int_bounds():
    from plangraph.keeper.evidence_semaphore import positive_int
    assert positive_int("9223372036854775807") == 2**63 - 1
    assert positive_int(2**63) is None
    assert positive_int("9" * 20) is None
    assert positive_int("9" * 5000) is None
    assert positive_int(" 5") is None


@pytest.mark.parametrize("ref", [
    {"task_id": 5, "template": 7}, {"task_id": 5, "template": 7, "project_id": ""},
    {"task_id": 5, "project_id": "abc"}, {"task_id": 5, "project_id": 0},
    {"task_id": 5, "project_id": -1}, {"task_id": 5, "project_id": True},
    {"task_id": "t-1", "project_id": 1}, {"task_id": 0, "project_id": 1},
    {"task_id": "5/../x", "project_id": 1},
])
def test_semaphore_bad_ids_fail_without_fetch(ref):
    ctx = make_ctx()
    res = verify("semaphore-task", ref, ctx)
    assert res.ok is False
    assert not hasattr(ctx.semaphore, "calls")


def test_semaphore_missing_project_id_message():
    res = verify("semaphore-task", {"task_id": 5}, make_ctx())
    assert "semaphore-task requires a 'project_id'" in res.detail


def test_semaphore_fetch_error_is_sanitised():
    ctx = make_ctx(semaphore=FakeSemaphore(error=RuntimeError("SUPERSECRET")))
    res = verify("semaphore-task", REF, ctx)
    assert res.ok is False
    assert "SUPERSECRET" not in res.detail


def test_semaphore_missing_task_id():
    res = verify("semaphore-task", {"project_id": 1}, make_ctx())
    assert res.ok is False
    assert "task_id" in res.detail


def test_semaphore_gated_without_readable_refused():
    ctx = make_ctx(semaphore=FakeSemaphore(readable=False))
    res = verify("semaphore-task", REF, ctx)
    assert res.ok is False
    assert "semaphore-task" in res.detail
    assert "readable" in res.detail


def test_semaphore_gated_with_readable_url_ok():
    ctx = make_ctx(semaphore=FakeSemaphore(readable=False))
    res = verify("semaphore-task", {**REF, "readable": "https://art.example/5/copy.json"}, ctx)
    assert res.ok is True


def test_semaphore_gated_with_artifact_id_ok():
    ctx = make_ctx(semaphore=FakeSemaphore(readable=False))
    res = verify("semaphore-task", {**REF, "readable": "artifact-dp-913f"}, ctx)
    assert res.ok is True


@pytest.mark.parametrize("bad", [
    "", "   ", "has spaces", "/abs/path/copy.json", "ftp://host/copy",
    "https://", "C:\\copy.exe", "relative/path.json", 7, None, True,
])
def test_semaphore_readable_copy_must_be_url_or_bare_id(bad):
    ctx = make_ctx(semaphore=FakeSemaphore(readable=False))
    assert verify("semaphore-task", {**REF, "readable": bad}, ctx).ok is False


def test_semaphore_non_gated_project_ok():
    ctx = make_ctx()
    assert verify("semaphore-task", REF, ctx).ok is True


# --------------------------------------------------------------------------- #
# decision
# --------------------------------------------------------------------------- #

def test_decision_pass():
    assert verify("decision", {"id": "D-209"}, make_ctx()).ok is True


def test_decision_missing():
    ctx = make_ctx(decisions=FakeDecisions(present={"D-100"}))
    res = verify("decision", {"id": "D-209"}, ctx)
    assert res.ok is False
    assert "D-209" in res.detail


def test_decision_missing_id_ref():
    res = verify("decision", {}, make_ctx())
    assert res.ok is False
    assert "id" in res.detail


def test_decision_adapter_error_fails():
    ctx = make_ctx(decisions=FakeDecisions(error=OSError("boom")))
    assert verify("decision", {"id": "D-209"}, ctx).ok is False


# --------------------------------------------------------------------------- #
# default_context
# --------------------------------------------------------------------------- #

def test_default_context_builds_real_adapters_without_network():
    from plangraph.keeper import evidence_ci, evidence_decisions, evidence_git, evidence_runs, evidence_semaphore

    config = {
        "repos": {"routing": "/repos/routing"},
        "ci": {"routing": "owner/repo"},
        "runs_dir": "/runs",
        "decisions_file": "/docs/DECISIONS.md",
    }
    ctx = ev.default_context(config, now=123.0)
    assert isinstance(ctx.git, evidence_git.GitAdapter)
    assert isinstance(ctx.ci, evidence_ci.CIAdapter)
    assert isinstance(ctx.runs, evidence_runs.RunRecordAdapter)
    assert isinstance(ctx.semaphore, evidence_semaphore.SemaphoreAdapter)
    assert isinstance(ctx.decisions, evidence_decisions.DecisionsAdapter)
    assert ctx.now == 123.0
    assert ctx.git.repo_path("routing") == "/repos/routing"
    assert ctx.ci.mode("routing") == "owner/repo"


def test_default_context_accepts_object_config():
    config = SimpleNamespace(repos={}, ci={}, runs_dir=None, decisions_file=None)
    ctx = ev.default_context(config, now=1.0)
    assert ctx.git.repo_path("anything") is None


def test_semaphore_template_required():
    res = verify("semaphore-task", {"task_id": 5, "project_id": 1}, make_ctx())
    assert res.ok is False
    assert "semaphore-task requires a 'template' (template id)" in res.detail


def test_semaphore_response_without_template_id_fails():
    ctx = make_ctx(semaphore=FakeSemaphore({"status": "success", "id": 5, "project_id": 1}))
    assert verify("semaphore-task", REF, ctx).ok is False


def test_semaphore_gated_refusal_says_readable_is_attested():
    from plangraph.keeper import evidence as ev

    doc = ev.SemaphoreTaskVerifier.__doc__ or ""
    assert "attested" in doc
    assert "not fetched" in doc

    ctx = make_ctx(semaphore=FakeSemaphore(readable=False))
    res = verify("semaphore-task", REF, ctx)
    assert res.ok is False
    assert "readable" in res.detail
    assert "attested" in res.detail


def test_local_evidence_requires_commit_command_and_zero_exit(tmp_path):
    from types import SimpleNamespace
    from plangraph.keeper import auth, db as kdb
    from plangraph.keeper.cli import build_parser
    from plangraph.keeper.cli_local import evidence_ref
    from plangraph.keeper.store import Store

    _git(tmp_path, "init", "-b", "main")
    (tmp_path / "app.py").write_text("x = 1\n", encoding="utf-8")
    _git(tmp_path, "add", "app.py")
    _git(tmp_path, "commit", "-m", "Local work")
    sha = _git(tmp_path, "rev-parse", "HEAD").strip()

    item = {"key": "demo:H-1", "project": "demo"}
    ctx = ev.default_context({"repos": {"demo": {"path": str(tmp_path), "ref": "main"}}})
    assert ev.verify("local", item, {"commit": sha, "command": "pytest -q", "exit_code": 0}, ctx).ok is True
    for bad in (
        {"commit": "abc123", "command": "pytest -q", "exit_code": 0},
        {"commit": "0" * 40, "command": "pytest -q", "exit_code": 0},
        {"commit": sha, "command": "   ", "exit_code": 0},
        {"commit": sha, "command": "pytest -q"},
        {"commit": sha, "command": "pytest -q", "exit_code": "0"},
        {"commit": sha, "command": "pytest -q", "exit_code": 1},
        {"commit": sha, "command": "pytest -q", "exit_code": False},
    ):
        assert ev.verify("local", item, bad, ctx).ok is False, bad

    parsed = build_parser().parse_args(
        ["evidence", "demo:H-1", "--kind", "local", "--commit", sha, "--command", "pytest -q", "--exit-code", "0"]
    )
    assert parsed.command == "evidence"
    assert evidence_ref(parsed) == {"commit": sha, "command": "pytest -q", "exit_code": 0}

    conn = kdb.open_db(tmp_path / "keeper.db", create=True)
    try:
        router = auth.authenticate(conn, auth.add_principal(conn, "router", "router", [], family="human"))
        worker = auth.authenticate(conn, auth.add_principal(conn, "w1", "worker", ["demo"], family="codex"))
        reviewer = auth.authenticate(conn, auth.add_principal(conn, "r1", "reviewer", ["demo"], family="gemini"))
        store = Store(conn, ctx=ctx)
        store.create_items(router, [
            {
                "project": "demo", "id": "H-1", "title": "Local item",
                "description": "Why: local check.\nHow: run tests.",
                "done_criteria": "Tests pass locally.", "evidence_kinds": ["local"],
                "note": "no deploy needed: test fixture", "review_tier": "standard",
            },
            {
                "project": "demo", "id": "GOAL", "kind": "goal", "title": "Demo goal",
                "description": "Why: close demo graph.\nHow: depend on H-1.",
                "done_criteria": "Demo done.", "depends_on": ["demo:H-1"],
                "evidence_kinds": ["local"], "review_tier": "standard",
            },
        ])
        claim = store.claim(worker, "demo:H-1")
        attached = store.add_evidence(
            worker, "demo:H-1", claim["epoch"], "local",
            {"commit": sha, "command": "pytest -q", "exit_code": 0},
        )
        assert attached["verified"] is True
        store.submit(worker, "demo:H-1", claim["epoch"])
        verdict = store.verdict(reviewer, "demo:H-1", True, "local proof verified")
        assert verdict["state"] == "done"
    finally:
        conn.close()
