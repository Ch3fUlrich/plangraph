# Small edits and tests

Read when you make an unblocking edit yourself or run a read-only audit.

## Contents

- Tests

## Tests

- Run only the tests connected to the change: `python3 tools/affected_tests.py --base origin/main
  --run` (reverse-import picker) and `cargo test -p <crate> <filter>` for the changed crates and
  their dependents. Never the whole suite; the full suite runs once, at the merge.
- cargo may sit in `~/.cargo/bin` outside PATH; export it before Rust work. A tool that reports
  `CARGO FAIL: cargo is required` is that, not a test failure.
- A failure on a host-dependent test: run it on `origin/main` first before blaming the change.
- A hang fails by name after the per-test timeout; a test that fails then passes on rerun is
  FLAKY, not red; quarantine it in `tests/quarantine.json` with an owner.
