"""CI affected-suite selector and gate verdict."""

from __future__ import annotations

import argparse
from fnmatch import fnmatchcase
import json
import os
import re
import subprocess
import sys
import tomllib
from datetime import datetime
from pathlib import Path

#: Jobs that run on every change: never selected, always required by the gate.
ALWAYS: tuple[str, ...] = ("scrub", "file-size", "new-code-lang", "changelog-docs")

SUITES: tuple[str, ...] = (
    "pytest",
    "pytest-postgres",
    "rust",
    "rust-worker",
    "rust-spike",
    "browser",
)
#: Jobs the selection of another suite starts: the Windows job and every slice of the Rust test archive (rust-test).
FOLLOWERS: dict[str, str] = {"rust-windows": "rust", "rust-test": "rust"}

KNOWN_PREFIXES: tuple[str, ...] = (
    "src/",
    "tests/",
    "tools/",
    "vendor/",
    "rust/",
)
_is_skill_text = re.compile(r"skills/(?:.+\.md|[^/]+/evals/evals\.json)").fullmatch  # skill pages and eval files

# The standalone Temporal worker job also runs the probe admission guard tests and builds
# pg-worker-core; the secret deny-list policy JSON is registered here so it selects that job.
RUST_WORKER_INPUTS: tuple[str, ...] = (
    "src/plangraph/config/secret_paths.json",
    "tools/probe_admission_policy_guard.py",
    "rust/test_support/python.rs",
)

# The unit types the deploy_manifest test covers (UNIT_EXTENSIONS in
# rust/plangraph-cli/src/deploy_manifest/scan.rs; tests/test_ci_select_rust_inputs.py compares the lists), each
# also as its `.in` template. Registered here, not left to the unknown-path fallback: a unit file named
# like documentation (deploy/systemd/CHANGELOG.service) is documentation-class and would skip Rust CI.
DEPLOY_UNIT_SUFFIXES: tuple[str, ...] = (
    ".service", ".timer", ".socket", ".path", ".target", ".mount",
    ".automount", ".swap", ".slice", ".scope", ".device",
)

# D-5294: Rust tests also compile/read repository inputs outside rust/.
# Keep these before the docs-only shortcut; tests/test_ci_select_rust_inputs.py
# scans Rust sources and rejects repository reads missing from this list.
RUST_INPUTS: tuple[str, ...] = (
    "pyproject.toml",  # pg-mainff verifies the keeper console-entry inventory.
    "requirements-ci.txt",  # plangraph-cli cli tests read the pinned CI requirements.
    "src/plangraph/catalog_data.py",
    "src/plangraph/review/prompt.py",  # Rust checks the review output contract against Python.
    "src/plangraph/review/review_brief.md",  # Rust review tests read the brief text.
    "tools/hooks/bash_guard.py",  # pg-hook shadow tests replay the Python guard.
    "src/plangraph/routing_errors.py",
    ".claude/settings.json",  # pg-hook runs the SendMessage hook commands it registers.
    ".plangraph/work-mode.json",  # pg-spawnd placement_tools reads the work-mode setting.
    "deploy/feeder/**",
    "deploy/ci-watch/**",  # rust/plangraph-cli embeds the job matrix (land::main_gh).
    "deploy/manifest.toml",  # the plangraph-cli deploy_manifest tests read it.
    "lessons/catalogue.jsonl",  # plangraph-cli lessons_catalogue checks every line's fields.
    *(f"deploy/*{suffix}{tail}" for suffix in DEPLOY_UNIT_SUFFIXES for tail in ("", ".in")),  # fnmatch: * crosses directories.
    "deploy/systemd/disk-hygiene.env.example",
    "deploy/systemd/keeper-backup.env.example",
    "deploy/systemd/pg-ci-watch.service",  # a ci_watch test pins its flags.
    "docs/ci-watch.md",  # the same test pins the documented command.
    "deploy/systemd/pg-disk-hygiene.service",
    "deploy/systemd/pg-feeder.service",
    "deploy/systemd/pg-keeper-backup.service",
    "deploy/systemd/pg-keeper-backup.timer",
    "deploy/systemd/pg-reconcile-merged.service",
    "deploy/systemd/pg-reconcile-merged.timer",
    "deploy/systemd/pg-throughput.service",
    "deploy/systemd/pg-worktree-sweep.service",
    "deploy/systemd/pg-wsl-cache-guard.service",
    "deploy/systemd/pg-wsl-cache-guard.timer",
    "deploy/systemd/plangraph-review-probe.service",  # The Rust probe test embeds the unit.
    "deploy/systemd/plangraph-state-shadow@.service",
    "deploy/liveness/router.toml",
    "tools/liveness_watchdog.py",
    "src/plangraph/keeper/errors.py",
    "src/plangraph/keeper/schema_pg.py",  # the Rust keeper-schema gate embeds its registry reader.
    "src/plangraph/__init__.py",  # spawnd tests import the package.
    "src/plangraph/fleet_snapshot.py",  # spawnd tests patch its projection binary.
    "src/plangraph/planner/__init__.py",
    "src/plangraph/planner/routing.py",
    "src/plangraph/planner/benchmarks.py",
    "src/plangraph/planner/route_policy.py",
    "src/plangraph/routing_support/catalog_db.py",
    "src/plangraph/routing_support/catalog_seed.py",
    "src/plangraph/routing_support/clients.py",
    "src/plangraph/planner/measured_down.py",
    # D-6054: native/agy quota isolation regressions exercise these boundaries.
    "src/plangraph/planner/provider_stop.py",
    "src/plangraph/planner/measured_down.py",
    "src/plangraph/routing_support/liveness.py",
    # D-6054: rendered OpenCode catalog integration-test inputs.
    "src/plangraph/planner/legs.py",
    "src/plangraph/routing_support/__init__.py",
    "src/plangraph/routing_support/catalog_schema.sql",
    "configuration/benchmark_data_pending.json",
    "src/plangraph/routing_support/opencode_overlay.py",
    "src/plangraph/routing_support/opencode_render.py",
    "src/plangraph/routing_support/resolver.py",
    "configuration/opencode/providers.json",
    "configuration/rust_build.toml",
    # rust/pg-spawnd/src/round_progress_tests.rs reads the max_rounds setting (one stop rule).
    "src/plangraph/settings.py",
    ".github/workflows/**",
    # rust/pg-spawnd/tests/ci_step_timeout.rs reads the bounded-step run script.
    ".github/actions/bounded-step/action.yml",
    "rust-toolchain.toml",
    ".docs-map",
    ".gitignore",
    "docs/schemas/**",
    "docs/flow-watchdog.md",
    "docs/site-config.md",  # rust/plangraph-cli/tests/site_config.rs parses its example.
    "docs/placement-rules.md",
    "docs/rust-hooks.md",
    "docs/spawner-reliability.md",
    "docs/workspace-resolver.md",
    "skills/batch-writer/SKILL.md",  # The Claude writer launcher embeds the skill.
    "skills/review/SKILL.md",  # Native writer review composition fixture.
    "skills/structured-memory/SKILL.md",  # og-memory pins the skill text (tests/skill.rs).
    "tools/hooks/install_hooks.sh",  # The lesson Stop hook tests its installer.
    "tools/seat_record.py",  # Native review seat binding fixture.
    "tools/merge_batch_build.py",  # Landing journal and merge-policy fixtures.
    "tools/pgtest.py",  # Process and database helpers loaded by the preflight fixtures.
    "skills/router-core/SKILL.md",
    "changelog.d/FLEET-WINDOW-CATALOG.md",
    "changelog.d/PLACEMENT-RULES-AUDIT.md",
    "changelog.d/SPAWNER-RL12-B1.md",
    "deploy/systemd/plangraph-agents-view.service",
    "deploy/systemd/plangraph-agents-view.timer",
    "docs/setup.md",
    "setup/manifest.toml",
    "setup/placement-rules.schema.toml",
    "src/plangraph/web/agents_schema.json",
    "src/plangraph/config/prompt_transport_v1.json",
    # rust/plangraph-cli/src/runner/config.rs tests parse the example runner config.
    "docs/operations/ci-runners.example.toml",
    "src/plangraph/spawner/**",
    "src/plangraph/keeper/__init__.py",
    "src/plangraph/keeper/auth.py",
    "src/plangraph/keeper/context_sources.py",
    "src/plangraph/keeper/db.py",
    "src/plangraph/keeper/evidence.py",
    "src/plangraph/keeper/evidence_decisions.py",
    "src/plangraph/keeper/evidence_types.py",
    "src/plangraph/keeper/store.py",
    "src/plangraph/keeper/evidence_spawner.py",
    "src/plangraph/routing_support/leg_state.py",
    "src/plangraph/routing_support/leg_state_flag.py",  # recorded_route_health reads the leg flag.
    "src/plangraph/routing_support/quota_snapshots.py",  # recorded_route_health seeds provider state.
    "src/plangraph/fleet_bus/client.py",  # round_replan_ports sends on the fleet bus.
    "src/plangraph/fleet_bus/contract.py",  # round_replan_wire_tests sign bus posts.
    "tests/fixtures/doctor_sources.json",
    "tests/fixtures/files_read.json",
    "src/plangraph/config/role_headers.json",
    "tests/fixtures/keeper_mcp_replies.json",
    "tests/fixtures/keeper_mcp_tools.json",
    "tests/fixtures/operator_turns/**",  # rust/plangraph-cli/tests/operator_turns.rs reads the fixtures.
    "tests/fixtures/redact_parity.json",
    # rust/pg-spawnd/src/round_replan_ports_tests.rs asserts the golden slice definitions.
    "tests/fixtures/replan_slice_definition.json",
    "tests/fixtures/writer_docs_map.json",
    "tests/hooks/parity_payloads.json",
    "tools/changelog_fold.py",
    "tools/check_changelog_docs.py",
    "tools/check_file_size.py",
    "tools/check_new_code_lang.py",
    "tools/ci_select.py",
    "tools/claude_usage_policy.json",
    "tools/ci_commit_gate.py",
    "tools/check_push_gate.py",
    "tools/merge_batch_util.py",
    "tools/gate_wiring_check.py",
    "tools/split/**",
    "tools/hooks/pre-push",
    "tools/merge_batch.py",
    "tools/merge_batch_land.py",
    "tools/dell_ci_jobs.py",
    "tools/new_code_allowlist.txt",
    *RUST_WORKER_INPUTS,
    "tools/seat_verdict.py",
    "tools/preflight.py",
    "tools/preflight_private_scrub.py",
)


