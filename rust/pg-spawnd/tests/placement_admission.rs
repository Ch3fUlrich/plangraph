#[path = "../../test_support/python.rs"]
mod test_python;

use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

fn writer(state: &Path, id: &str, host: &str, started: i64, status: &str) {
    let path = state.join("runs").join(id);
    fs::create_dir_all(&path).unwrap();
    fs::write(
        path.join("record.json"),
        json!({"run_id": id, "role": "implement", "host": host,
               "started": started, "status": status})
        .to_string(),
    )
    .unwrap();
}

fn report(state: &Path, since: &str, until: &str) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .args(["health", "report", "--state"])
        .arg(state)
        .args(["--since", since, "--until", until, "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn health_report_renders_recorded_placement_refusals() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let path = state.join("decisions.jsonl");
    let read = || report(state, "1970-01-01T01:00:00Z", "1970-01-01T02:00:00Z");
    let top_rss = json!([{"pid":42,"name":"fixture compiler","rss_mb":4096}]);
    let reason = "swap-in 201.00 pages/s, memory pressure 3.25";
    let inputs = format!(
        "mem_available_mb=16384 load_per_core=0.06 work_free_gb=200 cargo_free_gb=200 \
         mem_total_mb=65536 swap_total_mb=8192 swap_used_mb=6144 swap_in_pages_per_s=201 \
         psi_mem_avg10=3.25 top_rss={top_rss}"
    );
    let refused = json!({"now":3600,"class":"writer","decision":{
        "host":null,"reason":"queue: no host admits",
        "refusals":[{"host":"worker","reason":reason}],"inputs":{"worker":inputs}
    }});
    let legacy = json!({"now":3700,"class":"writer","decision":{
        "host":null,"refusals":[{"host":"legacy","reason":"placement closed"}],
        "inputs":{"legacy":"mem_available_mb=4096 load_per_core=? work_free_gb=? cargo_free_gb=?"}
    }});
    let admitted = json!({"now":3800,"class":"writer","decision":{
        "host":"worker","refusals":[],"inputs":{"worker":inputs}
    }});
    fs::write(&path, format!("{refused}\n{legacy}\n{admitted}\n")).unwrap();
    let actual = read();
    assert_eq!(
        actual["placement_refusals"],
        json!([
            {"now":3600,"class":"writer","host":"worker","reason":reason,
             "mem_total_mb":65536,"mem_available_mb":16384,"mem_available_pct":25.0,
             "swap_total_mb":8192,"swap_used_mb":6144,"swap_used_pct":75.0,
             "swap_in_pages_per_s":201.0,"psi_mem_avg10":3.25,"top_rss":top_rss,
             "command_plan":null},
            {"now":3700,"class":"writer","host":"legacy","reason":"placement closed",
             "mem_total_mb":null,"mem_available_mb":4096,"mem_available_pct":null,
             "swap_total_mb":null,"swap_used_mb":null,"swap_used_pct":null,
             "swap_in_pages_per_s":null,"psi_mem_avg10":null,"top_rss":null,
             "command_plan":null}
        ])
    );
    assert_eq!(actual["placement_admission"], json!([]));

    fs::write(&path, format!("{admitted}\n")).unwrap();
    assert_eq!(read()["placement_refusals"], json!([]));
    fs::remove_file(&path).unwrap();
    assert_eq!(read()["placement_refusals"], json!([]));
}

#[test]
fn health_report_renders_a_refusal_from_place_log() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let readings = state.join("readings.json");
    let log = state.join("decisions.jsonl");
    let reason = "swap-in 201.00 pages/s, memory pressure 3.25";
    let top_rss = json!([{"pid":42,"name":"fixture compiler","rss_mb":4096}]);
    fs::write(
        &readings,
        json!({
            "now": 3600, "class": "writer", "demand": {"mem_mb": 2048, "cores": 2.0},
            "hosts": [{
                "host": "worker", "ts": 3600, "reachable": true, "placement_open": true,
                "mem_total_mb": 65536, "mem_available_mb": 16384, "mem_floor_mb": 2048,
                "cpus": 32, "load1": 0.0, "work_free_bytes": 200_u64 << 30,
                "cargo_free_bytes": 200_u64 << 30, "swap_used_mb": 6144,
                "swap_total_mb": 8192, "swap_in_pages_per_s": 201.0,
                "psi_mem_avg10": 3.25, "top_rss": top_rss,
                "capabilities": {
                    "checked_at": 3600, "sandbox_ok": true, "tools_ok": true,
                    "tokens_ok": true, "trust_ok": true, "cargo_tools_ok": true,
                    "keeper_ok": true, "run_root_ok": true, "target_dir_ok": true
                }
            }]
        })
        .to_string(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .env_clear()
        .args(["place", "--json", "--readings"])
        .arg(&readings)
        .arg("--log")
        .arg(&log)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let decision: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        decision["refusals"],
        json!([{"host":"worker","reason":reason}])
    );
    let actual = report(state, "1970-01-01T01:00:00Z", "1970-01-01T02:00:00Z");
    let rows = actual["placement_refusals"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["host"], "worker");
    assert_eq!(rows[0]["reason"], reason);
    assert_eq!(rows[0]["mem_total_mb"], 65536);
    assert_eq!(rows[0]["mem_available_mb"], 16384);
    assert_eq!(rows[0]["mem_available_pct"], 25.0);
    assert_eq!(rows[0]["swap_total_mb"], 8192);
    assert_eq!(rows[0]["swap_used_mb"], 6144);
    assert_eq!(rows[0]["swap_used_pct"], 75.0);
    assert_eq!(rows[0]["swap_in_pages_per_s"], 201.0);
    assert_eq!(rows[0]["psi_mem_avg10"], 3.25);
    assert_eq!(rows[0]["top_rss"], top_rss);
}

#[test]
fn health_report_replays_frozen_package_placement_pressure() {
    use pg_worker_core::fleet_series::{Rss, Sample};
    use pg_worker_core::host_readiness::{Record, SandboxStatus, WRITER_SANDBOX};
    use pg_worker_core::package_placement::{choose_with_pressure, Candidate, Policy};

    let state = tempfile::tempdir().unwrap();
    let hosts = [Candidate {
        id: "worker".into(),
        workstation: false,
        ssh: None,
        readiness: Some(Record {
            host: "worker".into(),
            sandbox: WRITER_SANDBOX.into(),
            checked_at: 3600,
            errors: vec![],
            sandbox_status: SandboxStatus::from_probe(Ok(())),
        }),
        sample: Some(Sample {
            host: "worker".into(),
            ts: 3600,
            cores: 4,
            reachable: true,
            cpu_load: Some(0.5),
            mem_avail_mb: Some(2048),
            swap_used_mb: Some(3072),
            psi_mem_avg10: Some(12.5),
            top_rss: vec![Rss {
                pid: 42,
                name: "fixture compiler".into(),
                rss_mb: 1024,
            }],
            ..Sample::default()
        }),
    }];
    let placement = choose_with_pressure(&hosts, &Policy::default(), 3600);
    assert!(placement.decision.host.is_none());
    fs::write(
        state.path().join("decisions.jsonl"),
        format!("{}\n", placement.log_row("writer")),
    )
    .unwrap();

    let result = report(state.path(), "1970-01-01T01:00:00Z", "1970-01-01T02:00:00Z");
    let refusals = result["placement_refusals"].as_array().unwrap();
    assert_eq!(refusals.len(), 1);
    let row = &refusals[0];
    assert_eq!(row["host"], "worker");
    assert_eq!(row["reason"], "memory below floor after reservation");
    assert_eq!(row["mem_available_mb"], 2048);
    assert_eq!(row["swap_used_mb"], 3072);
    assert_eq!(row["psi_mem_avg10"], 12.5);
    assert_eq!(row["top_rss"][0]["name"], "fixture compiler");
    assert_eq!(row["mem_total_mb"], Value::Null);
    assert_eq!(row["swap_total_mb"], Value::Null);
}

#[test]
fn idle_admitting_host_triggers_the_hourly_concentration_alert() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    writer(state, "run-a", "busy", 3605, "running");
    writer(state, "run-b", "busy", 3610, "completed");
    writer(state, "run-c", "declined", 3615, "refused");
    let samples = state.join("placement-admission");
    fs::create_dir(&samples).unwrap();
    let since = "1970-01-01T01:00:00Z";
    let until = "1970-01-01T02:00:00Z";
    let unsampled = report(state, since, until);
    assert_eq!(unsampled["placement_admission"], json!([]));
    assert_eq!(unsampled["placement_alerts"], json!([]));
    fs::write(
        samples.join("7200.json"),
        json!({"version":1,"hour":7200,"sampled_at":7210,"hosts":[
            {"host":"unmeasured","free_mb":20000,"floor_mb":4096,"status":"ready"}
        ]})
        .to_string(),
    )
    .unwrap();
    fs::write(
        samples.join("3600.json"),
        json!({"version":1,"hour":3600,"sampled_at":3620,"hosts":[
            {"host":"low","free_mb":0,"floor_mb":4096,"status":"ready"},
            {"host":"stale","free_mb":null,"floor_mb":4096,"status":"stale"},
            {"host":"unknown","free_mb":null,"floor_mb":4096,"status":"missing"}
        ]})
        .to_string(),
    )
    .unwrap();
    let before = report(state, since, until);
    assert_eq!(before["placement_alerts"], json!([]));
    let mut snapshot = before["placement_admission"][0].clone();
    assert_eq!(snapshot["hosts"][0]["free_mb"], 0);
    assert_eq!(snapshot["hosts"][1]["free_mb"], Value::Null);
    assert_eq!(snapshot["hosts"][2]["free_mb"], Value::Null);
    snapshot["hosts"]
        .as_array_mut()
        .unwrap()
        .push(json!({"host":"idle","free_mb":12000,"floor_mb":8000,"status":"ready"}));
    fs::write(samples.join("3600.json"), snapshot.to_string()).unwrap();
    let after = report(state, since, until);
    assert_eq!(
        after["placement_alerts"],
        json!(["ALERT writers concentrated: hour=3600 host=busy writers=2 while host=idle admits free_mb=12000"]),
    );
    assert_eq!(after["placement_hourly"].as_array().unwrap().len(), 1);
    assert_eq!(after["placement_hourly"][0]["runs"], 2);

    writer(state, "run-d", "", 3630, "completed");
    let unknown_host = report(state, since, until);
    assert_eq!(unknown_host["placement_alerts"], json!([]));
    assert_eq!(unknown_host["placement_hourly"][0]["host"], Value::Null);

    writer(state, "run-d", "idle", 3630, "completed");
    assert_eq!(report(state, since, until)["placement_alerts"], json!([]));
}

