//! Synthetic transport faults and MCP reads against the real dispatcher.
#![cfg(unix)]

mod common;
#[path = "common/installed_mcp.rs"]
mod installed_mcp;
#[path = "fleet_ps/waits.rs"]
mod waits;

use common::ChildGuard;
use installed_mcp::Shim;
use pg_worker_core::{executable_test_support::write_executable, run::lifecycle};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const RUN: &str = "run-resumed";

struct Fleet {
    root: common::TempDir,
    response: PathBuf,
    state: PathBuf,
    owner: PathBuf,
}

impl Fleet {
    /// Bind a remote origin receipt to one host on a disposable dispatcher.
    fn new() -> Self {
        let root = common::TempDir::new();
        let response = root.path().join("response.json");
        let state = root.path().join("dispatcher");
        let owner = root.path().join("owner");
        let config = root.path().join(".config/plangraph");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("ps-hosts.json"),
            r#"{"hosts":[{"name":"owner-fixture","target":"fixture"}]}"#,
        )
        .unwrap();
        let fleet = Self {
            root,
            response,
            state,
            owner,
        };
        write_executable(
            fleet.root.path().join("adapter"),
            r#"#!/bin/sh
set -eu
state=$PLANGRAPH_SPAWN_STATE
if test "$1" = --state; then state=$2; shift 2; fi
case "$1" in
    runs)
        printf '%s\n' "${PLANGRAPH_LIFECYCLE_PUBLISHER:-missing}" > "$FIXTURE_PUBLISHER"
        printf '%s\n' "$3" > "$FIXTURE_CURSOR"
        cat "$FIXTURE_RESPONSE"
        ;;
    spawn)
        if test -n "${FIXTURE_REVIEW_GROUP:-}"; then
            for flag in "$@"; do
                if test "$flag" = --wait || test "$flag" = --wait=2; then
                    printf '%s\n' '{"seats":[{"status":"queued"},{"run_id":"run-replacement","status":"completed"}]}'
                    exit 0
                fi
            done
            printf '%s\n' '{"seats":[{"status":"queued"}],"pending_replacement":true}'
            exit 1
        fi
        if test -n "${FIXTURE_SPAWN_ENVELOPE:-}"; then
            printf '%s\n' "$FIXTURE_SPAWN_ENVELOPE"
            exit 0
        fi
        for flag in "$@"; do test "$flag" != --wait || exit 2; done
        cat "$state/runs/run-resumed/record.json"
        ;;
    *) exit 2 ;;