def _normalize_path(p: str) -> str:
    p = p.replace("\\", "/")
    while p.startswith("./"):
        p = p[2:]
    return p


def _is_ci_deps(p: str) -> bool:
    return (
        p.startswith(".github/")
        or p == "requirements-ci.txt"
        or p == "tools/ci_select.py"
    )


def _is_docs_class(p: str) -> bool:
    basename = p.split("/")[-1]
    return (
        p.endswith(".md")
        or p.startswith("docs/")
        or basename.startswith("CHANGELOG")
        or basename == ".docs-map"
    )


def _is_known(p: str) -> bool:
    if _is_docs_class(p) or _is_skill_text(p):
        return True
    return any(p.startswith(prefix) for prefix in KNOWN_PREFIXES)


def _is_text(p: str) -> bool:
    """Skill text or Markdown that no Rust, worker, unit or CI check reads (D-7122)."""
    return (_is_skill_text(p) or p.endswith(".md")) and not (_is_ci_deps(p) or p in RUST_WORKER_INPUTS
                                                              or p.endswith(DEPLOY_UNIT_SUFFIXES) or any(fnmatchcase(p, g) for g in RUST_INPUTS))


def _text_only_merge(sha: str):
    """'text-only merge' for a pushed merge commit whose whole first-parent diff, renames split, is text (D-7122); a non-UTF-8 path is not."""
    run = lambda *a: subprocess.run(["git", *a], capture_output=True).stdout  # noqa: E731
    paths = [p.decode("utf-8", "replace") for p in run("diff", "--no-renames", "--name-only", "-z", f"{sha}^1", sha).split(b"\0") if p]
    return "text-only merge" if len(run("rev-list", "--parents", "-n1", sha).split()) >= 3 and paths and "\ufffd" not in "".join(paths) and all(map(_is_text, paths)) else None


