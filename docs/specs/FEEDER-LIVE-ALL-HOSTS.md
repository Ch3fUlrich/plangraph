# FEEDER-LIVE-ALL-HOSTS

- plan_source. Keeper item `plangraph:FEEDER-LIVE-ALL-HOSTS`, retained snapshot sequence 34218 on 2026-12-02. Operator direction, 2026-12-03, and router rule 3.119(9), D-7097.
- base commit. `12bc7636924f242813e333749cd0d40ed1668701`
- card SHA-256. `3b91c15b76c9b5d9816d8984bd3e5b7000bb934bdbac53daa40c155da1ff2e1c`
- tree SHA-256. `426baa18b4288abded60657056022f3602dcd214b82c4dede75d5150a55e4f2e`
- evidence_after_deploy. Pending a separate operator release for the two worker hosts, scoped rollout approval, and the original 24-hour observation.

## Objective

Verify the existing feeder on two simulated hosts before seeking a separately authorized rollout.

## Decision sources

- The Keeper item is open. Its two direct dependencies, `CARGO-TARGET-POOL` and `LE-NATIVE-WRITER-FIX-ROUND-RESUME-HAS-NO-TOOL`, are done in snapshot sequence 34218. The item's November activation incidents are historical. The December 3 operator direction and router rule 3.119(9) keep the feeder off everywhere. Rule 3.119(9) suspends the earlier enablement clause in rule 3.110(2). Any later release requires an operator decision and a scoped GO at the named revision under rule 5.9. `router/DECISIONS.md:173`, `router/DECISIONS.md:182`, `router/DECISIONS.md:224`, and `docs/writer-feeder.md:256`.
- Preserve live admission from measured per-host RAM above the floor, CPU pressure or paced load fallback, disk, and provider quota. The current live path derives the slot budget from facts, while the facts-file path retains its configured cap. Use the existing inputs and limits, including the WSL/Windows memory minimum. Router rules 3.30 and 3.63 specify capacity-based admission, and rule 7.1 places this rollout on the two worker hosts while keeping the controller for its existing duties. The input and result fields are documented at `docs/writer-feeder.md:148`, `docs/writer-feeder.md:202`, and `rust/plangraph-cli/src/feeder/runtime.rs:140`.
- Ready item priority and relatedness determine batches. An active or claimed rival's write set prevents overlap across hosts, including when both hosts saw the same older ready view. An item without a valid card stays ineligible. Use the existing extraction, selection, and post-claim comparison. `rust/plangraph-cli/src/feeder/runtime.rs:74`, `rust/plangraph-cli/src/feeder/selection.rs::pick_batch`, and `rust/plangraph-cli/src/feeder/workflow.rs::claim_batch`.
- A counted `ACCEPT` on the batch head goes through the existing final gates and completes the writer; an authorized fix round uses the recorded writer session. The native driver handles exceptions such as pending steer and a rejected push. The operator's existing manual lane owns refusals, forced replans, and landing exceptions. `rust/pg-spawnd/src/native_writer.rs:648`, `rust/pg-spawnd/src/native_writer.rs:688`, and `rust/pg-spawnd/tests/native_resume_route.rs:173`.

## State and ownership

The new fixture uses one shared in-memory `Registry` for both simulated hosts, separate host facts, fixed timestamps, and deterministic claim interleaving. The real feeder workflow calls the existing fake `Launch` boundary. The registry records claims and epochs, launches and releases. Keep the fixture inside its temporary or in-memory state. The production Keeper owns claims and epochs, the spawner owns run and writer session identity, and the operator owns rollout approval. `rust/plangraph-cli/tests/feeder_support/mod.rs:29`, `rust/plangraph-cli/tests/feeder_support/mod.rs:81`, and `docs/writer-feeder.md:101`.

