//! `plangraph setup` puts the Rust build settings on a host; they equal the repository defaults.
use pg_worker_core::rust_build::{RustBuild, HOST_FILE};
use plangraph_cli::setup::{run_selected, Mode, MANIFEST};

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