def select(paths: list[str]) -> dict[str, bool]:
    norm_paths: list[str] = []
    for raw in paths:
        p = _normalize_path(raw)
        if not p.strip():
            continue
        norm_paths.append(p)

    # 1. No paths at all (empty diff) -> full run (fail closed)
    if not norm_paths:
        res = {s: True for s in SUITES}
        res["full"] = True
        return res

    if all(p.startswith(".github/workflows/") for p in norm_paths):
        # Rust regression tests also read the workflows as repository inputs.
        return {suite: suite in {"pytest", "rust"} for suite in SUITES} | {"full": False}

    # 2. Any other CI/deps change -> full run
    if any(_is_ci_deps(p) for p in norm_paths):
        res = {s: True for s in SUITES}
        res["full"] = True
        return res

    # 3. Any UNKNOWN path, or a skill eval file beside a non-text path (D-7122), -> full run
    if any(not _is_known(p) for p in norm_paths) or (any(p.endswith(".json") and _is_skill_text(p) for p in norm_paths)
                                                       and not all(map(_is_text, norm_paths))):
        res = {s: True for s in SUITES}
        res["full"] = True
        return res

    # 5. Otherwise (no full trigger) select by path (ALWAYS jobs need no selection)
    res = {s: False for s in SUITES}
    res["full"] = False

    for p in norm_paths:
        if p.startswith(("src/plangraph/web/", "tests/browser/", "vendor/")) or p in ("tests/conftest.py", "pyproject.toml", "src/plangraph/render.py"):
            res["browser"] = True
        if any(fnmatchcase(p, pattern) for pattern in RUST_INPUTS):
            res["rust"] = True
        if p in RUST_WORKER_INPUTS:
            res["rust-worker"] = True
        if _is_skill_text(p):
            # skill pages and eval files are guarded by tests/test_skill_*.py
            res["pytest"] = True
            continue
        if _is_docs_class(p):
            continue
        if any(p.startswith(prefix) for prefix in ("src/", "tests/", "tools/", "vendor/")):
            res["pytest"] = True
            res["pytest-postgres"] = True
        elif p.startswith("rust/"):
            res["pytest"] = True
            res["pytest-postgres"] = True
            if p.startswith("rust/spikes/"):
                res["rust-spike"] = True
            if (p.startswith(("rust/worker/", "rust/worker-core/", "rust/pg-spawnd/"))
                    or fnmatchcase(p, "rust/Cargo.*")):
                res["rust-worker"] = True
            if (
                (not p.startswith("rust/spikes/") and not p.startswith("rust/worker/"))
                or p.startswith("rust/worker-core/")
            ):
                res["rust"] = True

    return res


#: Label set at merge time on the pull request that is the merge candidate into main (D-6392 run-once order).
FULL_LABEL = "ci-full"
#: A landing train's head branch: the merge candidate into main, so the full suite runs on it, once.
TRAIN_PREFIX = "land/train-"
#: Label of a part pull request (a batch waiting for a train): never a candidate, whatever its other labels.
PART_LABEL = "land-part"


def full_run_required(event: str, base_ref: str = "", head_ref: str = "", labels=()) -> bool:
    """Whether this event must run the full suite: a manual dispatch on a train ref, or a pull request into main
    that is a train head (TRAIN_PREFIX) or labelled FULL_LABEL. Part pull requests always
    use the affected selection. Every other event runs the affected selection: unlabelled batch/* heads, lanes, merge_group,
    and the push to main, whose merged train already ran the full suite."""
    names = set(labels or ())
    if event == "workflow_dispatch":
        return head_ref.startswith(("batch/", "train/", TRAIN_PREFIX))
    return event == "pull_request" and base_ref == "main" and (
        PART_LABEL not in names and (head_ref.startswith(TRAIN_PREFIX) or FULL_LABEL in names))


#: Commit-status contexts of the landing mode ``tested-ff`` (LAND-MODE-TESTED-FF). ``land-auth`` is the
#: authorization only the land App writes; ``ci-full`` is the evidence the full run of the train pull request
#: posts for the commit it tested.
LAND_AUTH = "land-auth"
CI_FULL = "ci-full"
_AUTH_EVIDENCE = re.compile(r"attempt \S+ evidence run (\d+) attempt (\d+)")
_FULL_EVIDENCE = re.compile(r"run (\d+) attempt (\d+) tree ([0-9a-f]{40})")


def _latest(statuses, context: str):
    found = [s for s in statuses if isinstance(s, dict) and s.get("context") == context]
    return max(found, key=lambda s: s.get("id") or 0) if found else None


def ci_full_description(run_id, attempt, tested_tree: str, head_tree: str):
    """The description of the ``ci-full`` status of a full run (``run <id> attempt <n> tree <tree>``), or None
    when the tree the run tested is not the tree of the head commit it would vouch for."""
    if not tested_tree or tested_tree != head_tree:
        return None
    return f"run {run_id} attempt {attempt} tree {tested_tree}"


def landing_evidence(statuses, tree: str, creator_id):
    """``"<run id> attempt <n>"`` when the commit is a tested landing, else None (the full suite runs).

    A tested landing has the newest ``land-auth`` status in state success, created by ``creator_id`` (the id of
    the land App's bot user; statuses report their creator, and an unset id never matches), whose description
    names an evidence run and attempt, and the newest ``ci-full`` status in state success whose description
    names that same run and attempt and the tree of this commit (``tree``). Anything else, a newer failed
    ``land-auth`` included, is not tested: a push run then runs the affected selection."""
    if not creator_id or not tree:
        return None
    auth = _latest(statuses, LAND_AUTH)
    if not auth or auth.get("state") != "success" or (auth.get("creator") or {}).get("id") != creator_id:
        return None
    named = _AUTH_EVIDENCE.fullmatch(auth.get("description") or "")
    full = _latest(statuses, CI_FULL)
    seen = _FULL_EVIDENCE.fullmatch((full or {}).get("description") or "")
    if not named or not full or full.get("state") != "success" or not seen:
        return None
    if seen.group(1, 2) != named.group(1, 2) or seen.group(3) != tree:
        return None
    return f"{named.group(1)} attempt {named.group(2)}"


CI_WORKFLOW = ".github/workflows/tests.yml"
CI_JOB_MATRIX = "deploy/ci-watch/matrix.toml"


class DispatchRefused(ValueError):
    """The dispatch does not prove full CI for this PR."""


def _proof_command(*argv):
    return subprocess.run(argv, capture_output=True, text=True, check=True, timeout=15).stdout


def _complete_rows(document, key):
    rows = document[key]
    if (not isinstance(rows, list) or type(document["total_count"]) is not int
            or document["total_count"] != len(rows) or not all(isinstance(row, dict) for row in rows)):
        raise DispatchRefused(f"incomplete {key} listing")
    return rows


def _positive_id(value):
    return type(value) is int and value > 0


def _latest_dispatch(api, workflow_id, head):
    runs = _complete_rows(api(f"actions/workflows/{workflow_id}/runs?head_sha={head}"
                              "&event=workflow_dispatch&per_page=100"), "workflow_runs")
    numbers = [run.get("run_number") for run in runs]
    if not runs:
        raise DispatchRefused("no dispatch for the PR head")
    if not all(map(_positive_id, numbers)) or len(set(numbers)) != len(numbers):
        raise DispatchRefused("cannot identify the latest dispatch")
    return max(runs, key=lambda run: run["run_number"])


