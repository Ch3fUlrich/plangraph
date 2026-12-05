#![cfg(target_os = "linux")]
#[path = "common/binary.rs"]
mod binary;

use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn command(binary: &Path, work: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .current_dir(work)
        .env_clear()
        .env("HOME", work)
        .env("PATH", "/usr/bin:/bin")
        .env("FLEET_LOCAL_HOST", "fixture-host");
    command
}

fn refusal(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice::<Option<String>>(&output.stdout)
        .unwrap()
        .unwrap_or_default()
}

#[test]
fn named_host_policy_configured_errors_fail_closed() {
    let work = tempfile::tempdir().unwrap();
    let ops = work.path().join("ops");
    fs::create_dir(&ops).unwrap();
    let policy = ops.join("fleet-launch-policy.json");
    let base = || {
        let mut command = command(Path::new(binary::spawnd()), work.path());
        command
            .env("PLANGRAPH_FLEET_OPS", &ops)
            .args(["host", "check-spawn-host", "fixture-host"]);
        command
    };
    assert_eq!(refusal(base().output().unwrap()), "");
    assert!(
        !refusal(base().env("FLEET_HOST_POLICY", &policy).output().unwrap()).is_empty(),
        "a missing explicitly selected policy is not placement off"
    );
    for context in ["default", "explicit"] {
        let selected = || {
            let mut command = base();
            if context == "explicit" {
                command.env("FLEET_HOST_POLICY", &policy);
            }
            command
        };
        for malformed in [
            "{",
            "null",
            r#"{"hosts":null}"#,
            r#"{"hosts":{}}"#,
            r#"{"hosts":[{},{"name":"fixture-host"}]}"#,
            r#"{"hosts":[{"name":" "}]}"#,
        ] {
            fs::write(&policy, malformed).unwrap();
            assert!(
                !refusal(selected().output().unwrap()).is_empty(),
                "{context}: {malformed}"
            );
        }
        fs::remove_file(&policy).unwrap();
        fs::create_dir(&policy).unwrap();
        assert!(
            !refusal(selected().output().unwrap()).is_empty(),
            "{context}: directory instead of readable policy"
        );
        fs::remove_dir(&policy).unwrap();
    }
    for key in ["FLEET_HOST_POLICY", "PLANGRAPH_FLEET_OPS", "ROUTER_HOME"] {
        let mut cli = base();
        if key == "ROUTER_HOME" {
            cli.env_remove("PLANGRAPH_FLEET_OPS");
        }
        assert!(
            !refusal(cli.env(key, "").output().unwrap()).is_empty(),
            "{key}"
        );
    }
    for off in [r#"{}"#, r#"{"hosts":[]}"#] {
        fs::write(&policy, off).unwrap();
        assert_eq!(refusal(base().output().unwrap()), "");
    }
}

#[test]
fn installed_host_policy_copy_is_read_without_fleet_ops() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let config = root.join(".config/plangraph");
    fs::create_dir_all(&config).unwrap();
    let policy = config.join("fleet-launch-policy.json");
    let check = || {
        let mut cli = command(Path::new(binary::spawnd()), root);
        cli.args(["host", "check-spawn-host", "fixture-host"]);
        cli
    };
    fs::write(&policy, r#"{"hosts":[]}"#).unwrap();
    assert_eq!(refusal(check().output().unwrap()), "");
    fs::write(
        &policy,
        r#"{"hosts":[{"name":"fixture-host","memory_floor_gib":0}]}"#,
    )
    .unwrap();
    assert!(refusal(check().output().unwrap()).contains("placement is on"));
    // Without HOME the copy is where host-sync writes it: under USERPROFILE.
    let mut profile = check();
    profile.env_remove("HOME").env("USERPROFILE", root);
    assert!(refusal(profile.output().unwrap()).contains("placement is on"));
    fs::remove_file(&policy).unwrap();
    let missing = refusal(check().output().unwrap());
    assert!(
        missing.contains("host-sync --install-host-policy"),
        "the setup repair is named: {missing}"
    );
}

#[test]
fn named_host_policy_install_location_and_session() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let bin = root.join("install/bin");
    fs::create_dir_all(&bin).unwrap();
    let installed = bin.join("pg-spawnd");
    pg_worker_core::executable_test_support::write_executable(
        &installed,
        fs::read(binary::spawnd()).unwrap(),
    );
    let ops = root.join("install/ops");
    fs::create_dir(root.join("ops")).unwrap();
    fs::write(root.join("ops/fleet-launch-policy.json"), r#"{"hosts":[]}"#).unwrap();
    let check = || {
        let mut cli = command(&installed, root);
        cli.args(["host", "check-spawn-host", "fixture-host"]);
        cli
    };
    assert!(
        refusal(check().output().unwrap()).contains("fleet ops"),
        "an installed binary outside its router cannot infer placement off from caller cwd"
    );
    fs::create_dir(&ops).unwrap();
    assert_eq!(refusal(check().output().unwrap()), "");
    let policy = ops.join("fleet-launch-policy.json");
    fs::write(
        &policy,
        r#"{"hosts":[{"name":"fixture-host","memory_floor_gib":0}]}"#,
    )
    .unwrap();
    assert!(refusal(check().output().unwrap()).contains("placement is on"));
    let selected = check()
        .env("ROUTER_HOME", root.join("install"))
        .output()
        .unwrap();
    assert!(refusal(selected).contains("placement is on"));
    fs::write(root.join("prompt"), "fixture prompt\n").unwrap();
    fs::write(root.join("mcp.json"), "{}").unwrap();
    let session = || {
        let mut cli = command(&installed, root);
        cli.env("FLEET_MCP_CONFIG", root.join("mcp.json"))
            .args(["session", "writer"])
            .arg(root)
            .args(["sonnet", "high"])
            .arg(root.join("prompt"))
            .args(["--host", "fixture-host", "--dry-run"]);
        cli
    };
    let allowed = session().output().unwrap();
    assert!(
        allowed.status.success(),
        "{}",
        String::from_utf8_lossy(&allowed.stderr)
    );
    let refused = || {
        let output = session()
            .env("FLEET_HOST_POLICY", &policy)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("host policy"));
        assert!(output.stdout.is_empty());
    };
    fs::write(&policy, "{").unwrap();
    refused();
    fs::remove_file(&policy).unwrap();
    refused();
    fs::create_dir(&policy).unwrap();
    refused();
}
