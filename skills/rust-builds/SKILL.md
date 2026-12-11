---
name: rust-builds
description: Build and test Rust fast in this repository. Use when you are about to run cargo build, check, clippy or test, when a build is slow or rebuilds everything, or when you think of setting CARGO_TARGET_DIR, CARGO_INCREMENTAL or a job count yourself.
---

You build Rust here with the settings the repository configures. They make an edit rebuild
only what it changed; your own settings throw that away.

## Rules

1. Run `cargo check -p <crate>` first. It costs about a fifth of a test build and finds
   most mistakes. Run `cargo fmt` and clippy for the crate you changed the same way.
2. Name one package: `-p <crate>`, never `--workspace`. Test only what you changed:
   `cargo test -p <crate> --test <file>` or `-- <test name>`; the full suite is the
   pipeline's job.
3. Run one build at a time. Cargo already uses every job it was given; a second build
   in parallel makes both slower and starves the host's other runs.
4. Never set `CARGO_TARGET_DIR`, `--target-dir`, `CARGO_INCREMENTAL` or
   `CARGO_BUILD_JOBS`, never `cargo clean`, never delete the target. Your run's target (one per native writer run, seeded with
   compiled dependencies from an idle slot, removed when the run completes) holds
   incremental state from your earlier builds; a path of your own
   starts cold (two minutes, several GB).
5. Do not edit a build path to set cargo settings. `rust/worker-core/src/rust_build.rs` is the
   one builder; a test (`no_build_path_hard_codes_cargo_settings`) fails on a second one.

## What the configuration does

`configuration/rust_build.toml` sets, for every host: incremental compilation on (an edit of
one library crate rebuilds that crate and its dependents, 10 to 15 seconds instead of a
minute), jobs per build = the host's threads divided by its running builds, at least
`min_jobs`, and no compiler cache (`sccache = false`: it skips incremental crates). A host
overrides single keys in its host profile `[rust_build]` or in
`~/.config/plangraph/rust-build.env`. CI builds without incremental whatever these say.
`plangraph setup apply` writes the host file; `plangraph doctor site` prints `RUST-BUILD` rows
when a host drifts from it.

## See a miss

- A one-line edit that rebuilds many crates: run it again with
  `CARGO_LOG=cargo::core::compiler::fingerprint=info cargo check -p <crate> 2>&1 | grep -i dirty`
  and read which crate is dirty and why (a changed mtime, a different path or an environment value).
- A build that is cold every time: print `echo $CARGO_TARGET_DIR` and compare it between two
  runs; a changing path is the cause. Report it, do not work around it.
- `cargo build --timings` shows which crate holds the time.
- A host whose `CARGO_INCREMENTAL` is 0 outside CI: report it; `doctor site` names it.