def _dispatch_scope(base, head, merge, workflow_sha):
    git = lambda *args: _proof_command("git", *args)  # noqa: E731
    if (git("rev-parse", "HEAD").strip() != merge
            or git("rev-list", "--parents", "-n", "1", merge).split() != [merge, base, head]):
        raise DispatchRefused("checkout is not the PR merge of the given base and head")
    trees = git("rev-parse", f"{merge}^{{tree}}", f"{head}^{{tree}}").split()
    if len(trees) != 2 or trees[0] != trees[1]:
        raise DispatchRefused("PR merge tree differs from the dispatched head tree")
    refs = tuple(dict.fromkeys((base, head, merge, workflow_sha)))
    blobs = git("rev-parse", *(f"{ref}:{CI_WORKFLOW}" for ref in refs)).split()
    if (len(blobs) != len(refs) or len(set(blobs)) != 1
            or not re.fullmatch(r"[0-9a-f]{40}", blobs[0])):
        raise DispatchRefused("base, dispatched head and PR workflow blobs differ")
    # Only the base's local actions, selector and job matrix can supply this proof.
    try:
        git("merge-base", "--is-ancestor", base, head)
        git("diff", "--quiet", "--no-ext-diff", base, head, "--",
            ".github/actions", "tools/ci_select.py", CI_JOB_MATRIX)
    except subprocess.CalledProcessError as exc:
        raise DispatchRefused("PR head is outside the base's ancestry or CI policy scope") from exc
    return tomllib.loads(git("show", f"{base}:{CI_JOB_MATRIX}")), blobs[0]


def _dispatch_jobs(api, run, head, matrix):
    run_id, attempt = run["id"], run["run_attempt"]
    jobs = _complete_rows(api(f"actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100"), "jobs")
    job_ids = [job.get("id") for job in jobs]
    names = {job.get("name") for job in jobs}
    if (not all(map(_positive_id, job_ids)) or len(set(job_ids)) != len(jobs) or len(names) != len(jobs)
            or not any(names == set(matrix[tier]) for tier in ("hosted", "self"))):
        raise DispatchRefused("dispatch attempt lacks the complete full-suite job matrix")
    # The attempt endpoint is the binding when the jobs API omits run_attempt.
    if any(job.get("run_id") != run_id or job.get("run_attempt", attempt) != attempt or job.get("head_sha") != head
           or job.get("status") != "completed" or job.get("conclusion") != "success" for job in jobs):
        raise DispatchRefused("dispatch jobs do not all belong to the same successful completed attempt")


def _dispatch_receipt(run):
    fields = ("id", "run_number", "run_attempt", "check_suite_id", "workflow_id", "event", "head_sha", "status", "conclusion")
    identities = ("repository", "head_repository", "actor", "triggering_actor")
    return tuple(run[key] for key in fields) + (run["path"].partition("@")[0],) + tuple(run[key]["id"] for key in identities)


def reusable_dispatch(args):
    """Read GitHub's current, exact-attempt proof for a PR using the base-pinned selector."""
    if (not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", args.repo)
            or not all(re.fullmatch(r"[0-9a-f]{40}", sha) for sha in (args.base, args.head, args.merge, args.workflow_sha))
            or not all(map(_positive_id, (args.repo_id, args.actor_id, args.run_id)))):
        raise DispatchRefused("missing or invalid repository, dispatch producer, run, or PR coordinates")
    if not os.environ.get("GH_TOKEN", "").strip():
        raise DispatchRefused("GitHub Actions token is missing")
    matrix, blob = _dispatch_scope(args.base, args.head, args.merge, args.workflow_sha)

    def api(endpoint):
        return json.loads(_proof_command("gh", "api", "--hostname", "github.com", f"repos/{args.repo}/{endpoint}"))

    workflow = api("actions/workflows/tests.yml")
    workflow_id = workflow.get("id")
    if not _positive_id(workflow_id) or workflow.get("path") != CI_WORKFLOW or workflow.get("state") != "active":
        raise DispatchRefused("tests workflow identity is missing or inactive")
    run = _latest_dispatch(api, workflow_id, args.head)
    if (not _positive_id(run.get("id")) or run["id"] == args.run_id or not _positive_id(run.get("run_attempt"))
            or not _positive_id(run.get("check_suite_id"))
            or run.get("workflow_id") != workflow_id or run["path"].partition("@")[0] != CI_WORKFLOW
            or run.get("event") != "workflow_dispatch" or run.get("head_sha") != args.head
            or any(run[key]["id"] != args.repo_id for key in ("repository", "head_repository"))
            or any(run[key]["id"] != args.actor_id for key in ("actor", "triggering_actor"))
            or run.get("status") != "completed" or run.get("conclusion") != "success"):
        raise DispatchRefused("latest dispatch is outside the trusted scope or did not finish successfully")
    # A dispatch uses the selected workflow at its event SHA. Check that immutable file
    # through the same authenticated repository API as the exact-attempt receipt.
    file = api(f"contents/{CI_WORKFLOW}?ref={args.head}")
    if file.get("type") != "file" or file.get("path") != CI_WORKFLOW or file.get("sha") != blob:
        raise DispatchRefused("GitHub's dispatched workflow blob does not match the PR workflow")
    receipt = _dispatch_receipt(run)
    attempt = api(f"actions/runs/{run['id']}/attempts/{run['run_attempt']}")
    if _dispatch_receipt(attempt) != receipt:
        raise DispatchRefused("the exact dispatch attempt does not match the current run receipt")
    _dispatch_jobs(api, run, args.head, matrix)
    if _dispatch_receipt(_latest_dispatch(api, workflow_id, args.head)) != receipt:
        raise DispatchRefused("latest dispatch changed while verifying its jobs")
    return f"{run['id']} attempt {run['run_attempt']} workflow {blob}"


def _reused_dispatch(outputs):
    if not isinstance(outputs, dict):
        return False
    evidence = outputs.get("evidence")
    return (outputs.get("full") == "true" and outputs.get("tested") == "true"
            and isinstance(evidence, str)
            and bool(re.fullmatch(r"[1-9][0-9]* attempt [1-9][0-9]* workflow [0-9a-f]{40}", evidence))
            and all(outputs.get(suite) == "false" for suite in SUITES))


def pr_full_duplicate(statuses, merge, pr, run_id):
    """Read a completed result of this workflow on the same PR merge commit."""
    if not re.fullmatch(r"[0-9a-f]{40}", merge) or not all(map(_positive_id, (pr, run_id))):
        return None
    for status in statuses:
        if status.get("context") != "train-ci" or status.get("creator", {}).get("login") != "github-actions[bot]":
            continue
        match = re.fullmatch(rf"{merge} pr {pr} run ([1-9][0-9]*) attempt [1-9][0-9]*", status.get("description", ""))
        if match and int(match[1]) != run_id:
            state = status.get("state")
            return state if state in {"success", "failure"} else None
    return None