#[test]
fn public_sampler_persists_one_snapshot_from_the_registry_and_cache() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let config = home.join("config/plangraph");
    let ready = home.join(".local/state/plangraph/host-ready");
    let state = home.join("spawner");
    for path in [&config, &ready] {
        fs::create_dir_all(path).unwrap();
    }
    let host = |name, floor| {
        json!({
            "id":name,"aliases":[],"transport":"local","os":"linux",
            "state_dir": "/fixture/state","session_mb":1,"roles":["implement"],
            "caps":{"max_runs":2,"max_writers":1,"max_seats":1,"max_sessions":1,"mem_floor_mb":floor},
            "warmup":{"warmup_s":1,"ramp_mb":{"implement":1024}},
            "repos":{}
        })
    };
    fs::write(
        config.join("hosts.json"),
        json!({"version":1,"self":"busy","hosts":[host("busy",3000),host("idle",8000)]})
            .to_string(),
    )
    .unwrap();
    fs::write(
        ready.join("idle.json"),
        json!({"host":"idle","checked_at":"1970-01-01T01:00:00Z","mem_available_mb":12000,"ok":true}).to_string(),
    )
    .unwrap();
    for _ in 0..2 {
        let output = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
            .args(["health", "sample-placement", "--state"])
            .arg(&state)
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let snapshot: Value = serde_json::from_slice(&output.stdout).unwrap();
        let hour = snapshot["hour"].as_i64().unwrap();
        let path = state.join(format!("placement-admission/{hour}.json"));
        let saved: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(saved, snapshot);
        assert_eq!(
            saved["hosts"],
            json!([
                {"host":"busy","free_mb":null,"floor_mb":3000,"status":"missing"},
                {"host":"idle","free_mb":null,"floor_mb":8000,"status":"previous_hour"}
            ])
        );
    }
}

