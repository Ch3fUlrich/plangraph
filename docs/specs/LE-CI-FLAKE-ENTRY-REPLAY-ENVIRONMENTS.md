# LE-CI-FLAKE-ENTRY-REPLAY-ENVIRONMENTS

- plan_source. Controller plan-order show digest for this item in the wave input. The digest cites the batch CI speed and flake slice.
- base commit. 34510e88476fddb3ad4bd8837b6bd8a774a6257f
- card SHA-256. 03521b689eb91ad278397a685983845fdea865f363ef6946909934575e8ded08
- tree SHA-256. db5f8839711e6d48290442e88e0e45f54438259c842fc9011854c44df46e3edb
- evidence_after_deploy. On authorized Linux and native Windows part-entry hosts, record the exact compared commits and per-environment receipts for the unstable and stable fixtures. Confirm the Python readiness consumer's result with the required hosted CI result still present.

## Objective

Complete the isolated Postgres and native Windows part-entry paths for changed-test replay (`tools/merge_batch_plan.py::entry_replay`, `tools/ci_select.py::main`, `tools/merge_batch_build.py::part_readiness_problems`).

## Decision sources

- Reuse the base's existing replay policy. The Python batch builder uses the declared parent head for a stacked part and the fetched comparison head for an independent part, and replay records the fork point and exact head (`tools/merge_batch_build.py::cmd_build`, `tools/merge_batch_plan.py::replay_facts`).
- Postgres inventory uses the existing contract and exact file classification, including the exclusion for other files that name SQLite. Windows uses the workflow's native Rust steps and existing test-level platform selection (`.github/workflows/tests.yml:491`, `.github/workflows/tests.yml:767`, `tools/merge_batch_plan.py::_postgres_test`, `tools/merge_batch_plan.py::_rust_replay_inventory`).
- The base already supports `--replay --environment windows` on native Windows and Postgres replay with an explicit DSN. The missing paths are a throwaway cluster when no DSN is supplied, and combined Windows entry and replay. Currently `--run` calls the Linux command builder after replay (`tools/merge_batch_plan.py:749`, `tools/ci_select.py:446`, `tools/ci_select.py:684`).

## State and ownership

A Postgres replay owns one temporary socket-only cluster across collection and all five runs if the caller supplies no DSN. Reuse the optional pass's discovery, bootstrap and immediate shutdown, extracting its lifecycle to one context manager in `tools/pgtest.py`. The caller retains ownership of a supplied DSN. Detect an empty inventory before requiring a DSN or binaries. For nonempty inventory, absent dependencies or failed bootstrap make replay fail, with phase diagnostics in the existing evidence directory. Preserve the optional pass's existing skip contract. Stop any started cluster in cleanup on success, refusal or failure and remove its run-owned scratch. A hard interruption can leave run-owned scratch, isolated from later runs (`tools/pgtest.py::postgres_bin`, `tools/pgtest.py::run_keeper_postgres`, `tools/merge_batch_plan.py::_run_observation`, `tools/merge_batch_plan.py::entry_replay`).

Use the existing detached checkout and per-run evidence directory for Windows entry and replay. Run the ordinary native entry commands after the replay observations and return a failure if either work fails. The receipt stays specific to the five observations. A failed or interrupted replay cannot publish a successful latest receipt. Later runs create separate evidence directories and replace only their environment's latest receipt when observations finish (`tools/merge_batch_plan.py:762`, `tools/merge_batch_plan.py:787`, `tools/ci_select.py::_replay_problems`).

## Call paths

- On Linux `entry-set --replay --environment postgres` uses the existing Postgres inventory and environment, including `PG_KEEPER_BACKEND=postgres` for collection and every observation. Ordinary Linux entry remains available through `entry-set --run` (`tools/merge_batch_plan.py::replay_inventory`, `tools/merge_batch_plan.py::entry_replay`, `tools/ci_select.py::entry_commands`).
- On native Windows `entry-set --run --replay --environment windows` performs replay and runs the ordinary `rust-windows` commands in the exact head checkout. Read the exact head workflow with `windows_commands`. Use the existing affected Rust package list to select package commands when it is nonempty, or all Windows commands when the plan requires Windows with an empty package list. If the plan does not require Windows, omit ordinary Windows commands. With no applicable changed tests still run required ordinary Windows entry. Use the existing replay-only form for receipt repair (`tools/ci_select.py::entry_set`, `tools/merge_batch_plan.py::windows_commands`, `.github/workflows/tests.yml:767`).
- The readiness join continues to consume phase evidence through `tools/merge_batch_build.py::part_readiness_problems` and `tools/ci_select.py::ready_problems`. A mixed outcome emits `FLAKY` with its environment and a reference to evidence holding both streams.