def gate(needs: dict, require_full: bool = False) -> list[str]:
    if not isinstance(needs, dict) or "select" not in needs or not isinstance(needs["select"], dict):
        return ["select: missing"]

    select_job = needs["select"]
    select_result = select_job.get("result")
    if select_result != "success":
        return [f"select: {select_result if select_result is not None else 'missing'}"]

    outputs = select_job.get("outputs")
    if not isinstance(outputs, dict):
        outputs = {}

    if require_full and outputs.get("duplicate") == "success":
        return []
    if require_full and outputs.get("duplicate") == "failure":
        return ["ci-gate: the completed full run of this pull request and head failed"]
    problems: list[str] = []
    # A proven full run still requires the current run's fast jobs.
    if require_full and outputs.get("full") != "true" and outputs.get("tested") != "true":
        problems.append("select: merge candidate ran the affected selection, not the full suite")
    affected_only = outputs.get("affected") == "true"
    local_full = outputs.get("full") == "true" and not _reused_dispatch(outputs)
    for suite in ALWAYS + SUITES + tuple(FOLLOWERS):
        if affected_only and suite == "rust-test":
            continue
        selection = FOLLOWERS.get(suite, suite)
        selected = local_full or suite in ALWAYS or outputs.get(selection) != "false"
        if not selected:
            continue

        if suite not in needs or not isinstance(needs[suite], dict):
            problems.append(f"{suite}: missing")
        else:
            suite_result = needs[suite].get("result")
            if suite_result != "success":
                problems.append(
                    f"{suite}: {suite_result if suite_result is not None else 'missing'}"
                )

    return problems


# --- part entry: the entry set, the readiness verdict and the per-part cost (LAND-PART-ENTRY-CHECKS) -------------

TOOLS_DIR = Path(__file__).resolve().parent


def _load_tool(name: str):
    """Import a sibling tool lazily: the CI select job runs without the package installed."""
    import importlib.util

    sys.path[:0] = [str(TOOLS_DIR), str(TOOLS_DIR.parent / "src")]
    spec = importlib.util.spec_from_file_location(f"ci_select_{name}", TOOLS_DIR / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _rust_plan(root, base: str, head: str):
    """Return Cargo test commands and packages selected by preflight for base...head."""
    preflight = _load_tool("preflight")
    try:
        commands = preflight.rust_commands(Path(root), base, head)
    except preflight.SkipFamily:
        commands = []
    tests = [preflight.with_no_fail_fast(c) for c in commands if c[:2] == ["cargo", "test"] or c[:3] == ["cargo", "nextest", "run"]]
    return tests, sorted({c[i + 1] for c in tests for i, arg in enumerate(c[:-1]) if arg == "-p"})


def entry_set(root, base: str, head: str) -> dict:
    """What a part must pass on its head before it enters a train.

    Suites come from select(); Rust crates (with their reverse dependencies) from tools/preflight.py;
    Python tests from the affected selector, whose unknown-input fallback is the full suite (rule 3.9).
    A change that selects Rust CI, also a Python-only one, needs the native Windows job."""
    root = Path(root)
    raw = subprocess.run(["git", "diff", "--name-only", "-z", f"{base}...{head}"], cwd=root,
                         capture_output=True, check=True).stdout.decode("utf-8", errors="replace")
    paths = [p for p in raw.split("\0") if p]
    suites = select(paths)
    python_tests = _load_tool("affected_tests").select_tests(root, paths, local=True, base=base, head=head)["tests"]
    fallback = "tests" in python_tests or suites["full"]
    rust = any(p.startswith("rust/") or p.endswith(".py") or p == "rust-toolchain.toml" for p in paths)
    rust_tests, packages = _rust_plan(root, base, head) if rust else ([], [])
    if rust_tests:
        suites["rust"] = True
    return {"paths": paths, "suites": {k: v for k, v in suites.items()}, "python_tests": python_tests,
            "rust_packages": packages, "rust_tests": rust_tests, "fallback": fallback, "windows": bool(suites["rust"])}


def postgres_command(plan: dict, base: str, head: str, root) -> list[str]:
    """The Postgres CI job on its keeper backend: the whole set for a full run, else its affected tests."""
    within = _load_tool("merge_batch_plan").postgres_tests(root or ".", head)
    backend = ["env", "PG_KEEPER_BACKEND=postgres", sys.executable]
    if plan.get("fallback"):
        return [*backend, "-m", "pytest", "-q", *within]
    return [*backend, str(TOOLS_DIR / "affected_tests.py"), "--base", base, "--head", head,
            *(["--root", str(root)] if root else []), "--within", *within, "--run"]


def entry_commands(plan: dict, base: str = "origin/main", head: str = "HEAD", root=None,
                   suite: str | None = None) -> list[list[str]]:
    """The commands that run an entry set on Linux; the Windows run is separate (a plan's `windows`).

    A `suite` (a spawner check role's `ci_select`) keeps the selected parts of `pytest` or a Rust
    class; `browser` and `pytest-postgres` run their CI job's command (Postgres needs `PG_DSN`)."""
    if suite == "browser":
        return [[sys.executable, "-m", "pytest", "-q", "tests/browser", "-m", "browser"]]   # tests.yml browser
    if suite == "pytest-postgres":
        return [postgres_command(plan, base, head, root)]
    commands: list[list[str]] = []
    if suite not in ("rust", "rust-worker", "rust-spike"):
        if plan.get("fallback"):
            commands.append([sys.executable, "-m", "pytest", "tests", "-q"])   # unknown input: the full suite
        elif plan.get("python_tests"):
            commands.append([sys.executable, str(TOOLS_DIR / "affected_tests.py"), "--base", base, "--head", head,
                             *(["--root", str(root)] if root else []), "--local", "--run"])
    if suite != "pytest":
        tests = plan.get("rust_tests")
        if tests is None and plan.get("rust_packages"):
            tests = [["cargo", "test", "--no-fail-fast",
                      *(arg for package in plan["rust_packages"] for arg in ("-p", package))]]
        commands.extend(tests or [])
    return commands


def attempt_key(attempt):
    return attempt.get("run_id", 0), attempt["attempt"]


def attempt_problems(attempts: list[dict], flake_dispositions=()) -> list[str]:
    """Readiness (d): the latest completed attempt on the head must not be red; a red attempt followed by a
    green one clears only with the flake disposition of rule 3.46 recorded for the red attempt."""
    done = sorted((a for a in attempts if a.get("conclusion")), key=attempt_key)
    if not done:
        return ["no completed attempt on this head"]
    latest = done[-1]
    if latest["conclusion"] != "success":
        return [f"latest completed attempt {latest['attempt']} is {latest['conclusion']}"]
    flakes = {(0, value) if isinstance(value, int) else tuple(value) for value in flake_dispositions}
    return [f"attempt {a['attempt']} was {a['conclusion']} and attempt {latest['attempt']} green: "
            "no flake disposition recorded"
            for a in done[:-1] if a["conclusion"] != "success" and attempt_key(a) not in flakes]


REPLAY_RUNS = 5
REPLAY_ENVIRONMENTS = ("default", "postgres", "browser", "windows")


def stable_observations(states):
    return states in (["pass"] * REPLAY_RUNS, ["skip"] * REPLAY_RUNS)


def _replay_problems(facts: dict) -> list[str]:
    problems = []
    for environment, inventory in facts.get("replay_inventory", {}).items():
        label = f"replay receipt {environment}"
        base, head = facts["replay_base"], facts["replay_head"]
        receipt = facts["replay_receipts"].get(environment)
        if not isinstance(receipt, dict):
            problems.append(f"{label} missing for base {base} and head {head}")
            continue
        expected = {"base": base, "head": head, "environment": environment, "inventory": inventory, "runs": REPLAY_RUNS}
        for field, value in expected.items():
            if receipt.get(field) != value:
                problems.append(f"{label} {field} differs (expected {value!r}, got {receipt.get(field)!r})")
        observed = receipt.get("observations")
        rust = {f"{path}::{name}" for _, path, name in inventory["rust"]}
        python = {f"{path}::" for path in inventory["python"]}
        if (not isinstance(observed, dict) or not rust <= observed.keys()
                or not all(any(name.startswith(path) for name in observed) for path in python)
                or not all((name in rust or any(name.startswith(path) for path in python))
                           and stable_observations(states) for name, states in observed.items())):
            problems.append(f"{label} needs five stable observations for each changed test")
        record = receipt.get("record")
        evidence = f" (evidence {record})" if record else ""
        if receipt.get("ok") is not True:
            problems.append(f"{label} did not pass{evidence}")
        flaky = receipt.get("flaky", [])
        if isinstance(flaky, list):
            problems += [f"FLAKY ({environment}): {test}{evidence}" for test in flaky]
    return problems


def ready_problems(facts: dict) -> list[str]:
    """What still stands between a part and READY on its exact head (the run facts are gathered by the caller)."""
    problems = []
    if not facts.get("fast_checks"):
        problems.append("seconds-fast checks did not pass on this head")
    if not facts.get("entry_set"):
        problems.append("entry set did not pass on this head")
    if facts.get("windows_required"):
        if facts.get("windows") is None:
            problems.append("native Windows entry run missing")
        elif not facts["windows"]:
            problems.append("native Windows entry run failed")
    return problems + attempt_problems(facts.get("attempts", []), facts.get("flake_dispositions", [])) + _replay_problems(facts)


def _seconds(start: str, end: str) -> int:
    parse = lambda t: datetime.fromisoformat(t.replace("Z", "+00:00"))  # noqa: E731
    return int((parse(end) - parse(start)).total_seconds())


def part_cost(jobs: list[dict], pr: int, head: str) -> dict:
    """Queue and run seconds of the CI jobs of one part head, and whether each ran on a warm (self-hosted) runner."""
    rows = [{"name": j["name"], "queue_seconds": _seconds(j["created_at"], j["started_at"]),
             "run_seconds": _seconds(j["started_at"], j["completed_at"]),
             "runner": "warm" if "self-hosted" in j.get("labels", []) else "cold"} for j in jobs]
    first = min(j["created_at"] for j in jobs)
    last = max(j["completed_at"] for j in jobs)
    return {"pr": pr, "head": head, "jobs": rows, "queue_seconds": sum(r["queue_seconds"] for r in rows),
            "run_seconds": sum(r["run_seconds"] for r in rows), "wall_seconds": _seconds(first, last)}


def write_part_cost(path, record: dict) -> None:
    """Append one JSON line to the part-cost telemetry file."""
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(record, sort_keys=True) + "\n")