Preserve the current ownership behavior when a claim conflicts, a launch is queued, a launch outcome is uncertain, or an infrastructure error stops a tick. Yield a conflicting claim by its own epoch. Retain ownership if the spawner may have started. Test and diagnostic reads create no claims and release none. An elapsed wait alone supplies no evidence that a worker released its scope. `rust/plangraph-cli/src/feeder/workflow.rs:35`, `rust/plangraph-cli/src/feeder/workflow.rs:292`, and `docs/writer-feeder.md:245`.

## Call paths

- Run the simulation through the exported `feeder::tick`. Supply independent `HostFacts` for each host. Drive the default selector, admission, and ownership paths through `Launch`. Use captured ready views and an explicit call order to reproduce stale-read interleavings with no live clients. `rust/plangraph-cli/src/feeder/mod.rs:29` and `rust/plangraph-cli/src/feeder/workflow.rs:225`.
- Keep the stock capacity and readback checks. The production path is `feed --once` through `runtime::decision`, `runtime::decide`, and `tick`. Runtime live sampling calculates its capacity separately from the facts supplied to the fixture. The existing readback check exercises the public CLI with private filesystem and adapter fixtures. `rust/plangraph-cli/src/feeder/runtime.rs:74`, `rust/plangraph-cli/src/feeder/runtime.rs:193`, and `rust/plangraph-cli/tests/feeder_transport.rs:144`.
- Keep the native writer's fake-driver check for `REQUEST_CHANGES` followed by `ACCEPT` and the fake-executable `resume-local` case for a recorded writer. The first uses the normal writer loop and the second exercises the public resume entry and pins. `rust/pg-spawnd/src/native_writer_tests.rs:186` and `rust/pg-spawnd/tests/native_resume_route.rs:155`.

## Reuse

Use the existing test-only `item`, `ready`, `facts`, `Host`, `Registry`, and `assert_disjoint` in `rust/plangraph-cli/tests/feeder_support/mod.rs`. In the new target, pass each fixed fact sample to `tick` directly because the `drive` helper supplies one default sample. Retain the existing race and one-slot cases as smoke coverage. Reuse the stock live-facts, readback, and native writer fixtures for behavior outside the tick boundary. The writer changes only the test target and its changelog fragment. `rust/plangraph-cli/tests/feeder_support/mod.rs:8`, `rust/plangraph-cli/tests/feeder_support/mod.rs:189`, `rust/plangraph-cli/tests/feeder_batches.rs:104`, and `rust/plangraph-cli/src/feeder/runtime/live_tests.rs:16`.

## Tests

Create `rust/plangraph-cli/tests/feeder_two_host_simulation.rs` with these three tests. Use fixed samples at the entry to `tick`, two synthetic host IDs, and a shared registry. Never read real host load, disk, quota, environment credentials, or the network. The new target is absent at the base. Its assertions pin existing behavior across a combined two-host scenario.

| ID | Test | Observable result |
| --- | --- | --- |
| S1 | `two_hosts_adjust_slots_independently` | Feed the first host two runs' worth of usable RAM and the second host less than one run's worth. Provide the priority order `ALPHA-1`, `ALPHA-2`, `BETA-1`, `GAMMA-1`, `DELTA-1`, with the two `ALPHA` items sharing a path and all other paths disjoint. Expect `[ALPHA-1, ALPHA-2]` then `[BETA-1]` on the first host, and a RAM refusal on the second with the remaining items ready. Advance the fixed clock, keep both started batches in the shared run view, and reverse the RAM samples. Expect a RAM refusal on the first host and `[GAMMA-1]` then `[DELTA-1]` on the second. Use a valid fixture policy whose host ceilings do not bind these samples. |
| S2 | `two_hosts_keep_disjoint_scope_with_stale_ready_views` | Test both host orders with a fresh registry per order, valid one-slot facts, and one item per batch. Capture the second host's ready view before the first tick. Start a queued `ALPHA-1` on the first host. Give the second host its captured view, which ranks `BETA-1` (same file as `ALPHA-1`) above `GAMMA-1` (disjoint file). Assert the rival refusal, release of only `BETA-1` with its exact epoch, continued ownership of `ALPHA-1`, and a `GAMMA-1` start while `ALPHA-1` is queued. Assert disjoint scope across the two started batches. The existing barrier test remains the concurrent-claim smoke check. |
| S3 | `two_hosts_keep_the_hold_and_dry_run_side_effect_free` | Exercise both hosts with a held sample and then with healthy, unheld samples in dry-run mode. A held tick emits `kill_switch` without claiming or launching. The dry preview emits the expected `would_start` batch on each host. The shared registry records no claims, starts, releases, or status path entries in either phase. The stock CLI readback test separately verifies that its diagnostic bypass of the hold makes no writes. |

