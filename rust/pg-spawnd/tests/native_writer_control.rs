//! Native writer fleet listing and owner-local process control.
#![cfg(unix)]
mod common;
#[path = "../../test_support/python.rs"]
mod test_python;
use common::{ChildGuard, TempDir};
use serde_json::{json, Value};
use std::{
    fs,
    process::{Command, Stdio},
};

/// The owner-local CLI must wait for both the writer and its child before reporting cancellation.
#[cfg(target_os = "linux")]
#[test]
fn native_cancel_waits_for_the_recorded_process_tree() {
    use std::{
        io::{BufRead, BufReader},
        os::unix::process::CommandExt,
        path::Path,
    };

    let state = TempDir::new();
    let mut other_run = ChildGuard {
        child: Command::new("sleep")
            .arg("600")
            .process_group(0)
            .spawn()
            .unwrap(),
    };
    let child = Command::new("sh")
        .args(["-c", "setsid sleep 600 & printf '%s\\n' \"$!\"; wait"])
        .process_group(0)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut writer = ChildGuard { child };
    let mut descendant = String::new();
    BufReader::new(writer.child.stdout.take().unwrap())
        .read_line(&mut descendant)
        .unwrap();
    let descendant = descendant.trim().parse::<u32>().unwrap();
    let pid = writer.child.id();
    let proc = Path::new("/proc");
    let proc_start = pg_worker_core::run::group_unix::proc_start_time;
    let descendant_start = proc_start(proc, descendant).unwrap();
    let id = "run-canceltree";
    let record = json!({"run_id":id,"run_kind":"native-codex",
        "role":"implement","status":"running","pid":pid,"pid_start":proc_start(proc, pid),
        "capacity_wait":{"phase":"review"}});
    let run = state.path().join("runs").join(id);
    fs::create_dir_all(&run).unwrap();
    fs::write(run.join("record.json"), record.to_string()).unwrap();

    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = test_python::command()
        .env("PYTHONPATH", workspace.join("src"))
        .env_remove("PLANGRAPH_LIFECYCLE_PUBLISHER")
        .args(["-m", "plangraph.spawner.cli", "--state"])
        .arg(state.path())
        .args(["cancel", id])
        .output()
        .unwrap();
    let writer_gone = writer.child.try_wait().unwrap().is_some();
    let descendant_gone = fs::read_to_string(proc.join(descendant.to_string()).join("stat"))
        .ok()
        .and_then(|stat| {
            stat.rsplit_once(')')
                .map(|(_, tail)| tail.trim_start().starts_with('Z'))
        })
        .unwrap_or(true);
    if !writer_gone {
        // SAFETY: the fixture exclusively owns this process group.
        unsafe { libc::killpg(pid as i32, libc::SIGKILL) };
    }
    if !descendant_gone && proc_start(proc, descendant) == Some(descendant_start) {
        // SAFETY: the start token still identifies the fixture's escaped child.
        unsafe { libc::kill(descendant as i32, libc::SIGKILL) };
    }
    let stopped: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr)));
    assert_eq!(stopped["status"], "cancelled", "{stopped}");
    assert!(writer_gone && descendant_gone, "{stopped}");
    assert!(other_run.child.try_wait().unwrap().is_none());
}

/// Refuse a second submission before invoking the placement adapter.
#[test]
fn native_spawn_refuses_second_placement_for_held_scope() {
    let state = TempDir::new();
    let socket = state.path().join("socket");
    let adapter = state.path().join("adapter");
    let run = state.path().join("runs/run-original");
    fs::create_dir_all(&run).unwrap();
    let row = json!({"run_id":"run-original","run_kind":"native-codex","role":"implement",
        "status":"starting","overflow_remote":true,"item_keys":["demo:SHARED"],
        "push_ref":"refs/heads/lane/original"});
    pg_worker_core::executable_test_support::write_private_executable(
        &adapter,
        format!(
            "#!/bin/sh\nprintf '%s' '{row}' > '{}/record.json'\nprintf '%s' '{row}'\nprintf 'call\\n' >> '{}/calls'\n",
            run.display(), state.path().display()
        ),
    );
    let child = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .args(["serve", "--no-scope", "--socket"])
        .arg(&socket)
        .arg("--state")
        .arg(state.path())
        .env("PG_SPAWND_ADAPTER", adapter)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _child = ChildGuard { child };
    let mut client = common::McpClient::connect(&socket);
    client.initialize();

    let mut spawn = |push_ref: &str, item: &str| {
        client.request(
            "tools/call",
            json!({"name":"plangraph_agent_spawn","arguments":{
                "prompt":"brief","card":{"run_kind":"native-codex","repo":"/fixture/repo",
                "push_ref":push_ref,"item_keys":[item]}
            }}),
        )
    };
    let accepted = spawn("refs/heads/lane/original", "demo:SHARED");
    assert!(accepted["error"].is_null(), "{accepted}");
    for (push_ref, item) in [
        ("refs/heads/lane/original", "demo:OTHER"),
        ("refs/heads/lane/other", "demo:SHARED"),
    ] {
        let refused = spawn(push_ref, item);
        assert_eq!(
            refused["error"]["data"]["reason"], "duplicate_batch",
            "{refused}"
        );
        assert_eq!(refused["error"]["message"], "duplicate_batch: run-original");
    }
    assert_eq!(
        fs::read_to_string(state.path().join("calls")).unwrap(),
        "call\n"
    );
}
