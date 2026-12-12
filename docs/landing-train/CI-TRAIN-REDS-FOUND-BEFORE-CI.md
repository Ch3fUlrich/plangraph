# Joined preflight

The landing timer and driver advertise the verified train branch, then use
the build-host registry to run a joined check before opening its CI pull
request. The worker fetches the advertised ref and checks the frozen head
in a scratch checkout. The check has a ten-minute budget and runs the
fixed inventory in `join-regressions.toml` along with the affected checks.
The inventory exercises the Rust and Temporal setup fixtures and cross-checks
the Windows worker and spawner targets and the jail’s unsupported-platform
build. The selected build host needs the pinned Rust toolchain's
`x86_64-pc-windows-gnu` target and a Windows GNU cross compiler.
Failures name the candidate and its parts. The preflight uses changed paths
reported on either output stream to identify a matching part.

The joined check replays named failures from the ten newest red train PRs
recorded by CI Watch before starting the fixed inventory or affected checks.
It also retains cases observed in at least two distinct train PRs. Retries of
one PR count once. Replay uses exact pytest node IDs and Cargo test names
when the CI log identifies the test binary. Alpha uses the same joined check
and compares the named failures before and after intake.
