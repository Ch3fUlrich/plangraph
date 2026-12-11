//! The watchdog's writer lookup uses the numbered session and its observed identity.
#![cfg(target_os = "linux")]

use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

const OLDER: &str = "11111111-1111-1111-1111-111111111111";
const NEWER: &str = "22222222-2222-2222-2222-222222222222";

/// Read the watchdog decision for an observed writer without starting a session.
fn lookup(root: &Path, name: &str, sid: &str, cwd: &Path) -> Value {
    let response = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .env("ROUTING_STATE_DIR", root)
        .args(["session", "watchdog-writer-spec", name, sid])
        .arg(cwd)
        .output()
        .unwrap();
    assert!(
        response.status.success(),
        "{}{}",
        String::from_utf8_lossy(&response.stdout),
        String::from_utf8_lossy(&response.stderr)
    );
    serde_json::from_slice(&response.stdout).unwrap()
}

#[test]
fn watchdog_keeps_both_writers_and_uses_each_sessions_own_recycle_spec() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    fs::create_dir_all(root.join("launch/sessions")).unwrap();
    let old_cwd = root.join("old");
    let new_cwd = root.join("new");
    let old = json!({"name":"writer", "session_name":"writer-0001", "session_id":OLDER,
        "cwd":old_cwd, "card":"old-item"});
    let new = json!({"name":"writer", "session_name":"writer-0002", "session_id":NEWER,
        "cwd":new_cwd, "card":"new-item"});
    for (file, record) in [
        ("sessions/writer-0001.json", &old),
        ("sessions/writer-0002.json", &new),
        ("writer.json", &new),
    ] {
        fs::write(root.join("launch").join(file), record.to_string()).unwrap();
    }
    for (name, id, cwd, expected) in [
        ("writer-0001", OLDER, &old_cwd, &old),
        ("writer-0002", NEWER, &new_cwd, &new),
    ] {
        let decision = lookup(root, name, id, cwd);
        assert_eq!(decision["allow_younger_replacement"], false);
        assert_eq!(decision["spec"], *expected);
    }
    for (name, id, cwd) in [
        ("writer-0001", NEWER, &old_cwd),
        ("writer-0001", OLDER, &new_cwd),
        ("writer-0003", NEWER, &new_cwd),
    ] {
        let decision = lookup(root, name, id, cwd);
        assert_eq!(decision["allow_younger_replacement"], false);
        assert_eq!(decision["spec"], Value::Null);
    }
}
