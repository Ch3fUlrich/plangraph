# LE-FAST-CHECK-COLD-TARGET-ADMISSION-RECORDS-TEST-START

- plan_source. Controller show digest for `plangraph:LE-FAST-CHECK-COLD-TARGET-ADMISSION-RECORDS-TEST-START`, description and done criteria.
- base commit. 5303b2902ab8c834b39aaccd3ba7e3485e4bd309
- card SHA-256. e596aaa7b475ceab5ae64ba78c83381195ef432adfb599e68eca73f31aca3a72
- tree SHA-256. 186846b53ce1f0b0175f9dd8f610ec369df1399d2ece24f441ec890e663a8b57
- evidence_after_deploy. On an authorized work host, record one cold lease attempt and one ready attempt for the same selected workspace scope. Attach separate cache, lease, build and test-start rows with the disposition.

The card's token field estimates the pinned source and spec text using the repository context-pack estimator.

## Objective

Admit Rust fast checks to the test budget only when a selected build target is ready and record each phase separately. The controller digest calls for a ready target or overflow before charging the whole gate budget. At the base, the global timer starts before leasing and the Cargo step records one interval spanning build and test (`rust/plangraph-cli/src/fast_checks.rs:198`, `:259`, `:348`, `rust/plangraph-cli/src/fast_check_target.rs:87`).

## Decision sources

- For selector-owned primary-workspace Cargo tests, use the selected manifests, package arguments and actual child build settings. An exact local compilation check under the acquired target lease establishes readiness. Run the same Cargo test argv with `--no-run` before the timed gate, using Cargo JSON artifact `fresh` flags to distinguish warm, rebuilt and unknown outcomes. Cached directory existence alone confers no readiness. Record each compilation's elapsed time and outcome. Preserve ordinary test execution under the same lease and settings (`rust/plangraph-cli/src/fast_check_selector.rs:13`, `:27`, `rust/plangraph-cli/src/fast_checks.rs:320`).
- Use the existing slot-wait bound as the admission wall bound for lease acquisition plus preparation, subtracting elapsed time from the remaining amount. A preparation timeout returns the existing busy outcome and stable busy-reason JSON with stage `cargo_prepare`, before any tests. A completed compiler error is a distinct compile failure with no test verdict. The fleet path retries a confirmed capacity refusal up to its existing one-overflow limit. Keep transport failures and ordinary test failures out of that retry route (`rust/plangraph-cli/src/fast_check_target.rs:131`, `:196`, `rust/plangraph-cli/src/fast_check_dispatch.rs:119`, `:226`).
- Record monotonic elapsed values, phase status, selected step, and whether any harness started. Record test starts from observed harness output, with Cargo's running-binary line used to bind the binary and the harness's test-start output used to establish execution. No completed test verdict follows from a missing start and an external timeout. Start the timed gate after prep for an admitted workload. Full elapsed, lease wait and prep elapsed remain visible independently (`tools/ci_select.py::running_test_binary`, `rust/plangraph-cli/src/fast_checks.rs:369`).

## State and ownership

One run owns its selected pool lease until its last child terminates. Use the existing platform-specific job/child cleanup on interrupted compilation, then release the lease. Reuse the existing per-host telemetry placement and owned-worktree cleanup. Emit a phase record at entry and update it at phase exit so an externally killed attempt leaves the last observed phase. A dry plan acquires no lease. Busy or incomplete preparation writes no green check receipt, and a later attempt samples its own slot (`rust/plangraph-cli/src/fast_check_target.rs:60`, `:101`, `:196`, `rust/plangraph-cli/src/fast_check_worktree.rs:62`, `:76`).

## Call paths

