# LE-FAST-CHECK-COMPILE-FAILURE-BASELINE

- plan_source. Controller item `plangraph:LE-FAST-CHECK-COMPILE-FAILURE-BASELINE`, C55, batches B3 and B12.
- base commit. b8ad837be3d79e4bb41a7edc2548ef80a4538d60
- card SHA-256. 73d4dac5b29ffffe48b773a8f6480386fc00413b41c145cbe16eee6d414084f5
- tree SHA-256. dcfc11a9ad33f4887bbf119c92868ec84836229024af0cfe7bf7a2c09b2811b4
- evidence_after_deploy. Retain the first authorized build-host preflight receipt with the bound commit and observed outcome.

## Objective

Record preflight compiler failures with zero tests and compare the identical selection on the bound base once.

## Decision sources

Use the resolved requested base, candidate head and the original selected command including manifest, verb, package or test selectors and feature flags. Keep the existing distinction between compiler errors and test failures in `tools/preflight.py::rust_compile_failure`, using Cargo compiler-message diagnostics where available. Match diagnostic level, Rust error code, package, repository-relative primary file and normalized message. Exclude toolchain paths and line offsets from the comparison. Classify a base run that cannot execute the exact selection as inconclusive.

## State and ownership

Run one baseline verification for each distinct failed compiler selector in an isolated detached checkout of the requested base. Rebase absolute manifest and config arguments onto that worktree and keep the same toolchain, profile and flags. Use separate build target state and release it and the worktree on all exits. Check the baseline after the existing candidate shared-target verification, if any. Emit one structured receipt row per candidate selector with base, head, selector, zero test count, diagnostic, and outcome. Matching red diagnostics route one shared-baseline failure to the affected package owner; a green base or different diagnostics routes candidate failure to the candidate owner. Unavailable or unclassifiable proof remains red and reports why (`tools/preflight.py::run`, `private_rust_target`, `_main`).

## Call paths

Apply at the final Rust compile failure boundary in `tools/preflight.py::_main`. Print the structured row before the existing final summary, with repeated default output still available for humans. Use the exact selected command as the comparison and never recompute affected packages at the base. Exclude refused admission, timeouts without compile diagnostics and actual failing test cases.

## Reuse

Review r1 MED-2. Treat the five overlapping preflight scopes as one writer batch under `rust/plangraph-cli/src/feeder/selection.rs::pick_batch`. At the pinned base `tools/preflight.py` is 798 lines. The respective net-growth caps for lock admission, lease admission, exact proof, compile baseline and early size checking are 40, 35, 35, 45 and 20 lines. The sum permits 973 final lines against the 1,000-line default in `tools/check_file_size.py::main`. Before compiler admission, measure the combined committed file and each helper with `FILESIZE_REQUIRE_BASE=<base> python3 tools/check_file_size.py --head <candidate>` using the resolved commit IDs. Keep the helper bodies in the listed write paths. Land the shared reservation first within the batch so lock admission and baseline replay can reuse it. If the work must run in separate batches, finish the exact-proof reservation slice before either caller and keep the same combined caps. If the measured change cannot meet a cap, split and review the proposed extraction before continuing implementation.

Keep the existing `tools/preflight.py::rust_compile_failure`, `first_error` and `failing_tests` caller behavior. Put diagnostic normalization and baseline replay in the existing `tools/pgtest.py`, with the preflight caller passing the resolved selector and the existing run and target-cleanup functions. Use the exact-proof card's detached reservation from `src/plangraph/spawner/git_guard.py` and preflight's `private_rust_target` cleanup. Limit `pgtest.py` to 629 final lines across the batch.

## Tests

Place every case below in `rust/plangraph-cli/tests/preflight_compile_baseline.rs`. Use `rust/test_support/python.rs::command` to run the actual preflight CLI in a disposable fixture, with fixture-controlled subprocesses.

Add `compile_failure_replays_same_selector_once_on_bound_base` and `compile_baseline_does_not_reclassify_test_failures` through the actual preflight command. A fixture emits two distinct compiler diagnostics and no test starts. Assert one baseline replay of the same argv, one receipt matching the diagnostic set and zero tests, and check matching, different, successful and unavailable base cases. Assert real test failures never invoke the baseline path. The base prints a failure summary and may repeat the head on a private target, but never checks the bound base (`tools/preflight.py::_main`).

## Non-goals

Keep the existing compiler diagnostic output, red exit behavior and ordinary host-busy retry behavior (`tools/preflight.py::run`). No tests or compiler diagnostics are quarantined or waived.

## Acceptance

Review r1 MED-1. Budget 28,000 routing tokens using the 24,000-token `LE-CI-FLAKE-ENTRY-REPLAY.card.yaml` estimate for replay binding. This slice adds compiler diagnostic normalization and routing across red, green and inconclusive base outcomes. This is a planning estimate.

Run `cargo test --locked --manifest-path rust/Cargo.toml -p plangraph-cli --test preflight_compile_baseline` on a work host. The named regression cases must fail on the pinned base and pass on the implementation head.
