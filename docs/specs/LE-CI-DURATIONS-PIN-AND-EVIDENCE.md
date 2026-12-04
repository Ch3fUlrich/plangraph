# LE-CI-DURATIONS-PIN-AND-EVIDENCE

- plan_source. Controller item `plangraph:LE-CI-DURATIONS-PIN-AND-EVIDENCE`, plan-order-0847, SHA-256 `380b1a3ef07f0c40e99bc52e4e1bfa3588bc8fc81698e0bf83361d087007ce34` of its canonical JSON object (sorted keys, compact UTF-8). Prerequisite `plangraph:LE-CI-TRAIN-CACHE-PARTITION-ARTIFACT` owns `.github/workflows/tests.yml`, `.github/actions/fetch-spawnd/action.yml`, `rust/pg-spawnd/src/bin/ci-flake/main.rs` and `rust/pg-spawnd/src/bin/ci-flake/durations.rs` for this artifact path, verified on the prerequisite reference at `d4dc42afb`.
- base commit. ed105212a98acee19c69b139adee767021a84e7a
- card SHA-256. b201a6706fa110d416b6087145d50236cc8f97941e1fd48adab891d9637a58d3
- tree SHA-256. c1296cc7522d81d2a695a908ce6cc3371f82fe05be5c87baefc2e1df1122cc06
- evidence_after_deploy. Report matched cohorts of ten eligible train runs before and after the pin, the per-suite shard spreads, the number of pg-spawnd builds per run, and time to ci-gate.

## Objective

Pin elapsed test durations for both pytest suites so their existing scheduler can balance work by measured time (`tests/_split_ci_environment.py::shard_items`, `tests/_split_ci_environment.py::_weighted_shard`).

## Decision sources

- Use the newest completed full Tests run on the default branch with successful `ci-gate` and the complete `pytest-durations-combined` artifact. Take both maps from the same run attempt. Record the source head, run and attempt, artifact ID, and extracted SHA-256 for each map. `tools/ci_select.py::gate` defines the success rollup. `tests/_split_ci_environment.py::pytest_terminal_summary` emits canonical JSON durations after a successful pytest session.
- At the pinned base neither pin exists. The SQLite and Postgres workflow job definitions have no duration input or combined artifact publication (`.github/workflows/tests.yml:139`, `.github/workflows/tests.yml:257`, `.github/workflows/tests.yml:405`, `.github/workflows/tests.yml:505`, `.github/workflows/tests.yml:921`). The workflow also builds pg-spawnd separately in the two Python jobs (`.github/workflows/tests.yml:169`, `.github/workflows/tests.yml:457`). Hold this spec out of dispatch until the attended session has applied its explicit dependency edge, the prerequisite has landed, and a qualifying source artifact is available. The prerequisite reference has the pin paths, fetch action, producer and full-run upload, and is outside the pinned base. The pin writer owns the two map files and the report. The prerequisite owns the workflow and its helpers. Review r1 D1 applied.

## State and ownership

The bot or router publishes both validated maps together in a pin-only change. The task's evidence report follows after the measured window. Retain exact artifact bytes and require both files to be valid, nonempty mappings from canonical node ID to finite nonnegative seconds. Missing files, incomplete artifacts and mismatched source attempts leave the prior pin in service. Retries recheck the same pair and publish them together (`tests/_split_ci_environment.py::_ci_nodeid`, `tests/_split_ci_environment.py::_weighted_shard`, `tests/_split_ci_environment.py::pytest_terminal_summary`).

## Call paths

Both full-run jobs feed `pytest_collection_modifyitems` in `tests/conftest.py:404`, which reads the job shard and calls `tests/_split_ci_environment.py::shard_items`. Each job supplies its own pin through `PYTEST_SHARD_DURATIONS_FILE`. Bind the two pin hashes and the workflow head used in each evidence row so the cohort really used the expected configuration.

## Reuse

Use the existing duration schema, node ID normalization and group-aware assignment. Run the existing shard fixtures through `shard_selector` in `tests/test_conftest_env.py::test_pytest_shards_balance_recorded_durations` and `tests/test_conftest_env.py::test_pytest_shards_preserve_groups_and_cover_every_case`.

## Tests

