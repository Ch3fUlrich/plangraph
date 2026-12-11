"""LAND-MODE-TESTED-FF: the push run on main skips the heavy jobs for a commit that already passed full CI.

Mutations killed: a skip without the land App's authorization, one written by another identity, one whose
evidence run differs from the one `ci-full` names, a `ci-full` that tested another tree, a failed status read
as success, an unset creator id that skips, a skip on a pull request event, the gate refusing the fast-only
push run, and a fast-only run for a commit that has no evidence.
"""
from __future__ import annotations

import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tomllib

import pytest

MODULE_PATH = Path(__file__).resolve().parents[1] / "tools" / "ci_select.py"
spec = importlib.util.spec_from_file_location("ci_select_tested", MODULE_PATH)
ci_select = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ci_select)

TREE = "a" * 40
APP = 4242


@pytest.fixture(autouse=True)
def _no_ci_job_environment(monkeypatch):
    """The selector reads GITHUB_SHA (a text-only CI commit counts as tested) and writes GITHUB_OUTPUT:
    a test that ran inside a CI job would inherit that job's commit and write into its outputs."""
    monkeypatch.delenv("GITHUB_SHA", raising=False)
    monkeypatch.delenv("GITHUB_OUTPUT", raising=False)


def status(context, state, description, creator=APP, sid=1):
    return {"id": sid, "context": context, "state": state, "description": description, "creator": {"id": creator}}


def good(tree=TREE):
    return [status("land-auth", "success", "attempt a1 evidence run 77 attempt 2", sid=2),
            status("ci-full", "success", f"run 77 attempt 2 tree {tree}", creator=1, sid=3)]


def test_authorization_plus_matching_full_evidence_is_a_tested_commit():
    assert ci_select.landing_evidence(good(), TREE, APP) == "77 attempt 2"


@pytest.mark.parametrize("case", [
    "no_statuses", "no_creator_id", "other_creator", "auth_failure", "auth_pending", "other_run", "other_attempt",
    "other_tree", "ci_full_failed", "no_ci_full", "bad_description", "newer_auth_failure",
])
def test_anything_else_runs_the_full_suite(case):
    statuses = good()
    app = APP
    if case == "no_statuses":
        statuses = []
    elif case == "no_creator_id":
        app = None
    elif case == "other_creator":
        statuses[0]["creator"]["id"] = 7
    elif case == "auth_failure":
        statuses[0]["state"] = "failure"
    elif case == "auth_pending":
        statuses[0]["state"] = "pending"
    elif case == "other_run":
        statuses[1]["description"] = f"run 78 attempt 2 tree {TREE}"
    elif case == "other_attempt":
        statuses[1]["description"] = f"run 77 attempt 1 tree {TREE}"
    elif case == "other_tree":
        statuses[1]["description"] = f"run 77 attempt 2 tree {'b' * 40}"
    elif case == "ci_full_failed":
        statuses[1]["state"] = "failure"
    elif case == "no_ci_full":
        statuses = statuses[:1]
    elif case == "bad_description":
        statuses[0]["description"] = "approved"
    elif case == "newer_auth_failure":
        statuses.append(status("land-auth", "failure", "withdrawn", sid=9))
    assert ci_select.landing_evidence(statuses, TREE, app) is None


def run_select(tmp_path, capsys, event, statuses, app=APP, tree=TREE):
    path = tmp_path / "statuses.json"
    path.write_text(json.dumps(statuses))
    argv = ["select", "--event", event, "--statuses", str(path), "--tree", tree]
    if app is not None:
        argv += ["--land-creator-id", str(app)]
    assert ci_select.main(argv) == 0
    return dict(line.split("=", 1) for line in capsys.readouterr().out.splitlines())


def test_a_push_of_a_tested_commit_selects_no_heavy_job(tmp_path, capsys):
    out = run_select(tmp_path, capsys, "push", good())
    assert {out[s] for s in ci_select.SUITES} == {"false"}
    assert out["full"] == "false" and out["tested"] == "true" and out["evidence"] == "77 attempt 2"


