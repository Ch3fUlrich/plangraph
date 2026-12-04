# LE-EXACT-PROOF-CHECKOUT-IS-IMMUTABLE-AND-SEPARATE

- plan_source. Controller item `plangraph:LE-EXACT-PROOF-CHECKOUT-IS-IMMUTABLE-AND-SEPARATE`, C73, batches B16 and B40.
- base commit. 34510e88476fddb3ad4bd8837b6bd8a774a6257f
- card SHA-256. 32008332f1ed6fbc60f0bd303776d3b102ac314ff6bb00594c1a4ce7d523ece8
- tree SHA-256. 94d29b7348a81082844609f0bcad9653bf53f5ac9ef790c58198efcfb478d8e0
- evidence_after_deploy. Retain the first authorized build-host preflight receipt with the bound commit and observed outcome.

## Objective

Issue exact preflight evidence only for one commit checked in a reserved test worktree.

## Decision sources

Bind explicit local `--exact-proof --head` to a full commit ID and its tree. Resolve the trusted base to a commit too. Strip caller Git-local variables and script overrides from the proof child. Compare canonical paths and per-worktree Git directories for source, test worktree and any recorded active writer checkout in the same repository. A collision is a refusal. A dirty caller may request a proof because Git objects are the inputs. `tools/preflight.py::_main` currently parses `--head` but still builds with checkout sources.

## State and ownership

The proof parent owns the temporary directory and a Git-registered detached worktree created for the resolved commit. Require a clean detached checkout, matching HEAD and tree and unchanged worktree identity before fixture allocation and after the command exits, on both green and red child exits. Verify tracked contents, index and untracked files, including dirty submodules. For ordinary build artifacts use paths outside the worktree. Suppress success evidence on any identity or cleanup failure. Use the common repository mutation lock only for create and remove. Keep a failed-to-remove registration available to worktree hygiene (`rust/plangraph-cli/src/fast_check_worktree.rs::run`).

## Call paths

Add the explicit proof route in `tools/preflight.py::main` before the placement and fixture work of `_main`. The child invokes the normal preflight from the reserved checkout with pinned base and detached HEAD. Return the child's result only after the post-check and cleanup. Reject combining the new route with lane or push mode. Ordinary CLI callers keep the existing routing.

## Reuse

Reuse `tools/preflight.py::run_test_process`, `python_interpreter` and the disposable-detached-worktree pattern in `rust/plangraph-cli/src/fast_check_worktree.rs::run`. Use the preexisting worktree registration identity as the reservation, with no second database (`rust/worker-core/src/worktree.rs::list`).

## Tests

Add `exact_proof_isolates_writer_checkout_and_pins_tree`, `exact_proof_rejects_writer_worktree_identity` and `exact_proof_rejects_post_command_mutation` through the real preflight CLI. The first fixture dirties a source checkout, then verifies the proof child sees only committed files and the reservation is removed. The second presents an alias of the writer worktree as the reservation and asserts refusal before any fixture runs. The third uses a fixture child that changes index or HEAD and returns zero, and asserts red, no success receipt and cleanup. On the base the exact-proof route is missing.

## Non-goals

No deployment, writer sandbox change, or change to native fast-check receipt formats (`rust/plangraph-cli/src/fast_check_worktree.rs::settle`). The proof contract checks identity and content at the evidence boundaries.

## Acceptance

Run `cargo test --manifest-path rust/Cargo.toml -p plangraph-cli --test writer_preflight_exact_proof` on a work host. The named regression cases must fail on the pinned base and pass on the implementation head.
