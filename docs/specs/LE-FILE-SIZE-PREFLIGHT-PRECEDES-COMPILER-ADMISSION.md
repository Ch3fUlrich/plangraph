# LE-FILE-SIZE-PREFLIGHT-PRECEDES-COMPILER-ADMISSION

- plan_source. Controller item `plangraph:LE-FILE-SIZE-PREFLIGHT-PRECEDES-COMPILER-ADMISSION`, C71, batches B6 and B40.
- base commit. 34510e88476fddb3ad4bd8837b6bd8a774a6257f
- card SHA-256. 126a74dcb55afc00969e9bc00017a4dc57a6ce54ac6141b213402ea3c2e1a091
- tree SHA-256. c3eef309e6cb6cdb076894e6a184e8e13fadd99baf59f4bf4a7452c37a691989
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

Call `tools/check_file_size.py::main` through its existing command with the committed-tree option. Keep its existing exemptions, config and ratchet. Consume the checker result in the existing summary of `tools/preflight.py::_main`; remove the duplicate late invocation.

## Tests

Add `oversize_commit_refuses_before_build_placement` via the real preflight CLI. Using a temporary Git history and a real copy of the checker, commit a tracked text fixture two lines over the limit and make the same worktree file short. Set a recording host-build probe and compiler. Assert the size refusal is based on the committed file, both probes have zero calls, and no allowlist changes occur. Commit a scoped correction and verify it passes this gate and reaches the probe exactly once. The base goes through Cargo placement and policy-build setup first (`tools/preflight.py::_main`).

## Non-goals

Keep the checked-in exemptions and configured size ceiling unchanged. Scope this ordering change to the preflight production path named by the lesson (`tools/preflight.py::_main`).

## Acceptance

Run `cargo test --manifest-path rust/Cargo.toml -p plangraph-cli --test preflight_file_size_admission` on a work host. The named regression cases must fail on the pinned base and pass on the implementation head.
