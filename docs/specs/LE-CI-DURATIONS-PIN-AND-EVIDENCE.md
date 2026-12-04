# LE-CI-DURATIONS-PIN-AND-EVIDENCE

- plan_source. Controller plan-order show digest for this item in the wave input. The digest cites the batch CI speed and flake slice.
- base commit. 34510e88476fddb3ad4bd8837b6bd8a774a6257f
- card SHA-256. b9ef33930bd543ffbc1c04da57a07828ea71e86a75a6879df88f4cf01335dfef
- tree SHA-256. fdf15d792e509739fef46e767f3ac885e2f80ec77d40e0463a8e669f96a728c5
- evidence_after_deploy. Report matched cohorts of ten eligible train runs before and after the pin, the per-suite shard spreads, the number of pg-spawnd builds per run, and time to ci-gate.

## Objective

Pin elapsed test durations for both pytest suites so their existing scheduler can balance work by measured time (`tests/_split_ci_environment.py::shard_items`, `tests/_split_ci_environment.py::_weighted_shard`).

## Decision sources

- Use the newest completed full Tests run on the default branch with successful `ci-gate` and the complete `pytest-durations-combined` artifact. Take both maps from the same run attempt. Record the source head, run and attempt, artifact ID, and extracted SHA-256 for each map. `tools/ci_select.py::gate` defines the success rollup. `tests/_split_ci_environment.py::pytest_terminal_summary` emits canonical JSON durations after a successful pytest session.
- At the pinned base neither pin exists. The SQLite and Postgres workflow job definitions have no duration input or combined artifact publication (`.github/workflows/tests.yml:139`, `.github/workflows/tests.yml:257`, `.github/workflows/tests.yml:405`, `.github/workflows/tests.yml:505`, `.github/workflows/tests.yml:921`). The workflow also builds pg-spawnd separately in the two Python jobs (`.github/workflows/tests.yml:169`, `.github/workflows/tests.yml:457`). Admit this task once the producer, consumers and shared build are present on the target base and a qualifying source artifact is available. The card names the two concrete pin destinations for that prerequisite. If it is absent, keep the task held.

## State and ownership

The bot or router publishes both validated maps together in a pin-only change. The task's evidence report follows after the measured window. Retain exact artifact bytes and require both files to be valid, nonempty mappings from canonical node ID to finite nonnegative seconds. Missing files, incomplete artifacts and mismatched source attempts leave the prior pin in service. Retries recheck the same pair and publish them together (`tests/_split_ci_environment.py::_ci_nodeid`, `tests/_split_ci_environment.py::_weighted_shard`, `tests/_split_ci_environment.py::pytest_terminal_summary`).

## Call paths

Both full-run jobs feed `pytest_collection_modifyitems` in `tests/conftest.py:403`, which reads the job shard and calls `tests/_split_ci_environment.py::shard_items`. Each job supplies its own pin through `PYTEST_SHARD_DURATIONS_FILE`. Bind the two pin hashes and the workflow head used in each evidence row so the cohort really used the expected configuration.

## Reuse

Use the existing duration schema, node ID normalization and group-aware assignment. Run the existing shard fixtures through `shard_selector` in `tests/test_conftest_env.py::test_pytest_shards_balance_recorded_durations` and `tests/test_conftest_env.py::test_pytest_shards_preserve_groups_and_cover_every_case`.

## Tests

- The card command checks the pin files at their publication paths. It fails on the base because both files are absent, and fails on an empty or malformed pin.
- Verify both committed maps byte-for-byte against the chosen artifact before publication. Verify a green full run used the intended files for both backends and recorded each selected shard (`.github/workflows/tests.yml:139`, `.github/workflows/tests.yml:405`, `tests/_split_ci_environment.py:146`).

## Non-goals

Changes to tests, selection, workflow and artifact production belong to separate work. The pin commit contains the two generated maps. The report lives at the evidence path in the card.

## Acceptance

Run the card check and verify the artifact hashes. Before reading results, fix UTC windows on either side of the pin, match runner type and suite mix, and take the closest ten eligible distinct train runs in each window. Use the first completed full attempt per head for the primary comparison and list every retry separately. Use run creation to successful ci-gate completion for wall time, and each shard's start/completion timestamps for its duration. Include the query, windows, run IDs, attempts, runner/suite strata, exclusion reasons, job timestamps and reported wall times in the evidence. For each after-run compare every shard to its backend's median and require an absolute deviation of at most 120 seconds. Confirm one pg-spawnd build per run and an after median below 600 seconds. Report missing or unsuccessful observations as such, including any resulting shortfall in the sample (`.github/workflows/tests.yml:139`, `.github/workflows/tests.yml:405`, `.github/workflows/tests.yml:921`, `tools/ci_select.py::part_cost`).
