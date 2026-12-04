Reviewer reliability fix round: the full host-suite stamp takes its required suites from the tracked
`configuration/full-host-suites.json` and the registry from the environment, and `land-train require-full-stamp`
reads it; review archives require the base to be an ancestor of the head; bundle admission verifies the bundle
against the worker object store and a controller-observed origin; cargo test guards cover `+toolchain`, pre-verb
flags and each package; the watchdog review digest is bounded to 10 s and runs after the status write.