esac
"#,
        );
        publish(
            &fleet.state,
            &json!({
                "run_id":RUN,"role":"implement","host":"owner-fixture","status":"failed",
                "overflow_remote":true,"started":1,"ended":2,"exit_code":1,
                "run_kind":"native-codex","session_id":"fixture-session",
            }),
        );
        fleet
    }

    /// Use the real binary with a fixture transport and private state.
    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("HOME", self.root.path())
            .env("PATH", "/usr/bin:/bin")
            .env("PG_SPAWND_ADAPTER", self.root.path().join("adapter"))
            .env("FIXTURE_RESPONSE", &self.response)
            .env("FIXTURE_CURSOR", self.root.path().join("cursor.json"))
            .env("FIXTURE_PUBLISHER", self.root.path().join("publisher"))
            .env("PLANGRAPH_SPAWN_STATE", &self.state);
        command
    }

    /// Replay only the owner page associated with the given input cursor.
    fn page(&self, cursor: u64) {
        let page = lifecycle::page(&self.owner, cursor).unwrap();
        self.respond(page);
    }

    /// Supply a response that can represent a gap or an unreachable host.
    fn respond(&self, page: Value) {
        let response = json!({"hosts":{"owner-fixture":page}});
        fs::write(&self.response, response.to_string()).unwrap();
    }

    /// Read a command's JSON, including a terminal failure's record.
    fn query(&self, args: &[&str], code: i32) -> Value {
        let output = self
            .command(env!("CARGO_BIN_EXE_plangraph-spawn"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"))
    }

    /// Read the bookmark actually sent to the transport.
    fn queried_cursor(&self) -> Value {
        serde_json::from_slice(&fs::read(self.root.path().join("cursor.json")).unwrap()).unwrap()
    }

    /// Launch the installed MCP shim against a disposable server.
    fn mcp(&self) -> (ChildGuard, Shim) {
        Shim::start(
            self.command(env!("CARGO_BIN_EXE_pg-spawnd")),
            self.command(env!("CARGO_BIN_EXE_plangraph-spawn")),
            &self.root.path().join("spawnd.sock"),
        )
    }
}

/// Write a durable transition through the production owner journal.
fn publish(state: &Path, record: &Value) {
    let id = record["run_id"].as_str().unwrap();
    let path = state.join("runs").join(id).join("record.json");
    lifecycle::publish(state, &path, record).unwrap();
}

/// Project a mirrored native writer from the owner's lifecycle page exactly once.
#[test]
fn ps_lists_a_mirrored_native_writer_once() {
    let fleet = Fleet::new();
    publish(
        &fleet.state,
        &json!({"run_id":RUN,"host":"owner-fixture","role":"implement","run_kind":"native-codex",
                "status":"queued","started":1,"origin_receipt":true,"item_keys":["demo:ITEM"],
                "writer_place_released":true}),
    );
    publish(
        &fleet.state,
        &json!({"run_id":"run-other","host":"dispatcher","status":"completed","started":2,"ended":4}),
    );
    publish(
        &fleet.owner,
        &json!({"run_id":RUN,"host":"owner-fixture","role":"implement","run_kind":"native-codex",
                "status":"running","started":3,"pid":123}),
    );
    let page = lifecycle::page(&fleet.owner, 0).unwrap();
    fs::write(
        &fleet.response,
        json!({"hosts":{
            "owner-fixture":page, "unknown-worker":{"error":"host query failed"}
        }})
        .to_string(),
    )
    .unwrap();
    let output = fleet
        .command(env!("CARGO_BIN_EXE_pg-spawnd"))
        .arg("ps")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    let runs = result["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0]["run_id"], RUN);
    assert_eq!(runs[0]["status"], "running");
    assert_eq!(runs[0]["item_keys"], json!(["demo:ITEM"]));
    assert_eq!(runs[0]["writer_place_released"], true);
    assert_eq!(runs[1]["run_id"], "run-other");
    assert_eq!(runs[2]["host"], "unknown-worker");
    assert_eq!(runs[2]["status"], "unknown");
}

/// Keep the admitted owner while a synthetic gap or outage hides its newer snapshot.
#[test]
fn owner_gap_outage_and_reordered_native_round() {
    let fleet = Fleet::new();
    let old = json!({
        "run_id":RUN,"role":"implement","host":"owner-fixture","status":"failed",
        "run_kind":"native-codex","started":1,"ended":2,"exit_code":1,
    });
    publish(&fleet.owner, &old);
    let mut running = old.clone();
    running["started"] = json!(3);
    running["status"] = json!("running");
    running["resume_number"] = json!(1);
    running.as_object_mut().unwrap().remove("ended");
    running.as_object_mut().unwrap().remove("exit_code");
    publish(&fleet.owner, &running);
    publish(&fleet.owner, &old);
    fleet.page(0);

    let observed = fleet.query(&["status", RUN], 0);
    assert_eq!(observed["status"], "running");
    assert_eq!(observed["resume_number"], 1);
    assert_eq!(observed["session_id"], "fixture-session");
    assert_eq!(
        fleet.queried_cursor()["hosts"]["owner-fixture"],
        Value::Null
    );

    let mut complete = running;
    complete["status"] = json!("completed");
    complete["ended"] = json!(4);
    complete["exit_code"] = json!(0);
    complete["child_run_id"] = json!("run-child");
    complete["head_sha"] = json!("accepted-head");
    complete["final_head"] = json!("finished-head");
    complete["reason"] = json!("continued");
    publish(&fleet.owner, &complete);
    let mut gap = lifecycle::page(&fleet.owner, 3).unwrap();
    gap["rows"][0]["seq"] = json!(5);
    fleet.respond(gap);
    let unknown = fleet.query(&["status", RUN], 1);
    assert_eq!(unknown["status"], "unknown");
    assert_eq!(unknown["host"], "owner-fixture");
    assert_eq!(unknown["owner_freshness"], "quarantined");
    assert!(unknown["ended"].is_null());
    assert_eq!(fleet.queried_cursor()["hosts"]["owner-fixture"], 3);

    fleet.respond(json!({"error":"host lifecycle query failed"}));
    let unknown = fleet.query(&["ps", "--active"], 0);
    assert!(unknown["runs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["run_id"] == RUN && row["status"] == "unknown"));

    fleet.page(3);
    let complete = fleet.query(&["status", RUN], 0);
    assert_eq!(complete["status"], "completed");
    assert_eq!(complete["child_run_id"], "run-child");
    assert_eq!(complete["head_sha"], "accepted-head");
    assert_eq!(complete["final_head"], "finished-head");
    assert_eq!(complete["reason"], "continued");
    assert_eq!(fleet.queried_cursor()["hosts"]["owner-fixture"], 3);
    publish(
        &fleet.state,
        &json!({
            "run_id":"run-child","status":"completed","started":4,"ended":5,"exit_code":0,
            "head_sha":"child-head","final_head":"child-finished-head","reason":"delivered",
        }),
    );
    fleet.page(4);
    let child = fleet.query(&["wait", RUN, "--timeout", "2"], 0);
    assert_eq!(child["run_id"], "run-child");
    assert_eq!(child["head_sha"], "child-head");
    assert_eq!(child["final_head"], "child-finished-head");
    assert_eq!(child["reason"], "delivered");
    assert_eq!(fleet.query(&["ps", "--active"], 0)["runs"], json!([]));
    let all = fleet.query(&["ps"], 0);
    let rows = all["runs"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["run_id"], "run-child");
}

/// Exercise MCP spawn-with-wait, status, and ps against the same owner cursor.
#[test]
fn owner_mcp_spawn_wait_status_and_ps() {
    let fleet = Fleet::new();
    publish(
        &fleet.state,
        &json!({
            "run_id":RUN,"role":"implement","host":"owner-fixture","status":"running",
            "overflow_remote":true,"started":1,"run_kind":"native-codex",
        }),
    );
    publish(
        &fleet.owner,
        &json!({
            "run_id":RUN,"role":"implement","host":"owner-fixture","status":"completed",
            "started":1,"ended":2,"exit_code":0,"run_kind":"native-codex",
            "head_sha":"accepted-head","final_head":"finished-head","reason":"delivered",
        }),
    );
    fleet.page(0);
    let (_daemon, mut shim) = fleet.mcp();
    let spawned = shim.run_tool(
        "plangraph_agent_spawn",
        json!({
            "prompt":"fixture","card":{"run_kind":"native-codex","repo":fleet.root.path()},
            "wait_seconds":2,"verbose":true,
        }),
    );
    assert_eq!(spawned["status"], "completed");
    assert_eq!(spawned["exit_code"], 0);
    assert_eq!(spawned["head_sha"], "accepted-head");
    assert_eq!(spawned["final_head"], "finished-head");
    assert_eq!(spawned["reason"], "delivered");

    fleet.page(1);
    let status = shim.run_tool(
        "plangraph_agent_status",
        json!({"run_id":RUN,"verbose":true}),
    );
    assert_eq!(status, spawned);
    assert_eq!(
        shim.run_tool("plangraph_agent_ps", json!({}))["runs"],
        json!([])
    );
}

/// An unavailable owner does not erase previously observed active runs from ps.
#[test]
fn owner_only_run_stays_visible_on_outage() {
    let fleet = Fleet::new();
    let id = "run-owneronly";
    publish(
        &fleet.owner,
        &json!({
            "run_id":id,"role":"research","host":"owner-fixture","status":"running","started":1,
        }),
    );
    let status = |rows: Value| {
        rows["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["run_id"] == id)
            .map(|row| row["status"].clone())
            .unwrap_or_default()
    };
    fleet.page(0);
    assert_eq!(status(fleet.query(&["ps", "--active"], 0)), "running");
    fleet.respond(json!({"error":"host lifecycle query failed"}));
    assert_eq!(status(fleet.query(&["ps", "--active"], 0)), "unknown");
}

/// A bad page from one owner cannot hide another owner's valid live run.
#[test]
fn rust_mcp_ps_keeps_healthy_remote_rows_with_transport_failures() {
    let fleet = Fleet::new();
    publish(
        &fleet.owner,
        &json!({"run_id":"run-healthy","status":"running","started":1}),
    );
    let page = lifecycle::page(&fleet.owner, 0).unwrap();
    let response = json!({"hosts":{
        "owner-fixture": page,
        "missing": {"error":"host src missing"},
        "slow": {"error":"host query failed"}
    }});
    fs::write(&fleet.response, response.to_string()).unwrap();

    let (_daemon, mut shim) = fleet.mcp();
    let listing = shim.run_tool("plangraph_agent_ps", json!({}));
    let rows = listing["runs"].as_array().unwrap();
    assert!(rows.iter().any(|row| row["host"] == "owner-fixture"
        && row["run_id"] == "run-healthy"
        && row["status"] == "running"));
    for host in ["missing", "slow"] {
        assert!(rows.iter().any(|row| row["host"] == host
            && row["status"] == "unknown"
            && row["reason"] == "host query failed"));
    }
}