def run_affected_rust(family, commands):
    """Execute the Cargo argv from the shared Rust planner for one hosted job."""
    result = 0
    for argv in commands:
        kind = ("worker" if "--bin" in argv and "ci-temporal" in argv else
                "spike" if any(p.startswith("rust/spikes/") for p in argv) else "workspace")
        if kind == family or family == "windows" and kind == "workspace" and argv[5] in {"pg-spawnd", "pg-worker-core"}:
            result |= subprocess.run(argv, check=False).returncode != 0
    return result


def budget_selection(paths, selection):
    """Keep path signals for an affected run and disable suites that require a train."""
    if selection["full"]:
        print("full run deferred to the train: shared inputs or unavailable diff", file=sys.stderr)
        paths = paths or []
        known = [p for p in paths if _is_known(p) and not _is_ci_deps(p)]
        selection = select(known) if known else dict.fromkeys(SUITES, False)
        if selection.get("full"):
            selection = dict.fromkeys(SUITES, False)
        selection["pytest"] = True  # shared inputs still select policy tests
        selection["rust"] |= not paths or any(not _is_text(p) for p in paths)
    return selection | {"full": False, "pytest-postgres": False, "browser": False}


def _selection_output(selection, packages=(), evidence=None, affected=False):
    lines = [f"{key}={str(selection[key]).lower()}" for key in (*SUITES, "full")]
    if affected:
        lines.append("affected=true")
    if packages:
        lines.append(f"rust-packages={' '.join(packages)}")
    if evidence:
        lines += ["tested=true", f"evidence={evidence}"]
    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="CI selector and gate verdict")
    subparsers = parser.add_subparsers(dest="command")
    select_parser = subparsers.add_parser("select")
    select_parser.add_argument("--affected", action="store_true", help="Refuse full suite fallback")
    select_parser.add_argument("--full", action="store_true", help="Force full CI run")
    select_parser.add_argument("--base", type=str, default=None, help="Base commit SHA")
    select_parser.add_argument("--head", type=str, default=None, help="Head commit SHA")
    select_parser.add_argument("--files", nargs="*", default=None, help="Explicit list of files")
    scoped = subparsers.add_parser("run-affected-rust")
    scoped.add_argument("--family", choices=["workspace", "worker", "spike", "windows"], required=True)
    entry_parser = subparsers.add_parser("entry-set", help="the entry set of a part head; --run executes it")
    entry_parser.add_argument("--base", required=True)
    entry_parser.add_argument("--head", required=True)
    entry_parser.add_argument("--root", default=".")
    entry_parser.add_argument("--run", action="store_true")
    entry_parser.add_argument("--replay", action="store_true", help="record five changed-test observations")
    entry_parser.add_argument("--environment", choices=REPLAY_ENVIRONMENTS, default="default")
    entry_parser.add_argument("--class", dest="suite", choices=(*SUITES, "entry-set"), default=None,
                              help="run one selected class of commands (a spawner check role's ci_select)")
    cost_parser = subparsers.add_parser("part-cost", help="append the CI cost of a part head to telemetry")
    cost_parser.add_argument("--jobs-json", required=True, help="file with the jobs of the run (GitHub jobs API)")
    cost_parser.add_argument("--pr", type=int, required=True)
    cost_parser.add_argument("--head", required=True)
    cost_parser.add_argument("--telemetry-dir", default=os.environ.get("PLANGRAPH_TELEMETRY_DIR") or
                             str(Path.home() / ".local/share/plangraph/telemetry"))
    gate_parser = subparsers.add_parser("gate")
    for sub in (select_parser, gate_parser):
        sub.add_argument("--event", default=None, help="GitHub event name; picks full or affected selection")
        sub.add_argument("--base-ref", default="", help="Pull request base branch name")
        sub.add_argument("--head-ref", default="", help="Pull request head branch name")
        sub.add_argument("--labels", default="[]", help="JSON list of the pull request label names")

    select_parser.add_argument("--pr-number", type=int, default=0)
    select_parser.add_argument("--merge", default="")
    select_parser.add_argument("--run-id", type=int, default=0)
    select_parser.add_argument("--statuses", default=None, help="JSON list of the commit statuses of the pushed commit")
    select_parser.add_argument("--tree", default="", help="tree id of the pushed commit")
    select_parser.add_argument("--land-creator-id", type=int, default=None, help="id of the land App's bot user")
    ci_full_parser = subparsers.add_parser("ci-full")
    ci_full_parser.add_argument("--run-id", required=True)
    ci_full_parser.add_argument("--attempt", required=True)
    ci_full_parser.add_argument("--tested-tree", required=True)
    ci_full_parser.add_argument("--head-tree", required=True)

    reuse_parser = subparsers.add_parser("reuse-full", help="verify a completed dispatch for the exact PR head")
    for key in ("repo", "base", "head", "merge", "workflow-sha"):
        reuse_parser.add_argument(f"--{key}", required=True)
    for key in ("repo-id", "actor-id", "run-id"):
        reuse_parser.add_argument(f"--{key}", required=True, type=int)

    gate_parser.add_argument("--needs", type=str, required=True, help="JSON string of needs object")

    args = parser.parse_args(argv)

    if args.command == "reuse-full":
        try:
            proof = reusable_dispatch(args)
        except DispatchRefused as exc:
            print(f"reuse-full: {exc}", file=sys.stderr)
            return 1
        except (OSError, subprocess.SubprocessError):
            print("reuse-full: could not read the PR Git objects or GitHub run", file=sys.stderr)
            return 1
        except (AttributeError, KeyError, TypeError, ValueError):
            print("reuse-full: malformed run, job, or policy data", file=sys.stderr)
            return 1
        print(f"reuse-full: head {args.head}, verified run {proof}", file=sys.stderr)
        # Keep full coverage visible to the PR's computed-GO step even though no suite runs again.
        sys.stdout.write(_selection_output(dict.fromkeys(SUITES, False) | {"full": True}, evidence=proof))
        return 0

    if args.command == "ci-full":
        if os.environ.get("CI_REUSED_FULL") == "true":
            print("ci-full: this run reused a dispatch; no evidence posted", file=sys.stderr)
            return 1
        text = ci_full_description(args.run_id, args.attempt, args.tested_tree, args.head_tree)
        if text is None:
            sys.stderr.write("ci-full: the tested tree is not the head tree; no evidence posted\n")
            return 1
        sys.stdout.write(text + "\n")
        return 0

    candidate = False
    if args.command in ("select", "gate") and args.event is not None:
        try:
            labels = json.loads(args.labels) if args.labels else []
            if not isinstance(labels, list):
                raise ValueError
        except ValueError:
            sys.stderr.write("ci_select: --labels must be a JSON list\n")
            return 1
        candidate = full_run_required(args.event, args.base_ref, args.head_ref, labels)

    if args.command == "run-affected-rust":
        return run_affected_rust(args.family, json.load(sys.stdin))

    if args.command == "select":
        paths = None
        if candidate or (args.full and args.event is None and not args.affected):
            pass
        elif args.base and args.head:
            try:
                raw = subprocess.run(["git", "diff", "--no-renames", "--name-only", "-z", f"{args.base}...{args.head}"],
                                     capture_output=True, check=True).stdout
                paths = [p for p in raw.decode("utf-8", errors="replace").split("\0") if p]
            except Exception:
                paths = None
        elif args.base is None and args.head is None and args.files is not None:
            paths = args.files
        selection = select(paths) if paths is not None else {s: True for s in SUITES} | {"full": True}
        affected = args.affected or (args.event is not None and not candidate)
        if affected:
            selection = budget_selection(paths, selection)
        evidence = None
        if args.event == "push" and args.statuses:
            try:
                with open(args.statuses, encoding="utf-8") as handle:
                    evidence = landing_evidence(json.load(handle), args.tree, args.land_creator_id)
            except (OSError, ValueError):
                evidence = None  # an unreadable record is no evidence: the full suite runs
        evidence = evidence or (None if args.full or args.event != "push" else _text_only_merge(os.environ.get("GITHUB_SHA", "")))
        if evidence:
            selection = {s: False for s in SUITES} | {"full": False}
        duplicate = None
        if candidate and args.event == "pull_request" and args.statuses:
            try:
                with open(args.statuses, encoding="utf-8") as handle:
                    duplicate = pr_full_duplicate(json.load(handle), args.merge, args.pr_number, args.run_id)
            except (OSError, ValueError, TypeError, AttributeError):
                pass  # only a verifiable completed result can replace the suite
        if duplicate:
            selection = dict.fromkeys((*SUITES, "full"), False)
        packages = []
        # Rust jobs test only the changed crates and their dependents. Without the line the whole workspace runs:
        # a full run, a Rust input outside rust/ (read by tests of any crate) or no package list.
        if selection["rust"] and not selection["full"] and args.base and not any(
                fnmatchcase(p, g) for p in (paths or []) if not p.startswith("rust/") for g in RUST_INPUTS):
            try:
                packages = _rust_plan(Path.cwd(), args.base, args.head)[1]
            except Exception:
                packages = []
        output_str = _selection_output(selection, packages, evidence, affected)
        if duplicate:
            output_str += f"duplicate={duplicate}\n"
        sys.stdout.write(output_str)
        gh_out = os.environ.get("GITHUB_OUTPUT")
        if gh_out:
            with open(gh_out, "a", encoding="utf-8") as f:
                f.write(output_str)
        return 0

    if args.command == "entry-set":
        root = Path(args.root).resolve()
        replay_failed = False
        if args.replay:
            batch_plan = _load_tool("merge_batch_plan")
            try:
                receipt = batch_plan.entry_replay(root, args.base, args.head, args.environment)
            except (batch_plan.MergeBatchError, OSError, ValueError) as exc:
                print(f"entry-set replay: {exc}", file=sys.stderr)
                return 1
            if receipt is None:
                print(f"entry-set replay: no changed tests apply in {args.environment}")
            else:
                print(f"entry-set replay: {receipt['record']}", flush=True)
                for test in receipt["flaky"]:
                    print(f"FLAKY ({args.environment}): {test}", file=sys.stderr)
                for error in receipt["errors"]:
                    print(f"entry-set replay: {error}", file=sys.stderr)
                replay_failed = not receipt["ok"]
            if not args.run:
                return int(replay_failed)
        if args.run and args.suite == "pytest-postgres" and not os.environ.get("PG_DSN"):
            print("entry-set: the pytest-postgres class needs PG_DSN for its test database", file=sys.stderr); return 1
        plan = entry_set(root, args.base, args.head)
        print(json.dumps(plan, sort_keys=True), flush=True)
        # Import the part's source before any installed or inherited checkout.
        python_path = [str(root / "src"), os.environ.get("PYTHONPATH")]
        python_env = dict(os.environ, PYTHONPATH=os.pathsep.join(filter(None, python_path)))
        failed = int(replay_failed)
        for command in entry_commands(plan, args.base, args.head, root, args.suite) if args.run else []:
            is_cargo = command[0] == "cargo"
            cwd = root / "rust" if is_cargo else root
            if subprocess.run(command, cwd=cwd, env=None if is_cargo else python_env).returncode:
                print(f"entry-set: FAIL: {' '.join(command[:4])}", file=sys.stderr)
                failed = 1
        return failed

    if args.command == "part-cost":
        jobs = json.loads(Path(args.jobs_json).read_text(encoding="utf-8"))
        record = part_cost(jobs["jobs"] if isinstance(jobs, dict) else jobs, args.pr, args.head)
        write_part_cost(Path(args.telemetry_dir) / "part-cost.jsonl", record)
        print(json.dumps(record, sort_keys=True))
        return 0

    if args.command == "gate":
        try:
            needs_obj = json.loads(args.needs)
        except Exception:
            sys.stderr.write("ci-gate: bad needs json\n")
            return 1
        problems = gate(needs_obj, require_full=candidate)
        if problems:
            for prob in problems:
                sys.stderr.write(f"{prob}\n")
            return 1
        if _reused_dispatch(needs_obj["select"].get("outputs")):
            # The ci-full publisher runs later in this job. It may only vouch for suites run here.
            job_env = os.environ.get("GITHUB_ENV")
            if not job_env:
                print("ci-gate: GITHUB_ENV is required to record full-run reuse", file=sys.stderr)
                return 1
            with open(job_env, "a", encoding="utf-8") as handle:
                handle.write("CI_REUSED_FULL=true\n")
        sys.stdout.write("ci-gate: ok\n")
        return 0

    parser.print_help(sys.stderr)
    return 1


