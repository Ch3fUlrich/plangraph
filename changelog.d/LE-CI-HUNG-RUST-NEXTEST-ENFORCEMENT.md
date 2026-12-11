Ordinary and lane preflight run affected Rust cases with the workspace nextest deadlines, report named `HUNG` cases, and require a reason for timeout overrides. Ordinary preflight still checks Rust doctests with Cargo.

Keep the nextest binary and test names when CI Watch routes a timed-out Rust test to Keeper.

Reuse the archived pg-spawnd executable in hosted Rust test shards to avoid recompiling it inside tests with per-test deadlines.
