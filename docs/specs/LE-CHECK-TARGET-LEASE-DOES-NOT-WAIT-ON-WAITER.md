# LE-CHECK-TARGET-LEASE-DOES-NOT-WAIT-ON-WAITER

- plan_source. Controller item `plangraph:LE-CHECK-TARGET-LEASE-DOES-NOT-WAIT-ON-WAITER`, C64, batches B3 and B15.
- base commit. 34510e88476fddb3ad4bd8837b6bd8a774a6257f
- card SHA-256. dffc7dc1aef047b04d45007bd8bf258d9352c4e5e26f2cce2475c31e9bf13406
- tree SHA-256. 94ef2dbed7fc220a879c00cfb284505932af3122e137bada29821a218898f599
- evidence_after_deploy. Retain the first authorized build-host preflight receipt with the bound commit and observed outcome.

## Objective

Admit one preflight compiler per shared Cargo target while queued and stale jobs hold no compiler lease.

## Decision sources

Use the physical target identity produced by the same mount and target resolution as the cleanup lease (`src/plangraph/spawner/host_ready.py::_cargo_lease_for`). Resolve the requested candidate and the source ref, if any, at check admission. A changed source ref or cancellation makes that request stale. An explicitly pinned detached proof remains valid when unrelated refs move. Keep target wait, active compiler and terminal outcome distinct in structured preflight results.

## State and ownership

Use the existing per-target lock in exclusive mode for mutating preflight Cargo steps, including policy compilation and the train CLI fixture build. Acquire it before launch and release after child exit and any executable staging. Wait without a held target lease, using the existing bounded retry behavior and cancellation signal in `src/plangraph/spawner/host_ready.py::_cargo_lease_for`. Recheck staleness before retries and again after acquisition, before spawning. Emit wait, active and terminal records with request identity, target class and reason. Count the running compiler from child start through exit, and exclude every waiting request. Cancel a running stale child through its process-group cleanup, reap it, then drop the lease and emit one red terminal record. Cleanup and crashes rely on the kernel lock and the existing ownership discipline.

## Call paths

Use the common admission scope for `tools/preflight.py::build_policy` and `tools/preflight.py::_main`'s local Cargo invocation and train CLI build. Keep cached-artifact reads under the existing read lease (`tools/preflight.py::reuse_policy`). Formatting or any noncompiling policy-only step stays outside the compiler count. The local and lane paths must share the admission scope.

## Reuse

Use the target and lock identity, platform handling, retry deadline and lease lifetime from `src/plangraph/spawner/host_ready.py::_cargo_lease_for` and `src/plangraph/spawner/host_ready_source.py::_try_cargo_lock`. Preserve `tools/preflight.py::run_test_process` process-tree cleanup semantics.

## Tests

Add `two_preflights_share_one_compiler_without_counting_waiters` and `stale_preflight_releases_admission_with_terminal_receipt`. Spawn two real preflight commands with the same temporary target and a barrier-controlled Cargo child. Assert peak active compiler count one, both successes, and no active row for the queued job. In a second run move the waiting source ref, assert red cancellation, zero Cargo children for that request and one terminal record. Cancel an admitted child and show that the next request can use the target. The base's shared lease in `tools/preflight.py::_main` admits two Cargo children and emits no stale terminal result.

## Non-goals

Keep Cargo's own locking, host placement and target selection intact. Scope the new ordering to managed preflights, with no fleet-capacity or unrelated Cargo pool changes (`rust/worker-core/src/cargo_pool.rs::acquire_check_slot_with`).

## Acceptance

Run `cargo test --manifest-path rust/Cargo.toml -p plangraph-cli --test preflight_cargo_admission` on a work host. The named regression cases must fail on the pinned base and pass on the implementation head.
