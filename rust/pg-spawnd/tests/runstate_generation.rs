//! Exercise the installed owner view through the dispatcher entry points.
#![cfg(unix)]

#[cfg(unix)]
mod common;
#[path = "common/installed_mcp.rs"]
mod installed_mcp;
#[path = "runstate_generation/release.rs"]
mod release;
#[path = "runstate_generation/replay.rs"]
mod replay;
#[path = "../../test_support/python.rs"]
mod test_python;

use pg_worker_core::executable_test_support::write_executable;
use release::install_release;
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
};

/// The rollout probe must work with no installed state or service.
#[test]
fn owner_release_layout_before_b16() {
    let home = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .arg("--version")
        .env_clear()
        .env("HOME", home.path())
        .current_dir(home.path())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        concat!("pg-spawnd ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
    );
    install_release(home.path());
}

/// Exercise public host-sync entry points in a process with disposable configuration.
#[test]
fn fixture_host_sync_command() {
    let Some(mode) = std::env::var_os("FIXTURE_HOST_SYNC_MODE") else {
        return;
    };
    let mut args = vec![mode, std::env::var_os("FIXTURE_RELEASE_REPO").unwrap()];
    if let Some(head) = std::env::var_os("FIXTURE_RELEASE_HEAD") {
        args.push(head);
    }
    std::process::exit(plangraph_cli::host_sync::run_cli(&args));
}

/// Publish a fixture row using the same journal path as a run owner.
fn publish(state: &Path, record: &Value) {
    let id = record["run_id"].as_str().unwrap();
    let path = state.join("runs").join(id).join("record.json");
    pg_worker_core::run::lifecycle::publish(state, &path, record).unwrap();
}

/// Bind a fixture owner at the SSH boundary of the real journal transport.
fn install_owner_ssh<'a>(home: &Path, bin: &Path, hosts: impl IntoIterator<Item = &'a str>) {
    let config = home.join(".config/plangraph");
    fs::create_dir_all(&config).unwrap();
    let hosts: Vec<_> = hosts
        .into_iter()
        .map(|name| json!({"name":name,"target":"fixture"}))
        .collect();
    fs::write(
        config.join("ps-hosts.json"),
        json!({"hosts":hosts}).to_string(),
    )
    .unwrap();
    write_executable(
        bin.join("ssh"),
        r#"#!/bin/sh
set -eu
test "$6" = fixture
case "$7" in
    'pg-spawnd runs --changed-since '*)
        PLANGRAPH_SPAWN_STATE="$FIXTURE_OWNER_STATE" exec pg-spawnd runs --changed-since "${7##* }"
        ;;
    *) exit 1 ;;
esac
"#,
    );
}

/// Read owner-backed metadata for an unplaced research run.
#[test]
fn owner_cardless_projection() {
    let root = tempfile::tempdir().unwrap();
    let bin = install_release(root.path());
    install_owner_ssh(root.path(), &bin, ["owner-fixture"]);
    let state = root.path().join("state");
    let publisher = root.path().join("owner");
    let run = json!({"run_id":"run-cardless","host":"owner-fixture","role":"research",
        "overflow_remote":true,"status":"running","started":1});
    publish(&state, &run);
    publish(
        &publisher,
        &json!({"run_id":"run-cardless","host":"owner-fixture",
        "role":"research","status":"failed","started":1,"ended":36,"exit_code":7}),
    );
    let python = test_python::command();
    let python_path = python
        .get_envs()
        .find_map(|(name, value)| (name == "PYTHONPATH").then_some(value).flatten())
        .unwrap();
    let path =
        std::env::join_paths([bin.as_path(), Path::new("/usr/bin"), Path::new("/bin")]).unwrap();
    let invoke = |args: &[&str]| {
        Command::new(bin.join("plangraph-spawn"))
            .env_clear()
            .env("PATH", &path)
            .env("HOME", root.path())
            .env("PG_SPAWND_PYTHON", python.get_program())
            .env("PYTHONPATH", python_path)
            .env("FIXTURE_OWNER_STATE", &publisher)
            .env("PLANGRAPH_SPAWN_STATE", &state)
            .args(args)
            .output()
            .unwrap()
    };
    let output = invoke(&["status", "run-cardless"]);
    assert_eq!(output.status.code(), Some(7), "{output:?}");
    let row: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(row["status"], "failed");
    assert_eq!(row["ended"], 36);
    let output = invoke(&["wait", "run-cardless", "--timeout", "2"]);
    assert_eq!(output.status.code(), Some(7), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        row
    );
    let output = invoke(&["result", "run-cardless", "--verbose"]);
    assert_eq!(output.status.code(), Some(7), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        row
    );
    let output = invoke(&["ps"]);
    assert!(output.status.success(), "{output:?}");
    let rows: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(rows["runs"], json!([]));
}

