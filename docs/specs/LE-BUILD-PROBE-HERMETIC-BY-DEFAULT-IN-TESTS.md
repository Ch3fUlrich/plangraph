# LE-BUILD-PROBE-HERMETIC-BY-DEFAULT-IN-TESTS

- plan_source. Controller digest for plangraph:LE-BUILD-PROBE-HERMETIC-BY-DEFAULT-IN-TESTS, priority 9, Why/How/done (lessons A33 and A39).
- base commit. 5303b2902ab8c834b39aaccd3ba7e3485e4bd309
- card SHA-256. 8e9674e08a8ba00298db52b00eb2e0c6f50bb511429b400f575e0eae70b5e01e
- tree SHA-256. abfb4d7b713caf753872d491136a510de8ace56d9f23e626100c5c25328cb153
- evidence_after_deploy. Retain the source-policy report and the exact focused pytest result from CI for the changed checkout.

## Objective

Make a Python test that depends on host build-target placement prove either explicit real-probe intent or the command it records, while ordinary tests keep a fixed placement (`tests/conftest.py::fixed_build_placement`, `src/plangraph/spawner/host_ready_source.py::build_target`).

## Decision sources

- Use the existing collected `real_build_probe` marker as real execution authority. Recognize the same marker on a test, its class or its module in the source check (`tests/conftest.py::pytest_configure`, `tests/conftest.py::fixed_build_placement`).
- Flag an unmarked assertion when any operand or tested value derives from `build_target`, `shared_cargo_target` or the placement fields of `cargo_child_env`. Follow import aliases, casts, subscripts, and local assignments into an assertion in the test or a statically resolved same-file helper it calls. Deduplicate helper findings by source line and report the affected test. In `exercise_local_probe`, one operand is enough: both environment names are seeded to the same temporary target by the imported `isolated_cargo_lease_target` fixture, and `fixed_build_placement` gives the probe the value of `PLANGRAPH_CARGO_TARGET_DIR` (`tests/test_leg_probe_budget.py:20`, `tests/test_leg_probe_budget.py:30`, `tests/test_cargo_data_drive_target.py::isolated_cargo_lease_target`, `tests/conftest.py::fixed_build_placement`, `src/plangraph/spawner/host_ready_source.py::build_target`, `src/plangraph/spawner/host_ready.py::shared_cargo_target`, `src/plangraph/spawner/host_ready.py::cargo_child_env`).
- Add the function-scoped `build_probe_argv` fixture as a fresh list of argv tuples, populated by the fixed responder before returning its canned placement. A qualifying assertion uses that fixture or a test double's capture sink at the probe subprocess seam and compares the actual ordered command words `host`, `build-target` in positions 1 and 2. Resolve a named helper's capture parameter from the test's fixture binding. A counter, a fabricated argv list or an assertion against the response body alone does not qualify. Report the test and assertion location through the existing source check (`rust/pg-policy/src/test_sources.rs::scan`, `tests/conftest.py::fixed_build_placement`, `tests/test_cargo_data_drive_target.py::test_rust_placement_keeps_named_skips_and_leases_supplied_target`).

## State and ownership

- The autouse fixture owns its fixed response and execution guard per test via pytest's monkeypatch. Preserve explicit configured target and ordinary pin handling. For an unmarked call that falls through to actual build-target execution, including `--inventory`, fail before invoking the binary with `Build target binary requires @pytest.mark.real_build_probe`. Test doubles may intercept before the guard. Teardown restores the subprocess seam even when the assertion or test fails (`tests/conftest.py::fixed_build_placement`, `tests/conftest.py::hermetic_spawner_host`, `src/plangraph/spawner/host_ready_source.py::build_target`).
- The Rust lint keeps provenance and captured-argv bindings in memory for each test and writes ordinary policy diagnostics. It adds no cache, persistent allowlist or test-side state (`rust/pg-policy/src/test_sources.rs::check`).

## Call paths

- The pytest fixture intercepts the build-target command at the subprocess seam used by `build_target`, including calls via the two host-ready wrappers. A marked test retains its explicit fixture or real execution as selected by that test (`tests/conftest.py::fixed_build_placement`, `src/plangraph/spawner/host_ready_source.py::build_target`).
- Extend `pg-policy --test-sources` from `rust/pg-policy/src/main.rs` through `test_sources::scan` for Python test files. The existing policy wrapper already runs this command (`tools/check_new_code_lang.py::main`).

## Reuse

- Follow the Rust policy scanner's file walk and stable diagnostic ordering, and use the existing workspace Tree-sitter Python grammar and parser pattern. Put the Python test analysis in its own submodule and register it from `test_sources.rs`. Keep the runtime fixture changes in the existing Python test files (`rust/pg-policy/src/test_sources.rs::check`, `rust/pg-ctx/Cargo.toml`, `rust/pg-ctx/src/nav/syntax.rs::parse`).

