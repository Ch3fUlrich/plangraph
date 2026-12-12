//! `plangraph setup` puts the Rust build settings on a host; they equal the repository defaults.
use pg_worker_core::rust_build::{RustBuild, HOST_FILE};
use plangraph_cli::setup::{run_selected, Mode, MANIFEST};
use std::process::Command;

fn run(home: &std::path::Path, mode: Mode) -> i32 {
    run_selected(home, MANIFEST, mode, Some("rust-build")).0
}

#[test]
fn a_fresh_home_is_set_up_and_a_host_value_survives() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(run(home.path(), Mode::Check), 1, "a fresh home drifts");
    assert_eq!(run(home.path(), Mode::Apply), 0);
    assert_eq!(run(home.path(), Mode::Check), 0);
    let file = home.path().join(HOST_FILE);
    let text = std::fs::read_to_string(&file).unwrap();
    let settings = RustBuild::resolve(Some(&text), &|_| None);
    assert_eq!(
        settings,
        RustBuild::defaults(),
        "the manifest writes the defaults"
    );
    std::fs::write(&file, "PLANGRAPH_RUST_BUILD_MIN_JOBS=8\n").unwrap();
    assert_eq!(run(home.path(), Mode::Apply), 0);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(
        text.contains("MIN_JOBS=8"),
        "a key the host set is kept: {text}"
    );
    assert_eq!(RustBuild::resolve(Some(&text), &|_| None).min_jobs, 8);
}

#[test]
fn rust_build_env_reads_the_user_profile_when_home_is_unset() {
    let profile = tempfile::tempdir().unwrap();
    assert_eq!(run(profile.path(), Mode::Apply), 0);
    std::fs::write(
        profile.path().join(HOST_FILE),
        "PLANGRAPH_RUST_BUILD_DEBUG_INFO=line-tables-only\n",
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["rust-build", "env"])
        .env_remove("HOME")
        .env_remove(pg_worker_core::rust_build::ENV_DEBUG_INFO)
        .env("USERPROFILE", profile.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let env = String::from_utf8(output.stdout).unwrap();
    assert!(
        env.lines()
            .any(|line| line == "CARGO_PROFILE_DEV_DEBUG=line-tables-only"),
        "{env}"
    );
}