- Extend the selector branch of `plangraph fast-checks`, which also runs in the disposable child of `--owned-worktree`. In `rust/plangraph-cli/src/fast_checks.rs`, declare `#[path = "fast_check_readiness.rs"] mod readiness;` next to the existing sibling modules. Keep deadline and phase coordination in that module (`rust/plangraph-cli/src/fast_checks.rs:14`, `:22`). Retain selectors, placement pin and command construction. Apply readiness only to direct Cargo test steps of the primary workspace. Keep the other steps on their existing paths, including worker tests wrapped by ci-temporal (`rust/plangraph-cli/src/fast_checks.rs:227`, `:259`, `:291`, `rust/plangraph-cli/src/fast_check_selector.rs:32`).
- The `--dispatch` path receives an explicit capacity disposition from an exit with no test start. Keep its existing placement and maximum attempts. Add the regression through the real CLI and its executor rather than inferring stage from exit 124 alone (`rust/plangraph-cli/src/fast_check_dispatch.rs:205`, `rust/plangraph-cli/src/fast_check_fleet.rs:222`).

## Reuse

Use the current resolver, lease and lock-wait recorder for the measured build. Preserve the test environment scrub and checked-target pin revalidation. Use the existing busy exit and host retry instead of a second scheduler (`rust/plangraph-cli/src/fast_check_target.rs:70`, `:143`, `rust/plangraph-cli/src/fast_checks.rs:145`, `:294`, `:332`, `rust/plangraph-cli/src/fast_check_dispatch.rs:233`).

## Tests

- `owned_fast_checks_records_ready_and_cold_phases_before_test_start` runs the owned-worktree CLI with a fixture target and fake Cargo. Exercise warm and rebuilt cases, recording ordered lease, cache and compile phases and a later harness start. Verify prep and test use the same lease and that the published outcome follows test execution.
- `dispatch_moves_once_after_preparation_timeout_without_test_verdict` drives the dispatcher with two fixture hosts. First host reports expired prep without a start and second host passes. Assert bounded retry, no first-host green receipt and release of its lease. Cover compile failure and ordinary test failure as non-retry cases. The base starts the wall clock before leasing and sends only a complete Cargo runtime to the end report (`rust/plangraph-cli/src/fast_checks.rs:198`, `:348`).


- Assert each phase record is a JSON object with `phase` a string from `lease`, `cache`, `compile` and `test`, `status` a string from `started`, `completed`, `failed` and `timed_out`, and `elapsed_ms` a nonnegative integer measured from that phase's start. Assert `slot` is a nonnegative integer once acquired and null before then, and `step` is the Cargo step label string or null before one exists. Cache completion has string `cache_readiness` equal to `warm`, `rebuilt` or `unknown`. Each phase row has integer `tests_started` at or above zero. A test-start row binds the observed binary as string `binary`. Compare phase order, lease slot and test count to the fixture's actual event sequence. For a preparation timeout verify JSON `reason` equals string `host_busy`, `stage` equals string `cargo_prepare`, `tests_started` equals integer 0, and the first attempt has no green receipt. Assert the existing dispatch attempt rows carry string `host`, positive integer `attempt`, and string `verdict`, with `host_busy` followed by `pass` only for the successful overflow case (`rust/plangraph-cli/src/fast_check_target.rs:101`, `rust/plangraph-cli/src/fast_check_dispatch.rs:61`, `:228`, `rust/plangraph-cli/src/fast_check_fleet.rs:167`, `rust/plangraph-cli/src/fast_check_worktree.rs:76`).
- Changed existing tests in the write set: none. Keep the budget tests in `rust/plangraph-cli/src/fast_checks.rs:34`, the placement refusal in `rust/plangraph-cli/src/fast_check_target.rs:19`, and the dispatcher tests registered at `rust/plangraph-cli/src/fast_check_dispatch.rs:273`.

## Non-goals

Keep CI timeouts, selectors, pool capacity policy and profile settings under their current ownership. Apply this contract to local and dispatched selector-owned primary Rust workspace checks, where the incident occurred (`rust/plangraph-cli/src/fast_check_selector.rs:129`, `rust/plangraph-cli/src/fast_check_target.rs:160`, `rust/plangraph-cli/src/fast_check_dispatch.rs:96`).

## Acceptance

Run `cargo test --manifest-path rust/Cargo.toml -p plangraph-cli --test fast_check_readiness`. It must show that compilation and lease delay are accounted for separately, a real start precedes every recorded test result, and a confirmed preparation timeout can use one eligible overflow host.
