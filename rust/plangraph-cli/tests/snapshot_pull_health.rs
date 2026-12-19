#![cfg(unix)]

#[path = "../../test_support/python.rs"]
mod test_python;

use std::fs;
use std::process::Command;
use std::time::{Duration, SystemTime};

/// A clean sshd environment reaches serving config validation through the generated command.
#[test]
fn pinned_serve_command_imports_in_a_clean_environment() {
    let root = fs::canonicalize(std::env::current_dir().unwrap().join("../..")).unwrap();
    let sandbox = tempfile::tempdir().unwrap();
    let path = sandbox.path();
    let generated = test_python::command()
        .args([
            "-m",
            "plangraph.keeper.snapshot_serve_path",
            "print",
            "--checkout",
        ])
        .arg(&root)
        .arg("--pinned")
        .arg(&root)
        .arg("--config")
        .arg(path.join("missing.json"))
        .output()
        .unwrap();
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    let generated = String::from_utf8(generated.stdout).unwrap();
    let option = generated
        .trim()
        .strip_prefix("command=")
        .expect("forced command option");
    let command: String = serde_json::from_str(option).expect("quoted forced command");
    let result = Command::new("/bin/sh")
        .env_clear()
        .current_dir(path)
        .args(["-c", &command])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.is_empty());
    assert_eq!(
        String::from_utf8(result.stderr).unwrap().trim(),
        "snapshot_serve: ConfigError: not served"
    );
}

/// The last installed copy ages when the pulls fail.
#[test]
fn snapshot_health_alerts_only_after_the_last_install_ages() {
    let sandbox = tempfile::tempdir().unwrap();
    let config = sandbox.path().join("reader.json");
    let snapshot = sandbox.path().join("snapshot.json");
    fs::write(&config, r#"{"snapshot":"snapshot.json"}"#).unwrap();
    fs::write(
        &snapshot,
        r#"{"generated":"2001-01-01T00:00:00Z","head_seq":11}"#,
    )
    .unwrap();
    let check = || {
        Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .arg("snapshot-health")
            .arg(&config)
            .output()
            .unwrap()
    };
    let fresh = check();
    assert!(fresh.status.success());
    assert!(fresh.stderr.is_empty());

    fs::File::open(&snapshot)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(3600)))
        .unwrap();
    let result = check();
    assert_eq!(result.status.code(), Some(1));
    let line = String::from_utf8(result.stderr).unwrap();
    assert!(line.contains("stale"), "{line}");
    assert!(line.contains("limit_seconds=1800"), "{line}");
}
