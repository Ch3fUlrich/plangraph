//! Fleet boot recovery configuration through the spawner CLI.
#![cfg(target_os = "linux")]

use std::{fs, process::Command};

/// Missing fleet ops is diagnosed before boot recovery tries to read the role roster.
#[test]
fn boot_resume_reports_missing_ops_and_accepts_an_explicit_roles_file() {
    let fixture = tempfile::tempdir().unwrap();
    let ops = fixture.path().join("missing-ops");
    let state = fixture.path().join("state");
    let mut command = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"));
    command
        .env_clear()
        .env("HOME", fixture.path())
        .env("PLANGRAPH_FLEET_OPS", &ops)
        .env("ROUTING_STATE_DIR", &state)
        .args(["session-lifecycle", "boot-resume"]);

    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("fleet ops directory"), "{stderr}");
    assert!(stderr.contains(ops.to_str().unwrap()), "{stderr}");
    assert!(stderr.contains("PLANGRAPH_FLEET_OPS"), "{stderr}");
    let alert = fs::read_to_string(state.join("inbox/L0.md")).unwrap();
    assert_eq!(alert.lines().count(), 1, "{alert}");
    assert!(alert.contains("fleet ops directory"), "{alert}");

    let roles = fixture.path().join("required-roles.json");
    fs::write(&roles, "[]").unwrap();
    let output = command
        .env("ROUTING_REQUIRED_ROLES", &roles)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    fs::create_dir(&ops).unwrap();
    fs::rename(&roles, ops.join("required-roles.json")).unwrap();
    let output = command
        .env_remove("ROUTING_REQUIRED_ROLES")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}
