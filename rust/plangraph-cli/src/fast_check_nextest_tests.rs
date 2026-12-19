use super::*;
use serde_json::json;
use std::{fs, io::Write};

/// Nextest must list a test case for every declared harness-free integration target.
#[test]
fn fast_checks_refuse_unsupported_harness_during_nextest_list() {
    let fixture = tempfile::tempdir().unwrap();
    let rust = fixture.path().join("rust");
    fs::create_dir_all(rust.join("demo/tests")).unwrap();
    fs::write(rust.join("demo/tests/custom.rs"), "").unwrap();
    fs::write(rust.join("Cargo.toml"), "[workspace]\nmembers = ['demo']\n").unwrap();
    fs::write(
        rust.join("demo/Cargo.toml"),
        "[package]\nname = 'demo'\n[[test]]\nname = 'custom'\nharness = false\n",
    )
    .unwrap();
    let validate_inventory = |value: serde_json::Value| {
        let mut file = tempfile::tempfile().unwrap();
        write!(file, "{value}").unwrap();
        validate(fixture.path(), file, OsStr::new(env!("CARGO")), None)
    };
    let mut inventory = json!({"rust-suites":{"demo::custom":{"testcases":{}}}});
    assert!(validate_inventory(inventory.clone())
        .unwrap_err()
        .contains("demo::custom"));
    inventory["rust-suites"]["demo::custom"]["testcases"]["fixture"] = json!({"ignored":false});
    assert!(validate_inventory(inventory).is_ok());
    let workflow = [".github/workflows/new.yml".to_owned()];
    let foreign = tempfile::tempdir().unwrap();
    assert!(step_for(foreign.path(), "", &workflow).is_none());
    assert!(step_for(foreign.path(), "rust=true", &workflow).is_none());
    assert!(step_for(fixture.path(), "", &workflow).is_some());
    assert!(step_for(fixture.path(), "rust=true\n", &[]).is_some());
    assert!(step_for(fixture.path(), "rust=false\n", &["docs/guide.md".into()]).is_none());
}

/// Resolve Cargo member patterns and honor excluded packages.
#[test]
fn fast_checks_list_custom_harnesses_in_glob_members() {
    let fixture = tempfile::tempdir().unwrap();
    let rust = fixture.path().join("rust");
    for package in ["demo", "excluded"] {
        fs::create_dir_all(rust.join(format!("crates/{package}/tests"))).unwrap();
        fs::write(rust.join(format!("crates/{package}/tests/custom.rs")), "").unwrap();
        fs::write(
            rust.join(format!("crates/{package}/Cargo.toml")),
            format!("[package]\nname = '{package}'\n[[test]]\nname = 'custom'\nharness = false\n"),
        )
        .unwrap();
    }
    fs::write(
        rust.join("Cargo.toml"),
        "[workspace]\nmembers = ['crates/*']\nexclude = ['crates/excluded']\n",
    )
    .unwrap();
    let mut inventory = tempfile::tempfile().unwrap();
    write!(
        inventory,
        "{}",
        json!({"rust-suites":{"demo::custom":{"testcases":{"case":{}}}}})
    )
    .unwrap();
    validate(fixture.path(), inventory, OsStr::new(env!("CARGO")), None).unwrap();
}

/// The Linux-only parity exemption does not cover other harnesses or the Linux build.
#[test]
fn fleet_launch_parity_is_only_required_on_linux() {
    for os in ["windows", "macos"] {
        assert!(!harness_runs_on_host(
            "pg-spawnd",
            "fleet_launch_parity",
            os
        ));
        assert!(harness_runs_on_host("pg-spawnd", "other_harness", os));
        assert!(harness_runs_on_host("other", "fleet_launch_parity", os));
    }
    assert!(harness_runs_on_host(
        "pg-spawnd",
        "fleet_launch_parity",
        "linux"
    ));
}

/// Metadata uses the same executable search path that produced nextest's inventory.
#[cfg(unix)]
#[test]
fn nextest_validation_uses_the_prepared_cargo_path() {
    let fixture = tempfile::tempdir().unwrap();
    let rust = fixture.path().join("rust");
    fs::create_dir(&rust).unwrap();
    let tools = tempfile::tempdir().unwrap();
    pg_worker_core::executable_test_support::write_script(
        tools.path(),
        "fixture-cargo",
        "#!/bin/sh\n[ \"$1\" = metadata ] || exit 2\nprintf '%s\\n' '{\"packages\":[]}'\n",
    );
    let mut inventory = tempfile::tempfile().unwrap();
    write!(inventory, "{{\"rust-suites\":{{}}}}").unwrap();
    validate(
        fixture.path(),
        inventory,
        OsStr::new("fixture-cargo"),
        Some(tools.path().as_os_str()),
    )
    .unwrap();
}
