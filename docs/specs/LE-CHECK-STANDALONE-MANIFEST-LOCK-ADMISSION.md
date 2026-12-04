# LE-CHECK-STANDALONE-MANIFEST-LOCK-ADMISSION

- plan_source. Controller item `plangraph:LE-CHECK-STANDALONE-MANIFEST-LOCK-ADMISSION`, C65, batches B21 and B40.
- base commit. 34510e88476fddb3ad4bd8837b6bd8a774a6257f
- card SHA-256. 2dfebf6489ac808bd7255f47caf2e766f47ae09274a494e33db684d1943c6b95
- tree SHA-256. 0ddf4db48040438f010a715982446e1cc9f3d1447a1abe537d7558d1bc8eb6a8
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

Keep one manifest resolver in `tools/preflight.py::rust_commands`, and use `rust_execution_commands` for test command conversion. Reuse `tools/preflight.py::run` for the offline command and its diagnostic collection. Use the existing Git worktree create and cleanup conventions in `rust/worker-core/src/worktree.rs`.

## Tests

Add `missing_standalone_lock_refuses_before_cargo_admission` and `offline_standalone_lock_is_bound_to_disposable_fixture` in the named Rust integration test. Drive the local preflight CLI with a disposable repository containing a main workspace and an excluded standalone package. Observe all Cargo calls with a fixture runner. The base has neither early lock refusal nor offline fixture admission. Assert no Cargo call on a missing lock, locked commands on valid committed input, refusal on an invalid opt-in, and offline generation only in the detached worktree with a digest and unchanged caller tree. Force a generator failure and verify cleanup and red exit.

## Non-goals

Keep workspace membership, selected package sets, network policy and checked-in lockfiles unchanged (`tools/preflight.py::rust_commands`). No dependency updates or lock generation on a writer checkout.

## Acceptance

Run `cargo test --manifest-path rust/Cargo.toml -p plangraph-cli --test preflight_manifest_lock` on a work host. The named regression cases must fail on the pinned base and pass on the implementation head.