def test_a_push_of_any_other_commit_runs_everything(tmp_path, capsys):
    out = run_select(tmp_path, capsys, "push", good(tree="b" * 40))
    assert out["full"] == "false" and out["affected"] == "true" and "tested" not in out
    assert out["pytest"] == "true" and out["pytest-postgres"] == "false"


def test_a_pull_request_event_never_skips_on_evidence(tmp_path, capsys):
    out = run_select(tmp_path, capsys, "pull_request", good())
    assert "tested" not in out


def test_the_gate_accepts_the_fast_only_push_run_and_still_demands_the_fast_jobs():
    outs = {s: "false" for s in ci_select.SUITES} | {"full": "false", "tested": "true"}
    needs = {"select": {"result": "success", "outputs": outs}}
    needs.update({j: {"result": "success"} for j in ci_select.ALWAYS})
    assert ci_select.gate(needs, require_full=True) == []
    needs["scrub"] = {"result": "failure"}
    assert ci_select.gate(needs, require_full=True) == ["scrub: failure"]
    outs.pop("tested")
    needs["scrub"] = {"result": "success"}
    assert "select: merge candidate ran the affected selection, not the full suite" in ci_select.gate(needs, True)


def test_ci_full_is_posted_only_when_the_tested_tree_is_the_head_tree():
    assert ci_select.ci_full_description(77, 2, TREE, TREE) == f"run 77 attempt 2 tree {TREE}"
    assert ci_select.ci_full_description(77, 2, TREE, "b" * 40) is None
    assert ci_select.landing_evidence(
        [status("land-auth", "success", "attempt a evidence run 77 attempt 2"),
         status("ci-full", "success", ci_select.ci_full_description(77, 2, TREE, TREE), creator=1, sid=3)],
        TREE, APP) == "77 attempt 2"


WORKFLOW = ".github/workflows/tests.yml"
MATRIX = "deploy/ci-watch/matrix.toml"
BASE, HEAD, MERGE = (letter * 40 for letter in "bcd")
WORKFLOW_BLOB = "e" * 40
REPO = "example/project"
REPO_ID, WORKFLOW_ID = 42, 19


@pytest.fixture
def dispatch(monkeypatch):
    monkeypatch.setenv("GH_TOKEN", "fixture-token")
    matrix = (MODULE_PATH.parents[1] / MATRIX).read_text()
    git = {("rev-parse", "HEAD"): MERGE, ("rev-list", "--parents", "-n", "1", MERGE): f"{MERGE} {BASE} {HEAD}",
           ("rev-parse", f"{MERGE}^{{tree}}", f"{HEAD}^{{tree}}"): f"{TREE}\n{TREE}",
           ("merge-base", "--is-ancestor", BASE, HEAD): "",
           ("diff", "--quiet", "--no-ext-diff", BASE, HEAD, "--", ".github/actions", "tools/ci_select.py", MATRIX): "",
           ("show", f"{BASE}:{MATRIX}"): matrix}
    git[("rev-parse", *(f"{sha}:{WORKFLOW}" for sha in (BASE, HEAD, MERGE)))] = "\n".join([WORKFLOW_BLOB] * 3)
    api, runs, inventory = dispatch_api(HEAD, matrix, WORKFLOW_BLOB)

    def command(argv, **kwargs):
        if argv[0] == "git":
            output = git.get(tuple(argv[1:]))
            if output is None:
                raise subprocess.CalledProcessError(1, argv)
        else:
            assert argv[:4] == ("gh", "api", "--hostname", "github.com")
            response = api[argv[4].removeprefix(f"repos/{REPO}/")]
            output = json.dumps(response.pop(0) if len(response) > 1 else response[0])
        return subprocess.CompletedProcess(argv, 0, stdout=output)

    monkeypatch.setattr(ci_select.subprocess, "run", command)
    return runs["workflow_runs"][0], runs, inventory["jobs"], inventory, api, git