## Reuse

Keep the existing inventory, observers, receipt layout, timeout handling and readiness validator. Use the existing Windows command reader. Move the CLI execution block in `tools/ci_select.py:663` to `tools/merge_batch.py` through the existing lazy tool loader, keeping the parser and standalone selector in `tools/ci_select.py`. The moved block owns Windows command execution. Pass native execution into `entry_replay` as an optional callback receiving the checked-out path and replay child environment. Keep its exit status separate from the saved replay receipt. Relocate `tools/merge_batch_plan.py::_run_observation` into the existing bounded-test module `tools/pgtest.py` with its timeout and stream handling intact. Keep both 800-line files within the protected file-size rule. Share Postgres cluster ownership with the optional pass and keep that pass's file selection independent (`tools/merge_batch_plan.py::windows_commands`, `tools/merge_batch_plan.py::_observe_python`, `tools/merge_batch_plan.py::_observe_rust`, `tools/pgtest.py::keeper_postgres_files`, `tools/pgtest.py::run_test_process`, `tools/merge_batch.py::main`).

## Tests

- `test_postgres_entry_replay_owns_cluster_without_dsn` calls the real `tools/ci_select.py::main` entry point against a Postgres-classified checkout with no inherited DSN. Use a deterministic third-run failure in a fixture that connects to the cluster. Assert five observations, ten distinct logs, a closed cluster, refusal through `ready_problems` even with hosted checks green, and stable success on retry with the first logs preserved. The base refuses before observation without a DSN. Require a real throwaway cluster on the provisioned Linux host.
- `test_postgres_empty_inventory_needs_no_cluster` calls the same CLI without a DSN for a commit with no Postgres inventory. It exits zero and writes no receipt. The base refuses even for an empty inventory.
- `test_native_windows_entry_runs_replay_and_native_commands` calls the combined CLI on native Windows with a Windows-only Rust fixture and a changed Python test whose execution would fail the fixture. Make the Rust replay fail only on its third observation. Assert five observations and both streams, ordinary Windows commands still run, the Linux commands are absent, and readiness refuses with `FLAKY (windows)`. A clean rerun passes. The base follows its Linux command builder after replay (`tools/ci_select.py:690`).
- `test_native_windows_empty_replay_runs_required_entry` calls the combined CLI against an implementation-only selected Rust change. It runs the applicable Windows commands with no replay receipt. The base follows the Linux path. Reuse the existing Windows fixture scaffold in `tests/test_ci_select_entry.py::test_native_windows_replay_records_five_observations` and the parent receipt fixture in `tests/test_merge_batch_part_entry.py::test_stacked_readiness_uses_its_parent_receipt`.

## Non-goals

Scope is the documented Python batch entry path. Hosted workflow, active-train adoption, remote transport and the receipt format are outside the write set (`docs/ci-gate.md:123`, `docs/ci-gate.md:143`, `docs/ci-gate.md:150`).

## Acceptance

Run the card command on the provisioned Linux host and native Windows host. Require the Postgres cases on Linux and Windows cases on native Windows to execute without skips. Preserve the optional pass's no-driver and supplied-DSN behavior through `tests/test_affected_tests_keeper_postgres.py::test_optional_postgres_run_skips_without_psycopg` and `tests/test_affected_tests_keeper_postgres.py::test_an_existing_pg_dsn_is_used_without_starting_a_cluster`. Keep both red receipts and both streams on each host and verify stable retries clear readiness for the same base, head and inventory with the ordinary hosted result passing (`tools/ci_select.py::_replay_problems`, `tools/merge_batch_build.py::part_readiness_problems`).
