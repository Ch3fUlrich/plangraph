# LE-CHECK-TARGET-LEASE-DOES-NOT-WAIT-ON-WAITER

- plan_source. Controller item `plangraph:LE-CHECK-TARGET-LEASE-DOES-NOT-WAIT-ON-WAITER`, C64, batches B3 and B15.
- base commit. b8ad837be3d79e4bb41a7edc2548ef80a4538d60
- card SHA-256. 8c9dd1684d355e1a80824da305146599b31d5edb3fed644d7589757564d19d9f
- tree SHA-256. fa2ec677fac36bc9842f219d7293a462a8efa694f60877f852701a88549341ca
- evidence_after_deploy. Retain the first authorized build-host preflight receipt with the bound commit and observed outcome.

## Objective

Admit one preflight compiler per shared Cargo target while queued and stale jobs hold no compiler lease.

## Decision sources

Use the physical target identity produced by the same mount and target resolution as the cleanup lease (`src/plangraph/spawner/host_ready.py::_cargo_lease_for`). Resolve the requested candidate and the source ref, if any, at check admission. A changed source ref or cancellation makes that request stale. An explicitly pinned detached proof remains valid when unrelated refs move. Keep target wait, active compiler and terminal outcome distinct in structured preflight results.

## State and ownership

Use the existing per-target lock in exclusive mode for mutating preflight Cargo steps, including policy compilation and the train CLI fixture build. Acquire it before launch and release after child exit and any executable staging. Wait without a held target lease, using the existing bounded retry behavior and cancellation signal in `src/plangraph/spawner/host_ready.py::_cargo_lease_for`. Recheck staleness before retries and again after acquisition, before spawning. Emit the lifecycle records defined below. Count the running compiler from child start through exit, and exclude every waiting request. Cancel a running stale child through its process-group cleanup, reap it, then drop the lease and emit one red terminal record. Cleanup and crashes rely on the kernel lock and the existing ownership discipline.

## Call paths

Use the common admission scope for `tools/preflight.py::build_policy` and `tools/preflight.py::_main`'s local Cargo invocation and train CLI build. Keep cached-artifact reads under the existing read lease (`tools/preflight.py::reuse_policy`). A policy build retains the primary cleanup lease across compilation and staging of its keyed artifact. The policy and train CLI compiler paths use the same admission and evidence wrapper as the Rust family. Formatting or any noncompiling policy-only step stays outside the compiler count. The local and lane paths must share the admission scope.

## Reuse

Review r1 MED-2. Treat the five overlapping preflight scopes as one writer batch under `rust/plangraph-cli/src/feeder/selection.rs::pick_batch`. At the pinned base `tools/preflight.py` is 798 lines. The respective net-growth caps for lock admission, lease admission, exact proof, compile baseline and early size checking are 40, 35, 35, 45 and 20 lines. The sum permits 973 final lines against the 1,000-line default in `tools/check_file_size.py::main`. Before compiler admission, measure the combined committed file and each helper with `FILESIZE_REQUIRE_BASE=<base> python3 tools/check_file_size.py --head <candidate>` using the resolved commit IDs. Keep the helper bodies in the listed write paths. Land the shared reservation first within the batch so lock admission and baseline replay can reuse it. If the work must run in separate batches, finish the exact-proof reservation slice before either caller and keep the same combined caps. If the measured change cannot meet a cap, split and review the proposed extraction before continuing implementation.

Use the target and lock identity, platform handling, retry deadline and lease lifetime from `src/plangraph/spawner/host_ready.py::_cargo_lease_for` and `src/plangraph/spawner/host_ready_source.py::_try_cargo_lock`. Keep cancellation-aware exclusive retries in `host_ready.py::_cargo_lease_for`. Own the preflight lifecycle and JSON serialization beside `LeaseWait` in `src/plangraph/spawner/probe_cleanup.py`. Use the existing `tools/pgtest.py::run_test_process` to observe child start and reap on cancellation, preserving the existing process-tree cleanup. The final file caps are 815 lines for `host_ready.py`, 326 for `probe_cleanup.py` and 629 for `pgtest.py` across the batch.