- The card's `pin` smoke command runs the protected verifier's `workflow_pins` and `verify_source`. Removing a step's duration-map environment variable, shared build dependency, full-run upload, or either verified archive member fails the command. The pinned base fails before the map checks because its workflow lacks the shared build and pin consumers (`.github/workflows/tests.yml:138`, `.github/workflows/tests.yml:405`, `tests/_split_ci_environment.py::shard_items`).
- The card's acceptance command also runs `verify_report`. Missing evidence, a changed hash, a source attempt mismatch, an omitted shard, a skipped build, an unmatched or duplicate train, a spread above 120 seconds or an after median of 600 seconds or more fails. Verify the report with the same independently captured source files that the pin verifier uses (`tools/ci_select.py::part_cost`). Review r1 D2 applied.
- The plan source binds the exact controller key and canonical digest. Its required outcome is ten eligible train runs per arm, per-backend shard spreads within 120 seconds, one projection build per run, and an after median below 600 seconds. Review r1 D3 applied.

## Non-goals

Changes to tests, selection, workflow and artifact production belong to separate work. The pin commit contains the two generated maps. The report lives at the evidence path in the card.

## Acceptance

Run the card smoke command before publishing the pin. Run the card `check_cmd` after collecting ten matched pairs and writing the report. Both commands run from the repository root. The attended operator supplies the read-only capture directory as `PG_DURATION_EVIDENCE_DIR`. The commands fail if the directory or a required file is absent.

- `source.json` binds the paginated qualifying source run/attempt/artifact identities as `eligible_sources`, the selected full-run record as `run`, its attempt-scoped successful ci-gate as `job`, the successful upload step as `upload`, and the download metadata as `artifact`. Include `full` from the selected workflow run and `archive_sha256` from the downloaded `artifact.zip`. The job's `run_attempt` comes from the attempt endpoint used to capture it. Retain the run and artifact queries in `train-runs.json` alongside the timing queries. The verifier binds both pins to the same archive, and the artifact to the exact upload step and attempt.
- Freeze the UTC windows, eligibility rules and runner/suite strata before reading outcomes. Use attempt 1 as the primary observation and keep every retry separately. Record the pin commit's UTC time and all primary candidates, including exclusions. Set `eligible` on every primary row, with runner, suite mix, timestamps and phase for eligible rows. Within each stratum, pair rows in order of distance to the pin time and break ties by run ID. Rank pairs by their farther member's distance, then by run IDs, and take the first ten. Preserve exclusions with reasons and retries with outcomes. Independently capture `train-runs.json` with the verifier's fields for timestamps, build steps, pin hashes and job ordinals, populated from the run jobs and exact workflow/head. The report has one fenced `json duration-evidence` block containing the compared capture fields, `source`, both capture SHA-256 fields and the recomputed `wall_median_seconds`. The verifier checks UTC timestamps, complete per-backend shard sets, the shared build and pin, the after-run shard spreads and the cohort medians (`.github/workflows/tests.yml:138`, `.github/workflows/tests.yml:405`, `.github/workflows/tests.yml:921`, `tools/ci_select.py::part_cost`).

### Protected duration verification

