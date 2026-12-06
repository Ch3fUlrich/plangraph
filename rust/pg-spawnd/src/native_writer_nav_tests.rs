#![cfg(unix)]
use super::build_index;
use pg_worker_core::executable_test_support::write_executable;
use serde_json::json;
use std::process::Command;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn stand_in(dir: &std::path::Path, name: &str, script: &str) -> Command {
    let program = dir.join(name).join("pg-ctx");
    std::fs::create_dir(dir.join(name)).unwrap();
    write_executable(&program, format!("#!/bin/sh\n{script}\n"));
    let mut command = Command::new(program);
    command.args(["nav-build", "--commit", COMMIT]);
    command
}

#[test]
fn the_index_entry_names_identity_and_commit_from_the_build_report() {
    let dir = tempfile::tempdir().unwrap();
    let report =
        json!({"index_identity":"f".repeat(64), "index_commit":COMMIT, "index":"/cache/x.json"});
    let command = stand_in(
        dir.path(),
        "report",
        &format!("[ \"$*\" = 'nav-build --commit {COMMIT}' ] || exit 3\necho '{report}'"),
    );
    assert_eq!(
        build_index(command, COMMIT).unwrap(),
        Some(
            json!({"index_identity":"f".repeat(64), "index_commit":COMMIT, "index":"/cache/x.json"})
        )
    );
}

#[test]
fn a_failed_or_foreign_build_is_refused_and_a_missing_builder_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let failed = stand_in(dir.path(), "failed", "echo 'cap exceeded' >&2; exit 1");
    assert!(build_index(failed, COMMIT)
        .unwrap_err()
        .contains("cap exceeded"));
    let other = json!({"index_identity":"e".repeat(64), "index_commit":"f".repeat(40)});
    let foreign = stand_in(dir.path(), "foreign", &format!("echo '{other}'"));
    assert!(build_index(foreign, COMMIT).unwrap_err().contains("not"));
    let silent = stand_in(dir.path(), "silent", "exit 0");
    assert!(build_index(silent, COMMIT)
        .unwrap_err()
        .contains("no report"));
    let missing = Command::new(dir.path().join("absent/pg-ctx"));
    assert_eq!(build_index(missing, COMMIT).unwrap(), None);
}