### Lease evidence

Review r1 MED-3. Write each record as a flushed UTF-8 stderr line with prefix `PREFLIGHT_LEASE ` followed by one JSON object. The preflight owner writes this channel. Keep Cargo output in the captured command output printed to stdout by `tools/preflight.py::run` and `_main`. The exact-proof child inherits stderr and emits its own records. The build runner retains stderr with the result.

Each row has `version` (integer 1), `request_id` (a distinct opaque string per managed compiler admission), `base` and `head` (resolved full commit IDs), `target_id` (hex SHA-256 of the normalized physical lease path), `target_class` (`shared`, `private`, or `policy`), `step` (`policy_build`, `train_cli_build`, or `rust`), `phase` (`wait`, `active`, or `terminal`), `reason`, `at_ns` (nonnegative host monotonic nanoseconds), `pid`, `child_exit_ns` and `exit_code`. Omit raw target and lock paths. A policy target uses the primary lease identity even when its output directory is keyed by source. Use the same physical path for the hash and lock lookup, including platform case normalization where applicable.

- Emit at most one `wait` with reason `target_busy` on observed contention before sleeping. It carries null `pid`, `child_exit_ns` and `exit_code`.
- Emit at most one `active` with reason `spawned` after the compiler starts. It carries its positive process ID and null exit fields. A request with no started child has no active row.
- Emit one `terminal` after child reaping, executable staging where applicable and lease release, including handled pre-spawn refusal. Its reason is one of `completed`, `child_failed`, `stale_head`, `cancelled`, `lease_timeout`, `admission_failed`, `spawn_failed`, or `staging_failed`. It repeats the child PID if one started and sets `child_exit_ns` to the monotonic reap time. `exit_code` is the signed child return code when observed. Use null child fields for a terminal row without a child. `completed` requires a zero child exit code and successful cleanup. Interrupted jobs without a terminal record are incomplete evidence.

Join phases by `request_id` and compare admissions on one host by `target_id`. The active interval runs from the active row's `at_ns` to the terminal row's `child_exit_ns`. A terminal record after staging cannot extend the compiler interval.

## Tests

Place every case below in `rust/plangraph-cli/tests/preflight_cargo_admission.rs`. Use `rust/test_support/python.rs::command` to run the actual preflight CLI in a disposable fixture, with fixture-controlled subprocesses.

Add `two_preflights_share_one_compiler_without_counting_waiters` and `stale_preflight_releases_admission_with_terminal_receipt`. Spawn two real preflight commands with the same temporary target and a barrier-controlled Cargo child. Read the prefixed stderr lines during each run. Join the two request IDs on the same target ID. Assert one wait row for the queued request, no active row for it while the first compiler holds the target, nonoverlapping active intervals and one completed terminal per request. In a second run move the waiting source ref and assert a red exit, zero Cargo children and one terminal with reason `stale_head`. Also move a source ref after its active row. Assert the stale child is reaped, its terminal reason is `stale_head`, and the next request can use the target after the stale attempt has released it. The base's shared lease in `tools/preflight.py::_main` admits two Cargo children and emits no stale terminal result.

## Non-goals

Keep Cargo's own locking, host placement and target selection intact. Scope the new ordering to managed preflights, with no fleet-capacity or unrelated Cargo pool changes (`rust/worker-core/src/cargo_pool.rs::acquire_check_slot_with`).

## Acceptance

Review r1 MED-1. Budget 30,000 routing tokens using the 32,000-token `NATIVE-CARGO-COMMAND-LEASE.card.yaml` estimate for the same Cargo admission and cancellation mechanisms. This slice has fewer production callers and needs a concurrent lifecycle and receipt fixture. This is a planning estimate.

Run `cargo test --locked --manifest-path rust/Cargo.toml -p plangraph-cli --test preflight_cargo_admission` on a work host. The named regression cases must fail on the pinned base and pass on the implementation head.