def dispatch_api(head, matrix, workflow_blob, tier="hosted"):
    run = {"id": 77, "run_number": 15, "run_attempt": 2, "workflow_id": WORKFLOW_ID,
           "path": WORKFLOW, "head_sha": head, "repository": {"id": REPO_ID},
           "head_repository": {"id": REPO_ID}, "actor": {"id": APP},
           "triggering_actor": {"id": APP}, "event": "workflow_dispatch",
           "status": "completed", "conclusion": "success", "check_suite_id": 543}
    jobs = [{"name": name, "id": job_id, "head_sha": head, "run_id": 77,
             "status": "completed", "conclusion": "success"}
            for job_id, name in enumerate(tomllib.loads(matrix)[tier], 1)]
    runs = {"total_count": 1, "workflow_runs": [run]}
    inventory = {"total_count": len(jobs), "jobs": jobs}
    api = {"actions/workflows/tests.yml": [{"id": WORKFLOW_ID, "path": WORKFLOW, "state": "active"}],
           f"actions/workflows/{WORKFLOW_ID}/runs?head_sha={head}&event=workflow_dispatch&per_page=100": [runs],
           f"contents/{WORKFLOW}?ref={head}": [{"type": "file", "path": WORKFLOW, "sha": workflow_blob}],
           "actions/runs/77/attempts/2": [run.copy()],
           "actions/runs/77/attempts/2/jobs?per_page=100": [inventory]}
    return api, runs, inventory


def reusable_full_run():
    return ci_select.main(["reuse-full", "--repo", REPO, "--repo-id", str(REPO_ID), "--actor-id", str(APP),
                           "--run-id", "100", "--base", BASE, "--head", HEAD, "--merge", MERGE,
                           "--workflow-sha", MERGE])


def test_dispatch_proof_skips_only_the_heavy_suites(dispatch, capsys, monkeypatch, tmp_path):
    assert reusable_full_run() == 0
    outputs = dict(line.split("=", 1) for line in capsys.readouterr().out.splitlines())
    assert outputs == dict.fromkeys(ci_select.SUITES, "false") | {
        "full": "true", "tested": "true", "evidence": f"77 attempt 2 workflow {WORKFLOW_BLOB}"}
    needs = {"select": {"result": "success", "outputs": outputs}}
    needs.update({name: {"result": "success"} for name in ci_select.ALWAYS})
    assert ci_select.gate(needs, require_full=True) == []
    # Full remains true for the PR's computed-GO step. The gate marks the reused run so
    # the later publisher cannot mistake it for the run that executed the suites.
    job_env = tmp_path / "github-env"
    monkeypatch.setenv("GITHUB_ENV", str(job_env))
    assert ci_select.main(["gate", "--needs", json.dumps(needs)]) == 0
    key, value = job_env.read_text().strip().split("=", 1)
    monkeypatch.setenv(key, value)
    capsys.readouterr()
    assert ci_select.main(["ci-full", "--run-id", "100", "--attempt", "1", "--tested-tree", TREE, "--head-tree", TREE]) == 1
    assert not capsys.readouterr().out
    needs["changelog-docs"]["result"] = "failure"
    assert ci_select.gate(needs, require_full=True) == ["changelog-docs: failure"]
    del outputs["evidence"]
    assert "pytest: missing" in ci_select.gate(needs, require_full=True)


@pytest.mark.parametrize(("field", "value"), [
    ("id", 100), ("head_sha", BASE), ("workflow_id", 3), ("path", ".github/workflows/other.yml"),
    ("repository", {"id": 3}), ("head_repository", {"id": 3}), ("actor", {"id": 3}),
    ("triggering_actor", {"id": 3}), ("event", "pull_request"), ("status", "in_progress"),
    ("conclusion", "failure"), ("run_attempt", None),
])
def test_dispatch_outside_the_trusted_completed_run_is_refused(dispatch, capsys, field, value):
    dispatch[0][field] = value
    assert reusable_full_run() == 1
    assert not capsys.readouterr().out