# Train 1 took 414 s when idle and 655 s at load ~27 on the same host.
RUST_TIMEOUT = 600
RUST_PER_BINARY_TIMEOUT = 15
MAX_RUST_TIMEOUT = 3600


def rust_bound(binaries, load, cores, *, floor=RUST_TIMEOUT):
    base = max(floor, binaries * RUST_PER_BINARY_TIMEOUT)
    saturation = min(max(load, 0.0), cores) / max(cores, 1)
    return min(MAX_RUST_TIMEOUT, base * (1 + saturation))


def host_load():
    """(1-minute load average, cores); load 0 where the platform has none."""
    try:
        load = os.getloadavg()[0]
    except (OSError, AttributeError):
        load = 0.0
    return load, os.cpu_count() or 2


#: One-minute load per CPU at or above this marks a host busy. The fast-check dispatcher in
#: rust/plangraph-cli/src/fast_check_dispatch.rs holds the same number; a test keeps them equal.
HOST_BUSY_LOAD_PER_CPU = 0.7
HOST_BUSY_REASON = "host_busy"


def host_busy_reason(load, cores):
    """The machine-readable busy-host reason when load per CPU is at or above the limit, else None."""
    if cores <= 0 or load / cores < HOST_BUSY_LOAD_PER_CPU:
        return None
    return {"reason": HOST_BUSY_REASON, "load_per_cpu": round(load / cores, 2), "cpus": cores}


