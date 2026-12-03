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
