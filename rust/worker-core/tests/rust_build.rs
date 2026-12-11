//! The Rust build configuration: one table, host overrides, one environment builder, and a gate
//! that no build path sets its own cargo settings.
use pg_worker_core::host_profile::HostProfile;
use pg_worker_core::rust_build::{self, RustBuild};
use std::{path::Path, process::Command};

fn none(_: &str) -> Option<String> {
    None
}

#[test]
fn defaults_build_incrementally_and_the_jobs_of_all_builds_fit_the_threads() {
    let found = RustBuild::resolve(None, &none);
    assert!(found.incremental);
    assert_eq!(found.min_jobs, 2);
    assert_eq!(found.jobs(32, 1), 32);
    assert_eq!(found.jobs(32, 8), 4);
    assert_eq!(found.jobs(32, 0), 32);
    for cores in [1, 2, 8, 32] {
        for running in 1..=2 * cores {
            let jobs = found.jobs(cores, running);
            assert!(jobs >= 1);
            assert!(
                running * jobs <= cores.max(running),
                "{running} builds x {jobs} jobs on {cores} threads"
            );
            if running * 2 <= cores {
                assert!(jobs >= 2, "the floor holds while the builds fit");
            }
        }
    }
}

#[test]
fn host_file_then_environment_then_ci_decide() {
    let file = "PLANGRAPH_RUST_BUILD_MIN_JOBS=6\nPLANGRAPH_RUST_BUILD_INCREMENTAL=false\n";
    let found = RustBuild::resolve(Some(file), &none);
    assert!((found.min_jobs, found.incremental) == (6, false));
    let env = |key: &str| (key == rust_build::ENV_INCREMENTAL).then(|| "1".to_string());
    assert!(RustBuild::resolve(Some(file), &env).incremental);
    let ci = |key: &str| match key {
        "CI" => Some("true".to_string()),
        _ => env(key),
    };
    assert!(
        !RustBuild::resolve(Some(file), &ci).incremental,
        "CI never builds incrementally"
    );
}

#[test]
fn configuration_file_is_the_embedded_default_and_refuses_unknown_keys() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configuration/rust_build.toml");
    assert_eq!(std::fs::read_to_string(path).unwrap(), rust_build::DEFAULTS);
    assert!(RustBuild::parse("[rust_build]\nincremental = true\nmin_jobs = 0\n").is_err());
    assert!(
        RustBuild::parse("[rust_build]\nincremental = true\nmin_jobs = 2\nbogus = 1\n").is_err()
    );
}

#[test]
fn builder_carries_the_values_and_keeps_what_the_caller_set() {
    let settings = RustBuild::resolve(None, &none);
    let mut command = Command::new("true");
    command
        .env("CARGO_BUILD_JOBS", "9")
        .env_remove("RUST_TEST_THREADS")
        .env_remove("CARGO_INCREMENTAL");
    settings.apply(&mut command, 5);
    let envs: std::collections::BTreeMap<_, _> = command
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.map(|v| v.to_string_lossy().into_owned()),
            )
        })
        .collect();
    assert_eq!(envs["CARGO_BUILD_JOBS"].as_deref(), Some("9"));
    assert_eq!(envs["RUST_TEST_THREADS"].as_deref(), Some("5"));
    assert_eq!(envs["CARGO_INCREMENTAL"].as_deref(), Some("1"));
}

#[test]
fn the_configured_incremental_value_beats_what_the_caller_holds() {
    let on = RustBuild::resolve(None, &none);
    let ci = RustBuild::resolve(None, &|key: &str| (key == "CI").then(|| "true".to_string()));
    for (settings, wanted) in [(on, "1"), (ci, "0")] {
        let mut command = Command::new("true");
        command.env("CARGO_INCREMENTAL", if wanted == "1" { "0" } else { "1" });
        settings.apply(&mut command, 3);
        let found = command
            .get_envs()
            .find(|(key, _)| *key == "CARGO_INCREMENTAL")
            .and_then(|(_, value)| value)
            .map(|value| value.to_string_lossy().into_owned());
        assert_eq!(found.as_deref(), Some(wanted));
    }
}

#[test]
fn host_profile_override_reaches_the_unit_environment() {
    let profile =
        HostProfile::parse("host = \"a-host\"\n[rust_build]\nmin_jobs = 8\nincremental = false\n")
            .unwrap();
    let home = tempfile::tempdir().unwrap();
    let env = profile.env(home.path().to_str().unwrap(), 0, &|_| None);
    assert_eq!(env[rust_build::ENV_MIN_JOBS], "8");
    assert_eq!(env[rust_build::ENV_INCREMENTAL], "false");
    assert!(HostProfile::parse("host = \"a-host\"\n[rust_build]\nmin_jobs = 0\n").is_err());
}

fn sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            if !matches!(name.as_str(), "target" | "tests" | "__pycache__" | ".git") {
                sources(&path, out);
            }
        } else if (name.ends_with(".rs") || name.ends_with(".py"))
            && !name.ends_with("_tests.rs")
            && name != "tests.rs"
        {
            out.push(path);
        }
    }
}

/// No build path hard-codes its own cargo settings: product sources reach `CARGO_INCREMENTAL`
/// and the job count only through the builder in `rust_build.rs`; Python callers run
/// `plangraph rust-build env`.
#[test]
fn no_build_path_hard_codes_cargo_settings() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    sources(&root.join("rust"), &mut files);
    sources(&root.join("src"), &mut files);
    sources(&root.join("tools"), &mut files);
    let mut found = Vec::new();
    for file in files {
        // The builder itself, and the fixed four-job scratch jobs of the CI runner (CI never
        // builds incrementally and the jobs run in their own container).
        if file.ends_with("worker-core/src/rust_build.rs")
            || file.ends_with("tools/dell_ci_jobs.py")
        {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        for (number, line) in text.lines().enumerate() {
            let hard = ["CARGO_INCREMENTAL", "CARGO_BUILD_JOBS"].iter().any(|key| {
                line.match_indices(key).any(|(at, _)| {
                    let rest = line[at + key.len()..].trim_start_matches(['"', '\'', ')', ']']);
                    let rest = rest.trim_start();
                    let value = rest.strip_prefix([',', '=']).map(str::trim_start);
                    !rest.starts_with("==")
                        && value.is_some_and(|v| {
                            v.trim_start_matches(['"', '\''])
                                .starts_with(|c: char| c.is_ascii_digit())
                        })
                })
            });
            if hard {
                found.push(format!(
                    "{}:{}",
                    file.strip_prefix(&root).unwrap().display(),
                    number + 1
                ));
            }
        }
    }
    assert!(found.is_empty(), "hard-coded cargo settings: {found:?}");
}