#[test]
fn native_placement_uses_existing_ram_overflow_and_disk_floor() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut python = test_python::command();
    let binary = std::env::var_os("NEXTEST_BIN_EXE_pg-spawnd")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_pg-spawnd").into());
    let path = python
        .get_envs()
        .find_map(|(key, value)| (key == "PATH").then_some(value).flatten())
        .expect("test Python search path");
    let paths = std::iter::once(Path::new(&binary).parent().unwrap().to_path_buf())
        .chain(std::env::split_paths(path));
    let path = std::env::join_paths(paths).unwrap();
    let output = python
        .env("PATH", path)
        .current_dir(&root)
        .env("PYTHONPATH", root.join("src"))
        // Preview a new placement even when the parent writer was already placed.
        .env("PLANGRAPH_HOST_NAME", "primary")
        .env_remove("PLANGRAPH_PLACED_HOST")
        .args(["-c", r#"
from unittest.mock import patch
from pathlib import Path
from types import SimpleNamespace
from plangraph.spawner import seat_spawn as s, overflow as o, host_ready as h
row = dict(ssh='other', ok=True, fresh=True, live_runs=0, mem_available_mb=17000, role_mb=2048, floor_mb=3000, disk_free_gb=6, sandbox_ok=True)
opts = dict(card={}, prompt='brief')
card = dict(run_kind='native-codex', base_ref='refs/heads/main')
with patch.object(o, 'registry_caps', return_value={'self':'primary','hosts':[]}), patch.object(o, 'local_limits', return_value=(2048,3000)), patch.object(s, 'resources', return_value=(0,1000)), patch.object(o, 'ready_records', return_value={'other':row}), patch.object(o, 'repos_public', return_value=True), patch.object(h, 'cargo_target_size_gb', return_value=0.0):
    placed = s.admit(SimpleNamespace(runner=SimpleNamespace(), state=Path('/nonexistent-state'), ps=lambda: {'runs': []}), opts, card=card, preview=True)
    assert placed['host'] == 'other', placed
    row['disk_free_gb'] = 4
    refused = s.admit(SimpleNamespace(runner=SimpleNamespace(), state=Path('/nonexistent-state'), ps=lambda: {'runs': []}), opts, card=card, preview=True)
    assert refused['host'] != 'other', refused
    row.update(disk_free_gb=6)
    row.pop('refusal', None)
    card['repo'] = '/nonexistent-controller-repo'
    with patch.object(o, 'placement_policy', return_value=('primary',True)), patch('shutil.disk_usage', side_effect=FileNotFoundError):
        placed = s.admit(SimpleNamespace(runner=SimpleNamespace(), state=Path('/nonexistent-state'), ps=lambda: {'runs': []}), opts, card=card, preview=True)
        assert placed['host'] == 'other', placed
        row['refusal'] = 'stale readiness'
        row.pop('disk_free_gb')
        refused = s.admit(SimpleNamespace(runner=SimpleNamespace(), state=Path('/nonexistent-state'), ps=lambda: {'runs': []}), opts, card=card, preview=True)
        assert row['refusal'] == 'stale readiness', row
        assert refused['host'] is None and refused['reason'] == 'no_ready_host: local host is orchestration-only; refused: other: stale readiness', refused
    # A local host that is not orchestration-only still reports the disk measurement failure.
    with patch.object(o, 'placement_policy', return_value=('primary',False)), patch('shutil.disk_usage', side_effect=FileNotFoundError):
        refused = s.admit(SimpleNamespace(runner=SimpleNamespace(), state=Path('/nonexistent-state'), ps=lambda: {'runs': []}), opts, card=card, preview=True)
        assert refused['host'] == 'primary' and refused['reason'].startswith('disk_low: measurement or configuration unavailable'), refused
"#]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
