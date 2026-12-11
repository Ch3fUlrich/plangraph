//! Controller discovery of the installed fleet ops directory.
#![cfg(target_os = "linux")]

use std::{fs, process::Command};

/// Host sync links controller ops beside the installed launcher and checks later invocations.
#[test]
fn host_sync_installs_and_checks_controller_ops() {
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("install/bin");
    let data = root.path().join("data");
    let ops = data.join("router/ops");
    let tools = data.join("router/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&ops).unwrap();
    fs::create_dir_all(&tools).unwrap();
    fs::write(ops.join("required-roles.json"), "[]").unwrap();
    for name in ["handoff-check", "resume-digest", "fleet-name"] {
        pg_worker_core::executable_test_support::write_executable(
            &tools.join(name),
            "#!/bin/sh\nexit 0\n",
        );
    }
    let sync = || {
        Command::new(env!("CARGO_BIN_EXE_host-sync"))
            .env_clear()
            .env("HOME", root.path())
            .env("PATH", &tools)
            .arg("--data-dir")
            .arg(&data)
            .arg("--bin-dir")
            .arg(&bin)
            .output()
            .unwrap()
    };
    let installed = bin.with_file_name("ops");
    let first = sync();
    assert!(first.status.success(), "{first:?}");
    assert_eq!(fs::read_link(&installed).unwrap(), ops);
    let second = sync();
    assert!(second.status.success(), "{second:?}");
    assert!(String::from_utf8_lossy(&second.stdout).contains("OK fleet ops"));

    fs::remove_file(&installed).unwrap();
    fs::create_dir(&installed).unwrap();
    let sentinel = installed.join("keep");
    fs::write(&sentinel, "keep").unwrap();
    let conflict = sync();
    assert!(!conflict.status.success(), "{conflict:?}");
    assert!(String::from_utf8_lossy(&conflict.stdout).contains("FAIL fleet ops"));
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "keep");
}