def planned_test_binaries(commands, root):
    """Test binaries the cargo test commands build: one lib/bin target plus every tests/*.rs per crate."""
    root = Path(root)
    if root.name == "rust":   # cargo commands run inside rust/
        root = root.parent
    owners = {}
    for manifest in (root / "rust").rglob("Cargo.toml"):
        if "target" in manifest.parts:
            continue
        try:
            name = tomllib.loads(manifest.read_text()).get("package", {}).get("name")
        except (OSError, ValueError):
            continue
        if name:
            owners[name] = manifest.parent
        owners[str(manifest.resolve())] = manifest.parent
    total = 0
    for command in commands:
        if command[:2] != ["cargo", "test"] and command[:3] != ["cargo", "nextest", "run"]:
            continue
        crates = [command[i + 1] for i, arg in enumerate(command[:-1]) if arg == "-p"]
        crates += [str(Path(command[i + 1]).resolve()) for i, arg in enumerate(command[:-1])
                   if arg == "--manifest-path"]
        for crate in crates or list({str(d): d for n, d in owners.items() if n and not n.endswith("Cargo.toml")}):
            directory = owners.get(crate, Path(crate) if Path(crate).is_dir() else None)
            if directory is not None:
                total += 1 + len(list((directory / "tests").glob("*.rs")))
    return total


def running_test_binary(partial):
    """The test binary named by the last cargo "Running" line of the output so far, else None."""
    if isinstance(partial, bytes):
        partial = partial.decode("utf-8", "replace")
    found = re.findall(r"^\s*Running (\S+(?: \S+)?) \(", partial or "", re.M)
    return found[-1] if found else None


def nextest_hangs(output):
    return dict.fromkeys(re.findall(r"^ *TIMEOUT +\[ *[\d.]+s\] +(?:\( *\d+/ *\d+\) +)?(\S+) +(\S+) *$",
                                    output, re.M))

if __name__ == "__main__":
    raise SystemExit(main())
