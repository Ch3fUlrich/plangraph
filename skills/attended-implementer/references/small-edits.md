# Small edits, subagents and tests

Read when you make an unblocking edit yourself or run a read-only audit.

## Contents

- Subagents
- Tests

## Subagents

- One worktree per slice from the batch head:
  `git worktree add -b att/<slice> <worktrees dir>/att-<slice> <batch branch>`.
- One common brief file in your job tmp dir (rules, commit trailers, gates, env, report format)
  plus a slice brief: goal, measured problem, file pointers, done check, report of at most 10
  lines. Opus for code, Sonnet for lookups and audits. They commit, never push, never start CI.
- Give each a separate `CARGO_TARGET_DIR` and `CARGO_BUILD_JOBS=3`; a debug target is 2-15 GB.
  Delete it the moment the slice reports; keep the host above its disk floor.
- Read-only audits (keeper cleanup, stale PR checks) go to a Sonnet subagent that writes a TSV
  and returns counts; you apply the actions.
- Merge each slice into the batch when it reports, resolve conflicts, run the tests the merge
  touched, push.

## Tests

- Run only the tests connected to the change: `python3 tools/affected_tests.py --base origin/main
  --run` (reverse-import picker) and `cargo test -p <crate> <filter>` for the changed crates and
  their dependents. Never the whole suite; the full suite runs once, at the merge.
- cargo may sit in `~/.cargo/bin` outside PATH; export it before Rust work. A tool that reports
  `CARGO FAIL: cargo is required` is that, not a test failure.
- A failure on a host-dependent test: run it on `origin/main` first before blaming the change.
- A hang fails by name after the per-test timeout; a test that fails then passes on rerun is
  FLAKY, not red; quarantine it in `tests/quarantine.json` with an owner.
