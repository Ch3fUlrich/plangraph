//! Let a cleared-environment Python child find the pg-spawnd under test.
use std::{path::PathBuf, process::Command};

/// The pg-spawnd binary under test: nextest exposes it at run time (an archive run
/// has no compile-time path), plain `cargo test` bakes it in at compile time.
pub fn spawnd_binary() -> PathBuf {
    std::env::var_os("NEXTEST_BIN_EXE_pg-spawnd")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_pg-spawnd")))
}

/// Production resolves the installed pg-spawnd beside pg-jail; `build_target_binary`
/// honours the same pairing when `CARGO_MANIFEST_DIR` and `PG_JAIL_BIN` are set.
pub fn expose_spawnd(command: &mut Command) -> &mut Command {
    let spawnd = spawnd_binary();
    command
        .env("CARGO_MANIFEST_DIR", env!("CARGO_MANIFEST_DIR"))
        .env("PG_JAIL_BIN", spawnd.with_file_name("pg-jail"))
}
