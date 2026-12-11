Ordinary preflight runs affected Rust cases with the workspace nextest deadlines, reports named `HUNG` cases, and requires a reason for timeout overrides; it still checks Rust doctests with Cargo. Lane preflight only formats and lints Rust: its tests run on a build host or in CI.

Keep the nextest binary and test names when CI Watch routes a timed-out Rust test to Keeper.

Reuse the archived pg-spawnd executable in hosted Rust test shards to avoid recompiling it inside tests with per-test deadlines.
