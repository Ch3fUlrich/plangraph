//! The real binary: the scan is off by default and needs no transport while off;
//! enabling it without a configured transport fails closed.
use std::process::Command;

fn og(args: &[&str], state: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_og-memory"))
        .env_remove("OG_MEMORY_BASE_URL")
        .env_remove("OG_MEMORY_TOKEN_FILE")
        .arg(args[0])
        .args(["--state", state.to_str().unwrap()])
        .args(&args[1..])
        .output()
        .unwrap()
}

#[test]
fn scan_is_off_by_default_and_fails_closed_once_enabled_without_transport() {
    let state = std::env::temp_dir().join(format!("og-scan-bin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&state);
    let off = og(&["sync", "--actor", "scanner@test"], &state);
    assert_eq!(off.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&off.stdout), "SyncDisabled\n");
    assert!(!state.join("checkpoint.json").exists());
    let on = og(&["sync-enable"], &state);
    assert_eq!(String::from_utf8_lossy(&on.stdout), "SyncEnabled\n");
    let refused = og(&["sync", "--actor", "scanner@test"], &state);
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr).trim(),
        "HttpUnconfigured"
    );
    let disabled = og(&["sync-disable"], &state);
    assert_eq!(String::from_utf8_lossy(&disabled.stdout), "SyncDisabled\n");
    std::fs::remove_dir_all(&state).unwrap();
}
