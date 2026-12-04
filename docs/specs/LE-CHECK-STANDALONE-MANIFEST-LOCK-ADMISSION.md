# LE-CHECK-STANDALONE-MANIFEST-LOCK-ADMISSION

- plan_source. Controller item `plangraph:LE-CHECK-STANDALONE-MANIFEST-LOCK-ADMISSION`, C65, batches B21 and B40.
- base commit. b8ad837be3d79e4bb41a7edc2548ef80a4538d60
- card SHA-256. 256fae4cc89db253f600d6d5072a1cc911ceb59734e436cc2e18015ca46267ae
- tree SHA-256. 085075c9661547f88d42355e7e9b2658aa424de773fe7cf9a4d917e1350e7f98
- evidence_after_deploy. Retain the first authorized build-host preflight receipt with the bound commit and observed outcome.

## Objective

Classify selected Cargo manifests and verify their lock inputs before admitting a preflight build.

## Decision sources

Use the manifest ownership that `tools/preflight.py::rust_commands` already computes. The main workspace resolves its root lock, and an excluded standalone package resolves its sibling lock. Deduplicate by owning manifest. A missing lock on a regular tracked input fails before Cargo runs. Require an explicit local fixture manifest option, matched by normalized repository-relative path to one selected standalone owner. The option is unavailable on lane and push paths. Reject absolute paths, escapes, workspace members and nonselected manifests at that boundary (`tools/preflight.py::_main`).

## State and ownership

Generation is allowed only in a private detached worktree of the requested commit for the opted-in standalone manifest whose lock is absent from the committed tree. Validate HEAD and cleanliness before generation, run Cargo generate-lockfile offline, and record the selected relative manifest, head and SHA-256 of the generated lock in the preflight result. Run the selected locked build commands against the same generated lock, and recheck its digest and the clean tracked tree afterward. Git status may contain only the newly generated lock. Release the temporary worktree on success, refusal or error using the repository worktree discipline (`rust/worker-core/src/worktree.rs::mutation_lock`). A cleanup error reports the retained worktree and makes the result red.

## Call paths

Resolve `--base` and `--head` once. Use `tools/preflight.py::rust_commands` to resolve membership and perform the lock check in `tools/preflight.py::_main` before trim, policy compilation and target or lease admission. Carry the admitted manifest binding through `rust_execution_commands` when Cargo test becomes nextest, and pass the locked mode to Cargo operations that resolve dependencies. Leave formatting on its existing invocation. In dry selection and when no Rust manifests are selected, allocate no fixture or lease.

## Reuse

Review r1 MED-2. Treat the five overlapping preflight scopes as one writer batch under `rust/plangraph-cli/src/feeder/selection.rs::pick_batch`. At the pinned base `tools/preflight.py` is 798 lines. The respective net-growth caps for lock admission, lease admission, exact proof, compile baseline and early size checking are 40, 35, 35, 45 and 20 lines. The sum permits 973 final lines against the 1,000-line default in `tools/check_file_size.py::main`. Before compiler admission, measure the combined committed file and each helper with `FILESIZE_REQUIRE_BASE=<base> python3 tools/check_file_size.py --head <candidate>` using the resolved commit IDs. Keep the helper bodies in the listed write paths. Land the shared reservation first within the batch so lock admission and baseline replay can reuse it. If the work must run in separate batches, finish the exact-proof reservation slice before either caller and keep the same combined caps. If the measured change cannot meet a cap, split and review the proposed extraction before continuing implementation.

Keep one manifest resolver in `tools/preflight.py::rust_commands`, and use `rust_execution_commands` for test command conversion. Reuse `tools/preflight.py::run` for the offline command and its diagnostic collection. Put manifest and fixture-lock validation and generation in the existing `tools/pgtest.py`, beside its subprocess and test environment helpers. Keep selection and early admission wiring in `tools/preflight.py`. Use the detached reservation in `src/plangraph/spawner/git_guard.py` specified by the exact-proof card. The generator may add only the selected lock to the fixture checkout. Grant that exception to the common verifier for this child only; exact proof and baseline replay require the ordinary clean-checkout path. Limit `pgtest.py` to 629 final lines across the batch (399 pinned plus 70 for lock admission, 65 for lease lifecycle and 95 for compile baseline).

## Tests

Place every case below in `rust/plangraph-cli/tests/preflight_manifest_lock.rs`. Use `rust/test_support/python.rs::command` to run the actual preflight CLI in a disposable fixture, with fixture-controlled subprocesses.

Add `missing_standalone_lock_refuses_before_cargo_admission` and `offline_standalone_lock_is_bound_to_disposable_fixture` in the named Rust integration test. Drive the local preflight CLI with a disposable repository containing a main workspace and an excluded standalone package. Observe all Cargo calls with a fixture runner. The base has neither early lock refusal nor offline fixture admission. Assert no Cargo call on a missing lock, locked commands on valid committed input, refusal on an invalid opt-in, and offline generation only in the detached worktree with a digest and unchanged caller tree. Force a generator failure and verify cleanup and red exit.

## Non-goals

Keep workspace membership, selected package sets, network policy and checked-in lockfiles unchanged (`tools/preflight.py::rust_commands`). No dependency updates or lock generation on a writer checkout.

## Acceptance

Review r1 MED-1. Budget 24,000 routing tokens using the 24,000-token `LE-CI-FLAKE-ENTRY-REPLAY.card.yaml` estimate for a preflight selection and fixture replay change. This slice has fewer entry points and adds a detached fixture plus lockfile checks. This is a planning estimate.

Run `cargo test --locked --manifest-path rust/Cargo.toml -p plangraph-cli --test preflight_manifest_lock` on a work host. The named regression cases must fail on the pinned base and pass on the implementation head.
