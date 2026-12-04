# LE-FILE-SIZE-PREFLIGHT-PRECEDES-COMPILER-ADMISSION

- plan_source. Controller item `plangraph:LE-FILE-SIZE-PREFLIGHT-PRECEDES-COMPILER-ADMISSION`, C71, batches B6 and B40.
- base commit. b8ad837be3d79e4bb41a7edc2548ef80a4538d60
- card SHA-256. c2f1ba939a6009d5ee30d209a72edf711b0375845c356fba50a73ca467b2d939
- tree SHA-256. e1d60aaf4b271df851bcf4db69d75962f7d790c788ea9bc4d0ff3ee5550f2293
- evidence_after_deploy. Retain the first authorized build-host preflight receipt with the bound commit and observed outcome.

## Objective

Refuse an oversized committed candidate before allocating compiler time using the existing file-size rule.

## Decision sources

Resolve candidate and required policy base once, and pass those exact inputs to `tools/check_file_size.py::main` using `--head` and `FILESIZE_REQUIRE_BASE`. The current default is 1,000 lines; build the fixture at current policy limit plus two instead of reusing the historical 800-line symptom. Retain lane doc headroom and baseline ratchet behavior (`tools/preflight.py::_main`, `tools/check_file_size.py::main`).

## State and ownership

Call the cheap committed-tree checker before Rust placement, target trim, policy executable build or lease. Report the checker result with candidate, base and gate name and terminate red for rule failure or an unreadable input. Record the result once and carry it forward to the existing policy summary. No compiler resource is acquired on refusal (`tools/preflight.py::_main`, `build_policy`).

## Call paths

Enter at `tools/preflight.py::main`, after argument and repository resolution and before the first host-build call of `_main`. Local and lane preflight share the same committed-tree check. Use the resolved candidate for this check even if the working copy of the measured path differs.

## Reuse

Review r1 MED-2. Treat the five overlapping preflight scopes as one writer batch under `rust/plangraph-cli/src/feeder/selection.rs::pick_batch`. At the pinned base `tools/preflight.py` is 798 lines. The respective net-growth caps for lock admission, lease admission, exact proof, compile baseline and early size checking are 40, 35, 35, 45 and 20 lines. The sum permits 973 final lines against the 1,000-line default in `tools/check_file_size.py::main`. Before compiler admission, measure the combined committed file and each helper with `FILESIZE_REQUIRE_BASE=<base> python3 tools/check_file_size.py --head <candidate>` using the resolved commit IDs. Keep the helper bodies in the listed write paths. Land the shared reservation first within the batch so lock admission and baseline replay can reuse it. If the work must run in separate batches, finish the exact-proof reservation slice before either caller and keep the same combined caps. If the measured change cannot meet a cap, split and review the proposed extraction before continuing implementation.

Call `tools/check_file_size.py::main` through its existing command with the committed-tree option. Keep its existing exemptions, config and ratchet. Consume the checker result in the existing summary of `tools/preflight.py::_main`; remove the duplicate late invocation. Keep this move and its result plumbing in `tools/preflight.py` within the 20-net-line cap.

## Tests

Place every case below in `rust/plangraph-cli/tests/preflight_file_size_admission.rs`. Use `rust/test_support/python.rs::command` to run the actual preflight CLI in a disposable fixture, with fixture-controlled subprocesses.

Add `oversize_commit_refuses_before_build_placement` via the real preflight CLI. Using a temporary Git history and a real copy of the checker, commit a tracked text fixture two lines over the limit and make the same worktree file short. Set a recording host-build probe and compiler. Assert the size refusal is based on the committed file, both probes have zero calls, and no allowlist changes occur. Commit a scoped correction and verify it passes this gate and reaches the probe exactly once. The base goes through Cargo placement and policy-build setup first (`tools/preflight.py::_main`).

## Non-goals

Keep the checked-in exemptions and configured size ceiling unchanged. Scope this ordering change to the preflight production path named by the lesson (`tools/preflight.py::_main`).

## Acceptance

Review r1 MED-1. Budget 16,000 routing tokens using the 25,000-token `LE-WORKTREE-DISK-TEST-ASSERTS-AN-EXACT-BYTE-SIZE.card.yaml` estimate for a disk-sensitive check and fixture. This slice has a single call-order change, an existing committed-tree checker and one local Git fixture. This is a planning estimate.

Run `cargo test --locked --manifest-path rust/Cargo.toml -p plangraph-cli --test preflight_file_size_admission` on a work host. The named regression cases must fail on the pinned base and pass on the implementation head.
