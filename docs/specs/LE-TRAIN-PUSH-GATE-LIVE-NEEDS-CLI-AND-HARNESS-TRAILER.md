# LE-TRAIN-PUSH-GATE-LIVE-NEEDS-CLI-AND-HARNESS-TRAILER

- plan_source. Keeper item `plangraph:LE-TRAIN-PUSH-GATE-LIVE-NEEDS-CLI-AND-HARNESS-TRAILER`, verbatim input digest SHA-256 `525107d3da521f070e5081606d2a6776505d4421bfedf5e91aba1e22ca4f71ac`. D-6618 and D-6623 at the handover repository's `router/docs/decisions-log.md:551` and `:546`, pinned at `125fda33346495bf475fffdbcfb23eaf5be9b849`. The historical data handoff `scripts/train.sh:15` within the `handover/20261125-chatgpt` snapshot is a direct push caller. The bound base already includes the wrapper, gate diagnostic, chain attribution and host release tests. The remaining work is release ordering, executable identity and exercised driver evidence. No keeper dependency is listed.
- base commit. `787fb9945c0306bc2d16f9a4adcd18b0de541172`.
- card SHA-256. `57e169feb42ccd574c1c07ebb8cefbeb315654ee5b0c9fa30976f6049f1a9ca7`.
- tree SHA-256. `c5975c5af624ece11c3fedd1c08d12232116803b2b05c37f46fc5ab1929172fa`.
- evidence_after_deploy. After separate rollout authorization, use the configured roster and exercise each hook-enabled writer host and both orchestrators' configured driver entry points. Retain ordered install, readback, hook activation and push records within each release attempt. Keep the revision, executable and hook digests, driver ID, manifest digest, resolver commit, train head and remote ref result. Require all roster entries exercised and zero skips. Include an accepted `land/train-*` push and a lane receipt push on the affected driver paths.

## Objective

Prove the installed train push entry, manifest and resolver attribution work together on every required host before releasing a new push gate.

## Decision sources

- Use the configured roster of `rust/plangraph-cli/src/landing_hosts.rs::run`. The binary names come from the Cargo metadata and manifest (`rust/plangraph-cli/Cargo.toml:7` and `:28`, `deploy/manifest.toml:284` and `:299`). Read the installed hashes from the existing release receipt. Use the roster's `HostEntry.env["PATH"]` as the configured push-worker PATH (`rust/worker-core/src/hosts.rs::HostEntry`). The rollout runbook requires the worker service or driver to use that exact value and the canary to verify the effective PATH from inside its own invocation. `converge` copies the field into the host-agent request as `push_worker_path` before invoking a local or SSH agent (`rust/plangraph-cli/src/landing_hosts.rs:182`, `:213` and `:247`). Resolve `plangraph` using this explicit PATH and the existing `rust/plangraph-cli/src/host_sync.rs::resolve_on_path` helper, then match the required binary to its stamped bytes. Require absolute, nonempty entries in the receiving host's PATH syntax. A missing/invalid PATH or missing CLI is an explicit refusal and cannot trigger convergence using the agent's ambient environment.
- Use the manifest from `rust/plangraph-cli/src/land/push.rs::write_manifest` and its ordered part heads. Use `::run` to pass it to Git. The actual writer session supplies the resolver identity and Harness value. Keep one Writer and one Harness trailer in each resolve or drop commit's trailing block (`rust/plangraph-cli/src/land/chain.rs::resolver`).

## State and ownership

- Stage the approved source in a disposable checkout and run `host-sync --install-release` followed by `host-sync --check-release CHECKOUT HEAD` before the hook checkout advances. Add the binary-first sequence at the release instructions starting in `deploy/systemd/README.md:173` for push-gate releases. The rollout driver keeps the prior hook until the new release readback and staged local canary pass. A failed prepare leaves the old hook in service and can retry with a fresh attempt on that same release head.
- The host verification entry remains read-only until its existing convergence path is requested. Verify the named binaries, the PATH-resolved executable and the active hook bytes at the same release head before declaring a host converged. Keep the per-host sync and writer-stop behavior (`rust/plangraph-cli/src/landing_hosts.rs::agent` and `::converge`).
- A lane check creates the green receipt for the exact head. Publish the head and receipt together using the existing receipt-ref convention (`tools/hooks/pre-push::stamp_gate`).

## Call paths

