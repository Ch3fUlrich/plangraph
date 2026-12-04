# LE-EXACT-PROOF-CHECKOUT-IS-IMMUTABLE-AND-SEPARATE

- plan_source. Controller item `plangraph:LE-EXACT-PROOF-CHECKOUT-IS-IMMUTABLE-AND-SEPARATE`, C73, batches B16 and B40.
- base commit. b8ad837be3d79e4bb41a7edc2548ef80a4538d60
- card SHA-256. 08110274a564329e6354f3e39bb6e7495b0afa36a5aedf63c93945bf4d46b5ab
- tree SHA-256. 063cc1ee7d4f2ed4c11df71a602519ffaca087566c4584bcc7d2039e5c56aa8f
- evidence_after_deploy. Retain the first authorized build-host preflight receipt with the bound commit and observed outcome.

## Objective

Issue exact preflight evidence only for one commit checked in a reserved test worktree.

## Decision sources

Bind explicit local `--exact-proof --head` to a full commit ID and its tree. Resolve the trusted base to a commit too. Strip caller Git-local variables and script overrides from the proof child. Compare canonical paths and per-worktree Git directories for source, test worktree and any recorded active writer checkout in the same repository. A collision is a refusal. A dirty caller may request a proof because Git objects are the inputs. `tools/preflight.py::_main` currently parses `--head` but still builds with checkout sources.

## State and ownership

The proof parent owns the temporary directory and a Git-registered detached worktree created for the resolved commit. Require a clean detached checkout, matching HEAD and tree and unchanged worktree identity before fixture allocation and after the command exits, on both green and red child exits. Verify tracked contents, index and untracked files, including dirty submodules. For ordinary build artifacts use paths outside the worktree. The proof parent issues a success result only after identity verification and cleanup both pass. The child lease records describe individual compiler steps, independently of the parent proof outcome. Use the common repository mutation lock only for create and remove. Keep a failed-to-remove registration available to worktree hygiene (`rust/plangraph-cli/src/fast_check_worktree.rs::run`).

## Call paths

Add the explicit proof route in `tools/preflight.py::main` before the placement and fixture work of `_main`. The child invokes the normal preflight from the reserved checkout with pinned base and detached HEAD. Return the child's result only after the post-check and cleanup. Before creating a reservation, refuse `--exact-proof` alongside `--lane` with `--exact-proof cannot be used with --lane`. Refuse when `PLANGRAPH_PUSH_RANGE` is present with `--exact-proof cannot be used with PLANGRAPH_PUSH_RANGE`, including an empty value as set by `tools/hooks/pre-push`. Evaluate the lane guard first when both apply. Ordinary CLI callers keep the existing routing.

## Reuse

Review r1 MED-2. Treat the five overlapping preflight scopes as one writer batch under `rust/plangraph-cli/src/feeder/selection.rs::pick_batch`. At the pinned base `tools/preflight.py` is 798 lines. The respective net-growth caps for lock admission, lease admission, exact proof, compile baseline and early size checking are 40, 35, 35, 45 and 20 lines. The sum permits 973 final lines against the 1,000-line default in `tools/check_file_size.py::main`. Before compiler admission, measure the combined committed file and each helper with `FILESIZE_REQUIRE_BASE=<base> python3 tools/check_file_size.py --head <candidate>` using the resolved commit IDs. Keep the helper bodies in the listed write paths. Land the shared reservation first within the batch so lock admission and baseline replay can reuse it. If the work must run in separate batches, finish the exact-proof reservation slice before either caller and keep the same combined caps. If the measured change cannot meet a cap, split and review the proposed extraction before continuing implementation.

Reuse `tools/preflight.py::run_test_process`, `python_interpreter` and the disposable-detached-worktree pattern in `rust/plangraph-cli/src/fast_check_worktree.rs::run`. Put detached creation, verification and cleanup in existing `src/plangraph/spawner/git_guard.py`, beside `run_worktree_lock`. Reuse its platform lock mechanism on the repository common-directory `plangraph-worktree.lock` with the bounded acquisition of `rust/worker-core/src/worktree.rs::mutation_lock`. Keep registration identity as the reservation. The helper verifies and cleans up the original registration, including when the child attempts to redirect its checkout. This helper owns at most 125 net lines (550 final). Share it with lock admission and baseline replay.

## Tests

Place every case below in `rust/plangraph-cli/tests/writer_preflight_exact_proof.rs`. Use `rust/test_support/python.rs::command` to run the actual preflight CLI in a disposable fixture, with fixture-controlled subprocesses.

Add `exact_proof_isolates_writer_checkout_and_pins_tree`, `exact_proof_rejects_writer_worktree_identity` and `exact_proof_rejects_post_command_mutation` through the real preflight CLI. The first fixture dirties a source checkout, then verifies the proof child sees only committed files and the reservation is removed. The second presents an alias of the writer worktree as the reservation and asserts refusal before any fixture runs. The third uses a fixture child that changes index or HEAD and returns zero, and asserts red, no success receipt and cleanup. Review r1 MED-4. Add `exact_proof_rejects_lane_mode_before_reservation` and `exact_proof_rejects_push_range_before_reservation` to the same integration target. Start from a valid full commit ID in the disposable fixture. The lane test invokes the real CLI with `--exact-proof --head <commit> --lane` and requires the lane-specific diagnostic. The push-range test omits `--lane`, sets `PLANGRAPH_PUSH_RANGE` first to a fixture base/head range and then to an empty string, and requires the push-specific diagnostic for both. Assert exit code 2, no new Git worktree registration, no fixture or placement calls and no success receipt in each refusal. The pinned base rejects the unknown flag, which fails the required diagnostics. The isolation case is the positive control for a valid local proof.

## Non-goals

No deployment, writer sandbox change, or change to native fast-check receipt formats (`rust/plangraph-cli/src/fast_check_worktree.rs::settle`). The proof contract checks identity and content at the evidence boundaries.

## Acceptance

Review r1 MED-1. Budget 27,000 routing tokens using the 27,000-token `LE-FAST-CHECKS-WALL-BUDGET-REFUSES-A-GREEN-HEAD-ON-A-LOADED-HOST.card.yaml` estimate for an owned-worktree proof and receipt change. This slice includes the reusable reservation and five CLI regression cases. This is a planning estimate.

Run `cargo test --locked --manifest-path rust/Cargo.toml -p plangraph-cli --test writer_preflight_exact_proof` on a work host. The named regression cases must fail on the pinned base and pass on the implementation head.