/// Reconcile reused identities while retaining live supervisors, children and survivors.
#[cfg(target_os = "linux")]
#[test]
fn owner_orphan_identity() {
    let root = common::TempDir::new();
    let mut live = common::ChildGuard {
        child: Command::new("sleep").arg("60").spawn().unwrap(),
    };
    let pid = live.child.id();
    let start = pg_worker_core::run::group_unix::proc_start_time(Path::new("/proc"), pid).unwrap();
    for (id, child, supervisor_start, kind, survivors) in [
        (
            "run-reused",
            Some(start + 1),
            start + 1,
            "legacy",
            json!([]),
        ),
        ("run-live", None, start, "native-codex", json!([])),
        ("run-livechild", Some(start), start + 1, "legacy", json!([])),
        (
            "run-survivor",
            Some(start + 1),
            start + 1,
            "legacy",
            json!([{"pid":pid}]),
        ),
    ] {
        publish(
            root.path(),
            &json!({"run_id":id,"status":"running","started":1,"run_kind":kind,
            "role":"implement","host":"owner-fixture",
            "pid":child.map(|_| pid),"pid_start":child,"supervisor_pid":pid,
            "supervisor_pid_start":supervisor_start,"exit_code":0,"survivors":survivors}),
        );
    }
    // A missing external roster must not stop local supervisor recovery or the listener.
    publish(
        root.path(),
        &json!({
            "run_id": "run-external", "status":"running", "run_kind":"fleet-session", "started":1,
            "external_owner":{"pid":pid,"start":start},
        }),
    );
    let socket = root.path().join("owner.sock");
    let serve = || {
        let daemon = common::ChildGuard {
            child: Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
                .args(["serve", "--no-scope", "--socket"])
                .arg(&socket)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", root.path())
                .env("PLANGRAPH_SPAWN_STATE", root.path())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        };
        drop(common::wait_connect(
            &socket,
            std::time::Duration::from_secs(5),
        ));
        daemon
    };
    drop(serve());
    let _restarted = serve();
    let read = |id: &str| -> Value {
        serde_json::from_slice(
            &fs::read(root.path().join("runs").join(id).join("record.json")).unwrap(),
        )
        .unwrap()
    };
    assert_eq!(read("run-reused")["status"], "completed");
    let running = read("run-live");
    assert_eq!(running["status"], "running");
    assert_eq!(running["supervisor_pid_start"], start);
    assert_eq!(read("run-livechild")["status"], "running");
    assert_eq!(read("run-survivor")["status"], "running");
    assert_eq!(read("run-external")["status"], "running");
    let output = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .args(["ps", "--active", "--local"])
        .env("PLANGRAPH_SPAWN_STATE", root.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let rows: Value = serde_json::from_slice(&output.stdout).unwrap();
    let active = rows["runs"].as_array().unwrap();
    assert_eq!(active.len(), 4);
    assert!(active.iter().all(|row| row["status"] == "running"));
    let prompt = root.path().join("prompt");
    fs::write(&prompt, "fixture resume").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .args(["resume", "run-live", "--prompt-file"])
        .arg(prompt)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.path())
        .env("PLANGRAPH_SPAWN_STATE", root.path())
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("native writer has no safely ended run to resume"),
        "{output:?}"
    );
    assert_eq!(read("run-live"), running);
    assert!(live.child.try_wait().unwrap().is_none());
}
