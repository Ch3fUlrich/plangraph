# LE-FAST-CHECK-COMPILE-FAILURE-BASELINE

- plan_source. Controller item `plangraph:LE-FAST-CHECK-COMPILE-FAILURE-BASELINE`, C55, batches B3 and B12.
- base commit. 34510e88476fddb3ad4bd8837b6bd8a774a6257f
- card SHA-256. eb5056738224d82b5b0e21daad97c4bfa8a767a02274c135ec81c9eba636ee7c
- tree SHA-256. f172ced321bae13a3b6f173a497be47a8e81e308575e57e4f4fd4033ce7b08c9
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

Extend `tools/preflight.py::rust_compile_failure`, `first_error`, and `failing_tests` at their current call site. Follow the detached worktree ownership in `rust/worker-core/src/worktree.rs::mutation_lock` and preflight's `private_rust_target` cleanup.

## Tests

Add `compile_failure_replays_same_selector_once_on_bound_base` and `compile_baseline_does_not_reclassify_test_failures` through the actual preflight command. A fixture emits two distinct compiler diagnostics and no test starts. Assert one baseline replay of the same argv, one receipt matching the diagnostic set and zero tests, and check matching, different, successful and unavailable base cases. Assert real test failures never invoke the baseline path. The base prints a failure summary and may repeat the head on a private target, but never checks the bound base (`tools/preflight.py::_main`).

## Non-goals

Keep the existing compiler diagnostic output, red exit behavior and ordinary host-busy retry behavior (`tools/preflight.py::run`). No tests or compiler diagnostics are quarantined or waived.

## Acceptance

Run `cargo test --manifest-path rust/Cargo.toml -p plangraph-cli --test preflight_compile_baseline` on a work host. The named regression cases must fail on the pinned base and pass on the implementation head.