@pytest.mark.parametrize(("field", "value"), [
    ("name", "unexpected job"), ("id", 2), ("head_sha", BASE), ("run_id", 89), ("run_attempt", 1),
    ("status", "in_progress"), ("conclusion", "skipped"), ("conclusion", "failure"),
])
def test_dispatch_refuses_jobs_outside_the_green_attempt(dispatch, capsys, field, value):
    dispatch[2][0][field] = value
    assert reusable_full_run() == 1
    assert not capsys.readouterr().out


@pytest.mark.parametrize("case", ["no_run", "newer_failed_run", "incomplete_run_listing", "rerun", "partial_jobs",
                                   "duplicate_job", "incomplete_job_listing", "merge_tree", "merge_base", "policy",
                                   "workflow_blob", "server_blob", "attempt_receipt"])
def test_dispatch_refuses_missing_stale_or_out_of_scope_proof(dispatch, capsys, case):
    run, runs, jobs, inventory, api, git = dispatch
    if case == "no_run":
        runs.update(total_count=0, workflow_runs=[])
    elif case == "newer_failed_run":
        runs["workflow_runs"].append(run | {"id": 91, "run_number": 16, "conclusion": "failure"})
        runs["total_count"] = 2
    elif case == "incomplete_run_listing":
        runs["total_count"] = 2
    elif case == "rerun":
        listing, = (entries for endpoint, entries in api.items() if "/runs?" in endpoint)
        listing.append(runs | {"workflow_runs": [run | {"run_attempt": 3, "status": "queued"}]})
    elif case == "partial_jobs":
        jobs.pop()
        inventory["total_count"] = len(jobs)
    elif case == "duplicate_job":
        jobs[-1]["name"] = jobs[0]["name"]
    elif case == "incomplete_job_listing":
        inventory["total_count"] += 1
    elif case == "merge_tree":
        git[("rev-parse", f"{MERGE}^{{tree}}", f"{HEAD}^{{tree}}")] = f"{TREE}\n{'f' * 40}"
    elif case == "merge_base":
        git[("rev-list", "--parents", "-n", "1", MERGE)] = f"{MERGE} {'f' * 40} {HEAD}"
    elif case == "policy":
        git.pop(next(key for key in git if key[0] == "diff"))
    elif case == "workflow_blob":
        git[("rev-parse", *(f"{sha}:{WORKFLOW}" for sha in (BASE, HEAD, MERGE)))] += "f"
    elif case == "server_blob":
        api[f"contents/{WORKFLOW}?ref={HEAD}"][0]["sha"] = "f" * 40
    elif case == "attempt_receipt":
        api["actions/runs/77/attempts/2"][0]["run_attempt"] = 1
    assert reusable_full_run() == 1
    assert not capsys.readouterr().out


@pytest.mark.parametrize("case", ["green", "missing", "failed", "archive_edit", "selector_edit", "workflow_edit",
                                  "outside_scope", "no_token"])