## Tests

- Add `test_unmarked_build_target_inventory_fails_before_binary` in `tests/test_hermetic_probe_guard.py`. Call `build_target(inventory=True)` with a deterministic fixture binary name and a spy on subprocess creation below the responder. Assert the named failure and zero creations. The base delegates inventory to the real runner (`tests/conftest.py::fixed_build_placement`).
- Add `build_probe_policy_flags_fixture_to_fixture_comparison`, `build_probe_policy_flags_probe_operand_in_called_helper` and `build_probe_policy_requires_marker_or_recorded_argv` in `rust/pg-policy/tests/test_sources.rs`. Extend the existing test harness to write a synthetic Python test module as well as Rust fixtures. The first case rejects a comparison of two probe-derived values. The second rejects a comparison of an environment value to a probe result in a same-file helper called by an unmarked test, with the test name and helper's assertion line. The third rejects a counter-only or unrelated-argv assertion and accepts the test, class and module markers, a real capture assertion passed through a helper, and unrelated setup-only probe use. The base scanner lacks these Python diagnostics (`rust/pg-policy/tests/test_sources.rs::check`, `rust/pg-policy/src/test_sources.rs::scan`).
- Convert `test_shared_readers_and_ancestor_aliases_use_one_lock`, `test_shared_target_env_overrides_worktree_target` and the `exercise_local_probe` helper to assert the command recorded by `build_probe_argv`. Preserve the alias-lock and child-environment assertions. In the helper, require the fixture argument, replace the comparison of two fixture outputs with an independent expected path under `tmp_path`, and assert the recorded command after resolving the shared target (`tests/test_cargo_data_drive_target.py::test_shared_readers_and_ancestor_aliases_use_one_lock`, `tests/test_spawner_overflow_caps.py::test_shared_target_env_overrides_worktree_target`, `tests/test_leg_probe_budget.py:20`).
- Pass the fixture to `exercise_local_probe` from all five collected caller tests. Keep `seed=False` in both `test_leg_probe_w1.py` cases. Preserve all lease, dispatch and outcome assertions. The card selects all five caller nodes to exercise the helper and runs `repository_test_sources_are_portable` for same-file lint coverage (`tests/test_leg_probe_budget.py::test_local_probe_failure_does_not_book`, `tests/test_leg_probe_budget.py::test_cancelled_probe_closes_dispatch_gate`, `tests/test_leg_probe_budget.py::test_abandoned_probe_lease_cannot_dispatch_after_release`, `tests/test_leg_probe_w1.py::test_probe_shared_lease_timeout_does_not_book`, `tests/test_leg_probe_w1.py::test_probe_outer_wait_for_before_dispatch_does_not_book`, `rust/pg-policy/tests/test_sources.rs::repository_test_sources_are_portable`).

## Non-goals

- Production placement, subprocess construction, probe response schemas and non-build host probes stay outside the implementation scope (`src/plangraph/spawner/host_ready_source.py::build_target`, `tests/conftest.py::hermetic_spawner_host`).

## Acceptance

Run the inventory-refusal node first, then the card's Rust `test_sources` target and named pytest selections for the conversions. The inventory test asserts a `pytest.fail.Exception` whose message starts with `Build target binary requires @pytest.mark.real_build_probe`, and an empty subprocess-creation list. Converted probes assert the ordered two-string argv slice `("host", "build-target")`, the lease tests retain boolean `ok` and `infra`, string `state` and `reason`, boolean `local_fault.contention_observed`, and the no-dispatch and no-booking assertions. The policy refusals assert a nonzero exit and a stdout diagnostic with the test name, relative path and positive line number. Accepted synthetic cases assert zero exit and no build-probe diagnostic. The independent held-out selections are `test_rust_placement_keeps_named_skips_and_leases_supplied_target`, which captures a custom bridge's pin calls, and `test_shared_target_defaults_to_host_cache`, which explicitly opts into the real probe (`tests/test_leg_probe_budget.py:109`, `rust/pg-policy/tests/test_sources.rs::check`, `tests/test_cargo_data_drive_target.py::test_rust_placement_keeps_named_skips_and_leases_supplied_target`, `tests/test_spawner_overflow_caps.py::test_shared_target_defaults_to_host_cache`).

Review r1 MED-BUILD-PROBE accepted. The lint follows the one-probe assertion through the lease fixture's caller, and both the implementation scope and selected tests include the budget conversion.

Attended intake HIGH-CROSS-FILE-FIXTURE accepted. The two callers in `tests/test_leg_probe_w1.py` now also require and pass the fixture and are selected by name.