```python duration-verify
import hashlib
import json
import math
import os
import re
import statistics
import sys
import zipfile
from datetime import datetime, timedelta
from pathlib import Path

import yaml


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def stamp(value):
    instant = datetime.fromisoformat(value.replace("Z", "+00:00"))
    require(instant.utcoffset() == timedelta(0), "timestamp is not UTC")
    return instant


def digest(data):
    return hashlib.sha256(data).hexdigest()


def hash_ok(value):
    return isinstance(value, str) and re.fullmatch("[0-9a-f]{64}", value)


def seconds(value):
    return type(value) in (int, float) and math.isfinite(value) and value >= 0


def workflow_pins():
    jobs = yaml.safe_load(Path(".github/workflows/tests.yml").read_text(encoding="utf-8"))["jobs"]
    pins = {}
    require("build-spawnd" in jobs, "shared build-spawnd job is missing")
    for backend, job in (("sqlite", "pytest"), ("postgres", "pytest-postgres")):
        path = f".github/pytest-durations-{backend}.json"
        suite = jobs[job]
        require("build-spawnd" in suite["needs"], f"{job}: shared build dependency missing")
        require(any(step.get("uses") == "./.github/actions/fetch-spawnd" for step in suite["steps"]),
                f"{job}: shared build fetch is missing")
        steps = [step for step in suite["steps"] if step.get("id") == "pytest"]
        require(len(steps) == 1 and steps[0].get("env", {}).get("PYTEST_SHARD_DURATIONS_FILE") == path,
                f"{job}: pytest step does not read {path}")
        content = Path(path).read_bytes()
        rows = json.loads(content)
        require(isinstance(rows, dict) and rows and all("::" in node and seconds(value)
                                                        for node, value in rows.items()),
                f"{job}: invalid duration map")
        pins[backend] = content
    upload = [step for step in jobs["ci-gate"]["steps"]
              if step.get("with", {}).get("name") == "pytest-durations-combined"]
    require(len(upload) == 1 and upload[0].get("uses", "").startswith("actions/upload-artifact@")
            and "needs.select.outputs.full == 'true'" in upload[0].get("if", ""),
            "full-run combined artifact upload is missing")
    return pins


def verify_source(evidence, pins):
    source = json.loads((evidence / "source.json").read_bytes())
    candidates = source["eligible_sources"]
    identity = max(candidates, key=lambda row: (row["run_id"], row["attempt"]))
    run, job, upload, artifact = (source[name] for name in ("run", "job", "upload", "artifact"))
    require(identity == {"run_id": run["id"], "attempt": run["run_attempt"],
                         "artifact_id": artifact["id"], "head_sha": run["head_sha"]},
            "source is not the latest qualifying run attempt")
    require(source["full"] is True and run["head_branch"] == "main"
            and run["status"] == "completed" and run["conclusion"] == "success",
            "source is not green full main CI")
    require(job["run_id"] == run["id"] and job["run_attempt"] == run["run_attempt"]
            and job["name"] == "ci-gate" and job["conclusion"] == "success"
            and job["head_sha"] == run["head_sha"], "ci-gate does not match the source attempt")
    require(upload in job["steps"] and upload["name"] == "Upload the combined shard timings"
            and upload["conclusion"] == "success"
            and stamp(upload["started_at"]) <= stamp(artifact["created_at"]) <= stamp(upload["completed_at"]),
            "artifact upload is outside the source attempt")
    require(artifact["name"] == "pytest-durations-combined" and not artifact["expired"]
            and artifact["workflow_run"]["id"] == run["id"]
            and artifact["workflow_run"]["head_sha"] == run["head_sha"],
            "artifact metadata does not match the source run and head")
    archive = evidence / "artifact.zip"
    archive_hash = digest(archive.read_bytes())
    require(source["archive_sha256"] == archive_hash, "downloaded archive hash differs")
    with zipfile.ZipFile(archive) as z:
        for backend, content in pins.items():
            member = f"shard-durations-{backend}.json"
            require(z.namelist().count(member) == 1 and z.read(member) == content,
                    f"{backend}: pin differs from the source artifact bytes")
    return dict(identity, archive_sha256=archive_hash,
                pin_sha256={name: digest(content) for name, content in pins.items()})


def nearest_pairs(runs, excluded, windows, pin_time):
    buckets = {}
    identities = set()
    for row in [*runs, *excluded]:
        require(type(row["eligible"]) is bool, "each primary observation needs an eligibility decision")
        identity = (row["run_id"], row["attempt"])
        require(identity not in identities, "primary observation appears more than once or is both included and excluded")
        identities.add(identity)
        if not row["eligible"]:
            require(row not in runs, "an ineligible train was included")
            continue
        start, end = windows[row["phase"]]
        created = stamp(row["created_at"])
        require(start <= created < end and row["attempt"] == 1 and row["full"] is True
                and row["gate_conclusion"] == "success", "invalid eligible primary attempt")
        stratum = (row["runner_type"], tuple(sorted(row["suite_mix"])))
        phases = buckets.setdefault(stratum, {"before": [], "after": []})
        phases[row["phase"]].append((abs((created - pin_time).total_seconds()), row["run_id"]))
    candidates = []
    for bucket in buckets.values():
        for before, after in zip(sorted(bucket["before"]), sorted(bucket["after"])):
            candidates.append((max(before[0], after[0]), before[1], after[1]))
    return {(left, right) for _, left, right in sorted(candidates)[:10]}


def verify_report(evidence, source):
    path = Path("docs/evidence/LE-CI-DURATIONS-PIN-AND-EVIDENCE.md")
    fence = chr(96) * 3
    report = json.loads(path.read_text(encoding="utf-8").split(fence + "json duration-evidence\n")[1]
                        .split("\n" + fence)[0])
    raw = (evidence / "train-runs.json").read_bytes()
    capture = json.loads(raw)
    require(report["source"] == source and report["capture_sha256"] == digest(raw)
            and report["source_capture_sha256"] == digest((evidence / "source.json").read_bytes()),
            "report custody does not match the captures")
    require(all(capture[field] and capture[field] == report[field]
                for field in ("queries", "windows", "planned_at", "pin_committed_at", "runs")), "missing or altered evidence fields")
    require(all(field in capture and report[field] == capture[field]
                for field in ("excluded", "retry_attempts")), "excluded or retry rows are missing")
    require(all(isinstance(query, str) and query.strip() for query in report["queries"]),
            "the evidence queries are missing")
    windows = {name: tuple(map(stamp, report["windows"][name])) for name in ("before", "after")}
    pin_time = stamp(report["pin_committed_at"])
    require(stamp(report["planned_at"]) <= pin_time
            and windows["before"][0] < windows["before"][1] <= pin_time
            <= windows["after"][0] < windows["after"][1], "invalid measurement windows")
    expected_pairs = nearest_pairs(report["runs"], report["excluded"], windows, pin_time)
    require(all(row["run_id"] > 0 and row["attempt"] > 0 and row["reason"].strip()
                for row in report["excluded"]), "excluded runs need attempt identities and reasons")
    require(all(row["run_id"] > 0 and row["attempt"] > 1 and row["conclusion"]
                for row in report["retry_attempts"]), "retries need an attempt and outcome")
    pairs, walls = {}, {"before": [], "after": []}
    heads, attempts = set(), set()
    for row in report["runs"]:
        phase = row["phase"]
        window_start, window_end = windows[phase]
        created, gate_end = stamp(row["created_at"]), stamp(row["gate_completed_at"])
        run_key = (row["run_id"], row["attempt"])
        head = row["head_sha"]
        require(window_start <= created < window_end and gate_end >= created
                and row["full"] is True and row["gate_conclusion"] == "success"
                and row["run_id"] > 0 and row["attempt"] == 1 and run_key not in attempts
                and re.fullmatch("[0-9a-f]{40}", head) and head not in heads, "ineligible or duplicate train")
        heads.add(head)
        attempts.add(run_key)
        require(isinstance(row["suite_mix"], list) and {"sqlite", "postgres"} <= set(row["suite_mix"])
                and row["runner_type"] in {"hosted", "self-hosted"} and hash_ok(row["workflow_sha256"]),
                "missing runner, suite or workflow identity")
        sides = pairs.setdefault(row["pair"], {})
        require(phase not in sides, "duplicate side in matched pair")
        sides[phase] = (row["run_id"], row["runner_type"], sorted(row["suite_mix"]))
        wall = (gate_end - created).total_seconds()
        require(row["wall_seconds"] == wall, "reported wall time differs")
        walls[phase].append(wall)
        if phase == "after":
            require(row["pin_sha256"] == source["pin_sha256"] and len(row["spawnd_builds"]) == 1,
                    "after run lacks the expected pin or has a different build count")
        require(isinstance(row["spawnd_builds"], list) and all(row["spawnd_builds"]),
                "invalid build inventory")
        for backend, count in (("sqlite", 4 if row["runner_type"] == "self-hosted" else 3), ("postgres", 3)):
            shards = row["shards"][backend]
            require(sorted(shard["ordinal"] for shard in shards) == list(range(1, count + 1)),
                    f"{backend}: shard inventory is incomplete or duplicate")
            durations = []
            for shard in shards:
                started, completed = stamp(shard["started_at"]), stamp(shard["completed_at"])
                duration = (completed - started).total_seconds()
                require(created <= started <= completed <= gate_end and shard["seconds"] == duration,
                        f"{backend}: inconsistent job timestamps")
                durations.append(duration)
            if phase == "after":
                middle = statistics.median(durations)
                require(all(abs(value - middle) <= 120 for value in durations), f"{backend}: spread exceeds 120 seconds")
    require(len(pairs) == 10 and all(set(pair) == {"before", "after"}
                                     and pair["before"][1:] == pair["after"][1:] for pair in pairs.values()),
            "need ten matched pairs")
    observed_pairs = {(pair["before"][0], pair["after"][0]) for pair in pairs.values()}
    require(observed_pairs == expected_pairs, "report did not use the closest eligible matched pairs")
    medians = {phase: statistics.median(values) for phase, values in walls.items()}
    require(report["wall_median_seconds"] == medians and medians["after"] < 600,
            "incorrect medians or after median is at least 600 seconds")


evidence = Path(os.environ["PG_DURATION_EVIDENCE_DIR"])
source = verify_source(evidence, workflow_pins())
if sys.argv[1:] != ["pin"]:
    verify_report(evidence, source)
print("duration evidence verified")
```