def test_workflow_reuses_only_eligible_proof_and_preserves_ordinary_ci(tmp_path, case):
    import yaml

    source = MODULE_PATH.parents[1]
    repo = tmp_path / "repo"
    repo.mkdir()
    env = dict(os.environ, GIT_AUTHOR_NAME="CI test", GIT_COMMITTER_NAME="CI test",
               GIT_AUTHOR_EMAIL="ci@example.invalid", GIT_COMMITTER_EMAIL="ci@example.invalid")

    def git(*args):
        return subprocess.run(["git", *args], cwd=repo, env=env, check=True, text=True, capture_output=True).stdout.strip()

    git("init", "--quiet")
    checker = "tests/test_workflow_archive.py"
    archive = "rust/worker/tests/fixtures/historical.json"
    files = (WORKFLOW, MATRIX, "tools/ci_select.py", checker)
    for path in (*files, archive):
        dest = repo / path
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes((source / path).read_bytes() if path in files else b"{}\n")
    git("add", ".")
    base = git("commit-tree", git("write-tree"), "-m", "protected base")
    (repo / "commit-change.md").write_text("PR change\n")
    if case == "archive_edit":
        (repo / archive).write_text('{"edited": true}\n')
        # The proposed archive checker must not be allowed to vouch for the edit.
        (repo / checker).write_text("raise AssertionError('proposed checker executed')\n")
    if case in {"selector_edit", "workflow_edit"}:
        changed = "tools/ci_select.py" if case == "selector_edit" else WORKFLOW
        with (repo / changed).open("a") as handle:
            handle.write("\n# Branch-local change\n")
    git("add", ".")
    tree = git("write-tree")
    head = git("commit-tree", tree, "-p", base, "-m", "PR head")
    merge = git("commit-tree", tree, "-p", base, "-p", head, "-m", "PR merge")
    git("update-ref", "HEAD", merge)

    matrix = (repo / MATRIX).read_text()
    api, runs, _ = dispatch_api(head, matrix, git("rev-parse", f"{head}:{WORKFLOW}"), tier="self")
    if case == "missing":
        runs.update(total_count=0, workflow_runs=[])
    elif case == "failed":
        runs["workflow_runs"][0]["conclusion"] = "failure"
    gh = tmp_path / "gh"
    gh.write_text("#!/bin/bash\ncase \"$4\" in\n" + "".join(
        f'''  'repos/{REPO}/{endpoint}') printf '%s\\n' '{json.dumps(documents[0])}' ;;\n'''
        for endpoint, documents in api.items()) + "  *) exit 1 ;;\nesac\n")
    gh.chmod(0o755)

    workflow = yaml.safe_load((repo / WORKFLOW).read_text())
    assert workflow["jobs"]["select"]["outputs"]["evidence"] == "${{ steps.sel.outputs.evidence }}"
    step = next(step for step in workflow["jobs"]["select"]["steps"] if step.get("id") == "sel")
    script = (step["run"].replace("${{ github.event_name }}", "pull_request")
              .replace("${{ github.repository }}", REPO).replace("${{ github.sha }}", merge))
    output = tmp_path / "github-output"
    env.update(PATH=f"{tmp_path}{os.pathsep}{env['PATH']}", RUNNER_TEMP=str(tmp_path), GITHUB_OUTPUT=str(output),
               REUSE_FULL="false" if case == "outside_scope" else "true", CI_FULL_DISPATCH_ACTOR_ID=str(APP),
               GITHUB_REPOSITORY=REPO, GITHUB_REPOSITORY_ID=str(REPO_ID), GITHUB_RUN_ID="100", GITHUB_SHA=merge,
               GITHUB_WORKFLOW_SHA=merge, GH_TOKEN="" if case == "no_token" else "fixture-token",
               LAND_CREATOR_ID="", BASE_SHA=base, HEAD_SHA=head, PR_BASE_REF="main", PR_HEAD_REF="part" if case == "outside_scope" else "land/train-fixture", PR_LABELS="[]")
    result = subprocess.run(["bash", "-eo", "pipefail", "-c", script], cwd=repo, env=env,
                            text=True, capture_output=True, check=True)
    outputs = dict(line.split("=", 1) for line in output.read_text().splitlines())
    assert outputs["base"] == base
    assert outputs["full"] == ("false" if case == "outside_scope" else "true")
    assert {outputs[suite] for suite in ci_select.SUITES} == {"false" if case in {"green", "outside_scope"} else "true"}
    assert (outputs.get("tested") == "true") == (case == "green")
    assert "proposed checker executed" not in result.stderr
    if case == "archive_edit":
        assert f"M\t{archive}" in result.stdout
