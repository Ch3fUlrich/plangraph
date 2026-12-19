use super::sandbox::{Launcher, Sandbox, LOCAL};
use serde_json::json;
use std::fs;

/// A worker session yields a RAM-rich host at the CPU limit to a less busy host.
pub(super) fn check(launcher: &Launcher) {
    if !matches!(launcher, Launcher::Rust(_)) {
        return;
    }
    let sandbox = Sandbox::new(launcher);
    sandbox.hosts(json!([
        {"name": LOCAL, "memory_floor_gib": 0, "last_resort": true},
        {"name": "roomy", "ssh": "roomy", "memory_floor_gib": 2},
        {"name": "available", "ssh": "available", "memory_floor_gib": 2},
    ]));
    fs::write(
        sandbox.path("memory-roomy"),
        "MemAvailable: 40000000 kB\npg-cpu: 8 6.4\nsome avg10=10.00\n",
    )
    .unwrap();
    fs::write(
        sandbox.path("memory-available"),
        "MemAvailable: 8000000 kB\npg-cpu: 8 2.0\nsome avg10=1.00\n",
    )
    .unwrap();
    fs::write(sandbox.path("ssh.stdout"), "forwarded dry run\n").unwrap();
    let output = sandbox.launch("writer").arg("--dry-run").output().unwrap();
    sandbox.expect(&output, 0, "forwarded dry run\n", "");
    assert_eq!(sandbox.json("ssh.json")["payload"]["host"], "available");
}

/// A successful remote disk probe can disqualify the host for automatic and named placement.
pub(super) fn check_disk_admission(launcher: &Launcher) {
    let sandbox = Sandbox::new(launcher);
    sandbox.hosts(json!([
        {"name": LOCAL, "memory_floor_gib": 0, "last_resort": true},
        {"name": "tight", "ssh": "tight", "memory_floor_gib": 2, "disk_floor_gb": 8},
        {"name": "ready", "ssh": "ready", "memory_floor_gib": 2},
    ]));
    let sample = |available_kib, load| {
        format!(
        "MemAvailable: 8000000 kB\npg-cpu: 8 {load}\nsome avg10=1.00\nFilesystem 1024-blocks Used Available Capacity Mounted on\nfixturefs 20971520 1 {available_kib} 30% /fixture checkout\n"
    )
    };
    fs::write(sandbox.path("memory-tight"), sample(7 * 1024 * 1024, 0.1)).unwrap();
    fs::write(sandbox.path("memory-ready"), sample(5 * 1024 * 1024, 1.0)).unwrap();
    fs::write(sandbox.path("ssh.stdout"), "forwarded dry run\n").unwrap();

    let automatic = sandbox.launch("writer").arg("--dry-run").output().unwrap();
    assert_eq!(automatic.status.code(), Some(0), "{automatic:?}");
    assert_eq!(sandbox.json("ssh.json")["payload"]["host"], "ready");

    let explicit = sandbox
        .launch("writer")
        .args(["--host", "tight", "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(explicit.status.code(), Some(2), "{explicit:?}");
    let error = String::from_utf8(explicit.stderr).unwrap();
    assert!(
        error.contains("tight below disk floor: 7168 MB available, floor 8192 MB"),
        "{error}"
    );
}