Use exact batch keys, file scopes, observed decision fields and release epochs as assertions. Reuse the stock component tests for true live-budget derivation and same-session resume instead of simulating those implementations. `rust/plangraph-cli/src/feeder/workflow.rs:315`, `rust/plangraph-cli/src/feeder/runtime/live_tests.rs:16`, and `rust/pg-spawnd/tests/native_resume_route.rs:173`.

## Non-goals

- Keep production disabled. The spec, review and offline acceptance grant no host enablement, timer or switch change, host configuration edit, real launch, Keeper write, deploy, push, or full hosted CI. Operator direction, 2026-12-03, router rule 3.119(9), and `docs/writer-feeder.md:274`.
- Leave scheduling, admission, quota collection, claim/release, writer lifecycle, telemetry, and landing implementations to their existing owners. Preserve all stock gates. If a fixture finds a defect, record the failing path and scope it separately. `docs/writer-feeder.md:39`, `docs/writer-feeder.md:159`, and `docs/throughput-telemetry.md:31`.

## Acceptance

**Offline readiness.** The card's `check_cmd` runs the three new tests on the exact candidate. Run the card's stock feeder and native writer smoke checks with fixture adapters. Keep the test commands, exact head, and results in the review input. A passing result supplies simulated evidence only. Keep the Keeper milestone open while production stays held.

**Future live evidence.** The original Keeper done criterion from snapshot sequence 34218 is preserved verbatim.

> Live for 24 hours: the number of writers running per host follows free capacity (count and load recorded hourly); no writer process idles longer than 15 minutes; two batches running at the same time share no file; a fix round resumes the original session; commits on main per day and writer active share are reported by THROUGHPUT-TELEMETRY.

| Evidence | Record after a separately authorized rollout |
| --- | --- |
| Authorization and readback | Operator release and scoped GO identify the approved revision and each worker host in scope. Stage the matching build under the scoped approval. For each host, record the installed revision or binary digest and verify healthy claim-free readback before enabling it. Keep the positive hold evidence until a separately authorized activation. `docs/writer-feeder.md:256` and `docs/writer-feeder.md:274`. |
| 24 hours and capacity | Record the activation timestamp per host and observe a common 24 hours of active service from the later activation. Retain hourly UTC rows with each host's writer count, load and measured capacity inputs, alongside admission results. Record missing observations as gaps. `docs/writer-feeder.md:169`. |
| Writer lifetime | For each observed writer, use run/session records and process observations to bound contiguous idle time. Retain the matching-head `ACCEPT` and writer exit evidence. Any continuous idle period over 15 minutes fails the criterion. A missing process observation remains incomplete evidence. `rust/pg-spawnd/src/native_writer.rs:648` and `docs/throughput-telemetry.md:31`. |
| Concurrent batches | Retain at least one pair of overlapping execution intervals and the two recorded write sets, and check all observed concurrent pairs for disjoint scope. Use batch cards and claims with their exact run identities. `docs/writer-feeder.md:222`. |
| Fix-round continuity | Retain an observed fix and the before/after run and session IDs, worktree, and `resume_from` head. An absent fix example leaves this condition open. `rust/pg-spawnd/tests/native_resume_route.rs:173`. |
| Throughput | Retain the `THROUGHPUT-TELEMETRY` report covering the observation window, with commits on main per day and writer active share using the existing collector definitions and observation coverage. Missing data remains unknown. `docs/throughput-telemetry.md:21` and `docs/throughput-telemetry.md:31`. |