Use the marked release installer on a staged head, validate the push-worker PATH and active hook via `plangraph landing verify-hosts REPO RELEASE_HEAD` and its host agent, then run the canary via `plangraph land-train push --repo DIR --branch BRANCH` and the installed Git hook. Use the existing lane receipt path too. Record both orchestrators' driver invocations in the attended rollout. Code changes stay on maintained repository paths.

## Reuse

Keep `rust/plangraph-cli/src/host_sync_release.rs::readback`, `rust/plangraph-cli/src/land/push.rs::run`, `rust/plangraph-cli/src/land/chain.rs::check_push` and `tools/hooks/pre-push::train_gate` as the authorities. Extend the host-agent stamp validation using the existing release format.

## Tests

- `host_agent_refuses_stamp_without_the_train_cli_and_wrong_path_digest` drives the real host agent with a fixture stamp and PATH. Set `HostEntry.env["PATH"]` in the convergence fixture and assert the same value reaches the host-agent request for local and SSH dispatch. In the agent fixture pass `push_worker_path` in JSON and deliberately set a different ambient PATH. An omitted CLI stamp, missing/invalid configured PATH, and a shadow binary on the specified worker PATH all refuse even when the ambient PATH points to the stamped binary. Matching worker bytes pass even when the ambient PATH points elsewhere. The base only checks hashes for listed binaries.
- `wrapper_push_runs_the_installed_gate_against_resolver_trailers` creates a real temporary train and remote, installs the repository pre-push hook, and calls the train wrapper. Writer plus Harness succeeds and the remote ref equals the train head. With Harness missing the hook names the resolver commit and the remote ref does not move.
- Assert `push_worker_path` is a string in the request and the same value on local and SSH dispatch. An agent success has `verified: true` (boolean), `head`, `checkout`, `hooks` and `build` equal to the release SHA (strings), and `writers` (array or null) (`rust/plangraph-cli/src/landing_hosts.rs:143` through `:147`). The refusal receipt has `verified: false` (boolean) and a nonempty `reason` string identifying the PATH or binary defect (`:149`). The roster result has integer `count` and an array `verified` whose objects carry `host` (string), `synced` (boolean), the same four SHA string fields, and `writers` (array or null) (`:288` through `:303`). These citations refer to the recorded base commit. The wrapper test asserts the process exit status as an integer, exact remote head as a full SHA string, and a refusal diagnostic containing the offending resolver SHA and the `Harness` trailer name (`rust/plangraph-cli/src/land/chain.rs::resolver`).
- Update both existing fixtures in `rust/plangraph-cli/tests/landing_hosts.rs::agent_checks_the_real_checkout_hook_stamp_and_binary_digest` and `::agent_runs_sync_with_the_checkout_and_head_then_rechecks_the_hook`. The existing `Checkout::new` fixture stamps an executable called `installed`, and `Checkout::host_agent` omits the worker PATH (`:56` and `:88`). Use a runnable stamped `plangraph` and the configured PATH in both. Preserve their original checkout, hook, digest and sync assertions. Extend the existing `rust/plangraph-cli/src/landing_hosts.rs::tests::a_lagging_roster_host_is_synced_and_three_receipts_are_returned` roster fixture to supply and assert the transmitted PATH, and keep its single-repair and three-receipt assertions.
- Re-run `readiness_followup_rust_release_installs_train_cli_and_spawner_together` from `rust/plangraph-cli/tests/host_sync_release.rs:6`.

## Non-goals

No new per-host script, separate resolver grammar, hook waiver, or authorization to deploy from this spec lane. Preserve the current missing-binary diagnostic in `tools/hooks/pre-push::train_gate`.

## Acceptance

Run the named tests through the card command. Run the independent hook suite with the candidate CLI prebuilt. The attended verifier compares every exercised host's release and hook bytes, driver invocation and actual remote ref results. Fail for missing hosts, skipped checks, hook activation before successful matching binary readback, a missing manifest or lane receipt, mismatched attempt records, or an invocation that bypasses the hook.

The independent rollout check `installed_train_push_receipts_match_remote_refs` runs
`host-sync --check-release CHECKOUT RELEASE_HEAD`, exercises `plangraph land-train push`
and the lane driver with the active hook, and verifies both remote ref and receipt with
`git ls-remote`. It checks that each driver evidence row, manifest or lane receipt,
and hook and release readback are for their own attempt. The required host and driver sets
must match the roster and driver inventory exactly, with zero skips. Capture the effective PATH inside the real worker invocation and require it to match the request's `push_worker_path`; an SSH agent's PATH alone is insufficient.
